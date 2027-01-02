//! What healing does about a page whose memory is destroyed, by where it lies:
//!
//! - a safe page, the one the machine sees at the safe step, is made again
//!   from its group: the exclusive or of the group's parity and of its other
//!   pages. Each of them, and the page made, must be what its sum is of. The new
//!   page takes the lost one's place in its layer, for every region over it;
//! - a page of the frozen step or the open one cannot be made again. It is
//!   taken out of its layer, so that the machine, which must go back to the
//!   safe step, sees that step's page there until it does;
//! - a parity page is made again from its group.
//!
//! When two of a group are lost there is nothing to make either from: healing
//! stops, and says so. A page is judged by what it holds: one whose frame is
//! not marked is lost all the same when its bytes are not those of its sum.

const std = @import("std");
const abi = @import("abi.zig");
const kernel = @import("kernel.zig");
const Chain = @import("Chain.zig");
const Heal = @import("Heal.zig");
const Layer = @import("Layer.zig");
const Memory = @import("Memory.zig");
const Region = @import("Region.zig");

/// How a page stands once healing has dealt with it.
pub const Outcome = enum {
    /// It was not lost, or is not any more.
    whole,
    /// It was made again.
    healed,
    /// It was above the safe step: the memory must go back to that.
    back,
    /// It is lost for good.
    stopped,
    /// The region does not heal, or is just being turned from it.
    off,
};

/// Which layers' page at an index is meant: the one the machine sees, or the
/// one it would see at the safe step.
pub const Within = enum { all, safe };

/// Deals with page `index` of the region, found lost by who calls. It is looked
/// at again under healing's lock: another may have dealt with it meanwhile.
/// Called with no lock held, the region kept by its caller. The page is made
/// with only healing's lock held, and takes the lost one's place under the
/// module's too, which keeps the list of the regions that have it mapped.
pub fn healPage(region: *Region, index: u64, within: Within) Layer.Error!Outcome {
    const memory = region.memory orelse return .off;
    while (true) {
        const remade = remade: {
            memory.holdHeal();
            defer memory.releaseHeal();
            switch (try look(region, index, within)) {
                .ended => |outcome| return outcome,
                .remade => |remade| break :remade remade,
            }
        };
        kernel.hooks.holdHealRebuilt();
        if (replace(memory, region, index, remade)) return .healed;
    }
}

const Remade = struct {
    /// Held, so that no other page has its address meanwhile.
    lost: *kernel.Page,
    page: *kernel.Page,
    sum: u64,
};

const Looked = union(enum) { ended: Outcome, remade: Remade };

/// Under healing's lock.
fn look(region: *Region, index: u64, within: Within) Layer.Error!Looked {
    const heal = Heal.of(region) orelse return .{ .ended = .off };
    switch (heal.at()) {
        .off => return .{ .ended = .off },
        .on => {},
        // No step to go back to yet, or none any more.
        .building, .built, .stopped => {
            heal.leftLost(index);
            return .{ .ended = .stopped };
        },
    }
    const chain = region.chain;
    const depth = if (within == .safe) heal.safe_depth else chain.depth;
    const seen = chain.resident(index, depth);
    if (seen) |page| if (page != kernel.page.zero()) {
        const level = levelOf(chain, index, page).?;
        if (level >= heal.safe_depth) {
            if (kernel.heal.read(heal.scratch, page)) return .{ .ended = .whole };
            takeOut(heal, index, chain.layers[level]);
            return .{ .ended = .back };
        }
    };
    if (heal.safely(index, heal.scratch)) |has| {
        if (has or !kernel.heal.bad(kernel.page.zero())) return .{ .ended = .whole };
        // The page of zeros every machine shares: there is no other.
        heal.lostZero();
        return .{ .ended = .stopped };
    } else |failure| if (failure != error.Lost) return failure;
    // A page only a layer's file has is no memory of the module's to replace.
    const page = seen orelse return error.Unreadable;
    if (page == kernel.page.zero()) return error.Unreadable;
    const made = try remake(heal, index) orelse return .{ .ended = .stopped };
    kernel.page.get(page);
    return .{ .remade = .{ .lost = page, .page = made, .sum = heal.sums[index] } };
}

