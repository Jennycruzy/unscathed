//! A machine whose writes the storage server keeps pending, step by step,
//! and what becomes of them as a link breaks, the storage server is killed
//! between two commits or in one, and the vmm goes away.

use tokio::runtime::Handle;
use tonic::Status;
use virtax_storage::{
    AbandonRequest, CommitRequest, CutAnswer, CutRequest, GoRequest, NotPending, PendAnswer,
    PendRequest,
};

use super::*;

const VOLUME: &str = "disk-carry";
const DISK: u64 = 256 << 20;

/// The orders a vmm sends about its volume's pending writes.
struct Orders {
    runtime: Handle,
    storage: StorageClient<Channel>,
    number: u64,
}

impl Orders {
    /// Attaches the volume and has its writes kept, its disk at `step`.
    fn begin(storage: &StorageClient<Channel>, step: u64) -> Self {
        let mut orders = Self {
            runtime: Handle::current(),
            storage: storage.clone(),
            number: 0,
        };
        attach(&orders.runtime, storage);
        orders.number = orders.pend(step).pending;
        orders
    }

    fn pend(&self, step: u64) -> PendAnswer {
        self.runtime
            .block_on(self.storage.clone().pend(PendRequest {
                volume: VOLUME.to_owned(),
                on: true,
                step,
            }))
            .expect("the writes are kept")
            .into_inner()
    }

    fn cut(&self, step: u64) -> Result<CutAnswer, Status> {
        let request = CutRequest {
            volume: VOLUME.to_owned(),
            pending: self.number,
            step,
        };
        self.runtime
            .block_on(self.storage.clone().cut(request))
            .map(tonic::Response::into_inner)
    }

    fn go(&self) -> Result<(), Status> {
        let request = GoRequest {
            volume: VOLUME.to_owned(),
            pending: self.number,
        };
        self.runtime
            .block_on(self.storage.clone().go(request))
            .map(drop)
    }

    fn commit(&self, step: u64) -> Result<(), Status> {
        let request = CommitRequest {
            volume: VOLUME.to_owned(),
            pending: self.number,
            step,
        };
        self.runtime
            .block_on(self.storage.clone().commit(request))
            .map(drop)
    }

    fn abandon(&self, after: u64) -> Result<(), Status> {
        let request = AbandonRequest {
            volume: VOLUME.to_owned(),
            pending: self.number,
            after,
        };
        self.runtime
            .block_on(self.storage.clone().abandon(request))
            .map(drop)
    }
}

/// The machine as it was at a cut: its memory, and what its driver knew.
struct Then {
    memory: Vec<u8>,
    available: u16,
    used: u16,
    in_flight: BTreeMap<u16, Option<u64>>,
    free: Vec<u16>,
    answered: BTreeMap<u64, u32>,
    next_write: u64,
}

impl Machine {
    /// Writes `rounds` times as much as it keeps in flight, each answered.
    fn write(&mut self, vmm: &Vmm, rounds: usize) {
        for _ in 0..rounds {
            self.hand_over();
            vmm.kick.write(1).expect("kicked");
            let waited = std::time::Instant::now();
            while !self.in_flight.is_empty() {
                assert!(waited.elapsed() < PATIENCE, "a write is answered");
                std::thread::sleep(Duration::from_micros(100));
                self.reap();
            }
        }
    }

    fn then(&self) -> Then {
        let mut memory = vec![0; MEMORY];
        self.memory
            .read_slice(&mut memory, GuestAddress(0))
            .expect("read");
        Then {
            memory,
            available: self.available,
            used: self.used,
            in_flight: self.in_flight.clone(),
            free: self.free.clone(),
            answered: self.answered.clone(),
            next_write: self.next_write,
        }
    }

    /// Sets the machine back to `then`, and has its vmm forget what was in
    /// flight since, as it does with a device it sets back.
    fn set_back(&mut self, then: &Then) {
        self.memory
            .write_slice(&then.memory, GuestAddress(0))
            .expect("written");
        self.available = then.available;
        self.used = then.used;
        self.in_flight = then.in_flight.clone();
        self.free = then.free.clone();
        self.answered = then.answered.clone();
        self.next_write = then.next_write;
        self.region = None;
    }

