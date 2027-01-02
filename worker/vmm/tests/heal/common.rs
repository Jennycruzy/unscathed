//! What the tests of a healed machine share: a storage server in a process of
//! its own over a pool in a file, a vmm in another, given its orders, a machine
//! whose memory is the host module's and whose disks are that storage
//! server's, and the host's end of its net.

use std::collections::BTreeMap;
use std::net::UdpSocket;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio_stream::wrappers::{ReceiverStream, UnboundedReceiverStream};
use tokio_util::sync::CancellationToken;
use tonic::transport::Channel;
use virtax_host_module::{Control, MemoryLayerName, MemoryName, Region};
use virtax_machine::proto as machine;
use virtax_program::testing::{Running, unix};
use virtax_storage::storage_link_client::StorageLinkClient;
use virtax_storage::{
    AnyLayer, Asked, Layer, Segment, SegmentAnswer, Sockets, TalkRequest, Volume, VolumeAnswer,
    answered, any_layer, asked, layer, segment, talk_answer, talk_request,
};
use virtax_vmm::vmm_client::VmmClient;
use virtax_vmm::*;

pub const PATIENCE: Duration = Duration::from_secs(60);
/// A machine's memory: 256 MiB, or as many MiB as VIRTAX_TRY_GUEST_MEMORY says.
pub fn memory_size() -> u64 {
    std::env::var("VIRTAX_TRY_GUEST_MEMORY").map_or(256, |said| {
        said.parse().expect("VIRTAX_TRY_GUEST_MEMORY is in MiB")
    }) << 20
}
/// The machine's address, and the host's on its tap.
pub const ADDRESS: &str = "10.99.0.2";
pub const HOST: &str = "10.99.0.1";
const UP: &str = "virtax-guest: up";
const MIB: u64 = 1 << 20;

