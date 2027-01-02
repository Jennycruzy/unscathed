pub const page_size = 4096;

pub const E = struct {
    pub const PERM = 1;
    pub const NOENT = 2;
    pub const IO = 5;
    pub const NOMEM = 12;
    pub const FAULT = 14;
    pub const BUSY = 16;
    pub const INVAL = 22;
    pub const NOTTY = 25;
    pub const FBIG = 27;
    pub const NOSPC = 28;
    pub const INTR = 4;
    pub const HWPOISON = 133;
};

pub const Page = opaque {};
pub const Store = opaque {};
pub const File = opaque {};
pub const Inode = opaque {};
pub const Buckets = opaque {};
pub const Mutex = opaque {};
pub const Watch = opaque {};
pub const VmFault = opaque {};

pub const parallel = struct {
    pub const Part = *const fn (*anyopaque, u32, u32) callconv(.c) void;
    extern fn virtax_parallel(work: Part, context: *anyopaque, parts: u32) void;
    pub const run = virtax_parallel;
};

extern fn virtax_random() u64;
/// A random 64 bits, from the kernel's generator.
pub const random = virtax_random;

pub const heap = struct {
    extern fn virtax_alloc(size: usize) ?*anyopaque;
    extern fn virtax_free(pointer: ?*anyopaque) void;
    extern fn virtax_copy_to_user(to: u64, from: *const anyopaque, size: usize) c_int;
    pub const free = virtax_free;
    pub const copyToUser = virtax_copy_to_user;

    pub fn make(comptime T: type) ?*T {
        return @ptrCast(@alignCast(virtax_alloc(@sizeOf(T)) orelse return null));
    }

    pub fn many(comptime T: type, count: u64) ?[*]T {
        return @ptrCast(@alignCast(virtax_alloc(@sizeOf(T) * count) orelse return null));
    }

    pub fn words(count: u64) ?[*]u64 {
        return @ptrCast(@alignCast(virtax_alloc(count * 8) orelse return null));
    }
};

extern fn virtax_nap() void;
extern fn virtax_full_barrier() void;
/// smp_mb(): every access before it is ordered before every access after it,
/// loads and stores alike, on every processor.
pub const fullBarrier = virtax_full_barrier;
/// Sleeps a millisecond or so.
pub const nap = virtax_nap;

pub const lock = struct {
    extern fn virtax_lock() void;
    extern fn virtax_unlock() void;
    extern fn virtax_buckets_new(count: u32) ?*Buckets;
    extern fn virtax_buckets_free(table: *Buckets) void;
    extern fn virtax_bucket_lock(table: *Buckets, bucket: u32) void;
    extern fn virtax_bucket_unlock(table: *Buckets, bucket: u32) void;
    extern fn virtax_heal_lock_new() ?*Mutex;
    extern fn virtax_heal_lock_free(which: *Mutex) void;
    extern fn virtax_heal_lock(which: *Mutex) void;
    extern fn virtax_heal_unlock(which: *Mutex) void;
    /// The lock of one memory's healing (Heal.zig).
    pub const newHeal = virtax_heal_lock_new;
    pub const freeHeal = virtax_heal_lock_free;
    pub const holdHeal = virtax_heal_lock;
    pub const releaseHeal = virtax_heal_unlock;
    pub const hold = virtax_lock;
    pub const release = virtax_unlock;
    pub const newBuckets = virtax_buckets_new;
    pub const freeBuckets = virtax_buckets_free;
    pub const holdBucket = virtax_bucket_lock;
    pub const releaseBucket = virtax_bucket_unlock;
};

