#ifndef VIRTAX_ABI_H
#define VIRTAX_ABI_H

#include <linux/build_bug.h>
#include <linux/ioctl.h>
#include <linux/types.h>

#define VIRTAX_NAME_SIZE 64
#define VIRTAX_NO_SUCH_MEMORY 5
#define VIRTAX_KIND 'x'
/*
 * The number of this ABI: the ioctls and their structs, here, in abi.zig and
 * in src/abi.rs, which must all say the same. Whoever changes any of them
 * makes it one more in all three. The module will not load when abi.zig
 * says another, and programs refuse a module whose number they do not know.
 */
#define VIRTAX_ABI 3

struct virtax_open {
	char layer[VIRTAX_NAME_SIZE];
	/* The layer's size, in bytes: a whole number of pages. */
	u64 size;
	u32 failure;
	u32 reserved;
};

struct virtax_runs {
	/* The address of the caller's array of `capacity` Pages. */
	u64 runs;
	/* How many Pages `runs` has room for (a count of entries). */
	u64 capacity;
	/* How many Pages the module wrote to `runs` (a count of entries). */
	u64 count;
};

/*
 * mode VIRTAX_TAKE_OPEN takes the memory open: write() may go on laying into
 * its regions until the taker seals it (VIRTAX_MEMORY_SEAL), which a vmm
 * does before it first runs the machine. Any other take is sealed at once.
 */
#define VIRTAX_TAKE_OPEN 1

struct virtax_take {
	char memory[VIRTAX_NAME_SIZE];
	/* The memory's size, in bytes, as the module answers it. */
	u64 size;
	u32 failure;
	u32 mode;
};

#define VIRTAX_MEMORY_TAKE _IOWR(VIRTAX_KIND, 1, struct virtax_take)
#define VIRTAX_MEMORY_SEAL _IO(VIRTAX_KIND, 3)

struct virtax_release {
	/* The first page to give back, as a page's index in the memory (in pages, not bytes). */
	u64 first;
	/* How many pages to give back (in pages, not bytes). */
	u64 count;
	/* How many pages were given back (in pages, not bytes). */
	u64 released;
};

#define VIRTAX_MEMORY_RELEASE _IOWR(VIRTAX_KIND, 2, struct virtax_release)

/*
 * Healing, on a file that has taken a memory. The memory goes on in steps:
 * a step is frozen, then made safe, and what is safe is rebuilt when a page
 * of it is lost. A call refused says why in `failure` (abi.zig's Failure)
 * and has done nothing.
 */
struct virtax_heal {
	/* SAFE and BACK in: the step meant. STEP out: the step just frozen. SAFE and BACK out: the safe step. */
	u64 step;
	/* PATROL in: how many pages to read. Out: how many pages were gone through. */
	u64 pages;
	/* PATROL in and out: the page to go on from. */
	u64 next;
	/* ON in: an eventfd signalled when there is something to heal, or -1 for none. */
	s32 wake;
	/* Out: one of VIRTAX_HEAL_DONE to VIRTAX_HEAL_CALLED_OFF. */
	u32 answer;
	u32 failure;
	/* NOW out: how many lost frames of this memory were found, how many pages were rebuilt, how many parity pages were made again. */
	u32 found;
	u32 rebuilt;
	u32 parity_made;
	/* NOW out: how many lost frames belong to no healing region. */
	u32 not_ours;
	u32 reserved;
};

/* The call did what it was asked. */
#define VIRTAX_HEAL_DONE 0
/* What is not safe was lost: the machine must go back to the safe step. */
#define VIRTAX_HEAL_BACK 1
/* A page is lost for good: the machine must stop. */
#define VIRTAX_HEAL_STOPPED 2
/* A BACK called the SAFE off. */
#define VIRTAX_HEAL_CALLED_OFF 3

/*
 * What healing has done to the memory since it was turned on, and how it
 * stands. A memory that is not healing answers `state` 0 and nothing else.
 */
struct virtax_heal_counts {
	/* The open step, and the last safe one. */
	u64 step;
	u64 safe_step;
	/* Steps frozen, and steps made safe. */
	u64 steps_made;
	u64 steps_safe;
	/* Lost frames found, pages rebuilt and parity pages made again. */
	u64 hits_found;
	u64 rebuilt;
	u64 parity_made;
	/* Times the memory went back to its safe step, and times it was stopped. */
	u64 stepped_back;
	u64 stopped;
	/* Pages found changed though no frame was marked. */
	u64 silent;
	/* Lost frames of no healing region, and those found before healing was on. */
	u64 not_ours;
	u64 before_on;
	/* Pages the patrol has read. */
	u64 patrolled;
	/* Lost frames kept out of use, for every memory of the module. */
	u64 retired_frames;
	/* Parity pages and layers healing holds now. */
	u64 parity_pages;
	u64 heal_layers;
	/* The last lost frame, by its number, and its page's index in the region. */
	u64 last_bad_frame;
	u64 last_bad_index;
	/* Microseconds: the last walk for lost frames, and the longest merge of safe steps. */
	u64 walk_us_last;
	u64 fold_us_max;
	/* Why it was stopped: 0 it was not, 1 two pages of a group, 2 a page and its parity, 3 the zero page, 4 before it was on. */
	u64 stop_reason;
	/* 0 off, 1 building its parity, 2 built, 3 on, 4 stopped. */
	u32 state;
	/* Merges of safe steps given up, to be made after a later step. */
	u32 folds_given_up;
};

static_assert(sizeof(struct virtax_heal) == 56, "struct virtax_heal is 56 bytes, as abi.zig and src/abi.rs have it");
static_assert(sizeof(struct virtax_heal_counts) == 176, "struct virtax_heal_counts is 176 bytes, as abi.zig and src/abi.rs have it");

#define VIRTAX_MEMORY_HEAL_ON _IOWR(VIRTAX_KIND, 4, struct virtax_heal)
#define VIRTAX_MEMORY_HEAL_BUILD _IOWR(VIRTAX_KIND, 5, struct virtax_heal)
#define VIRTAX_MEMORY_HEAL_STEP _IOWR(VIRTAX_KIND, 6, struct virtax_heal)
#define VIRTAX_MEMORY_HEAL_SAFE _IOWR(VIRTAX_KIND, 7, struct virtax_heal)
#define VIRTAX_MEMORY_HEAL_BACK _IOWR(VIRTAX_KIND, 8, struct virtax_heal)
#define VIRTAX_MEMORY_HEAL_NOW _IOWR(VIRTAX_KIND, 9, struct virtax_heal)
#define VIRTAX_MEMORY_HEAL_PATROL _IOWR(VIRTAX_KIND, 10, struct virtax_heal)
#define VIRTAX_MEMORY_HEAL_OFF _IOWR(VIRTAX_KIND, 11, struct virtax_heal)
#define VIRTAX_MEMORY_HEAL_COUNTS _IOWR(VIRTAX_KIND, 12, struct virtax_heal_counts)

#define VIRTAX_STORAGE_OUTGOING _IOWR(VIRTAX_KIND, 1, struct virtax_open)
#define VIRTAX_STORAGE_INCOMING _IOWR(VIRTAX_KIND, 2, struct virtax_open)
#define VIRTAX_STORAGE_PAGES _IOWR(VIRTAX_KIND, 3, struct virtax_runs)
#define VIRTAX_STORAGE_FINISH _IO(VIRTAX_KIND, 4)

#endif
