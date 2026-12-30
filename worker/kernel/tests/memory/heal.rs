//! Pages whose memory is destroyed: the module maps none of them, copies
//! none of them, gives none out, and says of each that it is lost. They are
//! destroyed by the module's test hook heal_hit, which writes random bytes
//! over a page and has the kernel mark its frame, as the kernel does after a
//! machine check.

use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

use virtax_host_module::{HealFailure, HealState, Memory, PAGE, Pages, Region, Storage};
use virtax_machine::{Bytes, HostFile};

use crate::away::{
    Asked, File, HeldWriteback, ROOMY_KEEP, hook, kick, put_away, put_away_now, settled, test_hooks,
};
use crate::common::{
    Base, Opened, base_page, forgotten, freeze, frozen_layer, layer, mapped, memory, own, pages,
    removed, stamped,
};
use crate::freeze::{mapped_again, unmap};
use crate::mapping::Mapping;

const MIB: u64 = 1 << 20;

/// Destroys the page that the region last mapped into `memory` has at
/// `index`: its own layer's (`own`), the one its writes copy (`below`), or the
/// one its own layer is putting away (`kept`).
fn hit(memory: &str, place: &str, index: u64) {
    std::fs::write(hook("heal_hit"), format!("{memory} 0 {place} {index}\n"))
        .unwrap_or_else(|error| panic!("page {index} of {memory} is destroyed: {error}"));
}

/// The number of the frame the last hit destroyed.
fn frame_hit() -> u64 {
    std::fs::read_to_string(hook("heal_frame"))
        .expect("the module says it")
        .trim()
        .parse()
        .expect("a number")
}

/// A bus error a touch was answered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BusError {
    code: i32,
    /// How far into the page touched the address it names lies.
    at: usize,
}

/// The page being touched, for [`caught`] to put memory in the place of.
static TOUCHED: AtomicUsize = AtomicUsize::new(0);
static CODE: AtomicI32 = AtomicI32::new(0);
static NAMED: AtomicUsize = AtomicUsize::new(0);

