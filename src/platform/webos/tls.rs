//! TLS configuration for LG webOS 3.5 using bundled Mozilla/webpki roots.
//!
//! webOS 3.5 ships an outdated `/etc/ssl/certs` bundle (including expired
//! `DST Root CA X3`), so we build `rustls::ClientConfig` directly over
//! `webpki_roots::TLS_SERVER_ROOTS` with `ring::default_provider()`.

use std::sync::Arc;

/// Returns a `rustls::RootCertStore` populated from `webpki_roots::TLS_SERVER_ROOTS`.
pub fn root_cert_store() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    roots
}

/// Builds a `rustls::ClientConfig` backed by `ring` and `webpki-roots`.
pub fn client_config() -> rustls::ClientConfig {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports TLS 1.2 and 1.3")
        .with_root_certificates(root_cert_store())
        .with_no_client_auth()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webpki_root_store_is_populated() {
        let store = root_cert_store();
        assert!(!store.is_empty(), "webpki-roots must provide root CAs");
    }

    #[test]
    fn tls_client_config_builds_cleanly() {
        let _config = client_config();
    }
}