pub fn wanted(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

/// Set, this program serves the storage of the directory it names.
const SERVES: &str = "VIRTAX_TRY_SERVES";

/// The storage server's process: what the worker's `storage` runs, with the
/// configuration and the sockets of a test.
#[test]
#[ignore = "the storage server of the other tests, which they start"]
fn helper_storage_server() {
    let Some(directory) = std::env::var_os(SERVES).map(PathBuf::from) else {
        return;
    };
    virtax_program::logs();
    // Its pool is a sparse file: what the host has free besides is not its own
    // to keep.
    virtax_storage::reserve_for_tests(64 * MIB);
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let config =
        virtax_storage::Config::load(&directory.join("storage.toml")).expect("its configuration");
    let sockets = Sockets {
        blocks: directory.join("blocks.sock"),
        link: directory.join("link.sock"),
    };
    runtime
        .block_on(virtax_storage::serve(
            config,
            virtax_storage::memory::module(),
            &sockets,
            CancellationToken::new(),
        ))
        .expect("the storage server serves");
}

/// A storage server's process, and the worker it asks about its volumes.
pub struct Stored {
    process: std::process::Child,
    pub directory: tempfile::TempDir,
    worker: tokio::task::JoinHandle<()>,
    segments: Segments,
}

/// The segments of the pool the worker gave out, and to which layer.
type Segments = Arc<Mutex<Vec<(Option<AnyLayer>, Segment)>>>;

impl Drop for Stored {
    fn drop(&mut self) {
        self.worker.abort();
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Stored {
    async fn start() -> Self {
        let directory = tempfile::tempdir().expect("a directory");
        let at = directory.path();
        let local = at.join("local");
        std::fs::create_dir(&local).expect("a directory");
        std::fs::write(
            local.join("store"),
            "id = \"a-store-the-worker-knows\"\nfresh = false\n\n[behind]\n",
        )
        .expect("the store is known");
        std::fs::write(
            at.join("storage.toml"),
            format!(
                "node = \"worker-test\"\nlocal = \"{}\"\nqueues = 2\npush_before_stop_seconds = 1\n\n[pools.scratch]\nfile = \"{}\"\nsize = {}\n",
                local.display(),
                at.join("pool").display(),
                pool()
            ),
        )
        .expect("the configuration is written");
        let segments = Segments::default();
        let (process, worker) = Self::serves(at, &segments).await;
        Self {
            process,
            directory,
            worker,
            segments,
        }
    }

    async fn serves(
        at: &Path,
        segments: &Segments,
    ) -> (std::process::Child, tokio::task::JoinHandle<()>) {
        let process = std::process::Command::new(std::env::current_exe().expect("this program"))
            .args(["--ignored", "--exact", "common::helper_storage_server"])
            .env(SERVES, at)
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("the storage server starts");
        let link = at.join("link.sock");
        let started = Instant::now();
        while !link.exists() || !at.join("blocks.sock").exists() {
            assert!(started.elapsed() < PATIENCE, "the storage server listens");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        (process, tokio::spawn(answering(link, segments.clone())))
    }

    /// The storage server dies where it is, and another starts in its place.
    pub async fn restarts(&mut self) {
        self.worker.abort();
        self.process.kill().expect("the storage server is killed");
        self.process.wait().expect("the storage server ends");
        let at = self.directory.path();
        for socket in ["blocks.sock", "link.sock"] {
            std::fs::remove_file(at.join(socket)).expect("its socket is left");
        }
        (self.process, self.worker) = Self::serves(at, &self.segments).await;
    }

    /// Whether `bytes` are anywhere in what the storage server wrote: to its
    /// own directory, where a volume's writes land first, or to its pool.
    pub fn has(&self, bytes: &[u8]) -> bool {
        let mut directories = vec![self.directory.path().join("local")];
        let mut files = vec![self.directory.path().join("pool")];
        while let Some(directory) = directories.pop() {
            for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => directories.push(entry.path()),
                    Ok(kind) if kind.is_file() => files.push(entry.path()),
                    _ => {}
                }
            }
        }
        // One taken away since it was listed holds nothing any more.
        files
            .iter()
            .filter_map(|file| std::fs::File::open(file).ok())
            .any(|file| Self::holds(file, bytes))
    }

    fn holds(mut pool: std::fs::File, bytes: &[u8]) -> bool {
        use std::io::{Read, Seek, SeekFrom};
        let end = pool.metadata().expect("its length").len();
        let mut piece = vec![0; 4 << 20];
        let mut at = 0;
        while at < end {
            // SAFETY: lseek takes an open descriptor and plain numbers.
            let data = unsafe { libc::lseek(pool.as_raw_fd(), at.cast_signed(), libc::SEEK_DATA) };
            let Ok(data) = u64::try_from(data) else {
                return false;
            };
            pool.seek(SeekFrom::Start(data)).expect("the pool");
            let read = pool.read(&mut piece).expect("the pool is read");
            if piece[..read].windows(bytes.len()).any(|here| here == bytes) {
                return true;
            }
            // Pieces overlap by what is looked for.
            at = data + (read.max(bytes.len()) - bytes.len() + 1) as u64;
        }
        false
    }
}

/// Answers what the storage server at `link` asks of its worker: any volume is
/// 256 MiB and written here, and its layers get the pool's segments in turn.
async fn answering(link: PathBuf, segments: Segments) {
    let mut client = StorageLinkClient::new(virtax_program::unix_channel(&link));
    let (send, receive) = mpsc::unbounded_channel();
    let mut said = client
        .talk(UnboundedReceiverStream::new(receive))
        .await
        .expect("the storage server talks")
        .into_inner();
    while let Ok(Some(said)) = said.message().await {
        let Some(talk_answer::Said::Asked(Asked {
            question,
            ask: Some(ask),
        })) = said.said
        else {
            continue;
        };
        let mut held = segments.lock().expect("the lock is not poisoned");
        let to = match ask {
            asked::Ask::Volume(asked) => {
                let live = format!("{}-live", asked.volume);
                let of = Some(AnyLayer {
                    kind: Some(any_layer::Kind::Disk(live.clone())),
                });
                answered::To::Volume(VolumeAnswer {
                    volume: Some(Volume {
                        name: asked.volume,
                        size: 256 * MIB,
                        chain: vec![Layer {
                            layer: live,
                            is: layer::Is::Live.into(),
                        }],
                        open: Some("worker-test".to_owned()),
                        left: None,
                    }),
                    segments: held
                        .iter()
                        .filter(|(layer, _)| *layer == of)
                        .map(|(_, segment)| segment.clone())
                        .collect(),
                })
            }
            asked::Ask::Segment(asked)
                if (held.len() as u64 + 1) * virtax_storage::engine::SEGMENT <= pool() =>
            {
                let segment = Segment {
                    on: "scratch".to_owned(),
                    at: held.len() as u64 * virtax_storage::engine::SEGMENT,
                    r#use: Some(segment::Use::Held(virtax_storage::Held {
                        by: "worker-test".to_owned(),
                        layer: asked.layer.clone(),
                    })),
                };
                held.push((asked.layer, segment.clone()));
                answered::To::Segment(SegmentAnswer {
                    segment: Some(segment),
                })
            }
            _ => answered::To::None(virtax_storage::PoolFull {}),
        };
        drop(held);
        let _gone = send.send(TalkRequest {
            from_worker: Some(talk_request::FromWorker::Answered(
                virtax_storage::Answered {
                    question,
                    to: Some(to),
                },
            )),
        });
    }
}

pub struct Console {
    seen: Arc<Mutex<String>>,
    typing: mpsc::Sender<ConsoleRequest>,
    reading: tokio::task::JoinHandle<()>,
}

impl Drop for Console {
    fn drop(&mut self) {
        self.reading.abort();
        if std::thread::panicking() {
            // What the machine itself says of it.
            let seen = self.seen();
            let lines = std::env::var("VIRTAX_TRY_LINES").ok();
            let lines = lines.and_then(|lines| lines.parse().ok()).unwrap_or(30);
            let last: Vec<_> = seen.lines().rev().take(lines).collect();
            eprintln!("the machine's console, its last lines:");
            for line in last.iter().rev() {
                eprintln!("    {line}");
            }
        }
    }
}

impl Console {
    async fn open(vmm: &mut VmmClient<Channel>) -> Self {
        let (typing, typed) = mpsc::channel(16);
        let mut written = vmm
            .console(ReceiverStream::new(typed))
            .await
            .expect("the vmm opens its console")
            .into_inner();
        let seen = Arc::new(Mutex::new(String::new()));
        let filling = seen.clone();
        let reading = tokio::spawn(async move {
            while let Ok(Some(characters)) = written.message().await {
                filling
                    .lock()
                    .expect("the lock is not poisoned")
                    .push_str(&String::from_utf8_lossy(&characters.bytes));
            }
        });
        Self {
            seen,
            typing,
            reading,
        }
    }

    pub fn seen(&self) -> String {
        self.seen.lock().expect("the lock is not poisoned").clone()
    }

