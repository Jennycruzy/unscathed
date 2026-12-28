#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fake;

use fake::{Fake, lock, placed};
use virtax_cluster_proto as cluster;
use virtax_machine::proto as model;

/// A list of every machine is one answer: a cluster of a few thousand machines answers more than tonic's default
/// 4 MiB, and the list is read whole all the same.
#[tokio::test]
async fn a_list_past_four_mebibytes_is_read_whole() {
    const MACHINES: usize = 3_000;
    let (fake, client) = Fake::start().await;
    {
        let mut machines = lock(&fake.state.machines);
        for at in 0..MACHINES {
            let id = format!("mch_{at:020}");
            let mut machine: cluster::Placed = placed(&id, model::Phase::Running);
            machine.labels.insert("note".to_owned(), "x".repeat(2048));
            machines.insert(id, machine);
        }
    }
    let listed = client.machines().list().await.expect("the whole list");
    assert_eq!(listed.len(), MACHINES);
}
