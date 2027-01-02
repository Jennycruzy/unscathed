//! The bus error of a page of the machine's memory that is lost, while that
//! memory is healed (`heal/docs/steps.md`).
//!
//! The host module heals what it can as it is touched, and nobody hears of it.
//! What it cannot make again answers a touch with `SIGBUS`, in whichever thread
//! came upon it: a processor of the machine's, or one of the vmm's own that
//! reads its memory. Without a handler that ends the vmm. The one here has the
//! module heal what is lost, says that the processors are to be held
//! ([`holds`]), and returns, so that the thread goes on to where it is waited
//! for. A bus error of anything else is as if there were no handler here.
//!
//! What runs in the handler calls the kernel, reads and writes atomics and
//! this thread's own cell, and nothing more: it allocates nothing, takes no
//! lock and writes no log.

use std::cell::{Cell, UnsafeCell};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, BorrowedFd, RawFd};
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

use virtax_host_module::{HealAnswer, Memory, heal_now_at_a_signal};
use vm_memory::{GuestMemoryBackend, GuestMemoryMmap};
use vmm_sys_util::eventfd::EventFd;

const PAGE: usize = 4096;
/// The file of the memory healed, and the event of who takes the machine back:
/// -1 while none is.
static MEMORY: AtomicI32 = AtomicI32::new(-1);
static WAKE: AtomicI32 = AtomicI32::new(-1);
/// Where the memory lies in this process, each stretch from its first byte to
/// past its last. A machine has at most three (`arch::ram`, and its growth).
static STRETCHES: [(AtomicUsize, AtomicUsize); 4] =
    [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; 4];
/// Something was lost that the machine is not to run on from.
static HELD: AtomicBool = AtomicBool::new(false);
/// The machine has stopped for what was lost: none of it runs again.
static OVER: AtomicBool = AtomicBool::new(false);
static WATCHED: AtomicBool = AtomicBool::new(false);
static BEFORE: Before = Before(UnsafeCell::new(MaybeUninit::zeroed()));

/// What was done on `SIGBUS` before: written only while no handler of ours is
/// there to read it.
struct Before(UnsafeCell<MaybeUninit<libc::sigaction>>);

// SAFETY: `Watch::over` alone writes it, under WATCHED, before it installs the
// handler, and the handler only reads it.
unsafe impl Sync for Before {}

thread_local! {
    /// How many lost pages this thread knows were found.
    static KNOWN: Cell<u64> = const { Cell::new(0) };
}

/// Whether the machine's processors are to be held: what was lost cannot be
/// run on from.
pub fn holds() -> bool {
    HELD.load(Ordering::Acquire)
}

/// Nothing holds the processors, as far as is known from here on.
pub fn clear() {
    HELD.store(false, Ordering::Release);
}

/// The machine has stopped: nothing of it is healed any more.
pub fn stopped() {
    OVER.store(true, Ordering::Release);
}

/// While it lives, a bus error of the memory healed ends no one. It keeps what
/// the handler uses open.
pub struct Watch {
    _memory: Option<Arc<Memory>>,
    wake: EventFd,
}

impl Watch {
    /// Watches over `memory`, which lies in this process as `guest` for as long
    /// as what this answers lives. `wake` is written when the processors are to
    /// be held. One memory at a time.
    pub fn over(
        memory: Arc<Memory>,
        guest: &GuestMemoryMmap,
        wake: EventFd,
    ) -> std::io::Result<Self> {
        let stretches = guest.iter().map(|region| {
            let from = region.as_ptr().addr();
            (from, from + region.size())
        });
        let file = memory.file().as_raw_fd();
        Self::of(file, Some(memory), stretches, wake)
    }

    fn of(
        file: RawFd,
        memory: Option<Arc<Memory>>,
        stretches: impl Iterator<Item = (usize, usize)>,
        wake: EventFd,
    ) -> std::io::Result<Self> {
        if WATCHED.swap(true, Ordering::AcqRel) {
            return Err(std::io::Error::other(
                "this process heals the memory of another machine",
            ));
        }
        let watch = Self {
            _memory: memory,
            wake,
        };
        clear();
        OVER.store(false, Ordering::Release);
        let mut stretches = stretches.fuse();
        for (from, to) in &STRETCHES {
            let (first, end) = stretches.next().unwrap_or((0, 0));
            from.store(first, Ordering::Relaxed);
            to.store(end, Ordering::Relaxed);
        }
        WAKE.store(watch.wake.as_raw_fd(), Ordering::Relaxed);
        MEMORY.store(file, Ordering::Release);
        // SAFETY: a zeroed sigaction is valid, the handler has the signature
        // SA_SIGINFO asks for, and BEFORE has room for what was there; nothing
        // reads it before the handler is installed.
        let done = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = bus_error as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_RESTART;
            libc::sigemptyset(&raw mut action.sa_mask);
            match libc::sigaction(libc::SIGBUS, std::ptr::null(), BEFORE.0.get().cast()) {
                0 => libc::sigaction(libc::SIGBUS, &raw const action, null_mut()),
                failed => failed,
            }
        };
        match done {
            0 => Ok(watch),
            _ => Err(std::io::Error::last_os_error()),
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: BEFORE was read from the kernel by `of`.
        unsafe { as_before() };
        MEMORY.store(-1, Ordering::Release);
        WAKE.store(-1, Ordering::Relaxed);
        clear();
        WATCHED.store(false, Ordering::Release);
    }
}

