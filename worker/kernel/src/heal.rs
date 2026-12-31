use std::ffi::c_int;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, BorrowedFd, RawFd};

use crate::abi::{self, Plain};
use crate::failures::{HealFailure, unknown};
use crate::memory::Memory;

/// What a healing call that was not refused answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealAnswer {
    /// It did what it was asked.
    Done,
    /// What is not safe was lost: the machine must go back to the safe step.
    Back,
    /// A page is lost for good: the machine must stop.
    Stopped,
    /// [`Memory::heal_back`] called [`Memory::heal_safe`] off.
    CalledOff,
}

/// What a healing call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Healed {
    pub answer: HealAnswer,
    /// The step just frozen ([`Memory::heal_step`]), or the safe step
    /// ([`Memory::heal_safe`], [`Memory::heal_back`]).
    pub step: u64,
    /// How many pages were gone through.
    pub pages: u64,
    /// The page the next [`Memory::heal_patrol`] goes on from.
    pub next: u64,
    /// How many lost frames of this memory were found.
    pub found: u32,
    /// How many pages were rebuilt.
    pub rebuilt: u32,
    /// How many parity pages were made again.
    pub parity_made: u32,
    /// How many lost frames belong to no healing region.
    pub not_ours: u32,
}

/// How a memory's healing stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealState {
    Off,
    /// Its parity is being built: nothing is promised yet.
    Building,
    /// Its parity is built, and its first step is not yet safe.
    Built,
    On,
    Stopped,
}

/// Why a memory's healing stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealStop {
    /// Two pages of one group were lost at once.
    TwoOfAGroup,
    /// A page and its group's parity were lost at once.
    PageAndParity,
    /// The page of zeros every machine shares was lost.
    ZeroPage,
    /// A page was lost before healing was on.
    BeforeOn,
}

/// What healing has done to a memory since it was turned on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealCounts {
    pub state: HealState,
    /// Why it stopped; none while it has not.
    pub stopped_for: Option<HealStop>,
    /// The open step.
    pub step: u64,
    pub safe_step: u64,
    pub steps_made: u64,
    pub steps_safe: u64,
    /// Lost frames found.
    pub hits_found: u64,
    pub rebuilt: u64,
    pub parity_made: u64,
    /// Times the memory went back to its safe step.
    pub stepped_back: u64,
    pub stopped: u64,
    /// Pages found changed though no frame was marked.
    pub silent: u64,
    /// Lost frames of no healing region.
    pub not_ours: u64,
    /// Lost frames found before healing was on.
    pub before_on: u64,
    /// Pages the patrol has read.
    pub patrolled: u64,
    /// Lost frames kept out of use, for every memory of the module.
    pub retired_frames: u64,
    pub parity_pages: u64,
    pub heal_layers: u64,
    pub last_bad_frame: u64,
    pub last_bad_index: u64,
    /// How long the last walk for lost frames took, in microseconds.
    pub walk_us_last: u64,
    /// How long the longest merge of safe steps took, in microseconds.
    pub fold_us_max: u64,
    /// Merges of safe steps given up, to be made after a later step.
    pub folds_given_up: u32,
}

type Call = unsafe fn(RawFd, *mut abi::Heal) -> nix::Result<c_int>;

/// Healing: a taken memory goes on in steps, and a page of a safe step that
/// is lost is rebuilt from the others of its group. A module of an ABI
/// before 3 has none of these calls (ENOTTY).
impl Memory {
    /// Turns healing on, `wake` an eventfd the module signals when it finds
    /// something to heal. [`Memory::heal_build`] comes next.
    pub fn heal_on(&self, wake: Option<BorrowedFd<'_>>) -> io::Result<Result<Healed, HealFailure>> {
        let mut argument = abi::Heal::zeroed();
        argument.wake = wake.map_or(-1, |wake| wake.as_raw_fd());
        self.heal(abi::heal_on, *argument)
    }

    /// Builds the memory's parity, while its machine runs on.
    pub fn heal_build(&self) -> io::Result<Result<Healed, HealFailure>> {
        self.heal(abi::heal_build, *abi::Heal::zeroed())
    }

    /// Ends the open step: what was written in it is frozen, and says its
    /// number.
    pub fn heal_step(&self) -> io::Result<Result<Healed, HealFailure>> {
        self.heal(abi::heal_step, *abi::Heal::zeroed())
    }

    /// Makes the frozen step `step` safe.
    pub fn heal_safe(&self, step: u64) -> io::Result<Result<Healed, HealFailure>> {
        let mut argument = abi::Heal::zeroed();
        argument.step = step;
        self.heal(abi::heal_safe, *argument)
    }

    /// Takes the memory back to the safe step `step`: nothing may write it
    /// meanwhile.
    pub fn heal_back(&self, step: u64) -> io::Result<Result<Healed, HealFailure>> {
        let mut argument = abi::Heal::zeroed();
        argument.step = step;
        self.heal(abi::heal_back, *argument)
    }

    /// Finds the frames lost and deals with each.
    pub fn heal_now(&self) -> io::Result<Result<Healed, HealFailure>> {
        self.heal(abi::heal_now, *abi::Heal::zeroed())
    }

    /// Reads up to `pages` safe pages from page `next` on, and rebuilds those
    /// that are not as they were.
    pub fn heal_patrol(&self, next: u64, pages: u64) -> io::Result<Result<Healed, HealFailure>> {
        let mut argument = abi::Heal::zeroed();
        argument.next = next;
        argument.pages = pages;
        self.heal(abi::heal_patrol, *argument)
    }

