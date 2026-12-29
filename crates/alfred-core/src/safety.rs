use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::OnceLock;

use regex::{Captures, Regex};
use thiserror::Error;
use url::{Host, Url};

/// Errors returned by [`SafetyGuard`] URL validation.
#[derive(Debug, Error)]
pub enum SafetyError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("blocked non-public URL: {0}")]
    BlockedUrl(String),
}

/// Secret redaction and SSRF protection guard.
pub struct SafetyGuard;

struct RedactPatterns {
    private_key: Regex,
    jwt: Regex,
    api_keys: Regex,
    auth_header: Regex,
    cookie_header: Regex,
    kv_secret: Regex,
    otp: Regex,
    query_secret: Regex,
    card_candidate: Regex,
}

fn patterns() -> &'static RedactPatterns {
    static PATTERNS: OnceLock<RedactPatterns> = OnceLock::new();
    PATTERNS.get_or_init(|| RedactPatterns {
        private_key: Regex::new(
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        )
        .expect("valid private_key regex"),
        jwt: Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b")
            .expect("valid jwt regex"),
        api_keys: Regex::new(
            r"\b(?:(?:sk|rk|pk)-[A-Za-z0-9_-]{12,}|gsk_[A-Za-z0-9_-]{12,}|nvapi-[A-Za-z0-9_-]{12,}|AIza[0-9A-Za-z_-]{20,}|(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[0-9A-Z]{16}|xox[baprs]-[0-9A-Za-z-]{10,})\b",
        )
        .expect("valid api_keys regex"),
        auth_header: Regex::new(r"(?im)\b(Authorization)\s*:\s*([^\r\n]+)")
            .expect("valid auth_header regex"),
        cookie_header: Regex::new(r"(?im)\b(Cookie)\s*:\s*([^\r\n]+)")
            .expect("valid cookie_header regex"),
        kv_secret: Regex::new(
            r"(?i)\b(password|passwd|pin|secret|api_key|apikey)\s*([:=])\s*([^\s,;]+)",
        )
        .expect("valid kv_secret regex"),
        otp: Regex::new(
            r"(?i)\b((?:OTP|verification\s+code|c[oó]digo(?:\s+de\s+verificaci[oó]n)?)\s*(?:is|es|:)?\s*)(\d{4,8})\b",
        )
        .expect("valid otp regex"),
        query_secret: Regex::new(
            r"(?i)([?&](?:token|api_key|apikey|secret|password|access_token|auth|key)=)([^&\s]+)",
        )
        .expect("valid query_secret regex"),
        card_candidate: Regex::new(r"\b(?:\d[ -]*){13,19}\b")
            .expect("valid card_candidate regex"),
    })
}

impl SafetyGuard {
    /// Redacts common secrets, credentials, OTPs, headers, and Luhn-valid card numbers.
    pub fn redact(text: &str) -> String {
        Self::redact_with_secrets(text, &[])
    }

    /// Redacts common secret patterns plus any exact `extra_secrets` values.
    pub fn redact_with_secrets(text: &str, extra_secrets: &[String]) -> String {
        let p = patterns();

        let mut out = p
            .private_key
            .replace_all(text, "[REDACTED_PRIVATE_KEY]")
            .into_owned();
        out = p.jwt.replace_all(&out, "[REDACTED_JWT]").into_owned();
        out = p.api_keys.replace_all(&out, "[REDACTED_KEY]").into_owned();
        out = p
            .auth_header
            .replace_all(&out, "$1: [REDACTED]")
            .into_owned();
        out = p
            .cookie_header
            .replace_all(&out, "$1: [REDACTED]")
            .into_owned();
        out = p
            .query_secret
            .replace_all(&out, "${1}[REDACTED]")
            .into_owned();
        out = p
            .kv_secret
            .replace_all(&out, "$1$2 [REDACTED]")
            .into_owned();
        out = p.otp.replace_all(&out, "${1}[REDACTED_OTP]").into_owned();

        out = p
            .card_candidate
            .replace_all(&out, |caps: &Captures| {
                let matched = &caps[0];
                let digits: String = matched.chars().filter(|c| c.is_ascii_digit()).collect();
                if (13..=19).contains(&digits.len()) && luhn_valid(&digits) {
                    "[REDACTED_CARD]".to_string()
                } else {
                    matched.to_string()
                }
            })
            .into_owned();

        let mut secrets: Vec<&str> = extra_secrets
            .iter()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .collect();
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        for secret in secrets {
            if out.contains(secret) {
                out = out.replace(secret, "[REDACTED_SECRET]");
            }
        }

        out
    }

