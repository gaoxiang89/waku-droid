//! Shared rustls trust policy for both pairing and WebSocket connections.
//!
//! Ensures zero OpenSSL / C-library TLS dependencies when cross-compiling for
//! `aarch64-linux-android` or iOS targets.

use std::sync::{Arc, Once, OnceLock};

use rustls::{ClientConfig, RootCertStore};
use url::Url;

use crate::MobileError;

static INSTALL_CRYPTO_PROVIDER: Once = Once::new();
static TRUST: OnceLock<GatewayTrust> = OnceLock::new();

struct GatewayTrust {
    system: Arc<ClientConfig>,
    private: Option<(String, Arc<ClientConfig>)>,
}

/// Install the `ring` crypto provider for `rustls` once per process.
///
/// We intentionally use `ring` instead of `aws-lc-rs` so Android NDK
/// cross-compilation requires zero CMake / OpenSSL native dependencies.
#[allow(deprecated)]
fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

pub(crate) fn ensure_crypto_provider() {
    INSTALL_CRYPTO_PROVIDER.call_once(|| {
        let _ = ring_provider().install_default();
    });
}

fn client_config(roots: RootCertStore) -> Arc<ClientConfig> {
    ensure_crypto_provider();
    Arc::new(
        ClientConfig::builder_with_provider(Arc::new(ring_provider()))
            .with_safe_default_protocol_versions()
            .expect("ring supports default TLS protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

fn parse_roots(certs: Vec<Vec<u8>>) -> Result<RootCertStore, MobileError> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(certs.into_iter().map(Into::into));
    if roots.is_empty() {
        return Err(MobileError::invalid_argument("no valid TLS trust anchors"));
    }
    Ok(roots)
}

/// Install platform DER trust anchors before opening any connection. An optional
/// private CA replaces, rather than extends, public trust for one exact host.
#[uniffi::export]
pub fn configure_gateway_trust(
    system_roots: Vec<Vec<u8>>,
    private_host: Option<String>,
    private_ca: Option<Vec<u8>>,
) -> Result<(), MobileError> {
    let private = match (private_host, private_ca) {
        (None, None) => None,
        (Some(host), Some(ca)) => {
            let host = url::Host::parse(&host)
                .map_err(|_| MobileError::invalid_argument("invalid private CA host"))?;
            Some((host.to_string(), client_config(parse_roots(vec![ca])?)))
        }
        _ => {
            return Err(MobileError::invalid_argument(
                "private CA and host must be configured together",
            ));
        }
    };
    TRUST
        .set(GatewayTrust {
            system: client_config(parse_roots(system_roots)?),
            private,
        })
        .map_err(|_| MobileError::invalid_argument("gateway trust is already initialized"))
}

pub(crate) fn shared_client_config(url: &Url) -> Result<Arc<ClientConfig>, MobileError> {
    #[cfg(target_os = "android")]
    let trust = TRUST
        .get()
        .ok_or_else(|| MobileError::network("Android trust store not initialized"))?;
    #[cfg(not(target_os = "android"))]
    let trust = TRUST.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        GatewayTrust {
            system: client_config(roots),
            private: None,
        }
    });
    if let Some((host, config)) = &trust.private
        && url.host_str() == Some(host.as_str())
    {
        return Ok(config.clone());
    }
    Ok(trust.system.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_invalid_platform_trust_is_not_accepted() {
        assert!(parse_roots(vec![]).is_err());
        assert!(parse_roots(vec![vec![1, 2, 3]]).is_err());
        assert!(configure_gateway_trust(vec![], Some("example.org".into()), None).is_err());
    }
}
