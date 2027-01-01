#include <linux/highmem.h>
#include <linux/moduleparam.h>
#include <linux/page-flags.h>
#include <linux/xxhash.h>
#ifdef CONFIG_X86
#include <asm/cpufeature.h>
#endif

#include "virtax.h"

/*
 * Whether this host can lose a page and go on: said once, as the module
 * loads. The kernel must mark a lost page (CONFIG_MEMORY_FAILURE) and take
 * the machine check of one (CONFIG_X86_MCE), and a kernel read of it must
 * end in an error: copy_mc_to_kernel does that with the processor's fast
 * string copy (ERMS), and without it is a plain memcpy, whose machine check
 * is the whole server's panic. The sums healing checks pages by are the
 * kernel's (CONFIG_XXHASH).
 */
static bool virtax_survives __ro_after_init;

void __init virtax_heal_init(void)
{
#if defined(CONFIG_X86) && defined(CONFIG_ARCH_HAS_COPY_MC) && defined(CONFIG_MEMORY_FAILURE) && defined(CONFIG_X86_MCE) && \
	IS_REACHABLE(CONFIG_XXHASH)
	virtax_survives = boot_cpu_has(X86_FEATURE_ERMS);
#endif
}

#ifdef VIRTAX_TEST_HOOKS
/* The one page of zeros is every machine's: a test has it taken for lost, and does not destroy it. */
static bool heal_zero_lost;
module_param(heal_zero_lost, bool, 0600);
MODULE_PARM_DESC(heal_zero_lost, "for tests: the module takes its page of zeros for lost");
#endif

/* Always false on a kernel without CONFIG_MEMORY_FAILURE, which marks none. */
bool virtax_heal_bad(struct page *page)
{
#ifdef VIRTAX_TEST_HOOKS
	if (READ_ONCE(heal_zero_lost) && page == virtax_zero_page())
		return true;
#endif
	return PageHWPoison(page);
}

/*
 * Copies `from` into `into`, and says whether it could: a page marked is not
 * read at all, and one whose memory answers the read with a machine check
 * fails the copy and is marked (copy_mc_highpage queues that), where a plain
 * copy would take the server down.
 */
bool virtax_heal_read(struct page *into, struct page *from)
{
	return !virtax_heal_bad(from) && copy_mc_highpage(into, from) == 0;
}

/* As virtax_heal_read, `length` bytes from `offset` on, each to its own place in `into`. */
bool virtax_heal_read_part(struct page *into, struct page *from, size_t offset, size_t length)
{
	unsigned long left;
	void *source;
	void *target;

	if (virtax_heal_bad(from))
		return false;
	source = kmap_local_page(from);
	target = kmap_local_page(into);
	left = copy_mc_to_kernel(target + offset, source + offset, length);
	kunmap_local(target);
	kunmap_local(source);
	if (left)
		memory_failure_queue(page_to_pfn(from), 0);
	return !left;
}

/*
 * The number a page of a healing region carries, in the field of its frame
 * the kernel leaves to the page's owner. The kernel reads nothing into it
 * without PagePrivate, and clears it when the frame is given out again.
 */
void virtax_heal_tag(struct page *page, u64 carried)
{
	if (READ_ONCE(page->private) != carried)
		WRITE_ONCE(page->private, carried);
}

u64 virtax_heal_tag_of(struct page *page)
{
	return READ_ONCE(page->private);
}

/* The sum of the page's bytes: never 0, which healing keeps for a page of zeros no layer has. */
u64 virtax_heal_sum(struct page *page, u64 seed)
{
#if IS_REACHABLE(CONFIG_XXHASH)
	void *address = kmap_local_page(page);
	u64 sum = xxh64(address, PAGE_SIZE, seed);

	kunmap_local(address);
	return sum ?: 1;
#else
	/* No memory heals on such a kernel (virtax_heal_init). */
	return 1;
#endif
}

/* Makes `into` the exclusive or of itself and `with`. */
void virtax_heal_combine(struct page *into, struct page *with)
{
	const u64 *from = kmap_local_page(with);
	u64 *to = kmap_local_page(into);
	size_t word;

	for (word = 0; word < PAGE_SIZE / sizeof(*to); word++)
		to[word] ^= from[word];
	kunmap_local(to);
	kunmap_local(from);
}

#ifdef VIRTAX_TEST_HOOKS
#include <linux/random.h>
#include <linux/string.h>

#include "abi.h"

static bool heal_no_erms;
module_param(heal_no_erms, bool, 0600);
MODULE_PARM_DESC(heal_no_erms, "for tests: the module takes the processor for one that cannot read a lost page and go on");

static ulong heal_frame;
module_param(heal_frame, ulong, 0400);
MODULE_PARM_DESC(heal_frame, "for tests: the number of the frame heal_hit last destroyed");

/*
 * For the module's tests: "<memory> <region> <place> <page>" destroys a page
 * of the memory's region, counted from the one last mapped into it. Its bytes
 * are written over with random ones and the kernel marks its frame, as it
 * does after a machine check; the trap itself is what is missing, and the
 * page is taken out of the region's mappings in its stead.
 */
