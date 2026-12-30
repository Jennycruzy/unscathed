//! A volume's writes kept in memory, in the order they came, until the
//! machine that made them is known to be sound: then they are written to its
//! disk, or, when the machine is set back, forgotten.
//!
//! What is kept is cut into steps. Every change of the disk becomes an entry
//! with the next number, and cutting step `k` says that the entries up to now
//! are of `k` or of the steps before it. [`Pending::commit`] writes the
//! entries up to a cut, lowest number first, so the disk only ever holds the
//! changes in the order the machine made them, up to one of them.
//! [`Pending::abandon`] forgets the entries after a cut.
//!
//! A read is answered with what the disk has and, over it, what is pending.
//! A flush is answered at once: what it asks for is owed at the commit, and
//! whoever keeps the writes lets nothing the machine says leave the worker
//! before that.
//!
//! The entries are in this process's memory. When it ends they are gone.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

use super::Block;
use super::mapped::{Landed, Landing};
use super::taking::{OVERHEAD, Stood, Taking};

#[cfg(test)]
#[path = "pending_tests.rs"]
mod tests;

/// How long an order waits for the volume's rings to stand still.
const STANDING: Duration = Duration::from_secs(10);

/// A disk whose changes can be kept pending. It passes everything through,
/// at the price of one load, until [`Self::keep`].
pub struct Pending<B> {
    block: Arc<B>,
    /// Set and cleared only while the rings stand still, so that no request
    /// finds it one way as it begins and the other as it ends.
    kept: AtomicBool,
    entries: Mutex<Entries>,
    taking: Arc<Taking>,
    /// The volume's writes on their way to its disk: a commit is one, so
    /// that a session that starts meanwhile waits for it.
    landing: Arc<Landing>,
    /// Held by what cuts, lets go on, or changes whether writes are kept:
    /// also while the rings come to stand still, which is what it orders.
    ordering: Mutex<()>,
    /// Held by a commit for as long as it writes, by an abandon, and by what
    /// has writes no longer kept: only ever tried, so that none waits behind
    /// another.
    committing: Mutex<()>,
}

/// What a disk whose writes may be pending answers a request it cannot serve.
#[derive(Debug, thiserror::Error)]
pub enum Unserved<E> {
    #[error("{0}")]
    Disk(E),
    #[error("{len} bytes at {at} lie outside a disk of {size}")]
    Outside { at: u64, len: u64, size: u64 },
}

/// Why an order about pending writes is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("the disk's writes are not kept pending")]
    NotKept,
    #[error("step {step} is not one cut and not committed; the last cut is {cut}")]
    NotCut { step: u64, cut: u64 },
    #[error("step {step} cannot be cut after step {cut}")]
    CutBefore { step: u64, cut: u64 },
    #[error(
        "step {begun} is on the disk, or part of it: the writes since step {after} cannot be forgotten"
    )]
    Written { after: u64, begun: u64 },
    #[error("{entries} writes are pending")]
    StillPending { entries: usize },
    #[error("{rings} of the disk's queues still have requests in flight")]
    Moving { rings: usize },
    #[error("another order about the disk's pending writes is under way")]
    UnderWay,
    #[error(
        "the pending write {entry} is not what the machine wrote: its sum is wrong, and step {step} is not written"
    )]
    Damaged { step: u64, entry: u64 },
    #[error("step {step} is not wholly written: {why}")]
    NotWritten { step: u64, why: String },
}

/// What is pending and where the steps stand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stands {
    /// The last step on the disk.
    pub committed: u64,
    /// The last step cut.
    pub cut: u64,
    pub entries: usize,
    /// The bytes of the entries, each with what it costs to keep.
    pub bytes: u64,
    /// How many times a ring was left alone for want of room.
    pub waits: u64,
}

/// One change of the disk: the bytes written at `at`, or zeroes.
struct Entry {
    at: u64,
    len: u64,
    bytes: Option<Box<[u8]>>,
    /// Of the place and the bytes, taken as they came from the machine.
    sum: u32,
}

impl Entry {
    fn new(at: u64, len: u64, bytes: Option<Box<[u8]>>) -> Self {
        let mut entry = Self {
            at,
            len,
            bytes,
            sum: 0,
        };
        entry.sum = entry.summed();
        entry
    }