pub const store = struct {
    extern fn virtax_store_counts(of: *Store, held: *u64, away: *u64) void;
    pub const counts = virtax_store_counts;
    extern fn virtax_store_new() ?*Store;
    extern fn virtax_store_free(of: *Store) void;
    extern fn virtax_store_get(of: *Store, index: u64) ?*Page;
    extern fn virtax_store_get_ref(of: *Store, index: u64) ?*Page;
    extern fn virtax_store_absent(of: *Store, index: u64) bool;
    extern fn virtax_store_offer(of: *Store, index: u64, offered: *Page, failed: *c_int) ?*Page;
    extern fn virtax_store_lay(of: *Store, first: u64, count: u64, pages: [*]*Page, fresh: [*]bool, offset: u64, bytes: u64, laid: *u64) c_int;
    pub const lay = virtax_store_lay;
    extern fn virtax_store_mark_absent(of: *Store, index: u64) void;
    extern fn virtax_store_take(of: *Store, index: u64) ?*Page;
    extern fn virtax_store_next(of: *Store, index: *u64) bool;
    extern fn virtax_store_export(of: *Store, to: *File, reached: *u64) c_int;
    extern fn virtax_store_slot(of: *Store, index: u64) u64;
    extern fn virtax_store_entry(of: *Store, index: u64) u64;
    extern fn virtax_store_look(of: *Store, index: u64, entry: *u64) ?*Page;
    extern fn virtax_store_put_away(of: *Store, index: u64, page: *Page, slot: u64) bool;
    extern fn virtax_store_restore(of: *Store, index: u64, slot: u64, page: *Page) bool;
    pub const restore = virtax_store_restore;
    extern fn virtax_store_hold(of: *Store) void;
    extern fn virtax_store_put(of: *Store) void;
    pub const hold = virtax_store_hold;
    pub const put = virtax_store_put;
    extern fn virtax_store_bring(of: *Store, index: u64, entry: u64, page: *Page, brought: *bool) ?*Page;
    extern fn virtax_store_drop(of: *Store, index: u64, page: *Page) bool;
    extern fn virtax_store_next_bad(of: *Store, index: *u64, end: u64) bool;
    /// Moves `index` on to the next page before `end` whose frame is marked.
    pub const nextBad = virtax_store_next_bad;
    extern fn virtax_store_next_page(of: *Store, index: *u64) bool;
    extern fn virtax_store_read(of: *Store, index: u64, bounce: *Page, failed: *c_int) ?*Page;
    extern fn virtax_store_set(of: *Store, index: u64, page: *Page) c_int;
    extern fn virtax_store_unzero(of: *Store, index: u64, page: *Page) ?*Page;
    pub const set = virtax_store_set;
    extern fn virtax_store_move(from: *Store, to: *Store, index: u64) void;
    /// Moves the page `from` has at `index` into `to`, in place of what that
    /// has there. It cannot fail, and the page is at no moment in neither.
    pub const moveTo = virtax_store_move;
    extern fn virtax_store_swap(of: *Store, index: u64, lost: *Page, page: *Page) bool;
    /// Puts `page` in the place of `lost`, or answers false when that is not
    /// there. The store's reference to `lost` is then the caller's.
    pub const swap = virtax_store_swap;
    pub const unzero = virtax_store_unzero;
    pub const new = virtax_store_new;
    pub const free = virtax_store_free;
    pub const get = virtax_store_get;
    pub const getRef = virtax_store_get_ref;
    pub const isAbsent = virtax_store_absent;
    pub const offer = virtax_store_offer;
    pub const markAbsent = virtax_store_mark_absent;
    pub const take = virtax_store_take;
    pub const next = virtax_store_next;
    /// Writes the pages to a file; on a failure `reached` is the page it was at.
    pub const writeTo = virtax_store_export;
    pub const slot = virtax_store_slot;
    /// The whole entry of a page put away: its slot plus one, and the
    /// writing it was put away in (Away.slotOf takes the slot from it).
    pub const entry = virtax_store_entry;
    /// The page at `index`, or null with its whole entry in `entry` (0 where
    /// the store has neither), from one look: never `get` then `entry`, as a
    /// page brought back between them is in neither.
    pub const look = virtax_store_look;
    pub const putAway = virtax_store_put_away;
    pub const bring = virtax_store_bring;
    pub const drop = virtax_store_drop;
    pub const nextPage = virtax_store_next_page;
    /// The page at `index` copied into `bounce`, or null: `failed` is then 0
    /// where the store has none, else why it cannot be read.
    pub const read = virtax_store_read;
};

