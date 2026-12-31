use std::os::unix::process::ExitStatusExt;

use super::*;

/// Set, this program comes upon the bus error it names.
const MEETS: &str = "VIRTAX_TRY_BUS_ERROR";

/// A page of a file that has none: touched, it is a bus error, and not one of
/// lost memory.
fn past_a_file() -> *const u8 {
    let file = tempfile::tempfile().expect("a file");
    // SAFETY: a new mapping, of a file it keeps open.
    let page = unsafe {
        libc::mmap(
            null_mut(),
            PAGE,
            libc::PROT_READ,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    assert_ne!(page, libc::MAP_FAILED);
    page.cast()
}

/// A watch over `file`, which outlives it.
fn watching(file: &std::fs::File) -> std::io::Result<Watch> {
    let wake = EventFd::new(0).expect("an event");
    Watch::of(file.as_raw_fd(), None, std::iter::empty(), wake)
}

#[test]
#[ignore = "ends this process: the tests beside it run it in one of its own"]
fn helper_meets_a_bus_error() {
    let Ok(what) = std::env::var(MEETS) else {
        return;
    };
    // Not a memory of the module's: it answers no healing call.
    let memory = std::fs::File::open("/dev/null").expect("a file");
    let watch = what
        .starts_with("watched")
        .then(|| watching(&memory).expect("a watch"));
    if what.ends_with("touches") {
        // SAFETY: the page is mapped; that its read is a bus error is what is tried.
        unsafe { past_a_file().read_volatile() };
    }
    if what.ends_with("sent") {
        for sent in 1..=9 {
            println!("sent-{sent}");
            // SAFETY: raise takes a number.
            unsafe { libc::raise(libc::SIGBUS) };
        }
    }
    drop(watch);
    println!("it goes on");
}

fn met(what: &str) -> std::process::Output {
    std::process::Command::new(std::env::current_exe().expect("this program"))
        .args([
            "--ignored",
            "--exact",
            "--nocapture",
            "vm::lost::tests::helper_meets_a_bus_error",
        ])
        .env(MEETS, what)
        .output()
        .expect("it runs")
}

#[test]
fn a_bus_error_that_is_not_of_the_healed_memory_ends_the_vmm_as_it_did_before() {
    for how in ["touches", "sent"] {
        let (before, watched) = (met(how), met(&format!("watched {how}")));
        for met in [&before, &watched] {
            assert_eq!(met.status.signal(), Some(libc::SIGBUS), "{how}: {met:?}");
        }
        // Not at the first: the standard library's own handler takes a signal
        // that was sent for one that comes again.
        assert_eq!(before.stdout, watched.stdout, "{how}");
    }
}

#[test]
fn a_watch_that_ends_leaves_the_bus_error_to_what_had_it() {
    let met = met("watched and nothing");
    assert!(met.status.success(), "{met:?}");
    let handler = || {
        let mut now = MaybeUninit::<libc::sigaction>::zeroed();
        // SAFETY: the kernel writes one sigaction there.
        unsafe {
            libc::sigaction(libc::SIGBUS, std::ptr::null(), now.as_mut_ptr());
            now.assume_init().sa_sigaction
        }
    };
    let before = handler();
    let null = std::fs::File::open("/dev/null").expect("a file");
    let watch = watching(&null).expect("a watch");
    assert_eq!(handler(), bus_error as *const () as usize);
    assert!(watching(&null).is_err(), "one memory at a time");
    assert!(!dealt_with(None), "what does not heal deals with nothing");
    assert!(!holds());
    drop(watch);
    assert_eq!(handler(), before);
}