static const char *const virtax_heal_places[] = { "own", "below", "kept", "safe", "frozen", "parity", "next_parity", "sum" };

static int virtax_heal_hit_said(const char *value, bool marked)
{
	char memory[VIRTAX_NAME_SIZE] = "";
	char named[16];
	u64 page;
	u32 region;
	int place;

	if (sscanf(value, "%63s %u %15s %llu", memory, &region, named, &page) != 4)
		return -EINVAL;
	place = sysfs_match_string(virtax_heal_places, named);
	if (place < 0)
		return place;
	return virtax_heal_hit_at(memory, region, place, page, marked);
}

static int virtax_heal_hit_set(const char *value, const struct kernel_param *param)
{
	return virtax_heal_hit_said(value, true);
}

static const struct kernel_param_ops virtax_heal_hit_ops = {
	.set = virtax_heal_hit_set,
};
module_param_cb(heal_hit, &virtax_heal_hit_ops, NULL, 0200);
MODULE_PARM_DESC(heal_hit, "for tests: \"<memory> <region> own|below|kept|safe|frozen|parity|next_parity <page>\" destroys that page's bytes, has its frame marked, and unmaps it; of parity the page is its group");

/*
 * As heal_hit, but nothing marks the frame, nor unmaps the page: memory that
 * changed and told no one. Such may be the sum of a page too.
 */
static int virtax_heal_change_set(const char *value, const struct kernel_param *param)
{
	return virtax_heal_hit_said(value, false);
}

static const struct kernel_param_ops virtax_heal_change_ops = {
	.set = virtax_heal_change_set,
};
module_param_cb(heal_change, &virtax_heal_change_ops, NULL, 0200);
MODULE_PARM_DESC(heal_change, "for tests: as heal_hit, but the frame is not marked and the page stays mapped; or of sum, the sum kept of the page is changed");

/*
 * "<memory> <region> <first page> <count>": a stretch of the memory is lost at
 * one instant, every page the host has of it: those of the safe step, of the
 * frozen one and of the open one. No lock of healing's is let go of between the
 * first and the last, so none is healed before all are lost. Read, it is how
 * many pages of the safe step it destroyed last.
 */
static u64 virtax_heal_stretched;

static int virtax_heal_hit_stretch_set(const char *value, const struct kernel_param *param)
{
	char memory[VIRTAX_NAME_SIZE] = "";
	u64 first, count;
	u32 region;

	if (sscanf(value, "%63s %u %llu %llu", memory, &region, &first, &count) != 4)
		return -EINVAL;
	return virtax_heal_hit_stretch(memory, region, first, count, &virtax_heal_stretched);
}

static int virtax_heal_hit_stretch_get(char *buffer, const struct kernel_param *param)
{
	return sysfs_emit(buffer, "%llu\n", virtax_heal_stretched);
}

static const struct kernel_param_ops virtax_heal_hit_stretch_ops = {
	.set = virtax_heal_hit_stretch_set,
	.get = virtax_heal_hit_stretch_get,
};
module_param_cb(heal_hit_stretch, &virtax_heal_hit_stretch_ops, NULL, 0600);
MODULE_PARM_DESC(heal_hit_stretch, "for tests: \"<memory> <region> <first page> <count>\" destroys every page the host has of that stretch at one instant; reads how many of them were of the safe step");

/* As heal_hit, "<layer> <page>": a page of a layer no region lies on, one still being received among them. */
static int virtax_heal_hit_layer_set(const char *value, const struct kernel_param *param)
{
	char layer[VIRTAX_NAME_SIZE] = "";
	u64 page;

	if (sscanf(value, "%63s %llu", layer, &page) != 2)
		return -EINVAL;
	return virtax_heal_hit_layer(layer, page);
}

static const struct kernel_param_ops virtax_heal_hit_layer_ops = {
	.set = virtax_heal_hit_layer_set,
};
module_param_cb(heal_hit_layer, &virtax_heal_hit_layer_ops, NULL, 0200);
MODULE_PARM_DESC(heal_hit_layer, "for tests: \"<layer> <page>\" destroys that page of a layer no region lies on, and has its frame marked");

/*
 * For the module's tests: a memory's name written has every group of its
 * regions checked against its pages, their sums and its parity; read, it is
 * the first wrong group plus one, or 0.
 */
static u64 virtax_heal_wrong;

static int virtax_heal_audit_set(const char *value, const struct kernel_param *param)
{
	char memory[VIRTAX_NAME_SIZE] = "";

	if (sscanf(value, "%63s", memory) != 1)
		return -EINVAL;
	return virtax_heal_audit_at(memory, &virtax_heal_wrong);
}

static int virtax_heal_audit_get(char *buffer, const struct kernel_param *param)
{
	return sysfs_emit(buffer, "%llu\n", virtax_heal_wrong);
}

static const struct kernel_param_ops virtax_heal_audit_ops = {
	.set = virtax_heal_audit_set,
	.get = virtax_heal_audit_get,
};
module_param_cb(heal_audit, &virtax_heal_audit_ops, NULL, 0600);
MODULE_PARM_DESC(heal_audit, "for tests: a memory's name has its parity and sums checked against its pages; reads the first wrong group plus one, or 0");

