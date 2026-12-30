const abi = @import("abi.zig");
const kernel = @import("kernel.zig");
const list = @import("list.zig");
const names = @import("names.zig");
const Region = @import("Region.zig");

const Memory = @This();

name: abi.Name,
inode: *kernel.Inode,
pages: u64,
regions: ?*Region,
takers: u32,
/// Takes that are sealed: while any is, write() refuses the memory's regions.
sealed_takes: u32,
/// write() calls laying into the memory's regions now.
laying: u32,
/// Whether the memory heals. Every change but the last of a turn is made by
/// the call that finds it `off` or `on`, under the module's lock, so that one
/// call at a time turns it.
healing: Healing,
/// The file whose call turned healing on: once it goes, so does healing.
healed_by: ?*anyopaque,
/// The lock of the healing of all its regions (Heal.zig), which go from step
/// to step together. Held by [`holdHeal`].
heal_lock: *kernel.Mutex,
/// A page above the safe step was lost and taken out: the memory must go back
/// to that step. Under the healing's lock; a read looks at it without.
must_back: bool,
/// A call is making a step safe. Under the healing's lock.
making_safe: bool,
next: ?*Memory,

pub const Healing = enum { off, turning_on, on, turning_off };

pub var all: ?*Memory = null;

pub fn find(wanted: *const abi.Name) ?*Memory {
    return list.find(Memory, all, wanted);
}

pub fn create(name: abi.Name) ?*Memory {
    const memory = kernel.heap.make(Memory) orelse return null;
    const heal_lock = kernel.lock.newHeal() orelse {
        kernel.heap.free(memory);
        return null;
    };
    memory.* = .{
        .name = name,
        .inode = kernel.inode.new() orelse {
            kernel.lock.freeHeal(heal_lock);
            kernel.heap.free(memory);
            return null;
        },
        .pages = 0,
        .regions = null,
        .takers = 0,
        .sealed_takes = 0,
        .laying = 0,
        .healing = .off,
        .healed_by = null,
        .heal_lock = heal_lock,
        .must_back = false,
        .making_safe = false,
        .next = all,
    };
    all = memory;
    return memory;
}

pub fn destroy(memory: *Memory) void {
    kernel.inode.free(memory.inode);
    kernel.lock.freeHeal(memory.heal_lock);
    kernel.heap.free(memory);
}

pub fn overlaps(memory: *const Memory, first: u64, pages: u64) bool {
    var other = memory.regions;
    while (other) |mapped| : (other = mapped.sibling) {
        const start = mapped.firstPage();
        if (first < start + mapped.pages and start < first + pages) return true;
    }
    return false;
}

pub fn add(memory: *Memory, region: *Region, at: u64) void {
    region.memory = memory;
    region.at = at;
    region.sibling = memory.regions;
    @atomicStore(?*Region, &memory.regions, region, .release);
    memory.pages = @max(memory.pages, region.firstPage() + region.pages);
}

pub fn drop(memory: *Memory, region: *Region) void {
    list.unlink(Region, "sibling", &memory.regions, region);
    if (memory.regions == null) {
        list.unlink(Memory, "next", &all, memory);
        memory.destroy();
    } else {
        memory.pages = memory.extent();
    }
}

fn extent(memory: *const Memory) u64 {
    var pages: u64 = 0;
    var mapped = memory.regions;
    while (mapped) |found| : (mapped = found.sibling) pages = @max(pages, found.firstPage() + found.pages);
    return pages;
}

pub fn locate(memory: *const Memory, offset: u64, index: *u64) ?*Region {
    var region = @atomicLoad(?*Region, &memory.regions, .acquire);
    while (region) |mapped| : (region = @atomicLoad(?*Region, &mapped.sibling, .acquire)) {
        const first = mapped.firstPage();
        if (offset >= first and offset < first + mapped.pages) {
            index.* = offset - first;
            return mapped;
        }
    }
    return null;
}

/// Held while a region of this memory is read without the module's lock:
/// a region whose memory is taken is not removed.
pub fn pin(memory: *Memory) void {
    _ = @atomicRmw(u32, &memory.takers, .Add, 1, .acq_rel);
}

pub fn unpin(memory: *Memory) void {
    _ = @atomicRmw(u32, &memory.takers, .Sub, 1, .acq_rel);
}

pub fn isTaken(memory: *Memory) bool {
    return @atomicLoad(u32, &memory.takers, .acquire) != 0;
}

/// Whether a sealed take has the memory: then a vmm may run it, and nothing
/// is laid into it. Under the module's lock.
pub fn isSealed(memory: *Memory) bool {
    return @atomicLoad(u32, &memory.sealed_takes, .acquire) != 0;
}

/// Under the module's lock.
pub fn isHealing(memory: *const Memory) bool {
    return memory.healing != .off;
}

/// Takes the lock of the healing of the memory's regions: after the module's
/// lock, where both are held, and before any bucket.
pub fn holdHeal(memory: *Memory) void {
    kernel.lock.holdHeal(memory.heal_lock);
}

pub fn releaseHeal(memory: *Memory) void {
    kernel.lock.releaseHeal(memory.heal_lock);
}

/// Whether any memory heals: then nothing is put away. Under the module's lock.
pub fn anyHealing() bool {
    var memory = all;
    while (memory) |found| : (memory = found.next) if (found.isHealing()) return true;
    return false;
}

/// Ends a turn: called by the one call that began it.
pub fn setHealing(memory: *Memory, healing: Healing) void {
    kernel.lock.hold();
    defer kernel.lock.release();
    memory.healing = healing;
    if (healing == .off) memory.healed_by = null;
}

/// A write() begins laying into the memory, under the module's lock and
/// only while it is not sealed; `endLaying` ends it.
pub fn beginLaying(memory: *Memory) void {
    _ = @atomicRmw(u32, &memory.laying, .Add, 1, .acq_rel);
}

pub fn endLaying(memory: *Memory) void {
    _ = @atomicRmw(u32, &memory.laying, .Sub, 1, .acq_rel);
}

export fn virtax_memory_take(name: *const abi.Name, size: *u64, inode: **kernel.Inode, open: bool) callconv(.c) ?*Memory {
    kernel.lock.hold();
    defer kernel.lock.release();
    if (!names.isValid(name)) return null;
    const memory = find(name) orelse return null;
    _ = @atomicRmw(u32, &memory.takers, .Add, 1, .acq_rel);
    if (!open) _ = @atomicRmw(u32, &memory.sealed_takes, .Add, 1, .acq_rel);
    size.* = memory.pages * kernel.page_size;
    inode.* = memory.inode;
    return memory;
}

export fn virtax_memory_give(memory: *Memory, open: bool) callconv(.c) void {
    if (!open) _ = @atomicRmw(u32, &memory.sealed_takes, .Sub, 1, .acq_rel);
    _ = @atomicRmw(u32, &memory.takers, .Sub, 1, .acq_rel);
}

/// An open take is sealed: under the module's lock, so that a write()
/// that checked before is counted in `laying` and one after is refused.
export fn virtax_memory_sealed(memory: *Memory) callconv(.c) void {
    kernel.lock.hold();
    defer kernel.lock.release();
    _ = @atomicRmw(u32, &memory.sealed_takes, .Add, 1, .acq_rel);
}

/// Returns once no write() lays into the memory: after its seal, none begins.
export fn virtax_memory_laid(memory: *Memory) callconv(.c) void {
    while (@atomicLoad(u32, &memory.laying, .acquire) != 0) kernel.nap();
}
