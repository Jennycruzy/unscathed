use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::runtime::Handle;
use tonic::Code;
use tonic::transport::Channel;
use tracing::Instrument;
use virtax_machine::{BlockName, MachineId, VolumeName};
use virtax_program::telemetry::grpc::{GrpcClientService, always_traced, traced_channel};
use virtax_storage::storage_client::StorageClient;
use virtax_storage::{
    AbandonRequest, AttachRequest, CommitRequest, CutAnswer, CutRequest, DetachRequest, GoRequest,
    NotPending, PendAnswer, PendRequest,
};

/// The longest a vmm waits for the storage server to answer that it let a
/// volume go: past it the vmm goes on, and its end closes the volume's link.
pub const DETACH_BOUND: Duration = Duration::from_secs(10);

/// The longest a vmm waits for the storage server to answer an attach: past
/// it the attach is unreachable. A pause never waits on an attach, so this
/// bounds only how long a block stays unjoined, and a resume, on a storage
/// server that is wedged.
pub const ATTACH_BOUND: Duration = Duration::from_secs(10);

/// The longest a vmm waits for the answer to an order about a volume's
/// pending writes: longer than the storage server waits for the volume's
/// rings to stand still. A commit of many writes may take longer; it goes on
/// there, and is asked for again.
pub const ORDER_BOUND: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct Storage {
    client: StorageClient<GrpcClientService<Channel>>,
    vhost: PathBuf,
    runtime: Handle,
    detach_bound: Duration,
    attach_bound: Duration,
    /// The machine this vmm runs, said at every attach.
    machine: Option<MachineId>,
    /// The volumes whose writes this vmm has kept pending.
    pended: Arc<Mutex<HashMap<VolumeName, Pended>>>,
}

/// What this vmm knows of a volume whose writes are kept pending: what it
/// needs to tell, of a storage server that no longer has them, whether the
/// machine can be set back to what the disk holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pended {
    /// What the orders name them by, in the storage server that has them.
    number: u64,
    /// The last step known to be on the disk.
    committed: u64,
    /// The last step whose commit was asked for: past `committed` until it
    /// is answered done, some of it may be on the disk and some not.
    asked: u64,
    /// Whether the machine may have been answered writes that are on no disk:
    /// from the go, until it is set back to `committed`.
    owes: bool,
}

/// Why an order about a volume's pending writes was not carried out.
#[derive(Debug, thiserror::Error)]
pub enum Undone {
    #[error("the writes of {0} are not kept pending for this machine")]
    NotKept(VolumeName),
    /// Whether it was carried out is not known: it is to be asked again.
    #[error(
        "the storage server has not answered the order about the pending writes of {volume}: {status}"
    )]
    Unanswered {
        volume: VolumeName,
        status: tonic::Status,
    },
    /// The storage server was started again since: the machine is to be set
    /// back to step `committed`, which is what the disk is at.
    #[error(
        "the storage server no longer has the writes of {volume} since step {committed}: the machine must be set back to that step"
    )]
    Gone { volume: VolumeName, committed: u64 },
    /// Writes of a step the machine cannot be set back before are gone, or
    /// may be: its disk can no longer be made what the machine was told it
    /// is, and the machine must stop.
    #[error(
        "writes of {volume} up to step {step} were answered and are lost: the storage server that kept them ended before step {step} was known to be on the disk. The machine cannot go on"
    )]
    Lost { volume: VolumeName, step: u64 },
    /// A pending write changed in the storage server's memory: the step can
    /// never be committed, and the machine must stop if it cannot be set back
    /// before it.
    #[error("the pending writes of {volume} are damaged: {reason}")]
    Damaged { volume: VolumeName, reason: String },
    #[error("the storage server refuses the order about the pending writes of {volume}: {reason}")]
    Refused { volume: VolumeName, reason: String },
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the storage server says that what kept a volume's writes pending
/// is not there.
fn is_gone(status: &tonic::Status) -> bool {
    virtax_program::failure_detail::<NotPending>(status, "virtax.storage.NotPending").is_some()
}

#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("the storage server has no volume {0}")]
    NoSuchVolume(VolumeName),
    #[error("the storage server cannot serve the volume {volume}: {reason}")]
    CannotServe { volume: VolumeName, reason: String },
    #[error("the storage server does not know this vmm as a caller: {0}")]
    UnknownCaller(String),
    /// The volume is served on this worker to a live vmm of another machine:
    /// the storage server's own words, which name it.
    #[error("{0}")]
    Attached(String),
    #[error("the storage server cannot attach the volume {volume}: {status}")]
    Unreachable {
        volume: VolumeName,
        status: tonic::Status,
    },
}

