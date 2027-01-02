//! Tor-only endpoint construction. No normal Iroh IP or relay fallback is enabled.

use std::{error::Error, time::Duration};

/// Bind an endpoint through a local Tor daemon on SOCKS 9050 and control 9051.
///
/// Both peers must support the Tor custom transport. Tor failures are returned;
/// this function never retries with an ordinary Iroh endpoint. The caller must
/// keep all unrelated application traffic under its own network policy.
pub async fn bind(
    key: iroh::SecretKey,
    alpns: Vec<Vec<u8>>,
) -> Result<iroh::Endpoint, Box<dyn Error>> {
    tokio::time::timeout(Duration::from_secs(30), async move {
        let transport = iroh_tor_transport::TorCustomTransport::builder()
            .build(key.clone())
            .await?;
        // The Tor preset installs only Tor's deterministic onion lookup. Clear
        // native transports again after applying it so no preset defaults can
        // accidentally restore IP or ordinary relay connectivity.
        let endpoint = iroh::Endpoint::builder(transport.preset())
            .secret_key(key)
            .alpns(alpns)
            .clear_ip_transports()
            .clear_relay_transports()
            .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
            .net_report_config(iroh::endpoint::NetReportConfig::minimal())
            .bind()
            .await?;
        Ok::<_, Box<dyn Error>>(endpoint)
    })
    .await?
}
