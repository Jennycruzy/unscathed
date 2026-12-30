//! A machine held still and set back, where it is, to a state it had: under
//! work that knows its own results (try/unbroken.c), first to the state just
//! taken, again and again, then to one it ran on from for a while, its memory
//! and its disk put back by hand, then with its disk put back by the storage
//! server that keeps its writes pending, whose link breaks meanwhile.

use std::collections::BTreeMap;
use std::fs::File;
use std::net::UdpSocket;
use std::os::unix::fs::FileExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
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
    PendAnswer, PendRequest,
};
use virtax_vmm::fitting::{self, Fittings, Largest, Tap, TapName};
use virtax_vmm::proto::saved;
use virtax_vmm::storage::{Storage, Undone};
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
        self.order(request.volume, request.pending, move |kept| kept.cut(step))
            .await?;
        Ok(Response::new(CutAnswer::default()))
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
        let until = Instant::now() + Duration::from_secs(60);
        while !self
            .0
            .lock()
            .expect("the lock is not poisoned")
            .contains(wanted)
        {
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

    /// Asks the machine how it is, and to remember `mark` unless it is 0. A
    /// datagram may be lost on its way: it is asked again, for 10 s at most.
    fn ask(&mut self, mark: u64) -> Told {
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            self.asked += 1;
            let mut words = Vec::from(self.asked.to_le_bytes());
            words.extend(mark.to_le_bytes());
            // Refused while nothing listens yet: asked again.
            let _ = self.socket.send(&words);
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
/// starts the program in it.
async fn running() -> Running {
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
        "dd if=/dev/vdb of=/unbroken bs=1M 2>/dev/null; chmod 755 /unbroken; /unbroken / &",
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
    let mut running = running().await;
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
    let mut running = running().await;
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
    let mut running = running().await;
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
