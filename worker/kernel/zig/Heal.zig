//! Healing: a region's memory with parity over it, so that a page whose
//! memory is destroyed can be rebuilt from others.
//!
//! Turning healing on freezes the region: the layer that was its own (the
//! one the worker knows) and all below it are the safe layers from then on,
//! and the machine writes into a layer of healing's on top. The safe pages
//! are taken in groups of up to eight: each group has a parity page, the
//! exclusive or of its members, and each page a sum. The machine then goes on
//! in steps: each is frozen, and made safe while the next is written
//! (steps.zig). A page lost from what is safe is made again from its group;
//! one lost above it takes its step with it (losses.zig), and the machine goes
//! back to the last safe one (steps.zig). Turning healing off
//! moves the pages of healing's layers into the layer the worker knew and
//! puts the region's chain back as it was.
//!
//! The order the locks are taken in: the module's lock, then healing's lock of
//! the memory (Memory.holdHeal), then one bucket of one region at a time, then
//! the kernel's own. A fault holds its bucket when it finds that it needs
//! healing, and lets it go first. No page is looped over under the module's
//! lock, but for what a freeze does, and nothing is copied to or from the
//! caller under any of them.

const std = @import("std");
const abi = @import("abi.zig");
const freeze = @import("freeze.zig");
const kernel = @import("kernel.zig");
const losses = @import("losses.zig");
const names = @import("names.zig");
const steps = @import("steps.zig");
const Away = @import("Away.zig");
const Chain = @import("Chain.zig");
const Layer = @import("Layer.zig");
const Memory = @import("Memory.zig");
const Region = @import("Region.zig");

const Heal = @This();

const E = kernel.E;

/// How many pages of a region share a parity page, at most.
pub const members = 8;

region: *Region,
/// The region's reference, and one of each call at work on this.
refs: u32,
/// `building`, then `built`, then `on` once the first step is safe, then
/// `off`; or `stopped`, a page being lost for good. What is said here to be
/// under the lock is under healing's lock of the memory: this, and every
/// field after it that has no lock named.
state: abi.HealState,
/// Why it has stopped, as abi.h numbers it; 0 while it has not.
stop_reason: u64,
/// 1 from when healing is being turned off: every fault on the region waits
/// until the pages are back in the layer the worker knew.
settling: u32,
/// The region's chain as the worker knows it, its own layer the last. The
/// region has it again once healing is off, so that turning healing off
/// allocates nothing and cannot fail; its healing chain is then here
/// instead, to be freed.
before: *Chain,
/// The region's next chain, while a step of the whole memory is frozen, or the
/// memory goes back.
ready: ?*Chain,
/// Of a chain the region had when its memory went back, the layers above the
/// safe step, until no page of theirs is mapped any more.
dropped: ?*Chain,
/// How many layers of the region's chain, from the lowest, are safe. Above
/// them are the frozen step's, while there is one, and the open step's.
safe_depth: u32,
/// The step the machine writes in: 0 until parity is built, then 1.
step: u64,
/// The last step made safe: 0 is what parity was built of.
safe_step: u64,
/// Drawn when healing is turned on: the seed of every sum, and part of the
/// name of every layer of healing's.
seed: u64,
/// The layers of healing's named so far: the count in such a name.
layers_made: u64,
groups: u64,
/// How many groups, from the first, have their parity and sums.
groups_built: u64,
/// Of each page the sum of its safe bytes, or 0 where it reads as zeros and
/// no layer has bytes for it. The four arrays after it are of the same
/// allocation.
sums: [*]u64,
/// Of each group its parity page, or null where that would be all zeros.
parity: [*]?*kernel.Page,
parity_sums: [*]u64,
/// Of each group what the frozen step makes of it, once its pages are read;
/// null for every group while no step is being made safe.
next: [*]?*Next,
/// One of `next` was lost and dropped: its group is to be gone through again.
again: bool,
/// The pages found lost and left where they are, a bit each, so that each is
/// counted once.
lost: [*]u64,
/// Where a page is copied to be read, and a second for a page read with it.
scratch: *kernel.Page,
second: *kernel.Page,
/// A page of zeros to gather a group in, kept from a group that needed none.
spare: ?*kernel.Page,
steps_made: u64,
steps_safe: u64,
/// How often a page of a safe layer was put in place of another, or taken out:
/// a merge of those layers that began before it has the old one.
swaps: u64,
parity_pages: u64,
hits_found: u64,
before_on: u64,
rebuilt: u64,
parity_made: u64,
silent: u64,
last_bad_frame: u64,
last_bad_index: u64,

/// What the healing of all the regions of a memory has in common, while the
/// memory heals.
pub const Together = struct {
    /// The frames said to be lost; null while healing is off.
    watch: ?*kernel.Watch = null,
    /// A page above the safe step was lost and taken out: the memory must go
    /// back to that step. A read looks at it without the lock.
    must_back: bool = false,
    /// A call is making a step safe.
    making_safe: bool = false,
    /// The memory went back from the step that call makes safe, which is to end:
    /// there may be another step of that number by then.
    called_off: bool = false,
    /// The regions have the layers of the safe step again, but pages of the
    /// layers they dropped may still be mapped: until none is, the memory must
    /// go back as far as any other call can tell, and healing is not turned off.
    going_back: bool = false,
    stepped_back: u64 = 0,
    not_ours: u64 = 0,
    patrolled: u64 = 0,
    walk_us_last: u64 = 0,
    fold_us_max: u64 = 0,
    folds_given_up: u32 = 0,
};

