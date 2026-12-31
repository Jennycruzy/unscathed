//! A machine held still and set back, where it is, to a state it had: under
//! work that knows its own results (try/unbroken.c), first to the state just
//! taken, again and again, then to one it ran on from for a while, its memory
//! and its disk put back by hand, then with its disk put back by the storage
//! server that keeps its writes pending, whose link breaks meanwhile, then with
//! the frames it sent kept pending too, none of which reaches the host before
//! its step is sent.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tonic::transport::Server;
use tonic::{Request, Response, Status};
use virtax_machine::{
    Block, BlockName, Blocks, Boot, By, Bytes, Machine, MachineAddress, MachineId, Most, Net,
    NetName, VolumeName,
};
use virtax_storage::storage_server::{self, StorageServer};
use virtax_storage::vhost;
use virtax_storage::{
    AbandonAnswer, AbandonRequest, AttachAnswer, AttachRequest, CommitAnswer, CommitRequest,
    CutAnswer, CutRequest, DetachAnswer, DetachRequest, GoAnswer, GoRequest, NotPending,
    PendAnswer, PendRequest, RingStands,
};
use virtax_vmm::fitting::{self, Fittings, Largest, Tap, TapName};
use virtax_vmm::proto::saved;
use virtax_vmm::storage::{Storage, Undone};
use virtax_vmm::vm::virtio::net_pending::Pending;
use virtax_vmm::vm::{Backing, Beginning, Ending, Setup, Vm, memory};

const UP: &str = "virtax-guest: up";
const COMMAND_LINE: &str =
    "console=ttyS0 root=/dev/vda rw init=/init panic=-1 virtax_address=10.99.0.2";
const MEMORY: u64 = 256 << 20;
/// How many times the machine is set back to the state just taken, and to one
/// it ran on from, unless VIRTAX_TRY_ROUNDS says otherwise.
const SAME: usize = 10_000;
const BEFORE: usize = 300;
/// How long either goes on at most.
const LONGEST: Duration = Duration::from_secs(30 * 60);

fn wanted(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

fn number(name: &str, otherwise: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(otherwise)
}

struct FileBlock {
    file: Arc<File>,
    size: u64,
}

impl vhost::Block for FileBlock {
    type Error = std::io::Error;

    fn size(&self) -> u64 {
        self.size
    }

    fn read(&self, at: u64, into: &mut [u8]) -> std::io::Result<()> {
        self.file.read_exact_at(into, at)
    }

    fn write(&self, at: u64, data: &[u8]) -> std::io::Result<()> {
        self.file.write_all_at(data, at)
    }

    fn write_zeroes(&self, at: u64, len: u64) -> std::io::Result<()> {
        let zeroes = vec![0u8; usize::try_from(len).map_err(std::io::Error::other)?];
        self.file.write_all_at(&zeroes, at)
    }

    fn discard(&self, _at: u64, _len: u64) -> std::io::Result<()> {
        Ok(())
    }

    fn flush(&self) -> std::io::Result<()> {
        self.file.sync_data()
    }
}

struct Plenty;

impl vhost::Room for Plenty {
    fn free(&self) -> std::io::Result<vhost::Free> {
        Ok(vhost::Free {
            free: 1 << 40,
            total: 1 << 40,
        })
    }
}

/// A volume of the stand-in: what its vmms are served through, and the link
/// to the one it has.
struct Volume {
    kept: Arc<vhost::Pending<FileBlock>>,
    file: Arc<File>,
    /// What the orders about its pending writes name them by.
    number: u64,
    link: Option<UnixStream>,
    /// How many links it was served on so far.
    links: usize,
}

impl Volume {
    fn of(file: &Arc<File>) -> Self {
        Self {
            kept: Self::kept(file),
            file: file.clone(),
            number: 1,
            link: None,
            links: 0,
        }
    }

    fn kept(file: &Arc<File>) -> Arc<vhost::Pending<FileBlock>> {
        let size = file.metadata().expect("the disk is there").len();
        let block = Arc::new(FileBlock {
            file: file.clone(),
            size,
        });
        Arc::new(vhost::Pending::new(block, Arc::default(), vhost::MOST))
    }
}

/// A storage server that serves each of its volumes from a file, on the
/// socket the vmm looks for it at, once attached.
#[derive(Clone)]
struct Served {
    volumes: Arc<Mutex<BTreeMap<String, Volume>>>,
    vhost: PathBuf,
    watcher: Arc<vhost::Watcher>,
    listening: Arc<Mutex<BTreeMap<String, ()>>>,
}

impl Served {
    fn listen(&self, volume: &str) {
        let socket = virtax_vmm::storage::socket(&self.vhost, &VolumeName::from(volume));
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).expect("the stand-in listens");
        let volumes = self.volumes.clone();
        let (watcher, volume) = (self.watcher.clone(), volume.to_owned());
        std::thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                let kept = {
                    let mut volumes = volumes.lock().expect("the lock is not poisoned");
                    let volume = volumes.get_mut(&volume).expect("a volume");
                    volume.link = Some(stream.try_clone().expect("a copy of the link"));
                    volume.links += 1;
                    volume.kept.clone()
                };
                let mapped = Arc::new(vhost::Mapped::default());
                let around = vhost::Around {
                    channel: &vhost::Channel::default(),
                    watcher: &watcher,
                    volume: &volume,
                    mapped: &mapped,
                };
                let _ = vhost::serve(stream, kept, [7; vhost::ID_BYTES], 2, around);
                // The copy kept to break it would keep the link open.
                let mut volumes = volumes.lock().expect("the lock is not poisoned");
                volumes.get_mut(&volume).expect("a volume").link = None;
            }
        });
    }

    fn with<T>(&self, volume: &str, act: impl FnOnce(&mut Volume) -> T) -> T {
        let mut volumes = self.volumes.lock().expect("the lock is not poisoned");
        act(volumes.get_mut(volume).expect("a volume"))
    }

    /// Breaks the link of `volume`; with `forgets`, as a storage server that
    /// is killed and started again does: what was pending is gone.
    fn break_link(&self, volume: &str, forgets: bool) {
        self.with(volume, |volume| {
            if forgets {
                volume.kept = Volume::kept(&volume.file);
                volume.number += 1;
            }
            let link = volume.link.as_ref().expect("a link");
            link.shutdown(std::net::Shutdown::Both).expect("it breaks");
        });
    }

    /// Carries out `order` on what keeps the writes of `volume` pending, if
    /// it still goes by `number`.
    async fn order<T: Send + 'static>(
        &self,
        volume: String,
        number: u64,
        order: impl FnOnce(&vhost::Pending<FileBlock>) -> Result<T, vhost::pending::Refused>
        + Send
        + 'static,
    ) -> Result<T, Status> {
        let kept = self.with(&volume, |of| (of.number == number).then(|| of.kept.clone()));
        let Some(kept) = kept else {
            return Err(virtax_program::failure(
                tonic::Code::FailedPrecondition,
                "nothing keeps them",
                "virtax.storage.NotPending",
                &NotPending { volume },
            ));
        };
        tokio::task::spawn_blocking(move || order(&kept))
            .await
            .expect("the order is carried out")
            .map_err(|refused| Status::unavailable(refused.to_string()))
    }
}

