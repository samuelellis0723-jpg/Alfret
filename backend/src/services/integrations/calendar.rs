use std::fmt;

use alfred_core::{SafetyGuard, SecretStore};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use url::Url;

use super::{fetch_public_text, IntegrationError, DEFAULT_USER_AGENT};

const MAX_ICS_BYTES: usize = 1024 * 1024;
const MAX_DAYS_AHEAD: i64 = 365;

/// Parsed RFC 5545 calendar event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarEvent {
    pub summary: String,
    pub start: String,
    pub end: Option<String>,
    pub all_day: bool,
    pub location: String,
    pub description: String,
}

/// Optional read-only calendar client backed by a public `.ics` feed URL.
#[derive(Clone)]
pub struct CalendarClient {
    ics_url: String,
}

impl fmt::Debug for CalendarClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let masked = Url::parse(&self.ics_url)
            .ok()
            .map(|u| {
                let host = u.host_str().unwrap_or("invalid");
                format!("{}://{host}/[REDACTED]", u.scheme())
            })
            .unwrap_or_else(|| "[REDACTED]".to_string());
        f.debug_struct("CalendarClient")
            .field("ics_url", &masked)
            .finish()
    }
}

impl CalendarClient {
    /// Returns `Some(CalendarClient)` only when `CALENDAR_ICS_URL` is configured, non-empty,
    /// and passes [`SafetyGuard::validate_public_url`].
    pub fn from_secrets(secrets: &SecretStore) -> Option<Self> {
        let raw = secrets.get("CALENDAR_ICS_URL")?.trim();
        if raw.is_empty() {
            return None;
        }
        let validated = SafetyGuard::validate_public_url(raw).ok()?;
        Some(Self {
            ics_url: validated.to_string(),
        })
    }

    /// Downloads the configured `.ics` feed with SSRF protection and returns upcoming events.
    pub async fn upcoming_events(
        &self,
        days_ahead: i64,
    ) -> Result<Vec<CalendarEvent>, IntegrationError> {
        let secret_slice = [self.ics_url.clone()];
        let (_final, raw_ics, _truncated) = fetch_public_text(
            &self.ics_url,
            MAX_ICS_BYTES,
            "text/calendar,text/plain;q=0.9",
            DEFAULT_USER_AGENT,
        )
        .await
        .map_err(|err| redact_error(err, &secret_slice))?;

        let mut events = Self::parse_ics(&raw_ics, Utc::now(), days_ahead);
        for ev in &mut events {
            ev.summary = SafetyGuard::redact_with_secrets(&ev.summary, &secret_slice);
            ev.location = SafetyGuard::redact_with_secrets(&ev.location, &secret_slice);
            ev.description = SafetyGuard::redact_with_secrets(&ev.description, &secret_slice);
        }
        Ok(events)
    }

    /// Parses an RFC 5545 `.ics` payload in pure Rust, unfolds folded lines, filters
    /// events within `[now - 1h .. now + days_ahead]`, excludes `CANCELLED` events, and
    /// sorts chronologically.
    pub fn parse_ics(raw_ics: &str, now: DateTime<Utc>, days_ahead: i64) -> Vec<CalendarEvent> {
        let days = days_ahead.clamp(1, MAX_DAYS_AHEAD);
        let window_start = now - Duration::hours(1);
        let window_end = now + Duration::days(days);

        let lines = unfold_ics_lines(raw_ics);
        let mut parsed: Vec<(DateTime<Utc>, CalendarEvent)> = Vec::new();
        let mut in_event = false;
        let mut nested_depth: usize = 0;

        let mut summary = String::new();
        let mut location = String::new();
        let mut description = String::new();
        let mut status = String::new();
        let mut dtstart: Option<(DateTime<Utc>, bool, String)> = None;
        let mut dtend: Option<(DateTime<Utc>, bool, String)> = None;

        for line in lines {
            let trimmed = line.trim();
            if !in_event {
                if trimmed.eq_ignore_ascii_case("BEGIN:VEVENT") {
                    in_event = true;
                    nested_depth = 0;
                    summary.clear();
                    location.clear();
                    description.clear();
                    status.clear();
                    dtstart = None;
                    dtend = None;
                }
                continue;
            }

            // Track nested components (e.g. VALARM) so their properties never overwrite the parent VEVENT.
            if trimmed
                .as_bytes()
                .get(..6)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"BEGIN:"))
            {
                nested_depth += 1;
                continue;
            }
            if trimmed
                .as_bytes()
                .get(..4)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"END:"))
            {
                if nested_depth > 0 {
                    nested_depth -= 1;
                    continue;
                }
                if trimmed.eq_ignore_ascii_case("END:VEVENT") {
                    in_event = false;
                    if status.eq_ignore_ascii_case("CANCELLED") {
                        continue;
                    }
                    let Some((start_utc, all_day, start_display)) = dtstart.take() else {
                        continue;
                    };
                    let end_opt = dtend.take();
                    let effective_end = end_opt.as_ref().map(|(dt, _, _)| *dt).unwrap_or_else(|| {
                        if all_day {
                            start_utc + Duration::days(1)
                        } else {
                            start_utc
                        }
                    });
                    if effective_end < window_start || start_utc > window_end {
                        continue;
                    }
                    let end_display = end_opt.map(|(_, _, disp)| disp);
                    parsed.push((
                        start_utc,
                        CalendarEvent {
                            summary: SafetyGuard::redact(&unescape_ics_text(&summary)),
                            start: start_display,
                            end: end_display,
                            all_day,
                            location: SafetyGuard::redact(&unescape_ics_text(&location)),
                            description: SafetyGuard::redact(&unescape_ics_text(&description)),
                        },
                    ));
                }
                continue;
            }

            if nested_depth > 0 {
                continue;
            }
            let Some((left, value)) = split_ics_property(&line) else {
                continue;
            };
            let (name, params) = match left.split_once(';') {
                Some((n, p)) => (n.trim().to_ascii_uppercase(), p.trim()),
                None => (left.trim().to_ascii_uppercase(), ""),
            };
            match name.as_str() {
                "SUMMARY" => summary = value.to_string(),
                "LOCATION" => location = value.to_string(),
                "DESCRIPTION" => description = value.to_string(),
                "STATUS" => status = value.trim().to_string(),
                "DTSTART" => dtstart = parse_ics_datetime(value.trim(), params),
                "DTEND" => dtend = parse_ics_datetime(value.trim(), params),
                _ => {}
            }
        }

        parsed.sort_by(|(a_dt, a_ev), (b_dt, b_ev)| {
            a_dt.cmp(b_dt).then_with(|| a_ev.summary.cmp(&b_ev.summary))
        });
        parsed.into_iter().map(|(_, ev)| ev).collect()
    }
}