pub struct Lease {
    storage: Storage,
    volume: VolumeName,
    socket: PathBuf,
    /// The number the storage server answered this attachment with, which its
    /// detach names; 0 from a storage server of the build before.
    attachment: u64,
}

impl Lease {
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn volume(&self) -> &VolumeName {
        &self.volume
    }

    /// The number the storage server answered this attachment with: 0 from
    /// one of the build before, whose detach then names no attachment.
    pub fn attachment(&self) -> u64 {
        self.attachment
    }
}

fn wait<F>(runtime: &Handle, future: F) -> F::Output
where
    F: Future + Send,
    F::Output: Send,
{
    let span = tracing::Span::current();
    std::thread::scope(|scope| {
        scope
            .spawn(|| runtime.block_on(future.instrument(span)))
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

impl Storage {
    pub fn new(blocks: &Path, runtime: Handle) -> Self {
        let vhost = blocks.parent().map_or_else(
            || PathBuf::from("vhost"),
            |directory| directory.join("vhost"),
        );
        let client = {
            let _entered = runtime.enter();
            StorageClient::new(traced_channel(
                virtax_program::unix_channel(blocks),
                virtax_storage::METHODS,
                always_traced,
            ))
        };
        Self {
            client,
            vhost,
            runtime,
            detach_bound: DETACH_BOUND,
            attach_bound: ATTACH_BOUND,
            machine: None,
            pended: Arc::default(),
        }
    }

    /// The same storage server, for the vmm of `machine`: each attach says it.
    #[must_use]
    pub fn for_machine(&self, machine: &MachineId) -> Self {
        Self {
            machine: Some(machine.clone()),
            ..self.clone()
        }
    }

    /// The same storage server, waited on at most `bound` for a detach.
    #[must_use]
    pub fn with_detach_bound(mut self, bound: Duration) -> Self {
        self.detach_bound = bound;
        self
    }

    /// The same storage server, waited on at most `bound` for an attach.
    #[must_use]
    pub fn with_attach_bound(mut self, bound: Duration) -> Self {
        self.attach_bound = bound;
        self
    }

    pub fn attach(&self, volume: &VolumeName, block: &BlockName) -> Result<Lease, Refused> {
        let mut client = self.client.clone();
        let request = AttachRequest {
            volume: volume.to_string(),
            r#as: block.to_string(),
            machine: self
                .machine
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
        };
        let bound = self.attach_bound;
        let answered = wait(&self.runtime, async move {
            tokio::time::timeout(bound, client.attach(request)).await
        })
        .unwrap_or_else(|_| {
            Err(tonic::Status::deadline_exceeded(format!(
                "the storage server did not answer within {} ms",
                bound.as_millis()
            )))
        });
        match answered {
            Ok(answer) => {
                let attachment = answer.into_inner().attachment;
                tracing::debug!(%volume, attachment, "attached");
                Ok(Lease {
                    storage: self.clone(),
                    volume: volume.clone(),
                    socket: socket(&self.vhost, volume),
                    attachment,
                })
            }
            Err(status) => Err(match status.code() {
                Code::NotFound => Refused::NoSuchVolume(volume.clone()),
                Code::Unavailable => Refused::CannotServe {
                    volume: volume.clone(),
                    reason: status.message().to_owned(),
                },
                Code::PermissionDenied => Refused::UnknownCaller(status.message().to_owned()),
                Code::FailedPrecondition => Refused::Attached(status.message().to_owned()),
                _ => Refused::Unreachable {
                    volume: volume.clone(),
                    status,
                },
            }),
        }
    }
}

/// The orders about the writes of a volume that the storage server keeps
/// pending, step by step (`heal/docs/disk.md`). Each may be asked for again
/// after [`Undone::Unanswered`].
impl Storage {
    /// Has the writes of `volume`, which is attached, kept pending from here
    /// on, its disk being at `step`. Nothing is taken from its rings until
    /// [`Self::go`].
    pub fn pend(&self, volume: &VolumeName, step: u64) -> Result<(), Undone> {
        let answer = self.ask_to_pend(volume, step)?;
        locked(&self.pended).insert(
            volume.clone(),
            Pended {
                number: answer.pending,
                committed: answer.committed,
                asked: answer.committed,
                owes: false,
            },
        );
        Ok(())
    }

    fn ask_to_pend(&self, volume: &VolumeName, step: u64) -> Result<PendAnswer, Undone> {
        let request = PendRequest {
            volume: volume.to_string(),
            on: true,
            step,
        };
        let mut client = self.client.clone();
        self.order(async move { client.pend(request).await })
            .map_err(|status| undone(volume, status))
    }

    /// Has the writes of `volume` go straight to its disk again: refused
    /// while any is pending.
    pub fn pend_no_more(&self, volume: &VolumeName) -> Result<(), Undone> {
        self.known(volume)?;
        let request = PendRequest {
            volume: volume.to_string(),
            on: false,
            step: 0,
        };
        let mut client = self.client.clone();
        self.order(async move { client.pend(request).await })
            .map_err(|status| undone(volume, status))?;
        locked(&self.pended).remove(volume);
        Ok(())
    }

    /// Whether the writes of `volume` are kept pending for this vmm.
    pub fn pends(&self, volume: &VolumeName) -> bool {
        locked(&self.pended).contains_key(volume)
    }

    /// Asked as `volume` is attached again, once its machine is set back and
    /// before any of its rings starts: has its writes kept pending again. The
    /// storage server that kept them still does, or the machine owes nothing
    /// of what it kept; otherwise the volume is not to be served.
    pub(crate) fn pend_again(&self, volume: &VolumeName) -> Result<(), Undone> {
        let Ok(known) = self.known(volume) else {
            return Ok(());
        };
        let answer = self.ask_to_pend(volume, known.committed)?;
        if answer.pending != known.number && known.owes {
            return Err(known.without(volume));
        }
        if let Some(pended) = locked(&self.pended).get_mut(volume) {
            pended.number = answer.pending;
        }
        Ok(())
    }

    /// Ends step `step` of `volume`: everything taken from its rings is
    /// answered and pending, and nothing more is taken until [`Self::go`].
    pub fn cut(&self, volume: &VolumeName, step: u64) -> Result<CutAnswer, Undone> {
        let known = self.known(volume)?;
        let request = CutRequest {
            volume: volume.to_string(),
            pending: known.number,
            step,
        };
        let mut client = self.client.clone();
        self.order(async move { client.cut(request).await })
            .map_err(|status| match is_gone(&status) {
                true => known.without(volume),
                false => undone(volume, status),
            })
    }

    /// Has the rings of `volume` taken from again.
    pub fn go(&self, volume: &VolumeName) -> Result<(), Undone> {
        // Owed from before it is asked: an answer lost is no writes unmade.
        let known = self.note(volume, |pended| pended.owes = true)?;
        let request = GoRequest {
            volume: volume.to_string(),
            pending: known.number,
        };
        let mut client = self.client.clone();
        self.order(async move { client.go(request).await })
            .map(drop)
            .map_err(|status| match is_gone(&status) {
                true => known.without(volume),
                false => undone(volume, status),
            })
    }

    /// Has every write of `volume` up to step `step` written to its disk and
    /// flushed. It is asked for once the machine can no longer be set back
    /// before `step`: a storage server that no longer has the writes, having
    /// ended before the commit or in it, has lost them.
    pub fn commit(&self, volume: &VolumeName, step: u64) -> Result<(), Undone> {
        let known = self.known(volume)?;
        if step <= known.committed {
            return Ok(());
        }
        self.note(volume, |pended| pended.asked = pended.asked.max(step))?;
        let request = CommitRequest {
            volume: volume.to_string(),
            pending: known.number,
            step,
        };
        let mut client = self.client.clone();
        self.order(async move { client.commit(request).await })
            .map_err(|status| match is_gone(&status) {
                true => Undone::Lost {
                    volume: volume.clone(),
                    step,
                },
                false => undone(volume, status),
            })?;
        self.note(volume, |pended| {
            pended.committed = pended.committed.max(step);
        })?;
        Ok(())
    }

    /// Has every write of `volume` since step `after` forgotten, the machine
    /// being set back to it. What was taken is answered first, into the
    /// machine's memory as it is: the memory is put back only after this.
    /// Nothing is taken until [`Self::go`].
    ///
    /// A storage server that no longer has the writes has forgotten those
    /// since the last commit, so this is done if `after` is that step.
    pub fn abandon(&self, volume: &VolumeName, after: u64) -> Result<(), Undone> {
        let known = self.known(volume)?;
        if after < known.asked {
            return Err(Undone::Refused {
                volume: volume.clone(),
                reason: format!(
                    "step {} may be on the disk, and the machine cannot be set back to step {after}",
                    known.asked
                ),
            });
        }
        let request = AbandonRequest {
            volume: volume.to_string(),
            pending: known.number,
            after,
        };
        let mut client = self.client.clone();
        let abandoned = self.order(async move { client.abandon(request).await });
        match abandoned {
            Ok(_) => {}
            Err(status) if is_gone(&status) && after == known.committed => {
                tracing::warn!(%volume, after, "the storage server no longer has what was pending: its disk is at the step the machine is set back to");
            }
            Err(status) if is_gone(&status) => {
                return Err(Undone::Lost {
                    volume: volume.clone(),
                    step: after,
                });
            }
            Err(status) => return Err(undone(volume, status)),
        }
        self.note(volume, |pended| pended.owes = after != pended.committed)?;
        Ok(())
    }

    /// Ends the keeping of the writes of `volume`, whose machine is over: those
    /// up to step `safe`, and up to any step whose commit was asked for, are
    /// written to its disk, the rest forgotten. A storage server that no longer
    /// has them leaves nothing to end. A volume not kept is as it was.
    pub fn settle(&self, volume: &VolumeName, safe: u64) -> Result<(), Undone> {
        let Ok(known) = self.known(volume) else {
            return Ok(());
        };
        let last = safe.max(known.asked);
        match self
            .commit(volume, last)
            .and_then(|()| self.abandon(volume, last))
            .and_then(|()| self.pend_no_more(volume))
        {
            Err(undone @ (Undone::Lost { .. } | Undone::Gone { .. })) => {
                tracing::warn!(%volume, last, %undone, "the storage server no longer has the writes a machine left pending");
                locked(&self.pended).remove(volume);
                Ok(())
            }
            settled => settled,
        }
    }

    fn known(&self, volume: &VolumeName) -> Result<Pended, Undone> {
        self.note(volume, |_| {})
    }

    /// Changes what is known of `volume` with `change`, and answers it.
    fn note(
        &self,
        volume: &VolumeName,
        change: impl FnOnce(&mut Pended),
    ) -> Result<Pended, Undone> {
        let mut pended = locked(&self.pended);
        let known = pended
            .get_mut(volume)
            .ok_or_else(|| Undone::NotKept(volume.clone()))?;
        change(known);
        Ok(*known)
    }

    fn order<T: Send>(
        &self,
        order: impl Future<Output = Result<tonic::Response<T>, tonic::Status>> + Send,
    ) -> Result<T, tonic::Status> {
        wait(&self.runtime, async move {
            tokio::time::timeout(ORDER_BOUND, order).await
        })
        .unwrap_or_else(|_| {
            Err(tonic::Status::deadline_exceeded(format!(
                "no answer within {} s",
                ORDER_BOUND.as_secs()
            )))
        })
        .map(tonic::Response::into_inner)
    }
}

impl Pended {
    /// What it means that the storage server no longer has the writes.
    fn without(&self, volume: &VolumeName) -> Undone {
        match self.asked > self.committed {
            true => Undone::Lost {
                volume: volume.clone(),
                step: self.asked,
            },
            false => Undone::Gone {
                volume: volume.clone(),
                committed: self.committed,
            },
        }
    }
}

/// How an order the storage server answered with `status` stands, where what
/// keeps the writes is not the question.
fn undone(volume: &VolumeName, status: tonic::Status) -> Undone {
    let volume = volume.clone();
    match status.code() {
        Code::DataLoss => Undone::Damaged {
            volume,
            reason: status.message().to_owned(),
        },
        Code::FailedPrecondition
        | Code::NotFound
        | Code::PermissionDenied
        | Code::Unimplemented => Undone::Refused {
            volume,
            reason: status.message().to_owned(),
        },
        _ => Undone::Unanswered { volume, status },
    }
}

pub fn socket(vhost: &Path, volume: &VolumeName) -> PathBuf {
    vhost.join(virtax_storage::vhost_socket_name(volume))
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut client = self.storage.client.clone();
        let request = DetachRequest {
            volume: self.volume.to_string(),
            attachment: self.attachment,
        };
        let bound = self.storage.detach_bound;
        let answered = wait(&self.storage.runtime, async move {
            tokio::time::timeout(bound, client.detach(request)).await
        });
        match answered {
            Ok(Ok(answer)) if answer.get_ref().superseded => {
                tracing::info!(volume = %self.volume, attachment = self.attachment, "the storage server had given the volume a later attachment: this one let nothing go");
            }
            Ok(Ok(_)) => {
                tracing::debug!(volume = %self.volume, attachment = self.attachment, "detached")
            }
            Ok(Err(status)) => {
                tracing::warn!(volume = %self.volume, %status, "cannot detach");
            }
            Err(_) => {
                tracing::warn!(volume = %self.volume, bound_ms = bound.as_millis(), "the storage server did not answer the detach in time; the vmm goes on, and its end closes the volume's link");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A storage server that takes the attach and then a detach it never answers.
    struct Hung;

    #[tonic::async_trait]
    impl virtax_storage::storage_server::Storage for Hung {
        async fn attach(
            &self,
            request: tonic::Request<AttachRequest>,
        ) -> Result<tonic::Response<virtax_storage::AttachAnswer>, tonic::Status> {
            Ok(tonic::Response::new(virtax_storage::AttachAnswer {
                attached: request.into_inner().volume,
                attachment: 1,
            }))
        }

        async fn detach(
            &self,
            _request: tonic::Request<DetachRequest>,
        ) -> Result<tonic::Response<virtax_storage::DetachAnswer>, tonic::Status> {
            std::future::pending().await
        }
    }

    /// A storage server that numbers the attachment 42 and keeps what each
    /// detach named, answering it superseded.
    #[derive(Default, Clone)]
    struct Numbering {
        named: std::sync::Arc<std::sync::Mutex<Vec<u64>>>,
    }

    #[tonic::async_trait]
    impl virtax_storage::storage_server::Storage for Numbering {
        async fn attach(
            &self,
            request: tonic::Request<AttachRequest>,
        ) -> Result<tonic::Response<virtax_storage::AttachAnswer>, tonic::Status> {
            Ok(tonic::Response::new(virtax_storage::AttachAnswer {
                attached: request.into_inner().volume,
                attachment: 42,
            }))
        }

        async fn detach(
            &self,
            request: tonic::Request<DetachRequest>,
        ) -> Result<tonic::Response<virtax_storage::DetachAnswer>, tonic::Status> {
            let request = request.into_inner();
            self.named
                .lock()
                .expect("not poisoned")
                .push(request.attachment);
            Ok(tonic::Response::new(virtax_storage::DetachAnswer {
                detached: request.volume,
                superseded: true,
            }))
        }
    }

    #[test]
    fn a_lease_lets_go_of_the_attachment_it_was_answered_and_takes_superseded_as_done() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let directory = tempfile::tempdir().expect("a directory");
        let blocks = directory.path().join("blocks.sock");
        let stop = tokio_util::sync::CancellationToken::new();
        let server = Numbering::default();
        runtime.block_on(async {
            let router = tonic::transport::Server::builder().add_service(
                virtax_storage::storage_server::StorageServer::new(server.clone()),
            );
            let (at, stopping) = (blocks.clone(), stop.clone());
            tokio::spawn(async move { virtax_program::serve_unix(router, &at, stopping).await });
            while !blocks.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let storage = Storage::new(&blocks, runtime.handle().clone());
        let lease = storage
            .attach(&VolumeName::from("v"), &BlockName::from("b"))
            .expect("attached");
        drop(lease);
        assert_eq!(*server.named.lock().expect("not poisoned"), vec![42]);
        stop.cancel();
    }

    #[test]
    fn a_lease_whose_detach_the_storage_server_never_answers_is_let_go_within_the_bound() {
        let (done, said) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            let directory = tempfile::tempdir().expect("a directory");
            let blocks = directory.path().join("blocks.sock");
            let stop = tokio_util::sync::CancellationToken::new();
            runtime.block_on(async {
                let router = tonic::transport::Server::builder()
                    .add_service(virtax_storage::storage_server::StorageServer::new(Hung));
                let (at, stopping) = (blocks.clone(), stop.clone());
                tokio::spawn(
                    async move { virtax_program::serve_unix(router, &at, stopping).await },
                );
                while !blocks.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            });
            let storage = Storage::new(&blocks, runtime.handle().clone())
                .with_detach_bound(Duration::from_millis(500));
            let lease = storage
                .attach(&VolumeName::from("v"), &BlockName::from("b"))
                .expect("attached");
            let began = std::time::Instant::now();
            drop(lease);
            let _ = done.send(began.elapsed());
            stop.cancel();
        });
        let took = said
            .recv_timeout(Duration::from_secs(10))
            .expect("the lease was let go: the vmm waited for good on a detach never answered");
        assert!(
            took < Duration::from_secs(3),
            "letting the lease go took {took:?}"
        );
    }

    /// A storage server that takes an attach and never answers it.
    struct Wedged;

    #[tonic::async_trait]
    impl virtax_storage::storage_server::Storage for Wedged {
        async fn attach(
            &self,
            _request: tonic::Request<AttachRequest>,
        ) -> Result<tonic::Response<virtax_storage::AttachAnswer>, tonic::Status> {
            std::future::pending().await
        }

        async fn detach(
            &self,
            _request: tonic::Request<DetachRequest>,
        ) -> Result<tonic::Response<virtax_storage::DetachAnswer>, tonic::Status> {
            std::future::pending().await
        }
    }

    #[test]
    fn an_attach_the_storage_server_never_answers_is_unreachable_within_the_bound() {
        let (done, said) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            let directory = tempfile::tempdir().expect("a directory");
            let blocks = directory.path().join("blocks.sock");
            let stop = tokio_util::sync::CancellationToken::new();
            runtime.block_on(async {
                let router = tonic::transport::Server::builder()
                    .add_service(virtax_storage::storage_server::StorageServer::new(Wedged));
                let (at, stopping) = (blocks.clone(), stop.clone());
                tokio::spawn(
                    async move { virtax_program::serve_unix(router, &at, stopping).await },
                );
                while !blocks.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            });
            let storage = Storage::new(&blocks, runtime.handle().clone())
                .with_attach_bound(Duration::from_millis(500));
            let began = std::time::Instant::now();
            let refused = storage.attach(&VolumeName::from("v"), &BlockName::from("b"));
            let _ = done.send((
                began.elapsed(),
                matches!(refused, Err(Refused::Unreachable { .. })),
            ));
            stop.cancel();
        });
        let (took, unreachable) = said
            .recv_timeout(Duration::from_secs(10))
            .expect("the attach ended: the vmm waited for good on an attach never answered");
        assert!(unreachable, "an attach never answered is unreachable");
        assert!(took < Duration::from_secs(3), "the attach took {took:?}");
    }

    /// A storage server whose volume a vmm of another machine has: it keeps
    /// the machine each attach said, and refuses as the storage server does.
    #[derive(Default, Clone)]
    struct HeldElsewhere {
        said: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[tonic::async_trait]
    impl virtax_storage::storage_server::Storage for HeldElsewhere {
        async fn attach(
            &self,
            request: tonic::Request<AttachRequest>,
        ) -> Result<tonic::Response<virtax_storage::AttachAnswer>, tonic::Status> {
            let request = request.into_inner();
            self.said
                .lock()
                .expect("not poisoned")
                .push(request.machine);
            Err(tonic::Status::failed_precondition(format!(
                "its disk {} is served here to machine machine-1, which still runs",
                request.volume
            )))
        }

        async fn detach(
            &self,
            _request: tonic::Request<DetachRequest>,
        ) -> Result<tonic::Response<virtax_storage::DetachAnswer>, tonic::Status> {
            std::future::pending().await
        }
    }

    /// A vmm says its machine at every attach, and a refusal for a disk
    /// another machine here has keeps the storage server's words: those of a
    /// start and of a plug alike, as both attach through here.
    #[test]
    fn an_attach_says_its_machine_and_a_disk_another_machine_has_is_refused_in_its_words() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let directory = tempfile::tempdir().expect("a directory");
        let blocks = directory.path().join("blocks.sock");
        let stop = tokio_util::sync::CancellationToken::new();
        let server = HeldElsewhere::default();
        runtime.block_on(async {
            let router = tonic::transport::Server::builder().add_service(
                virtax_storage::storage_server::StorageServer::new(server.clone()),
            );
            let (at, stopping) = (blocks.clone(), stop.clone());
            tokio::spawn(async move { virtax_program::serve_unix(router, &at, stopping).await });
            while !blocks.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let storage = Storage::new(&blocks, runtime.handle().clone());
        let refused = storage
            .for_machine(&MachineId::from("machine-2"))
            .attach(&VolumeName::from("disk-d"), &BlockName::from("data"));
        match refused {
            Err(refused @ Refused::Attached(_)) => assert_eq!(
                refused.to_string(),
                "its disk disk-d is served here to machine machine-1, which still runs"
            ),
            Err(other) => panic!("refused otherwise: {other}"),
            Ok(_) => panic!("attached"),
        }
        let _ = storage.attach(&VolumeName::from("disk-d"), &BlockName::from("data"));
        assert_eq!(
            *server.said.lock().expect("not poisoned"),
            vec!["machine-2".to_owned(), String::new()],
            "the machine is said, and none by a storage made for no machine"
        );
        stop.cancel();
    }

    /// A storage server that keeps writes pending under `number`: 0 while it
    /// is started again and answers nothing, another once it was. An order
    /// that names an earlier number is told that nothing is there.
    #[derive(Default, Clone)]
    struct Keeping {
        number: Arc<std::sync::atomic::AtomicU64>,
    }

    impl Keeping {
        fn is(&self, number: u64) {
            self.number
                .store(number, std::sync::atomic::Ordering::SeqCst);
        }

        fn number(&self) -> Result<u64, tonic::Status> {
            match self.number.load(std::sync::atomic::Ordering::SeqCst) {
                0 => Err(tonic::Status::unavailable("it is starting")),
                number => Ok(number),
            }
        }

        fn takes(&self, volume: String, named: u64) -> Result<(), tonic::Status> {
            match self.number()? == named {
                true => Ok(()),
                false => Err(virtax_program::failure(
                    Code::FailedPrecondition,
                    "nothing keeps them",
                    "virtax.storage.NotPending",
                    &NotPending { volume },
                )),
            }
        }
    }

    #[tonic::async_trait]
    impl virtax_storage::storage_server::Storage for Keeping {
        async fn attach(
            &self,
            request: tonic::Request<AttachRequest>,
        ) -> Result<tonic::Response<virtax_storage::AttachAnswer>, tonic::Status> {
            Ok(tonic::Response::new(virtax_storage::AttachAnswer {
                attached: request.into_inner().volume,
                attachment: 1,
            }))
        }

        async fn pend(
            &self,
            request: tonic::Request<PendRequest>,
        ) -> Result<tonic::Response<PendAnswer>, tonic::Status> {
            Ok(tonic::Response::new(PendAnswer {
                pending: self.number()?,
                committed: request.into_inner().step,
            }))
        }

        async fn cut(
            &self,
            request: tonic::Request<CutRequest>,
        ) -> Result<tonic::Response<CutAnswer>, tonic::Status> {
            let request = request.into_inner();
            self.takes(request.volume, request.pending)?;
            Ok(tonic::Response::new(CutAnswer::default()))
        }

        async fn go(
            &self,
            request: tonic::Request<GoRequest>,
        ) -> Result<tonic::Response<virtax_storage::GoAnswer>, tonic::Status> {
            let request = request.into_inner();
            self.takes(request.volume, request.pending)?;
            Ok(tonic::Response::new(virtax_storage::GoAnswer {}))
        }

        async fn commit(
            &self,
            request: tonic::Request<CommitRequest>,
        ) -> Result<tonic::Response<virtax_storage::CommitAnswer>, tonic::Status> {
            let request = request.into_inner();
            self.takes(request.volume, request.pending)?;
            Ok(tonic::Response::new(virtax_storage::CommitAnswer {}))
        }

        async fn abandon(
            &self,
            request: tonic::Request<AbandonRequest>,
        ) -> Result<tonic::Response<virtax_storage::AbandonAnswer>, tonic::Status> {
            let request = request.into_inner();
            self.takes(request.volume, request.pending)?;
            Ok(tonic::Response::new(virtax_storage::AbandonAnswer {}))
        }
    }

    /// Runs `with` on a [`Keeping`] that goes by 7 and has kept the volume's
    /// writes from step 0 on, two steps committed and the machine gone on.
    fn keeping(with: impl FnOnce(&Keeping, &Storage, &VolumeName)) {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let directory = tempfile::tempdir().expect("a directory");
        let blocks = directory.path().join("blocks.sock");
        let stop = tokio_util::sync::CancellationToken::new();
        let server = Keeping::default();
        server.is(7);
        runtime.block_on(async {
            let router = tonic::transport::Server::builder().add_service(
                virtax_storage::storage_server::StorageServer::new(server.clone()),
            );
            let (at, stopping) = (blocks.clone(), stop.clone());
            tokio::spawn(async move { virtax_program::serve_unix(router, &at, stopping).await });
            while !blocks.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let storage = Storage::new(&blocks, runtime.handle().clone());
        let volume = VolumeName::from("v");
        assert!(matches!(storage.cut(&volume, 1), Err(Undone::NotKept(_))));
        storage.pend(&volume, 0).expect("kept");
        for step in 1..=2 {
            storage.go(&volume).expect("gone on");
            storage.cut(&volume, step).expect("cut");
            storage.commit(&volume, step).expect("committed");
        }
        storage.go(&volume).expect("gone on");
        with(&server, &storage, &volume);
        stop.cancel();
    }

    /// The storage server ended with nothing but writes since the last commit
    /// pending: the machine can be set back to that step, and only then is
    /// what serves the volume next taken.
    #[test]
    fn a_storage_server_that_lost_only_writes_since_the_commit_has_the_machine_set_back_to_it() {
        keeping(|server, storage, volume| {
            storage.cut(volume, 3).expect("cut");
            storage.go(volume).expect("gone on");
            server.is(0);
            assert!(matches!(
                storage.abandon(volume, 2),
                Err(Undone::Unanswered { .. })
            ));
            server.is(8);
            let is_gone = |undone: Result<(), Undone>| {
                matches!(undone, Err(Undone::Gone { committed: 2, .. }))
            };
            assert!(is_gone(storage.cut(volume, 4).map(drop)));
            assert!(is_gone(storage.go(volume)));
            assert!(is_gone(storage.pend_again(volume)), "it is not set back");
            storage.abandon(volume, 2).expect("it has none of them");
            storage.pend_again(volume).expect("kept anew");
            storage.go(volume).expect("gone on");
            storage.cut(volume, 3).expect("cut");
            storage.commit(volume, 3).expect("committed");
        });
    }

    /// The storage server ended with a step pending that the machine can no
    /// longer be set back before: its commit is told lost, however often it
    /// is asked for, and so is the setting back to that step.
    #[test]
    fn a_step_whose_commit_finds_its_writes_gone_is_lost() {
        keeping(|server, storage, volume| {
            storage.cut(volume, 3).expect("cut");
            server.is(8);
            let is_lost =
                |undone: Result<(), Undone>| matches!(undone, Err(Undone::Lost { step: 3, .. }));
            assert!(is_lost(storage.abandon(volume, 3)));
            assert!(is_lost(storage.commit(volume, 3)));
            assert!(is_lost(storage.commit(volume, 3)));
            assert!(is_lost(storage.go(volume)));
            assert!(is_lost(storage.pend_again(volume)));
            assert!(matches!(
                storage.abandon(volume, 2),
                Err(Undone::Refused { .. })
            ));
        });
    }

    /// A commit whose answer is lost is neither done nor lost until it is
    /// asked for again, and until then the machine is not set back before it.
    #[test]
    fn a_commit_not_answered_is_asked_for_again_and_nothing_goes_back_before_it() {
        keeping(|server, storage, volume| {
            storage.cut(volume, 3).expect("cut");
            server.is(0);
            assert!(matches!(
                storage.commit(volume, 3),
                Err(Undone::Unanswered { .. })
            ));
            server.is(7);
            assert!(matches!(
                storage.abandon(volume, 2),
                Err(Undone::Refused { .. })
            ));
            storage.commit(volume, 3).expect("committed");
            storage.abandon(volume, 3).expect("set back to it");
            storage.pend_no_more(volume).expect("no longer kept");
            assert!(!storage.pends(volume));
        });
    }

    #[test]
    fn a_volume_is_served_on_a_socket_named_after_the_hash_of_its_name() {
        assert_eq!(
            socket(
                Path::new("/run/virtax/storage/vhost"),
                &VolumeName::from("abc")
            ),
            Path::new("/run/virtax/storage/vhost/ba7816bf8f01cfea414140de5dae2223.sock")
        );
    }
}
