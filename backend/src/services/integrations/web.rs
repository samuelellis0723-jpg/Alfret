use std::sync::OnceLock;

use alfred_core::SafetyGuard;
use regex::Regex;
use reqwest::header::{ACCEPT, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use super::{
    fetch_public_text, origin_key, read_body_capped, truncate_utf8_bytes, IntegrationError,
    DEFAULT_USER_AGENT, HTTP_TIMEOUT, MAX_REDIRECTS,
};

const DEFAULT_SEARCH_ENDPOINT: &str = "https://html.duckduckgo.com/html/";
const DEFAULT_GEOCODE_ENDPOINT: &str = "https://geocoding-api.open-meteo.com/v1/search";
const DEFAULT_FORECAST_ENDPOINT: &str = "https://api.open-meteo.com/v1/forecast";

const MAX_HTML_BYTES: usize = 512 * 1024;
const MAX_JSON_BYTES: usize = 256 * 1024;
const MAX_MARKDOWN_BYTES: usize = 12 * 1024;
const MAX_SEARCH_RESULTS: usize = 10;

/// Single parsed web search hit from DuckDuckGo HTML.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Fetched web page converted to sanitized Markdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchedPage {
    pub url: String,
    pub title: String,
    pub markdown: String,
    pub truncated: bool,
}

/// Daily weather forecast entry returned by Open-Meteo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DailyForecast {
    pub date: String,
    pub weather_code: i64,
    pub description: String,
    pub temp_max_c: f64,
    pub temp_min_c: f64,
    pub precipitation_mm: f64,
}

/// Current conditions and multi-day forecast from Open-Meteo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeatherReport {
    pub location: String,
    pub latitude: f64,
    pub longitude: f64,
    pub timezone: String,
    pub temperature_c: f64,
    pub feels_like_c: f64,
    pub humidity_pct: f64,
    pub wind_kmh: f64,
    pub weather_code: i64,
    pub description: String,
    pub daily: Vec<DailyForecast>,
}

/// Keyless web research and weather client (DuckDuckGo HTML, SSRF-safe fetch, Open-Meteo).
#[derive(Debug, Clone)]
pub struct WebTools {
    search_endpoint: String,
    geocode_endpoint: String,
    forecast_endpoint: String,
    allow_custom_endpoint_loopback: bool,
}

impl Default for WebTools {
    fn default() -> Self {
        Self::new()
    }
}

impl WebTools {
    /// Creates a [`WebTools`] client pointing to public DuckDuckGo HTML and Open-Meteo endpoints.
    pub fn new() -> Self {
        Self {
            search_endpoint: DEFAULT_SEARCH_ENDPOINT.to_string(),
            geocode_endpoint: DEFAULT_GEOCODE_ENDPOINT.to_string(),
            forecast_endpoint: DEFAULT_FORECAST_ENDPOINT.to_string(),
            allow_custom_endpoint_loopback: false,
        }
    }

    /// Creates a [`WebTools`] client with injectable search and weather endpoints for deterministic offline tests.
    ///
    /// Note: [`Self::fetch_markdown`] always enforces strict SSRF blocking regardless of custom endpoints.
    pub fn with_endpoints(
        search_url: impl Into<String>,
        geocode_url: impl Into<String>,
        forecast_url: impl Into<String>,
    ) -> Self {
        Self {
            search_endpoint: search_url.into(),
            geocode_endpoint: geocode_url.into(),
            forecast_endpoint: forecast_url.into(),
            allow_custom_endpoint_loopback: true,
        }
    }

