use std::time::Duration;

use tokio_util::sync::CancellationToken;
use virtax_cluster::proof::NodeProof;
use virtax_cluster::proto::nodes_client::NodesClient;
use virtax_cluster::proto::{Dns, HereRequest, IngressConfig as Config};
use virtax_cluster::{Control, NodeName, ports};

use crate::configuration::IngressConfig;

pub const EVERY: Duration = Duration::from_secs(10);
/// How long one control node may take to answer a report: one that does not
/// answer at all holds up no other, and no later round.
pub const PATIENCE: Duration = Duration::from_secs(2);

pub fn here(from: &NodeName, config: &IngressConfig) -> HereRequest {
    HereRequest {
        has: Some(virtax_cluster::host_has()),
        from: from.to_string(),
        config: Some(Config {
            addresses: config.addresses.iter().map(ToString::to_string).collect(),
            dns: config.dns.as_ref().map(|dns| Dns {
                address: dns.address.to_string(),
                name: dns.name.to_string(),
            }),
        }),
        build: virtax_cluster::BUILD.to_owned(),
        held: None,
        applies: Some(virtax_cluster::APPLIES),
        size: virtax_cluster::host_size(),
        sent_from: None,
    }
}

/// The address this host sends to `at`'s `port` from, as its own routes
/// pick it: a socket connected to it, which sends nothing, says its own end.
/// The control node compares it with what arrives, before the raise into
/// rules 14. None when `at` does not resolve.
async fn sent_from(at: &str, port: u16) -> Option<String> {
    let to = tokio::net::lookup_host((at, port)).await.ok()?.min()?;
    let here: std::net::SocketAddr = match to {
        std::net::SocketAddr::V4(_) => (std::net::Ipv4Addr::UNSPECIFIED, 0).into(),
        std::net::SocketAddr::V6(_) => (std::net::Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let socket = tokio::net::UdpSocket::bind(here).await.ok()?;
    socket.connect(to).await.ok()?;
    Some(socket.local_addr().ok()?.ip().to_canonical().to_string())
}

/// Tells every control node, each `every`, that this ingress node is here:
/// all of them at once, so that whichever leads hears it.
pub async fn report(
    from: NodeName,
    config: IngressConfig,
    controls: Vec<Control>,
    proof: NodeProof,
    held: impl Fn() -> Option<String>,
    every: Duration,
    stop: CancellationToken,
) {
    let mut request = here(&from, &config);
    let clients: Vec<_> = controls
        .into_iter()
        .filter_map(|control| {
            match virtax_program::node_channel(control.at.as_str(), ports::NODES) {
                Ok(channel) => Some((
                    control,
                    NodesClient::with_interceptor(channel, proof.carry()),
                )),
                Err(error) => {
                    tracing::warn!(control = %control.name, %error, "cannot reach a control node");
                    None
                }
            }
        })
        .collect();
    let mut ticks = tokio::time::interval(every);
    let mut sending = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            _ = ticks.tick() => {}
        }
        while sending.try_join_next().is_some() {}
        request.held = held();
        for (control, client) in &clients {
            let (name, at, mut client, mut request) = (
                control.name.clone(),
                control.at.to_string(),
                client.clone(),
                request.clone(),
            );
            sending.spawn(async move {
                request.sent_from = sent_from(&at, ports::NODES).await;
                match tokio::time::timeout(PATIENCE, client.here(request)).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(status)) => {
                        tracing::debug!(control = %name, %status, "the control node did not take the report");
                    }
                    Err(_) => {
                        tracing::debug!(control = %name, "the control node did not answer the report in time");
                    }
                }
            });
        }
    }
}
