//! The steps a healing memory goes on in. The step the machine writes in is
//! frozen while the machine stands still, and made safe while it writes in the
//! next: each page the step wrote is taken into the parity of its group, in
//! pages beside those there now, and once every one is, the new parity and the
//! step's layer are switched in as safe in one hold of healing's lock. Until
//! then what was safe before is safe still, with the parity it had.
//!
//! What is above the safe step can be given up: the memory goes back to that
//! step by dropping the layers above it.
//!
//! The regions of a memory are one machine's, and go together: a step is
//! frozen in all of them or in none, made safe in all or in none, and gone back
//! from in all or in none.

const std = @import("std");
const abi = @import("abi.zig");
const freeze = @import("freeze.zig");
const kernel = @import("kernel.zig");
const losses = @import("losses.zig");
const merge = @import("merge.zig");
const names = @import("names.zig");
const Chain = @import("Chain.zig");
const Heal = @import("Heal.zig");
const Layer = @import("Layer.zig");
const Memory = @import("Memory.zig");
const Region = @import("Region.zig");

const E = kernel.E;

/// Freezes the step the machine writes in, and opens the next.
pub fn freezeOpen(memory: *Memory, call: *abi.Heal) c_int {
    kernel.hooks.healAllocates(true);
    defer kernel.hooks.healAllocates(false);
    // Only once merges after the steps before were given up: it holds the
    // machine up, which is better than not to go on.
    if (hasNoRoom(memory)) foldSafe(memory, 2);
    kernel.lock.hold();
    memory.holdHeal();
    const answer = freezeAll(memory, call);
    memory.releaseHeal();
    const gone = Layer.takeGone();
    kernel.lock.release();
    Layer.freeGone(gone);
    return answer;
}

/// Under the module's lock and healing's. Everything the freezes of all the
/// regions need is there before the first of them is frozen.
fn freezeAll(memory: *Memory, call: *abi.Heal) c_int {
    if (!Heal.goesOn(memory, call)) return 0;
    if (Heal.of(memory.regions.?).?.frozen() != null) {
        call.failure = .step_not_safe;
        return 0;
    }
    var region = memory.regions;
    while (region) |mapped| : (region = mapped.sibling) {
        const heal = Heal.of(mapped).?;
        heal.ready = freeze.prepare(mapped, names.freshHeal(heal.seed, &heal.layers_made)) catch |failure| {
            discardReady(memory);
            switch (failure) {
                error.OutOfMemory => return -E.NOMEM,
                error.TooDeep => call.failure = .too_deep,
            }
            return 0;
        };
    }
    region = memory.regions;
    while (region) |mapped| : (region = mapped.sibling) {
        const heal = Heal.of(mapped).?;
        const chain = heal.ready.?;
        heal.ready = null;
        chain.top().healing = true;
        freeze.install(mapped, chain);
        call.step = heal.step;
        heal.step += 1;
        heal.steps_made += 1;
    }
    return 0;
}

/// Whether a region has as many layers as it can, its last step safe.
fn hasNoRoom(memory: *Memory) bool {
    memory.holdHeal();
    defer memory.releaseHeal();
    if (Heal.standing(memory) != .on) return false;
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = mapped.sibling) {
        if (Heal.of(mapped).?.frozen() != null) return false;
        if (mapped.chain.depth == abi.most_layers) return true;
    }
    return false;
}

fn discardReady(memory: *Memory) void {
    var region = memory.regions;
    while (region) |mapped| : (region = mapped.sibling) {
        const heal = Heal.of(mapped).?;
        if (heal.ready) |chain| freeze.discard(chain);
        heal.ready = null;
    }
}

/// Makes the frozen step `call.step` safe, the machine running. A step that is
/// safe already is answered so. On a failure the step is frozen still, and can
/// be made safe again.
pub fn makeSafe(memory: *Memory, call: *abi.Heal) c_int {
    if (!begin(memory, call)) return 0;
    kernel.hooks.healAllocates(true);
    const answer = goThrough(memory, call);
    kernel.hooks.healAllocates(false);
    memory.holdHeal();
    defer memory.releaseHeal();
    memory.together.making_safe = false;
    memory.together.called_off = false;
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = mapped.sibling) {
        // None any more, once healing was turned off meanwhile.
        const heal = Heal.of(mapped) orelse continue;
        heal.dropNext();
        call.step = heal.safe_step;
    }
    return switch (answer catch |failure| return switch (failure) {
        error.Interrupted => -E.INTR,
        else => |unread| Layer.errno(unread),
    }) {
        .ended, .done => 0,
    };
}

