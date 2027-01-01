//! Pure-Rust TLS setup (`rustls` + `ring` + `webpki-roots`).
//!
//! Ensures zero OpenSSL / C-library TLS dependencies when cross-compiling for
//! `aarch64-linux-android` or iOS targets.

use std::sync::{Arc, Once, OnceLock};

use rustls::{ClientConfig, RootCertStore};

static INSTALL_CRYPTO_PROVIDER: Once = Once::new();
static RUSTLS_CLIENT_CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();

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

/// Shared `rustls::ClientConfig` backed by `webpki-roots` and `ring`.
pub(crate) fn shared_client_config() -> Arc<ClientConfig> {
    ensure_crypto_provider();
    RUSTLS_CLIENT_CONFIG
        .get_or_init(|| {
            let mut root_store = RootCertStore::empty();
            root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let config = ClientConfig::builder_with_provider(Arc::new(ring_provider()))
                .with_safe_default_protocol_versions()
                .expect("ring provider supports default TLS protocol versions")
                .with_root_certificates(root_store)
                .with_no_client_auth();
            Arc::new(config)
        })
        .clone()
}
