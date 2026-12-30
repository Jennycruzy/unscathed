//! Whether a volume's rings may be taken from: always, for a volume whose
//! writes go straight to its disk. For one whose writes are kept pending
//! (see `pending`), only while what is kept has room, and not while its rings
//! stand still for a step to be cut or given up.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use vmm_sys_util::eventfd::{EFD_NONBLOCK, EventFd};

/// The most bytes a volume keeps pending before its rings are left alone,
/// each entry counted with [`OVERHEAD`].
pub const MOST: u64 = 256 << 20;

/// What a request, and the entry it becomes, counts for besides its bytes, so
/// that writes of a sector and zeroes, which carry none, are bounded too.
pub(super) const OVERHEAD: u64 = 256;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One volume's taking, shared by the rings of all its sessions.
pub struct Taking {
    most: u64,
    /// Whether a ring has to ask before it takes: the writes are kept, or
    /// the rings stand still. The one thing looked at while neither is so.
    asked: AtomicBool,
    now: Mutex<Now>,
    /// Told whenever a ring comes to stand still or ends.
    stood: Condvar,
}

#[derive(Default)]
struct Now {
    kept: bool,
    still: bool,
    /// The bytes of what is pending, and of the requests taken that may yet
    /// become so.
    pending: u64,
    under_way: u64,
    waits: u64,
    known: BTreeMap<u64, Known>,
    next: u64,
}

impl Now {
    fn full(&self, most: u64) -> bool {
        self.kept && self.pending + self.under_way >= most
    }
}

struct Known {
    index: usize,
    wake: Arc<EventFd>,
    /// The ring's next available index, once it stands still: every request
    /// before it is answered.
    stands_at: Option<u16>,
    /// Whether it waits for room, so that a wait is counted once.
    waits: bool,
}

/// Where a ring stands still.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stood {
    pub ring: usize,
    pub next: u16,
}

/// What a ring is to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Next {
    Take,
    /// To have everything it took answered, and say where it stands.
    Stand,
    /// To take nothing until it is woken.
    Wait,
}

impl Taking {
    pub(super) fn new(most: u64) -> Self {
        Self {
            most,
            asked: AtomicBool::new(false),
            now: Mutex::default(),
            stood: Condvar::new(),
        }
    }

    /// A ring that starts to be served, known here until it is dropped.
    pub(super) fn ring(self: &Arc<Self>, index: usize) -> std::io::Result<Ring> {
        let wake = Arc::new(EventFd::new(EFD_NONBLOCK)?);
        let mut now = locked(&self.now);
        let key = now.next;
        now.next += 1;
        now.known.insert(
            key,
            Known {
                index,
                wake: Arc::clone(&wake),
                stands_at: None,
                waits: false,
            },
        );
        Ok(Ring {
            taking: Arc::clone(self),
            key,
            wake,
        })
    }