/// Whether there is something to do, and this call is the one to do it.
fn begin(memory: *Memory, call: *abi.Heal) bool {
    memory.holdHeal();
    defer memory.releaseHeal();
    if (!Heal.goesOn(memory, call)) {
        if (call.failure == .none) call.step = Heal.of(memory.regions.?).?.safe_step;
        return false;
    }
    const heal = Heal.of(memory.regions.?).?;
    if (call.step == heal.safe_step) return false;
    if (!isFrozen(heal, call.step)) {
        call.failure = .not_healing;
        return false;
    }
    if (memory.together.making_safe) {
        call.failure = .step_not_safe;
        return false;
    }
    memory.together.making_safe = true;
    return true;
}

fn isFrozen(heal: *const Heal, step: u64) bool {
    return heal.frozen() != null and heal.step == step + 1;
}

const Error = Layer.Error || error{Interrupted};
/// `ended`: the call says why the step is not safe.
const End = enum { done, ended };

/// Whether the making safe of a step goes on. Under healing's lock.
fn stepGoesOn(memory: *const Memory, call: *abi.Heal) bool {
    if (memory.together.called_off) {
        call.answer = .called_off;
        return false;
    }
    return Heal.goesOn(memory, call);
}

fn goThrough(memory: *Memory, call: *abi.Heal) Error!End {
    while (true) {
        var region = @atomicLoad(?*Region, &memory.regions, .acquire);
        while (region) |mapped| : (region = mapped.sibling) {
            var at: u64 = 0;
            while (true) {
                if (kernel.away.dying()) return error.Interrupted;
                switch (try gather(memory, mapped, &at, call)) {
                    .more => {},
                    .all => break,
                    .ended => return .ended,
                    .lost => |index| switch (try losses.healPage(mapped, index, .safe)) {
                        .whole, .healed => {},
                        // The next look at the memory says it.
                        .back, .stopped, .off => {},
                    },
                }
                kernel.hooks.holdHealSafeRead();
                kernel.page.resched();
            }
        }
        kernel.hooks.holdHealSwitch();
        switch (switchIn(memory, call)) {
            .done => {
                foldSafe(memory, most_folded);
                return .done;
            },
            .ended => return .ended,
            .again => {},
        }
    }
}

const Gathered = union(enum) {
    more,
    /// Every group the step wrote is made as it will be.
    all,
    ended,
    /// A safe page the step wrote anew is lost, and is to be made again first.
    lost: u64,
};

/// How many pages of groups gone through already are passed over in one hold
/// of healing's lock.
const most_passed = 64;

/// Makes the next group the frozen step wrote as it will be once the step is
/// safe, `at` going on from page to page of the step.
fn gather(memory: *Memory, region: *Region, at: *u64, call: *abi.Heal) Error!Gathered {
    memory.holdHeal();
    defer memory.releaseHeal();
    if (!stepGoesOn(memory, call)) return .ended;
    const heal = Heal.of(region).?;
    if (!isFrozen(heal, call.step)) {
        call.failure = .not_healing;
        return .ended;
    }
    const layer = heal.frozen().?;
    var passed: u32 = 0;
    while (kernel.store.next(layer.store, at)) : (at.* += 1) {
        const group = heal.groupOf(at.*);
        if (heal.next[group] == null) {
            var lost: u64 = 0;
            call.pages += makeNext(heal, layer, group, &lost) catch |failure| switch (failure) {
                error.Lost => return .{ .lost = lost },
                // Said by the next look at how the memory stands.
                error.Ended => return .more,
                else => |other| return other,
            };
            return .more;
        }
        passed += 1;
        if (passed == most_passed) return .more;
    }
    return .all;
}

