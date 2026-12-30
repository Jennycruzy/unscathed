//! Pages whose memory is destroyed: the module maps none of them, copies
//! none of them, gives none out, and says of each that it is lost. They are
//! destroyed by the module's test hook heal_hit, which writes random bytes
//! over a page and has the kernel mark its frame, as the kernel does after a
//! machine check.

use std::io::Read;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use virtax_host_module::{
    CreateFailure, ExportFailure, ForgetFailure, FreezeFailure, HealAnswer, HealFailure, HealState,
    HealStop, Healed, LayerHealing, LayerInUse, Listed, MapFailure, Memory, MemoryHealing,
    MergeFailure, OutgoingFailure, PAGE, Pages, PutAwayFailure, Region, RegionHealing, RegionInUse,
    RemoveFailure, Storage, Under, WriteFailure,
};
use virtax_machine::{Bytes, HostFile};

use crate::away::{
    Asked, File, HeldWriteback, ROOMY_KEEP, hook, kick, put_away, put_away_now, settled, test_hooks,
};
use crate::common::{
    Base, Opened, base_page, forgotten, freeze, frozen_layer, layer, mapped, memory, own, pages,
    removed, stamped,
};
use crate::freeze::{mapped_again, unmap};
use crate::mapping::{Address, Mapping};

mod losses;
mod steps;

const MIB: u64 = 1 << 20;

/// Destroys the page that the region last mapped into `memory` has at
/// `index`: its own layer's (`own`), the one its writes copy (`below`), or the
/// one its own layer is putting away (`kept`); where it heals the one of its
/// safe step (`safe`) or of the frozen one (`frozen`), or the parity page of
/// group `index` (`parity`), and the one the group has once the frozen step
/// is safe (`next_parity`).
fn hit(memory: &str, place: &str, index: u64) {
    destroyed("heal_hit", memory, 0, place, index);
}

/// As [`hit`], but nothing marks the frame nor unmaps the page.
fn change(memory: &str, place: &str, index: u64) {
    destroyed("heal_change", memory, 0, place, index);
}