/// A group as it is once the frozen step is safe.
pub const Next = struct {
    /// Null where it would be all zeros.
    parity: ?*kernel.Page,
    parity_sum: u64,
    /// Of each member the step wrote its sum, and 0 of every other.
    sums: [members]u64,
};

/// The tag of a group's parity page is its group with this bit; a machine's
/// page has its index plus one.
pub const parity_tag: u64 = 1 << 63;

fn make(region: *Region) ?*Heal {
    const groups = (region.pages + members - 1) / members;
    const heal = kernel.heap.make(Heal) orelse return null;
    const before = kernel.heap.make(Chain) orelse {
        kernel.heap.free(heal);
        return null;
    };
    heal.* = .{
        .region = region,
        .refs = 1,
        .state = .building,
        .stop_reason = 0,
        .settling = 0,
        .before = before,
        .ready = null,
        .dropped = null,
        .safe_depth = 0,
        .step = 0,
        .safe_step = 0,
        .seed = kernel.random(),
        .layers_made = 0,
        .groups = groups,
        .groups_built = 0,
        .sums = undefined,
        .parity = undefined,
        .parity_sums = undefined,
        .next = undefined,
        .again = false,
        .lost = undefined,
        .scratch = undefined,
        .second = undefined,
        .spare = null,
        .steps_made = 0,
        .steps_safe = 0,
        .swaps = 0,
        .parity_pages = 0,
        .hits_found = 0,
        .before_on = 0,
        .rebuilt = 0,
        .parity_made = 0,
        .silent = 0,
        .last_bad_frame = 0,
        .last_bad_index = 0,
    };
    if (heal.furnish()) return heal;
    kernel.heap.free(before);
    kernel.heap.free(heal);
    return null;
}

/// What a new healing holds beside itself; all of it let go of again when
/// some of it cannot be had.
fn furnish(heal: *Heal) bool {
    const pages = heal.region.pages;
    const words = kernel.heap.words(pages + 3 * heal.groups + heal.region.words) orelse return false;
    const scratch = kernel.page.new() orelse {
        kernel.heap.free(words);
        return false;
    };
    const second = kernel.page.new() orelse {
        kernel.page.put(scratch);
        kernel.heap.free(words);
        return false;
    };
    heal.sums = words;
    heal.parity_sums = words + pages;
    heal.parity = @ptrCast(words + pages + heal.groups);
    heal.next = @ptrCast(words + pages + 2 * heal.groups);
    heal.lost = words + pages + 3 * heal.groups;
    heal.scratch = scratch;
    heal.second = second;
    return true;
}

pub fn hold(heal: *Heal) void {
    _ = @atomicRmw(u32, &heal.refs, .Add, 1, .monotonic);
}

pub fn put(heal: *Heal) void {
    if (@atomicRmw(u32, &heal.refs, .Sub, 1, .acq_rel) != 1) return;
    heal.dropNext();
    for (heal.parity[0..heal.groups]) |parity| if (parity) |page| kernel.page.put(page);
    if (heal.spare) |page| kernel.page.put(page);
    kernel.page.put(heal.second);
    kernel.page.put(heal.scratch);
    kernel.heap.free(heal.sums);
    freeze.retire(heal.before);
    kernel.heap.free(heal);
}

/// Gives up what was made of the frozen step so far.
pub fn dropNext(heal: *Heal) void {
    heal.again = false;
    for (0..heal.groups) |group| heal.dropNextOf(group);
}

pub fn dropNextOf(heal: *Heal, group: u64) void {
    const next = heal.next[group] orelse return;
    if (next.parity) |page| kernel.page.put(page);
    kernel.heap.free(next);
    heal.next[group] = null;
}

/// The memory whose lock this is under: a region that heals is in one.
pub fn owner(heal: *const Heal) *Memory {
    return heal.region.memory.?;
}

pub fn at(heal: *const Heal) abi.HealState {
    return @atomicLoad(abi.HealState, &heal.state, .acquire);
}

pub fn moveTo(heal: *Heal, state: abi.HealState) void {
    @atomicStore(abi.HealState, &heal.state, state, .release);
}

/// Of the frozen step its layer: null while there is none, as between two
/// steps, when the one above the safe layers is the open step's.
pub fn frozen(heal: *const Heal) ?*Layer {
    const chain = heal.region.chain;
    return if (heal.safe_depth + 1 < chain.depth) chain.layers[heal.safe_depth] else null;
}

pub fn groupOf(heal: *const Heal, index: u64) u64 {
    return index % heal.groups;
}

/// The healing of the region, or null. What it points at stays as long as
/// the caller holds one of the region's buckets, the module's lock, or
/// healing's lock of the memory.
pub fn of(region: *const Region) ?*Heal {
    return @atomicLoad(?*Heal, &region.heal, .acquire);
}

/// Whether a fault on the region must wait, healing being turned off. Under
/// the bucket of the fault's page: healing sets this and then takes every
/// bucket once, so that no fault that did not see it is still at work when
/// the first page moves.
pub fn settles(region: *const Region) bool {
    const heal = of(region) orelse return false;
    return @atomicLoad(u32, &heal.settling, .acquire) != 0;
}