    /// Searches the web via DuckDuckGo HTML without requiring an API key.
    pub async fn search(
        &self,
        query: &str,
        max_results: usize,
    ) -> Result<Vec<SearchResult>, IntegrationError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Err(IntegrationError::InvalidInput(
                "La búsqueda no puede estar vacía.".to_string(),
            ));
        }
        let limit = max_results.clamp(1, MAX_SEARCH_RESULTS);
        let mut url = Url::parse(&self.search_endpoint)
            .map_err(|e| IntegrationError::InvalidInput(format!("endpoint de búsqueda inválido: {e}")))?;
        url.query_pairs_mut().append_pair("q", trimmed);

        let body = self
            .fetch_endpoint_text(&url, MAX_HTML_BYTES, "text/html,application/xhtml+xml;q=0.9")
            .await?;
        Ok(parse_duckduckgo_html(&body, limit))
    }

    /// Fetches a public URL with strict SSRF checks on every hop and converts HTML to redacted Markdown.
    pub async fn fetch_markdown(&self, raw_url: &str) -> Result<FetchedPage, IntegrationError> {
        let (final_url, body, body_truncated) = fetch_public_text(
            raw_url,
            MAX_HTML_BYTES,
            "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.5",
            DEFAULT_USER_AGENT,
        )
        .await?;

        let mut page = Self::html_to_markdown(&body, &final_url);
        if body_truncated {
            page.truncated = true;
        }
        Ok(page)
    }

    /// Converts raw HTML into clean, size-capped, secret-redacted Markdown.
    pub fn html_to_markdown(html: &str, source_url: &str) -> FetchedPage {
        let base_url = Url::parse(source_url).ok();
        let without_comments = strip_html_comments(html);
        let title = extract_title(&without_comments);
        let cleaned = strip_blocked_elements(&without_comments);

        let rendered = if looks_like_html(&cleaned) {
            render_html_to_markdown(&cleaned, base_url.as_ref())
        } else {
            cleaned
        };

        let normalized = normalize_markdown(&rendered);
        let redacted = SafetyGuard::redact(&normalized);
        let (capped, truncated) = truncate_utf8_bytes(&redacted, MAX_MARKDOWN_BYTES);

        FetchedPage {
            url: source_url.to_string(),
            title: SafetyGuard::redact(&title),
            markdown: capped,
            truncated,
        }
    }

    /// Queries current weather and 5-day forecast from Open-Meteo (no API key required).
    pub async fn weather(&self, location: &str) -> Result<WeatherReport, IntegrationError> {
        let trimmed = location.trim();
        if trimmed.is_empty() {
            return Err(IntegrationError::InvalidInput(
                "La ubicación no puede estar vacía.".to_string(),
            ));
        }

        let mut geo_url = Url::parse(&self.geocode_endpoint)
            .map_err(|e| IntegrationError::InvalidInput(format!("endpoint de geocoding inválido: {e}")))?;
        geo_url
            .query_pairs_mut()
            .append_pair("name", trimmed)
            .append_pair("count", "1")
            .append_pair("language", "es")
            .append_pair("format", "json");

        let geo_body = self
            .fetch_endpoint_text(&geo_url, MAX_JSON_BYTES, "application/json")
            .await?;
        let geo_json: Value = serde_json::from_str(&geo_body)
            .map_err(|e| IntegrationError::Protocol(format!("respuesta JSON de geocoding inválida: {e}")))?;
        let first = geo_json
            .get("results")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .ok_or_else(|| {
                IntegrationError::InvalidInput(format!("No se encontró la ubicación `{trimmed}`."))
            })?;

        let lat = first
            .get("latitude")
            .and_then(Value::as_f64)
            .ok_or_else(|| IntegrationError::Protocol("geocoding sin latitude".to_string()))?;
        let lon = first
            .get("longitude")
            .and_then(Value::as_f64)
            .ok_or_else(|| IntegrationError::Protocol("geocoding sin longitude".to_string()))?;

        let mut label_parts = Vec::new();
        if let Some(name) = first.get("name").and_then(Value::as_str) {
            label_parts.push(name);
        }
        if let Some(admin1) = first
            .get("admin1")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            label_parts.push(admin1);
        }
        if let Some(country) = first
            .get("country")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            label_parts.push(country);
        }
        let location_label = if label_parts.is_empty() {
            trimmed.to_string()
        } else {
            label_parts.join(", ")
        };
        let geo_tz = first
            .get("timezone")
            .and_then(Value::as_str)
            .unwrap_or("UTC");

        let mut forecast_url = Url::parse(&self.forecast_endpoint)
            .map_err(|e| IntegrationError::InvalidInput(format!("endpoint de pronóstico inválido: {e}")))?;
        forecast_url
            .query_pairs_mut()
            .append_pair("latitude", &lat.to_string())
            .append_pair("longitude", &lon.to_string())
            .append_pair(
                "current",
                "temperature_2m,relative_humidity_2m,apparent_temperature,weather_code,wind_speed_10m",
            )
            .append_pair(
                "daily",
                "weather_code,temperature_2m_max,temperature_2m_min,precipitation_sum",
            )
            .append_pair("timezone", "auto")
            .append_pair("forecast_days", "5");

        let forecast_body = self
            .fetch_endpoint_text(&forecast_url, MAX_JSON_BYTES, "application/json")
            .await?;
        let forecast_json: Value = serde_json::from_str(&forecast_body)
            .map_err(|e| IntegrationError::Protocol(format!("respuesta JSON de pronóstico inválida: {e}")))?;

        let current = forecast_json
            .get("current")
            .ok_or_else(|| IntegrationError::Protocol("pronóstico sin objeto `current`".to_string()))?;
        let weather_code = current
            .get("weather_code")
            .and_then(Value::as_i64)
            .unwrap_or(-1);
        let timezone = forecast_json
            .get("timezone")
            .and_then(Value::as_str)
            .unwrap_or(geo_tz)
            .to_string();

        let daily = parse_daily_forecast(forecast_json.get("daily"));

        Ok(WeatherReport {
            location: SafetyGuard::redact(&location_label),
            latitude: lat,
            longitude: lon,
            timezone,
            temperature_c: current
                .get("temperature_2m")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            feels_like_c: current
                .get("apparent_temperature")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            humidity_pct: current
                .get("relative_humidity_2m")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            wind_kmh: current
                .get("wind_speed_10m")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            weather_code,
            description: wmo_description_es(weather_code).to_string(),
            daily,
        })
    }

    async fn fetch_endpoint_text(
        &self,
        url: &Url,
        max_bytes: usize,
        accept: &str,
    ) -> Result<String, IntegrationError> {
        if !self.allow_custom_endpoint_loopback {
            let (_final, body, _truncated) =
                fetch_public_text(url.as_str(), max_bytes, accept, DEFAULT_USER_AGENT).await?;
            return Ok(body);
        }

        // Custom injected endpoints (for offline tests) are still pinned to their own origin
        // and reject non-http(s) schemes and redirects off-origin or to metadata/private IPs.
        if !matches!(url.scheme(), "http" | "https") {
            return Err(IntegrationError::BlockedUrl(format!(
                "unsupported scheme `{}`",
                url.scheme()
            )));
        }
        let expected_origin = origin_key(url);
        let policy = reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error("too many redirects");
            }
            if origin_key(attempt.url()) != expected_origin {
                return attempt.error("cross-origin redirect blocked for custom endpoint");
            }
            attempt.follow()
        });
        let client = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .redirect(policy)
            .build()
            .map_err(|e| IntegrationError::Http(format!("client build failed: {e}")))?;

        let resp = client
            .get(url.clone())
            .header(ACCEPT, accept)
            .header(USER_AGENT, DEFAULT_USER_AGENT)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    IntegrationError::Timeout(HTTP_TIMEOUT.as_secs())
                } else {
                    IntegrationError::Http(e.to_string())
                }
            })?;

        if !resp.status().is_success() {
            return Err(IntegrationError::Http(format!("HTTP {}", resp.status().as_u16())));
        }

        let (body, _truncated) = read_body_capped(resp, max_bytes).await?;
        Ok(body)
    }
}