/// By `heal_hit` or `heal_change`, the page of the region mapped `region`
/// before the last one.
fn destroyed(by: &str, memory: &str, region: u32, place: &str, index: u64) {
    std::fs::write(hook(by), format!("{memory} {region} {place} {index}\n"))
        .unwrap_or_else(|error| panic!("the {place} page {index} of {memory}: {error}"));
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

/// Holds the module at one of its test hooks, the next time it comes there,
/// until dropped.
struct Hold(&'static str);

impl Hold {
    fn next(name: &'static str) -> Self {
        std::fs::write(hook(name), "1\n").expect("the module takes it");
        Self(name)
    }

    /// Returns once the module is held there.
    fn reached(&self) {
        let until = Instant::now() + Duration::from_secs(20);
        while std::fs::read_to_string(hook(self.0))
            .expect("the module says whether it is held")
            .trim()
            != "2"
        {
            assert!(Instant::now() < until, "the module is held at {}", self.0);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let _ = std::fs::write(hook(self.0), "0\n");
    }
}

/// A healing call that is neither refused nor finds anything lost.
fn healed(answer: std::io::Result<Result<Healed, HealFailure>>) -> Healed {
    let healed = answer
        .expect("the test machine can do this")
        .expect("the call is not refused");
    assert_eq!(healed.answer, HealAnswer::Done);
    healed
}

/// Turns healing on and builds the memory's parity.
fn built(memory: &Memory) {
    healed(memory.heal_on(None));
    healed(memory.heal_build());
}

/// Has the module check every group of the memory against its pages, their
/// sums and its parity: the first wrong one, if any is.
fn wrong_group(memory: &str) -> Option<u64> {
    std::fs::write(hook("heal_audit"), format!("{memory}\n"))
        .expect("the memory's parity is built");
    let wrong: u64 = std::fs::read_to_string(hook("heal_audit"))
        .expect("the module says it")
        .trim()
        .parse()
        .expect("a number");
    wrong.checked_sub(1)
}

/// Every byte of the region, as the module's read call gives it.
fn bytes_of(control: &Opened, region: &Region, count: u64) -> Vec<u8> {
    let mut all = vec![0; (count * PAGE) as usize];
    let whole = Pages {
        from: Bytes(0),
        size: Bytes(count * PAGE),
    };
    // The pages of zeros are only named: the buffer has them as zeros already.
    control
        .read(&region.name, whole, &mut all)
        .expect("the test machine can do this")
        .expect("the region is there");
    all
}

/// Asserts that the machine and the read call both see `expected`.
fn sees(control: &Opened, region: &Region, mapping: &Mapping, expected: &[u8], when: &str) {
    let count = expected.len() as u64 / PAGE;
    assert!(
        bytes_of(control, region, count) == expected,
        "the read call sees every byte, {when}"
    );
    for (index, page) in expected.chunks(PAGE as usize).enumerate() {
        assert!(
            mapping.page(index as u64) == page,
            "the machine sees page {index}, {when}"
        );
    }
}

/// The region as the module's listing tells it, which is all a worker that
/// starts again has to know it by.
fn told(control: &Opened, region: &Region) -> Listed {
    control
        .regions()
        .expect("the test machine can do this")
        .expect("the module lists its regions")
        .into_iter()
        .find(|listed| listed.region == region.name)
        .expect("the region is listed")
}

/// How many layers the module has.
fn layers(control: &Opened) -> u64 {
    control.held().expect("the test machine can do this").layers
}

/// A region with a layer of a file, a frozen layer and an own layer, each
/// with pages the ones above it do not have, and pages no layer has.
fn layered(control: &Opened, base: &Base, size: u64, name: &str) -> (Region, Mapping) {
    let (region, mapping) = mapped(control, size, std::slice::from_ref(&base.layer), name);
    for index in (0..size).step_by(3) {
        mapping.write(index, 0x11);
    }
    let region = freeze(control, &region);
    for index in (0..size).step_by(7) {
        mapping.write(index, 0x22);
    }
    (region, mapping)
}

/// Turning healing on, building its parity and turning it off change no byte
/// of the region, whichever layer has it; every group's parity and sums are
/// then right, a last group with fewer pages than the others among them, and
/// stay so while the machine writes.
#[test]
#[ignore = "needs root and the host module loaded"]
fn healing_turned_on_leaves_every_byte_of_the_region_as_it_was() {
    test_hooks();
    // 26 groups, 21 of them of eight pages and 5 of seven.
    const REGION: u64 = 203;
    const GROUPS: u64 = 26;
    let control = crate::common::open().unwrap();
    let base = Base::imported(&control, "heal-bytes", 64);
    let name = format!("heal-bytes-{}", std::process::id());
    let (region, mapping) = layered(&control, &base, REGION, &name);
    let mut expected = bytes_of(&control, &region, REGION);
    healed(mapping.memory.heal_on(None));
    sees(&control, &region, &mapping, &expected, "healing just on");
    assert_eq!(healed(mapping.memory.heal_build()).pages, REGION);
    sees(&control, &region, &mapping, &expected, "its parity built");
    assert_eq!(wrong_group(&name), None);
    let counts = mapping.memory.heal_counts().unwrap();
    assert_eq!(
        (counts.state, counts.step, counts.safe_step),
        (HealState::Built, 1, 0)
    );
    assert_eq!((counts.parity_pages, counts.heal_layers), (GROUPS, 1));
    assert_eq!((counts.hits_found, counts.stopped), (0, 0));
    for index in (0..REGION).step_by(2) {
        mapping.write(index, 0x33);
        expected[(index * PAGE) as usize + 100] = 0x33;
    }
    sees(&control, &region, &mapping, &expected, "written meanwhile");
    assert_eq!(
        wrong_group(&name),
        None,
        "what is written on top is not in it"
    );
    healed(mapping.memory.heal_off());
    sees(&control, &region, &mapping, &expected, "healing off again");
    let frozen = frozen_layer(&region);
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
    base.forgotten(&control);
}

/// A group whose pages no layer has, or whose bytes are all zeros together,
/// takes no parity page.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_group_of_zeros_takes_no_parity_page() {
    test_hooks();
    const REGION: u64 = 64;
    let control = crate::common::open().unwrap();
    let name = format!("heal-zeros-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    // Eight groups: page 5 is of the sixth, 6 and 14 are of the seventh, and
    // of the same bytes.
    for index in [5, 6, 14] {
        mapping.write(index, 0x44);
    }
    built(&mapping.memory);
    assert_eq!(mapping.memory.heal_counts().unwrap().parity_pages, 1);
    assert_eq!(wrong_group(&name), None);
    removed(&control, vec![(region, mapping)]);
}

/// Parity is built from the file of a layer whose pages nothing has read yet,
/// and none of them is kept for it. A page first read once it is built is
/// kept then, and carries its index like the pages there before.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_of_a_layers_file_is_in_its_parity_whether_or_not_it_was_read_before() {
    test_hooks();
    // Five groups, none of them all zeros together in the file.
    const REGION: u64 = 40;
    let control = crate::common::open().unwrap();
    let base = Base::imported(&control, "heal-file", REGION);
    let name = format!("heal-file-{}", std::process::id());
    let over = std::slice::from_ref(&base.layer);
    let (region, mapping) = mapped(&control, REGION, over, &name);
    assert_eq!(mapping.page(9), base_page(9));
    let in_memory = control.held().unwrap().in_memory;
    built(&mapping.memory);
    assert_eq!(control.held().unwrap().in_memory, in_memory);
    assert_eq!(mapping.memory.heal_counts().unwrap().parity_pages, 5);
    assert_eq!(
        wrong_group(&name),
        None,
        "but for page 9 read from the file"
    );
    for index in 0..REGION {
        assert_eq!(mapping.page(index), base_page(index), "page {index}");
    }
    assert_eq!(wrong_group(&name), None, "every page kept since");
    removed(&control, vec![(region, mapping)]);
    base.forgotten(&control);
}

/// The check the tests above rest on finds a group that is not as it was.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_group_with_a_lost_page_is_told_by_the_check_of_every_group() {
    test_hooks();
    const REGION: u64 = 64;
    let control = crate::common::open().unwrap();
    let name = format!("heal-audit-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in 0..REGION {
        mapping.write(index, 0x45);
    }
    built(&mapping.memory);
    assert_eq!(wrong_group(&name), None);
    hit(&name, "below", 19);
    assert_eq!(wrong_group(&name), Some(19 % 8));
    removed(&control, vec![(region, mapping)]);
}

/// After healing the region is what it was before: the same own layer, with
/// what was written before and while it healed, on the same layers, and no
/// layer more in the module.
#[test]
#[ignore = "needs root and the host module loaded"]
fn healing_turned_off_leaves_the_chain_the_worker_knew() {
    test_hooks();
    const REGION: u64 = 203;
    let control = crate::common::open().unwrap();
    let base = Base::imported(&control, "heal-chain", 64);
    let name = format!("heal-chain-{}", std::process::id());
    let (region, mapping) = layered(&control, &base, REGION, &name);
    let mut expected = bytes_of(&control, &region, REGION);
    let (before, many) = (told(&control, &region), layers(&control));
    for (round, healing_built) in [(0x41, false), (0x42, true)] {
        healed(mapping.memory.heal_on(None));
        if healing_built {
            healed(mapping.memory.heal_build());
        }
        assert_eq!(layers(&control), many + 1, "healing's own");
        // A page of the own layer before, one below it, and one of no layer.
        for index in [7, 3, 200] {
            mapping.write(index, round);
            expected[(index * PAGE) as usize + 100] = round;
        }
        assert_eq!(healed(mapping.memory.heal_off()).pages, 3, "pages moved");
        assert_eq!(layers(&control), many);
        assert_eq!(told(&control, &region).own, before.own);
        sees(&control, &region, &mapping, &expected, "healing off");
        assert_eq!(mapping.memory.heal_counts().unwrap().state, HealState::Off);
    }
    // 3 and 200 are now in the own layer, where 7 was already.
    assert_eq!(
        told(&control, &region).held.0,
        before.held.0 + 2 * PAGE,
        "no page is held twice"
    );
    let under = region.chain.under.clone();
    let region = freeze(&control, &region);
    assert_eq!(region.chain.under[..under.len()], under[..]);
    assert_eq!(frozen_layer(&region), before.own);
    let frozen: Vec<_> = [&under[1], &region.chain.under[2]]
        .into_iter()
        .map(|under| match under {
            Under::Shared(layer) | Under::Provided(layer) => layer.clone(),
        })
        .collect();
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, &frozen);
    base.forgotten(&control);
}