    fn summed(&self) -> u32 {
        let mut head = [0; 17];
        head[..8].copy_from_slice(&self.at.to_le_bytes());
        head[8..16].copy_from_slice(&self.len.to_le_bytes());
        head[16] = u8::from(self.bytes.is_some());
        crc32c::crc32c_append(
            crc32c::crc32c(&head),
            self.bytes.as_deref().unwrap_or_default(),
        )
    }

    fn cost(&self) -> u64 {
        self.bytes.as_ref().map_or(0, |bytes| bytes.len() as u64) + OVERHEAD
    }

    fn end(&self) -> u64 {
        self.at + self.len
    }
}

/// A run of the disk whose newest change is pending.
struct Span {
    end: u64,
    number: u64,
    entry: Arc<Entry>,
}

/// Which entry each byte of the disk is read from, by where the run starts:
/// what laying the entries over the disk, lowest number first, comes to.
#[derive(Default)]
struct Spans(BTreeMap<u64, Span>);

impl Spans {
    /// Cuts the run that lies across `at`, if one does, in two there.
    fn split(&mut self, at: u64) {
        let Some((_, span)) = self.0.range_mut(..at).next_back() else {
            return;
        };
        if span.end <= at {
            return;
        }
        let after = Span {
            end: std::mem::replace(&mut span.end, at),
            number: span.number,
            entry: Arc::clone(&span.entry),
        };
        self.0.insert(at, after);
    }

    fn lay(&mut self, number: u64, entry: &Arc<Entry>) {
        self.split(entry.at);
        self.split(entry.end());
        let under: Vec<u64> = self.within(entry).map(|(at, _)| *at).collect();
        for at in under {
            self.0.remove(&at);
        }
        self.0.insert(
            entry.at,
            Span {
                end: entry.end(),
                number,
                entry: Arc::clone(entry),
            },
        );
    }

    fn within(&self, entry: &Entry) -> impl Iterator<Item = (&u64, &Span)> {
        self.0.range(entry.at..entry.end())
    }

    /// Takes away what is still read from the entry `number`.
    fn lift(&mut self, number: u64, entry: &Entry) {
        let of_it: Vec<u64> = self
            .within(entry)
            .filter(|(_, span)| span.number == number)
            .map(|(at, _)| *at)
            .collect();
        for at in of_it {
            self.0.remove(&at);
        }
    }

    /// The runs that lie in `at..end`, in order, each cut to it.
    fn over(&self, at: u64, end: u64) -> Vec<(u64, u64, Arc<Entry>)> {
        let first = self
            .0
            .range(..at)
            .next_back()
            .filter(|(_, span)| span.end > at)
            .map(|(_, span)| (at, span));
        first
            .into_iter()
            .chain(self.0.range(at..end).map(|(from, span)| (*from, span)))
            .map(|(from, span)| (from, span.end.min(end), Arc::clone(&span.entry)))
            .collect()
    }
}

struct Cut {
    step: u64,
    /// The number of the last entry of the step, and of the steps before it.
    last: u64,
}

#[derive(Default)]
struct Entries {
    /// The number of the last entry made: they are counted from one.
    last: u64,
    by_number: BTreeMap<u64, Arc<Entry>>,
    spans: Spans,
    bytes: u64,
    /// The steps cut and not committed, the earliest first.
    cuts: VecDeque<Cut>,
    cut: u64,
    committed: u64,
    /// The last step of which anything may be on the disk: past `committed`
    /// while a commit writes, and after one that failed.
    begun: u64,
    /// The first entry found not to be what was written, and its step.
    damaged: Option<(u64, u64)>,
}

impl Entries {
    /// The first entry from `from` on, up to `last`.
    fn first(&self, from: u64, last: u64) -> Option<(u64, Arc<Entry>)> {
        self.by_number
            .range(from..)
            .next()
            .filter(|(number, _)| **number <= last)
            .map(|(number, entry)| (*number, Arc::clone(entry)))
    }

