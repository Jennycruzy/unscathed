use std::sync::Mutex;

use super::*;

/// A prefix that leaves one hex digit: nets' first names collide often.
const NARROW: &str = "virtax-tapsxyz";

fn nothing_there(_: &str) -> bool {
    false
}

/// Two nets of two machines whose first names are the same under `prefix`.
fn colliding(prefix: &str) -> ((String, String), (String, String)) {
    let mut seen = BTreeMap::new();
    for at in 0.. {
        let machine = format!("mch-{at}");
        let first = first(prefix, &machine, "eth0");
        if let Some(other) = seen.insert(first, machine.clone()) {
            return ((other, "eth0".into()), (machine, "eth0".into()));
        }
    }
    unreachable!()
}

#[test]
fn two_nets_whose_first_names_are_the_same_each_have_a_device_of_their_own() {
    let mut table = Table::new(nothing_there);
    let ((one, its), (other, theirs)) = colliding(NARROW);
    assert_eq!(first(NARROW, &one, &its), first(NARROW, &other, &theirs));
    let first_name = table.allot(NARROW, &one, &its, false).expect("allotted");
    let second = table
        .allot(NARROW, &other, &theirs, false)
        .expect("allotted");
    assert_eq!(
        first_name,
        first(NARROW, &one, &its),
        "the first keeps the name builds before gave it"
    );
    assert_ne!(first_name, second, "the second has a device of its own");
    assert!(second.len() <= DEVICE_NAME && second.starts_with(NARROW));
    assert_eq!(table.name(NARROW, &one, &its), first_name);
    assert_eq!(table.name(NARROW, &other, &theirs), second);
    assert_eq!(
        table
            .allot(NARROW, &other, &theirs, false)
            .expect("allotted"),
        second,
        "a net keeps its name"
    );
}

#[test]
fn every_net_of_many_on_one_worker_has_a_name_no_other_has() {
    let mut table = Table::new(nothing_there);
    let mut names = std::collections::BTreeSet::new();
    for at in 0..200 {
        let name = table
            .allot("virtax-x", &format!("mch-{at}"), "eth0", false)
            .expect("allotted");
        assert!(names.insert(name), "net {at} has a name another has");
    }
    // Under a prefix of one hex digit only 16 names are: as many nets as
    // that have one each.
    let mut narrow = std::collections::BTreeSet::new();
    for at in 0..16 {
        let name = table
            .allot(NARROW, &format!("mch-{at}"), "eth0", false)
            .expect("allotted");
        assert!(narrow.insert(name), "net {at} has a name another has");
    }
}

static ON_THE_HOST: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn on_this_host(name: &str) -> bool {
    ON_THE_HOST
        .lock()
        .unwrap()
        .iter()
        .any(|there| there == name)
}

#[test]
fn a_device_on_the_host_no_net_was_given_is_never_taken_but_by_the_net_a_build_before_made_it_for()
{
    let mut table = Table::new(on_this_host);
    let ((one, its), (other, theirs)) = colliding("virtax-there-");
    let made_before = first("virtax-there-", &one, &its);
    ON_THE_HOST.lock().unwrap().push(made_before.clone());
    assert_ne!(
        table.name("virtax-there-", &other, &theirs),
        made_before,
        "another net is never named for it"
    );
    let theirs_now = table
        .allot("virtax-there-", &other, &theirs, false)
        .expect("allotted");
    assert_ne!(theirs_now, made_before, "nor given it");
    assert_eq!(
        table
            .allot("virtax-there-", &one, &its, true)
            .expect("allotted"),
        made_before,
        "the net it was made for takes it, as its record lists it"
    );
}

#[test]
fn the_names_allotted_are_kept_across_the_worker_s_restart() {
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("taps.json");
    let ((one, its), (other, theirs)) = colliding(NARROW);
    let (first_name, second) = {
        let mut table = Table::new(nothing_there);
        table.keep_at(&path).expect("kept");
        // The second allotted first: after the restart it keeps the first
        // name, and the one it collides with does not take it.
        let second = table
            .allot(NARROW, &other, &theirs, false)
            .expect("allotted");
        let first_name = table.allot(NARROW, &one, &its, false).expect("allotted");
        (first_name, second)
    };
    let mut again = Table::new(nothing_there);
    again.keep_at(&path).expect("kept");
    assert_eq!(again.name(NARROW, &other, &theirs), second);
    assert_eq!(again.name(NARROW, &one, &its), first_name);
    assert_eq!(
        again.allot(NARROW, &one, &its, true).expect("allotted"),
        first_name,
        "a net's name is the one kept, even adopted"
    );
    again.release(&second).expect("released");
    let mut after = Table::new(nothing_there);
    after.keep_at(&path).expect("kept");
    assert_eq!(after.name(NARROW, &one, &its), first_name);
    assert!(
        after.names.values().all(|name| *name != second),
        "a name let go is let go for good"
    );
}

