//! Pages whose memory is destroyed, for the tests to destroy them.
//!
//! The order its locks are taken in: the module's lock, then one bucket of
//! one region.

const abi = @import("abi.zig");
const kernel = @import("kernel.zig");
const Chain = @import("Chain.zig");
const Memory = @import("Memory.zig");
const Region = @import("Region.zig");

const E = kernel.E;

/// Which page of a region at an index a test destroys, as c/heal.c names
/// them (virtax_heal_places).
const Place = enum(u32) {
    /// The one its own layer holds.
    own = 0,
    /// The one a copy-up would copy: the highest layer's below its own.
    below = 1,
};

/// The page of `chain` at a test's place, in memory and with bytes of its
/// own: the zero page is every machine's, and is never destroyed. Under the
/// index's bucket.
fn placed(chain: *const Chain, place: Place, index: u64) ?*kernel.Page {
    const page = switch (place) {
        .own => kernel.store.get(chain.top().store, index),
        .below => chain.resident(index, chain.depth - 1),
    } orelse return null;
    return if (page == kernel.page.zero()) null else page;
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
    const answer = kernel.hooks.destroy(page);
    region.zap(index, 1);
    return answer;
}