    /// Returns `true` if a key name or text snippet appears to represent or contain a secret.
    pub fn looks_secret(name_or_text: &str) -> bool {
        let tokens = tokenize_identifier(name_or_text);
        let suspicious_tokens = [
            "secret",
            "secrets",
            "token",
            "tokens",
            "password",
            "passwords",
            "passwd",
            "apikey",
            "credential",
            "credentials",
            "auth",
            "pin",
            "pins",
        ];
        if tokens
            .iter()
            .any(|tok| suspicious_tokens.contains(&tok.as_str()))
            || tokens.windows(2).any(|w| {
                matches!(
                    (w[0].as_str(), w[1].as_str()),
                    ("api", "key") | ("private", "key")
                )
            })
        {
            return true;
        }
        Self::redact(name_or_text) != name_or_text
    }

    /// Returns `true` if `ip` is globally routable (not loopback, private, link-local,
    /// CGNAT, multicast, broadcast, unspecified, or IPv4-mapped non-public).
    pub fn is_public_ip(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(v4) => !is_blocked_ipv4(v4),
            IpAddr::V6(v6) => !is_blocked_ipv6(v6),
        }
    }

    /// Validates that `raw` is a public `http` or `https` URL and does not target
    /// localhost, internal domains, loopback, link-local/metadata, or private IP ranges.
    pub fn validate_public_url(raw: &str) -> Result<Url, SafetyError> {
        let url = Url::parse(raw).map_err(|e| SafetyError::InvalidUrl(e.to_string()))?;
        match url.scheme() {
            "http" | "https" => {}
            scheme => {
                return Err(SafetyError::BlockedUrl(format!(
                    "unsupported scheme `{scheme}`"
                )))
            }
        }

        let host = url
            .host()
            .ok_or_else(|| SafetyError::InvalidUrl("missing host".to_string()))?;

        match host {
            Host::Domain(domain) => {
                let d = domain.trim_end_matches('.').to_ascii_lowercase();
                if d.is_empty()
                    || d == "localhost"
                    || d.ends_with(".localhost")
                    || d.ends_with(".local")
                    || d.ends_with(".internal")
                {
                    return Err(SafetyError::BlockedUrl(format!(
                        "blocked internal domain `{domain}`"
                    )));
                }
            }
            Host::Ipv4(ip) => {
                if !Self::is_public_ip(IpAddr::V4(ip)) {
                    return Err(SafetyError::BlockedUrl(format!(
                        "blocked private/special IPv4 `{ip}`"
                    )));
                }
            }
            Host::Ipv6(ip) => {
                if !Self::is_public_ip(IpAddr::V6(ip)) {
                    return Err(SafetyError::BlockedUrl(format!(
                        "blocked private/special IPv6 `{ip}`"
                    )));
                }
            }
        }

        Ok(url)
    }
}

fn luhn_valid(digits: &str) -> bool {
    let mut sum = 0u32;
    let mut double = false;
    for ch in digits.chars().rev() {
        let Some(mut d) = ch.to_digit(10) else {
            return false;
        };
        if double {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
        double = !double;
    }
    sum.is_multiple_of(10)
}

fn tokenize_identifier(input: &str) -> Vec<String> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();

    for (i, &ch) in chars.iter().enumerate() {
        if !ch.is_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }

        if !current.is_empty() {
            let prev = chars[i - 1];
            let next = chars.get(i + 1).copied();
            let boundary = ((prev.is_lowercase() || prev.is_ascii_digit()) && ch.is_uppercase())
                || (prev.is_uppercase()
                    && ch.is_uppercase()
                    && next.is_some_and(|n| n.is_lowercase()));
            if boundary {
                tokens.push(std::mem::take(&mut current));
            }
        }

        for lc in ch.to_lowercase() {
            current.push(lc);
        }
    }

    if !current.is_empty() {
        tokens.push(current);
    }

    tokens
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_loopback() // 127.0.0.0/8
        || ip.is_private() // 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16
        || ip.is_link_local() // 169.254.0.0/16
        || ip.is_multicast() // 224.0.0.0/4
        || ip.is_broadcast() // 255.255.255.255
        || octets[0] == 0 // 0.0.0.0/8
        || (octets[0] == 100 && (64..=127).contains(&octets[1])) // CGNAT 100.64.0.0/10
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(mapped);
    }
    let segs = ip.segments();
    ip.is_loopback() // ::1
        || ip.is_unspecified() // ::
        || ip.is_multicast() // ff00::/8
        || (segs[0] & 0xfe00) == 0xfc00 // fc00::/7 (unique local)
        || (segs[0] & 0xffc0) == 0xfe80 // fe80::/10 (link-local)
}