/// Whether the memory of the region must go back to its safe step: what it
/// has is then of two steps. Under a bucket of the region, once the pages of
/// that bucket are found: one taken out before that was said to be first.
pub fn mustGoBack(region: *const Region) bool {
    const heal = of(region) orelse return false;
    return @atomicLoad(bool, &heal.owner().together.must_back, .acquire);
}

/// Has the page carry its index, so that its frame, once lost, says which
/// page it was. Under the page's bucket.
pub fn tag(region: *const Region, index: u64, page: *kernel.Page) void {
    if (of(region) == null or page == kernel.page.zero()) return;
    kernel.heal.tag(page, index + 1);
}

/// A lost page of the region is dealt with, or healing stops for it: counted,
/// and said which. Of a parity page `index` is its group's first page. Under
/// the lock.
pub fn foundLost(heal: *Heal, index: u64, page: *kernel.Page) void {
    heal.last_bad_frame = kernel.page.frame(page);
    heal.last_bad_index = index;
    heal.hits_found += 1;
    if (heal.at() != .on and (heal.stop_reason == 0 or heal.stop_reason == @backingInt(Reason.before_on))) heal.before_on += 1;
}

/// A page at `index` is lost and stays where it is: counted once, however often
/// it is found. False when it was before. Under the lock.
pub fn foundOnce(heal: *Heal, index: u64, page: *kernel.Page) bool {
    const bit = @as(u64, 1) << @intCast(index % 64);
    if (heal.lost[index / 64] & bit != 0) return false;
    heal.lost[index / 64] |= bit;
    heal.foundLost(index, page);
    return true;
}

/// Page `index` is lost, and stays where it is: each such page is counted
/// once, however often it is found. A page lost before there is a step to go
/// back to is lost for good. Under the lock.
pub fn leftLost(heal: *Heal, index: u64) void {
    const chain = heal.region.chain;
    // Once healing is on only a safe page is left: one above it is taken out.
    const depth = if (heal.at() == .on) heal.safe_depth else chain.depth;
    const first = heal.foundOnce(index, chain.resident(index, depth) orelse kernel.page.zero());
    if (heal.at() == .built) heal.stop(.before_on) else if (first) heal.signal();
}

/// The safe bytes of page `index` in `into`; false where it reads as zeros
/// and no layer has a page for it. Looked for as a fault looks, but only in
/// the safe layers, and nothing is brought back nor kept, but that a layer's
/// file has nothing there. Under the lock, which keeps the region's chain; the
/// safe layers are frozen, so of a page only where it is kept changes.
fn sight(heal: *Heal, index: u64, into: *kernel.Page) Layer.Error!bool {
    const chain = heal.region.chain;
    var level = heal.safe_depth;
    while (level > 0) {
        level -= 1;
        const layer = chain.layers[level];
        if (index >= layer.pages) continue;
        if (kernel.store.getRef(layer.store, index)) |page| {
            defer kernel.page.put(page);
            if (page == kernel.page.zero()) return false;
            kernel.heal.tag(page, index + 1);
            return if (kernel.heal.read(into, page)) true else error.Lost;
        }
        var failed: c_int = 0;
        if (kernel.store.read(layer.store, index, into, &failed) != null) return true;
        if (failed != 0) return if (failed == -E.HWPOISON) error.Lost else error.Unreadable;
        const file = layer.file orelse continue;
        if (kernel.store.isAbsent(layer.store, index)) continue;
        const read = kernel.file.readPage(file, index, into);
        if (read < 0) return error.Unreadable;
        if (read > 0) return true;
        // Known from here on, so that a look at what is in memory says
        // rightly which layer's page is the one seen (Chain.resident).
        kernel.store.markAbsent(layer.store, index);
    }
    return false;
}

/// As [`sight`], and the bytes are those the page's sum is of: `Lost` when
/// they are not, whether or not its frame is marked.
pub fn safely(heal: *Heal, index: u64, into: *kernel.Page) Layer.Error!bool {
    const has = try heal.sight(index, into);
    const sum = if (has) kernel.heal.sum(into, heal.seed) else 0;
    return if (sum == heal.sums[index]) has else error.Lost;
}

/// The group's parity page in `into`, checked as [`safely`] checks a page;
/// false where the group has none, its parity being all zeros.
pub fn parityInto(heal: *Heal, group: u64, into: *kernel.Page) error{Lost}!bool {
    const page = heal.parity[group] orelse return false;
    if (!kernel.heal.read(into, page)) return error.Lost;
    return if (kernel.heal.sum(into, heal.seed) == heal.parity_sums[group]) true else error.Lost;
}

/// A page to gather a group in, all zeros.
pub fn spared(heal: *Heal) error{OutOfMemory}!*kernel.Page {
    if (heal.spare == null) heal.spare = kernel.page.new() orelse return error.OutOfMemory;
    return heal.spare.?;
}

/// Gives up the page a group was being gathered in: it is not of zeros now.
pub fn dropSpare(heal: *Heal) void {
    if (heal.spare) |page| kernel.page.put(page);
    heal.spare = null;
}