/// What was written while the region healed is in the layer a freeze right
/// after gives out, and the machine writes on in the next.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_freeze_right_after_healing_is_turned_off_succeeds() {
    test_hooks();
    const REGION: u64 = 64;
    let control = crate::common::open().unwrap();
    let storage = Storage::open().unwrap();
    let name = format!("heal-freeze-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    mapping.write(1, 0x51);
    mapping.write(2, 0x51);
    built(&mapping.memory);
    mapping.write(2, 0x52);
    mapping.write(3, 0x52);
    healed(mapping.memory.heal_off());
    let region = freeze(&control, &region);
    // Mapped writable while the region healed: written to again, each is
    // copied up, and the frozen layer keeps what it has.
    for index in 1..4 {
        mapping.write(index, 0x53);
    }
    let frozen = frozen_layer(&region);
    let kept: Vec<_> = crate::common::read_out(&storage, &frozen)
        .into_iter()
        .map(|(index, page)| (index, page[100]))
        .collect();
    assert_eq!(kept, vec![(1, 0x51), (2, 0x52), (3, 0x52)]);
    for index in 1..4 {
        assert_eq!(mapping.page(index)[100], 0x53);
    }
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
}

/// The file whose call turned healing on goes, as when its process is killed,
/// while another still has the memory mapped: healing goes with it. The other
/// file going changes nothing.
#[test]
#[ignore = "needs root and the host module loaded"]
fn closing_the_memory_while_healing_leaves_the_chain_the_worker_knew() {
    test_hooks();
    const REGION: u64 = 64;
    let control = crate::common::open().unwrap();
    let name = format!("heal-close-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in 0..REGION {
        mapping.write(index, 0x61);
    }
    let (before, many) = (told(&control, &region), layers(&control));
    let other = |name: &str| Mapping::of(Memory::take(&memory(name)).unwrap().unwrap());
    let staying = other(&name);
    let going = other(&name);
    built(&mapping.memory);
    drop(going);
    assert_eq!(
        staying.memory.heal_counts().unwrap().state,
        HealState::Built,
        "another file of the memory went"
    );
    staying.write(5, 0x62);
    let mut expected = bytes_of(&control, &region, REGION);
    assert_eq!(expected[5 * PAGE as usize + 100], 0x62);
    drop(mapping);
    assert_eq!(staying.memory.heal_counts().unwrap().state, HealState::Off);
    assert_eq!(layers(&control), many);
    assert_eq!(told(&control, &region).own, before.own);
    sees(
        &control,
        &region,
        &staying,
        &expected,
        "the healing file gone",
    );
    staying.write(6, 0x63);
    expected[6 * PAGE as usize + 100] = 0x63;
    let region = freeze(&control, &region);
    let frozen = frozen_layer(&region);
    assert_eq!(frozen, before.own);
    sees(&control, &region, &staying, &expected, "frozen after it");
    removed(&control, vec![(region, staying)]);
    forgotten(&control, [&frozen]);
}

/// The calls that would change a healing region's chain, or the memory's
/// regions, are refused by healing's name, change nothing, and are answered
/// again once it is off.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_freeze_a_merge_or_a_map_of_a_healing_region_is_refused_as_healing() {
    test_hooks();
    const REGION: u64 = 16;
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let name = format!("heal-refuses-{run}");
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    mapping.write(1, 0x71);
    let region = freeze(&control, &region);
    let frozen = frozen_layer(&region);
    mapping.write(2, 0x71);
    let beside = control
        .create(Bytes(REGION * PAGE), &[], &own())
        .unwrap()
        .unwrap();
    let merged = layer(&format!("heal-merged-{run}"));
    let healing = || RegionHealing {
        region: region.name.clone(),
    };
    let at = Bytes(REGION * PAGE);
    built(&mapping.memory);
    let before = told(&control, &region);
    assert_eq!(
        control.freeze(&region.name, &own()).unwrap(),
        Err(FreezeFailure::Healing(healing()))
    );
    assert_eq!(
        control
            .merge(&region.name, std::slice::from_ref(&frozen), &merged)
            .unwrap(),
        Err(MergeFailure::Healing(healing()))
    );
    assert_eq!(
        control.map(&beside.name, &memory(&name), at).unwrap(),
        Err(MapFailure::Healing(MemoryHealing {
            memory: memory(&name)
        }))
    );
    assert_eq!(
        control.remove(&region.name).unwrap(),
        Err(RemoveFailure::RegionInUse(RegionInUse {
            region: region.name.clone()
        })),
        "a region whose memory is taken is not removed, healing or not"
    );
    assert_eq!(told(&control, &region).own, before.own);
    healed(mapping.memory.heal_off());
    control
        .map(&beside.name, &memory(&name), at)
        .unwrap()
        .unwrap();
    let after = control
        .merge(&region.name, std::slice::from_ref(&frozen), &merged)
        .unwrap()
        .unwrap();
    let last = freeze(&control, &after);
    drop(mapping);
    for region in [&last, &beside] {
        control.remove(&region.name).unwrap().unwrap();
    }
    forgotten(&control, [&frozen, &merged, &frozen_layer(&last)]);
}

