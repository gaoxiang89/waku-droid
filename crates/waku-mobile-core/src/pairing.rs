//! QR pairing URI parser (`narel-pair://v1?url=...&secret=...`) and HTTP
//! `POST /api/pair` client using the same rustls trust policy as the WebSocket.

use std::time::Duration;

use reqwest::StatusCode;
use url::Url;
use waku_gateway_protocol::{PairError, PairRequest, PairResponse};

use crate::error::MobileError;
use crate::tls;
use crate::types::{PairResult, PairingUri};
use crate::url_util::{build_pair_endpoint, validate_https_base_url};

const PAIR_HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Parse and strictly validate a `narel-pair://v1?url=<https_url>&secret=<secret>` QR URI.
///
/// Rejects:
/// - Any scheme other than `narel-pair`
/// - Any version host other than `v1`, or unexpected path/port/credentials/fragment
/// - Non-`https://` gateway URLs (including cleartext `http://` and `ws://`)
/// - Missing, duplicate, empty, or whitespace-only `url` / `secret` query parameters
pub fn parse_pairing_uri(uri: &str) -> Result<PairingUri, MobileError> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return Err(MobileError::invalid_pairing_uri(
            "pairing URI must not be empty",
        ));
    }

    let parsed = Url::parse(trimmed)
        .map_err(|err| MobileError::invalid_pairing_uri(format!("malformed pairing URI: {err}")))?;

    if parsed.scheme() != "narel-pair" {
        return Err(MobileError::invalid_pairing_uri(format!(
            "unsupported pairing URI scheme '{}', expected 'narel-pair'",
            parsed.scheme()
        )));
    }

    if parsed.host_str() != Some("v1") {
        return Err(MobileError::invalid_pairing_uri(format!(
            "unsupported pairing URI version '{}', expected 'v1'",
            parsed.host_str().unwrap_or("")
        )));
    }

    if parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err(MobileError::invalid_pairing_uri(
            "pairing URI must not contain port, credentials, or fragment",
        ));
    }

    if !parsed.path().is_empty() && parsed.path() != "/" {
        return Err(MobileError::invalid_pairing_uri(format!(
            "unexpected pairing URI path '{}'",
            parsed.path()
        )));
    }

    let mut raw_url: Option<String> = None;
    let mut raw_secret: Option<String> = None;

    for (key, value) in parsed.query_pairs() {
        match key.as_ref() {
            "url" => {
                if raw_url.is_some() {
                    return Err(MobileError::invalid_pairing_uri(
                        "duplicate 'url' parameter in pairing URI",
                    ));
                }
                raw_url = Some(value.into_owned());
            }
            "secret" => {
                if raw_secret.is_some() {
                    return Err(MobileError::invalid_pairing_uri(
                        "duplicate 'secret' parameter in pairing URI",
                    ));
                }
                raw_secret = Some(value.into_owned());
            }
            _ => {
                // Ignore unknown forward-compatible query params while still strictly
                // validating required `url` and `secret`.
            }
        }
    }

    let raw_url = raw_url.ok_or_else(|| {
        MobileError::invalid_pairing_uri("pairing URI missing required 'url' parameter")
    })?;
    let secret = raw_secret.ok_or_else(|| {
        MobileError::invalid_pairing_uri("pairing URI missing required 'secret' parameter")
    })?;

    if secret.trim().is_empty() {
        return Err(MobileError::invalid_pairing_uri(
            "pairing URI 'secret' must not be empty",
        ));
    }

    let validated = validate_https_base_url(&raw_url, false)?;
    let normalized_url = validated.as_str().trim_end_matches('/').to_string();

    Ok(PairingUri {
        gateway_url: normalized_url,
        secret,
    })
}

/// Async HTTPS pairing client calling `POST <gateway_url>/api/pair` with NO `Origin` header.
pub async fn pair_gateway_async(
    gateway_url: &str,
    secret: &str,
    device_name: &str,
) -> Result<PairResult, MobileError> {
    pair_gateway_internal(gateway_url, secret, device_name, false).await
}