/// The highest layer of the chain that has this very page at `index`.
fn levelOf(chain: *const Chain, index: u64, page: *kernel.Page) ?u32 {
    var level = chain.depth;
    while (level > 0) {
        level -= 1;
        if (kernel.store.get(chain.layers[level].store, index) == page) return level;
    }
    return null;
}

/// Page `index` made again from its group, or null, healing then stopped, when
/// another of the group is lost too. Under healing's lock.
fn remake(heal: *Heal, index: u64) error{OutOfMemory}!?*kernel.Page {
    const group = heal.groupOf(index);
    const page = try heal.spared();
    _ = heal.parityInto(group, page) catch {
        heal.foundLost(group, heal.parity[group].?);
        return giveUp(heal, index, .page_and_parity);
    };
    var other = group;
    while (other < heal.region.pages) : (other += heal.groups) {
        if (other == index) continue;
        const has = heal.safely(other, heal.scratch) catch {
            heal.leftLost(other);
            return giveUp(heal, index, .two_of_a_group);
        };
        if (has) kernel.heal.combine(page, heal.scratch);
    }
    // Every other is right, so it is the sum of this one that is not: what is
    // made cannot be told from what was there, and is never put in its place.
    if (kernel.heal.sum(page, heal.seed) != heal.sums[index]) return giveUp(heal, index, .page_and_parity);
    kernel.heal.tag(page, index + 1);
    heal.spare = null;
    return page;
}

fn giveUp(heal: *Heal, index: u64, reason: Heal.Reason) ?*kernel.Page {
    heal.dropSpare();
    heal.leftLost(index);
    heal.stop(reason);
    return null;
}

/// Puts the page made again in the lost one's place and takes that out of
/// every mapping; false, the page made given up, when the lost one is not what
/// the safe step has there any more.
fn replace(memory: *Memory, region: *Region, index: u64, remade: Remade) bool {
    const replaced = replaced: {
        kernel.lock.hold();
        defer kernel.lock.release();
        memory.holdHeal();
        defer memory.releaseHeal();
        const heal = Heal.of(region) orelse break :replaced false;
        const chain = region.chain;
        if (heal.at() != .on or heal.sums[index] != remade.sum) break :replaced false;
        if (chain.resident(index, heal.safe_depth) != remade.lost) break :replaced false;
        const layer = chain.layers[levelOf(chain, index, remade.lost).?];
        if (!kernel.store.swap(layer.store, index, remade.lost, remade.page)) break :replaced false;
        heal.swaps += 1;
        unmap(layer, index);
        heal.foundLost(index, remade.lost);
        if (!kernel.heal.bad(remade.lost)) heal.silent += 1;
        heal.rebuilt += 1;
        retire(remade.lost);
        break :replaced true;
    };
    if (!replaced) kernel.page.put(remade.page);
    kernel.page.put(remade.lost);
    return replaced;
}

/// Takes page `index` of `layer` out of every mapping of every region over it,
/// each under its bucket. A fault or a read that found the page in the layer
/// before it was replaced holds the bucket until it has mapped it or taken a
/// reference of its own: none uses it without one once this returns. Under the
/// module's lock.
pub fn unmap(layer: *const Layer, index: u64) void {
    const bucket = Region.bucketOf(index);
    var region = Region.all;
    while (region) |over| : (region = over.next) {
        if (index >= over.pages) continue;
        if (std.mem.findScalar(*const Layer, over.chain.layers[0..over.chain.depth], layer) == null) continue;
        kernel.lock.holdBucket(over.table, bucket);
        over.zap(index, 1);
        kernel.lock.releaseBucket(over.table, bucket);
    }
}

