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
        heal.leftLost(index);
        heal.stop(.zero_page);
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
    // Every other was right: only the sums themselves can be wrong here.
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
    @atomicStore(bool, &heal.owner().must_back, true, .release);
    const bucket = Region.bucketOf(index);
    kernel.lock.holdBucket(heal.region.table, bucket);
    const taken = kernel.store.take(layer.store, index);
    heal.region.zap(index, 1);
    kernel.lock.releaseBucket(heal.region.table, bucket);
    if (taken) |page| {
        heal.foundLost(index, page);
        retire(page);
    }
    heal.signal();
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

/// The frames kept out of use, for every memory of the module.
var retired: u64 = 0;

pub fn retiredFrames() u64 {
    return @atomicLoad(u64, &retired, .monotonic);
}

/// Keeps a lost page's frame out of use for ever: the reference its layer had
/// is never dropped, so the kernel never has the frame back to give out. That
/// holds for one the kernel has not marked too, which it would else give out
/// again.
fn retire(page: *kernel.Page) void {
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