fn parse_daily_forecast(daily_val: Option<&Value>) -> Vec<DailyForecast> {
    let Some(daily) = daily_val else {
        return Vec::new();
    };
    let Some(times) = daily.get("time").and_then(Value::as_array) else {
        return Vec::new();
    };
    let codes = daily.get("weather_code").and_then(Value::as_array);
    let max_t = daily.get("temperature_2m_max").and_then(Value::as_array);
    let min_t = daily.get("temperature_2m_min").and_then(Value::as_array);
    let precip = daily.get("precipitation_sum").and_then(Value::as_array);

    let len = times.len().min(7);
    let mut out = Vec::with_capacity(len);
    for (i, time_val) in times.iter().enumerate().take(len) {
        let Some(date) = time_val.as_str() else {
            continue;
        };
        let code = codes
            .and_then(|a| a.get(i))
            .and_then(Value::as_i64)
            .unwrap_or(-1);
        out.push(DailyForecast {
            date: date.to_string(),
            weather_code: code,
            description: wmo_description_es(code).to_string(),
            temp_max_c: max_t
                .and_then(|a| a.get(i))
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            temp_min_c: min_t
                .and_then(|a| a.get(i))
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            precipitation_mm: precip
                .and_then(|a| a.get(i))
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        });
    }
    out
}