/// Takes a lost page of the frozen step or the open one out of its layer,
/// which only this region has. The machine sees the page of the safe step
/// there from now on, and so must go back to that step. Before the first step
/// is safe there is none to go back to, and healing stops. Under healing's
/// lock.
pub fn takeOut(heal: *Heal, index: u64, layer: *Layer) void {
    if (heal.at() != .on) return heal.leftLost(index);
    // First, so that a read that finds the page gone finds this said.
    @atomicStore(bool, &heal.owner().together.must_back, true, .release);
    drop(heal, index, layer);
    heal.signal();
}

/// Takes a lost page out of a layer which only this region has, and out of the
/// region's mappings. Under healing's lock.
fn drop(heal: *Heal, index: u64, layer: *Layer) void {
    const bucket = Region.bucketOf(index);
    kernel.lock.holdBucket(heal.region.table, bucket);
    const taken = kernel.store.take(layer.store, index);
    heal.swaps += 1;
    heal.region.zap(index, 1);
    // Whoever reads the region in rounds may have read the page lost.
    heal.region.markReleased(index);
    kernel.lock.releaseBucket(heal.region.table, bucket);
    if (taken) |page| {
        heal.foundLost(index, page);
        retire(page);
    }
}

/// Takes the pages from `from` to `to` whose frames are marked out of a layer
/// which is let go of, so that the kernel does not get them back with it. Under
/// healing's lock.
pub fn dropBad(heal: *Heal, layer: *Layer, from: u64, to: u64) void {
    var index = from;
    while (index < to and kernel.store.nextBad(layer.store, &index, to)) : (index += 1) drop(heal, index, layer);
}

/// Makes the group's parity page again from its members, the one there being
/// lost: false when a member is lost too, healing then stopped. Under
/// healing's lock.
pub fn remakeParity(heal: *Heal, group: u64) error{OutOfMemory}!bool {
    const lost = heal.parity[group].?;
    if (heal.at() != .on) {
        heal.foundLost(group, lost);
        heal.stop(.before_on);
        return false;
    }
    const parity = try heal.spared();
    var index = group;
    while (index < heal.region.pages) : (index += heal.groups) {
        const has = heal.safely(index, heal.scratch) catch {
            heal.foundLost(group, lost);
            _ = giveUp(heal, index, .page_and_parity);
            return false;
        };
        if (has) kernel.heal.combine(parity, heal.scratch);
    }
    kernel.heal.tag(parity, Heal.parity_tag + group);
    heal.parity_sums[group] = kernel.heal.sum(parity, heal.seed);
    heal.parity[group] = parity;
    heal.spare = null;
    heal.foundLost(group, lost);
    if (!kernel.heal.bad(lost)) heal.silent += 1;
    heal.parity_made += 1;
    retire(lost);
    return true;
}

/// Finds what is lost of the memory and heals it: the frames the kernel said
/// are lost since the last call; and, where it said none, or more than were
/// kept, every page of the memory's whose frame is marked.
pub fn healNow(memory: *Memory, call: *abi.Heal) c_int {
    findAndHeal(memory, call) catch |failure| return switch (failure) {
        error.Interrupted => -kernel.E.INTR,
        else => |unread| Layer.errno(unread),
    };
    memory.holdHeal();
    defer memory.releaseHeal();
    _ = Heal.goesOn(memory, call);
    if (call.answer != .stopped) return 0;
    // Whichever call or access found them.
    call.found = 0;
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = mapped.sibling) call.found += @intCast(Heal.of(mapped).?.hits_found);
    return 0;
}

const Finding = Layer.Error || error{Interrupted};

/// Ends as soon as the memory must go back: that comes first, since the machine
/// is held until it has. What is not healed by then is kept for the next call.
fn findAndHeal(memory: *Memory, call: *abi.Heal) Finding!void {
    var told = false;
    while (!mustGoBack(memory)) {
        const frame = nextTold(memory) orelse break;
        told = true;
        try healFrame(memory, frame, call);
    } else return;
    if (told and !missed(memory)) return;
    const from = kernel.watch.now();
    try walk(memory, call);
    memory.holdHeal();
    defer memory.releaseHeal();
    if (Heal.standing(memory) == .back) return kernel.watch.miss(memory.together.watch.?);
    memory.together.walk_us_last = kernel.watch.now() - from;
}