/// A merge gathers with no lock held, and healing may be turned on meanwhile:
/// the merge is then refused, as one that began after it is.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_merge_still_gathering_when_healing_is_turned_on_is_refused_as_healing() {
    test_hooks();
    const REGION: u64 = 16;
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let name = format!("heal-merging-{run}");
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    mapping.write(1, 0x72);
    let region = freeze(&control, &region);
    let frozen = frozen_layer(&region);
    let expected = bytes_of(&control, &region, REGION);
    let merged = layer(&format!("heal-merging-{run}"));
    let gathered = Hold::next("hold_merge_gathered");
    let answer = std::thread::scope(|scope| {
        let merging =
            scope.spawn(|| control.merge(&region.name, std::slice::from_ref(&frozen), &merged));
        gathered.reached();
        built(&mapping.memory);
        drop(gathered);
        merging.join().expect("the merge ends")
    });
    assert_eq!(
        answer.unwrap(),
        Err(MergeFailure::Healing(RegionHealing {
            region: region.name.clone()
        }))
    );
    assert_eq!(wrong_group(&name), None);
    sees(&control, &region, &mapping, &expected, "the merge refused");
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
}

/// The layer the worker knows as the region's own is healing's meanwhile: it
/// is neither written out, nor put under another region, nor written into,
/// nor forgotten; and nothing is put away while a memory heals.
#[test]
#[ignore = "needs root and the host module loaded"]
fn the_layer_of_a_healing_region_is_neither_given_out_nor_built_on_nor_put_away() {
    test_hooks();
    const REGION: u64 = 16;
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let storage = Storage::open().unwrap();
    let file = File::made("heal-holds", 4 * MIB);
    let (region, mapping) = mapped(&control, REGION, &[], &format!("heal-holds-{run}"));
    mapping.write(1, 0x73);
    let held = || LayerHealing {
        layer: region.chain.own.clone(),
    };
    built(&mapping.memory);
    let path = crate::common::try_directory().join(format!("virtax-heal-holds-{run}"));
    assert_eq!(
        control
            .export(&region.chain.own, &HostFile::from(path.clone()))
            .unwrap(),
        Err(ExportFailure::Healing(held()))
    );
    assert!(!path.exists(), "no file is made for it");
    assert_eq!(
        storage.outgoing(&region.chain.own).unwrap().err(),
        Some(OutgoingFailure::Healing(held()))
    );
    assert_eq!(
        control
            .create(
                Bytes(REGION * PAGE),
                std::slice::from_ref(&region.chain.own),
                &own()
            )
            .unwrap(),
        Err(CreateFailure::Healing(held()))
    );
    assert_eq!(
        control
            .write(&region.name, Bytes(0), &[0; PAGE as usize])
            .unwrap(),
        Err(WriteFailure::Healing(RegionHealing {
            region: region.name.clone()
        }))
    );
    assert_eq!(
        control.forget(&region.chain.own).unwrap(),
        Err(ForgetFailure::LayerInUse(LayerInUse {
            layer: region.chain.own.clone()
        }))
    );
    for (into, keep) in [
        (Some(file.host()), Some(Bytes(ROOMY_KEEP))),
        (Some(file.host()), None),
        (None, Some(Bytes(ROOMY_KEEP))),
    ] {
        assert_eq!(
            control.put_away(into.as_ref(), keep).unwrap(),
            Err(PutAwayFailure::Healing),
            "putting away into {into:?} beyond {keep:?}"
        );
    }
    control
        .put_away(None, None)
        .unwrap()
        .expect("putting away is turned off, as it is already");
    healed(mapping.memory.heal_off());
    drop(put_away(&control, &file, ROOMY_KEEP));
    removed(&control, vec![(region, mapping)]);
}

/// Pages the machine gives back stay while it heals: under them lie the bytes
/// of the safe layers, not zeros. Once healing is off they are given back.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_release_gives_nothing_back_while_healing() {
    test_hooks();
    const REGION: u64 = 64;
    let control = crate::common::open().unwrap();
    let name = format!("heal-release-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in 0..REGION {
        mapping.write(index, 0x74);
    }
    built(&mapping.memory);
    mapping.write(3, 0x75);
    let expected = bytes_of(&control, &region, REGION);
    assert_eq!(mapping.memory.release(0, REGION).unwrap(), 0);
    sees(&control, &region, &mapping, &expected, "after the release");
    assert_eq!(wrong_group(&name), None);
    healed(mapping.memory.heal_off());
    assert_eq!(mapping.memory.release(0, REGION).unwrap(), REGION);
    let zeros = vec![0; expected.len()];
    sees(&control, &region, &mapping, &zeros, "given back");
    removed(&control, vec![(region, mapping)]);
}

/// A worker that starts again knows each region's own layer from the module's
/// listing: that is the layer it had before the region healed, with that
/// layer's pages, whatever is written meanwhile.
#[test]
#[ignore = "needs root and the host module loaded"]
fn the_regions_listing_names_the_layer_the_worker_knew_as_own_while_healing() {
    test_hooks();
    const REGION: u64 = 64;
    let control = crate::common::open().unwrap();
    let name = format!("heal-listed-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in 0..5 {
        mapping.write(index, 0x76);
    }
    let before = told(&control, &region);
    assert_eq!((&before.own, before.held.0), (&region.chain.own, 5 * PAGE));
    healed(mapping.memory.heal_on(None));
    for index in 0..20 {
        mapping.write(index, 0x77);
    }
    assert_eq!(told(&control, &region), before, "its parity not built");
    healed(mapping.memory.heal_build());
    assert_eq!(told(&control, &region), before, "its parity built");
    healed(mapping.memory.heal_off());
    let after = told(&control, &region);
    assert_eq!((&after.own, after.held.0), (&before.own, 20 * PAGE));
    removed(&control, vec![(region, mapping)]);
}