/// Reads the members of group `group`, each a page apart by as many as there
/// are groups: a stretch of memory lost at once then costs a group one page.
/// Records their sums and makes their parity. Under the lock. A failure leaves
/// the spare page with some of them in it: healing is then undone.
fn buildGroup(heal: *Heal, group: u64) Layer.Error!void {
    const parity = try heal.spared();
    var index = group;
    while (index < heal.region.pages) : (index += heal.groups) {
        if (!try heal.sight(index, heal.scratch)) continue;
        heal.sums[index] = kernel.heal.sum(heal.scratch, heal.seed);
        kernel.heal.combine(parity, heal.scratch);
    }
    if (kernel.page.isZero(parity)) return;
    kernel.heal.tag(parity, parity_tag + group);
    heal.parity_sums[group] = kernel.heal.sum(parity, heal.seed);
    heal.parity[group] = parity;
    heal.spare = null;
    heal.parity_pages += 1;
}

/// Builds the region's parity and sums, a group at a time under the lock, while
/// its machine runs on: what it writes goes to the layer on top, which this
/// does not read. Two callers share the work. Ends early, with nothing said,
/// when healing is turned off meanwhile.
fn build(heal: *Heal) (Layer.Error || error{Interrupted})!void {
    while (true) {
        if (kernel.away.dying()) return error.Interrupted;
        {
            heal.owner().holdHeal();
            defer heal.owner().releaseHeal();
            if (heal.at() != .building) return;
            if (heal.groups_built == heal.groups) return heal.finish();
            try heal.buildGroup(heal.groups_built);
            heal.groups_built += 1;
        }
        kernel.page.resched();
    }
}

/// Every group has its parity: the first step is open. A page the machine
/// had written since healing was turned on may be lost already. Under the lock.
fn finish(heal: *Heal) void {
    heal.step = 1;
    if (heal.before_on != 0) heal.stop(.before_on) else heal.moveTo(.built);
}

/// Why healing stops, as abi.h numbers it.
pub const Reason = enum(u64) { two_of_a_group = 1, page_and_parity = 2, zero_page = 3, before_on = 4 };

/// A page is lost for good: the machine must stop, and whoever runs it is
/// told. Under the lock.
pub fn stop(heal: *Heal, reason: Reason) void {
    heal.stop_reason = @backingInt(reason);
    heal.moveTo(.stopped);
    heal.signal();
}

/// The page of zeros every machine shares is lost: there is no other to put in
/// its place. Under the lock.
pub fn lostZero(heal: *Heal) void {
    if (heal.at() == .stopped) return;
    heal.foundLost(0, kernel.page.zero());
    heal.stop(.zero_page);
}

pub fn signal(heal: *Heal) void {
    if (heal.owner().together.watch) |watch| kernel.watch.signal(watch);
}

/// Freezes the region for healing: what was its own layer is safe from here
/// on. Under the module's lock. On a failure the region is as it was.
fn enter(heal: *Heal) c_int {
    heal.owner().holdHeal();
    defer heal.owner().releaseHeal();
    const region = heal.region;
    const own = region.chain.top();
    heal.before.* = region.chain.*;
    heal.safe_depth = region.chain.depth;
    // Before the freeze, so that every page that the new layer is given is
    // tagged as it is.
    @atomicStore(?*Heal, &region.heal, heal, .release);
    freeze.region(region, names.freshHeal(heal.seed, &heal.layers_made)) catch |failure| {
        @atomicStore(?*Heal, &region.heal, null, .release);
        freeze.waitForFaults(region);
        return switch (failure) {
            error.TooDeep => -E.NOSPC,
            error.OutOfMemory => -E.NOMEM,
        };
    };
    own.healing = true;
    region.chain.top().healing = true;
    return 0;
}

/// What of a memory's steps it has once healing is off.
const Kept = enum {
    /// All that was written.
    all,
    /// What was safe, once a step was: whoever ran the machine is gone, and has
    /// told nobody of more. Before that nothing was promised, and all is kept.
    safe,
};

/// Turns the healing of the region off, its machine running: the pages of
/// healing's layers become the layer's the worker knew, none copied, and that
/// layer the region's own again. Every fault on the region waits meanwhile
/// (`settles`). Called once for each region of a memory `claimOff` claimed.
/// How many pages were moved.
fn leave(heal: *Heal, kept: Kept) u64 {
    const region = heal.region;
    const depth = heal.before.depth;
    const own = heal.before.top();
    var moved: u64 = 0;
    {
        // From here on no call reads the safe layers: each looks at the state
        // under this lock first.
        heal.owner().holdHeal();
        defer heal.owner().releaseHeal();
        heal.moveTo(.off);
        @atomicStore(u32, &heal.settling, 1, .release);
        freeze.waitForFaults(region);
        const chain = region.chain;
        const upto = if (kept == .safe and heal.steps_safe != 0) heal.safe_depth else chain.depth;
        // The lowest first: of a page several have, the highest's stays.
        for (chain.layers[depth..upto]) |layer| moved += heal.settle(layer, own);
        // No fault maps a page of these again: it waits, and then finds the
        // chain without them.
        for (chain.layers[upto..chain.depth]) |layer| {
            losses.dropBad(heal, layer, 0, region.pages);
            _ = steps.unmapAll(region, layer);
        }
    }
    kernel.hooks.holdHealOff();
    kernel.lock.hold();
    heal.owner().holdHeal();
    const healed = region.chain;
    own.is = .own;
    own.healing = false;
    // The chain before the healing: a fault that finds the region no longer
    // healing takes its page from that chain.
    @atomicStore(*Chain, &region.chain, heal.before, .release);
    @atomicStore(?*Heal, &region.heal, null, .release);
    freeze.waitForFaults(region);
    heal.before = healed;
    for (healed.layers[depth..healed.depth]) |layer| {
        layer.under -= 1;
        layer.putLater();
        layer.unlistLater();
    }
    heal.owner().releaseHeal();
    const gone = Layer.takeGone();
    kernel.lock.release();
    Layer.freeGone(gone);
    heal.put();
    return moved;
}

