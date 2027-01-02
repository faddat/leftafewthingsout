//! BLE-only endpoint adapter. Binding explicitly activates Bluetooth discovery
//! and advertising; callers must obtain platform permissions beforehand.
//!
//! No IP sockets, public address lookup, relay fallback or port mapping are
//! configured. Both peers need a compatible BLE transport and matching ALPN.

use iroh::endpoint::{NetReportConfig, PortmapperConfig, presets};
use iroh::{Endpoint, SecretKey};
use iroh_ble_transport::BleTransport;

/// Bind an Iroh 1.7 endpoint exclusively over the experimental BLE transport.
///
/// The caller supplies its existing identity and application protocols. Keep
/// the returned endpoint alive and call `Endpoint::close` during shutdown.
/// Hardware validation requires two separate BLE-capable devices.
pub async fn bind(
    key: SecretKey,
    alpns: Vec<Vec<u8>>,
) -> Result<Endpoint, Box<dyn std::error::Error>> {
    let ble = BleTransport::builder().build(key.public()).await?;
    let endpoint = Endpoint::builder(presets::Minimal)
        .clear_ip_transports()
        .clear_relay_transports()
        .clear_address_lookup()
        .portmapper_config(PortmapperConfig::Disabled)
        .net_report_config(NetReportConfig::minimal())
        .hooks(ble.dedup_hook())
        .add_custom_transport(ble.as_custom_transport())
        .address_lookup(ble.address_lookup())
        .secret_key(key)
        .alpns(alpns)
        .bind()
        .await?;
    Ok(endpoint)
}