fn unfold_ics_lines(raw: &str) -> Vec<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut unfolded: Vec<String> = Vec::new();
    for line in normalized.lines() {
        if let Some(rest) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            if let Some(last) = unfolded.last_mut() {
                last.push_str(rest);
                continue;
            }
        }
        unfolded.push(line.to_string());
    }
    unfolded
}

fn split_ics_property(line: &str) -> Option<(&str, &str)> {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => return Some((&line[..idx], &line[idx + 1..])),
            _ => {}
        }
    }
    None
}

fn extract_tzid(params: &str) -> Option<String> {
    for part in params.split(';') {
        if let Some((k, v)) = part.split_once('=') {
            if k.trim().eq_ignore_ascii_case("TZID") {
                let clean = v.trim().trim_matches('"');
                if !clean.is_empty() {
                    return Some(clean.to_string());
                }
            }
        }
    }
    None
}

fn has_value_date(params: &str) -> bool {
    params.split(';').any(|part| {
        part.split_once('=')
            .is_some_and(|(k, v)| k.trim().eq_ignore_ascii_case("VALUE") && v.trim().eq_ignore_ascii_case("DATE"))
    })
}

fn parse_ics_datetime(value: &str, params: &str) -> Option<(DateTime<Utc>, bool, String)> {
    if has_value_date(params) || (value.len() == 8 && value.chars().all(|c| c.is_ascii_digit())) {
        let date = NaiveDate::parse_from_str(value, "%Y%m%d").ok()?;
        let dt = date.and_hms_opt(0, 0, 0)?.and_utc();
        return Some((dt, true, date.format("%Y-%m-%d").to_string()));
    }

    if let Some(utc_val) = value.strip_suffix('Z') {
        let naive = NaiveDateTime::parse_from_str(utc_val, "%Y%m%dT%H%M%S").ok()?;
        let dt = naive.and_utc();
        return Some((dt, false, dt.to_rfc3339()));
    }

    let naive = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?;
    let dt = naive.and_utc();
    let display = if let Some(tzid) = extract_tzid(params) {
        format!("{} ({tzid})", naive.format("%Y-%m-%dT%H:%M:%S"))
    } else {
        naive.format("%Y-%m-%dT%H:%M:%S").to_string()
    };
    Some((dt, false, display))
}

fn unescape_ics_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(',') => out.push(','),
                Some(';') => out.push(';'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn redact_error(err: IntegrationError, secrets: &[String]) -> IntegrationError {
    match err {
        IntegrationError::Http(msg) => {
            IntegrationError::Http(SafetyGuard::redact_with_secrets(&msg, secrets))
        }
        IntegrationError::BlockedUrl(msg) => {
            IntegrationError::BlockedUrl(SafetyGuard::redact_with_secrets(&msg, secrets))
        }
        IntegrationError::InvalidInput(msg) => {
            IntegrationError::InvalidInput(SafetyGuard::redact_with_secrets(&msg, secrets))
        }
        IntegrationError::Protocol(msg) => {
            IntegrationError::Protocol(SafetyGuard::redact_with_secrets(&msg, secrets))
        }
        other => other,
    }
}
