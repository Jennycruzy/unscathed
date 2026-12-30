#include <linux/highmem.h>
#include <linux/page-flags.h>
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
 * is the whole server's panic.
 */
static bool virtax_survives __ro_after_init;

void __init virtax_heal_init(void)
{
#if defined(CONFIG_X86) && defined(CONFIG_ARCH_HAS_COPY_MC) && defined(CONFIG_MEMORY_FAILURE) && defined(CONFIG_X86_MCE)
	virtax_survives = boot_cpu_has(X86_FEATURE_ERMS);
#endif
}

/* Always false on a kernel without CONFIG_MEMORY_FAILURE, which marks none. */
bool virtax_heal_bad(struct page *page)
{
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

#ifdef VIRTAX_TEST_HOOKS
#include <linux/moduleparam.h>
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
static const char *const virtax_heal_places[] = { "own", "below", "kept" };

static int virtax_heal_hit_set(const char *value, const struct kernel_param *param)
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
	return virtax_heal_hit_at(memory, region, place, page);
}

static const struct kernel_param_ops virtax_heal_hit_ops = {
	.set = virtax_heal_hit_set,
};
module_param_cb(heal_hit, &virtax_heal_hit_ops, NULL, 0200);
MODULE_PARM_DESC(heal_hit, "for tests: \"<memory> <region> own|below|kept <page>\" destroys that page's bytes, has its frame marked, and unmaps it");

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

/* MF_SW_SIMULATED: no hardware reported this frame, so the kernel counts no hardware error. */
int virtax_heal_destroy(struct page *page)
{
#ifdef CONFIG_MEMORY_FAILURE
	void *address = kmap_local_page(page);

	get_random_bytes(address, PAGE_SIZE);
	kunmap_local(address);
	WRITE_ONCE(heal_frame, page_to_pfn(page));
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
#endif

bool virtax_heal_survives(void)
{
#ifdef VIRTAX_TEST_HOOKS
	if (READ_ONCE(heal_no_erms))
		return false;
#endif
	return virtax_survives;
}