/// Moves every page of `layer` into `own`, each under its bucket and never in
/// neither: a call that reads the region without a fault goes on finding it.
/// Eviction leaves a healing layer's pages, so none of them is put away.
/// Mappings of a moved page stay right, as the page is the same.
fn settle(heal: *Heal, layer: *Layer, own: *Layer) u64 {
    const table = heal.region.table;
    var moved: u64 = 0;
    var index: u64 = 0;
    while (kernel.store.next(layer.store, &index)) : (index += 1) {
        const bucket = Region.bucketOf(index);
        kernel.lock.holdBucket(table, bucket);
        kernel.store.moveTo(layer.store, own.store, index);
        kernel.lock.releaseBucket(table, bucket);
        own.touch(index);
        moved += 1;
        kernel.page.resched();
    }
    return moved;
}

/// The most layers a region may have to be healed: beside them there must be
/// room for the open step, for the frozen one, and for two safe steps, which
/// are merged into one before the next is frozen.
const most_known = abi.most_layers - 3;

/// Why the memory's healing may not be turned on now. Under the module's lock.
fn refused(memory: *Memory) abi.Failure {
    if (!kernel.heal.survives()) return .cannot_survive_bad_read;
    if (memory.isHealing()) return .healing;
    // A call made while the memory healed before still goes through its pages.
    memory.holdHeal();
    const leaving = memory.together.making_safe;
    memory.releaseHeal();
    if (leaving) return .healing;
    // Not sealed yet, a memory may still have pages laid into it from
    // outside, past what healing knows of.
    if (!memory.isSealed()) return .not_whole;
    if (Away.inUse()) return .put_away_in_use;
    var region = memory.regions;
    while (region) |mapped| : (region = mapped.sibling) {
        if (mapped.isWritten()) return .laying;
        if (mapped.chain.depth > most_known) return .too_deep;
    }
    return .none;
}

/// Turns healing on for every region of the memory. Claimed first, under the
/// module's lock, so that until it is turned off again no region is mapped
/// into the memory, frozen, merged nor written, and nothing is put away: what
/// was checked stays so while each region's healing is allocated with no lock
/// held.
fn turnOn(memory: *Memory, holder: *anyopaque, call: *abi.Heal) c_int {
    kernel.lock.hold();
    call.failure = refused(memory);
    if (call.failure == .none) {
        memory.healing = .turning_on;
        memory.healed_by = holder;
    }
    kernel.lock.release();
    if (call.failure != .none) return 0;
    kernel.hooks.healAllocates(true);
    const failed = turnRegionsOn(memory, call.wake);
    kernel.hooks.healAllocates(false);
    if (failed != 0) {
        _ = turnRegionsOff(memory, .all);
        return failed;
    }
    memory.setHealing(.on);
    return 0;
}

fn turnRegionsOn(memory: *Memory, wake: c_int) c_int {
    var failed: c_int = 0;
    const watch = kernel.watch.new(wake, &failed) orelse return failed;
    memory.holdHeal();
    memory.together = .{ .watch = watch };
    memory.releaseHeal();
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = mapped.sibling) {
        const heal = make(mapped) orelse return -E.NOMEM;
        kernel.lock.hold();
        failed = heal.enter();
        kernel.lock.release();
        if (failed == 0) continue;
        heal.put();
        return failed;
    }
    return 0;
}

/// Turns the healing of every region that heals off, for the one call that
/// claimed the memory. How many pages were moved.
fn turnRegionsOff(memory: *Memory, kept: Kept) u64 {
    waitForBack(memory);
    var moved: u64 = 0;
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = mapped.sibling) {
        // Only this call ends it: the claim keeps every other out.
        if (of(mapped)) |heal| moved += heal.leave(kept);
    }
    memory.holdHeal();
    const watch = memory.together.watch;
    memory.together.watch = null;
    memory.releaseHeal();
    if (watch) |last| kernel.watch.free(last);
    memory.setHealing(.off);
    return moved;
}

/// Waits until no step back is under way: it holds no lock while it unmaps what
/// it dropped, and none begins once the memory is claimed.
fn waitForBack(memory: *Memory) void {
    while (true) {
        memory.holdHeal();
        const going = memory.together.going_back;
        memory.releaseHeal();
        if (!going) return;
        kernel.nap();
    }
}

/// Claims the memory for turning its healing off: true for one call only.
/// `holder`: only where that file turned it on. `first`: only while its first
/// region's healing is still that one.
fn claimOff(memory: *Memory, holder: ?*anyopaque, first: ?*Heal) bool {
    kernel.lock.hold();
    defer kernel.lock.release();
    if (memory.healing != .on) return false;
    if (holder) |file| if (memory.healed_by != file) return false;
    if (first) |heal| if (of(memory.regions.?) != heal) return false;
    memory.healing = .turning_off;
    return true;
}

