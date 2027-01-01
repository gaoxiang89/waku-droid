//! Strict HTTPS / WSS URL validation and normalization.
//!
//! Public entrypoints ALWAYS reject cleartext `http://` and `ws://`.
//! Only the internal `allow_insecure_loopback` flag (used exclusively by
//! loopback integration tests and never exposed via UniFFI) permits
//! `http://` / `ws://` targeting loopback hosts (`127.0.0.1`, `::1`, `localhost`).

use std::net::IpAddr;

use url::{Host, Url};

use crate::error::MobileError;

/// Returns `true` if `url` points strictly at a loopback host.
pub(crate) fn is_loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        None => false,
    }
}

/// Validate a gateway base URL intended for HTTP pairing (`https://...`).
///
/// Normalizes trailing slashes away so callers can append `/api/pair` cleanly.
pub(crate) fn validate_https_base_url(
    raw: &str,
    allow_insecure_loopback: bool,
) -> Result<Url, MobileError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MobileError::invalid_pairing_uri(
            "gateway URL must not be empty",
        ));
    }

    let mut url = Url::parse(trimmed)
        .map_err(|err| MobileError::invalid_pairing_uri(format!("malformed gateway URL: {err}")))?;

    match url.scheme() {
        "https" => {}
        "http" if allow_insecure_loopback && is_loopback_url(&url) => {}
        other => {
            return Err(MobileError::insecure_url(format!(
                "gateway pairing URL must use https:// (got {other}://)"
            )));
        }
    }

    validate_common_url_constraints(&url)?;
    strip_trailing_slashes(&mut url);
    Ok(url)
}

/// Build the full `POST /api/pair` endpoint URL from a validated base URL.
pub(crate) fn build_pair_endpoint(
    raw_base_url: &str,
    allow_insecure_loopback: bool,
) -> Result<Url, MobileError> {
    let mut url = validate_https_base_url(raw_base_url, allow_insecure_loopback)?;
    let path = url.path().trim_end_matches('/');
    let new_path = if path.ends_with("/api/pair") {
        path.to_string()
    } else if path.is_empty() {
        "/api/pair".to_string()
    } else {
        format!("{path}/api/pair")
    };
    url.set_path(&new_path);
    Ok(url)
}

/// Validate and normalize a gateway URL into a WebSocket `wss://.../ws` URL.
///
/// Accepts `https://...` or `wss://...` in production. Rejects `http://`,
/// `ws://`, and all other schemes unless `allow_insecure_loopback` is set AND
/// the host is loopback.
pub(crate) fn build_ws_endpoint(
    raw_url: &str,
    allow_insecure_loopback: bool,
) -> Result<Url, MobileError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(MobileError::invalid_argument(
            "gateway URL must not be empty",
        ));
    }

    let mut url = Url::parse(trimmed)
        .map_err(|err| MobileError::invalid_argument(format!("malformed gateway URL: {err}")))?;

    let target_scheme = match url.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" if allow_insecure_loopback && is_loopback_url(&url) => "ws",
        other => {
            return Err(MobileError::insecure_url(format!(
                "gateway WebSocket URL must use https:// or wss:// (got {other}://)"
            )));
        }
    };

    validate_common_url_constraints(&url)?;
    url.set_scheme(target_scheme)
        .map_err(|()| MobileError::invalid_argument("failed to convert gateway URL scheme"))?;

    let path = url.path().trim_end_matches('/');
    let new_path = if path.ends_with("/ws") {
        path.to_string()
    } else if path.is_empty() {
        "/ws".to_string()
    } else {
        format!("{path}/ws")
    };
    url.set_path(&new_path);
    Ok(url)
}

fn validate_common_url_constraints(url: &Url) -> Result<(), MobileError> {
    if !url.has_host() || url.host_str().is_none_or(|h| h.is_empty()) {
        return Err(MobileError::invalid_pairing_uri(
            "gateway URL must include a host",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(MobileError::invalid_pairing_uri(
            "gateway URL must not embed credentials",
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(MobileError::invalid_pairing_uri(
            "gateway URL must not contain query parameters or fragments",
        ));
    }
    Ok(())
}

fn strip_trailing_slashes(url: &mut Url) {
    let trimmed = url.path().trim_end_matches('/').to_string();
    url.set_path(&trimmed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_base_and_ws_normalization() {
        let base = validate_https_base_url("https://narel.example.com/", false).unwrap();
        assert_eq!(base.as_str(), "https://narel.example.com/");

        let pair = build_pair_endpoint("https://narel.example.com/prefix/", false).unwrap();
        assert_eq!(pair.as_str(), "https://narel.example.com/prefix/api/pair");

        let ws = build_ws_endpoint("https://narel.example.com", false).unwrap();
        assert_eq!(ws.as_str(), "wss://narel.example.com/ws");

        let ws_existing = build_ws_endpoint("wss://narel.example.com:8443/gw/ws", false).unwrap();
        assert_eq!(ws_existing.as_str(), "wss://narel.example.com:8443/gw/ws");
    }

    #[test]
    fn rejects_cleartext_http_and_ws_by_default() {
        assert!(matches!(
            validate_https_base_url("http://narel.example.com", false),
            Err(MobileError::InsecureUrl { .. })
        ));
        assert!(matches!(
            validate_https_base_url("http://127.0.0.1:17420", false),
            Err(MobileError::InsecureUrl { .. })
        ));
        assert!(matches!(
            build_ws_endpoint("ws://narel.example.com/ws", false),
            Err(MobileError::InsecureUrl { .. })
        ));
        assert!(matches!(
            build_ws_endpoint("ws://127.0.0.1:17420/ws", false),
            Err(MobileError::InsecureUrl { .. })
        ));
    }

    #[test]
    fn loopback_override_still_rejects_non_loopback_cleartext() {
        assert!(build_ws_endpoint("ws://127.0.0.1:17420/ws", true).is_ok());
        assert!(build_ws_endpoint("http://[::1]:17420", true).is_ok());
        assert!(matches!(
            build_ws_endpoint("ws://192.168.1.10:17420/ws", true),
            Err(MobileError::InsecureUrl { .. })
        ));
        assert!(matches!(
            build_pair_endpoint("http://example.com", true),
            Err(MobileError::InsecureUrl { .. })
        ));
    }
}