pub const page = struct {
    extern fn virtax_page_new() ?*Page;
    extern fn virtax_page_put(put: *Page) void;
    extern fn virtax_page_to_user(to: u64, page: *Page) c_int;
    extern fn virtax_page_from_user(page: *Page, from: u64) c_int;
    pub const fromUser = virtax_page_from_user;
    extern fn virtax_page_is_zero(page: *Page) bool;
    extern fn virtax_resched() void;
    pub const toUser = virtax_page_to_user;
    pub const isZero = virtax_page_is_zero;
    pub const resched = virtax_resched;
    extern fn virtax_page_get(held: *Page) void;
    extern fn virtax_page_mapped(which: *Page) bool;
    extern fn virtax_zero_page() *Page;
    extern fn virtax_insert(fault: *VmFault, inserted: *Page, write: bool) u32;
    extern fn virtax_insert_near(fault: *VmFault, offset: i64, inserted: *Page) bool;
    extern fn virtax_page_frame(which: *Page) u64;
    /// The number of the page's frame.
    pub const frame = virtax_page_frame;
    pub const new = virtax_page_new;
    /// Copies a page that may be lost: false, `to` then holding nothing to
    /// be used, when `from` is.
    pub const copySafe = heal.read;
    pub const put = virtax_page_put;
    pub const get = virtax_page_get;
    pub const isMapped = virtax_page_mapped;
    pub const zero = virtax_zero_page;
    pub const insert = virtax_insert;
    pub const insertNear = virtax_insert_near;
};

/// What a page whose memory is destroyed asks of the kernel (c/heal.c).
pub const heal = struct {
    extern fn virtax_heal_survives() bool;
    extern fn virtax_heal_bad(which: *Page) bool;
    extern fn virtax_heal_read(into: *Page, from: *Page) bool;
    /// Whether the kernel can mark a lost page and the processor read one
    /// and go on.
    pub const survives = virtax_heal_survives;
    /// Whether the kernel has marked the page's memory as destroyed.
    pub const bad = virtax_heal_bad;
    /// `from`'s bytes in `into`, or false when `from` is marked or its
    /// memory answers the read with an error.
    pub const read = virtax_heal_read;
    extern fn virtax_heal_tag(which: *Page, carried: u64) void;
    extern fn virtax_heal_tag_of(which: *Page) u64;
    extern fn virtax_heal_sum(of: *Page, seed: u64) u64;
    extern fn virtax_heal_combine(into: *Page, with: *Page) void;
    /// Has the page carry a number, which its frame keeps once it is lost.
    pub const tag = virtax_heal_tag;
    pub const tagOf = virtax_heal_tag_of;
    /// The sum of the page's bytes, never 0.
    pub const sum = virtax_heal_sum;
    /// Makes `into` the exclusive or of itself and `with`.
    pub const combine = virtax_heal_combine;
};

/// The frames the kernel says are lost, kept for one memory that heals, and
/// the eventfd its caller is told by (c/watch.c).
pub const watch = struct {
    extern fn virtax_watch_new(descriptor: c_int, failed: *c_int) ?*Watch;
    extern fn virtax_watch_free(which: *Watch) void;
    extern fn virtax_watch_signal(which: *Watch) void;
    extern fn virtax_watch_next(which: *Watch, frame: *u64) bool;
    extern fn virtax_watch_missed(which: *Watch) bool;
    extern fn virtax_watch_miss(which: *Watch) void;
    extern fn virtax_frame_lost(frame: u64) void;
    extern fn virtax_frame_page(frame: u64) ?*Page;
    extern fn virtax_now_us() u64;
    /// One that signals the eventfd `descriptor`, or none for -1; null on a
    /// failure, `failed` saying which.
    pub const new = virtax_watch_new;
    pub const free = virtax_watch_free;
    pub const signal = virtax_watch_signal;
    /// The next frame said to be lost.
    pub const next = virtax_watch_next;
    /// Whether some were said to be that there was no room for, since last
    /// asked.
    pub const missed = virtax_watch_missed;
    /// Has `missed` say so the next time.
    pub const miss = virtax_watch_miss;
    /// Says to every memory that heals that the frame is lost.
    pub const frameLost = virtax_frame_lost;
    /// The page of a frame, or null where there is no memory.
    pub const page = virtax_frame_page;
    /// A clock that only goes forward, in microseconds.
    pub const now = virtax_now_us;
};