    /// The writes the disk does not hold as they were last made.
    fn not_as_written(&mut self, vmm: &Vmm) -> Vec<u64> {
        (0..512u64)
            .map(|slot| slot * 8)
            .filter(|sector| self.read_back(vmm, *sector) != self.expected(*sector))
            .collect()
    }
}

fn is_not_pending(refused: Result<(), Status>) -> bool {
    let Err(status) = refused else {
        return false;
    };
    let detail: Option<NotPending> =
        virtax_program::failure_detail(&status, "virtax.storage.NotPending");
    detail
        == Some(NotPending {
            volume: VOLUME.to_owned(),
        })
}

fn socket(blocks: &Path) -> PathBuf {
    virtax_storage::vhost_socket(blocks, &VOLUME.into())
}

/// Waits until the storage server has seen the vmm's link break: it takes the
/// volume's socket away.
fn until_let_go(blocks: &Path) {
    let waited = std::time::Instant::now();
    while socket(blocks).exists() {
        assert!(waited.elapsed() < PATIENCE, "the session ends");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Runs `machine` as a vmm of a storage server of this process.
async fn on_a_server(run: impl FnOnce(StorageClient<Channel>, PathBuf) + Send + 'static) {
    virtax_storage::reserve_for_tests(ROOM_KEPT);
    let server = Server::start().await;
    let worker = server.talk().await;
    let answering = tokio::spawn(answer_everything(worker, DISK));
    let (storage, blocks) = (server.storage(), server.blocks());
    tokio::task::spawn_blocking(move || run(storage, blocks))
        .await
        .expect("the machine ran");
    answering.abort();
    server.stop().await;
}

/// Kept no longer, the writes are taken and answered at once, without a Go,
/// which nothing pending could name; and what a machine writes then is on the
/// disk when it is answered.
#[tokio::test]
async fn writes_kept_no_longer_are_taken_again_without_a_go() {
    on_a_server(|storage, blocks| {
        let orders = Orders::begin(&storage, 0);
        let mut machine = Machine::new();
        let vmm = Vmm::connect(&socket(&blocks), &mut machine, 0);
        orders.go().expect("gone on");
        machine.write(&vmm, 2);
        orders.cut(1).expect("cut");
        orders.commit(1).expect("committed");
        orders
            .runtime
            .block_on(orders.storage.clone().pend(PendRequest {
                volume: VOLUME.to_owned(),
                on: false,
                step: 0,
            }))
            .expect("the writes are kept no longer");
        assert!(is_not_pending(orders.go()), "nothing is left to go on");
        machine.write(&vmm, 4);
        assert_eq!(machine.not_as_written(&vmm), Vec::<u64>::new());
    })
    .await;
}

/// The link breaks and the storage server lives: attached again by the same
/// vmm, the volume is served with every write kept, under the same number,
/// and a step cut before is committed after.
#[tokio::test]
async fn a_link_that_breaks_loses_none_of_the_writes_kept_pending() {
    on_a_server(|storage, blocks| {
        let mut machine = Machine::new();
        let orders = Orders::begin(&storage, 0);
        let vmm = Vmm::connect(&socket(&blocks), &mut machine, 0);
        orders.go().expect("gone on");
        machine.write(&vmm, 4);
        let cut = orders.cut(1).expect("cut");
        assert_eq!(cut.rings.len(), 1);
        assert_eq!(cut.rings[0].next, u32::from(machine.used));
        assert_eq!(cut.writes, 64);
        orders.go().expect("gone on");
        machine.write(&vmm, 4);

        drop(vmm);
        until_let_go(&blocks);
        attach(&orders.runtime, &storage);
        let again = orders.pend(7);
        assert_eq!(again.pending, orders.number, "what keeps them is the same");
        assert_eq!(again.committed, 0, "whatever step the vmm says");
        let used = machine.used;
        let vmm = Vmm::connect(&socket(&blocks), &mut machine, used);
        orders.go().expect("gone on");
        assert_eq!(machine.not_as_written(&vmm), [0; 0]);
        orders.commit(1).expect("committed");
        let cut = orders.cut(2).expect("cut");
        assert_eq!(cut.writes, 64, "step 1 is on the disk, step 2 is not");
        orders.commit(2).expect("committed");
        orders
            .commit(2)
            .expect("and committed again, for a lost answer");
        orders.go().expect("gone on");
        assert_eq!(machine.not_as_written(&vmm), [0; 0]);
        vmm.save();
    })
    .await;
}

/// A step given up on a live storage server: the machine set back to the cut
/// before reads the disk as it was then, and goes through the step again.
#[tokio::test]
async fn a_machine_set_back_finds_its_disk_as_it_was_at_the_cut() {
    on_a_server(|storage, blocks| {
        let mut machine = Machine::new();
        let orders = Orders::begin(&storage, 0);
        let mut vmm = Vmm::connect(&socket(&blocks), &mut machine, 0);
        orders.go().expect("gone on");
        // More than the disk's 512 places, so that later steps write over
        // what earlier ones wrote.
        machine.write(&vmm, 34);
        for step in 1..=5 {
            orders.cut(step).expect("cut");
            let then = machine.then();
            orders.go().expect("gone on");
            if step % 2 == 0 {
                orders
                    .commit(step)
                    .expect("committed as the next step runs");
            }
            machine.write(&vmm, 3);
            machine.hand_over();
            vmm.kick.write(1).expect("kicked");
            orders.abandon(step).expect("given up");
            vmm.save();
            machine.set_back(&then);
            until_detached(&orders, &blocks);
            attach(&orders.runtime, &storage);
            assert_eq!(orders.pend(step).pending, orders.number);
            let used = machine.used;
            vmm = Vmm::connect(&socket(&blocks), &mut machine, used);
            orders.go().expect("gone on");
            assert_eq!(
                machine.not_as_written(&vmm),
                [0; 0],
                "step {step}: sectors not as at the cut"
            );
            machine.write(&vmm, 5);
        }
        let twice = machine.answered.values().filter(|n| **n != 1).count();
        assert_eq!(twice, 0, "writes answered more than once");
        vmm.save();
    })
    .await;
}

/// Lets go of the volume by name, which forgets nothing of what is pending:
/// the vmm is still there.
fn until_detached(orders: &Orders, blocks: &Path) {
    drop(
        orders
            .runtime
            .block_on(orders.storage.clone().detach(DetachRequest {
                volume: VOLUME.to_owned(),
                attachment: 0,
            })),
    );
    until_let_go(blocks);
}

/// A storage server as `server_to_kill` makes it, with a worker that answers
/// it: its process, its sockets and what the cluster knows after.
struct Doomed {
    directory: tempfile::TempDir,
    child: std::process::Child,
    blocks: PathBuf,
    cluster: FakeCluster,
    answering: tokio::task::JoinHandle<()>,
}

impl Doomed {
    async fn start(kill: Option<(&'static str, u32)>) -> Self {
        virtax_storage::reserve_for_tests(ROOM_KEPT);
        let directory = tempfile::tempdir().expect("a directory");
        let (child, blocks, link) = server_to_kill(directory.path(), kill);
        let worker = FakeWorker::open(&link).await;
        let cluster = worker.cluster.clone();
        let answering = tokio::spawn(answer_everything(worker, DISK));
        Self {
            directory,
            child,
            blocks,
            cluster,
            answering,
        }
    }

    /// The storage server started after it over the same local store.
    async fn second(self) -> (Server, tokio::task::JoinHandle<()>, tempfile::TempDir) {
        self.answering.abort();
        let module = FakeModule::default();
        let server = Server::start_in(
            module.clone(),
            Arc::new(module),
            Some(pool_under(self.directory.path())),
            Some(self.directory.path().join("local")),
        )
        .await;
        let mut worker = server.talk().await;
        worker.cluster = self.cluster;
        let answering = tokio::spawn(answer_everything(worker, DISK));
        (server, answering, self.directory)
    }
}

/// The storage server is killed between two commits: the next one says that
/// what was pending is not there, and its disk is what the last commit made
/// it. The machine set back to that step reads just that.
#[tokio::test]
async fn a_server_killed_between_commits_leaves_the_disk_at_the_last_one_and_says_so() {
    let mut doomed = Doomed::start(None).await;
    let (storage, blocks) = (
        StorageClient::new(virtax_program::unix_channel(&doomed.blocks)),
        doomed.blocks.clone(),
    );
    let (mut machine, then, number) = tokio::task::spawn_blocking(move || {
        let mut machine = Machine::new();
        let orders = Orders::begin(&storage, 0);
        let vmm = Vmm::connect(&socket(&blocks), &mut machine, 0);
        orders.go().expect("gone on");
        machine.write(&vmm, 6);
        orders.cut(1).expect("cut");
        let then = machine.then();
        orders.go().expect("gone on");
        orders.commit(1).expect("committed");
        machine.write(&vmm, 6);
        orders.cut(2).expect("cut");
        orders.go().expect("gone on");
        machine.write(&vmm, 2);
        (machine, then, orders.number)
    })
    .await
    .expect("the machine ran");
    doomed.child.kill().expect("killed");
    doomed.child.wait().expect("it ended");

    let (second, answering, _directory) = doomed.second().await;
    let (storage, blocks) = (second.storage(), second.blocks());
    tokio::task::spawn_blocking(move || {
        let before = Orders {
            runtime: Handle::current(),
            storage: storage.clone(),
            number,
        };
        assert!(is_not_pending(before.commit(2)));
        assert!(is_not_pending(before.abandon(1)));
        let orders = Orders::begin(&storage, 1);
        assert_ne!(orders.number, number, "what keeps the writes is another");
        assert!(is_not_pending(before.go()));
        machine.set_back(&then);
        let used = machine.used;
        let vmm = Vmm::connect(&socket(&blocks), &mut machine, used);
        orders.go().expect("gone on");
        assert_eq!(machine.not_as_written(&vmm), [0; 0]);
        machine.write(&vmm, 6);
        orders.cut(2).expect("the step is gone through again");
        orders.commit(2).expect("and committed");
        orders.go().expect("gone on");
        assert_eq!(machine.not_as_written(&vmm), [0; 0]);
        vmm.save();
    })
    .await
    .expect("the machine ran on");
    answering.abort();
    second.stop().await;
}

/// The storage server is killed as a commit has written so many of its
/// writes: its answer never comes, the next server says that what was pending
/// is not there, and the disk holds the first of the step's writes and none
/// of the rest. Neither step is whole on it: the machine cannot go on.
#[tokio::test]
async fn a_server_killed_in_a_commit_leaves_the_first_of_its_writes_and_says_they_are_gone() {
    const WRITTEN: u32 = 37;
    let mut doomed = Doomed::start(Some(("committing", WRITTEN))).await;
    let (storage, blocks) = (
        StorageClient::new(virtax_program::unix_channel(&doomed.blocks)),
        doomed.blocks.clone(),
    );
    let (mut machine, number) = tokio::task::spawn_blocking(move || {
        let mut machine = Machine::new();
        let orders = Orders::begin(&storage, 0);
        let vmm = Vmm::connect(&socket(&blocks), &mut machine, 0);
        orders.go().expect("gone on");
        machine.write(&vmm, 6);
        orders.cut(1).expect("cut");
        orders.go().expect("gone on");
        let refused = orders.commit(1).expect_err("the server ends as it writes");
        assert_ne!(refused.code(), tonic::Code::FailedPrecondition);
        (machine, orders.number)
    })
    .await
    .expect("the machine ran");
    doomed.child.wait().expect("it ended");

    let (second, answering, _directory) = doomed.second().await;
    let (storage, blocks) = (second.storage(), second.blocks());
    tokio::task::spawn_blocking(move || {
        let orders = Orders {
            runtime: Handle::current(),
            storage: storage.clone(),
            number,
        };
        assert!(
            is_not_pending(orders.commit(1)),
            "asked again, the vmm is told that the step can no longer be written"
        );
        attach(&orders.runtime, &storage);
        let used = machine.used;
        let vmm = Vmm::connect(&socket(&blocks), &mut machine, used);
        // The writes were taken by several threads, so which came first of
        // those in flight together is not known: the disk has as many places
        // written as entries were, each whole.
        let mut there = 0;
        for write in 0..machine.next_write {
            let bytes = machine.read_back(&vmm, write * 8);
            let wanted = u8::try_from(write % 251).expect("a byte");
            match bytes == vec![wanted; 4096] {
                true if write % 251 != 0 => there += 1,
                _ => assert_eq!(bytes, vec![0; 4096], "write {write} is there in part"),
            }
            if write >= u64::from(WRITTEN).next_multiple_of(u64::from(DEPTH)) {
                assert_eq!(bytes, vec![0; 4096], "write {write} came later");
            }
        }
        assert!(
            there == WRITTEN || there == WRITTEN - 1,
            "{there} writes are there: the first, of zeroes, cannot be told"
        );
        vmm.save();
    })
    .await
    .expect("the disk is read");
    answering.abort();
    second.stop().await;
}

const PENDED_BLOCKS: &str = "VIRTAX_TEST_PENDED_BLOCKS";

/// A vmm that has its writes kept, makes some, says so with its number, and
/// is gone once its input ends.
#[tokio::test]
#[ignore = "run by a_vmm_that_goes_away_takes_its_pending_writes_with_it, as a process of its own"]
async fn helper_vmm_that_goes() {
    let Some(blocks) = std::env::var_os(PENDED_BLOCKS).map(PathBuf::from) else {
        return;
    };
    let storage = StorageClient::new(virtax_program::unix_channel(&blocks));
    tokio::task::spawn_blocking(move || {
        let mut machine = Machine::new();
        let orders = Orders::begin(&storage, 0);
        let vmm = Vmm::connect(&socket(&blocks), &mut machine, 0);
        orders.go().expect("gone on");
        machine.write(&vmm, 2);
        orders.cut(1).expect("cut");
        println!("PENDING {}", orders.number);
        use std::io::{Read as _, Write as _};
        std::io::stdout().flush().expect("said");
        let _ = std::io::stdin().read(&mut [0; 1]);
        std::process::exit(0);
    })
    .await
    .expect("it ends before");
}

/// The vmm's process ends with writes pending: they are forgotten, and
/// whoever attaches the volume next finds the disk at the last commit. While
/// it lived, no other process could order anything about them.
#[tokio::test]
async fn a_vmm_that_goes_away_takes_its_pending_writes_with_it() {
    on_a_server(|storage, blocks| {
        let mut child = helper("carry::pending::helper_vmm_that_goes")
            .arg("--nocapture")
            .env(PENDED_BLOCKS, &blocks)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("the vmm runs");
        let number = {
            use std::io::BufRead as _;
            std::io::BufReader::new(child.stdout.take().expect("its output"))
                .lines()
                .map(|line| line.expect("read"))
                .find_map(|line| line.trim().strip_prefix("PENDING ").map(str::to_owned))
                .expect("it said its number")
                .parse()
                .expect("a number")
        };
        let others = Orders {
            runtime: Handle::current(),
            storage: storage.clone(),
            number,
        };
        assert!(is_not_pending(others.commit(1)), "of another process");
        drop(child.stdin.take());
        child.wait().expect("it ended");
        until_let_go(&blocks);

        let orders = Orders::begin(&storage, 0);
        assert_ne!(orders.number, number);
        let mut machine = Machine::new();
        let vmm = Vmm::connect(&socket(&blocks), &mut machine, 0);
        orders.go().expect("gone on");
        assert_eq!(
            machine.not_as_written(&vmm),
            [0; 0],
            "the disk has none of its writes"
        );
        let cut = orders.cut(1).expect("cut");
        assert_eq!((cut.writes, cut.bytes), (0, 0));
        vmm.save();
    })
    .await;
}
