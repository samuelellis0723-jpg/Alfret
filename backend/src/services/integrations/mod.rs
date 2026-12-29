pub mod calendar;
pub mod gmail;
pub mod web;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use alfred_core::{SafetyError, SafetyGuard};
use reqwest::header::{ACCEPT, LOCATION, USER_AGENT};
use thiserror::Error;
use url::{Host, Url};

pub use calendar::{CalendarClient, CalendarEvent};
pub use gmail::{EmailSummary, GmailClient};
pub use web::{DailyForecast, FetchedPage, SearchResult, WeatherReport, WebTools};

pub(crate) const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const MAX_REDIRECTS: usize = 5;
pub(crate) const DEFAULT_USER_AGENT: &str = "AlfredAssistant/0.1 (+https://localhost)";

/// Errors returned by web, weather, Gmail, and Calendar integrations.
#[derive(Debug, Error)]
pub enum IntegrationError {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("blocked URL: {0}")]
    BlockedUrl(String),
    #[error("action not approved or mismatched kind: {0}")]
    InvalidAction(String),
    #[error("integration not configured: {0}")]
    NotConfigured(String),
    #[error("HTTP error: {0}")]
    Http(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("operation timed out after {0}s")]
    Timeout(u64),
}

impl From<SafetyError> for IntegrationError {
    fn from(err: SafetyError) -> Self {
        match err {
            SafetyError::BlockedUrl(msg) => Self::BlockedUrl(msg),
            SafetyError::InvalidUrl(msg) => Self::InvalidInput(msg),
        }
    }
}

/// Fetches a public HTTP(S) resource with SSRF validation, DNS pinning, manual
/// per-hop redirect validation, timeout, and a hard streaming byte limit.
///
/// Returns `(final_url, decoded_body, truncated)`.
pub(crate) async fn fetch_public_text(
    raw_url: &str,
    max_bytes: usize,
    accept: &str,
    user_agent: &str,
) -> Result<(String, String, bool), IntegrationError> {
    let mut current_url = SafetyGuard::validate_public_url(raw_url.trim())?;

    for hop in 0..=MAX_REDIRECTS {
        let (resolved_domain, resolved_addrs) = resolve_public_addrs(&current_url).await?;
        let mut builder = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .dns_resolver(Arc::new(PublicDnsResolver))
            .redirect(reqwest::redirect::Policy::none());
        if let Some(ref domain) = resolved_domain {
            builder = builder.resolve_to_addrs(domain, &resolved_addrs);
        }
        let client = builder
            .build()
            .map_err(|e| IntegrationError::Http(format!("client build failed: {e}")))?;

        let resp = client
            .get(current_url.clone())
            .header(ACCEPT, accept)
            .header(USER_AGENT, user_agent)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    IntegrationError::Timeout(HTTP_TIMEOUT.as_secs())
                } else {
                    IntegrationError::Http(e.to_string())
                }
            })?;

        let status = resp.status();
        if status.is_redirection() {
            if hop >= MAX_REDIRECTS {
                return Err(IntegrationError::Http("demasiadas redirecciones".to_string()));
            }
            let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()) else {
                return Err(IntegrationError::Http(format!(
                    "redirección HTTP {} sin cabecera Location",
                    status.as_u16()
                )));
            };
            let next = current_url
                .join(loc.trim())
                .map_err(|e| IntegrationError::InvalidInput(format!("redirección inválida: {e}")))?;
            current_url = SafetyGuard::validate_public_url(next.as_str())?;
            continue;
        }

        if !status.is_success() {
            return Err(IntegrationError::Http(format!("HTTP {}", status.as_u16())));
        }

        let (body, truncated) = read_body_capped(resp, max_bytes).await?;
        return Ok((current_url.to_string(), body, truncated));
    }

    Err(IntegrationError::Http("demasiadas redirecciones".to_string()))
}

pub(crate) async fn read_body_capped(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<(String, bool), IntegrationError> {
    let mut buf = Vec::with_capacity(max_bytes.min(16 * 1024));
    let mut truncated = false;

    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        if e.is_timeout() {
            IntegrationError::Timeout(HTTP_TIMEOUT.as_secs())
        } else {
            IntegrationError::Http(e.to_string())
        }
    })? {
        let remaining = max_bytes.saturating_sub(buf.len());
        if remaining == 0 {
            truncated = true;
            break;
        }
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }

    Ok((String::from_utf8_lossy(&buf).into_owned(), truncated))
}

pub(crate) async fn resolve_public_addrs(
    url: &Url,
) -> Result<(Option<String>, Vec<SocketAddr>), IntegrationError> {
    let host = url
        .host()
        .ok_or_else(|| IntegrationError::InvalidInput("missing host".to_string()))?;
    let port = url.port_or_known_default().unwrap_or(80);
    match host {
        Host::Ipv4(ip) => {
            let addr = IpAddr::V4(ip);
            if !SafetyGuard::is_public_ip(addr) {
                return Err(IntegrationError::BlockedUrl(format!(
                    "blocked private/special IPv4 `{ip}`"
                )));
            }
            Ok((None, vec![SocketAddr::new(addr, port)]))
        }
        Host::Ipv6(ip) => {
            let addr = IpAddr::V6(ip);
            if !SafetyGuard::is_public_ip(addr) {
                return Err(IntegrationError::BlockedUrl(format!(
                    "blocked private/special IPv6 `{ip}`"
                )));
            }
            Ok((None, vec![SocketAddr::new(addr, port)]))
        }
        Host::Domain(domain) => {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((domain, port))
                .await
                .map_err(|e| IntegrationError::Http(format!("DNS lookup failed for `{domain}`: {e}")))?
                .collect();
            if addrs.is_empty() {
                return Err(IntegrationError::Http(format!(
                    "DNS lookup returned no addresses for `{domain}`"
                )));
            }
            for addr in &addrs {
                if !SafetyGuard::is_public_ip(addr.ip()) {
                    return Err(IntegrationError::BlockedUrl(format!(
                        "domain `{domain}` resolved to non-public IP `{}`",
                        addr.ip()
                    )));
                }
            }
            Ok((Some(domain.to_string()), addrs))
        }
    }
}

struct PublicDnsResolver;

impl reqwest::dns::Resolve for PublicDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .collect();
            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("DNS lookup returned no addresses for `{host}`"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            for addr in &addrs {
                if !SafetyGuard::is_public_ip(addr.ip()) {
                    return Err(Box::new(SafetyError::BlockedUrl(format!(
                        "domain `{host}` resolved to non-public IP `{}`",
                        addr.ip()
                    ))) as Box<dyn std::error::Error + Send + Sync>);
                }
            }
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

pub(crate) fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> (String, bool) {
    if s.len() <= max_bytes {
        return (s.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_string(), true)
}

pub(crate) fn origin_key(url: &Url) -> (String, String, Option<u16>) {
    (
        url.scheme().to_ascii_lowercase(),
        url.host_str().unwrap_or_default().to_ascii_lowercase(),
        url.port_or_known_default(),
    )
}