    /// Waits for `wanted` in what the machine writes after `from`.
    pub async fn wait_since(&self, wanted: &str, from: usize) {
        let started = Instant::now();
        while !self.seen()[from..].contains(wanted) {
            assert!(
                started.elapsed() < PATIENCE,
                "the machine never wrote {wanted:?}:\n{}",
                &self.seen()[from..]
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub async fn type_line(&self, line: &str) {
        self.typing
            .send(ConsoleRequest {
                typed: Some(Characters {
                    bytes: format!("{line}\n").into_bytes(),
                }),
            })
            .await
            .expect("the console takes what is typed");
    }

    /// Types `command`, and answers what the machine writes until it is done.
    /// A machine that went back may say the end of the command before once more:
    /// each command has an end of its own.
    pub async fn runs(&self, command: &str) -> String {
        static RUN: AtomicU64 = AtomicU64::new(100_000);
        let run = RUN.fetch_add(1, Ordering::Relaxed);
        let from = self.seen().len();
        // What is typed is echoed: the word waited for is not in it.
        self.type_line(&format!("{command}; echo done-$(({run}+1))"))
            .await;
        self.wait_since(&format!("done-{}", run + 1), from).await;
        self.seen()[from..].to_owned()
    }
}

/// A vmm's process, given its orders, and the machine it runs.
pub struct Vmm {
    pub client: VmmClient<Channel>,
    pub console: Console,
    running: Running,
}

impl Vmm {
    async fn start(blocks: &Path) -> Self {
        static NAMED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let number = NAMED.fetch_add(1, Ordering::Relaxed);
        let orders = blocks.with_file_name(format!("orders-{number}.sock"));
        let mut running = Running::start(
            &wanted("VIRTAX_TRY_VMM"),
            &[
                "--orders",
                orders.to_str().expect("a path in UTF-8"),
                "--storage",
                blocks.to_str().expect("a path in UTF-8"),
            ],
        );
        let mut client = VmmClient::new(unix(&mut running, &orders).await);
        let console = Console::open(&mut client).await;
        Self {
            client,
            console,
            running,
        }
    }

    /// In steps of `interval_ms`, or 0 to leave their length to the vmm.
    pub async fn heal(&mut self, interval_ms: u32) -> Result<(), tonic::Status> {
        self.client
            .heal(HealRequest {
                on: true,
                interval_ms: (interval_ms > 0).then_some(interval_ms),
            })
            .await
            .map(drop)
    }

    /// In steps of `interval_ms`, whatever that is.
    pub async fn heal_exactly(&mut self, interval_ms: u32) -> Result<(), tonic::Status> {
        self.client
            .heal(HealRequest {
                on: true,
                interval_ms: Some(interval_ms),
            })
            .await
            .map(drop)
    }

    pub async fn heal_no_more(&mut self) -> Result<(), tonic::Status> {
        self.client
            .heal(HealRequest {
                on: false,
                interval_ms: None,
            })
            .await
            .map(drop)
    }

    pub async fn healing(&mut self) -> HealingAnswer {
        self.client
            .healing(HealingRequest {})
            .await
            .expect("the vmm says how healing stands")
            .into_inner()
    }

    /// Waits until `there` of how healing stands.
    pub async fn healing_until(
        &mut self,
        what: &str,
        there: impl Fn(&HealingAnswer) -> bool,
    ) -> HealingAnswer {
        let started = Instant::now();
        loop {
            let healing = self.healing().await;
            if there(&healing) {
                return healing;
            }
            assert!(started.elapsed() < PATIENCE, "{what}: {healing:?}");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// The frames the machine's memory lies in, as they are mapped in the vmm.
    pub fn frames(&self) -> Frames {
        let id = self.running.id().expect("the vmm runs");
        let maps = std::fs::read_to_string(format!("/proc/{id}/maps")).expect("the vmm's maps");
        let first = maps
            .lines()
            .find_map(|line| {
                let (from, to) = line.split_whitespace().next()?.split_once('-')?;
                let from = u64::from_str_radix(from, 16).ok()?;
                (u64::from_str_radix(to, 16).ok()? - from == memory_size()).then_some(from / 4096)
            })
            .unwrap_or_else(|| panic!("the machine's memory is not one mapping:\n{maps}"));
        let pages = std::fs::File::open(format!("/proc/{id}/pagemap")).expect("the vmm's pages");
        Frames { pages, first }
    }

    /// Keeps the thread that runs the machine on the one processor of this
    /// server a machine check is given to ([`Checks`]).
    pub fn stays(&self) {
        let id = self.running.id().expect("the vmm runs");
        let thread = std::fs::read_dir(format!("/proc/{id}/task"))
            .expect("the vmm's threads")
            .flatten()
            .find(|thread| {
                std::fs::read_to_string(thread.path().join("comm"))
                    .is_ok_and(|name| name.trim() == "virtax-cpu-0")
            })
            .and_then(|thread| thread.file_name().to_str()?.parse::<libc::pid_t>().ok())
            .expect("the thread of the machine's processor");
        kept_on_the_processor(thread);
    }

    /// Sends the vmm's process `signal`.
    pub fn signals(&self, signal: libc::c_int) {
        let id = self.running.id().expect("the vmm runs");
        // SAFETY: kill takes two numbers.
        let sent = unsafe { libc::kill(id.cast_signed(), signal) };
        assert_eq!(sent, 0, "the vmm takes a signal");
    }

    /// How the vmm's process ended, if it did within `within`.
    pub async fn exited(&mut self, within: Duration) -> Option<std::process::ExitStatus> {
        let started = Instant::now();
        loop {
            match self.running.exited() {
                None if started.elapsed() < within => {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                exited => return exited,
            }
        }
    }

    /// Waits until the machine has ended by itself, and answers why.
    pub async fn ended(&mut self) -> String {
        let started = Instant::now();
        loop {
            let holding = self
                .client
                .holding(HoldingRequest::default())
                .await
                .expect("the vmm says what it holds")
                .into_inner();
            let Some(holding_answer::Holding::Busy(busy)) = holding.holding else {
                panic!("the vmm holds no machine");
            };
            if busy.phase() == machine::Phase::Stopped {
                return busy.why_ended.unwrap_or_default();
            }
            assert!(started.elapsed() < PATIENCE, "the machine does not end");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// The bytes of the pool: more than a fast server's machines write in a test,
/// or the MiB `VIRTAX_TRY_POOL` says, where less is to be had.
fn pool() -> u64 {
    std::env::var("VIRTAX_TRY_POOL")
        .ok()
        .and_then(|pool| pool.parse().ok())
        .map_or(32 << 30, |pool: u64| pool * MIB)
}

/// How long try/unbroken.c leaves the disk alone after each round: the pool gets
/// no segment back, and a machine that writes as fast as it can fills a small
/// one, and then stands still for want of room.
fn apart_us() -> u64 {
    std::env::var("VIRTAX_TRY_APART_US")
        .ok()
        .and_then(|apart| apart.parse().ok())
        .unwrap_or(0)
}

fn processors() -> u32 {
    std::env::var("VIRTAX_TRY_PROCESSORS")
        .ok()
        .and_then(|cpus| cpus.parse().ok())
        .unwrap_or(1)
}

/// How a machine of these tests differs from the usual one: one processor, or
/// as many as `VIRTAX_TRY_PROCESSORS` says, memory of the host module's, its
/// disks the storage server's.
#[derive(Clone, Copy)]
pub struct Shape {
    pub cpus: u32,
    /// Its root has PostgreSQL in it (try/database).
    pub database: bool,
    pub plain_memory: bool,
    pub host_disks: bool,
}

impl Default for Shape {
    fn default() -> Self {
        Self {
            cpus: processors(),
            database: false,
            plain_memory: false,
            host_disks: false,
        }
    }
}

/// A machine that runs, and all it stands on.
pub struct Try {
    pub vmm: Vmm,
    pub memory: MemoryName,
    pub stored: Stored,
    control: Control,
    region: Region,
}

impl Try {
    /// Boots the usual machine from the storage server's disks: its root, and
    /// one with the program of try/unbroken.c.
    pub async fn boot() -> Self {
        Self::shaped(Shape::default()).await
    }

    pub async fn shaped(shape: Shape) -> Self {
        // Once: a test may boot more than one machine.
        static LOGS: std::sync::Once = std::sync::Once::new();
        LOGS.call_once(virtax_program::logs);
        let stored = Stored::start().await;
        let directory = stored.directory.path().to_owned();
        let blocks = directory.join("blocks.sock");
        let root = directory.join("root.ext4");
        let its = match shape.database {
            true => wanted("VIRTAX_TRY_DATABASE"),
            false => wanted("VIRTAX_TRY_ROOT"),
        };
        std::fs::copy(its, &root).expect("the root is copied");
        let program = directory.join("program");
        let mut bytes = std::fs::read(wanted("VIRTAX_TRY_PROGRAM")).expect("the program");
        assert!(bytes.len() as u64 <= MIB, "the machine copies a MiB");
        bytes.resize(MIB as usize, 0);
        std::fs::write(&program, bytes).expect("the program is copied");
        if !shape.host_disks {
            // A machine of its own writes the disks into the storage server's
            // volumes, as any machine writes its disks.
            let mut writer = Vmm::start(&blocks).await;
            let files = [("root", Some(&root)), ("program", Some(&program))];
            writer
                .boots(
                    1,
                    None,
                    "ro",
                    &[files[0], files[1], ("first", None), ("second", None)],
                )
                .await;
            let said = writer
                .console
                .runs("dd if=/dev/vda of=/dev/vdc bs=1M conv=fsync && dd if=/dev/vdb of=/dev/vdd bs=1M conv=fsync && echo writ-$((4+5))")
                .await;
            assert!(said.contains("writ-9"), "{said}");
            writer
                .client
                .stop(StopRequest::default())
                .await
                .expect("the writer stops");
        }

        let control = Control::open().expect("the host module is loaded");
        let name = format!("virtax-heal-{}", std::process::id());
        let own = MemoryLayerName::try_from(format!("{name}-own")).expect("a layer's name");
        let region = control
            .create(virtax_machine::Bytes(memory_size()), &[], &own)
            .expect("the module answers")
            .expect("a region is made");
        let memory = MemoryName::try_from(name).expect("a memory's name");
        control
            .map(&region.name, &memory, virtax_machine::Bytes(0))
            .expect("the module answers")
            .expect("the region is mapped");
        let mut vmm = Vmm::start(&blocks).await;
        let disks = match shape.host_disks {
            true => [("root", Some(&root)), ("program", Some(&program))],
            false => [("first", None), ("second", None)],
        };
        vmm.boots(
            shape.cpus,
            (!shape.plain_memory).then_some(&memory),
            "rw",
            &disks,
        )
        .await;
        Self {
            vmm,
            memory,
            stored,
            control,
            region,
        }
    }

    /// Starts try/unbroken.c in the machine, which sends numbered datagrams to
    /// `numbered` if there is one.
    pub async fn works(&self, numbered: Option<&Numbered>) -> Asking {
        self.works_losing(numbered, Duration::from_secs(1)).await
    }

    /// As [`Try::works`], in a machine that may lose `most` of its time at once.
    /// One that goes back loses the time since its safe step, and try/unbroken.c
    /// holds a sleep that ends later than this for broken.
    pub async fn works_losing(&self, numbered: Option<&Numbered>, most: Duration) -> Asking {
        let to = numbered.map_or(String::new(), |numbered| {
            format!("{HOST} {}", numbered.port)
        });
        let from = self.vmm.console.seen().len();
        self.vmm
            .console
            .type_line(&format!(
                "dd if=/dev/vdb of=/unbroken bs=1M count=1 2>/dev/null; chmod 755 /unbroken; UNBROKEN_LATE_MS={} UNBROKEN_APART_US={} /unbroken / {to} &",
                most.as_millis(),
                apart_us()
            ))
            .await;
        self.vmm.console.wait_since("unbroken: running", from).await;
        Asking::new()
    }

    /// Has the module destroy the bytes of a page that is in `place`, the first
    /// there from `index` on, and answers which.
    pub fn hit(&self, place: &str, index: u64) -> u64 {
        self.hits(place, index..memory_size() / 4096)
            .unwrap_or_else(|| panic!("no {place} page from {index} on"))
    }

    /// As [`Self::hit`], the last page there is at `place`. Of a step being made
    /// safe, whose pages are gone through group by group from the first: one
    /// that is not gone through yet when the first group is, unless the step
    /// wrote in one group only. A page gone through already is in the parity
    /// the step is made safe with, and is made again from it without a step
    /// back.
    pub fn hit_last(&self, place: &str) -> u64 {
        self.hits(place, (0..memory_size() / 4096).rev())
            .unwrap_or_else(|| panic!("no {place} page"))
    }

    /// As [`Self::hit`], of the pages `among`: none if none of them is there.
    pub fn hits(&self, place: &str, among: impl IntoIterator<Item = u64>) -> Option<u64> {
        for page in among {
            let asked = format!("{} 0 {place} {page}\n", self.memory);
            match std::fs::write(hook("heal_hit"), asked) {
                Ok(()) => return Some(page),
                // No page of it lies there.
                Err(error) if error.raw_os_error() == Some(libc::ENOENT) => {}
                Err(error) => panic!("the module's test hook: {error}"),
            }
        }
        None
    }

    /// Has every page the host has of `count` of the machine's from `first` on
    /// destroyed at one instant.
    pub fn loses_stretch(&self, first: u64, count: u64) {
        let asked = format!("{} 0 {first} {count}\n", self.memory);
        std::fs::write(hook("heal_hit_stretch"), asked).expect("the module's test hook");
    }

    /// Has a page the machine wrote since its last step destroyed, the first
    /// from `index` on or, with none there, from the first of all.
    pub async fn hits_what_is_written(&self, index: u64) -> u64 {
        let started = Instant::now();
        loop {
            let end = memory_size() / 4096;
            if let Some(page) = self
                .hits("own", index..end)
                .or_else(|| self.hits("own", 0..index))
            {
                return page;
            }
            assert!(started.elapsed() < PATIENCE, "the machine writes nothing");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// The vmm's process is killed where it is, and another one boots the
    /// machine again over the same memory and disks.
    pub async fn killed_and_boots_again(&mut self) {
        self.vmm.signals(libc::SIGKILL);
        let ended = self.vmm.exited(PATIENCE).await;
        assert!(ended.is_some(), "a killed vmm ends");
        self.vmm = Vmm::start(&self.stored.directory.path().join("blocks.sock")).await;
        self.vmm
            .boots(
                1,
                Some(&self.memory),
                "rw",
                &[("first", None), ("second", None)],
            )
            .await;
    }

    /// Has the module destroy the bytes of that very page, as `hook` does.
    pub fn destroys(&self, by: &str, place: &str, page: u64) {
        std::fs::write(hook(by), format!("{} 0 {place} {page}\n", self.memory))
            .unwrap_or_else(|error| panic!("{place} {page}: {error}"));
    }

    /// The bytes the host holds for the machine's memory.
    pub fn held(&self) -> u64 {
        self.control
            .regions()
            .expect("the module answers")
            .expect("the module tells its regions")
            .into_iter()
            .find(|listed| listed.region == self.region.name)
            .map(|listed| listed.held.0)
            .expect("the machine's region")
    }

    pub async fn held_below(&self, most: u64) {
        let started = Instant::now();
        while self.held() > most {
            assert!(
                started.elapsed() < PATIENCE,
                "the host holds {} bytes for the machine still",
                self.held()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub async fn end(self) {
        let Self {
            vmm,
            memory,
            stored,
            control,
            region,
        } = self;
        drop(vmm);
        drop(stored);
        let started = Instant::now();
        // The vmm's memory goes with its process, a moment after it is reaped,
        // and the region's own layers with the region.
        while !matches!(control.remove(&region.name), Ok(Ok(_))) {
            assert!(started.elapsed() < PATIENCE, "{memory} is not let go of");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// A parameter of the host module's, built with its test hooks.
pub fn hook(name: &str) -> PathBuf {
    Path::new("/sys/module/virtax_host/parameters").join(name)
}

/// Sets a hook that has the module wait, and unsets it when dropped, so that a
/// test that fails leaves nothing waiting.
pub struct Waiting(PathBuf);

impl Waiting {
    pub fn at(name: &str) -> Self {
        let hook = hook(name);
        std::fs::write(&hook, "1").expect("the module has its test hooks");
        Self(hook)
    }

    /// Waits until the module waits there.
    pub async fn reached(&self) {
        let started = Instant::now();
        while std::fs::read_to_string(&self.0).expect("the hook").trim() != "2" {
            assert!(started.elapsed() < PATIENCE, "nothing came to the hook");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.0, "0");
    }
}

impl Vmm {
    /// Takes and starts a machine whose disks are `disks`, each a file or a
    /// volume of its name, with its net if its memory is the module's or its
    /// disks are to be written.
    async fn boots(
        &mut self,
        cpus: u32,
        memory: Option<&MemoryName>,
        root: &str,
        disks: &[(&str, Option<&PathBuf>)],
    ) {
        let from = self.console.seen().len();
        self.client
            .take(TakeRequest {
                machine: Some(machine::Machine {
                    id: "virtax-heal".into(),
                    cpus,
                    memory: memory_size(),
                    most: Some(machine::Most {
                        cpus,
                        memory: memory_size(),
                    }),
                    blocks: disks
                        .iter()
                        .map(|(name, _)| machine::Block {
                            name: (*name).into(),
                            volume: format!("volume-{name}"),
                        })
                        .collect(),
                    boot: Some(machine::Boot {
                        by: machine::boot::By::Kernel.into(),
                        block: disks[0].0.into(),
                    }),
                    nets: vec![machine::Net {
                        name: "eth0".into(),
                        address: ADDRESS.into(),
                    }],
                }),
                fittings: Some(Fittings {
                    interrupt_controller: virtax_vmm::proto::saved::InterruptController::GicV3.into(),
                    seen: None,
                    boot: Some(fittings::Boot::Kernel(KernelBoot {
                        kernel: wanted("VIRTAX_TRY_KERNEL"),
                        command_line: format!(
                            "console=ttyS0 root=/dev/vda {root} init=/init panic=-1 virtax_address={ADDRESS}"
                        ),
                        initramfs: None,
                    })),
                    taps: vec![Tap {
                        net: "eth0".into(),
                        tap: wanted("VIRTAX_TRY_TAP"),
                        largest: None,
                    }],
                    memory: memory.map(ToString::to_string),
                    assets: None,
                    files: disks
                        .iter()
                        .filter_map(|(name, file)| {
                            Some(File {
                                block: (*name).into(),
                                file: file.as_ref()?.display().to_string(),
                            })
                        })
                        .collect(),
                    state: None,
                }),
            })
            .await
            .expect("the vmm takes the machine");
        self.client
            .start(StartRequest::default())
            .await
            .expect("the machine starts");
        self.console.wait_since(UP, from).await;
    }
}

/// What unbroken.c answers the host, but the question and the mark it was sent.
#[derive(Debug, Clone, Copy)]
pub struct Told {
    pub broken: u64,
    pub sums: u64,
    pub clocks: u64,
    pub sleeps: u64,
    pub disk: u64,
    pub now: u64,
    pub late: u64,
    pub gap: u64,
}

/// The host's end of the machine's net, over which it asks unbroken.
pub struct Asking {
    socket: UdpSocket,
    asked: u64,
}

impl Asking {
    fn new() -> Self {
        let socket = UdpSocket::bind((HOST, 0)).expect("the tap has the host's address");
        socket.connect((ADDRESS, 7)).expect("the machine's address");
        socket
            .set_read_timeout(Some(Duration::from_millis(500)))
            .expect("a time to wait");
        Self { socket, asked: 0 }
    }

    /// Asks the machine once: none if it answers nothing asked from the
    /// question `since` on within half a second. A healed machine's answer
    /// comes once its step is safe, which may be some questions later.
    fn once(&mut self, since: u64) -> Option<Told> {
        self.asked += 1;
        let mut words = Vec::from(self.asked.to_le_bytes());
        words.extend(0u64.to_le_bytes());
        let _ = self.socket.send(&words);
        let mut answer = [0u8; 80];
        while let Ok(80) = self.socket.recv(&mut answer) {
            let at = |word: usize| {
                answer
                    .as_chunks::<8>()
                    .0
                    .get(word)
                    .map_or(0, |word| u64::from_le_bytes(*word))
            };
            if at(0) >= since {
                return Some(Told {
                    broken: at(2),
                    sums: at(3),
                    clocks: at(4),
                    sleeps: at(5),
                    disk: at(6),
                    now: at(7),
                    late: at(8),
                    gap: at(9),
                });
            }
        }
        None
    }

    /// Whether the machine answers a question asked now, within half a second.
    pub fn answers(&mut self) -> bool {
        self.once(self.asked + 1).is_some()
    }

    /// Asks the machine, again where a datagram is lost, and holds it to having
    /// done its work right and to each part of it having gone on since
    /// `before`.
    pub fn sound(&mut self, before: Option<Told>, console: &Console) -> Told {
        let started = Instant::now();
        loop {
            let since = self.asked + 1;
            let told = loop {
                if let Some(told) = self.once(since) {
                    break told;
                }
                assert!(
                    started.elapsed() < PATIENCE,
                    "the machine answers no more:\n{}",
                    console.seen()
                );
            };
            if told.broken > 0 {
                // What it writes of it on its console may be under way still.
                std::thread::sleep(Duration::from_millis(500));
            }
            assert_eq!(
                told.broken,
                0,
                "the machine found its work broken: {told:?}\n{}",
                console.seen()
            );
            let Some(before) = before else {
                return told;
            };
            assert!(
                told.now > before.now,
                "its clock went back: {before:?} {told:?}"
            );
            if told.sums > before.sums
                && told.clocks > before.clocks
                && told.sleeps > before.sleeps
                && told.disk > before.disk
            {
                return told;
            }
            assert!(
                started.elapsed() < PATIENCE,
                "a part of the machine's work stands still: {before:?} then {told:?}"
            );
        }
    }
}

/// What the host has of the numbered datagrams the machine sends it.
///
/// A machine of several processors has a transmit queue for each, and its
/// kernel sends a program's datagrams from the queue of the processor the
/// program is on: one that is moved to another overtakes what waits in the
/// queue it left, healed or not. So only of one processor is each to come in
/// order; of several, each is to come, once, and whole.
#[derive(Default)]
struct Heard {
    ordered: bool,
    /// The highest number heard, and when it was sent.
    number: u64,
    now: u64,
    /// The numbers below it not heard yet, and since when.
    missing: BTreeMap<u64, Instant>,
    overtaken: u64,
    wrong: Vec<String>,
}

/// How long a datagram may come after one sent later.
const OVERTAKEN: Duration = Duration::from_secs(2);

/// The host's end of the numbered datagrams of try/unbroken.c.
pub struct Numbered {
    pub port: u16,
    heard: Arc<Mutex<Heard>>,
    stop: Arc<AtomicBool>,
}

impl Numbered {
    pub fn new() -> Self {
        Self::of(processors())
    }

    /// Those of a machine of `cpus` processors.
    pub fn of(cpus: u32) -> Self {
        let socket = UdpSocket::bind((HOST, 0)).expect("the tap has the host's address");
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
        let (heard, stop) = (
            Arc::new(Mutex::new(Heard {
                ordered: cpus == 1,
                ..Heard::default()
            })),
            Arc::<AtomicBool>::default(),
        );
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

    /// What was heard otherwise than each number once, whole and in order, or
    /// not heard at all.
    pub fn wrong(&self) -> Vec<String> {
        let heard = self.heard.lock().expect("the lock is not poisoned");
        let lost = heard
            .missing
            .iter()
            .filter(|(_, since)| since.elapsed() > OVERTAKEN)
            .map(|(number, _)| format!("number {number} never came"));
        heard.wrong.iter().cloned().chain(lost).take(8).collect()
    }

    /// The last number up to which each has come, once, whole and in order.
    pub fn number(&self) -> u64 {
        let wrong = self.wrong();
        assert!(wrong.is_empty(), "{wrong:?}");
        let heard = self.heard.lock().expect("the lock is not poisoned");
        heard
            .missing
            .first_key_value()
            .map_or(heard.number, |(missing, _)| missing - 1)
    }

    /// How many came after one sent later.
    pub fn overtaken(&self) -> u64 {
        let heard = self.heard.lock().expect("the lock is not poisoned");
        heard.overtaken
    }

    pub async fn beyond(&self, number: u64) -> u64 {
        let started = Instant::now();
        loop {
            let now = self.number();
            if now > number {
                return now;
            }
            assert!(
                started.elapsed() < PATIENCE,
                "nothing is heard after {number}"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

impl Drop for Numbered {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Heard {
    fn hear(&mut self, datagram: &[u8]) {
        let words = datagram.as_chunks::<8>().0;
        let [number, _marked, broken, now] =
            std::array::from_fn(|at| words.get(at).map_or(0, |word| u64::from_le_bytes(*word)));
        let rest = datagram.get(32..).unwrap_or_default();
        let overtaken = self.missing.remove(&number).is_some();
        if overtaken {
            self.overtaken += 1;
        } else if number <= self.number {
            self.wrong
                .push(format!("number {number} again, after {}", self.number));
        } else if number > self.number + 1 && (self.number != 0 || !self.ordered) {
            // Counted from one: of several processors the first may be overtaken too.
            if self.ordered {
                self.wrong
                    .push(format!("number {number} after {}", self.number));
            }
            let since = Instant::now();
            self.missing
                .extend((self.number + 1..number).map(|number| (number, since)));
        }
        // Two readings of a clock that never goes back may be the same, of two
        // processors more so: each datagram's number tells it from the others.
        if !overtaken && now < self.now {
            self.wrong
                .push(format!("number {number}, sent at {now} after {}", self.now));
        }
        let whole = rest.len() as u64 == number * 37 % 1200
            && (number..).zip(rest).all(|(from, byte)| from as u8 == *byte);
        if broken != 0 || !whole {
            self.wrong
                .push(format!("number {number}: whole: {whole}, broken: {broken}"));
        }
        if !overtaken {
            self.number = self.number.max(number);
            self.now = self.now.max(now);
        }
    }
}

/// Which frame each page of a machine's memory lies in.
pub struct Frames {
    pages: std::fs::File,
    first: u64,
}

impl Frames {
    /// The frame of each page as it is mapped now, 0 of one that is not.
    pub fn now(&self) -> Vec<u64> {
        use std::os::unix::fs::FileExt;
        let mut entries = vec![0; memory_size() as usize / 4096 * 8];
        self.pages
            .read_exact_at(&mut entries, self.first * 8)
            .expect("the vmm's pages are read");
        entries
            .as_chunks::<8>()
            .0
            .iter()
            .map(|entry| u64::from_le_bytes(*entry))
            .map(|entry| (entry >> 63) * (entry & ((1 << 55) - 1)))
            .collect()
    }
}

/// How late this server itself is: a thread on the processor the machine is kept
/// on, outside the machine, that sleeps a millisecond again and again. A server
/// stopped and given a machine check may miss a timer of its own, and whatever
/// runs on that processor then wakes late, the machine or not.
pub struct Witness {
    longest: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

impl Witness {
    pub fn new() -> Self {
        let (longest, stop) = (
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let (seen, over) = (longest.clone(), stop.clone());
        std::thread::spawn(move || {
            kept_on_the_processor(0);
            while !over.load(Ordering::Acquire) {
                let started = Instant::now();
                std::thread::sleep(Duration::from_millis(1));
                let took = u64::try_from(started.elapsed().as_nanos()).expect("a while");
                seen.fetch_max(took, Ordering::AcqRel);
            }
        });
        Self { longest, stop }
    }

    /// Its longest sleep of a millisecond, in nanoseconds.
    pub fn longest(&self) -> u64 {
        self.longest.load(Ordering::Acquire)
    }
}

impl Drop for Witness {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// Keeps a thread, 0 for the caller, on the processor checks are given to.
fn kept_on_the_processor(thread: libc::pid_t) {
    // SAFETY: a set of processors is valid when all zeroes, is the caller's
    // own, and outlives the call that reads it.
    let set = unsafe {
        let mut only: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(Checks::PROCESSOR, &mut only);
        libc::sched_setaffinity(thread, size_of_val(&only), &raw const only)
    };
    assert_eq!(set, 0, "the thread is kept on one processor");
}

/// What gives this server a machine check, from outside it (try/machine-check).
pub struct Checks(std::fs::File);

impl Checks {
    /// Where the machine is kept, so that one processor need be looked at.
    const PROCESSOR: usize = 1;

    /// Before any machine runs: it learns how the processors stand without one.
    pub fn new() -> Self {
        let port = std::fs::read_dir("/sys/class/virtio-ports")
            .expect("the ports of this server")
            .flatten()
            .find(|port| {
                std::fs::read_to_string(port.path().join("name"))
                    .is_ok_and(|name| name.trim() == "virtax.checks")
            })
            .expect("try/heal gives this server the port, with VIRTAX_TRY_MACHINE_CHECKS=1");
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(Path::new("/dev").join(port.file_name()))
            .expect("the port opens");
        let mut checks = Self(file);
        assert_eq!(checks.asks("look"), "seen");
        checks
    }

    fn asks(&mut self, what: &str) -> String {
        use std::io::{Read, Write};
        self.0
            .write_all(format!("{what}\n").as_bytes())
            .expect("the port takes it");
        let (mut answer, started) = (Vec::new(), Instant::now());
        while answer.last() != Some(&b'\n') {
            assert!(started.elapsed() < PATIENCE, "{what}: nobody answers");
            let mut some = [0; 256];
            // Nothing is read while nobody is at the other end.
            match self.0.read(&mut some).expect("the port is read") {
                0 => std::thread::sleep(Duration::from_millis(1)),
                read => answer.extend_from_slice(&some[..read]),
            }
        }
        String::from_utf8_lossy(&answer).trim().to_owned()
    }

    /// Destroys the frame, under the processor the machine is kept on. The
    /// server's own kernel counts the machine checks it takes: one that it does
    /// not count within two seconds never came to it.
    pub fn hit(&mut self, frame: u64) -> Hit {
        let before = Self::counted();
        let said = self.asks(&format!("hit {frame} {}", Self::PROCESSOR));
        if said == "late" {
            return Hit::Late;
        }
        let mut words = said.split(' ');
        let (Some("hit"), Some(_), Some(stopped)) = (words.next(), words.next(), words.next())
        else {
            panic!("frame {frame:#x}: {said}");
        };
        let stopped = stopped.parse().expect("a number of microseconds");
        let started = Instant::now();
        while Self::counted() == before {
            if started.elapsed() > Duration::from_secs(2) {
                Self::forgotten();
                return Hit::Lost;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Hit::Taken(stopped)
    }

    /// How many machine checks the kernel of this server has taken.
    fn counted() -> u64 {
        std::fs::read_to_string("/proc/interrupts")
            .expect("the kernel tells what interrupted it")
            .lines()
            .find_map(|line| line.trim_start().strip_prefix("MCE:"))
            .expect("this kernel counts machine checks")
            .split_whitespace()
            .map_while(|count| count.parse::<u64>().ok())
            .sum()
    }

    /// Clears what a check that never came left in the processor: that one is in
    /// progress (IA32_MCG_STATUS), with which the next would end the server, and
    /// what was wrong (the status of bank 9), which the kernel would read later.
    fn forgotten() {
        use std::os::unix::fs::FileExt;
        let registers = std::fs::File::options()
            .write(true)
            .open(format!("/dev/cpu/{}/msr", Self::PROCESSOR))
            .expect("try/heal loads the module that writes a processor's registers");
        for register in [0x425, 0x17a] {
            registers
                .write_all_at(&0u64.to_le_bytes(), register)
                .expect("the register is cleared");
        }
    }
}

/// What became of a machine check that was asked for.
pub enum Hit {
    /// The machine was not running just then, and nothing was done.
    Late,
    /// The frame was destroyed and the check never came to this server, so that
    /// whoever reads the frame reads what is no longer its bytes, untold. No
    /// processor does that: the server's own host lost the check. The machine
    /// proves nothing from here on.
    Lost,
    /// The kernel of this server took it, which was stopped for so many
    /// microseconds.
    Taken(u64),
}
