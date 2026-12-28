//! Where a node's copy must reach to hold every change agreed before it
//! asked: the leader's read index, asked of the leader by a node that does
//! not lead, answered by the leader itself.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;
use tonic::transport::Server;
use virtax_cluster::proto::{Change, CreateNetwork, change};
use virtax_cluster::state::Networks;
use virtax_cluster::{Cluster, Common, Control, Node, Position, ports};

const PATIENCE: Duration = Duration::from_secs(20);

fn addresses(first: u8, count: u8) -> Vec<Ipv4Addr> {
    let [_, b, c, _] = virtax_program::testing::loopback().octets();
    (first..first + count)
        .map(|d| Ipv4Addr::new(127, b, c, d))
        .collect()
}

fn common(at: &[Ipv4Addr]) -> Common {
    let controls = at
        .iter()
        .enumerate()
        .map(|(n, address)| format!("{{ name = \"ctl-{n}\", at = \"{address}\" }}"))
        .collect::<Vec<_>>()
        .join(", ");
    toml::from_str(&format!(
        "controls = [{controls}]\nkek = \"kek\"\nnode_key = \"node\""
    ))
    .expect("the configuration reads")
}

struct Up {
    cluster: Arc<Cluster>,
    stop: CancellationToken,
}

async fn listening(at: SocketAddr) {
    tokio::time::timeout(PATIENCE, async {
        while TcpStream::connect(at).await.is_err() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the node listens");
}

async fn up(common: &Common, n: usize, keep: &Path) -> Up {
    let control: Control = common.controls[n].clone();
    let at = IpAddr::V4(control.at.as_str().parse().expect("an address"));
    let cluster = Arc::new(
        Cluster::start(
            Node::Control(control),
            common.clone(),
            &keep.join(format!("ctl-{n}")),
        )
        .await
        .expect("the node starts"),
    );
    let stop = CancellationToken::new();
    tokio::spawn(virtax_program::serve_tcp(
        Server::builder().add_service(cluster.replica()),
        SocketAddr::new(at, ports::REPLICA),
        stop.clone(),
    ));
    tokio::spawn(virtax_program::serve_tcp(
        Server::builder().add_service(cluster.nodes()),
        SocketAddr::new(at, ports::NODES),
        stop.clone(),
    ));
    listening(SocketAddr::new(at, ports::REPLICA)).await;
    listening(SocketAddr::new(at, ports::NODES)).await;
    Up { cluster, stop }
}

fn network(id: &str) -> Change {
    Change {
        change: Some(change::Change::CreateNetwork(CreateNetwork {
            id: id.to_owned(),
            ..Default::default()
        })),
    }
}

async fn propose(cluster: &Cluster, change: Change) -> Position {
    tokio::time::timeout(PATIENCE, async {
        loop {
            match cluster.proposer().propose(change.clone()).await {
                Ok((at, outcome)) => {
                    assert!(outcome.is_some());
                    return at;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    })
    .await
    .expect("a change is agreed in time")
}

fn has(cluster: &Cluster, id: &str) -> bool {
    cluster
        .repository()
        .agreed()
        .1
        .table::<Networks>()
        .get(&String::from(id))
        .is_some()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_node_s_read_index_holds_what_the_leader_agreed_before_it_was_asked() {
    tokio::time::timeout(Duration::from_secs(120), async {
        let keep = tempfile::tempdir().expect("a directory");
        let common = common(&addresses(41, 3));
        let mut nodes = Vec::new();
        for n in 0..3 {
            nodes.push(up(&common, n, keep.path()).await);
        }
        propose(&nodes[0].cluster, network("net-first")).await;
        let leader = tokio::time::timeout(PATIENCE, async {
            loop {
                let known = nodes
                    .iter()
                    .map(|node| node.cluster.leader().map(|leader| leader.name.clone()))
                    .collect::<Vec<_>>();
                if let Some(Some(name)) = known.first()
                    && known.iter().all(|seen| seen.as_ref() == Some(name))
                    && let Some(leader) = nodes
                        .iter()
                        .position(|node| node.cluster.node().name() == name)
                {
                    return leader;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("every node knows the leader");

        for round in 0..20 {
            let id = format!("net-{round}");
            let at = propose(&nodes[leader].cluster, network(&id)).await;
            for node in &nodes {
                let read = node.cluster.read_index().await.expect("a read index");
                assert!(
                    read >= at,
                    "{read:?} is before {at:?}, agreed before it was asked"
                );
                node.cluster
                    .repository()
                    .reached(read)
                    .await
                    .expect("the node reaches it");
                assert!(
                    has(&node.cluster, &id),
                    "{id} is held once the node reached {read:?}"
                );
            }
        }

        for node in nodes {
            node.stop.cancel();
            node.cluster.stop().await;
        }
    })
    .await
    .expect("the test ends in time");
}
