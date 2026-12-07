use std::sync::{Arc, OnceLock};

use rustls::ClientConfig;
use rustls_platform_verifier::BuilderVerifierExt;

static TLS_CONFIG: OnceLock<rustls::ClientConfig> = OnceLock::new();

pub fn tls_config() -> ClientConfig {
    TLS_CONFIG
        .get_or_init(|| {
            // rustls uses the `aws_lc_rs` provider by default
            // This only errors if the default provider has already
            // been installed. We can ignore this `Result`.
            rustls::crypto::aws_lc_rs::default_provider()
                .install_default()
                .ok();

            let builder = ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .expect("AWS-LC supports the default TLS protocol versions");

            builder
                .clone()
                .with_platform_verifier()
                .unwrap_or_else(|error| {
                    log::error!(
                        "failed to load platform TLS certificate verifier, falling back to bundled webpki roots: {error}"
                    );
                    builder.with_root_certificates(rustls::RootCertStore {
                        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
                    })
                })
                .with_no_client_auth()
        })
        .clone()
}

#[cfg(test)]
mod tests {
    #[test]
    fn prefers_hybrid_post_quantum_key_exchange() {
        let config = super::tls_config();
        let preferred_group = config
            .crypto_provider()
            .kx_groups
            .first()
            .map(|group| group.name());
        assert_eq!(preferred_group, Some(rustls::NamedGroup::X25519MLKEM768));
    }
}