pub const file = struct {
    extern fn virtax_file_open(path: [*:0]const u8, write: bool, size: *u64) ?*File;
    extern fn virtax_file_close(which: *File) void;
    extern fn virtax_file_page(from: *File, index: u64, into: *Page) c_int;
    extern fn virtax_file_data(of: *File, from: u64, data: *u64, hole: *u64) c_int;
    extern fn virtax_file_open_away(path: [*:0]const u8, size: *u64) ?*File;
    extern fn virtax_file_in_memory(which: *File) bool;
    extern fn virtax_file_write_at(to: *File, index: u64, page: *Page) c_int;
    extern fn virtax_file_read_at(from: *File, index: u64, page: *Page) c_int;
    extern fn virtax_file_read_run(from: *File, first: u64, pages: [*]*Page, count: u32) c_int;
    extern fn virtax_file_write_run(to: *File, first: u64, pages: [*]*Page, count: u32) c_int;
    extern fn virtax_file_start(of: *File, first: u64, last: u64) c_int;
    extern fn virtax_file_finish(of: *File, first: u64, last: u64) void;
    extern fn virtax_file_written_back(of: *File) c_int;
    extern fn virtax_file_open_direct(path: [*:0]const u8) ?*File;
    extern fn virtax_file_tidy(of: *File, listed: u64) void;
    extern fn virtax_file_cached(of: *File) u64;
    pub const open = virtax_file_open;
    pub const close = virtax_file_close;
    pub const readPage = virtax_file_page;
    pub const data = virtax_file_data;
    pub const openAway = virtax_file_open_away;
    pub const inMemory = virtax_file_in_memory;
    pub const writeAt = virtax_file_write_at;
    pub const readAt = virtax_file_read_at;
    pub const readRun = virtax_file_read_run;
    pub const writeRun = virtax_file_write_run;
    pub const run_pages = 64;
    pub const start = virtax_file_start;
    pub const finish = virtax_file_finish;
    pub const writtenBack = virtax_file_written_back;
    pub const openDirect = virtax_file_open_direct;
    pub const tidy = virtax_file_tidy;
    pub const cached = virtax_file_cached;
};

pub const inode = struct {
    extern fn virtax_inode_new() ?*Inode;
    extern fn virtax_inode_free(which: *Inode) void;
    extern fn virtax_zap(of: *Inode, first: u64, count: u64) void;
    extern fn virtax_protect(of: *Inode, first: u64, count: u64) bool;
    extern fn virtax_inode_mapped(of: *Inode) bool;
    pub const mapped = virtax_inode_mapped;
    pub const new = virtax_inode_new;
    pub const free = virtax_inode_free;
    pub const zap = virtax_zap;
    pub const protect = virtax_protect;
};

/// How a fault that must wait for room may wait, and its answers.
pub const fault = struct {
    extern fn virtax_fault_waiting(fault: *VmFault) u32;
    extern fn virtax_fault_release(fault: *VmFault) void;
    extern fn virtax_fault_retry() u32;
    extern fn virtax_fault_nopage() u32;
    extern fn virtax_fault_of_processor() bool;
    pub const Waiting = enum(u32) { in_place = 0, after_release = 1, not_at_all = 2 };
    pub fn waiting(of: *VmFault) Waiting {
        return @fromBackingInt(@intCast(virtax_fault_waiting(of)));
    }
    pub const release = virtax_fault_release;
    pub const retry = virtax_fault_retry;
    pub const nopage = virtax_fault_nopage;
    /// Whether the thread is running a processor of a machine's.
    pub const ofProcessor = virtax_fault_of_processor;
};

