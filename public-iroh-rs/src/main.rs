use public_iroh::IpNetwork;

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let network = if std::env::var("LAFTO_LAN_ONLY").as_deref() == Ok("1") {
        IpNetwork::LocalDiscovery
    } else if std::env::var("LAFTO_MDNS").as_deref() == Ok("1") {
        IpNetwork::InternetAndLan
    } else {
        IpNetwork::Internet
    };
    public_iroh::run(
        move |key, alpns| network.bind(key, alpns),
        network == IpNetwork::LocalDiscovery,
    )
    .await
}
