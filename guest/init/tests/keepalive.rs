//! A connection to init whose far end is gone, as the worker's is after a
//! wake or a move, is closed by init within a minute.

mod common;

use std::time::Duration;

use common::{assets, start};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// HTTP/2's client preface, then an empty SETTINGS frame: a connection begun,
/// whose far end then answers nothing, its pings among them.
const BEGUN: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\x00\x00\x00\x04\x00\x00\x00\x00\x00";

#[tokio::test]
async fn a_connection_whose_far_end_answers_nothing_is_closed_within_a_minute() {
    let assets = assets();
    let (running, _channel) = start(&assets).await;
    let mut silent = tokio::net::UnixStream::connect(assets.directory.path().join("channel"))
        .await
        .expect("init takes the connection");
    silent
        .write_all(BEGUN)
        .await
        .expect("the connection is begun");
    let closed = tokio::time::timeout(Duration::from_secs(60), async {
        let mut taken = vec![0; 4096];
        loop {
            match silent.read(&mut taken).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "init still holds a connection that answers nothing after a minute"
    );
    drop(running);
}