/// The module's test hooks (VIRTAX_MODULE_TEST_HOOKS): each answers as a
/// module without them would, unless a test set it.
pub const hooks = struct {
    extern fn virtax_names_as_loaded_anew() u64;
    /// For the module's tests only (as_loaded_anew): N, the next region is
    /// named as the N-th of a module loaded anew; 0, as ever. A module built
    /// without the hooks has an inline function answering 0 here (c/hooks.h).
    pub const asLoadedAnew = virtax_names_as_loaded_anew;
    extern fn virtax_refuse_runs_buffer() bool;
    pub const refuseRunsBuffer = virtax_refuse_runs_buffer;
    extern fn virtax_hold_written_taken() void;
    extern fn virtax_hold_written_protected() void;
    /// For the module's tests only (hold_written_taken, hold_written_protected):
    /// hold a streak of written() once its marks are taken, and once its pages
    /// are protected. A module built without the hooks has an empty inline
    /// function here (c/hooks.h).
    pub const holdWrittenTaken = virtax_hold_written_taken;
    pub const holdWrittenProtected = virtax_hold_written_protected;
    extern fn virtax_hold_write() void;
    /// For the module's tests only (hold_write): holds a write() once it has
    /// let the module's lock go, before it lays anything. A module built
    /// without the hooks has an empty inline function here (c/hooks.h).
    pub const holdWrite = virtax_hold_write;
    extern fn virtax_hold_freeze_protect() void;
    extern fn virtax_hold_copied() void;
    /// For the module's tests only (hold_freeze_protect, hold_copied): hold a
    /// freeze once its new own layer is on top, before it protects; hold a
    /// fault once it copied a page up, before it looks at what maps the page
    /// below. A module built without the hooks has empty inline functions
    /// here (c/hooks.h).
    pub const holdFreezeProtect = virtax_hold_freeze_protect;
    pub const holdCopied = virtax_hold_copied;
    extern fn virtax_hold_freeze_faults() void;
    /// For the module's tests only (hold_freeze_faults): holds a freeze once
    /// its new chain is in place, before it waits for the faults on the chain
    /// before. A module built without the hooks has an empty inline function
    /// here (c/hooks.h).
    pub const holdFreezeFaults = virtax_hold_freeze_faults;
    extern fn virtax_hold_merge_gathering() void;
    /// For the module's tests only (hold_merge_gathering): holds a merge once
    /// it has brought its layers' pages back, before it gathers them.
    pub const holdMergeGathering = virtax_hold_merge_gathering;
    extern fn virtax_hold_merge_gathered() void;
    /// For the module's tests only (hold_merge_gathered): holds a merge once
    /// it has gathered its layers' pages with the module's lock not held,
    /// before it takes that lock to put the merged layer in place.
    pub const holdMergeGathered = virtax_hold_merge_gathered;
    extern fn virtax_hold_looked() void;
    /// For the module's tests only (hold_looked): holds a look for a layer's
    /// page that did not find it in memory, before it goes on. A module built
    /// without the hooks has an empty inline function here (c/hooks.h).
    pub const holdLooked = virtax_hold_looked;
    extern fn virtax_heal_destroy(which: *Page, marked: bool) c_int;
    /// For the module's tests only (heal_hit, heal_change): destroys the page's
    /// bytes and, where asked, has the kernel mark its frame. A module built without the hooks has an
    /// inline function here that destroys nothing (c/hooks.h).
    pub const destroy = virtax_heal_destroy;
    extern fn virtax_heal_wipe(which: *Page) void;
    /// As `destroy`, `marked`, without the kernel's own function for it.
    pub const wipe = virtax_heal_wipe;
    extern fn virtax_heal_allocates(now: bool) void;
    /// For the module's tests only (fail_heal_alloc): the allocations of this
    /// task from here on are healing's, or no longer. A module built without
    /// the hooks has an empty inline function here (c/hooks.h).
    pub const healAllocates = virtax_heal_allocates;
    extern fn virtax_hold_heal_off() void;
    /// For the module's tests only (hold_heal_off): holds the turning off of
    /// healing once a region's pages are moved, before its chain is put back.
    /// A module built without the hooks has an empty inline function here
    /// (c/hooks.h).
    pub const holdHealOff = virtax_hold_heal_off;
    extern fn virtax_hold_heal_fold() void;
    /// For the module's tests only (hold_heal_fold): holds a merge of safe steps
    /// once their pages are gathered, before they are put in their place.
    pub const holdHealFold = virtax_hold_heal_fold;
    extern fn virtax_hold_heal_safe_read() void;
    /// For the module's tests only (hold_heal_safe_read): holds the making safe
    /// of a step once it has read the pages of one group.
    pub const holdHealSafeRead = virtax_hold_heal_safe_read;
    extern fn virtax_hold_heal_switch() void;
    /// For the module's tests only (hold_heal_switch): holds the making safe of
    /// a step that has gone through its pages before it switches it in.
    pub const holdHealSwitch = virtax_hold_heal_switch;
    extern fn virtax_hold_heal_rebuilt() void;
    /// For the module's tests only (hold_heal_rebuilt): holds a page made again
    /// from its group before it takes the lost one's place.
    pub const holdHealRebuilt = virtax_hold_heal_rebuilt;
    extern fn virtax_hold_heal_back() void;
    /// For the module's tests only (hold_heal_back): holds a step back once the
    /// regions have their safe layers, before the pages it dropped are unmapped.
    pub const holdHealBack = virtax_hold_heal_back;
};