fn mustGoBack(memory: *const Memory) bool {
    return @atomicLoad(bool, &memory.together.must_back, .acquire);
}

/// The next frame said to be lost, once parity is built: before, there is
/// nothing to do about it, and it is kept.
fn nextTold(memory: *Memory) ?u64 {
    memory.holdHeal();
    defer memory.releaseHeal();
    if (!isBuilt(memory)) return null;
    var frame: u64 = 0;
    return if (kernel.watch.next(memory.together.watch.?, &frame)) frame else null;
}

fn missed(memory: *Memory) bool {
    memory.holdHeal();
    defer memory.releaseHeal();
    return isBuilt(memory) and kernel.watch.missed(memory.together.watch.?);
}

/// While the memory goes back a frame lost may be of a layer it has dropped and
/// not gone through yet: it is kept until then. Under healing's lock.
fn isBuilt(memory: *const Memory) bool {
    if (memory.together.going_back) return false;
    return switch (Heal.standing(memory)) {
        .off, .building => false,
        .built, .on, .back, .stopped => true,
    };
}

/// Where a page of a region that heals lies.
const Place = union(enum) {
    page: struct { index: u64, level: u32 },
    /// A group's parity page, or the one it has once the frozen step is safe.
    parity: u64,
    next_parity: u64,
};

/// Whose the frame is says the number its page carries; that it is, that the
/// page is found there: a frame may carry any number, one of another memory's
/// page or what another owner of the frame left.
fn healFrame(memory: *Memory, frame: u64, call: *abi.Heal) Layer.Error!void {
    const page = kernel.watch.page(frame);
    const region, const index = found: {
        memory.holdHeal();
        defer memory.releaseHeal();
        var region = @atomicLoad(?*Region, &memory.regions, .acquire);
        while (region) |mapped| : (region = mapped.sibling) {
            const heal = Heal.of(mapped) orelse return;
            if (page == kernel.page.zero()) return heal.lostZero();
            const place = placeOf(heal, page orelse break) orelse continue;
            if (!try healThere(heal, place, page.?, call)) return;
            break :found .{ mapped, place.page.index };
        }
        // One this module took out of use is known already.
        if (page) |lost| if (kernel.heal.tagOf(lost) == retired_tag) return;
        call.not_ours += 1;
        memory.together.not_ours += 1;
        return;
    };
    _ = try healSeen(region, index, call);
}

/// Under healing's lock.
fn placeOf(heal: *const Heal, page: *kernel.Page) ?Place {
    const carried = kernel.heal.tagOf(page);
    if (carried == 0 or carried == retired_tag) return null;
    if (carried & Heal.parity_tag != 0) {
        const group = carried & ~Heal.parity_tag;
        if (group >= heal.groups) return null;
        if (heal.parity[group] == page) return .{ .parity = group };
        const next = heal.next[group] orelse return null;
        return if (next.parity == page) .{ .next_parity = group } else null;
    }
    const index = carried - 1;
    if (index >= heal.region.pages) return null;
    const level = levelOf(heal.region.chain, index, page) orelse return null;
    return .{ .page = .{ .index = index, .level = level } };
}