/*
 * For the module's tests: set to N, the N-th allocation healing makes from
 * then on, in turning on, building, freezing a step, making it safe or going
 * back, fails, as on a host short of memory: its own, a page, or one of the
 * freeze or the merge it makes. It counts down to 0.
 */
static uint fail_heal_alloc;
module_param(fail_heal_alloc, uint, 0600);
MODULE_PARM_DESC(fail_heal_alloc, "for tests: N has the N-th allocation healing makes from then on fail; it counts down");
static struct task_struct *virtax_heal_allocating;

void virtax_heal_allocates(bool now)
{
	WRITE_ONCE(virtax_heal_allocating, now ? current : NULL);
}

bool virtax_heal_alloc_fails(void)
{
	uint left = READ_ONCE(fail_heal_alloc);

	if (!left || READ_ONCE(virtax_heal_allocating) != current)
		return false;
	WRITE_ONCE(fail_heal_alloc, left - 1);
	return left == 1;
}

static uint hold_heal_off;
module_param(hold_heal_off, uint, 0600);
MODULE_PARM_DESC(hold_heal_off, "for tests: 1 holds the next turning off of healing once a region's pages are moved, before its chain is put back, reading 2 while held, until set to 0");

void virtax_hold_heal_off(void)
{
	virtax_hold(&hold_heal_off);
}

static uint hold_heal_rebuilt;
module_param(hold_heal_rebuilt, uint, 0600);
MODULE_PARM_DESC(hold_heal_rebuilt, "for tests: 1 holds the next page made again from its group before it takes the lost one's place, reading 2 while held, until set to 0");

void virtax_hold_heal_rebuilt(void)
{
	virtax_hold(&hold_heal_rebuilt);
}

static uint hold_heal_switch;
module_param(hold_heal_switch, uint, 0600);
MODULE_PARM_DESC(hold_heal_switch, "for tests: 1 holds the next step gone through before it is switched in as safe, reading 2 while held, until set to 0");

void virtax_hold_heal_switch(void)
{
	virtax_hold(&hold_heal_switch);
}

static uint hold_heal_safe_read;
module_param(hold_heal_safe_read, uint, 0600);
MODULE_PARM_DESC(hold_heal_safe_read, "for tests: 1 holds the making safe of the next step once it has read the pages of one group, reading 2 while held, until set to 0");

void virtax_hold_heal_safe_read(void)
{
	virtax_hold(&hold_heal_safe_read);
}

static uint hold_heal_fold;
module_param(hold_heal_fold, uint, 0600);
MODULE_PARM_DESC(hold_heal_fold, "for tests: 1 holds the next merge of safe steps once their pages are gathered, before they are put in their place, reading 2 while held, until set to 0");

void virtax_hold_heal_fold(void)
{
	virtax_hold(&hold_heal_fold);
}

static uint hold_heal_back;
module_param(hold_heal_back, uint, 0600);
MODULE_PARM_DESC(hold_heal_back, "for tests: 1 holds the next step back once the regions have their safe layers again, before the pages it dropped are unmapped, reading 2 while held, until set to 0");

void virtax_hold_heal_back(void)
{
	virtax_hold(&hold_heal_back);
}

/*
 * Writes random bytes over the page and, `marked`, has the kernel mark its
 * frame. MF_SW_SIMULATED: no hardware reported this frame, so the kernel
 * counts no hardware error.
 */
int virtax_heal_destroy(struct page *page, bool marked)
{
#ifdef CONFIG_MEMORY_FAILURE
	void *address = kmap_local_page(page);

	get_random_bytes(address, PAGE_SIZE);
	kunmap_local(address);
	WRITE_ONCE(heal_frame, page_to_pfn(page));
	if (!marked)
		return 0;
	/*
	 * It answers an error: the page is on no list the kernel could take it
	 * from. What counts is that it marked the frame before it found that.
	 */
	memory_failure(page_to_pfn(page), MF_SW_SIMULATED);
	return virtax_heal_bad(page) ? 0 : -EIO;
#else
	return -EOPNOTSUPP;
#endif
}

/*
 * As virtax_heal_destroy, for thousands at one instant: memory_failure() waits
 * on every processor for each page, so the frame is marked as it would mark it.
 */
void virtax_heal_wipe(struct page *page)
{
#ifdef CONFIG_MEMORY_FAILURE
	void *address = kmap_local_page(page);

	get_random_bytes(address, PAGE_SIZE);
	kunmap_local(address);
	SetPageHWPoison(page);
#endif
}

#else

/* Built without the tests' hooks (VIRTAX_MODULE_TEST_HOOKS): no allocation is made to fail. */
bool virtax_heal_alloc_fails(void)
{
	return false;
}

#endif

bool virtax_heal_survives(void)
{
#ifdef VIRTAX_TEST_HOOKS
	if (READ_ONCE(heal_no_erms))
		return false;
#endif
	return virtax_survives;
}