/// A write to a page not mapped, one to a page mapped to be read, and a read
/// come while healing is turned off, once the region's pages are moved: each
/// waits, and is answered from the chain the worker knew, where the writes
/// then are.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_write_while_healing_is_turned_off_waits_and_is_not_lost() {
    test_hooks();
    const REGION: u64 = 512;
    const NOT_MAPPED: u64 = 1;
    const READ_BEFORE: u64 = 70;
    const READ_MEANWHILE: u64 = 140;
    const WRITTEN_BEFORE: u64 = 210;
    let control = crate::common::open().unwrap();
    let storage = Storage::open().unwrap();
    let name = format!("heal-settle-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in 0..REGION {
        mapping.write(index, 0x78);
    }
    built(&mapping.memory);
    // The freeze under healing left every page mapped: taken out of this
    // mapping, the first is not mapped when it is written.
    let fresh = mapped_again(&mapping);
    let address = Address(fresh.0);
    assert_eq!(address.read(READ_BEFORE), mapping.page(READ_BEFORE)[0]);
    address.write(WRITTEN_BEFORE, 0x79);
    let held = Hold::next("hold_heal_off");
    let healing = &mapping.memory;
    std::thread::scope(|scope| {
        let turning = scope.spawn(|| healing.heal_off());
        held.reached();
        let address = &address;
        let waiting = [
            scope.spawn(move || address.write(NOT_MAPPED, 0x7a)),
            scope.spawn(move || address.write(READ_BEFORE, 0x7b)),
            scope.spawn(move || {
                let _ = address.read(READ_MEANWHILE);
            }),
        ];
        // Mapped writable, it needs no fault: the page it writes is the one moved.
        address.write(WRITTEN_BEFORE, 0x7c);
        std::thread::sleep(Duration::from_millis(200));
        let answered: Vec<_> = waiting.iter().map(|thread| thread.is_finished()).collect();
        drop(held);
        for thread in waiting {
            thread.join().expect("the access ends");
        }
        healed(turning.join().expect("healing is turned off"));
        assert_eq!(answered, [false; 3], "each access waited");
    });
    for (index, byte) in [
        (NOT_MAPPED, 0x7a),
        (READ_BEFORE, 0x7b),
        (READ_MEANWHILE, 0x78),
        (WRITTEN_BEFORE, 0x7c),
    ] {
        assert_eq!(mapping.page(index)[100], byte, "page {index}");
    }
    unmap(fresh, &mapping);
    let region = freeze(&control, &region);
    let frozen = frozen_layer(&region);
    let kept = crate::common::read_out(&storage, &frozen);
    assert_eq!(kept.len() as u64, REGION);
    assert_eq!(kept[NOT_MAPPED as usize].1[100], 0x7a);
    assert_eq!(kept[READ_BEFORE as usize].1[100], 0x7b);
    assert_eq!(kept[WRITTEN_BEFORE as usize].1[100], 0x7c);
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
}

/// Tells threads to end once dropped.
struct Ending<'a>(&'a AtomicBool);

impl Drop for Ending<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Threads write on, each its own pages, while healing is turned on, built
/// and turned off again and again: every write is there when it is read next,
/// and at the end.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_machine_that_writes_on_while_healing_comes_and_goes_loses_no_write() {
    test_hooks();
    const REGION: u64 = 1024;
    const WRITERS: u64 = 3;
    const ROUNDS: u32 = 40;
    let control = crate::common::open().unwrap();
    let name = format!("heal-on-and-off-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    let many = layers(&control);
    let address = mapping.address();
    let ended = AtomicBool::new(false);
    let written: Vec<Vec<u8>> = std::thread::scope(|scope| {
        let (address, ended) = (&address, &ended);
        let writers: Vec<_> = (0..WRITERS)
            .map(|writer| {
                scope.spawn(move || {
                    let own: Vec<u64> = (writer..REGION).step_by(WRITERS as usize).collect();
                    let mut last = vec![0_u8; own.len()];
                    let mut lost = Vec::new();
                    while !ended.load(Ordering::Relaxed) {
                        for (index, last) in own.iter().zip(&mut last) {
                            // SAFETY: a byte of the live, writable mapping, which only this thread touches.
                            let byte = unsafe { address.0.add((index * PAGE) as usize + 100) };
                            // SAFETY: as above.
                            let found = unsafe { byte.read_volatile() };
                            if found != *last {
                                lost.push((*index, *last, found));
                            }
                            *last = last.wrapping_add(1);
                            address.write(*index, *last);
                        }
                    }
                    assert_eq!(lost, vec![], "page, byte written, byte found");
                    last
                })
            })
            .collect();
        // Ended however the rounds go, so that a failure of one ends the test.
        let ending = Ending(ended);
        for _ in 0..ROUNDS {
            built(&mapping.memory);
            assert_eq!(wrong_group(&name), None);
            healed(mapping.memory.heal_off());
        }
        drop(ending);
        writers
            .into_iter()
            .map(|writer| writer.join().expect("no write is lost"))
            .collect()
    });
    assert!(written[0][0] > 0 || written[0].iter().any(|&byte| byte > 0));
    for index in 0..REGION {
        let expected = written[(index % WRITERS) as usize][(index / WRITERS) as usize];
        assert_eq!(mapping.page(index)[100], expected, "page {index}");
    }
    assert_eq!(layers(&control), many);
    removed(&control, vec![(region, mapping)]);
}