/// Makes group `group` as it is with the pages the frozen step wrote in it: its
/// parity is what it was, with each such page's safe bytes taken out and its
/// new ones put in. Each page is read into one of healing's own first, and
/// the safe ones, the parity among them, are used only once they are found to
/// be what their sums are of: a page that changed unseen would else be made
/// part of the parity, and could not be told from it again. How many pages the
/// step wrote in it.
fn makeNext(heal: *Heal, layer: *Layer, group: u64, lost: *u64) (Layer.Error || error{Ended})!u64 {
    const had = heal.parityInto(group, heal.scratch) catch had: {
        if (!try losses.remakeParity(heal, group)) return error.Ended;
        break :had heal.parityInto(group, heal.scratch) catch return error.Unreadable;
    };
    const next = kernel.heap.make(Heal.Next) orelse return error.OutOfMemory;
    errdefer kernel.heap.free(next);
    const parity = try heal.spared();
    errdefer heal.dropSpare();
    next.* = .{ .parity = null, .parity_sum = 0, .sums = @splat(0) };
    if (had) kernel.heal.combine(parity, heal.scratch);
    var pages: u64 = 0;
    for (&next.sums, 0..) |*sum, member| {
        const index = group + member * heal.groups;
        if (index >= heal.region.pages) break;
        const page = kernel.store.get(layer.store, index) orelse continue;
        if (!kernel.heal.read(heal.second, page)) {
            losses.takeOut(heal, index, layer);
            return error.Ended;
        }
        const was = heal.safely(index, heal.scratch) catch |failure| {
            lost.* = index;
            return failure;
        };
        if (was) kernel.heal.combine(parity, heal.scratch);
        kernel.heal.combine(parity, heal.second);
        sum.* = kernel.heal.sum(heal.second, heal.seed);
        pages += 1;
    }
    if (!kernel.page.isZero(parity)) {
        kernel.heal.tag(parity, Heal.parity_tag + group);
        next.parity_sum = kernel.heal.sum(parity, heal.seed);
        next.parity = parity;
        heal.spare = null;
    }
    heal.next[group] = next;
    return pages;
}

/// The one place where what is safe moves on. How the memory stands is looked
/// at again: a page of the step may have been lost, and taken out, since it was
/// read, or the memory gone back from it. `again` when a page of the new parity
/// was lost, and its group is to be gone through again.
fn switchIn(memory: *Memory, call: *abi.Heal) enum { done, ended, again } {
    memory.holdHeal();
    defer memory.releaseHeal();
    if (!stepGoesOn(memory, call)) return .ended;
    var again = false;
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = mapped.sibling) {
        const heal = Heal.of(mapped).?;
        if (!isFrozen(heal, call.step)) {
            call.failure = .not_healing;
            return .ended;
        }
        again = again or heal.again;
        heal.again = false;
    }
    if (again) return .again;
    region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = mapped.sibling) {
        const heal = Heal.of(mapped).?;
        for (0..heal.groups) |group| {
            takeNext(heal, group);
            // Waited for by the few that need this lock, never by the machine.
            if (group % most_passed == most_passed - 1) kernel.page.resched();
        }
        heal.safe_depth += 1;
        heal.safe_step = call.step;
        heal.steps_safe += 1;
        heal.moveTo(.on);
    }
    return .done;
}

/// Gives the group the parity and the sums made for it.
fn takeNext(heal: *Heal, group: u64) void {
    const next = heal.next[group] orelse return;
    if (heal.parity[group]) |page| {
        // Lost and not found yet, it is no longer needed, and not given back.
        if (kernel.heal.bad(page)) losses.retire(page) else kernel.page.put(page);
        heal.parity_pages -= 1;
    }
    if (next.parity != null) heal.parity_pages += 1;
    heal.parity[group] = next.parity;
    heal.parity_sums[group] = next.parity_sum;
    next.parity = null;
    for (next.sums, 0..) |sum, member| {
        if (sum != 0) heal.sums[group + member * heal.groups] = sum;
    }
    heal.dropNextOf(group);
}

/// Takes the memory back to its safe step `call.step`: every byte is again what
/// it was when that step was frozen, and the next open step is empty. Nothing
/// may write the memory meanwhile, neither its machine nor a device: such a
/// write may be lost. The making safe of a step is called off; a merge of safe
/// layers under way is given up. On a failure the regions have the layers they
/// had, and the call can be made again.
pub fn goBack(memory: *Memory, call: *abi.Heal) c_int {
    kernel.hooks.healAllocates(true);
    kernel.lock.hold();
    memory.holdHeal();
    const failed = backAll(memory, call);
    const went = failed == 0 and call.failure == .none and call.answer == .done;
    memory.releaseHeal();
    const discarded = Layer.takeGone();
    kernel.lock.release();
    kernel.hooks.healAllocates(false);
    Layer.freeGone(discarded);
    if (!went) return failed;
    kernel.hooks.holdHealBack();
    // Only now, that every fault finds the safe layers: a page unmapped before
    // could be mapped again from the layer dropped.
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = mapped.sibling) {
        // The healing stays while the memory goes back (Heal.waitForBack).
        const heal = Heal.of(mapped).?;
        const dropped = heal.dropped.?;
        for (dropped.layers[0..dropped.depth]) |layer| {
            dropAllBad(heal, layer);
            call.pages += unmapAll(mapped, layer);
        }
    }
    kernel.lock.hold();
    memory.holdHeal();
    region = memory.regions;
    while (region) |mapped| : (region = mapped.sibling) letGo(Heal.of(mapped).?);
    memory.together.going_back = false;
    memory.releaseHeal();
    const gone = Layer.takeGone();
    kernel.lock.release();
    Layer.freeGone(gone);
    return 0;
}