    /// Turns healing off, leaving the memory's layers as they were before it.
    pub fn heal_off(&self) -> io::Result<Result<Healed, HealFailure>> {
        self.heal(abi::heal_off, *abi::Heal::zeroed())
    }

    /// How healing stands, and what it has done.
    pub fn heal_counts(&self) -> io::Result<HealCounts> {
        let mut counts = abi::HealCounts::zeroed();
        // SAFETY: the argument is the struct this ioctl takes, and lives through the call.
        unsafe { abi::heal_counts(self.file().as_raw_fd(), &mut *counts) }?;
        HealCounts::decode(&counts)
    }

    fn heal(&self, call: Call, mut argument: abi::Heal) -> io::Result<Result<Healed, HealFailure>> {
        // SAFETY: the argument is the struct every healing ioctl takes, and lives through the call.
        unsafe { call(self.file().as_raw_fd(), &mut argument) }?;
        Ok(Err(match argument.failure {
            abi::NONE => return Healed::decode(&argument).map(Ok),
            abi::HEALING => HealFailure::Healing,
            abi::NOT_HEALING => HealFailure::NotHealing,
            abi::CANNOT_SURVIVE_BAD_READ => HealFailure::CannotSurviveBadRead,
            abi::NOT_WHOLE => HealFailure::NotWhole,
            abi::STEP_NOT_SAFE => HealFailure::StepNotSafe,
            abi::PUT_AWAY_IN_USE => HealFailure::PutAwayInUse,
            abi::TOO_DEEP => HealFailure::TooDeep,
            abi::LAYING => HealFailure::Laying,
            other => return Err(unknown(other)),
        }))
    }
}

/// What [`heal_now_at_a_signal`] answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealedAtASignal {
    pub answer: HealAnswer,
    /// How many lost frames of the memory were found since healing was turned
    /// on, whoever came upon them.
    pub found: u64,
}

/// As [`Memory::heal_now`], of the memory whose file is `memory`, for the
/// handler of a signal: two calls of the kernel's, which allocate nothing here
/// and take no lock of this process. None if the memory does not heal, or the
/// kernel does not answer.
pub fn heal_now_at_a_signal(memory: BorrowedFd<'_>) -> Option<HealedAtASignal> {
    let mut asked = MaybeUninit::<abi::Heal>::zeroed();
    let mut counts = MaybeUninit::<abi::HealCounts>::zeroed();
    // SAFETY: both structs are Plain, valid when all zeroes, are what the two
    // ioctls take, and live through the calls.
    let (asked, counts) = unsafe {
        abi::heal_now(memory.as_raw_fd(), asked.as_mut_ptr()).ok()?;
        abi::heal_counts(memory.as_raw_fd(), counts.as_mut_ptr()).ok()?;
        (asked.assume_init(), counts.assume_init())
    };
    if asked.failure != abi::NONE {
        return None;
    }
    Some(HealedAtASignal {
        answer: HealAnswer::decode(asked.answer).ok()?,
        found: counts.hits_found,
    })
}

impl HealAnswer {
    fn decode(encoded: u32) -> io::Result<Self> {
        Ok(match encoded {
            abi::HEAL_DONE => Self::Done,
            abi::HEAL_BACK => Self::Back,
            abi::HEAL_STOPPED => Self::Stopped,
            abi::HEAL_CALLED_OFF => Self::CalledOff,
            _ => return Err(io::ErrorKind::InvalidData.into()),
        })
    }
}

impl Healed {
    fn decode(encoded: &abi::Heal) -> io::Result<Self> {
        Ok(Self {
            answer: HealAnswer::decode(encoded.answer)?,
            step: encoded.step,
            pages: encoded.pages,
            next: encoded.next,
            found: encoded.found,
            rebuilt: encoded.rebuilt,
            parity_made: encoded.parity_made,
            not_ours: encoded.not_ours,
        })
    }
}

impl HealCounts {
    fn decode(encoded: &abi::HealCounts) -> io::Result<Self> {
        Ok(Self {
            state: match encoded.state {
                abi::HEAL_OFF => HealState::Off,
                abi::HEAL_BUILDING => HealState::Building,
                abi::HEAL_BUILT => HealState::Built,
                abi::HEAL_ON => HealState::On,
                abi::HEAL_HAS_STOPPED => HealState::Stopped,
                _ => return Err(io::ErrorKind::InvalidData.into()),
            },
            stopped_for: match encoded.stop_reason {
                0 => None,
                1 => Some(HealStop::TwoOfAGroup),
                2 => Some(HealStop::PageAndParity),
                3 => Some(HealStop::ZeroPage),
                4 => Some(HealStop::BeforeOn),
                _ => return Err(io::ErrorKind::InvalidData.into()),
            },
            step: encoded.step,
            safe_step: encoded.safe_step,
            steps_made: encoded.steps_made,
            steps_safe: encoded.steps_safe,
            hits_found: encoded.hits_found,
            rebuilt: encoded.rebuilt,
            parity_made: encoded.parity_made,
            stepped_back: encoded.stepped_back,
            stopped: encoded.stopped,
            silent: encoded.silent,
            not_ours: encoded.not_ours,
            before_on: encoded.before_on,
            patrolled: encoded.patrolled,
            retired_frames: encoded.retired_frames,
            parity_pages: encoded.parity_pages,
            heal_layers: encoded.heal_layers,
            last_bad_frame: encoded.last_bad_frame,
            last_bad_index: encoded.last_bad_index,
            walk_us_last: encoded.walk_us_last,
            fold_us_max: encoded.fold_us_max,
            folds_given_up: encoded.folds_given_up,
        })
    }
}