/// Internal pairing implementation with an optional loopback-only cleartext hook
/// for in-process integration tests (NEVER exposed in the public UniFFI API).
#[doc(hidden)]
pub async fn pair_gateway_internal(
    gateway_url: &str,
    secret: &str,
    device_name: &str,
    allow_insecure_loopback: bool,
) -> Result<PairResult, MobileError> {
    if secret.trim().is_empty() {
        return Err(MobileError::invalid_argument(
            "pairing secret must not be empty",
        ));
    }
    if device_name.trim().is_empty() {
        return Err(MobileError::invalid_argument(
            "device_name must not be empty",
        ));
    }

    let base_url = validate_https_base_url(gateway_url, allow_insecure_loopback)?;
    let normalized_base = base_url.as_str().trim_end_matches('/').to_string();
    let endpoint = build_pair_endpoint(gateway_url, allow_insecure_loopback)?;

    let client = reqwest::Client::builder()
        .use_preconfigured_tls((*tls::shared_client_config(&endpoint)?).clone())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(PAIR_HTTP_TIMEOUT)
        .user_agent(concat!("waku-mobile-core/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| MobileError::network(format!("failed to initialize HTTP client: {err}")))?;

    let payload = PairRequest {
        secret: secret.to_string(),
        device_name: device_name.trim().to_string(),
    };

    // Explicitly do NOT set an `Origin` header: desktop gateway rejects browser
    // `Origin` headers with 403 to prevent CSWSH/CSRF.
    let response = client
        .post(endpoint)
        .json(&payload)
        .send()
        .await
        .map_err(|err| {
            if err.is_timeout() {
                MobileError::timeout(format!("pairing request timed out: {err}"))
            } else {
                MobileError::network(format!("pairing request failed: {err}"))
            }
        })?;

    let status = response.status();
    let body_bytes = response
        .bytes()
        .await
        .map_err(|err| MobileError::network(format!("failed to read pairing response: {err}")))?;

    if status.is_success() {
        let pair_resp: PairResponse = serde_json::from_slice(&body_bytes).map_err(|err| {
            MobileError::protocol(format!("invalid PairResponse JSON from gateway: {err}"))
        })?;
        return Ok(PairResult::from_response(normalized_base, pair_resp));
    }

    if let Ok(pair_err) = serde_json::from_slice::<PairError>(&body_bytes) {
        let retryable = pair_err.retryable || status == StatusCode::TOO_MANY_REQUESTS;
        return Err(MobileError::PairingRejected {
            status_code: status.as_u16(),
            code: pair_err.code,
            detail: pair_err.message,
            retryable,
        });
    }

    let fallback_text = String::from_utf8_lossy(&body_bytes).trim().to_string();
    let detail = if fallback_text.is_empty() {
        status
            .canonical_reason()
            .unwrap_or("pairing rejected")
            .to_string()
    } else {
        fallback_text
    };

    Err(MobileError::PairingRejected {
        status_code: status.as_u16(),
        code: None,
        detail,
        retryable: status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_https_pairing_uri() {
        let parsed = parse_pairing_uri(
            "narel-pair://v1?url=https%3A%2F%2Fnarel.example.com%2F&secret=super-secret-128bit",
        )
        .unwrap();
        assert_eq!(parsed.gateway_url, "https://narel.example.com");
        assert_eq!(parsed.secret, "super-secret-128bit");
    }

    #[test]
    fn parses_valid_https_pairing_uri_with_port_and_prefix() {
        let parsed = parse_pairing_uri(
            "narel-pair://v1?url=https%3A%2F%2Fnarel.example.com%3A8443%2Fgw%2F&secret=abc_123&future=ignored",
        )
        .unwrap();
        assert_eq!(parsed.gateway_url, "https://narel.example.com:8443/gw");
        assert_eq!(parsed.secret, "abc_123");
    }

    #[test]
    fn rejects_cleartext_http_and_ws_urls() {
        let err =
            parse_pairing_uri("narel-pair://v1?url=http%3A%2F%2Fnarel.example.com&secret=abc")
                .unwrap_err();
        assert!(matches!(err, MobileError::InsecureUrl { .. }));

        let err = parse_pairing_uri("narel-pair://v1?url=http%3A%2F%2F127.0.0.1:17420&secret=abc")
            .unwrap_err();
        assert!(matches!(err, MobileError::InsecureUrl { .. }));

        let err = parse_pairing_uri("narel-pair://v1?url=ws%3A%2F%2Fnarel.example.com&secret=abc")
            .unwrap_err();
        assert!(matches!(err, MobileError::InsecureUrl { .. }));
    }

    #[test]
    fn rejects_missing_empty_duplicate_or_malformed_params() {
        assert!(matches!(
            parse_pairing_uri(""),
            Err(MobileError::InvalidPairingUri { .. })
        ));
        assert!(matches!(
            parse_pairing_uri("https://narel.example.com"),
            Err(MobileError::InvalidPairingUri { .. })
        ));
        assert!(matches!(
            parse_pairing_uri("narel-pair://v2?url=https%3A%2F%2Fnarel.example.com&secret=abc"),
            Err(MobileError::InvalidPairingUri { .. })
        ));
        assert!(matches!(
            parse_pairing_uri(
                "narel-pair://v1/extra?url=https%3A%2F%2Fnarel.example.com&secret=abc"
            ),
            Err(MobileError::InvalidPairingUri { .. })
        ));
        assert!(matches!(
            parse_pairing_uri("narel-pair://v1?url=https%3A%2F%2Fnarel.example.com"),
            Err(MobileError::InvalidPairingUri { .. })
        ));
        assert!(matches!(
            parse_pairing_uri("narel-pair://v1?secret=abc"),
            Err(MobileError::InvalidPairingUri { .. })
        ));
        assert!(matches!(
            parse_pairing_uri("narel-pair://v1?url=https%3A%2F%2Fnarel.example.com&secret="),
            Err(MobileError::InvalidPairingUri { .. })
        ));
        assert!(matches!(
            parse_pairing_uri("narel-pair://v1?url=https%3A%2F%2Fnarel.example.com&secret=%20%20"),
            Err(MobileError::InvalidPairingUri { .. })
        ));
        assert!(matches!(
            parse_pairing_uri(
                "narel-pair://v1?url=https%3A%2F%2Fa.com&url=https%3A%2F%2Fb.com&secret=abc"
            ),
            Err(MobileError::InvalidPairingUri { .. })
        ));
        assert!(matches!(
            parse_pairing_uri(
                "narel-pair://v1?url=https%3A%2F%2Fnarel.example.com&secret=a&secret=b"
            ),
            Err(MobileError::InvalidPairingUri { .. })
        ));
        assert!(matches!(
            parse_pairing_uri(
                "narel-pair://v1?url=https%3A%2F%2Fuser:pass@narel.example.com&secret=a"
            ),
            Err(MobileError::InvalidPairingUri { .. })
        ));
    }
}