/// Has `SIGBUS` do what it did before [`Watch::of`], if our handler is there
/// still.
///
/// # Safety
/// BEFORE has what was done before.
unsafe fn as_before() {
    // SAFETY: the pointers are to valid sigactions, and BEFORE is written by
    // no one while a Watch lives.
    unsafe {
        let mut now = MaybeUninit::<libc::sigaction>::zeroed();
        if libc::sigaction(libc::SIGBUS, std::ptr::null(), now.as_mut_ptr()) == 0
            && now.assume_init().sa_sigaction == bus_error as *const () as usize
        {
            libc::sigaction(libc::SIGBUS, BEFORE.0.get().cast(), null_mut());
        }
    }
}

/// `SIGBUS` while the memory is healed.
extern "C" fn bus_error(_: libc::c_int, said: *mut libc::siginfo_t, _: *mut libc::c_void) {
    // SAFETY: the kernel gives the handler a valid siginfo, errno is this
    // thread's own, and BEFORE was read before the handler was installed.
    unsafe {
        let errno = *libc::__errno_location();
        if !dealt_with(Some(&*said)) {
            // As it was before: the very signal comes again to this thread as
            // the handler returns, and meets what it would have met.
            as_before();
            libc::syscall(
                libc::SYS_rt_tgsigqueueinfo,
                libc::getpid(),
                libc::gettid(),
                libc::SIGBUS,
                said,
            );
        }
        *libc::__errno_location() = errno;
    }
}

/// Has what is lost of the memory healed, and answers whether that is why this
/// thread was stopped: a page was found lost that it did not know of yet, by it
/// or by another meanwhile, or none is left to be touched again. A thread
/// stopped twice for the same is told no, so that it never goes round for
/// ever, unless the machine is to go back, which it is held for. `said` is the signal's, none where KVM's run of a processor failed.
///
/// The machine is said to be held if it is not to run on.
pub fn dealt_with(said: Option<&libc::siginfo_t>) -> bool {
    let memory = MEMORY.load(Ordering::Acquire);
    // One a process sent, as kill does, has a code of no more than zero.
    if memory < 0 || said.is_some_and(|said| said.si_code <= 0) {
        return false;
    }
    if OVER.load(Ordering::Acquire) {
        return said.is_some_and(covered);
    }
    // SAFETY: the memory's file is open while a Watch over it lives.
    let Some(healed) = heal_now_at_a_signal(unsafe { BorrowedFd::borrow_raw(memory) }) else {
        return false;
    };
    let new = KNOWN.replace(healed.found) != healed.found;
    match healed.answer {
        HealAnswer::Done | HealAnswer::CalledOff => new,
        // Held until it has gone back, and only then does a processor touch
        // the memory again: every touch of one is answered so until then.
        HealAnswer::Back => {
            hold();
            true
        }
        HealAnswer::Stopped => {
            hold();
            said.is_some_and(covered) || new
        }
    }
}

fn hold() {
    HELD.store(true, Ordering::Release);
    let one = 1u64;
    // SAFETY: the event is open while a Watch lives, and is written from eight
    // bytes that outlive the call.
    unsafe {
        libc::write(
            WAKE.load(Ordering::Relaxed),
            (&raw const one).cast(),
            size_of_val(&one),
        )
    };
}

/// Lays a page of zeros over the lost one the signal names, if it is of the
/// memory: the machine is over, and the thread that came upon the page has to
/// reach its end, which it would not if it met the page again and again. What
/// it reads there goes nowhere: nothing of a machine that has stopped is let
/// out.
fn covered(said: &libc::siginfo_t) -> bool {
    if said.si_code != libc::BUS_MCEERR_AR {
        return false;
    }
    // SAFETY: the kernel sets the address of a signal of this code.
    let page = unsafe { said.si_addr() }.addr() / PAGE * PAGE;
    let ours = STRETCHES.iter().any(|(from, to)| {
        (from.load(Ordering::Relaxed)..to.load(Ordering::Relaxed)).contains(&page)
    });
    // SAFETY: the page is of the machine's memory, mapped for as long as a
    // Watch lives, and only what the kernel would not give is replaced.
    ours && unsafe {
        libc::mmap(
            std::ptr::with_exposed_provenance_mut(page),
            PAGE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
            -1,
            0,
        )
    } != libc::MAP_FAILED
}

#[cfg(test)]
#[path = "lost_tests.rs"]
mod tests;