/// Maps Open-Meteo WMO weather codes to Spanish descriptions.
pub fn wmo_description_es(code: i64) -> &'static str {
    match code {
        0 => "Despejado",
        1 => "Mayormente despejado",
        2 => "Parcialmente nublado",
        3 => "Nublado",
        45 | 48 => "Niebla",
        51 | 53 | 55 => "Llovizna",
        56 | 57 => "Llovizna helada",
        61 => "Lluvia ligera",
        63 => "Lluvia moderada",
        65 => "Lluvia fuerte",
        66 | 67 => "Lluvia helada",
        71 | 73 | 75 | 77 => "Nieve",
        80..=82 => "Chubascos",
        85 | 86 => "Chubascos de nieve",
        95 => "Tormenta eléctrica",
        96 | 99 => "Tormenta eléctrica con granizo",
        _ => "Condición desconocida",
    }
}

struct DdgRegexes {
    anchor: Regex,
    snippet: Regex,
    tags: Regex,
}

fn ddg_regexes() -> &'static DdgRegexes {
    static RE: OnceLock<DdgRegexes> = OnceLock::new();
    RE.get_or_init(|| DdgRegexes {
        anchor: Regex::new(
            r#"(?is)<a\b[^>]*class\s*=\s*["'][^"']*\b(?:result__a|result-link)\b[^"']*["'][^>]*href\s*=\s*["']([^"']+)["'][^>]*>(.*?)</a>|<a\b[^>]*href\s*=\s*["']([^"']+)["'][^>]*class\s*=\s*["'][^"']*\b(?:result__a|result-link)\b[^"']*["'][^>]*>(.*?)</a>"#,
        )
        .expect("valid ddg anchor regex"),
        snippet: Regex::new(
            r#"(?is)<(?:a|div|span)\b[^>]*class\s*=\s*["'][^"']*\b(?:result__snippet|result-snippet)\b[^"']*["'][^>]*>(.*?)</(?:a|div|span)>"#,
        )
        .expect("valid ddg snippet regex"),
        tags: Regex::new(r"(?s)<[^>]+>").expect("valid tag strip regex"),
    })
}

fn parse_duckduckgo_html(html: &str, max_results: usize) -> Vec<SearchResult> {
    let re = ddg_regexes();
    let cleaned = strip_blocked_elements(&strip_html_comments(html));

    let anchors: Vec<(usize, usize, String, String)> = re
        .anchor
        .captures_iter(&cleaned)
        .filter_map(|cap| {
            let full = cap.get(0)?;
            let raw_href = cap
                .get(1)
                .or_else(|| cap.get(3))
                .map(|m| m.as_str())
                .unwrap_or_default();
            let raw_title = cap
                .get(2)
                .or_else(|| cap.get(4))
                .map(|m| m.as_str())
                .unwrap_or_default();
            let url = unwrap_ddg_url(&decode_html_entities(raw_href))?;
            let title = clean_inline_html(raw_title, &re.tags);
            if title.is_empty() {
                return None;
            }
            Some((full.start(), full.end(), url, title))
        })
        .collect();

    let mut results = Vec::new();
    for (idx, (_start, end, url, title)) in anchors.iter().enumerate() {
        if results.len() >= max_results {
            break;
        }
        let next_start = anchors
            .get(idx + 1)
            .map(|(s, _, _, _)| *s)
            .unwrap_or(cleaned.len());
        let window = &cleaned[*end..next_start];
        let snippet = re
            .snippet
            .captures(window)
            .and_then(|c| c.get(1))
            .map(|m| clean_inline_html(m.as_str(), &re.tags))
            .unwrap_or_default();

        results.push(SearchResult {
            title: SafetyGuard::redact(title),
            url: SafetyGuard::redact(url),
            snippet: SafetyGuard::redact(&snippet),
        });
    }

    results
}

fn unwrap_ddg_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else if trimmed.starts_with('/') {
        format!("https://duckduckgo.com{trimmed}")
    } else {
        trimmed.to_string()
    };

    let parsed = Url::parse(&normalized).ok()?;
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if host.ends_with("duckduckgo.com") && parsed.path().starts_with("/l/") {
        let target = parsed
            .query_pairs()
            .find_map(|(k, v)| (k == "uddg").then(|| v.into_owned()))?;
        let target_url = Url::parse(&target).ok()?;
        return matches!(target_url.scheme(), "http" | "https").then(|| target_url.to_string());
    }
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.to_string())
}