/// Every region of the memory heals, each with its own parity; turned off,
/// each has its own layer again.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_memory_of_two_regions_heals_in_both() {
    test_hooks();
    const REGION: u64 = 40;
    let control = crate::common::open().unwrap();
    let name = format!("heal-two-{}", std::process::id());
    let regions: Vec<Region> = (0..2)
        .map(|at| {
            let region = control
                .create(Bytes(REGION * PAGE), &[], &own())
                .unwrap()
                .unwrap();
            control
                .map(&region.name, &memory(&name), Bytes(at * REGION * PAGE))
                .unwrap()
                .unwrap();
            region
        })
        .collect();
    let mapping = Mapping::of(Memory::take(&memory(&name)).unwrap().unwrap());
    for index in 0..2 * REGION {
        mapping.write(index, index as u8 | 1);
    }
    built(&mapping.memory);
    let counts = mapping.memory.heal_counts().unwrap();
    assert_eq!((counts.state, counts.heal_layers), (HealState::Built, 2));
    assert_eq!(counts.parity_pages, 2 * REGION / 8);
    assert_eq!(wrong_group(&name), None);
    for index in [1, REGION + 1] {
        mapping.write(index, 0x7d);
    }
    assert_eq!(healed(mapping.memory.heal_off()).pages, 2);
    for region in &regions {
        assert_eq!(told(&control, region).own, region.chain.own);
        assert_eq!(read_out_of(&control, region, 1).unwrap()[100], 0x7d);
        assert_eq!(told(&control, region).held.0, REGION * PAGE);
    }
    drop(mapping);
    for region in &regions {
        control.remove(&region.name).unwrap().unwrap();
    }
}

/// What a memory tells of its healing where it does not heal.
fn is_off(control: &Opened, region: &Region, mapping: &Mapping, before: &Listed) {
    let counts = mapping
        .memory
        .heal_counts()
        .expect("the test machine can do this");
    assert_eq!(counts.state, HealState::Off);
    assert_eq!((counts.parity_pages, counts.heal_layers), (0, 0));
    assert_eq!(&told(control, region), before);
}

/// Healing needs a read of a lost page to end in an error: where it would
/// take the server down, turning healing on is refused by that name and
/// leaves the region as it was.
#[test]
#[ignore = "needs root and the host module loaded"]
fn healing_is_refused_where_a_bad_read_cannot_be_survived() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-cannot-{}", std::process::id());
    let (region, mapping) = mapped(&control, 16, &[], &name);
    mapping.write(1, 0x7e);
    let (before, many) = (told(&control, &region), layers(&control));
    let without = Set::on("heal_no_erms");
    assert_eq!(
        mapping.memory.heal_on(None).unwrap(),
        Err(HealFailure::CannotSurviveBadRead)
    );
    drop(without);
    is_off(&control, &region, &mapping, &before);
    assert_eq!(layers(&control), many);
    let region = freeze(&control, &region);
    let frozen = frozen_layer(&region);
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
}

/// A memory taken open may have pages laid into it from outside, and one a
/// write still lays into has them laid: healing is refused in both.
#[test]
#[ignore = "needs root and the host module loaded"]
fn healing_is_refused_while_pages_may_be_laid_into_the_memory() {
    test_hooks();
    const REGION: u64 = 16;
    let control = crate::common::open().unwrap();
    let name = memory(&format!("heal-laying-{}", std::process::id()));
    let region = control
        .create(Bytes(REGION * PAGE), &[], &own())
        .unwrap()
        .unwrap();
    control.map(&region.name, &name, Bytes(0)).unwrap().unwrap();
    let open = Memory::take_open(&name).unwrap().unwrap();
    assert_eq!(open.heal_on(None).unwrap(), Err(HealFailure::NotWhole));
    let writing = Hold::next("hold_write");
    let sealed = std::thread::scope(|scope| {
        let laid = scope.spawn(|| control.write(&region.name, Bytes(0), &[0x7f; PAGE as usize]));
        writing.reached();
        // Another file's take, sealed from the start: the write goes on.
        let sealed = Memory::take(&name).unwrap().unwrap();
        assert_eq!(sealed.heal_on(None).unwrap(), Err(HealFailure::Laying));
        drop(writing);
        laid.join().expect("the write ends").unwrap().unwrap();
        sealed
    });
    built(&sealed);
    healed(sealed.heal_off());
    drop((open, sealed));
    control.remove(&region.name).unwrap().unwrap();
}

/// Healing keeps every page it knows in memory, and is refused while pages
/// are put away or may be.
#[test]
#[ignore = "needs root and the host module loaded"]
fn healing_is_refused_while_memory_is_put_away() {
    test_hooks();
    const REGION: u64 = 16;
    let control = crate::common::open().unwrap();
    let file = File::made("heal-away", 4 * MIB);
    let name = format!("heal-away-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in 0..REGION {
        mapping.write(index, 0x81);
    }
    let away = put_away(&control, &file, ROOMY_KEEP);
    put_away_now(&control, &file, REGION);
    let refused = Err(HealFailure::PutAwayInUse);
    assert_eq!(mapping.memory.heal_on(None).unwrap(), refused);
    // No more is put away, but what is stays until it is touched.
    control.put_away(Some(&file.host()), None).unwrap().unwrap();
    assert_eq!(mapping.memory.heal_on(None).unwrap(), refused);
    for index in 0..REGION {
        assert_eq!(mapping.page(index)[100], 0x81);
    }
    drop(away);
    built(&mapping.memory);
    removed(&control, vec![(region, mapping)]);
}