/// Keeps what the bus error says, and maps memory of the process's own over
/// the page touched, so that the instruction that was answered with it ends.
extern "C" fn caught(_: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    // SAFETY: the kernel gives the handler of a SIGBUS a siginfo with an address.
    let (code, named) = unsafe { ((*info).si_code, (*info).si_addr() as usize) };
    CODE.store(code, Ordering::SeqCst);
    NAMED.store(named, Ordering::SeqCst);
    // SAFETY: the page is one of the mapping `touch` made for itself alone.
    let over = unsafe {
        libc::mmap(
            TOUCHED.load(Ordering::SeqCst) as *mut libc::c_void,
            PAGE as usize,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    if over == libc::MAP_FAILED {
        // SAFETY: ends the process at once: the access would trap for ever.
        unsafe { libc::_exit(1) };
    }
}

/// Reads byte 100 of the page, or writes it, through a mapping of the same
/// memory made for this touch: the byte then there, or the bus error it was
/// answered with.
fn touch(mapping: &Mapping, index: u64, written: Option<u8>) -> Result<u8, BusError> {
    let again = mapped_again(mapping);
    // SAFETY: the page lies inside the mapping just made.
    let page = unsafe { again.0.add((index * PAGE) as usize) };
    TOUCHED.store(page as usize, Ordering::SeqCst);
    CODE.store(0, Ordering::SeqCst);
    // SAFETY: a sigaction is integers and a set of signals: all zeroes is one that takes no other signal.
    let (mut action, mut before): (libc::sigaction, libc::sigaction) =
        unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    action.sa_sigaction = caught as *const () as usize;
    action.sa_flags = libc::SA_SIGINFO;
    // SAFETY: both structs live through the call, and the handler calls only what a handler may.
    let taken = unsafe { libc::sigaction(libc::SIGBUS, &action, &mut before) };
    assert_eq!(taken, 0, "{}", std::io::Error::last_os_error());
    if let Some(byte) = written {
        // SAFETY: a byte of the live, writable mapping.
        unsafe { page.add(100).write_volatile(byte) };
    }
    // SAFETY: a byte of the live mapping.
    let byte = unsafe { page.add(100).read_volatile() };
    // SAFETY: puts back the action that was there, which lives through the call.
    let put_back = unsafe { libc::sigaction(libc::SIGBUS, &before, std::ptr::null_mut()) };
    assert_eq!(put_back, 0, "{}", std::io::Error::last_os_error());
    unmap(again, mapping);
    match CODE.load(Ordering::SeqCst) {
        0 => Ok(byte),
        code => Err(BusError {
            code,
            at: NAMED
                .load(Ordering::SeqCst)
                .wrapping_sub(TOUCHED.load(Ordering::SeqCst)),
        }),
    }
}

/// What a touch of byte 100 of a lost page is answered with: memory that is
/// gone, and where, as after the machine check itself.
const LOST: Result<u8, BusError> = Err(BusError {
    code: libc::BUS_MCEERR_AR,
    at: 100,
});

/// The module turns no access to a marked page into a mapping of it: not a
/// read, not a write, and not a fault nearby, which maps the pages around
/// the one it brings back from the put-away file.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_fault_never_maps_a_marked_page() {
    test_hooks();
    const REGION: u64 = 16 * MIB / PAGE;
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let file = File::made("heal-around", 128 * MIB);
    let (source, source_mapping) =
        mapped(&control, REGION, &[], &format!("heal-around-source-{run}"));
    for index in 0..REGION {
        source_mapping.write(index, index as u8 | 1);
    }
    let source = freeze(&control, &source);
    let point = frozen_layer(&source);
    removed(&control, vec![(source, source_mapping)]);
    let region = control
        .create(Bytes(REGION * PAGE), std::slice::from_ref(&point), &own())
        .unwrap()
        .unwrap();
    let away = put_away(&control, &file, 2 * MIB);
    settled(&control, Asked::PutAway(12 * MIB));
    // From here on nothing more is put away: the pages laid now stay.
    let roomy = put_away(&control, &file, 1 << 30);
    let first = 64;
    let (marked, spared) = (first + 5, first + 6);
    control
        .write(
            &region.name,
            Bytes(marked * PAGE),
            &vec![0x77; 2 * PAGE as usize],
        )
        .unwrap()
        .unwrap();
    let name = format!("heal-around-{run}");
    control
        .map(&region.name, &memory(&name), Bytes(0))
        .unwrap()
        .unwrap();
    let mapping = Mapping::of(Memory::take(&memory(&name)).unwrap().unwrap());
    hit(&name, "own", marked);
    assert_eq!(
        mapping.page(first)[100],
        first as u8 | 1,
        "the page brought back reads as written"
    );
    let around: Vec<u64> = (first..first + 64)
        .filter(|&index| mapping.maps(index))
        .collect();
    let wanted: Vec<u64> = (first..first + 64)
        .filter(|&index| index != marked)
        .collect();
    assert_eq!(
        around, wanted,
        "the pages around the one brought back are mapped, but for the marked one"
    );
    assert_eq!(mapping.page(spared)[100], 0x77, "its neighbour is whole");
    assert_eq!(touch(&mapping, marked, None), LOST, "a read of it");
    assert_eq!(touch(&mapping, marked, Some(1)), LOST, "a write to it");
    assert!(!mapping.maps(marked), "no touch of it mapped it");
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&point]);
    drop(roomy);
    drop(away);
}

