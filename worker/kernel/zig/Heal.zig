//! Healing: a region's memory with parity over it, so that a page whose
//! memory is destroyed can be rebuilt from others.
//!
//! Turning healing on freezes the region: the layer that was its own (the
//! one the worker knows) and all below it are the safe layers from then on,
//! and the machine writes into a layer of healing's on top. The safe pages
//! are taken in groups of up to eight: each group has a parity page, the
//! exclusive or of its members, and each page a sum. Turning healing off
//! moves the pages of healing's layers into the layer the worker knew and
//! puts the region's chain back as it was.
//!
//! The order the locks are taken in: the module's lock, then the healing of
//! one region (`lock`), then one bucket of that region, then the kernel's
//! own. A fault holds its bucket when it finds that it must wait for
//! healing, and lets it go first. No page is looped over under the module's
//! lock, but for what a freeze does, and nothing is copied to or from the
//! caller under any of them.

const std = @import("std");
const abi = @import("abi.zig");
const freeze = @import("freeze.zig");
const kernel = @import("kernel.zig");
const names = @import("names.zig");
const Away = @import("Away.zig");
const Chain = @import("Chain.zig");
const Layer = @import("Layer.zig");
const Memory = @import("Memory.zig");
const Region = @import("Region.zig");

const Heal = @This();

const E = kernel.E;

/// How many pages of a region share a parity page, at most.
const members = 8;

region: *Region,
lock: *kernel.Mutex,
/// The region's reference, and one of each call at work on this.
refs: u32,
/// `building`, then `built`, then `off`: moved on under `lock`, but for
/// `stopped`, which a fault that finds a page lost moves it to from `built`.
state: abi.HealState,
/// 1 from when healing is being turned off: every fault on the region waits
/// until the pages are back in the layer the worker knew.
settling: u32,
/// The region's chain as the worker knows it, its own layer the last. The
/// region has it again once healing is off, so that turning healing off
/// allocates nothing and cannot fail; its healing chain is then here
/// instead, to be freed.
before: *Chain,
/// How many layers of the region's chain, from the lowest, are safe.
safe_depth: u32,
/// The step the machine writes in: 0 until parity is built, then 1.
step: u64,
/// Drawn when healing is turned on: the seed of every sum, and part of the
/// name of every layer of healing's.
seed: u64,
/// The layers of healing's named so far: the count in such a name.
layers_made: u64,
groups: u64,
/// How many groups, from the first, have their parity and sums.
groups_built: u64,
/// Of each page the sum of its safe bytes, or 0 where it reads as zeros and
/// no layer has bytes for it. The three arrays after it are of the same
/// allocation.
sums: [*]u64,
/// Of each group its parity page, or null where that would be all zeros.
parity: [*]?*kernel.Page,
parity_sums: [*]u64,
/// The pages found lost, a bit each, so that each is counted once.
lost: [*]u64,
/// Where a safe page is copied to be read, under `lock`.
scratch: *kernel.Page,
/// A page of zeros for the next group's parity, kept from a group that
/// needed none. Under `lock`.
spare: ?*kernel.Page,
/// Signalled when a page is found lost.
wake: ?*kernel.Wake,
parity_pages: u64,
hits_found: u64,
last_bad_frame: u64,
last_bad_index: u64,

/// The tag of a group's parity page is its group with this bit; a machine's
/// page has its index plus one.
const parity_tag: u64 = 1 << 63;