/// Healing needs layers of its own on top: a region that has fewer than three
/// to spare is refused, and is as it was.
#[test]
#[ignore = "needs root and the host module loaded"]
fn healing_is_refused_on_a_region_without_room_for_three_layers_more() {
    test_hooks();
    const MOST: usize = 62;
    let control = crate::common::open().unwrap();
    let name = format!("heal-deep-{}", std::process::id());
    let (mut region, mapping) = mapped(&control, 16, &[], &name);
    let mut frozen = Vec::new();
    while region.chain.under.len() + 1 < MOST {
        region = freeze(&control, &region);
        frozen.push(frozen_layer(&region));
    }
    let before = told(&control, &region);
    assert_eq!(
        mapping.memory.heal_on(None).unwrap(),
        Err(HealFailure::TooDeep)
    );
    is_off(&control, &region, &mapping, &before);
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, &frozen);
}

/// The descriptor given to be signalled must be an eventfd: another fails the
/// call, and nothing heals.
#[test]
#[ignore = "needs root and the host module loaded"]
fn healing_with_a_descriptor_that_is_no_eventfd_is_not_turned_on() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-wake-{}", std::process::id());
    let (region, mapping) = mapped(&control, 16, &[], &name);
    let before = told(&control, &region);
    let none = std::fs::File::open("/dev/null").unwrap();
    let answer = mapping.memory.heal_on(Some(none.as_fd()));
    assert_eq!(answer.unwrap_err().raw_os_error(), Some(libc::EINVAL));
    is_off(&control, &region, &mapping, &before);
    removed(&control, vec![(region, mapping)]);
}

/// Each allocation healing makes, in turning on and in building the parity of
/// a memory of two regions, fails in its turn: the call fails with ENOMEM,
/// and the memory is as it was before healing was turned on.
#[test]
#[ignore = "needs root and the host module loaded"]
fn healing_that_runs_out_of_memory_at_any_point_undoes_itself() {
    test_hooks();
    const REGION: u64 = 24;
    let control = crate::common::open().unwrap();
    let base = Base::imported(&control, "heal-short", REGION);
    let name = format!("heal-short-{}", std::process::id());
    let beside = control
        .create(Bytes(REGION * PAGE), &[], &own())
        .unwrap()
        .unwrap();
    control
        .map(&beside.name, &memory(&name), Bytes(REGION * PAGE))
        .unwrap()
        .unwrap();
    let (region, mapping) = mapped(&control, REGION, std::slice::from_ref(&base.layer), &name);
    // Each its own byte, so that no group is all zeros together.
    for index in (0..2 * REGION).step_by(5) {
        mapping.write(index, index as u8 + 1);
    }
    let expected = bytes_of(&control, &region, REGION);
    let (before, many) = (told(&control, &region), layers(&control));
    let fail = |nth: u32| {
        std::fs::write(hook("fail_heal_alloc"), format!("{nth}\n")).expect("the module takes it");
    };
    let (mut in_on, mut in_build) = (0, 0);
    for nth in 1.. {
        assert!(nth < 1000, "healing makes that many allocations at most");
        fail(nth);
        let answer = match mapping.memory.heal_on(None) {
            Err(error) => {
                in_on += 1;
                Err(error)
            }
            Ok(on) => {
                on.expect("the call is not refused");
                let built = mapping.memory.heal_build();
                in_build += u32::from(built.is_err());
                built
            }
        };
        let Err(error) = answer else {
            break;
        };
        assert_eq!(error.raw_os_error(), Some(libc::ENOMEM), "allocation {nth}");
        is_off(&control, &region, &mapping, &before);
        assert_eq!(layers(&control), many, "allocation {nth}");
        assert!(
            bytes_of(&control, &region, REGION) == expected,
            "allocation {nth}"
        );
    }
    fail(0);
    println!(
        "virtax-try: {in_on} allocations failed in turning healing on, {in_build} in building"
    );
    // Of each region its healing, the chain kept, the sums and two pages, and
    // the chain, layer, marks and store its freeze makes; and a parity
    // page for each group.
    assert_eq!(in_on, 2 * 9, "each allocation of both regions: {in_on}");
    assert_eq!(in_build, 2 * 3, "each group's parity page: {in_build}");
    assert_eq!(wrong_group(&name), None, "with none failing it heals");
    healed(mapping.memory.heal_off());
    is_off(&control, &region, &mapping, &before);
    drop(mapping);
    for region in [&region, &beside] {
        control.remove(&region.name).unwrap().unwrap();
    }
    base.forgotten(&control);
}

/// A page lost once parity is built, but before healing is on, is answered as
/// with healing off: a bus error. It is counted once, the caller's eventfd is
/// signalled, and the memory says that it has stopped, and why. Turned off,
/// healing leaves the page lost.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_hit_before_healing_is_on_is_answered_as_with_healing_off() {
    test_hooks();
    const REGION: u64 = 64;
    const OWN: u64 = 9;
    const BELOW: u64 = 40;
    let control = crate::common::open().unwrap();
    let name = format!("heal-early-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in 0..REGION {
        mapping.write(index, 0x83);
    }
    // SAFETY: the call takes no pointer.
    let made = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    assert!(made >= 0, "{}", std::io::Error::last_os_error());
    // SAFETY: the descriptor was just made, and nothing else owns it.
    let mut wake = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(made) });
    healed(mapping.memory.heal_on(Some(wake.as_fd())));
    healed(mapping.memory.heal_build());
    mapping.write(OWN, 0x84);
    let mut signals = [0; 8];
    assert_eq!(
        wake.read(&mut signals).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "nothing is lost yet"
    );
    assert_eq!(
        mapping.memory.heal_now().unwrap(),
        Err(HealFailure::NotHealing)
    );
    for (found, (place, index)) in [(1, ("own", OWN)), (2, ("below", BELOW))] {
        hit(&name, place, index);
        assert_eq!(touch(&mapping, index, None), LOST);
        assert_eq!(touch(&mapping, index, Some(0x85)), LOST);
        let counts = mapping.memory.heal_counts().unwrap();
        assert_eq!(
            (counts.hits_found, counts.before_on),
            (found, found),
            "each lost page is counted once"
        );
        assert_eq!(
            (counts.last_bad_frame, counts.last_bad_index),
            (frame_hit(), index)
        );
        assert_eq!(
            (counts.state, counts.stopped, counts.stopped_for),
            (HealState::Stopped, 1, Some(HealStop::BeforeOn))
        );
        assert_eq!(wake.read(&mut signals).unwrap(), 8, "signalled");
        assert_eq!(u64::from_ne_bytes(signals), 1);
        let now = mapping.memory.heal_now().unwrap().unwrap();
        assert_eq!(
            (now.answer, u64::from(now.found)),
            (HealAnswer::Stopped, found)
        );
    }
    assert_eq!(mapping.page(OWN + 1)[100], 0x83, "the pages beside it");
    healed(mapping.memory.heal_off());
    for index in [OWN, BELOW] {
        assert_eq!(touch(&mapping, index, None), LOST);
    }
    assert_eq!(mapping.memory.heal_counts().unwrap().hits_found, 0);
    removed(&control, vec![(region, mapping)]);
}