/// A write to a page whose copy below is lost: the module does not read it,
/// so the server goes on; the write is answered with a bus error; the own
/// layer is given nothing and nothing is told written; and the pages beside
/// it are copied up as ever.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_copy_up_from_a_lost_page_answers_a_bus_error_and_the_server_lives() {
    test_hooks();
    const REGION: u64 = 64;
    const LOST_PAGE: u64 = 5;
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let name = format!("heal-copy-up-{run}");
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in 0..REGION {
        mapping.write(index, 0x11);
    }
    control.written(&region.name, region.size).unwrap().unwrap();
    let region = freeze(&control, &region);
    let frozen = frozen_layer(&region);
    let frame = mapping.frame(LOST_PAGE);
    hit(&name, "below", LOST_PAGE);
    assert_eq!(frame_hit(), frame, "the page the machine read is destroyed");
    assert_eq!(touch(&mapping, LOST_PAGE, Some(0x22)), LOST);
    assert_eq!(
        control.holds(&region.chain.own).unwrap().unwrap(),
        vec![],
        "the own layer is given no page"
    );
    assert_eq!(
        control.written(&region.name, region.size).unwrap().unwrap(),
        vec![],
        "nothing is told written"
    );
    for index in (0..REGION).filter(|&index| index != LOST_PAGE) {
        assert_eq!(touch(&mapping, index, Some(0x33)), Ok(0x33), "page {index}");
    }
    assert_eq!(
        pages(&control.written(&region.name, region.size).unwrap().unwrap()),
        vec![(0, LOST_PAGE), (LOST_PAGE + 1, REGION - LOST_PAGE - 1)],
        "every other page is copied up and told written"
    );
    assert_eq!(touch(&mapping, LOST_PAGE, Some(0x22)), LOST, "still lost");
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
}

/// A page lost from a region's own layer, and one lost from the layer it
/// lies on: each touch, a read or a write, is answered with a bus error that
/// says memory is gone and where, in every machine that sees the page; a
/// system call that reads the page fails with EFAULT; every other page reads
/// as it was, and the regions are removed as ever.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_region_not_healing_answers_a_marked_page_with_a_bus_error_and_no_panic() {
    test_hooks();
    const REGION: u64 = 16;
    const OWN: u64 = 1;
    const BELOW: u64 = 2;
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let base = Base::imported(&control, "heal-marked", REGION);
    let under = std::slice::from_ref(&base.layer);
    let name = format!("heal-marked-{run}");
    let (region, mapping) = mapped(&control, REGION, under, &name);
    let (other, other_mapping) = mapped(&control, REGION, under, &format!("heal-beside-{run}"));
    mapping.write(OWN, 0xa5);
    let frame = mapping.frame(OWN);
    hit(&name, "own", OWN);
    assert_eq!(
        frame_hit(),
        frame,
        "the page the machine wrote is destroyed"
    );
    let frame = mapping.frame(BELOW);
    hit(&name, "below", BELOW);
    assert_eq!(frame_hit(), frame, "the page the machine read is destroyed");
    // Not the base layer's own file, which is in the same directory.
    let path = crate::common::try_directory().join(format!("virtax-heal-written-out-{run}"));
    let file = std::fs::File::create(&path).unwrap();
    for index in [OWN, BELOW] {
        assert_eq!(touch(&mapping, index, None), LOST, "a read of {index}");
        assert_eq!(touch(&mapping, index, Some(1)), LOST, "a write to {index}");
        // SAFETY: the page lies inside the live mapping; the kernel reads it, and nothing here does.
        let written = unsafe {
            libc::write(
                file.as_raw_fd(),
                mapping.address().0.add((index * PAGE) as usize).cast(),
                PAGE as usize,
            )
        };
        assert_eq!(
            (written, std::io::Error::last_os_error().raw_os_error()),
            (-1, Some(libc::EFAULT)),
            "a system call that reads page {index}"
        );
    }
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        touch(&other_mapping, BELOW, None),
        LOST,
        "the machine beside it over the same layer"
    );
    assert_eq!(
        other_mapping.page(OWN),
        base_page(OWN),
        "a page lost from one machine's own layer is whole in another"
    );
    other_mapping.write(OWN, 0x5a);
    assert_eq!(other_mapping.page(OWN), stamped(OWN, 0x5a));
    for index in (0..REGION).filter(|index| ![OWN, BELOW].contains(index)) {
        assert_eq!(mapping.page(index), base_page(index), "page {index}");
        assert_eq!(other_mapping.page(index), base_page(index), "page {index}");
    }
    removed(&control, vec![(region, mapping), (other, other_mapping)]);
    base.forgotten(&control);
}