fn clean_inline_html(raw: &str, tags_re: &Regex) -> String {
    let stripped = tags_re.replace_all(raw, " ");
    let decoded = decode_html_entities(&stripped);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn looks_like_html(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("<html")
        || lower.contains("<body")
        || lower.contains("<p")
        || lower.contains("<div")
        || lower.contains("<h1")
        || lower.contains("<article")
        || lower.contains("<main")
        || lower.contains("<li")
        || lower.contains("<a ")
}

fn extract_title(html: &str) -> String {
    static TITLE_RE: OnceLock<Regex> = OnceLock::new();
    let re = TITLE_RE
        .get_or_init(|| Regex::new(r"(?is)<title\b[^>]*>(.*?)</title>").expect("valid title regex"));
    re.captures(html)
        .and_then(|c| c.get(1))
        .map(|m| decode_html_entities(m.as_str()))
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

fn strip_html_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 4..];
        if let Some(end) = after_open.find("-->") {
            rest = &after_open[end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn strip_blocked_elements(input: &str) -> String {
    let blocked = ["script", "style", "noscript", "svg", "iframe", "head"];
    let mut current = input.to_string();
    for tag in blocked {
        current = strip_named_element(&current, tag);
    }
    current
}

const MAX_TAG_BYTES: usize = 4096;

fn strip_named_element(input: &str, tag: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let last_gt = input.rfind('>');
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' && last_gt.is_some_and(|gt| i < gt) {
            if let Some((name, is_closing, self_closing, tag_end)) = parse_tag_at(input, i) {
                if !is_closing && name == tag {
                    if self_closing {
                        i = tag_end;
                        continue;
                    }
                    // Scan forward to matching closing tag.
                    let mut j = tag_end;
                    let mut found_end = bytes.len();
                    let scan_limit = last_gt.unwrap_or(0);
                    while j < scan_limit {
                        if bytes[j] == b'<' {
                            if let Some((cname, cis_closing, _, cend)) = parse_tag_at(input, j) {
                                if cis_closing && cname == tag {
                                    found_end = cend;
                                    break;
                                }
                            }
                        }
                        j += 1;
                    }
                    out.push(' ');
                    i = found_end;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().expect("valid utf8");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn render_html_to_markdown(html: &str, base_url: Option<&Url>) -> String {
    let mut out = String::with_capacity(html.len() / 2 + 64);
    let mut link_stack: Vec<Option<String>> = Vec::new();
    let mut link_text_buf = String::new();
    let last_gt = html.rfind('>');
    let mut i = 0;
    let bytes = html.as_bytes();

    while i < bytes.len() {
        if bytes[i] == b'<' && last_gt.is_some_and(|gt| i < gt) {
            if let Some((name, is_closing, _self_closing, tag_end)) = parse_tag_at(html, i) {
                let raw_tag = &html[i..tag_end];
                let target = if !link_stack.is_empty() && name != "a" {
                    &mut link_text_buf
                } else {
                    &mut out
                };

                match name.as_str() {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        if is_closing {
                            target.push_str("\n\n");
                        } else {
                            let level = name.as_bytes()[1].saturating_sub(b'0') as usize;
                            target.push_str("\n\n");
                            for _ in 0..level {
                                target.push('#');
                            }
                            target.push(' ');
                        }
                    }
                    "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "tr"
                    | "ul" | "ol" => {
                        target.push_str("\n\n");
                    }
                    "blockquote" => {
                        if is_closing {
                            target.push_str("\n\n");
                        } else {
                            target.push_str("\n\n> ");
                        }
                    }
                    "pre" => {
                        if is_closing {
                            target.push_str("\n```\n\n");
                        } else {
                            target.push_str("\n\n```\n");
                        }
                    }
                    "br" => target.push('\n'),
                    "li" => {
                        if !is_closing {
                            target.push_str("\n- ");
                        } else {
                            target.push('\n');
                        }
                    }
                    "code" => target.push('`'),
                    "td" | "th" => {
                        if is_closing {
                            target.push_str(" | ");
                        }
                    }
                    "a" => {
                        if !is_closing {
                            if link_stack.is_empty() {
                                link_text_buf.clear();
                            }
                            let href = extract_href(raw_tag)
                                .and_then(|h| resolve_safe_link(&decode_html_entities(&h), base_url));
                            link_stack.push(href);
                        } else if let Some(href_opt) = link_stack.pop() {
                            if link_stack.is_empty() {
                                let label = link_text_buf
                                    .split_whitespace()
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                link_text_buf.clear();
                                if let Some(href) = href_opt {
                                    if !label.is_empty() {
                                        out.push_str(&format!("[{label}]({href})"));
                                    }
                                } else {
                                    out.push_str(&label);
                                }
                            }
                        }
                    }
                    _ => {}
                }

                i = tag_end;
                continue;
            }
        }

        let ch = html[i..].chars().next().expect("valid utf8");
        if !link_stack.is_empty() {
            link_text_buf.push(ch);
        } else {
            out.push(ch);
        }
        i += ch.len_utf8();
    }

    if !link_text_buf.is_empty() {
        out.push_str(&link_text_buf);
    }

    decode_html_entities(&out)
}

/// Parses an HTML opening or closing tag starting at `start` (which must point to `'<'`).
/// Returns `(lowercased_tag_name, is_closing, is_self_closing, end_byte_exclusive)`.
fn parse_tag_at(input: &str, start: usize) -> Option<(String, bool, bool, usize)> {
    let bytes = input.as_bytes();
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let limit = bytes.len().min(start.saturating_add(MAX_TAG_BYTES));
    let mut i = start + 1;
    let is_closing = bytes.get(i) == Some(&b'/');
    if is_closing {
        i += 1;
    }
    let name_start = i;
    while i < limit && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
        i += 1;
    }
    if i == name_start || i >= limit {
        return None;
    }
    let name = input[name_start..i].to_ascii_lowercase();

    let mut quote: Option<u8> = None;
    while i < limit {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'<' {
            // Unquoted `<` indicates a malformed/unclosed tag; abort in O(1) to prevent O(N^2) rescanning.
            return None;
        } else if b == b'>' {
            let mut prev = i.saturating_sub(1);
            while prev > start && bytes[prev].is_ascii_whitespace() {
                prev -= 1;
            }
            let self_closing = !is_closing && bytes.get(prev) == Some(&b'/');
            return Some((name, is_closing, self_closing, i + 1));
        }
        i += 1;
    }

    None
}

fn extract_href(raw_tag: &str) -> Option<String> {
    static HREF_RE: OnceLock<Regex> = OnceLock::new();
    let re = HREF_RE.get_or_init(|| {
        Regex::new(r#"(?is)\bhref\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))"#)
            .expect("valid href regex")
    });
    let cap = re.captures(raw_tag)?;
    cap.get(1)
        .or_else(|| cap.get(2))
        .or_else(|| cap.get(3))
        .map(|m| m.as_str().to_string())
}

fn resolve_safe_link(raw_href: &str, base_url: Option<&Url>) -> Option<String> {
    let trimmed = raw_href.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let parsed = if let Ok(abs) = Url::parse(trimmed) {
        abs
    } else {
        let base = base_url?;
        base.join(trimmed).ok()?
    };
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.to_string())
}

fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.as_bytes().iter().take(13).position(|&b| b == b';') {
            if semi > 0 && semi <= 12 {
                let entity = &after[..semi];
                if let Some(decoded) = decode_single_entity(entity) {
                    out.push_str(&decoded);
                    rest = &after[semi + 1..];
                    continue;
                }
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn decode_single_entity(entity: &str) -> Option<String> {
    if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
        let code = u32::from_str_radix(hex, 16).ok()?;
        return char::from_u32(code).map(|c| c.to_string());
    }
    if let Some(dec) = entity.strip_prefix('#') {
        let code = dec.parse::<u32>().ok()?;
        return char::from_u32(code).map(|c| c.to_string());
    }
    let s = match entity {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        "mdash" => "—",
        "ndash" => "–",
        "hellip" => "…",
        "laquo" => "«",
        "raquo" => "»",
        "copy" => "©",
        "reg" => "®",
        "aacute" => "á",
        "eacute" => "é",
        "iacute" => "í",
        "oacute" => "ó",
        "uacute" => "ú",
        "ntilde" => "ñ",
        "Aacute" => "Á",
        "Eacute" => "É",
        "Iacute" => "Í",
        "Oacute" => "Ó",
        "Uacute" => "Ú",
        "Ntilde" => "Ñ",
        "iquest" => "¿",
        "iexcl" => "¡",
        _ => return None,
    };
    Some(s.to_string())
}

fn normalize_markdown(input: &str) -> String {
    let mut lines = Vec::new();
    let mut blank_run = 0usize;

    for raw_line in input.replace('\r', "").lines() {
        let collapsed = raw_line.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !lines.is_empty() {
                lines.push(String::new());
            }
        } else {
            blank_run = 0;
            lines.push(collapsed);
        }
    }

    lines.join("\n").trim().to_string()
}
