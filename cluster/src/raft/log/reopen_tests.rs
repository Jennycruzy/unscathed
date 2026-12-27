//! A log whose reopen failed is opened again once it can be.

use std::time::Duration;

use super::*;

/// A reopen that fails, as on a disk still full, leaves the log not open; a
/// write then opens it again itself once its store can be opened, and is
/// written.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_after_a_reopen_that_failed_opens_the_log_again_and_is_written() {
    let directory = tempfile::tempdir().expect("a directory");
    let at = directory.path().join("log");
    let aside = directory.path().join("aside");
    let log = Log::open(&at).expect("the log opens");
    std::fs::rename(&at, &aside).expect("the log moved aside");
    std::fs::write(&at, b"not a log").expect("a file in its place");
    assert!(log.reopen().is_err(), "a log that cannot be opened is not");
    let writing = log.clone();
    let written = tokio::spawn(async move {
        writing
            .written(
                "a test",
                &[Change::Insert(
                    Space::Meta,
                    b"after".to_vec(),
                    b"reopened".to_vec(),
                )],
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !written.is_finished(),
        "nothing is written while the log cannot open"
    );
    std::fs::remove_file(&at).expect("the file taken away");
    std::fs::rename(&aside, &at).expect("the log back");
    tokio::time::timeout(Duration::from_secs(10), written)
        .await
        .expect("written once the log opens again")
        .expect("the write's task")
        .expect("written");
    let read = log
        .current()
        .await
        .meta
        .get("after")
        .expect("read")
        .expect("there");
    assert_eq!(read.as_ref(), b"reopened");
}