/// A marked page stays in memory while every page beside it is put away:
/// brought back it would come in another frame, unmarked, its destroyed
/// bytes given out as the machine's.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_marked_page_is_never_put_away() {
    test_hooks();
    const REGION: u64 = 64;
    const MARKED: u64 = 3;
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let file = File::made("heal-kept", 4 * MIB);
    let name = format!("heal-kept-{run}");
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in 0..REGION {
        mapping.write(index, 0x44);
    }
    hit(&name, "own", MARKED);
    let away = put_away(&control, &file, ROOMY_KEEP);
    put_away_now(&control, &file, REGION - 1);
    // Kicked again, the away thread looks at what is left each time.
    for _ in 0..20 {
        kick(&control, &file);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let now = control.held().unwrap();
    assert_eq!(
        (now.in_memory, now.put_away),
        (Bytes(PAGE), Bytes((REGION - 1) * PAGE)),
        "all but the marked page are put away"
    );
    assert_eq!(touch(&mapping, MARKED, None), LOST);
    assert_eq!(touch(&mapping, MARKED + 1, None), Ok(0x44));
    removed(&control, vec![(region, mapping)]);
    drop(away);
}

/// What a call of the module answers for a page whose memory is destroyed.
const EHWPOISON: i32 = 133;

/// Page `index` of the region, as the module's read call gives it: its bytes,
/// or the error the call failed with, having left the buffer as it was.
fn read_out_of(control: &Opened, region: &Region, index: u64) -> Result<Vec<u8>, i32> {
    let mut page = vec![0xee; PAGE as usize];
    let asked = Pages {
        from: Bytes(index * PAGE),
        size: Bytes(PAGE),
    };
    match control.read(&region.name, asked, &mut page) {
        Ok(zeros) => {
            assert_eq!(zeros, Ok(vec![]), "page {index} is not of zeros");
            Ok(page)
        }
        Err(error) => {
            assert_eq!(page, vec![0xee; PAGE as usize], "page {index} is not given");
            Err(error.raw_os_error().expect("the module's own answer"))
        }
    }
}

/// A read of a region, as a move and a capture make it, meets a page lost
/// from its own layer and one lost from the layer below: it fails with
/// EHWPOISON, telling neither zeros nor any of the bytes; every other page is
/// given as ever, and the runs of zeros are named.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_read_of_a_lost_page_fails_and_gives_none_of_its_bytes() {
    test_hooks();
    const REGION: u64 = 16;
    const OWN: u64 = 1;
    const BELOW: u64 = 2;
    const EMPTY: u64 = 9;
    let control = crate::common::open().unwrap();
    let name = format!("heal-read-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in (0..REGION).filter(|&index| index != EMPTY) {
        mapping.write(index, 0x51);
    }
    let region = freeze(&control, &region);
    let frozen = frozen_layer(&region);
    mapping.write(OWN, 0x52);
    let mut expected = vec![0; PAGE as usize];
    expected[100] = 0x52;
    assert_eq!(read_out_of(&control, &region, OWN), Ok(expected.clone()));
    hit(&name, "own", OWN);
    hit(&name, "below", BELOW);
    expected[100] = 0x51;
    for index in (0..REGION).filter(|&index| index != EMPTY) {
        let read = read_out_of(&control, &region, index);
        if [OWN, BELOW].contains(&index) {
            assert_eq!(read, Err(EHWPOISON), "page {index}");
        } else {
            assert_eq!(read, Ok(expected.clone()), "page {index}");
        }
    }
    let mut all = vec![0; (REGION * PAGE) as usize];
    let whole = Pages {
        from: Bytes(0),
        size: Bytes(REGION * PAGE),
    };
    let read = control.read(&region.name, whole, &mut all);
    assert_eq!(read.unwrap_err().raw_os_error(), Some(EHWPOISON));
    let after = (BELOW + 1) * PAGE;
    let whole = Pages {
        from: Bytes(after),
        size: Bytes(REGION * PAGE - after),
    };
    let zeros = control
        .read(&region.name, whole, &mut all[after as usize..])
        .unwrap()
        .unwrap();
    // The runs are told from the start of the region.
    assert_eq!(pages(&zeros), vec![(EMPTY, 1)]);
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
}