fn make(region: *Region, wake: c_int, failed: *c_int) ?*Heal {
    failed.* = -E.NOMEM;
    const groups = (region.pages + members - 1) / members;
    const heal = kernel.heap.make(Heal) orelse return null;
    const before = kernel.heap.make(Chain) orelse {
        kernel.heap.free(heal);
        return null;
    };
    heal.* = .{
        .region = region,
        .lock = undefined,
        .refs = 1,
        .state = .building,
        .settling = 0,
        .before = before,
        .safe_depth = 0,
        .step = 0,
        .seed = kernel.random(),
        .layers_made = 0,
        .groups = groups,
        .groups_built = 0,
        .sums = undefined,
        .parity = undefined,
        .parity_sums = undefined,
        .lost = undefined,
        .scratch = undefined,
        .spare = null,
        .wake = null,
        .parity_pages = 0,
        .hits_found = 0,
        .last_bad_frame = 0,
        .last_bad_index = 0,
    };
    if (heal.furnish(wake, failed)) return heal;
    kernel.heap.free(before);
    kernel.heap.free(heal);
    return null;
}

/// What a new healing holds beside itself; all of it let go of again when
/// some of it cannot be had, `failed` then saying why.
fn furnish(heal: *Heal, wake: c_int, failed: *c_int) bool {
    const pages = heal.region.pages;
    const words = kernel.heap.words(pages + 2 * heal.groups + heal.region.words) orelse return false;
    const scratch = kernel.page.new() orelse {
        kernel.heap.free(words);
        return false;
    };
    const lock = kernel.lock.newHeal() orelse {
        kernel.page.put(scratch);
        kernel.heap.free(words);
        return false;
    };
    failed.* = 0;
    const signalled = if (wake == no_wake) null else kernel.wake.get(wake, failed);
    if (failed.* != 0) {
        kernel.lock.freeHeal(lock);
        kernel.page.put(scratch);
        kernel.heap.free(words);
        return false;
    }
    heal.lock = lock;
    heal.sums = words;
    heal.parity_sums = words + pages;
    heal.parity = @ptrCast(words + pages + heal.groups);
    heal.lost = words + pages + 2 * heal.groups;
    heal.scratch = scratch;
    heal.wake = signalled;
    return true;
}

/// The caller of `heal_on` gives no eventfd.
const no_wake = -1;

fn hold(heal: *Heal) void {
    _ = @atomicRmw(u32, &heal.refs, .Add, 1, .monotonic);
}

fn put(heal: *Heal) void {
    if (@atomicRmw(u32, &heal.refs, .Sub, 1, .acq_rel) != 1) return;
    for (heal.parity[0..heal.groups]) |parity| if (parity) |page| kernel.page.put(page);
    if (heal.spare) |page| kernel.page.put(page);
    if (heal.wake) |wake| kernel.wake.put(wake);
    kernel.page.put(heal.scratch);
    kernel.lock.freeHeal(heal.lock);
    kernel.heap.free(heal.sums);
    freeze.retire(heal.before);
    kernel.heap.free(heal);
}

fn at(heal: *const Heal) abi.HealState {
    return @atomicLoad(abi.HealState, &heal.state, .acquire);
}

fn move(heal: *Heal, from: abi.HealState, to: abi.HealState) void {
    _ = @cmpxchgStrong(abi.HealState, &heal.state, from, to, .acq_rel, .monotonic);
}

/// The healing of the region, or null. What it points at stays as long as
/// the caller holds one of the region's buckets, or the module's lock.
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

/// Has the page carry its index, so that its frame, once lost, says which
/// page it was. Under the page's bucket.
pub fn tag(region: *const Region, index: u64, page: *kernel.Page) void {
    if (of(region) == null or page == kernel.page.zero()) return;
    kernel.heal.tag(page, index + 1);
}

/// A fault found page `index` lost: counted once for each page, and
/// signalled. A page lost before every step can be gone back from is lost for
/// good. Under the page's bucket.
pub fn foundLost(region: *const Region, index: u64) void {
    const heal = of(region) orelse return;
    const bit = @as(u64, 1) << @intCast(index % 64);
    if (@atomicRmw(u64, &heal.lost[index / 64], .Or, bit, .acq_rel) & bit != 0) return;
    const chain = @atomicLoad(*Chain, &region.chain, .acquire);
    if (chain.resident(index, chain.depth)) |page| @atomicStore(u64, &heal.last_bad_frame, kernel.page.frame(page), .monotonic);
    @atomicStore(u64, &heal.last_bad_index, index, .monotonic);
    _ = @atomicRmw(u64, &heal.hits_found, .Add, 1, .acq_rel);
    // Counted before the state is looked at, as `finish` moves the state
    // before it looks at the count: one of the two stops it.
    heal.move(.built, .stopped);
    if (heal.wake) |wake| kernel.wake.signal(wake);
}