/// A page the machine wrote since healing was turned on is lost before parity
/// is built: the parity, which is of what was there before, is built, and the
/// answer says that the memory has stopped.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_lost_while_parity_is_not_built_yet_stops_the_memory() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-unbuilt-{}", std::process::id());
    let (region, mapping) = mapped(&control, 16, &[], &name);
    mapping.write(3, 0x86);
    healed(mapping.memory.heal_on(None));
    mapping.write(3, 0x87);
    hit(&name, "own", 3);
    assert_eq!(touch(&mapping, 3, None), LOST);
    let counts = mapping.memory.heal_counts().unwrap();
    assert_eq!(
        (counts.state, counts.before_on, counts.step),
        (HealState::Building, 1, 0)
    );
    let built = mapping.memory.heal_build().unwrap().unwrap();
    assert_eq!(built.answer, HealAnswer::Stopped);
    assert_eq!(
        mapping.memory.heal_counts().unwrap().state,
        HealState::Stopped
    );
    assert_eq!(wrong_group(&name), None);
    removed(&control, vec![(region, mapping)]);
}

/// Parity is built from every safe page: one lost before it is read has
/// nothing to be rebuilt from, so the call fails as a read of it does, and
/// healing is turned off again.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_lost_before_its_parity_is_built_turns_healing_off_again() {
    test_hooks();
    const REGION: u64 = 64;
    const LOST_PAGE: u64 = 33;
    let control = crate::common::open().unwrap();
    let name = format!("heal-unread-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in 0..REGION {
        mapping.write(index, 0x88);
    }
    let (before, many) = (told(&control, &region), layers(&control));
    healed(mapping.memory.heal_on(None));
    hit(&name, "below", LOST_PAGE);
    mapping.write(2, 0x89);
    let answer = mapping.memory.heal_build();
    assert_eq!(answer.unwrap_err().raw_os_error(), Some(EHWPOISON));
    is_off(&control, &region, &mapping, &before);
    assert_eq!(layers(&control), many);
    for index in 0..REGION {
        let expected = match index {
            LOST_PAGE => LOST,
            2 => Ok(0x89),
            _ => Ok(0x88),
        };
        assert_eq!(touch(&mapping, index, None), expected, "page {index}");
    }
    removed(&control, vec![(region, mapping)]);
}

/// Healing is refused, by its own name, on a host whose processor cannot
/// read a lost page and go on. On one that can, a memory that is not healing
/// answers so to every healing call but the one that turns it on, and counts
/// nothing; one that heals is not turned on again, nor built twice, and
/// answers a call for a step that there is none yet.
#[test]
#[ignore = "needs root and the host module loaded"]
fn healing_is_refused_on_a_kernel_or_processor_that_cannot_mark_or_survive_a_bad_page() {
    test_hooks();
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let (region, mapping) = mapped(&control, 16, &[], &format!("heal-refused-{run}"));
    let healing = &mapping.memory;
    let before = told(&control, &region);
    let without = Set::on("heal_no_erms");
    assert_eq!(
        healing.heal_on(None).unwrap(),
        Err(HealFailure::CannotSurviveBadRead)
    );
    drop(without);
    let refuses = |when: &str, calls: &[(&str, std::io::Result<Result<Healed, HealFailure>>)]| {
        for (call, answered) in calls {
            assert_eq!(
                answered.as_ref().unwrap(),
                &Err(HealFailure::NotHealing),
                "{call}, {when}"
            );
        }
    };
    let steps = || {
        [
            ("step", healing.heal_step()),
            ("safe", healing.heal_safe(1)),
            ("back", healing.heal_back(0)),
            ("now", healing.heal_now()),
            ("patrol", healing.heal_patrol(0, 16)),
        ]
    };
    refuses("not healing", &steps());
    refuses(
        "not healing",
        &[("build", healing.heal_build()), ("off", healing.heal_off())],
    );
    is_off(&control, &region, &mapping, &before);
    healed(healing.heal_on(None));
    assert_eq!(healing.heal_counts().unwrap().state, HealState::Building);
    assert_eq!(healing.heal_on(None).unwrap(), Err(HealFailure::Healing));
    refuses("its parity not built", &steps());
    healed(healing.heal_build());
    refuses(
        "its parity built",
        &[("safe", healing.heal_safe(1)), ("now", healing.heal_now())],
    );
    refuses("built already", &[("build", healing.heal_build())]);
    healed(healing.heal_off());
    refuses("turned off", &[("off", healing.heal_off())]);
    is_off(&control, &region, &mapping, &before);
    removed(&control, vec![(region, mapping)]);
}
