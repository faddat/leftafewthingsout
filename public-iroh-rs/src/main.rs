use iroh::{endpoint::presets, Endpoint, SecretKey};
use iroh_mdns_address_lookup::MdnsAddressLookup;

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let lan = std::env::var("LAFTO_LAN_ONLY").as_deref() == Ok("1");
    public_iroh::run(
        move |key: SecretKey, alpns| async move {
            let mut builder = Endpoint::builder(presets::N0).secret_key(key).alpns(alpns);
            if lan {
                builder = builder.clear_relay_transports().clear_address_lookup();
            }
            if lan || std::env::var("LAFTO_MDNS").as_deref() == Ok("1") {
                builder = builder.address_lookup(MdnsAddressLookup::builder());
            }
            Ok(builder.bind().await?)
        },
        lan,
    )
    .await
}