/// A shared layer with a lost page is not written out as if it were whole:
/// the export fails with EHWPOISON.
#[test]
#[ignore = "needs root and the host module loaded"]
fn an_export_of_a_layer_with_a_lost_page_fails() {
    test_hooks();
    const REGION: u64 = 16;
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let name = format!("heal-export-{run}");
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in 0..REGION {
        mapping.write(index, 0x61);
    }
    let region = freeze(&control, &region);
    let frozen = frozen_layer(&region);
    let path = crate::common::try_directory().join(format!("virtax-heal-export-{run}"));
    let to = HostFile::from(path.clone());
    control.export(&frozen, &to).unwrap().unwrap();
    hit(&name, "below", 7);
    match control.export(&frozen, &to) {
        Err(virtax_host_module::Error::Host(error)) => {
            assert_eq!(error.raw_os_error(), Some(EHWPOISON));
        }
        other => panic!("the export of a layer with a lost page answered {other:?}"),
    }
    std::fs::remove_file(&path).unwrap();
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
}

/// The storage device answers a lost page with a medium error, as a disk
/// answers a sector it cannot read, and gives the pages beside it; a page of a
/// layer's file it reads again from the file.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_lost_page_read_from_the_storage_device_is_a_medium_error() {
    test_hooks();
    const REGION: u64 = 16;
    const LOST_PAGE: u64 = 7;
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let storage = Storage::open().unwrap();
    let base = Base::imported(&control, "heal-out", REGION);
    let name = format!("heal-out-{run}");
    let (region, mapping) = mapped(&control, REGION, std::slice::from_ref(&base.layer), &name);
    let _ = mapping.frame(0);
    hit(&name, "below", 0);
    for index in 1..REGION {
        mapping.write(index, 0x71);
    }
    let region = freeze(&control, &region);
    let frozen = frozen_layer(&region);
    hit(&name, "below", LOST_PAGE);
    let outgoing = storage.outgoing(&frozen).unwrap().unwrap();
    for index in 1..REGION {
        let mut page = vec![0xee; PAGE as usize];
        let read = outgoing.read(index * PAGE, &mut page);
        if index == LOST_PAGE {
            assert_eq!(read.unwrap_err().raw_os_error(), Some(libc::ENODATA));
            assert_eq!(page, vec![0xee; PAGE as usize], "none of it is given");
        } else {
            read.unwrap();
            assert_eq!(page, stamped(index, 0x71), "page {index}");
        }
    }
    let mut page = vec![0; PAGE as usize];
    let from_file = storage.outgoing(&base.layer).unwrap().unwrap();
    from_file.read(0, &mut page).unwrap();
    assert_eq!(page, base_page(0), "read again from the layer's file");
    drop((outgoing, from_file));
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
    base.forgotten(&control);
}