/// Heals the page there if it is lost, but for one that the safe step sees:
/// true for that, which is to be healed with no lock held. Under healing's
/// lock.
fn healThere(heal: *Heal, place: Place, page: *kernel.Page, call: *abi.Heal) error{OutOfMemory}!bool {
    switch (place) {
        .parity => |group| {
            _ = heal.parityInto(group, heal.scratch) catch {
                call.found += 1;
                if (try remakeParity(heal, group)) call.parity_made += 1;
            };
        },
        .next_parity => |group| {
            const next = heal.next[group].?;
            if (kernel.heal.read(heal.scratch, page) and kernel.heal.sum(heal.scratch, heal.seed) == next.parity_sum) return false;
            // Made again, with the group, before the step is switched in.
            next.parity = null;
            heal.dropNextOf(group);
            heal.again = true;
            heal.foundLost(group, page);
            heal.parity_made += 1;
            retire(page);
            call.found += 1;
            call.parity_made += 1;
        },
        .page => |at| {
            const chain = heal.region.chain;
            if (chain.resident(at.index, heal.safe_depth) == page) return true;
            if (kernel.heal.read(heal.scratch, page)) return false;
            if (at.level >= heal.safe_depth) {
                takeOut(heal, at.index, chain.layers[at.level]);
            } else if (chain.layers[at.level].healing) {
                // Only this region has the layer, and a page over it is what
                // it sees: nobody will ever read this one.
                drop(heal, at.index, chain.layers[at.level]);
            } else if (!heal.foundOnce(at.index, page)) {
                // Another region over the layer may see it, and it is that
                // region's to heal, or to answer as lost.
                return false;
            }
            call.found += 1;
        },
    }
    return false;
}

/// Heals the page the region sees at the safe step, with no lock held. False
/// once healing cannot go on.
fn healSeen(region: *Region, index: u64, call: *abi.Heal) Layer.Error!bool {
    switch (try healPage(region, index, .safe)) {
        .whole => return true,
        .healed => {
            call.found += 1;
            call.rebuilt += 1;
            return true;
        },
        .back, .stopped, .off => return false,
    }
}

/// How many pages of the region, or groups, are gone through in one hold of
/// healing's lock: in all layers of them, so that a merge of layers between two
/// holds has none passed over.
pub const walk_pages = 4096;

/// Looks at the frame of every page of the memory's, and of every parity page,
/// for the kernel's mark. A frame the kernel has not marked is not found so:
/// that takes the reading of its page ([`patrol`]).
fn walk(memory: *Memory, call: *abi.Heal) Finding!void {
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = mapped.sibling) {
        var at: u64 = 0;
        while (at < mapped.pages) {
            if (kernel.away.dying()) return error.Interrupted;
            kernel.page.resched();
            var lost: u64 = 0;
            switch (try walkSome(memory, mapped, at, &lost, call)) {
                .ended => return,
                .gone_through => at += walk_pages,
                // Gone through again from its start: healed, it is not found there.
                .seen => if (!try healSeen(mapped, lost, call)) return,
            }
        }
    }
}

fn walkSome(memory: *Memory, region: *Region, at: u64, lost: *u64, call: *abi.Heal) error{OutOfMemory}!enum { ended, gone_through, seen } {
    memory.holdHeal();
    defer memory.releaseHeal();
    switch (Heal.standing(memory)) {
        .off, .building, .back, .stopped => return .ended,
        .built, .on => {},
    }
    const heal = Heal.of(region).?;
    if (kernel.heal.bad(kernel.page.zero())) {
        heal.lostZero();
        return .ended;
    }
    const chain = region.chain;
    const end = @min(at + walk_pages, region.pages);
    for (chain.layers[0..chain.depth], 0..) |layer, level| {
        var index = at;
        while (index < end and kernel.store.nextBad(layer.store, &index, end)) : (index += 1) {
            const page = kernel.store.get(layer.store, index) orelse continue;
            if (!try healThere(heal, .{ .page = .{ .index = index, .level = @intCast(level) } }, page, call)) continue;
            lost.* = index;
            return .seen;
        }
    }
    for (@min(at, heal.groups)..@min(end, heal.groups)) |group| {
        if (heal.parity[group]) |page| if (kernel.heal.bad(page)) {
            _ = try healThere(heal, .{ .parity = group }, page, call);
        };
        const next = heal.next[group] orelse continue;
        if (next.parity) |page| if (kernel.heal.bad(page)) {
            _ = try healThere(heal, .{ .next_parity = group }, page, call);
        };
    }
    return .gone_through;
}