    fn last_of(&self, step: u64) -> Result<u64, Refused> {
        self.cuts
            .iter()
            .find(|cut| cut.step == step)
            .map(|cut| cut.last)
            .ok_or(Refused::NotCut {
                step,
                cut: self.cut,
            })
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn only(mutex: &Mutex<()>) -> Result<MutexGuard<'_, ()>, Refused> {
    match mutex.try_lock() {
        Ok(held) => Ok(held),
        Err(TryLockError::Poisoned(held)) => Ok(held.into_inner()),
        Err(TryLockError::WouldBlock) => Err(Refused::UnderWay),
    }
}

impl<B: Block> Pending<B> {
    /// `block`, which passes everything through until its writes are kept,
    /// and whose rings are then left alone while `most` bytes are pending.
    pub fn new(block: Arc<B>, landing: Arc<Landing>, most: u64) -> Self {
        Self {
            block,
            kept: AtomicBool::new(false),
            entries: Mutex::default(),
            taking: Arc::new(Taking::new(most)),
            landing,
            ordering: Mutex::new(()),
            committing: Mutex::new(()),
        }
    }

    /// The disk itself.
    pub fn block(&self) -> &Arc<B> {
        &self.block
    }

    pub fn stands(&self) -> Stands {
        let entries = locked(&self.entries);
        Stands {
            committed: entries.committed,
            cut: entries.cut,
            entries: entries.by_number.len(),
            bytes: entries.bytes,
            waits: self.taking.waits(),
        }
    }

    fn stand(&self) -> Result<Vec<Stood>, Refused> {
        self.taking
            .stand(STANDING)
            .map_err(|rings| Refused::Moving { rings })
    }

    fn kept(&self) -> Result<(), Refused> {
        match self.kept.load(Ordering::Acquire) {
            true => Ok(()),
            false => Err(Refused::NotKept),
        }
    }

    /// Keeps the disk's writes pending from here on, what is on the disk now
    /// being step `step`. A disk whose writes are kept already stays as it is.
    /// Its rings stand still when this returns, and are taken from again at
    /// [`Self::go`].
    pub fn keep(&self, step: u64) -> Result<(), Refused> {
        let _ordering = only(&self.ordering)?;
        self.stand()?;
        if self.kept().is_err() {
            let mut entries = locked(&self.entries);
            entries.committed = step;
            entries.begun = step;
            entries.cut = step;
            self.taking.keep(true);
            self.kept.store(true, Ordering::Release);
        }
        Ok(())
    }

    /// Has the disk's writes go straight to it again: refused while any is
    /// pending. The disk is flushed first, for the flushes answered since the
    /// last commit. Its rings stand still when this returns, as
    /// [`Self::keep`] leaves them.
    pub fn stop_keeping(&self) -> Result<(), Refused> {
        let _ordering = only(&self.ordering)?;
        let _committing = only(&self.committing)?;
        self.stand()?;
        let (entries, cut) = {
            let entries = locked(&self.entries);
            (entries.by_number.len(), entries.cut)
        };
        if entries > 0 {
            return Err(Refused::StillPending { entries });
        }
        // Held across the flush are only the two locks that are never waited
        // for, and the rings stand still: nothing becomes pending meanwhile.
        if self.kept().is_ok() {
            self.block.flush().map_err(|why| not_written(cut, &why))?;
        }
        let mut entries = locked(&self.entries);
        entries.cuts.clear();
        entries.committed = cut;
        entries.begun = cut;
        self.taking.keep(false);
        self.kept.store(false, Ordering::Release);
        Ok(())
    }

    /// Ends step `step`: every request taken is answered, nothing more is
    /// taken, and what is pending and of no step yet is of this one. Answers
    /// where each ring stands. The rings stand still until [`Self::go`];
    /// asked again before that, it answers the same.
    pub fn cut(&self, step: u64) -> Result<Vec<Stood>, Refused> {
        let _ordering = only(&self.ordering)?;
        self.kept()?;
        let again = {
            let entries = locked(&self.entries);
            let again = entries.cut == step
                && self.taking.still()
                && entries.cuts.back().is_some_and(|cut| cut.step == step);
            if step <= entries.cut && !again {
                return Err(Refused::CutBefore {
                    step,
                    cut: entries.cut,
                });
            }
            again
        };
        let stood = self.stand()?;
        if !again {
            let mut entries = locked(&self.entries);
            let last = entries.last;
            entries.cuts.push_back(Cut { step, last });
            entries.cut = step;
        }
        Ok(stood)
    }