/// Turns healing off for a caller that asks for it: not while a step is
/// frozen and not yet safe, nor while the memory must go back, as what it then
/// has is of no one step. A memory that has stopped may be let go of at any
/// time.
fn turnOff(memory: *Memory, call: *abi.Heal) void {
    kernel.lock.hold();
    if (memory.healing != .on) {
        call.failure = .not_healing;
    } else {
        memory.holdHeal();
        const first = of(memory.regions.?).?;
        switch (standing(memory)) {
            .back => call.answer = .back,
            .stopped => {},
            else => if (first.frozen() != null) {
                call.failure = .step_not_safe;
            },
        }
        memory.releaseHeal();
    }
    const claimed = call.failure == .none and call.answer == .done;
    if (claimed) memory.healing = .turning_off;
    kernel.lock.release();
    if (claimed) call.pages = turnRegionsOff(memory, .all);
}

/// How the healing of the whole memory stands. Under healing's lock.
pub fn standing(memory: *const Memory) enum { off, building, built, on, back, stopped } {
    var least: abi.HealState = .on;
    var stopped = false;
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = mapped.sibling) {
        const heal = of(mapped) orelse return .off;
        switch (heal.at()) {
            .off => return .off,
            .stopped => stopped = true,
            else => |state| if (@backingInt(state) < @backingInt(least)) {
                least = state;
            },
        }
    }
    if (stopped) return .stopped;
    if (memory.together.must_back or memory.together.going_back) return .back;
    return switch (least) {
        .building => .building,
        .built => .built,
        else => .on,
    };
}

/// Whether a call for a step can go on: parity is built, nothing is lost for
/// good, and nothing above the safe step. Else the call says why not. Under
/// healing's lock.
pub fn goesOn(memory: *const Memory, call: *abi.Heal) bool {
    switch (standing(memory)) {
        .off, .building => call.failure = .not_healing,
        .stopped => call.answer = .stopped,
        .back => call.answer = .back,
        .built, .on => return true,
    }
    return false;
}

/// The healing of the region, held, or null where the memory is not healing
/// or is just being turned on or off.
fn held(memory: *Memory, region: *Region) ?*Heal {
    kernel.lock.hold();
    defer kernel.lock.release();
    if (memory.healing != .on) return null;
    const heal = of(region) orelse return null;
    heal.hold();
    return heal;
}

/// Builds the parity of every region that has none yet. A page that cannot be
/// read has no parity to be rebuilt from: healing is then turned off again,
/// and the call fails as a read of the page would.
fn buildAll(memory: *Memory, call: *abi.Heal) c_int {
    call.failure = .not_healing;
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    const first = held(memory, region.?) orelse return 0;
    defer first.put();
    while (region) |mapped| : (region = mapped.sibling) {
        const heal = held(memory, mapped) orelse {
            call.failure = .not_healing;
            return 0;
        };
        defer heal.put();
        if (heal.at() != .building) continue;
        kernel.hooks.healAllocates(true);
        const built = heal.build();
        kernel.hooks.healAllocates(false);
        built catch |failure| switch (failure) {
            // The caller is being killed: healing goes when its file does.
            error.Interrupted => return -E.INTR,
            else => |unread| {
                if (claimOff(memory, null, first)) _ = turnRegionsOff(memory, .all);
                return Layer.errno(unread);
            },
        };
        switch (heal.at()) {
            .off => {
                call.failure = .not_healing;
                return 0;
            },
            .stopped => call.answer = .stopped,
            else => {},
        }
        call.failure = .none;
        call.pages += mapped.pages;
    }
    return 0;
}

/// What healing has done to the memory, summed over its regions; its state is
/// the one furthest behind, but for a region that has stopped, which stops the
/// memory. Left as it is, all zeros, where the memory is not healing, or is
/// just being turned on or off.
fn tell(memory: *Memory, counts: *abi.HealCounts) void {
    kernel.lock.hold();
    defer kernel.lock.release();
    if (memory.healing != .on) return;
    memory.holdHeal();
    defer memory.releaseHeal();
    counts.state = .on;
    var region = memory.regions;
    while (region) |mapped| : (region = mapped.sibling) {
        const heal = of(mapped).?;
        const state = heal.at();
        if (state == .stopped) {
            counts.stopped = 1;
            counts.stop_reason = heal.stop_reason;
        }
        counts.state = @fromBackingInt(@min(@backingInt(counts.state), @backingInt(state)));
        // The regions go from step to step together.
        counts.step = heal.step;
        counts.safe_step = heal.safe_step;
        counts.steps_made = heal.steps_made;
        counts.steps_safe = heal.steps_safe;
        inline for (.{ "hits_found", "before_on", "rebuilt", "parity_made", "silent", "parity_pages" }) |name| {
            @field(counts, name) += @field(heal, name);
        }
        counts.heal_layers += mapped.chain.depth - heal.before.depth;
        if (heal.hits_found == 0) continue;
        counts.last_bad_frame = heal.last_bad_frame;
        counts.last_bad_index = heal.last_bad_index;
    }
    if (counts.stopped != 0) counts.state = .stopped;
    counts.stepped_back = memory.together.stepped_back;
    counts.not_ours = memory.together.not_ours;
    counts.patrolled = memory.together.patrolled;
    counts.walk_us_last = memory.together.walk_us_last;
    counts.fold_us_max = memory.together.fold_us_max;
    counts.folds_given_up = memory.together.folds_given_up;
    counts.retired_frames = losses.retiredFrames();
}

