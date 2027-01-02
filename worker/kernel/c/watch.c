#include <linux/eventfd.h>
#include <linux/kfifo.h>
#include <linux/ktime.h>
#include <linux/list.h>
#include <linux/memory_hotplug.h>
#include <linux/spinlock.h>
#ifdef CONFIG_X86_MCE
#include <asm/mce.h>
#endif

#include "virtax.h"

/*
 * The frames the kernel says are lost, kept for each memory that heals until
 * the call that heals them (Memory.zig, HEAL_NOW) takes them. Whose a frame
 * is only that call finds out: every watch is given every frame.
 */
struct frame_watch {
	struct list_head listed;
	/* The eventfd its caller gave, or NULL. */
	struct eventfd_ctx *wake;
	/* More came than there is room for: only a look at every page finds them all. */
	bool missed;
	DECLARE_KFIFO(frames, u64, 64);
};

static LIST_HEAD(virtax_watches);
/* Guards the list and every watch's frames. Taken with any lock of the module held, and takes only the eventfd's. */
static DEFINE_SPINLOCK(virtax_watching);

/* `descriptor`: the eventfd to signal, or -1. NULL on a failure, `*failed` saying which. */
struct frame_watch *virtax_watch_new(int descriptor, int *failed)
{
	struct frame_watch *watch = virtax_alloc(sizeof(*watch));

	*failed = -ENOMEM;
	if (!watch)
		return NULL;
	if (descriptor != -1) {
		watch->wake = eventfd_ctx_fdget(descriptor);
		if (IS_ERR(watch->wake)) {
			*failed = PTR_ERR(watch->wake);
			virtax_free(watch);
			return NULL;
		}
	}
	INIT_KFIFO(watch->frames);
	spin_lock(&virtax_watching);
	list_add(&watch->listed, &virtax_watches);
	spin_unlock(&virtax_watching);
	*failed = 0;
	return watch;
}

void virtax_watch_free(struct frame_watch *watch)
{
	spin_lock(&virtax_watching);
	list_del(&watch->listed);
	spin_unlock(&virtax_watching);
	if (watch->wake)
		eventfd_ctx_put(watch->wake);
	virtax_free(watch);
}

/* Tells the caller that there is something to heal. */
void virtax_watch_signal(struct frame_watch *watch)
{
	if (!watch->wake)
		return;
#if LINUX_VERSION_CODE >= KERNEL_VERSION(6, 8, 0)
	eventfd_signal(watch->wake);
#else
	eventfd_signal(watch->wake, 1);
#endif
}

/* The next frame said to be lost. */
bool virtax_watch_next(struct frame_watch *watch, u64 *frame)
{
	bool one;

	spin_lock(&virtax_watching);
	one = kfifo_get(&watch->frames, frame);
	spin_unlock(&virtax_watching);
	return one;
}

/* Whether frames were said to be lost that are not among those kept, since last asked. */
bool virtax_watch_missed(struct frame_watch *watch)
{
	bool missed;

	spin_lock(&virtax_watching);
	missed = watch->missed;
	watch->missed = false;
	spin_unlock(&virtax_watching);
	return missed;
}

/* Every page is to be looked at again: who was looking gave up. */
void virtax_watch_miss(struct frame_watch *watch)
{
	spin_lock(&virtax_watching);
	watch->missed = true;
	spin_unlock(&virtax_watching);
}

/* Has every memory that heals look at the frame. Takes none of the module's locks but the watches' own. */
void virtax_frame_lost(u64 frame)
{
	struct frame_watch *watch;

	spin_lock(&virtax_watching);
	list_for_each_entry(watch, &virtax_watches, listed) {
		if (!kfifo_put(&watch->frames, frame))
			watch->missed = true;
		virtax_watch_signal(watch);
	}
	spin_unlock(&virtax_watching);
}

/* A clock that only goes forward. */
u64 virtax_now_us(void)
{
	return ktime_to_us(ktime_get());
}

/* The page of a frame, or NULL where the kernel has no memory there. */
struct page *virtax_frame_page(u64 frame)
{
	return pfn_to_online_page(frame);
}

#ifdef CONFIG_X86_MCE
/*
 * What the processor reported, told by the kernel from a thread of its own
 * once it has looked itself: at the lowest priority this comes after the
 * kernel has marked the frame. A corrected error lost nothing.
 */
static int virtax_reported(struct notifier_block *notifier, unsigned long action, void *data)
{
	struct mce *report = data;

	if (report && (report->status & MCI_STATUS_UC) && mce_is_memory_error(report) && mce_usable_address(report))
		virtax_frame_lost((report->addr & MCI_ADDR_PHYSADDR) >> PAGE_SHIFT);
	return NOTIFY_DONE;
}

static struct notifier_block virtax_reports = {
	.notifier_call = virtax_reported,
	.priority = MCE_PRIO_LOWEST,
};

void virtax_watch_init(void)
{
	mce_register_decode_chain(&virtax_reports);
}

void virtax_watch_exit(void)
{
	mce_unregister_decode_chain(&virtax_reports);
}
#else
/* No memory heals on such a kernel (virtax_heal_init). */
void virtax_watch_init(void)
{
}

void virtax_watch_exit(void)
{
}
#endif

#if defined(VIRTAX_TEST_HOOKS) && defined(CONFIG_X86_MCE)
#include <linux/moduleparam.h>

/*
 * For the module's tests: "<frame> <uncorrected> <address>" is a report of the
 * processor's of a memory error in the frame, told as the kernel tells one;
 * `uncorrected` 0 for one the hardware corrected, `address` 0 for one that
 * does not say where. In the form an Intel processor gives it, or an AMD one
 * before its scalable machine check architecture, whose memory errors are of
 * bank 4. -EOPNOTSUPP where the kernel takes it for no memory error: the
 * processor is of another kind.
 */
static int virtax_heal_report_set(const char *value, const struct kernel_param *param)
{
	struct mce report = {};
	u32 uncorrected;
	u32 address;
	u64 frame;

	if (sscanf(value, "%llu %u %u", &frame, &uncorrected, &address) != 3)
		return -EINVAL;
	report.cpuvendor = boot_cpu_data.x86_vendor;
	report.status = MCI_STATUS_VAL | MCI_STATUS_EN | MCI_STATUS_MISCV;
	if (uncorrected)
		report.status |= MCI_STATUS_UC;
	if (address)
		report.status |= MCI_STATUS_ADDRV;
	if (report.cpuvendor == X86_VENDOR_INTEL) {
		/* A memory controller's read error, its address physical and good to a page. */
		report.status |= 0x9f;
		report.misc = (MCI_MISC_ADDR_PHYS << 6) | PAGE_SHIFT;
	} else {
		/* The memory controller's uncorrected error, extended code 8. */
		report.bank = 4;
		report.status |= 0x8 << 16;
	}
	report.addr = frame << PAGE_SHIFT;
	if (!mce_is_memory_error(&report) || (address && !mce_usable_address(&report)))
		return -EOPNOTSUPP;
	virtax_reported(&virtax_reports, 0, &report);
	return 0;
}

static const struct kernel_param_ops virtax_heal_report_ops = {
	.set = virtax_heal_report_set,
};
module_param_cb(heal_report, &virtax_heal_report_ops, NULL, 0200);
MODULE_PARM_DESC(heal_report, "for tests: \"<frame> <uncorrected> <address>\" is a memory error of the processor's in that frame, told as the kernel tells it");
#endif