/// The safe bytes of page `index` in `into`; false where it reads as zeros
/// and no layer has a page for it. Looked for as a fault looks, but only in
/// the safe layers, and nothing is brought back nor kept. Under `lock`, which
/// keeps the region's chain; the safe layers are frozen, so of a page only
/// where it is kept changes.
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
    }
    return false;
}

/// The page to gather the next group's parity in, all zeros.
fn spared(heal: *Heal) error{OutOfMemory}!*kernel.Page {
    if (heal.spare == null) heal.spare = kernel.page.new() orelse return error.OutOfMemory;
    return heal.spare.?;
}

/// Reads the members of group `group`, each a page apart by as many as there
/// are groups: a stretch of memory lost at once then costs a group one page.
/// Records their sums and makes their parity. Under `lock`. A failure leaves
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
    _ = @atomicRmw(u64, &heal.parity_pages, .Add, 1, .monotonic);
}

/// Builds the region's parity and sums, a group at a time under `lock`, while
/// its machine runs on: what it writes goes to the layer on top, which this
/// does not read. Two callers share the work. Ends early, with nothing said,
/// when healing is turned off meanwhile.
fn build(heal: *Heal) (Layer.Error || error{Interrupted})!void {
    while (true) {
        if (kernel.away.dying()) return error.Interrupted;
        {
            kernel.lock.holdHeal(heal.lock);
            defer kernel.lock.releaseHeal(heal.lock);
            if (heal.at() != .building) return;
            if (heal.groups_built == heal.groups) return heal.finish();
            try heal.buildGroup(heal.groups_built);
            heal.groups_built += 1;
        }
        kernel.page.resched();
    }
}

/// Every group has its parity: the first step is open. A page the machine
/// had written since healing was turned on may be lost already. Under `lock`.
fn finish(heal: *Heal) void {
    @atomicStore(u64, &heal.step, 1, .monotonic);
    heal.move(.building, .built);
    if (@atomicLoad(u64, &heal.hits_found, .acquire) != 0) heal.move(.built, .stopped);
}