/// Gives every region a chain of its safe layers and an empty one on top, or
/// none of them. Under the module's lock and healing's.
fn backAll(memory: *Memory, call: *abi.Heal) c_int {
    // Not while it is being turned on or off, which holds neither lock throughout.
    const standing = if (memory.healing == .on) Heal.standing(memory) else .off;
    switch (standing) {
        // Until a step is safe there is none to go back to.
        .off, .building, .built => {
            call.failure = .not_healing;
            return 0;
        },
        .on, .back, .stopped => {},
    }
    const safe_step = Heal.of(memory.regions.?).?.safe_step;
    if (standing == .stopped) {
        call.answer = .stopped;
        call.step = safe_step;
        return 0;
    }
    if (call.step != safe_step or memory.together.going_back) {
        call.failure = .step_not_safe;
        return 0;
    }
    // Before anything that can fail, so that what is safe does not move on
    // before the call is made again. What that call has made it lets go of.
    if (memory.together.making_safe) memory.together.called_off = true;
    var region = memory.regions;
    while (region) |mapped| : (region = mapped.sibling) {
        const heal = Heal.of(mapped).?;
        heal.ready = freeze.prepareOver(mapped, heal.safe_depth, names.freshHeal(heal.seed, &heal.layers_made)) catch {
            discardReady(memory);
            return -E.NOMEM;
        };
    }
    region = memory.regions;
    while (region) |mapped| : (region = mapped.sibling) {
        const heal = Heal.of(mapped).?;
        const old = mapped.chain;
        const chain = heal.ready.?;
        heal.ready = null;
        chain.top().healing = true;
        @atomicStore(*Chain, &mapped.chain, chain, .release);
        freeze.waitForFaults(mapped);
        // No one uses the old chain any more: it keeps the layers dropped.
        old.depth -= heal.safe_depth;
        std.mem.copyForwards(*Layer, old.layers[0..old.depth], old.layers[heal.safe_depth..][0..old.depth]);
        heal.dropped = old;
        heal.step = safe_step + 1;
        // A merge that is gathering is given up.
        heal.swaps += 1;
    }
    // Only once no read that found a page of the old chains is still to look.
    @atomicStore(bool, &memory.together.must_back, false, .release);
    memory.together.going_back = true;
    memory.together.stepped_back += 1;
    return 0;
}

/// Keeps the frames of the layer that the kernel has marked out of use, as many
/// pages of it looked at in one hold of healing's lock as in a look at every page.
fn dropAllBad(heal: *Heal, layer: *Layer) void {
    const memory = heal.owner();
    var from: u64 = 0;
    while (from < heal.region.pages) : (from += losses.walk_pages) {
        memory.holdHeal();
        losses.dropBad(heal, layer, from, @min(from + losses.walk_pages, heal.region.pages));
        memory.releaseHeal();
        kernel.page.resched();
    }
}

/// Unmaps every page the layer has, which the region no longer sees, a run of
/// pages of one bucket at a time, and has `written` tell each. How many.
pub fn unmapAll(region: *Region, layer: *Layer) u64 {
    var pages: u64 = 0;
    var index: u64 = 0;
    while (kernel.store.next(layer.store, &index)) {
        const bucket = Region.bucketOf(index);
        const last = @min((index | 63) + 1, region.pages);
        kernel.lock.holdBucket(region.table, bucket);
        var end = index + 1;
        while (end < last and kernel.store.get(layer.store, end) != null) end += 1;
        region.zap(index, end - index);
        for (index..end) |at| region.markReleased(at);
        kernel.lock.releaseBucket(region.table, bucket);
        pages += end - index;
        index = end;
        kernel.page.resched();
    }
    return pages;
}

/// Lets go of the layers the region dropped. Under the module's lock and
/// healing's.
fn letGo(heal: *Heal) void {
    const dropped = heal.dropped.?;
    heal.dropped = null;
    for (dropped.layers[0..dropped.depth]) |layer| {
        layer.under -= 1;
        layer.putLater();
        layer.unlistLater();
    }
    freeze.retire(dropped);
}