#[tonic::async_trait]
impl storage_server::Storage for Served {
    async fn attach(
        &self,
        request: Request<AttachRequest>,
    ) -> Result<Response<AttachAnswer>, Status> {
        let volume = request.into_inner().volume;
        let known = self
            .volumes
            .lock()
            .expect("the lock is not poisoned")
            .contains_key(&volume);
        if !known {
            return Err(Status::not_found("no such volume"));
        }
        let first = self
            .listening
            .lock()
            .expect("the lock is not poisoned")
            .insert(volume.clone(), ())
            .is_none();
        if first {
            let served = self.clone();
            let named = volume.clone();
            tokio::task::spawn_blocking(move || served.listen(&named))
                .await
                .expect("the try is set up");
        }
        Ok(Response::new(AttachAnswer {
            attached: volume,
            ..Default::default()
        }))
    }

    async fn detach(
        &self,
        request: Request<DetachRequest>,
    ) -> Result<Response<DetachAnswer>, Status> {
        Ok(Response::new(DetachAnswer {
            detached: request.into_inner().volume,
            ..Default::default()
        }))
    }

    async fn pend(&self, request: Request<PendRequest>) -> Result<Response<PendAnswer>, Status> {
        let PendRequest { volume, step, .. } = request.into_inner();
        let pending = self.with(&volume, |volume| volume.number);
        let committed = self
            .order(volume, pending, move |kept| {
                kept.keep(step)?;
                Ok(kept.stands().committed)
            })
            .await?;
        Ok(Response::new(PendAnswer { pending, committed }))
    }

    async fn cut(&self, request: Request<CutRequest>) -> Result<Response<CutAnswer>, Status> {
        let request = request.into_inner();
        let step = request.step;
        let stood = self
            .order(request.volume, request.pending, move |kept| kept.cut(step))
            .await?;
        Ok(Response::new(CutAnswer {
            rings: stood
                .into_iter()
                .map(|stood| RingStands {
                    ring: u32::try_from(stood.ring).expect("a ring"),
                    next: stood.next.into(),
                })
                .collect(),
            ..Default::default()
        }))
    }

    async fn go(&self, request: Request<GoRequest>) -> Result<Response<GoAnswer>, Status> {
        let request = request.into_inner();
        self.order(request.volume, request.pending, |kept| kept.go())
            .await?;
        Ok(Response::new(GoAnswer {}))
    }

    async fn commit(
        &self,
        request: Request<CommitRequest>,
    ) -> Result<Response<CommitAnswer>, Status> {
        let request = request.into_inner();
        let step = request.step;
        self.order(request.volume, request.pending, move |kept| {
            kept.commit(step)
        })
        .await?;
        Ok(Response::new(CommitAnswer {}))
    }

    async fn abandon(
        &self,
        request: Request<AbandonRequest>,
    ) -> Result<Response<AbandonAnswer>, Status> {
        let request = request.into_inner();
        let after = request.after;
        self.order(request.volume, request.pending, move |kept| {
            kept.abandon(after)
        })
        .await?;
        Ok(Response::new(AbandonAnswer {}))
    }
}

struct Console(Arc<Mutex<String>>);

impl Console {
    fn open() -> (Self, virtax_vmm::vm::serial::Output) {
        let (out, mut written) = virtax_vmm::vm::serial::output();
        let seen = Arc::new(Mutex::new(String::new()));
        let filling = seen.clone();
        tokio::spawn(async move {
            while let Some(bytes) = written.recv().await {
                filling
                    .lock()
                    .expect("the lock is not poisoned")
                    .push_str(&String::from_utf8_lossy(&bytes));
            }
        });
        (Self(seen), out)
    }

    async fn wait(&self, wanted: &str) {
        self.wait_since(wanted, 0).await;
    }