pub const away = struct {
    extern fn virtax_kept_add(slot: u64, page: *Page) void;
    extern fn virtax_kept_get(slot: u64) ?*Page;
    extern fn virtax_kept_take(slot: u64) ?*Page;
    extern fn virtax_kept_copy(slot: u64, into: *Page) c_int;
    extern fn virtax_fail_writeback() bool;
    extern fn virtax_fail_read() bool;
    extern fn virtax_hold_writeback() void;
    extern fn virtax_away_report_failed(failure: c_int, pages: u64, restored: u64, with_next: bool) void;
    pub const keptAdd = virtax_kept_add;
    pub const keptGet = virtax_kept_get;
    pub const keptTake = virtax_kept_take;
    pub const keptCopy = virtax_kept_copy;
    pub const failWriteback = virtax_fail_writeback;
    pub const failRead = virtax_fail_read;
    pub const holdWriteback = virtax_hold_writeback;
    pub const reportFailed = virtax_away_report_failed;
    extern fn virtax_held_pages() u64;
    extern fn virtax_away_kick() void;
    extern fn virtax_away_writer_waits() void;
    extern fn virtax_away_writer_done() void;
    extern fn virtax_away_hurried() bool;
    pub const writerWaits = virtax_away_writer_waits;
    pub const writerDone = virtax_away_writer_done;
    pub const hurried = virtax_away_hurried;
    extern fn virtax_away_found_full() void;
    pub const foundFull = virtax_away_found_full;
    extern fn virtax_away_flush_soon() void;
    extern fn virtax_away_freed() void;
    extern fn virtax_away_seen() u64;
    extern fn virtax_away_wait(seen: u64) c_int;
    extern fn virtax_away_now() u64;
    extern fn virtax_away_pause() void;
    extern fn virtax_away_rest() void;
    extern fn virtax_away_hold_read() void;
    extern fn virtax_away_hold_judged() void;
    extern fn virtax_away_steered() u32;
    extern fn virtax_away_hold_listed() void;
    extern fn virtax_away_dying() bool;
    pub const held = virtax_held_pages;
    pub const kick = virtax_away_kick;
    pub const flush = virtax_away_flush_soon;
    pub const freed = virtax_away_freed;
    pub const seen = virtax_away_seen;
    pub const wait = virtax_away_wait;
    pub const now = virtax_away_now;
    pub const pause = virtax_away_pause;
    pub const rest = virtax_away_rest;
    /// For the module's tests only (hold_reads): holds an unlocked read
    /// before it reads, once, while a test asks. A module built without
    /// the hooks has an empty inline function here (c/hooks.h).
    pub const holdRead = virtax_away_hold_read;
    /// For the module's tests only (hold_reads): holds the read held
    /// before it read again, once read and before what it read is judged.
    pub const holdJudged = virtax_away_hold_judged;
    /// For the module's tests only (steer_slot): the slot plus one the
    /// next slot taken is, or 0.
    pub const steered = virtax_away_steered;
    /// For the module's tests only (hold_listed): holds a read of pages put
    /// away once it has their entries and before it counts itself.
    pub const holdListed = virtax_away_hold_listed;
    pub const dying = virtax_away_dying;
};