/// Freezes the region for healing: what was its own layer is safe from here
/// on. Under the module's lock. On a failure the region is as it was.
fn enter(heal: *Heal) c_int {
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

/// Turns the healing of the region off, its machine running: the pages of
/// healing's layers become the layer's the worker knew, none copied, and that
/// layer the region's own again. Every fault on the region waits meanwhile
/// (`settles`). Called once for each region of a memory `claimOff` claimed.
/// How many pages were moved.
fn leave(heal: *Heal) u64 {
    const region = heal.region;
    const depth = heal.before.depth;
    const own = heal.before.top();
    var moved: u64 = 0;
    {
        // From here on no call reads the safe layers: each looks at the state
        // under this lock first.
        kernel.lock.holdHeal(heal.lock);
        defer kernel.lock.releaseHeal(heal.lock);
        @atomicStore(abi.HealState, &heal.state, .off, .release);
        @atomicStore(u32, &heal.settling, 1, .release);
        freeze.waitForFaults(region);
        // The lowest first: of a page several have, the highest's stays.
        for (region.chain.layers[depth..region.chain.depth]) |layer| moved += heal.settle(layer, own);
    }
    kernel.hooks.holdHealOff();
    kernel.lock.hold();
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

/// Why the memory's healing may not be turned on now. Under the module's lock.
fn refused(memory: *Memory) abi.Failure {
    if (!kernel.heal.survives()) return .cannot_survive_bad_read;
    if (memory.isHealing()) return .healing;
    // Not sealed yet, a memory may still have pages laid into it from
    // outside, past what healing knows of.
    if (!memory.isSealed()) return .not_whole;
    if (Away.inUse()) return .put_away_in_use;
    var region = memory.regions;
    while (region) |mapped| : (region = mapped.sibling) {
        if (mapped.isWritten()) return .laying;
        if (mapped.chain.depth >= abi.most_layers) return .too_deep;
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
        _ = turnRegionsOff(memory);
        return failed;
    }
    memory.setHealing(.on);
    return 0;
}

fn turnRegionsOn(memory: *Memory, wake: c_int) c_int {
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = mapped.sibling) {
        var failed: c_int = 0;
        const heal = make(mapped, wake, &failed) orelse return failed;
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
fn turnRegionsOff(memory: *Memory) u64 {
    var moved: u64 = 0;
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = mapped.sibling) {
        // Only this call ends it: the claim keeps every other out.
        if (of(mapped)) |heal| moved += heal.leave();
    }
    memory.setHealing(.off);
    return moved;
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
                if (claimOff(memory, null, first)) _ = turnRegionsOff(memory);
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

/// Says what is known to be lost: a page lost before healing is on has
/// nothing to be rebuilt from, and the machine must stop. With none found
/// there is nothing this call is for yet.
fn dealNow(memory: *Memory, call: *abi.Heal) void {
    var counts = std.mem.zeroes(abi.HealCounts);
    count(memory, &counts);
    if (counts.hits_found == 0) {
        call.failure = .not_healing;
        return;
    }
    call.found = @truncate(counts.hits_found);
    call.answer = .stopped;
}

/// What healing has done to the memory, summed over its regions; its state is
/// the one furthest behind, but for a region that has stopped, which stops the
/// memory. Left as it is, all zeros, where the memory is not healing, or is
/// just being turned on or off.
fn count(memory: *Memory, counts: *abi.HealCounts) void {
    kernel.lock.hold();
    defer kernel.lock.release();
    if (memory.healing != .on) return;
    counts.state = .on;
    var region = memory.regions;
    while (region) |mapped| : (region = mapped.sibling) {
        const heal = of(mapped).?;
        const state = heal.at();
        if (state == .stopped) {
            counts.stopped = 1;
            counts.stop_reason = stopped_before_on;
        }
        counts.state = @fromBackingInt(@min(@backingInt(counts.state), @backingInt(state)));
        counts.step = @atomicLoad(u64, &heal.step, .monotonic);
        const hits = @atomicLoad(u64, &heal.hits_found, .acquire);
        counts.hits_found += hits;
        counts.before_on += hits;
        counts.parity_pages += @atomicLoad(u64, &heal.parity_pages, .monotonic);
        counts.heal_layers += mapped.chain.depth - heal.before.depth;
        if (hits == 0) continue;
        counts.last_bad_frame = @atomicLoad(u64, &heal.last_bad_frame, .monotonic);
        counts.last_bad_index = @atomicLoad(u64, &heal.last_bad_index, .monotonic);
    }
    if (counts.stopped != 0) counts.state = .stopped;
}

/// The reason abi.h gives the number 4: a page was lost before healing was on.
const stopped_before_on = 4;

/// A healing call on a taken memory (c/memory.c), its argument the module's
/// copy, `holder` the file it is made on. No step is made safe yet, so no
/// memory comes further than its parity built: the calls that go on from
/// there find it not at the point they are for.
export fn virtax_heal_ioctl(memory: *Memory, holder: *anyopaque, command: u32, argument: [*]u8) callconv(.c) c_int {
    if (command == abi.memory.heal_counts) {
        const counts: *abi.HealCounts = @ptrCast(@alignCast(argument));
        counts.* = std.mem.zeroes(abi.HealCounts);
        count(memory, counts);
        return 0;
    }
    const call: *abi.Heal = @ptrCast(@alignCast(argument));
    call.answer = .done;
    call.failure = .none;
    call.pages = 0;
    call.found = 0;
    switch (command) {
        abi.memory.heal_on => return turnOn(memory, holder, call),
        abi.memory.heal_build => return buildAll(memory, call),
        abi.memory.heal_now => dealNow(memory, call),
        abi.memory.heal_off => {
            if (claimOff(memory, null, null)) call.pages = turnRegionsOff(memory) else call.failure = .not_healing;
        },
        abi.memory.heal_step,
        abi.memory.heal_safe,
        abi.memory.heal_back,
        abi.memory.heal_patrol,
        => call.failure = .not_healing,
        else => return -E.NOTTY,
    }
    return 0;
}

/// The file `holder`, which has the memory taken, goes (c/memory.c): the
/// healing it turned on is turned off, so that the memory is left with the
/// layers the worker knew.
export fn virtax_heal_let_go(memory: *Memory, holder: *anyopaque) callconv(.c) void {
    if (claimOff(memory, holder, null)) _ = turnRegionsOff(memory);
}

/// Whether group `group` is as its members are: each has the tag and the sum
/// of its bytes, and their parity is theirs. Under `lock`.
fn holds(heal: *Heal, group: u64, parity: *kernel.Page) Layer.Error!bool {
    var index = group;
    while (index < heal.region.pages) : (index += heal.groups) {
        const bucket = Region.bucketOf(index);
        kernel.lock.holdBucket(heal.region.table, bucket);
        const page = heal.region.chain.resident(index, heal.safe_depth);
        const tagged = page == null or page == kernel.page.zero() or kernel.heal.tagOf(page.?) == index + 1;
        kernel.lock.releaseBucket(heal.region.table, bucket);
        if (!tagged) return false;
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
        kernel.lock.holdHeal(heal.lock);
        defer kernel.lock.releaseHeal(heal.lock);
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
};

/// The page of `chain` at a test's place, in memory and with bytes of its
/// own: the zero page is every machine's, and is never destroyed. With a
/// reference of the caller's. Under the index's bucket.
fn placed(chain: *const Chain, place: Place, index: u64) ?*kernel.Page {
    const page = switch (place) {
        .own => kernel.store.get(chain.top().store, index),
        .below => chain.resident(index, chain.depth - 1),
        .kept => {
            const slot = Away.slotOf(kernel.store.entry(chain.top().store, index));
            return if (slot == 0) null else kernel.away.keptGet(slot - 1);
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

/// For the module's tests only (heal_hit): destroys the page at `place` and
/// takes the index out of the region's mappings, so that the next touch of
/// it faults, as one of destroyed memory traps. -ENOENT where there is no
/// such region or page. Only the hook calls it: in a module built without
/// the hooks nothing does, and it would destroy nothing (c/hooks.h).
export fn virtax_heal_hit_at(name: *const abi.Name, which: u32, place: u32, index: u64) callconv(.c) c_int {
    kernel.lock.hold();
    const region = regionOf(name, which) orelse {
        kernel.lock.release();
        return -E.NOENT;
    };
    region.pin();
    kernel.lock.release();
    defer region.unpin();
    if (index >= region.pages) return -E.INVAL;
    const bucket = Region.bucketOf(index);
    kernel.lock.holdBucket(region.table, bucket);
    defer kernel.lock.releaseBucket(region.table, bucket);
    const chain = @atomicLoad(*Chain, &region.chain, .acquire);
    const page = placed(chain, @fromBackingInt(place), index) orelse return -E.NOENT;
    defer kernel.page.put(page);
    const answer = kernel.hooks.destroy(page);
    region.zap(index, 1);
    return answer;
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
    return kernel.hooks.destroy(page);
}