/// How many safe layers of healing's a region gathers before they are merged
/// into one, the last merged being one of them.
const most_folded = 8;

/// Merges the layers of safe steps of each region that has `least` of them into
/// one, the machine running. It changes no byte, nor which page is seen, and so
/// neither parity nor sums. One that cannot be made now is given up, and
/// counted: the steps are safe without it, and it is tried again after the next.
fn foldSafe(memory: *Memory, least: u32) void {
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = mapped.sibling) {
        var folding: Folding = undefined;
        const from = kernel.watch.now();
        if (!folding.begin(mapped, least)) continue;
        const folded = folding.finish();
        folding.end();
        memory.holdHeal();
        defer memory.releaseHeal();
        const together = &memory.together;
        if (folded) {
            together.fold_us_max = @max(together.fold_us_max, kernel.watch.now() - from);
        } else {
            together.folds_given_up += 1;
        }
    }
}

/// A merge of the lowest safe layers of healing's in a region, as a merge of
/// any layers is made (control.mergeApart): their pages are gathered with no
/// lock held, as there are as many as the machine wrote, and the merged layer
/// is put in their place under the module's lock and healing's.
const Folding = struct {
    region: *Region,
    heal: *Heal,
    /// As they were when it began, for what is gathered to be right still.
    layers: [most_folded]*Layer,
    count: u32,
    swaps: u64,

    /// False where there are not `least` to be merged.
    fn begin(folding: *Folding, region: *Region, least: u32) bool {
        const memory = region.memory.?;
        memory.holdHeal();
        defer memory.releaseHeal();
        const heal = Heal.of(region) orelse return false;
        const lowest = heal.before.depth;
        if (heal.at() != .on or heal.safe_depth < lowest + least) return false;
        folding.* = .{
            .region = region,
            .heal = heal,
            .layers = undefined,
            .count = @min(most_folded, heal.safe_depth - lowest),
            .swaps = heal.swaps,
        };
        heal.hold();
        for (folding.merged(), region.chain.layers[lowest..][0..folding.count]) |*held, layer| {
            layer.hold();
            held.* = layer;
        }
        return true;
    }

    /// With no lock held: a layer let go of here may be freed.
    fn end(folding: *Folding) void {
        for (folding.merged()) |layer| layer.put();
        folding.heal.put();
    }

    fn merged(folding: *Folding) []*Layer {
        return folding.layers[0..folding.count];
    }

    /// Whether the layers are merged; if not, all is as it was.
    fn finish(folding: *Folding) bool {
        const heal = folding.heal;
        kernel.lock.hold();
        const name = names.freshHeal(heal.seed, &heal.layers_made);
        kernel.lock.release();
        const into = Layer.make(name, .shared, .kept, folding.region.pages) orelse return false;
        into.healing = true;
        // Nothing is put away while a memory heals: never stopped by that.
        const gathered = merge.gatherApart(into, folding.merged()) catch false;
        kernel.hooks.holdHealFold();
        kernel.lock.hold();
        heal.owner().holdHeal();
        const placed = gathered and folding.stands() and folding.place(into);
        heal.owner().releaseHeal();
        const gone = Layer.takeGone();
        kernel.lock.release();
        Layer.freeGone(gone);
        // On no chain and not listed: its pages are let go of, with no lock held.
        if (!placed) into.put();
        return placed;
    }

    /// Whether what was gathered is what the layers have now: they are where
    /// they were, still safe, and no page of them was replaced meanwhile. The
    /// old page of one that was is in what was gathered. Under healing's lock.
    fn stands(folding: *Folding) bool {
        const heal = folding.heal;
        if (heal.at() != .on or heal.swaps != folding.swaps) return false;
        const lowest = heal.before.depth;
        if (heal.safe_depth < lowest + folding.count) return false;
        for (folding.merged(), heal.region.chain.layers[lowest..][0..folding.count]) |layer, there| {
            if (layer != there) return false;
        }
        return true;
    }

    /// Under the module's lock and healing's.
    fn place(folding: *Folding, into: *Layer) bool {
        const heal = folding.heal;
        merge.place(folding.region, heal.before.depth, folding.count, into, true) catch return false;
        // The merged layer is one, where each of them was one.
        heal.safe_depth -= folding.count - 1;
        // Nobody knows healing's layers but the region that had them.
        for (folding.merged()) |layer| layer.unlistLater();
        return true;
    }
};
