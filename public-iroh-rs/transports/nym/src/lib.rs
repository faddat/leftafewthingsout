//! Nym-only Iroh endpoint construction. Calling `bind` connects to the mixnet.
use iroh::{
    Endpoint, SecretKey,
    endpoint::{NetReportConfig, PortmapperConfig, presets},
};
use iroh_nym_transport::NymUserTransport;
use nym_sdk::mixnet::MixnetClient;
use std::{error::Error, sync::Arc};

/// Connect to Nym and bind an endpoint without IP, relay or discovery fallback.
/// The Nym client is ephemeral: callers must redistribute the custom address
/// after restarting, even if they reuse the Iroh identity key.
pub async fn bind(key: SecretKey, alpns: Vec<Vec<u8>>) -> Result<Endpoint, Box<dyn Error>> {
    let client = MixnetClient::connect_new().await?;
    let transport = Arc::new(NymUserTransport::new(client));
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(key)
        .alpns(alpns)
        .clear_ip_transports()
        .clear_relay_transports()
        .clear_address_lookup()
        .portmapper_config(PortmapperConfig::Disabled)
        .net_report_config(NetReportConfig::minimal())
        .add_custom_transport(transport)
        .bind()
        .await?;
    Ok(endpoint)
}