/// Reads up to `pages` pages of the safe step from page `call.next` of the
/// memory on, counted through its regions one after another, and the parity
/// page of the group each of the first pages of a region is the number of; and
/// heals each that is not what its sum is of. `call.next` is then the page to
/// go on from, 0 again after the last. A page in no layer's memory is passed
/// over: there is nothing of it to be lost.
pub fn patrol(memory: *Memory, pages: u64, call: *abi.Heal) c_int {
    readOn(memory, pages, call) catch |failure| return switch (failure) {
        error.Interrupted => -kernel.E.INTR,
        else => |unread| Layer.errno(unread),
    };
    return 0;
}

fn readOn(memory: *Memory, pages: u64, call: *abi.Heal) Finding!void {
    while (true) {
        if (kernel.away.dying()) return error.Interrupted;
        kernel.page.resched();
        const region, const index = seen: {
            memory.holdHeal();
            defer memory.releaseHeal();
            if (!Heal.goesOn(memory, call)) return;
            if (Heal.standing(memory) != .on) {
                call.failure = .not_healing;
                return;
            }
            if (call.pages == pages) return;
            const region, const index = pageAt(memory, &call.next);
            call.next += 1;
            // Said to go on from the start by the last page itself.
            if (region.sibling == null and index + 1 == region.pages) call.next = 0;
            call.pages += 1;
            memory.together.patrolled += 1;
            const heal = Heal.of(region).?;
            if (index < heal.groups) if (heal.parity[index]) |page| {
                _ = try healThere(heal, .{ .parity = index }, page, call);
            };
            if (region.chain.resident(index, heal.safe_depth) == null) continue;
            _ = heal.safely(index, heal.scratch) catch |failure| switch (failure) {
                error.Lost => break :seen .{ region, index },
                else => return failure,
            };
            continue;
        };
        _ = try healSeen(region, index, call);
    }
}

/// The region that has page `next` of the memory, and the page's index there;
/// past the last page, `next` is 0 again.
fn pageAt(memory: *const Memory, next: *u64) struct { *Region, u64 } {
    const first = @atomicLoad(?*Region, &memory.regions, .acquire).?;
    var region = first;
    var index = next.*;
    while (index >= region.pages) {
        index -= region.pages;
        region = region.sibling orelse {
            next.* = 0;
            return .{ first, 0 };
        };
    }
    return .{ region, index };
}

/// The frames kept out of use, for every memory of the module.
var retired: u64 = 0;

pub fn retiredFrames() u64 {
    return @atomicLoad(u64, &retired, .monotonic);
}

/// Keeps a lost page's frame out of use for ever: the reference its layer had
/// is never dropped, so the kernel never has the frame back to give out. That
/// holds for one the kernel has not marked too, which it would else give out
/// again.
pub fn retire(page: *kernel.Page) void {
    kernel.heal.tag(page, retired_tag);
    _ = @atomicRmw(u64, &retired, .Add, 1, .monotonic);
}

/// What a retired frame carries: no page's place.
pub const retired_tag: u64 = std.math.maxInt(u64);

/// A page of a layer, not of a region, is found lost by who reads the layer:
/// it is healed by a region that heals over that layer and sees the page. True
/// when the layer has a page there now to read again.
pub fn healLayerPage(layer: *Layer, index: u64) Layer.Error!bool {
    kernel.lock.hold();
    const region = seeing(layer, index) orelse {
        kernel.lock.release();
        return false;
    };
    region.pin();
    kernel.lock.release();
    defer region.unpin();
    return switch (try healPage(region, index, .safe)) {
        .whole, .healed => true,
        .back, .stopped, .off => false,
    };
}

/// Under the module's lock.
fn seeing(layer: *const Layer, index: u64) ?*Region {
    const page = kernel.store.get(layer.store, index) orelse return null;
    var region = Region.all;
    while (region) |over| : (region = over.next) {
        const heal = Heal.of(over) orelse continue;
        heal.owner().holdHeal();
        defer heal.owner().releaseHeal();
        if (heal.at() == .on and index < over.pages and over.chain.resident(index, heal.safe_depth) == page) return over;
    }
    return null;
}