/// A healing call on a taken memory (c/memory.c), its argument the module's
/// copy, `holder` the file it is made on.
export fn virtax_heal_ioctl(memory: *Memory, holder: *anyopaque, command: u32, argument: [*]u8) callconv(.c) c_int {
    if (command == abi.memory.heal_counts) {
        const counts: *abi.HealCounts = @ptrCast(@alignCast(argument));
        counts.* = std.mem.zeroes(abi.HealCounts);
        tell(memory, counts);
        return 0;
    }
    const call: *abi.Heal = @ptrCast(@alignCast(argument));
    call.answer = .done;
    call.failure = .none;
    const pages = call.pages;
    call.pages = 0;
    call.found = 0;
    call.rebuilt = 0;
    call.parity_made = 0;
    call.not_ours = 0;
    switch (command) {
        abi.memory.heal_on => return turnOn(memory, holder, call),
        abi.memory.heal_build => return buildAll(memory, call),
        abi.memory.heal_step => return steps.freezeOpen(memory, call),
        abi.memory.heal_safe => return steps.makeSafe(memory, call),
        abi.memory.heal_now => return losses.healNow(memory, call),
        abi.memory.heal_off => turnOff(memory, call),
        abi.memory.heal_back => return steps.goBack(memory, call),
        abi.memory.heal_patrol => return losses.patrol(memory, pages, call),
        else => return -E.NOTTY,
    }
    return 0;
}

/// The file `holder`, which has the memory taken, goes (c/memory.c): the
/// healing it turned on is turned off, so that the memory is left with the
/// layers the worker knew, as it was at the safe step.
export fn virtax_heal_let_go(memory: *Memory, holder: *anyopaque) callconv(.c) void {
    if (claimOff(memory, holder, null)) _ = turnRegionsOff(memory, .safe);
}

/// Whether group `group` is as its members are: each has the tag and the sum
/// of its bytes, and their parity is theirs; and none is taken to be mapped
/// writable that the open step has not. Under the lock.
fn holds(heal: *Heal, group: u64, parity: *kernel.Page) Layer.Error!bool {
    var index = group;
    while (index < heal.region.pages) : (index += heal.groups) {
        const bucket = Region.bucketOf(index);
        kernel.lock.holdBucket(heal.region.table, bucket);
        const own = heal.region.chain.top();
        const writable = !heal.region.isWritable(index) or kernel.store.get(own.store, index) != null;
        const page = heal.region.chain.resident(index, heal.safe_depth);
        const tagged = page == null or page == kernel.page.zero() or kernel.heal.tagOf(page.?) == index + 1;
        kernel.lock.releaseBucket(heal.region.table, bucket);
        if (!tagged or !writable) return false;
        const has = try heal.sight(index, heal.scratch);
        if (heal.sums[index] != if (has) kernel.heal.sum(heal.scratch, heal.seed) else 0) return false;
        if (has) kernel.heal.combine(parity, heal.scratch);
    }
    // The members' exclusive or, and then the parity page's: nothing is left.
    if (heal.parity[group]) |page| {
        if (kernel.heal.tagOf(page) != parity_tag + group) return false;
        if (heal.parity_sums[group] != kernel.heal.sum(page, heal.seed)) return false;
        kernel.heal.combine(parity, page);
    }
    return kernel.page.isZero(parity);
}

/// For the module's tests only (heal_audit): goes through every group of
/// every region of the memory `name` and checks it (`holds`). 0, or the
/// first wrong group plus one in `wrong`; -ENOENT where its parity is not
/// built.
export fn virtax_heal_audit_at(name: *const abi.Name, wrong: *u64) callconv(.c) c_int {
    wrong.* = 0;
    var which: u32 = 0;
    while (true) : (which += 1) {
        kernel.lock.hold();
        const region = regionOf(name, which) orelse {
            kernel.lock.release();
            return if (which == 0) -E.NOENT else 0;
        };
        const heal = of(region) orelse {
            kernel.lock.release();
            return -E.NOENT;
        };
        heal.hold();
        region.pin();
        kernel.lock.release();
        defer region.unpin();
        defer heal.put();
        const answer = heal.audit(wrong);
        if (answer != 0 or wrong.* != 0) return answer;
    }
}

fn audit(heal: *Heal, wrong: *u64) c_int {
    var group: u64 = 0;
    while (group < heal.groups) : (group += 1) {
        const parity = kernel.page.new() orelse return -E.NOMEM;
        defer kernel.page.put(parity);
        heal.owner().holdHeal();
        defer heal.owner().releaseHeal();
        switch (heal.at()) {
            .off, .building => return -E.NOENT,
            else => {},
        }
        if (heal.holds(group, parity) catch false) continue;
        wrong.* = group + 1;
        return 0;
    }
    return 0;
}

/// Which page of a region at an index a test destroys, as c/heal.c names
/// them (virtax_heal_places).
const Place = enum(u32) {
    /// The one its own layer holds.
    own = 0,
    /// The one a copy-up would copy: the highest layer's below its own.
    below = 1,
    /// The one its own layer has put away and keeps until the file has it.
    kept = 2,
    /// The one the machine would see at the safe step.
    safe = 3,
    /// The one the frozen step wrote.
    frozen = 4,
    /// The parity page of the group the index is the number of.
    parity = 5,
    /// The one that group has once the frozen step is safe.
    next_parity = 6,
    /// No page, but the sum kept of the safe one.
    sum = 7,
};