/// A layer being received has a page lost: a write that covers only a part of
/// it would need its other bytes, and is answered with a medium error; one
/// that covers it whole puts a new page in its place.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_write_over_part_of_a_lost_page_is_a_medium_error_and_one_over_all_of_it_lays_the_page() {
    test_hooks();
    const SIZE: u64 = 4;
    const LOST_PAGE: u64 = 2;
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let storage = Storage::open().unwrap();
    let received = layer(&format!("heal-in-{run}"));
    control
        .receive(&received, Bytes(SIZE * PAGE))
        .unwrap()
        .unwrap();
    let incoming = storage.incoming(&received).unwrap().unwrap();
    for index in 0..SIZE {
        incoming.write(index * PAGE, &stamped(index, 0x81)).unwrap();
    }
    std::fs::write(
        hook("heal_hit_layer"),
        format!("{} {LOST_PAGE}\n", received.as_str()),
    )
    .expect("the page is destroyed");
    for part in [0, 100, PAGE - 100] {
        assert_eq!(
            incoming
                .write(LOST_PAGE * PAGE + part, &[0x82; 100])
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ENODATA),
            "a write over 100 bytes at {part}"
        );
    }
    // The part of a page beside it is laid as ever.
    incoming.write(PAGE, &[0x82; 100]).unwrap();
    incoming
        .write(LOST_PAGE * PAGE, &stamped(LOST_PAGE, 0x83))
        .unwrap();
    incoming.finish().unwrap();
    let mut beside = stamped(1, 0x81);
    beside[..100].fill(0x82);
    assert_eq!(
        crate::common::read_out(&storage, &received),
        vec![
            (0, stamped(0, 0x81)),
            (1, beside),
            (2, stamped(2, 0x83)),
            (3, stamped(3, 0x81)),
        ]
    );
    forgotten(&control, [&received]);
}

/// A page is lost between its copy into the put-away file and the end of the
/// batch's write-back, while the module still keeps it: it is answered as
/// lost, never read from a file that may not have it yet; once the file has
/// it, it reads as it was written.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_lost_while_it_is_being_put_away_is_lost_until_its_file_has_it() {
    test_hooks();
    const REGION: u64 = 8;
    const LOST_PAGE: u64 = 3;
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let file = File::made("heal-batch", 4 * MIB);
    let name = format!("heal-batch-{run}");
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in 0..REGION {
        mapping.write(index, 0x91);
    }
    let away = put_away(&control, &file, ROOMY_KEEP);
    let held = HeldWriteback::held();
    hit(&name, "kept", LOST_PAGE);
    assert_eq!(touch(&mapping, LOST_PAGE, None), LOST);
    assert_eq!(
        read_out_of(&control, &region, LOST_PAGE),
        Err(EHWPOISON),
        "the read call"
    );
    drop(held);
    put_away_now(&control, &file, REGION);
    assert_eq!(touch(&mapping, LOST_PAGE, None), Ok(0x91));
    removed(&control, vec![(region, mapping)]);
    drop(away);
}

/// Sets a module parameter of the tests to 1 until dropped.
struct Set(&'static str);

impl Set {
    fn on(name: &'static str) -> Self {
        std::fs::write(hook(name), "1\n").expect("the module takes it");
        Self(name)
    }
}

impl Drop for Set {
    fn drop(&mut self) {
        let _ = std::fs::write(hook(self.0), "0\n");
    }
}

/// Healing is refused, by its own name, on a host whose processor cannot
/// read a lost page and go on; on one that can, a memory that is not healing
/// answers so to every healing call, and counts nothing.
#[test]
#[ignore = "needs root and the host module loaded"]
fn healing_is_refused_on_a_kernel_or_processor_that_cannot_mark_or_survive_a_bad_page() {
    test_hooks();
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let (region, mapping) = mapped(&control, 16, &[], &format!("heal-refused-{run}"));
    let healing = &mapping.memory;
    let without = Set::on("heal_no_erms");
    assert_eq!(
        healing.heal_on(None).unwrap(),
        Err(HealFailure::CannotSurviveBadRead)
    );
    drop(without);
    for (call, answered) in [
        ("on", healing.heal_on(None)),
        ("build", healing.heal_build()),
        ("step", healing.heal_step()),
        ("safe", healing.heal_safe(1)),
        ("back", healing.heal_back(0)),
        ("now", healing.heal_now()),
        ("patrol", healing.heal_patrol(0, 16)),
        ("off", healing.heal_off()),
    ] {
        assert_eq!(answered.unwrap(), Err(HealFailure::NotHealing), "{call}");
    }
    let counts = healing.heal_counts().unwrap();
    assert_eq!(
        (counts.state, counts.stopped_for, counts.hits_found),
        (HealState::Off, None, 0)
    );
    removed(&control, vec![(region, mapping)]);
}