    /// Has every ring stand still, and waits at most `within` until each one
    /// does or has ended: where each stands, or how many do not yet. They
    /// stand still from here until [`Self::go`], also when this gives up, and
    /// so does a ring that starts meanwhile.
    pub(super) fn stand(&self, within: Duration) -> Result<Vec<Stood>, usize> {
        let until = Instant::now() + within;
        let mut now = locked(&self.now);
        if !now.still {
            now.still = true;
            self.asked.store(true, Ordering::Release);
            wake(&now);
        }
        loop {
            let moving = now
                .known
                .values()
                .filter(|known| known.stands_at.is_none())
                .count();
            if moving == 0 {
                return Ok(now
                    .known
                    .values()
                    .filter_map(|known| {
                        known.stands_at.map(|next| Stood {
                            ring: known.index,
                            next,
                        })
                    })
                    .collect());
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(moving);
            }
            now = self
                .stood
                .wait_timeout(now, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Whether the rings stand still, by [`Self::stand`].
    pub(super) fn still(&self) -> bool {
        locked(&self.now).still
    }

    /// Lets the rings be taken from again.
    pub(super) fn go(&self) {
        let mut now = locked(&self.now);
        now.still = false;
        self.asked.store(now.kept, Ordering::Release);
        for known in now.known.values_mut() {
            known.stands_at = None;
        }
        wake(&now);
    }

    /// Says whether the volume's writes are kept pending, while its rings
    /// stand still.
    pub(super) fn keep(&self, kept: bool) {
        let mut now = locked(&self.now);
        now.kept = kept;
        self.asked.store(now.still || kept, Ordering::Release);
    }

    /// Counts `added` bytes more and `gone` bytes fewer as pending.
    pub(super) fn count(&self, added: u64, gone: u64) {
        let mut now = locked(&self.now);
        let full = now.full(self.most);
        now.pending = (now.pending + added).saturating_sub(gone);
        if full && !now.full(self.most) {
            wake(&now);
        }
    }

    /// How many times a ring that had a request to give was left alone for
    /// want of room.
    pub fn waits(&self) -> u64 {
        locked(&self.now).waits
    }
}

fn wake(now: &Now) {
    for known in now.known.values() {
        if let Err(error) = known.wake.write(1) {
            tracing::error!(queue = known.index, %error, "cannot wake a queue");
        }
    }
}

/// A ring being served, as its volume's [`Taking`] knows it. Dropped once
/// everything it took is answered or given up.
pub(super) struct Ring {
    taking: Arc<Taking>,
    key: u64,
    wake: Arc<EventFd>,
}

impl Ring {
    /// Written whenever what the ring may do has changed.
    pub(super) fn wake(&self) -> &EventFd {
        &self.wake
    }

    /// Whether the ring has to ask before it takes.
    pub(super) fn asks(&self) -> bool {
        self.taking.asked.load(Ordering::Acquire)
    }

    /// What the ring is to do next; `waiting` says that it may have a request
    /// to take.
    pub(super) fn next(&self, waiting: bool) -> Next {
        if !self.asks() {
            return Next::Take;
        }
        let mut now = locked(&self.taking.now);
        let full = now.full(self.taking.most);
        let still = now.still;
        let Some(known) = now.known.get_mut(&self.key) else {
            return Next::Wait;
        };
        if still {
            return match known.stands_at {
                Some(_) => Next::Wait,
                None => Next::Stand,
            };
        }
        if !full {
            known.waits = false;
            return Next::Take;
        }
        if waiting && !known.waits {
            known.waits = true;
            now.waits += 1;
        }
        Next::Wait
    }

    /// Whether the ring may take one more request now.
    pub(super) fn may_take(&self) -> bool {
        let now = locked(&self.taking.now);
        !now.still && !now.full(self.taking.most)
    }

    /// Counts a request of `bytes` the ring has taken, until what this
    /// answers is dropped: none while the volume's writes are not kept.
    pub(super) fn took(&self, bytes: u64) -> Option<Room> {
        let mut now = locked(&self.taking.now);
        if !now.kept {
            return None;
        }
        let bytes = bytes + OVERHEAD;
        now.under_way += bytes;
        Some(Room {
            taking: Arc::clone(&self.taking),
            bytes,
        })
    }

    /// Says that every request before `next` is answered and no other was
    /// taken.
    pub(super) fn stands_at(&self, next: u16) {
        if let Some(known) = locked(&self.taking.now).known.get_mut(&self.key) {
            known.stands_at = Some(next);
        }
        self.taking.stood.notify_all();
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        locked(&self.taking.now).known.remove(&self.key);
        self.taking.stood.notify_all();
    }
}

/// The room a request taken has among what is pending, held until it has
/// become an entry, or turned out not to change the disk. A write is counted
/// twice for the moment between, never not at all.
pub(super) struct Room {
    taking: Arc<Taking>,
    bytes: u64,
}

impl Drop for Room {
    fn drop(&mut self) {
        let mut now = locked(&self.taking.now);
        let full = now.full(self.taking.most);
        now.under_way = now.under_way.saturating_sub(self.bytes);
        if full && !now.full(self.taking.most) {
            wake(&now);
        }
    }
}