/// The packets written into the tap `name` as its machine's vmm does: one
/// broadcast frame, after the virtio-net header the tap's queues take.
fn frame_into(name: &str) {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    let mut tun = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/net/tun")
        .expect("/dev/net/tun");
    let mut request = [0u8; 40];
    request[..name.len()].copy_from_slice(name.as_bytes());
    let flags =
        (libc::IFF_TAP | libc::IFF_NO_PI | libc::IFF_MULTI_QUEUE | libc::IFF_VNET_HDR) as u16;
    request[16..18].copy_from_slice(&flags.to_ne_bytes());
    // SAFETY: TUNSETIFF reads an ifreq of 40 bytes, which `request` is.
    let set = unsafe { libc::ioctl(tun.as_raw_fd(), libc::TUNSETIFF, request.as_mut_ptr()) };
    assert_eq!(
        set,
        0,
        "a queue of {name}: {}",
        std::io::Error::last_os_error()
    );
    let mut frame = vec![0u8; 10];
    frame.extend_from_slice(&[0xff; 6]);
    frame.extend_from_slice(&[0x02, 0, 0, 0, 0, 1]);
    frame.extend_from_slice(&[0x88, 0xb5]);
    frame.resize(10 + 60, 0x5a);
    tun.write_all(&frame).expect("a frame written");
}

fn counted(name: &str) -> u64 {
    std::fs::read_to_string(format!("/sys/class/net/{name}/statistics/rx_packets"))
        .expect("the tap's counter")
        .trim()
        .parse()
        .expect("a number")
}

fn index_of(name: &str) -> Option<u32> {
    std::fs::read_to_string(format!("/sys/class/net/{name}/ifindex"))
        .ok()
        .and_then(|index| index.trim().parse().ok())
}

/// Two nets on one worker whose names builds before gave them are the same
/// (the worker's prefix leaves 28 bits of a hash) each get a device of
/// their own, each passing its own packets, and the first's device is
/// never taken away to make the second's.
#[test]
#[ignore = "makes taps: needs root (CAP_NET_ADMIN); runs in a network namespace of its own"]
fn two_nets_whose_names_collided_before_each_get_a_device_of_their_own_that_passes_packets() {
    let ((one, its), (other, theirs)) = colliding("virtax-x");
    assert_eq!(
        first("virtax-x", &one, &its),
        first("virtax-x", &other, &theirs),
        "builds before gave both nets one name"
    );
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                // SAFETY: unshare touches no memory; it moves only this thread, and what it starts, to a network namespace and mounts of its own.
                let unshared = unsafe { libc::unshare(libc::CLONE_NEWNET | libc::CLONE_NEWNS) };
                assert_eq!(unshared, 0, "unshare: {}", std::io::Error::last_os_error());
                // SAFETY: mount reads only the nul-terminated strings given;
                // the mounts are this thread's own, made private first, and a
                // sysfs of its own shows its namespace's devices.
                unsafe {
                    let root = c"/";
                    let private = libc::mount(
                        std::ptr::null(),
                        root.as_ptr(),
                        std::ptr::null(),
                        libc::MS_REC | libc::MS_PRIVATE,
                        std::ptr::null(),
                    );
                    assert_eq!(private, 0, "private: {}", std::io::Error::last_os_error());
                    let sysfs = libc::mount(
                        c"sysfs".as_ptr(),
                        c"/sys".as_ptr(),
                        c"sysfs".as_ptr(),
                        0,
                        std::ptr::null(),
                    );
                    assert_eq!(sysfs, 0, "sysfs: {}", std::io::Error::last_os_error());
                }
                let first_tap = table()
                    .allot("virtax-x", &one, &its, false)
                    .expect("allotted");
                crate::vmm::make_tap(&first_tap).expect("the first machine's tap");
                let first_index = index_of(&first_tap).expect("the first tap is there");
                let second_tap = table()
                    .allot("virtax-x", &other, &theirs, false)
                    .expect("allotted");
                assert_ne!(
                    first_tap, second_tap,
                    "the second net has a name of its own"
                );
                crate::vmm::make_tap(&second_tap).expect("the second machine's tap");
                assert_eq!(
                    index_of(&first_tap),
                    Some(first_index),
                    "the first machine's tap is never taken away"
                );
                let second_index = index_of(&second_tap).expect("the second tap is there");
                assert_ne!(first_index, second_index, "two devices");
                let (first_before, second_before) = (counted(&first_tap), counted(&second_tap));
                frame_into(&first_tap);
                assert_eq!(
                    counted(&first_tap),
                    first_before + 1,
                    "the first passes its packet"
                );
                assert_eq!(counted(&second_tap), second_before, "and only the first");
                frame_into(&second_tap);
                assert_eq!(
                    counted(&second_tap),
                    second_before + 1,
                    "the second passes its packet"
                );
                assert_eq!(counted(&first_tap), first_before + 1, "and only the second");
                crate::vmm::make_tap(&first_tap).expect("the first set up again");
                assert_eq!(
                    index_of(&first_tap),
                    Some(first_index),
                    "a tap set up again is the same device"
                );
                for name in [&first_tap, &second_tap] {
                    table().release(name).expect("released");
                }
            })
            .join()
            .expect("the test's thread");
    });
}
