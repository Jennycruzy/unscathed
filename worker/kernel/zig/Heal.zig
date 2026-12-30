//! Healing: the calls on a memory that rebuild its lost pages.
//!
//! The order its locks are taken in: the module's lock, then one bucket of
//! one region. No page is looped over under the module's lock, and nothing
//! is copied to or from the caller under either.

const std = @import("std");
const abi = @import("abi.zig");
const kernel = @import("kernel.zig");
const Away = @import("Away.zig");
const Chain = @import("Chain.zig");
const Layer = @import("Layer.zig");
const Memory = @import("Memory.zig");
const Region = @import("Region.zig");

const E = kernel.E;

/// A healing call on a taken memory (c/memory.c), its argument the module's
/// copy. No region heals yet: the call that turns healing on says first
/// whether this host could, and every other finds the memory not healing.
export fn virtax_heal_ioctl(memory: *Memory, command: u32, argument: [*]u8) callconv(.c) c_int {
    _ = memory;
    switch (command) {
        abi.memory.heal_on => {
            const call: *abi.Heal = @ptrCast(@alignCast(argument));
            call.failure = if (kernel.heal.survives()) .not_healing else .cannot_survive_bad_read;
        },
        abi.memory.heal_build,
        abi.memory.heal_step,
        abi.memory.heal_safe,
        abi.memory.heal_back,
        abi.memory.heal_now,
        abi.memory.heal_patrol,
        abi.memory.heal_off,
        => {
            const call: *abi.Heal = @ptrCast(@alignCast(argument));
            call.failure = .not_healing;
        },
        abi.memory.heal_counts => {
            const counts: *abi.HealCounts = @ptrCast(@alignCast(argument));
            counts.* = std.mem.zeroes(abi.HealCounts);
        },
        else => return -E.NOTTY,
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