    /// Lets the rings be taken from again.
    pub fn go(&self) -> Result<(), Refused> {
        let _ordering = only(&self.ordering)?;
        self.taking.go();
        Ok(())
    }

    /// Writes every step up to `step` to the disk and flushes it. The machine
    /// may run on, and its writes come in, meanwhile. A step already written
    /// is answered as done, so an answer that was lost is asked for again.
    ///
    /// The sum of each entry is checked before the first is written: with one
    /// wrong, nothing of the step reaches the disk, now or later.
    pub fn commit(&self, step: u64) -> Result<(), Refused> {
        let _committing = only(&self.committing)?;
        self.kept()?;
        let last = {
            let entries = locked(&self.entries);
            if step <= entries.committed {
                return Ok(());
            }
            let last = entries.last_of(step)?;
            if let Some((entry, step)) = entries.damaged {
                return Err(Refused::Damaged { step, entry });
            }
            last
        };
        let _landed = Landed::begin(&self.landing);
        self.check(step, last)?;
        locked(&self.entries).begun = step;
        // No lock but `committing` is held as the disk is written: reads and
        // writes go on. An entry is read over the disk until the disk has it.
        loop {
            let next = locked(&self.entries).first(0, last);
            let Some((number, entry)) = next else {
                break;
            };
            match &entry.bytes {
                Some(bytes) => self.block.write(entry.at, bytes),
                None => self.block.write_zeroes(entry.at, entry.len),
            }
            .map_err(|why| not_written(step, &why))?;
            #[cfg(feature = "testing")]
            super::ending::reached(super::ending::Point::Committing);
            let mut entries = locked(&self.entries);
            entries.by_number.remove(&number);
            entries.spans.lift(number, &entry);
            entries.bytes -= entry.cost();
            self.taking.count(0, entry.cost());
        }
        self.block.flush().map_err(|why| not_written(step, &why))?;
        let mut entries = locked(&self.entries);
        entries.committed = step;
        entries.cuts.retain(|cut| cut.step > step);
        Ok(())
    }

    fn check(&self, step: u64, last: u64) -> Result<(), Refused> {
        let mut from = 0;
        loop {
            let next = locked(&self.entries).first(from, last);
            let Some((number, entry)) = next else {
                return Ok(());
            };
            if entry.summed() != entry.sum {
                tracing::error!(
                    step,
                    entry = number,
                    at = entry.at,
                    len = entry.len,
                    "a pending write is not what the machine wrote: nothing of its step is written"
                );
                locked(&self.entries).damaged = Some((number, step));
                return Err(Refused::Damaged {
                    step,
                    entry: number,
                });
            }
            from = number + 1;
        }
    }

    /// Forgets every write since the cut of step `after`, or since the last
    /// commit if that is `after`. Every request taken is answered first, into
    /// the machine's memory as it is now, so this comes before that memory is
    /// put back. The rings stand still until [`Self::go`].
    pub fn abandon(&self, after: u64) -> Result<(), Refused> {
        let _ordering = only(&self.ordering)?;
        let _committing = only(&self.committing)?;
        self.kept()?;
        self.stand()?;
        let mut entries = locked(&self.entries);
        if after < entries.begun {
            return Err(Refused::Written {
                after,
                begun: entries.begun,
            });
        }
        let last = match after == entries.committed {
            true => 0,
            false => entries.last_of(after)?,
        };
        let gone = entries.by_number.split_off(&(last + 1));
        let bytes: u64 = gone.values().map(|entry| entry.cost()).sum();
        entries.bytes -= bytes;
        let mut spans = Spans::default();
        for (number, entry) in &entries.by_number {
            spans.lay(*number, entry);
        }
        entries.spans = spans;
        entries.cuts.retain(|cut| cut.step <= after);
        entries.cut = after;
        if entries.damaged.is_some_and(|(entry, _)| entry > last) {
            entries.damaged = None;
        }
        self.taking.count(0, bytes);
        tracing::info!(
            after,
            writes = gone.len(),
            bytes,
            "pending writes are forgotten"
        );
        Ok(())
    }

