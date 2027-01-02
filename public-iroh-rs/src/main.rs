#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use public_iroh::IpNetwork;

fn select_network(lan_only: Option<&str>, mdns: Option<&str>) -> IpNetwork {
    if lan_only == Some("1") {
        IpNetwork::LocalDiscovery
    } else if mdns == Some("1") {
        IpNetwork::InternetAndLan
    } else {
        IpNetwork::Internet
    }
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let lan_only = std::env::var("LAFTO_LAN_ONLY").ok();
    let mdns = std::env::var("LAFTO_MDNS").ok();
    let network = select_network(lan_only.as_deref(), mdns.as_deref());
    public_iroh::run(
        move |key, alpns| network.bind(key, alpns),
        network == IpNetwork::LocalDiscovery,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::select_network;
    use public_iroh::IpNetwork;

    #[test]
    fn select_network_defaults_to_internet() {
        assert_eq!(select_network(None, None), IpNetwork::Internet);
        assert_eq!(select_network(Some("0"), Some("0")), IpNetwork::Internet);
        assert_eq!(select_network(Some("true"), Some("")), IpNetwork::Internet);
    }

    #[test]
    fn select_network_enables_mdns_when_requested() {
        assert_eq!(select_network(None, Some("1")), IpNetwork::InternetAndLan);
        assert_eq!(
            select_network(Some("0"), Some("1")),
            IpNetwork::InternetAndLan
        );
    }

    #[test]
    fn select_network_lan_only_takes_precedence() {
        assert_eq!(select_network(Some("1"), None), IpNetwork::LocalDiscovery);
        assert_eq!(
            select_network(Some("1"), Some("1")),
            IpNetwork::LocalDiscovery
        );
    }
}