/// The page at a test's place, in memory and with bytes of its own: the zero
/// page is every machine's, and is never destroyed. With a reference of the
/// caller's. Under healing's lock and the index's bucket.
fn placed(region: *const Region, place: Place, index: u64) ?*kernel.Page {
    const chain = region.chain;
    const page = switch (place) {
        .own => kernel.store.get(chain.top().store, index),
        .below => chain.resident(index, chain.depth - 1),
        .kept => {
            const slot = Away.slotOf(kernel.store.entry(chain.top().store, index));
            return if (slot == 0) null else kernel.away.keptGet(slot - 1);
        },
        .sum => return null,
        .safe, .frozen, .parity, .next_parity => page: {
            const heal = of(region) orelse return null;
            if (place == .safe) break :page chain.resident(index, heal.safe_depth);
            if (place == .frozen) break :page kernel.store.get((heal.frozen() orelse return null).store, index);
            if (index >= heal.groups) return null;
            break :page if (place == .parity) heal.parity[index] else (heal.next[index] orelse return null).parity;
        },
    } orelse return null;
    if (page == kernel.page.zero()) return null;
    kernel.page.get(page);
    return page;
}

/// The region of the memory `name` that is `which` places from the one last
/// mapped into it. Under the module's lock.
fn regionOf(name: *const abi.Name, which: u32) ?*Region {
    const memory = Memory.find(name) orelse return null;
    var region = memory.regions;
    var left = which;
    while (region) |mapped| : (region = mapped.sibling) {
        if (left == 0) return mapped;
        left -= 1;
    }
    return null;
}

/// For the module's tests only (heal_hit, heal_change): destroys the page at
/// `place` and, when it is `marked`, takes it out of every mapping, so that the
/// next touch of it faults, as one of destroyed memory traps. -ENOENT where
/// there is no such region or page. Only the hooks call it: in a module built
/// without them nothing does, and it would destroy nothing (c/hooks.h).
export fn virtax_heal_hit_at(name: *const abi.Name, which: u32, place: u32, index: u64, marked: bool) callconv(.c) c_int {
    kernel.lock.hold();
    defer kernel.lock.release();
    const region = regionOf(name, which) orelse return -E.NOENT;
    if (index >= region.pages) return -E.INVAL;
    region.memory.?.holdHeal();
    defer region.memory.?.releaseHeal();
    if (place == @backingInt(Place.sum)) {
        const heal = of(region) orelse return -E.NOENT;
        heal.sums[index] ^= 1;
        return 0;
    }
    const bucket = Region.bucketOf(index);
    kernel.lock.holdBucket(region.table, bucket);
    const chain = region.chain;
    const page = placed(region, @fromBackingInt(place), index) orelse {
        kernel.lock.releaseBucket(region.table, bucket);
        return -E.NOENT;
    };
    defer kernel.page.put(page);
    // Unmapped first, or the machine would read what is written over it,
    // which destroyed memory never gives.
    if (marked) region.zap(index % region.pages, 1);
    const answer = kernel.hooks.destroy(page, marked);
    kernel.lock.releaseBucket(region.table, bucket);
    if (!marked) return answer;
    kernel.watch.frameLost(kernel.page.frame(page));
    for (chain.layers[0..chain.depth]) |layer| {
        if (kernel.store.get(layer.store, index) == page) losses.unmap(layer, index);
    }
    return answer;
}

/// For the module's tests only (heal_hit_stretch): destroys every page the host
/// has of `count` pages of the region from `first` on, in any layer above those
/// healing found, with healing's lock held from the first to the last.
/// `safe` is how many of them the safe step sees.
export fn virtax_heal_hit_stretch(name: *const abi.Name, which: u32, first: u64, count: u64, safe: *u64) callconv(.c) c_int {
    kernel.lock.hold();
    defer kernel.lock.release();
    const region = regionOf(name, which) orelse return -E.NOENT;
    if (first >= region.pages or count > region.pages - first) return -E.INVAL;
    region.memory.?.holdHeal();
    defer region.memory.?.releaseHeal();
    if (of(region) == null) return -E.NOENT;
    safe.* = 0;
    for (first..first + count) |index| {
        const bucket = Region.bucketOf(index);
        kernel.lock.holdBucket(region.table, bucket);
        region.zap(index, 1);
        for ([_]Place{ .safe, .frozen, .own }) |place| {
            const page = placed(region, place, index) orelse continue;
            kernel.hooks.wipe(page);
            kernel.watch.frameLost(kernel.page.frame(page));
            kernel.page.put(page);
            if (place == .safe) safe.* += 1;
        }
        kernel.lock.releaseBucket(region.table, bucket);
    }
    return 0;
}

/// For the module's tests only (heal_hit_layer), as `virtax_heal_hit_at` is:
/// destroys a page of a layer no region lies on, which none has mapped.
export fn virtax_heal_hit_layer(name: *const abi.Name, index: u64) callconv(.c) c_int {
    kernel.lock.hold();
    defer kernel.lock.release();
    const layer = Layer.find(name) orelse return -E.NOENT;
    if (layer.under != 0) return -E.BUSY;
    const page = kernel.store.getRef(layer.store, index) orelse return -E.NOENT;
    defer kernel.page.put(page);
    return kernel.hooks.destroy(page, true);
}