    fn within(&self, at: u64, len: u64) -> Result<u64, Unserved<B::Error>> {
        let size = self.block.size();
        at.checked_add(len)
            .filter(|end| *end <= size)
            .ok_or(Unserved::Outside { at, len, size })
    }

    fn lay(&self, entry: Entry) {
        let entry = Arc::new(entry);
        let mut entries = locked(&self.entries);
        entries.last += 1;
        let number = entries.last;
        entries.spans.lay(number, &entry);
        entries.bytes += entry.cost();
        self.taking.count(entry.cost(), 0);
        entries.by_number.insert(number, entry);
    }

    fn lay_zeroes(&self, at: u64, len: u64) -> Result<(), Unserved<B::Error>> {
        self.within(at, len)?;
        if len > 0 {
            self.lay(Entry::new(at, len, None));
        }
        Ok(())
    }
}

fn not_written(step: u64, why: &dyn std::fmt::Display) -> Refused {
    Refused::NotWritten {
        step,
        why: why.to_string(),
    }
}

fn offset(of: u64, from: u64) -> usize {
    usize::try_from(of - from).expect("within a request, whose length is a usize")
}

impl<B: Block> Block for Pending<B> {
    type Error = Unserved<B::Error>;

    fn size(&self) -> u64 {
        self.block.size()
    }

    fn read(&self, at: u64, into: &mut [u8]) -> Result<(), Self::Error> {
        if !self.kept.load(Ordering::Acquire) {
            return self.block.read(at, into).map_err(Unserved::Disk);
        }
        let end = self.within(at, into.len() as u64)?;
        // What is pending is looked up before the disk is read: an entry a
        // commit writes and lets go of in between is then still here, and one
        // it wrote before is on the disk.
        let over = locked(&self.entries).spans.over(at, end);
        let covered: u64 = over.iter().map(|(from, to, _)| to - from).sum();
        if covered < end - at {
            self.block.read(at, into).map_err(Unserved::Disk)?;
        }
        for (from, to, entry) in over {
            let into = &mut into[offset(from, at)..offset(to, at)];
            match &entry.bytes {
                Some(bytes) => {
                    into.copy_from_slice(&bytes[offset(from, entry.at)..offset(to, entry.at)])
                }
                None => into.fill(0),
            }
        }
        Ok(())
    }

    fn write(&self, at: u64, data: &[u8]) -> Result<(), Self::Error> {
        if !self.kept.load(Ordering::Acquire) {
            return self.block.write(at, data).map_err(Unserved::Disk);
        }
        let len = data.len() as u64;
        self.within(at, len)?;
        if len > 0 {
            self.lay(Entry::new(at, len, Some(data.into())));
        }
        Ok(())
    }

    fn write_zeroes(&self, at: u64, len: u64) -> Result<(), Self::Error> {
        if !self.kept.load(Ordering::Acquire) {
            return self.block.write_zeroes(at, len).map_err(Unserved::Disk);
        }
        self.lay_zeroes(at, len)
    }

    /// Kept as zeroes, which is what the disk makes of a discard.
    fn discard(&self, at: u64, len: u64) -> Result<(), Self::Error> {
        if !self.kept.load(Ordering::Acquire) {
            return self.block.discard(at, len).map_err(Unserved::Disk);
        }
        self.lay_zeroes(at, len)
    }

    fn flush(&self) -> Result<(), Self::Error> {
        if !self.kept.load(Ordering::Acquire) {
            return self.block.flush().map_err(Unserved::Disk);
        }
        Ok(())
    }

    fn given_up(error: &Self::Error) -> bool {
        match error {
            Unserved::Disk(error) => B::given_up(error),
            Unserved::Outside { .. } => false,
        }
    }

    fn unpushed(&self) -> u64 {
        self.block.unpushed()
    }

    fn taking(&self) -> Option<&Arc<Taking>> {
        Some(&self.taking)
    }
}