    /// Waits for `wanted` after the first `from` bytes of what was said.
    async fn wait_since(&self, wanted: &str, from: usize) {
        let until = Instant::now() + Duration::from_secs(60);
        while !self.0.lock().expect("the lock is not poisoned")[from..].contains(wanted) {
            if Instant::now() >= until {
                let seen = self.0.lock().expect("the lock is not poisoned").clone();
                let tail: String = seen
                    .chars()
                    .rev()
                    .take(3000)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                panic!("the machine never said {wanted:?}; its console ends with:\n{tail}");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

async fn type_line(vm: &Vm, line: &str) {
    let line = format!("{line}\n");
    let mut rest = line.as_bytes();
    while !rest.is_empty() {
        rest = &rest[vm.type_in(rest)..];
        if !rest.is_empty() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}

/// What try/unbroken.c answers.
#[derive(Debug, Clone, Copy)]
struct Told {
    asked: u64,
    marked: u64,
    broken: u64,
    sums: u64,
    clocks: u64,
    sleeps: u64,
    disk: u64,
    now: u64,
    late: u64,
    gap: u64,
}

/// The host's end of the machine's net, over which it asks unbroken.
struct Asking {
    socket: UdpSocket,
    asked: u64,
}

impl Asking {
    fn new() -> Self {
        let socket = UdpSocket::bind("10.99.0.1:0").expect("the tap has the host's address");
        socket
            .connect(("10.99.0.2", 7))
            .expect("the machine's address");
        socket
            .set_read_timeout(Some(Duration::from_millis(500)))
            .expect("a time to wait");
        Self { socket, asked: 0 }
    }

    /// Asks the machine as [`Self::ask`] does, and waits for no answer.
    fn tell(&mut self, mark: u64) {
        self.asked += 1;
        let mut words = Vec::from(self.asked.to_le_bytes());
        words.extend(mark.to_le_bytes());
        // Refused while nothing listens yet: asked again.
        let _ = self.socket.send(&words);
    }

    /// Asks the machine how it is, and to remember `mark` unless it is 0. A
    /// datagram may be lost on its way: it is asked again, for 10 s at most.
    fn ask(&mut self, mark: u64) -> Told {
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            self.tell(mark);
            let mut answer = [0u8; 80];
            while let Ok(80) = self.socket.recv(&mut answer) {
                let mut words = answer
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|word| u64::from_le_bytes(*word));
                let mut next = || words.next().expect("ten words");
                let told = Told {
                    asked: next(),
                    marked: next(),
                    broken: next(),
                    sums: next(),
                    clocks: next(),
                    sleeps: next(),
                    disk: next(),
                    now: next(),
                    late: next(),
                    gap: next(),
                };
                // Not one to a question asked before.
                if told.asked == self.asked {
                    return told;
                }
            }
        }
        panic!("the machine answers no more");
    }
}

/// What each step took, over all rounds.
#[derive(Default)]
struct Steps {
    order: Vec<String>,
    all: BTreeMap<String, Vec<u128>>,
}

impl Steps {
    fn add(&mut self, step: &str, us: u128) {
        if !self.all.contains_key(step) {
            self.order.push(step.to_owned());
        }
        self.all.entry(step.to_owned()).or_default().push(us);
    }

    fn said(&self) -> String {
        let step = |step: &String| {
            let mut values = self.all[step].clone();
            values.sort_unstable();
            format!(
                "{step}={}/{}/{}",
                values[values.len() / 2],
                values[(values.len() * 99 / 100).min(values.len() - 1)],
                values[values.len() - 1]
            )
        };
        self.order.iter().map(step).collect::<Vec<_>>().join(" ")
    }
}

/// A machine running unbroken, and all that serves it.
struct Running {
    vm: Vm,
    asking: Asking,
    console: Console,
    memory: Arc<File>,
    disk: Arc<File>,
    storage: Storage,
    served: Served,
    stop: CancellationToken,
    _directory: tempfile::TempDir,
}

/// Boots a machine of one processor with its root on a vhost-user disk, the
/// program VIRTAX_TRY_PROGRAM on a second, and a net on VIRTAX_TRY_TAP, and
/// starts the program in it, given `more` besides its directory.
async fn running(more: &str) -> Running {
    virtax_program::logs();
    let tap = wanted("VIRTAX_TRY_TAP");
    let directory = tempfile::tempdir().expect("a directory");
    let mut files = BTreeMap::new();
    let mut blocks = Vec::new();
    for (name, from) in [
        ("root", "VIRTAX_TRY_ROOT"),
        ("program", "VIRTAX_TRY_PROGRAM"),
    ] {
        let volume = format!("virtax-try-back-{name}");
        let path = directory.path().join(name);
        std::fs::copy(wanted(from), &path).expect("the disk is copied");
        let file = File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the disk opens");
        // A disk is of whole MiB: the program's own length is not.
        let length = file.metadata().expect("its length").len();
        file.set_len(length.next_multiple_of(1 << 20))
            .expect("the disk is made whole");
        files.insert(volume.clone(), Arc::new(file));
        blocks.push(Block {
            name: BlockName::from(name),
            volume: VolumeName::from(volume.as_str()),
        });
    }
    let disk = files["virtax-try-back-root"].clone();
    let vhost = directory.path().join("vhost");
    std::fs::create_dir(&vhost).expect("the try is set up");
    let served = Served {
        volumes: Arc::new(Mutex::new(
            files
                .iter()
                .map(|(name, file)| (name.clone(), Volume::of(file)))
                .collect(),
        )),
        vhost,
        watcher: vhost::Watcher::start(Arc::new(Plenty), vhost::BUDGET).expect("a watcher"),
        listening: Arc::default(),
    };
    let stop = CancellationToken::new();
    let socket = directory.path().join("blocks.sock");
    {
        let (socket, stop) = (socket.clone(), stop.clone());
        let router = Server::builder().add_service(StorageServer::new(served.clone()));
        tokio::spawn(async move { virtax_program::serve_unix(router, &socket, stop).await });
    }
    while !socket.exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let storage = Storage::new(&socket, tokio::runtime::Handle::current());
    let orders = storage.clone();
    let first = blocks.remove(0);
    let machine = Machine {
        id: MachineId::from("virtax-try-back"),
        cpus: 1,
        memory: Bytes(MEMORY),
        most: Most {
            cpus: 1,
            memory: Bytes(MEMORY),
        },
        boot: Boot {
            by: By::Kernel,
            block: first.name.clone(),
        },
        blocks: Blocks {
            first,
            rest: blocks,
        },
        nets: vec![Net {
            name: NetName::from("eth0"),
            address: MachineAddress::from("10.99.0.2"),
        }],
    };
    let fittings = Fittings {
        interrupt_controller: fitting::InterruptController::GicV3,
        seen: None,
        boot: fitting::Boot::Kernel {
            kernel: wanted("VIRTAX_TRY_KERNEL").into(),
            command_line: COMMAND_LINE.into(),
            initramfs: None,
        },
        taps: BTreeMap::from([(
            NetName::from("eth0"),
            Tap {
                tap: TapName::from(tap),
                largest: Largest::USUAL,
            },
        )]),
        memory: None,
        files: Default::default(),
        state: None,
        assets: None,
    };
    let memory = Arc::new(memory::plain(MEMORY).expect("memory is made"));
    let backing = Backing::File(memory.clone());
    let (console, out) = Console::open();
    let vm = tokio::task::spawn_blocking(move || {
        let (endings, _ended) = mpsc::unbounded_channel::<Ending>();
        Vm::start(
            Setup {
                machine: &machine,
                fittings: &fittings,
                memory: &backing,
                storage: &storage,
                assets: None,
                out,
                endings,
            },
            Beginning::Boot,
        )
    })
    .await
    .expect("the try is set up")
    .expect("the machine boots");
    console.wait(UP).await;
    type_line(
        &vm,
        &format!(
            "dd if=/dev/vdb of=/unbroken bs=1M 2>/dev/null; chmod 755 /unbroken; /unbroken / {more} &"
        ),
    )
    .await;
    console.wait("unbroken: running").await;
    Running {
        vm,
        asking: Asking::new(),
        console,
        memory,
        disk,
        storage: orders,
        served,
        stop,
        _directory: directory,
    }
}

impl Running {
    /// Asks the machine how it is, and holds it to having done its work right,
    /// and to every part of it having gone on since `before`.
    fn sound(&mut self, before: Option<Told>, round: usize) -> Told {
        let told = self.asking.ask(0);
        assert_eq!(
            told.broken,
            0,
            "round {round}: the machine found its work broken: {told:?}\n{}",
            self.console.0.lock().expect("the lock is not poisoned")
        );
        if let Some(before) = before {
            assert!(
                told.now > before.now,
                "round {round}: the machine's clock went back: {before:?} then {told:?}"
            );
            assert!(
                told.sums > before.sums
                    && told.clocks > before.clocks
                    && told.sleeps > before.sleeps
                    && told.disk > before.disk,
                "round {round}: a part of the machine's work stands still: {before:?} then {told:?}"
            );
        }
        told
    }

    async fn end(self) {
        self.stop.cancel();
        let vm = self.vm;
        tokio::task::spawn_blocking(move || drop(vm))
            .await
            .expect("the try ends");
    }
}

/// What of the processor `now` is not as `then` has it, but for what moves
/// while a machine is held or as it is set back: its clocks, and what its
/// devices raise in its local APIC.
fn differing(now: &saved::State, then: &saved::State) -> Vec<String> {
    // The TSC and its deadline, and KVM's counters for Hyper-V's machines.
    const CLOCKS: [u32; 4] = [0x10, 0x6e0, 0x4000_0010, 0x4000_0020];
    let (now, then) = (&now.processors[0], &then.processors[0]);
    let mut found = Vec::new();
    for (part, now, then) in [
        ("processor state", &now.mp_state, &then.mp_state),
        ("registers", &now.regs, &then.regs),
        ("special registers", &now.sregs, &then.sregs),
        ("XSAVE area", &now.xsave, &then.xsave),
        ("extended control registers", &now.xcrs, &then.xcrs),
        ("debug registers", &now.debug_regs, &then.debug_regs),
        ("pending events", &now.events, &then.events),
        ("local APIC", &now.lapic, &then.lapic),
    ] {
        let moves = |at: usize| {
            part == "local APIC" && ((0x200..0x280).contains(&at) || (0x390..0x394).contains(&at))
        };
        if now.len() != then.len() {
            found.push(format!("{part}: {} bytes, not {}", now.len(), then.len()));
        }
        for (at, (now, then)) in now.iter().zip(then).enumerate() {
            if now != then && !moves(at) {
                found.push(format!("{part} at {at:#x}: {now:#x}, not {then:#x}"));
            }
        }
    }
    if now.msrs.len() != then.msrs.len() {
        found.push(format!("{} MSRs, not {}", now.msrs.len(), then.msrs.len()));
    }
    for (now, then) in now.msrs.iter().zip(&then.msrs) {
        if now != then && !CLOCKS.contains(&now.index) {
            found.push(format!(
                "MSR {:#x}: {:#x}, not {:#x}",
                now.index, now.data, then.data
            ));
        }
    }
    found
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "boots a machine from a vhost-user disk: needs root, KVM, vhost-net, VIRTAX_TRY_KERNEL, VIRTAX_TRY_ROOT, VIRTAX_TRY_PROGRAM (try/unbroken.c, static) and VIRTAX_TRY_TAP (10.99.0.1/24)"]
async fn a_machine_set_back_to_the_state_just_taken_again_and_again_works_on_unbroken() {
    let mut running = running("").await;
    let rounds = number("VIRTAX_TRY_ROUNDS", SAME);
    let mut steps = Steps::default();
    let mut told = running.sound(None, 0);
    let first = told;
    let started = Instant::now();
    let mut done = 0;
    while done < rounds && started.elapsed() < LONGEST {
        done += 1;
        // From well under a tick of the machine's to a few of them, so that it
        // is held in the middle of all it does.
        tokio::time::sleep(Duration::from_micros(500 + (done as u64 * 379) % 5000)).await;
        let vm = &running.vm;
        let round = Instant::now();
        let _ = vm.pause();
        let paused = round.elapsed();
        let state = vm.save().expect("the state is taken");
        let taken = round.elapsed();
        let back = vm
            .set_in_place(&state)
            .unwrap_or_else(|error| panic!("round {done}: {error}"));
        let set = round.elapsed();
        if done % 100 == 1 {
            let again = vm.save().expect("the state is taken again");
            let differing = differing(&again, &state);
            assert!(
                differing.is_empty(),
                "round {done}: the processor is not as it was: {differing:?}"
            );
        }
        let resuming = Instant::now();
        vm.resume().expect("the machine runs on");
        let resumed = resuming.elapsed();
        steps.add("pause", paused.as_micros());
        steps.add("save", (taken - paused).as_micros());
        for (step, us) in back {
            steps.add(&format!("back.{step}"), us);
        }
        steps.add("back", (set - taken).as_micros());
        steps.add("resume", resumed.as_micros());
        steps.add("held", (set + resumed).as_micros());
        if done % 100 == 0 {
            told = running.sound(Some(told), done);
        }
    }
    let last = running.sound(None, done);
    println!(
        "\nvirtax-try: set back to the state just taken {done} times in {:.1} s: median/p99/largest us: {}",
        started.elapsed().as_secs_f64(),
        steps.said()
    );
    println!("virtax-try: the machine, before: {first:?}");
    println!("virtax-try: the machine, after: {last:?}");
    println!(
        "virtax-try: its longest sleep of 1 ms took {} us, and its clock was once not read for {} us",
        last.late / 1000,
        last.gap / 1000
    );
    running.end().await;
}

/// Bytes put away by hand, to be put back where they were changed since.
struct Kept {
    file: Arc<File>,
    bytes: Vec<u8>,
}

impl Kept {
    const PAGE: usize = 4096;

    fn new(file: &Arc<File>) -> Self {
        let length = file.metadata().expect("its length").len();
        Self {
            file: file.clone(),
            bytes: vec![0; usize::try_from(length).expect("a length")],
        }
    }

    fn keep(&mut self) {
        self.file
            .read_exact_at(&mut self.bytes, 0)
            .expect("it is read");
    }

    /// Writes back each page that differs; how many did.
    fn put_back(&self) -> usize {
        const PIECE: usize = 1 << 20;
        let mut now = vec![0; PIECE];
        let mut differed = 0;
        for (index, then) in self.bytes.chunks(PIECE).enumerate() {
            let at = index * PIECE;
            let now = &mut now[..then.len()];
            self.file.read_exact_at(now, at as u64).expect("it is read");
            for (page, (then, now)) in then
                .chunks(Self::PAGE)
                .zip(now.chunks(Self::PAGE))
                .enumerate()
            {
                if then != now {
                    self.file
                        .write_all_at(then, (at + page * Self::PAGE) as u64)
                        .expect("it is written back");
                    differed += 1;
                }
            }
        }
        differed
    }
}

/// The machine's memory and its disk are copied by hand as the state is taken,
/// and put back by hand before the state is: nothing here keeps them for it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "boots a machine from a vhost-user disk: needs root, KVM, vhost-net, VIRTAX_TRY_KERNEL, VIRTAX_TRY_ROOT, VIRTAX_TRY_PROGRAM (try/unbroken.c, static) and VIRTAX_TRY_TAP (10.99.0.1/24)"]
async fn a_machine_set_back_with_its_memory_goes_on_from_then_and_its_clock_from_now() {
    let mut running = running("").await;
    let rounds = number("VIRTAX_TRY_ROUNDS", BEFORE);
    let (mut memory, mut disk) = (Kept::new(&running.memory), Kept::new(&running.disk));
    let mut steps = Steps::default();
    let first = running.sound(None, 0);
    let started = Instant::now();
    let (mut done, mut pages, mut blocks) = (0, 0, 0);
    while done < rounds && started.elapsed() < LONGEST {
        done += 1;
        let (then, since) = (2 * done as u64, 2 * done as u64 + 1);
        assert_eq!(running.asking.ask(then).marked, then);
        let _ = running.vm.pause();
        let state = running.vm.save().expect("the state is taken");
        memory.keep();
        disk.keep();
        running.vm.resume().expect("the machine runs on");

        tokio::time::sleep(Duration::from_millis(20)).await;
        let abandoned = running.asking.ask(since);
        assert_eq!(abandoned.marked, since, "the machine ran on");

        let round = Instant::now();
        let _ = running.vm.pause();
        let paused = round.elapsed();
        // The devices write into the machine's memory until they are quiet,
        // as a save leaves them.
        let _ = running.vm.save().expect("the devices are quiet");
        let copying = Instant::now();
        pages += memory.put_back();
        blocks += disk.put_back();
        let copied = copying.elapsed();
        let setting = Instant::now();
        let back = running
            .vm
            .set_in_place(&state)
            .unwrap_or_else(|error| panic!("round {done}: {error}"));
        let set = setting.elapsed();
        let resuming = Instant::now();
        running.vm.resume().expect("the machine runs on");
        steps.add("pause", paused.as_micros());
        steps.add("memory and disk by hand", copied.as_micros());
        for (step, us) in back {
            steps.add(&format!("back.{step}"), us);
        }
        steps.add("back", set.as_micros());
        steps.add("resume", resuming.elapsed().as_micros());

        let told = running.sound(None, done);
        assert_eq!(
            told.marked, then,
            "round {done}: the machine remembers what it was told after the state was taken"
        );
        assert!(
            told.now > abandoned.now,
            "round {done}: the machine's clock went back, from {} to {} ns",
            abandoned.now,
            told.now
        );
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let last = running.sound(Some(first), done);
    println!(
        "\nvirtax-try: set back {done} times to a state it ran on from for 20 ms and more, in {:.1} s, {} pages of memory and {} of the disk put back each time: median/p99/largest us: {}",
        started.elapsed().as_secs_f64(),
        pages / done.max(1),
        blocks / done.max(1),
        steps.said()
    );
    println!("virtax-try: the machine, before: {first:?}");
    println!("virtax-try: the machine, after: {last:?}");
    println!(
        "virtax-try: its longest sleep of 1 ms took {} us, and its clock was once not read for {} us",
        last.late / 1000,
        last.gap / 1000
    );
    running.end().await;
}

/// The volume whose writes are kept pending: the machine's root, which its
/// work writes to and reads back.
const KEPT: &str = "virtax-try-back-root";

/// Runs `order`, which waits for the storage server's answer, off the
/// runtime's threads.
async fn ordered<T: Send + 'static>(
    storage: &Storage,
    order: impl FnOnce(&Storage, &VolumeName) -> T + Send + 'static,
) -> T {
    let storage = storage.clone();
    tokio::task::spawn_blocking(move || order(&storage, &VolumeName::from(KEPT)))
        .await
        .expect("the order is asked for")
}

/// The machine goes on step by step, its writes kept pending by the storage
/// server and each step committed as it runs on, and is set back from the
/// middle of the next: its memory put back by hand, its disk by the server
/// forgetting what it wrote since. In every third round the block's link
/// breaks first, and in every third the server is another by then, with
/// nothing pending: the block is joined to no server until the machine is set
/// back. The last round has the server gone before the step is committed, and
/// the machine cannot go on.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "boots a machine from a vhost-user disk: needs root, KVM, vhost-net, VIRTAX_TRY_KERNEL, VIRTAX_TRY_ROOT, VIRTAX_TRY_PROGRAM (try/unbroken.c, static) and VIRTAX_TRY_TAP (10.99.0.1/24)"]
async fn a_machine_whose_writes_are_kept_pending_is_set_back_with_its_disk_though_its_link_breaks()
{
    let mut running = running("").await;
    let rounds = number("VIRTAX_TRY_ROUNDS", BEFORE);
    let mut memory = Kept::new(&running.memory);
    let mut steps = Steps::default();
    let storage = running.storage.clone();
    let links = |running: &Running| running.served.with(KEPT, |volume| volume.links);
    ordered(&storage, |storage, root| {
        storage.pend(root, 0).expect("kept");
        storage.go(root).expect("gone on");
    })
    .await;
    let first = running.sound(None, 0);
    let started = Instant::now();
    let mut done = 0;
    let mut writes = 0;
    let mut broken = 0;
    while done < rounds && started.elapsed() < LONGEST {
        done += 1;
        let step = done as u64;
        let (then, since) = (2 * step, 2 * step + 1);
        assert_eq!(running.asking.ask(then).marked, then);
        let _ = running.vm.pause();
        let state = running.vm.save().expect("the state is taken");
        let cutting = Instant::now();
        let cut = ordered(&storage, move |storage, root| storage.cut(root, step)).await;
        cut.expect("the step is cut");
        steps.add("cut", cutting.elapsed().as_micros());
        memory.keep();
        running.vm.resume().expect("the machine runs on");
        ordered(&storage, |storage, root| storage.go(root))
            .await
            .expect("gone on");
        writes += running
            .served
            .with(KEPT, |volume| volume.kept.stands().entries);
        let committing = Instant::now();
        ordered(&storage, move |storage, root| storage.commit(root, step))
            .await
            .expect("the step is committed");
        steps.add("commit", committing.elapsed().as_micros());

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(running.asking.ask(since).marked, since, "it ran on");
        let before = links(&running);
        if done % 3 != 0 {
            broken += 1;
            running.served.break_link(KEPT, done % 3 == 2);
            let until = Instant::now() + Duration::from_secs(5);
            while running.vm.lost().is_empty() {
                assert!(Instant::now() < until, "round {done}: the block is lost");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            if done < 7 {
                // Longer than a block that may be joined again waits.
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            assert_eq!(running.vm.lost(), ["root"]);
        }

        let _ = running.vm.pause();
        if done % 3 != 0 {
            let refused = running.vm.resume().expect_err("not before it is set back");
            assert_eq!(refused, ["root"]);
        }
        // The devices write into the machine's memory until they are quiet,
        // as a save leaves them. The resume, though refused, had set the
        // others going.
        let _ = running.vm.save().expect("the devices are quiet");
        assert_eq!(links(&running), before, "round {done}: joined to no server");
        let abandoning = Instant::now();
        ordered(&storage, move |storage, root| storage.abandon(root, step))
            .await
            .expect("the writes since are forgotten");
        steps.add("abandon", abandoning.elapsed().as_micros());
        memory.put_back();
        running
            .vm
            .set_in_place(&state)
            .unwrap_or_else(|error| panic!("round {done}: {error}"));
        running.vm.resume().expect("the machine runs on");
        ordered(&storage, |storage, root| storage.go(root))
            .await
            .expect("gone on");
        assert_eq!(links(&running), before + usize::from(done % 3 != 0));
        let told = running.sound(None, done);
        assert_eq!(
            told.marked, then,
            "round {done}: the machine remembers what it was told after the step"
        );
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let last = running.sound(Some(first), done);
    println!(
        "\nvirtax-try: set back {done} times with its disk, {broken} of them with its link broken, in {:.1} s, {} writes a step: median/p99/largest us: {}",
        started.elapsed().as_secs_f64(),
        writes / done.max(1),
        steps.said()
    );
    println!("virtax-try: the machine, before: {first:?}");
    println!("virtax-try: the machine, after: {last:?}");

    let step = done as u64 + 1;
    ordered(&storage, move |storage, root| {
        storage.cut(root, step).expect("cut");
        storage.go(root).expect("gone on");
    })
    .await;
    running.served.break_link(KEPT, true);
    for _ in 0..2 {
        let lost = ordered(&storage, move |storage, root| storage.commit(root, step)).await;
        assert!(
            matches!(lost, Err(Undone::Lost { step: of, .. }) if of == step),
            "{lost:?}"
        );
    }
    let _ = running.vm.pause();
    assert_eq!(running.vm.resume().expect_err("it never runs on"), ["root"]);
    running.end().await;
}

const NET: &str = "eth0";

/// What the host has of the numbered datagrams the machine sends it.
#[derive(Default)]
struct Heard {
    /// The last number, and the machine's clock as it sent it.
    number: u64,
    now: u64,
    marks: BTreeSet<u64>,
    /// What was not as it is to be: each number once and in order, whole, from
    /// a clock later than the last, and of no step that was abandoned.
    wrong: Vec<String>,
}

impl Heard {
    fn hear(&mut self, datagram: &[u8]) {
        let words = datagram.as_chunks::<8>().0;
        let [number, marked, broken, now] =
            std::array::from_fn(|at| words.get(at).map_or(0, |word| u64::from_le_bytes(*word)));
        let rest = datagram.get(32..).unwrap_or_default();
        if self.number != 0 && number != self.number + 1 {
            self.wrong
                .push(format!("number {number} after {}", self.number));
        }
        if now <= self.now {
            self.wrong
                .push(format!("number {number}, sent at {now} after {}", self.now));
        }
        // What the machine is told in a step to be abandoned is odd.
        if marked % 2 != 0 {
            self.wrong
                .push(format!("number {number} is of a step abandoned: {marked}"));
        }
        let whole = rest.len() as u64 == number * 37 % 1200
            && (number..).zip(rest).all(|(from, byte)| from as u8 == *byte);
        if broken != 0 || !whole {
            self.wrong
                .push(format!("number {number}: whole: {whole}, broken: {broken}"));
        }
        self.number = number;
        self.now = now;
        self.marks.insert(marked);
    }
}

/// The host's end of the numbered datagrams.
struct Numbered {
    port: u16,
    heard: Arc<Mutex<Heard>>,
    stop: Arc<AtomicBool>,
}

impl Numbered {
    fn new() -> Self {
        let socket = UdpSocket::bind("10.99.0.1:0").expect("the tap has the host's address");
        let room: libc::c_int = 64 << 20;
        // SAFETY: SO_RCVBUFFORCE reads one int through the pointer, which outlives the call.
        let set = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUFFORCE,
                (&raw const room).cast(),
                size_of_val(&room) as libc::socklen_t,
            )
        };
        assert_eq!(set, 0, "room for a step's datagrams at once");
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .expect("a time to wait");
        let port = socket.local_addr().expect("its address").port();
        let (heard, stop) = (Arc::<Mutex<Heard>>::default(), Arc::<AtomicBool>::default());
        let (hearing, stopped) = (heard.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut datagram = [0; 2048];
            while !stopped.load(Ordering::Acquire) {
                if let Ok(length) = socket.recv(&mut datagram) {
                    hearing
                        .lock()
                        .expect("the lock is not poisoned")
                        .hear(&datagram[..length]);
                }
            }
        });
        Self { port, heard, stop }
    }

    /// Waits up to `patience` until `there` of what was heard, which holds
    /// nothing wrong; whether it came to be.
    async fn wait(&self, patience: Duration, when: &str, there: impl Fn(&Heard) -> bool) -> bool {
        let until = Instant::now() + patience;
        loop {
            {
                let heard = self.heard.lock().expect("the lock is not poisoned");
                assert!(
                    heard.wrong.is_empty(),
                    "{when}: {:?}",
                    &heard.wrong[..heard.wrong.len().min(8)]
                );
                if there(&heard) {
                    return true;
                }
            }
            if Instant::now() >= until {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    fn number(&self) -> u64 {
        self.heard.lock().expect("the lock is not poisoned").number
    }
}

impl Drop for Numbered {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// How a step's machine is held and its state taken.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cut {
    /// Paused and saved, then its net cut.
    Saved,
    /// Paused, its net cut as it stands, and then saved.
    NetFirst,
    /// As the steps of a machine that is healed: every device stands still,
    /// and none is quieted for the state to be read.
    Standing,
}

impl Cut {
    fn of(round: usize) -> Self {
        [Self::Saved, Self::NetFirst, Self::Standing][round % 3]
    }
}

/// Whether this vmm has a thread that takes a net's frames.
fn takes_frames() -> bool {
    std::fs::read_dir("/proc/self/task")
        .expect("this process's threads")
        .flatten()
        .any(|thread| {
            std::fs::read_to_string(thread.path().join("comm"))
                .is_ok_and(|name| name.trim() == "virtax-heal-tx")
        })
}

impl Running {
    /// Holds the machine and ends step `step` of its disk and its net, kept
    /// pending both, and lets it run on; its state and, with `memory`, what its
    /// memory was then. Its net, cut as it stands before anything else quiets
    /// it, is held to stand where the state says.
    async fn cut(&self, step: u64, memory: Option<&mut Kept>, how: Cut) -> saved::State {
        if how == Cut::Standing {
            return self.cut_standing(step, memory).await;
        }
        let net = NetName::from(NET);
        let _ = self.vm.pause();
        let stood =
            (how == Cut::NetFirst).then(|| self.vm.cut_net(&net, step).expect("the net is cut"));
        let state = self.vm.save().expect("the state is taken");
        match stood {
            None => {
                self.vm.cut_net(&net, step).expect("the net is cut");
            }
            Some(stood) => {
                let device = state.devices.iter().find(|device| device.name == NET);
                let queues = &device
                    .and_then(|device| device.transport.as_ref())
                    .expect("the net's state")
                    .queues;
                let saved: Vec<_> = queues
                    .iter()
                    .map(|queue| queue.position.map(|at| (at.next_avail, at.next_used)))
                    .collect();
                let stood: Vec<_> = stood
                    .iter()
                    .map(|at| at.map(|at| (at.next_avail.into(), at.next_used.into())))
                    .collect();
                assert_eq!(stood, saved, "step {step}: where the net's rings stood");
            }
        }
        ordered(&self.storage, move |storage, root| storage.cut(root, step))
            .await
            .expect("the disk is cut");
        if let Some(memory) = memory {
            memory.keep();
        }
        self.vm.resume().expect("the machine runs on");
        ordered(&self.storage, |storage, root| storage.go(root))
            .await
            .expect("gone on");
        state
    }

    async fn cut_standing(&self, step: u64, memory: Option<&mut Kept>) -> saved::State {
        let cut = ordered(&self.storage, move |storage, root| storage.cut(root, step))
            .await
            .expect("the disk is cut");
        let state = self
            .vm
            .cut_as_a_step(
                step,
                &[(BlockName::from("root"), cut.rings)],
                &[NetName::from(NET)],
            )
            .expect("the step is cut");
        if let Some(memory) = memory {
            memory.keep();
        }
        if step.is_multiple_of(10) {
            // Quieted after all, the machine is where it was read to be.
            let saved = self.vm.save().expect("the state is taken");
            let differing = differing(&saved, &state);
            assert!(differing.is_empty(), "step {step}: {differing:?}");
            for (saved, stood) in saved.devices.iter().zip(&state.devices) {
                assert_eq!(
                    saved.transport, stood.transport,
                    "step {step}: {}",
                    saved.name
                );
            }
        }
        self.vm.go_on_from_a_cut().expect("the machine runs on");
        ordered(&self.storage, |storage, root| storage.go(root))
            .await
            .expect("gone on");
        state
    }

    /// Lets step `step` out: its writes to the disk, then its frames.
    async fn let_out(&self, frames: &Pending, step: u64) {
        ordered(&self.storage, move |storage, root| {
            storage.commit(root, step)
        })
        .await
        .expect("the step is committed");
        frames.send(step).expect("the step is sent");
    }
}

/// The machine sends the host numbered datagrams without end, its frames and
/// its writes kept pending. Step after step is let out, and the machine set
/// back to it from the middle of the next, or of the one after, whose frames are
/// forgotten. It counts the datagrams in its own memory, so it sends the
/// numbers of those forgotten again: one that got out would be heard twice, or
/// would tell of what the machine was only told in the step abandoned, and one
/// lost of a step let out would be missed. Then its frames are kept and kept no
/// more, over and over, as it runs.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "boots a machine from a vhost-user disk: needs root, KVM, vhost-net, VIRTAX_TRY_KERNEL, VIRTAX_TRY_ROOT, VIRTAX_TRY_PROGRAM (try/unbroken.c, static) and VIRTAX_TRY_TAP (10.99.0.1/24)"]
async fn no_frame_of_a_step_abandoned_reaches_the_host_and_every_frame_of_one_sent_does_in_order() {
    let numbered = Numbered::new();
    let mut running = running(&format!("10.99.0.1 {}", numbered.port)).await;
    let rounds = number("VIRTAX_TRY_ROUNDS", BEFORE);
    let net = NetName::from(NET);
    let mut memory = Kept::new(&running.memory);
    let first = running.sound(None, 0);
    ordered(&running.storage, |storage, root| {
        storage.pend(root, 0).expect("kept");
        storage.go(root).expect("gone on");
    })
    .await;
    let frames = running.vm.pend_net(&net, 0).expect("the frames are kept");
    assert!(takes_frames());
    tokio::time::sleep(Duration::from_millis(20)).await;
    let refused = running.vm.pend_net_no_more(&net);
    let refused = refused.expect_err("the machine sent something since");
    assert!(refused.to_string().contains("pending"), "{refused}");
    let absent = running.vm.pend_net(&NetName::from("eth9"), 0);
    assert!(absent.is_err(), "the machine has no such net");
    let started = Instant::now();
    let (mut done, mut step, mut sent, mut forgotten) = (0, 0, 0, 0);
    while done < rounds && started.elapsed() < LONGEST {
        done += 1;
        let round = format!("round {done}");
        let (then, since) = (2 * done as u64, 2 * done as u64 + 1);
        running.asking.tell(then);
        // Until the host hears that the machine was told.
        let mut tries = 0;
        let state = loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            step += 1;
            let state = running.cut(step, Some(&mut memory), Cut::of(done)).await;
            sent += frames.stands().frames;
            running.let_out(&frames, step).await;
            if numbered
                .wait(Duration::from_millis(50), &round, |heard| {
                    heard.marks.contains(&then)
                })
                .await
            {
                break state;
            }
            tries += 1;
            assert!(tries < 50, "{round}: the machine is not heard");
        };

        running.asking.tell(since);
        tokio::time::sleep(Duration::from_millis(20)).await;
        // What sends shares the one processor with the sums, and may not have
        // had its turn yet.
        let silent = Instant::now();
        while frames.stands().frames == 0 && silent.elapsed() < Duration::from_secs(1) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        if done % 3 == 0 {
            running.cut(step + 1, None, Cut::of(done / 3)).await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let _ = running.vm.pause();
        let _ = running.vm.save().expect("the devices are quiet");
        let pending = frames.stands().frames;
        assert!(pending > 0, "{round}: the machine sent nothing since");
        forgotten += pending;
        ordered(&running.storage, move |storage, root| {
            storage.abandon(root, step)
        })
        .await
        .expect("the writes since are forgotten");
        frames
            .abandon(step)
            .expect("the frames since are forgotten");
        assert_eq!(frames.stands().frames, 0);
        memory.put_back();
        running
            .vm
            .set_in_place(&state)
            .unwrap_or_else(|error| panic!("{round}: {error}"));
        running.vm.resume().expect("the machine runs on");
        ordered(&running.storage, |storage, root| storage.go(root))
            .await
            .expect("gone on");
    }
    let took = started.elapsed();
    let kept = frames.stands();

    // Kept no more, and kept again, as the machine sends.
    let changes = 100;
    for change in 0..=changes {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let _ = running.vm.pause();
        let frames = running.vm.pend_net(&net, 0).expect("the frames are kept");
        let step = frames.stands().cut + 1;
        running.vm.cut_net(&net, step).expect("the net is cut");
        frames.send(step).expect("the step is sent");
        running
            .vm
            .pend_net_no_more(&net)
            .expect("nothing is pending");
        running.vm.resume().expect("the machine runs on");
        assert!(!takes_frames());
        if change < changes {
            tokio::time::sleep(Duration::from_millis(5)).await;
            // The machine runs, and sends, as they come to be kept.
            running.vm.pend_net(&net, 0).expect("the frames are kept");
        }
    }
    let number = numbered.number();
    assert!(
        numbered
            .wait(Duration::from_secs(10), "at the end", |heard| heard.number
                > number + 100)
            .await,
        "the machine is heard with its frames kept no more"
    );
    let last = running.sound(Some(first), done);
    println!(
        "\nvirtax-try: set back {done} times in {:.1} s, {sent} frames sent and {forgotten} forgotten, then kept no more and again {changes} times: the host heard numbers up to {} each once and in order; {kept:?}",
        took.as_secs_f64(),
        numbered.number(),
    );
    println!("virtax-try: the machine, before: {first:?}");
    println!("virtax-try: the machine, after: {last:?}");
    assert_eq!((kept.damaged, kept.refused, kept.unread), (0, 0, 0));
    running.end().await;
}

/// What stopping the net between two steps, and letting it go on, takes: what
/// serves it is left set up, unlike at a pause and a save, which are timed
/// beside it. First with the machine doing no more than unbroken does, then
/// with the host sending it 20,000 datagrams of 1200 bytes a second.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "boots a machine from a vhost-user disk: needs root, KVM, vhost-net, VIRTAX_TRY_KERNEL, VIRTAX_TRY_ROOT, VIRTAX_TRY_PROGRAM (try/unbroken.c, static) and VIRTAX_TRY_TAP (10.99.0.1/24)"]
async fn a_net_cut_as_it_stands_goes_on_and_what_that_takes_is_told() {
    let mut running = running("").await;
    let rounds = number("VIRTAX_TRY_ROUNDS", BEFORE);
    let net = NetName::from(NET);
    let first = running.sound(None, 0);
    let frames = running.vm.pend_net(&net, 0).expect("the frames are kept");
    let flooding = Arc::new(AtomicBool::new(false));
    let mut step = 0;
    for flooded in [false, true] {
        let flood = flooded.then(|| {
            flooding.store(true, Ordering::Release);
            let flooding = flooding.clone();
            std::thread::spawn(move || {
                let socket = UdpSocket::bind("10.99.0.1:0").expect("the host's address");
                let (started, mut sent) = (Instant::now(), 0u32);
                while flooding.load(Ordering::Acquire) {
                    let _ = socket.send_to(&[0x5a; 1200], ("10.99.0.2", 9));
                    sent += 1;
                    let due = Duration::from_micros(50) * sent;
                    if let Some(early) = due.checked_sub(started.elapsed()) {
                        std::thread::sleep(early);
                    }
                }
                f64::from(sent) / started.elapsed().as_secs_f64()
            })
        });
        let mut steps = Steps::default();
        for _ in 0..rounds {
            tokio::time::sleep(Duration::from_millis(50)).await;
            step += 1;
            let _ = running.vm.pause();
            let cutting = Instant::now();
            running.vm.cut_net(&net, step).expect("the net is cut");
            let cut = cutting.elapsed();
            running.vm.go_net(&net).expect("the net goes on");
            let gone = cutting.elapsed();
            running.vm.resume().expect("the machine runs on");
            let sending = Instant::now();
            frames.send(step).expect("the step is sent");
            steps.add("cut", cut.as_micros());
            steps.add("go", (gone - cut).as_micros());
            steps.add("both", gone.as_micros());
            steps.add("send", sending.elapsed().as_micros());

            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = running.vm.pause();
            let (_, taken) = running.vm.save_timed().expect("the state is taken");
            let resuming = Instant::now();
            running.vm.resume().expect("the machine runs on");
            let resumed = resuming.elapsed();
            let quiet = taken.iter().find(|(name, _)| name == NET);
            steps.add("quieted by a save", quiet.expect("the net's part").1);
            steps.add("a resume, every device", resumed.as_micros());
        }
        let rate = flood.map(|flood| {
            flooding.store(false, Ordering::Release);
            flood.join().expect("the flood ends")
        });
        println!(
            "\nvirtax-try: a net cut {rounds} times, sent {:.0} datagrams a second: median/p99/largest us: {}",
            rate.unwrap_or(0.0),
            steps.said()
        );
    }
    let _ = running.vm.pause();
    running.vm.cut_net(&net, step + 1).expect("the net is cut");
    frames.send(step + 1).expect("the step is sent");
    running
        .vm
        .pend_net_no_more(&net)
        .expect("nothing is pending");
    running.vm.resume().expect("the machine runs on");
    running.sound(Some(first), rounds);
    running.end().await;
}

impl Running {
    /// Types `command` to the machine, and answers what it says once it is
    /// done.
    async fn runs(&self, command: impl std::fmt::Display) -> String {
        let seen = || {
            self.console
                .0
                .lock()
                .expect("the lock is not poisoned")
                .clone()
        };
        let from = seen().len();
        // What is typed is echoed: the word waited for is not in it.
        type_line(&self.vm, &format!("{command}; echo done-$((40+2))")).await;
        self.console.wait_since("done-42", from).await;
        seen().split_off(from)
    }

    /// Waits for `until` while the machine goes from step to step of `frames`,
    /// 10 ms apart, each let out as soon as it is cut; with none, only waits.
    async fn stepping<T>(&self, frames: Option<&Pending>, until: impl Future<Output = T>) -> T {
        let net = NetName::from(NET);
        tokio::pin!(until);
        loop {
            tokio::select! {
                done = &mut until => return done,
                () = tokio::time::sleep(Duration::from_millis(10)) => {
                    let Some(frames) = frames else { continue };
                    let step = frames.stands().cut + 1;
                    let _ = self.vm.pause();
                    self.vm.cut_net(&net, step).expect("the net is cut");
                    self.vm.go_net(&net).expect("the net goes on");
                    self.vm.resume().expect("the machine runs on");
                    frames.send(step).expect("the step is sent");
                }
            }
        }
    }
}

/// What the tap was given by its machine: frames and bytes.
fn given() -> (u64, u64) {
    let count = |name: &str| {
        let path = format!(
            "/sys/class/net/{}/statistics/rx_{name}",
            wanted("VIRTAX_TRY_TAP")
        );
        let count = std::fs::read_to_string(path).expect("the tap's count");
        count.trim().parse::<u64>().expect("a number")
    };
    (count("packets"), count("bytes"))
}

/// Takes one connection on a port of its own and answers the port, and what
/// `with` makes of the connection.
fn accepting<T: Send + 'static>(
    with: impl FnOnce(TcpStream) -> T + Send + 'static,
) -> (u16, impl Future<Output = T>) {
    let listener = TcpListener::bind("10.99.0.1:0").expect("the host's address");
    let port = listener.local_addr().expect("its address").port();
    let taking = tokio::task::spawn_blocking(move || {
        with(listener.accept().expect("the machine connects").0)
    });
    (port, async { taking.await.expect("the machine is heard") })
}

/// The machine's checksums and its cutting of large segments are left to the
/// tap whoever serves its transmit queue, so all it does over its net goes on
/// the same: it pings and is pinged, and megabytes go each way over TCP and
/// arrive as they were sent, in segments larger than the net's MTU.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "boots a machine from a vhost-user disk: needs root, KVM, vhost-net, VIRTAX_TRY_KERNEL, VIRTAX_TRY_ROOT, VIRTAX_TRY_PROGRAM (try/unbroken.c, static) and VIRTAX_TRY_TAP (10.99.0.1/24)"]
async fn a_machine_whose_frames_are_kept_pending_pings_and_carries_tcp_both_ways_as_it_did() {
    let running = running("").await;
    let net = NetName::from(NET);
    running.runs("killall unbroken").await;
    // What seq prints, of which no two parts are the same.
    let mut lines = String::new();
    for line in 1..=3_000_000 {
        lines.push_str(&format!("{line}\n"));
    }
    let lines = Arc::new(lines.into_bytes());
    for kept in [false, true] {
        let frames = kept.then(|| running.vm.pend_net(&net, 0).expect("the frames are kept"));
        assert_eq!(takes_frames(), kept);
        let frames = frames.as_deref();

        let pinged = running
            .stepping(frames, running.runs("ping -c 5 -i 0.2 10.99.0.1"))
            .await;
        assert!(pinged.contains("5 packets received"), "{pinged}");
        let pinging = tokio::task::spawn_blocking(|| {
            std::process::Command::new("ping")
                .args(["-c", "5", "-i", "0.2", "10.99.0.2"])
                .output()
                .expect("ping runs")
        });
        let pinged = running.stepping(frames, pinging).await.expect("ping ends");
        assert!(pinged.status.success(), "{pinged:?}");

        let before = given();
        let (port, heard) = accepting(|mut from| {
            let mut all = Vec::new();
            from.read_to_end(&mut all).expect("it is read");
            all
        });
        let sending = running.runs(format!("seq 1 3000000 | nc 10.99.0.1 {port}"));
        let (heard, _) = running
            .stepping(frames, async { tokio::join!(heard, sending) })
            .await;
        let after = given();
        assert!(heard == *lines, "what the machine sent is what is heard");
        let longest = (after.1 - before.1) / (after.0 - before.0);
        assert!(
            longest > 1514,
            "frames of {longest} bytes: cut before the tap"
        );

        let telling = lines.clone();
        let telling = tokio::task::spawn_blocking(move || {
            let until = Instant::now() + Duration::from_secs(10);
            let mut to = loop {
                match TcpStream::connect(("10.99.0.2", 9000)) {
                    Ok(to) => break to,
                    Err(error) => assert!(Instant::now() < until, "{error}"),
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            to.write_all(&telling).expect("it is sent");
        });
        let hearing = running.runs(
            "nc -l -p 9000 </dev/null >/heard; seq 1 3000000 | cmp - /heard && echo as-$((3+4))",
        );
        let (_, heard) = running
            .stepping(frames, async { tokio::join!(telling, hearing) })
            .await;
        assert!(heard.contains("as-7"), "{heard}");

        let (port, taking) = accepting(|mut from| {
            let (started, mut all) = (Instant::now(), 0);
            let mut piece = vec![0; 1 << 20];
            while let Ok(length @ 1..) = from.read(&mut piece) {
                all += length;
            }
            all as f64 / 1e6 / started.elapsed().as_secs_f64()
        });
        let sending = running.runs(format!(
            "dd if=/dev/zero bs=64k count=8192 2>/dev/null | nc 10.99.0.1 {port}"
        ));
        let (rate, _) = running
            .stepping(frames, async { tokio::join!(taking, sending) })
            .await;
        println!(
            "\nvirtax-try: frames {}: 537 MB over TCP from the machine at {rate:.0} MB/s, in frames of {longest} bytes on average; {:?}",
            if kept {
                "kept pending, a step every 10 ms"
            } else {
                "straight to the tap"
            },
            frames.map(Pending::stands)
        );
    }
    running.end().await;
}
