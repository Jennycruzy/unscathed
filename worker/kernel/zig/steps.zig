//! The steps a healing memory goes on in. The step the machine writes in is
//! frozen while the machine stands still, and made safe while it writes in the
//! next: each page the step wrote is taken into the parity of its group, in
//! pages beside those there now, and once every one is, the new parity and the
//! step's layer are switched in as safe in one hold of healing's lock. Until
//! then what was safe before is safe still, with the parity it had.
//!
//! The regions of a memory are one machine's, and go together: a step is
//! frozen in all of them or in none, and made safe in all or in none.

const abi = @import("abi.zig");
const freeze = @import("freeze.zig");
const kernel = @import("kernel.zig");
const losses = @import("losses.zig");
const names = @import("names.zig");
const Heal = @import("Heal.zig");
const Layer = @import("Layer.zig");
const Memory = @import("Memory.zig");
const Region = @import("Region.zig");

const E = kernel.E;

/// Freezes the step the machine writes in, and opens the next.
pub fn freezeOpen(memory: *Memory, call: *abi.Heal) c_int {
    kernel.hooks.healAllocates(true);
    defer kernel.hooks.healAllocates(false);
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
            .done => return .done,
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
    if (!Heal.goesOn(memory, call)) return .ended;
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
/// read. `again` when a page of the new parity was, and its group is to be
/// gone through again.
fn switchIn(memory: *Memory, call: *abi.Heal) enum { done, ended, again } {
    memory.holdHeal();
    defer memory.releaseHeal();
    if (!Heal.goesOn(memory, call)) return .ended;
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
        kernel.page.put(page);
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
