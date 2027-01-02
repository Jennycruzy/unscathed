#ifndef VIRTAX_H
#define VIRTAX_H

#include <linux/fs.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/mm.h>
#include <linux/types.h>
#include <linux/version.h>
#include <linux/xarray.h>

#define VIRTAX_CAN_INSERT (LINUX_VERSION_CODE >= KERNEL_VERSION(6, 17, 0))
#define VIRTAX_CAN_ORDER_FOLIOS (LINUX_VERSION_CODE >= KERNEL_VERSION(6, 11, 0))

int virtax_host_ready(void);
int virtax_control_ioctl(unsigned int command, void *argument);
void *virtax_memory_take(const char *name, u64 *size, void **inode, bool open);
void virtax_memory_give(void *memory, bool open);
void virtax_memory_sealed(void *memory);
void virtax_memory_laid(void *memory);
void virtax_nap(void);
void virtax_full_barrier(void);
void *virtax_taken_memory(struct file *file);
void virtax_storage_pages(void *layer, u64 first, u64 count, struct page **bounces, struct page **pages);
int virtax_fault(void *memory, u64 offset, struct vm_fault *vmf, bool write, struct page *current_page);
u64 virtax_release(void *memory, u64 first, u64 count);
int virtax_storage_open(const char *name, bool incoming, void **layer, u64 *size);
void virtax_storage_close(void *layer, bool incoming);
int virtax_storage_runs(void *layer, u64 to, u64 capacity, u64 *count);
struct page *virtax_storage_page(void *layer, u64 index, struct page *bounce);
int virtax_storage_ready(void *layer, u64 first, u64 count, struct page **pages, bool *fresh, u64 *ready);
int virtax_storage_lay(void *layer, u64 first, u64 count, struct page **pages, bool *fresh, u64 offset,
		       u64 bytes, u64 *laid);
void virtax_storage_finish(void *layer);
void virtax_host_forget(void);
int virtax_heal_ioctl(void *memory, void *holder, u32 command, void *argument);
void virtax_heal_let_go(void *memory, void *holder);
int virtax_heal_audit_at(const char *memory, u64 *wrong);
int virtax_heal_hit_at(const char *memory, u32 region, u32 place, u64 index, bool marked);
int virtax_heal_hit_stretch(const char *memory, u32 region, u64 first, u64 count, u64 *safe);
void virtax_heal_wipe(struct page *page);
int virtax_heal_hit_layer(const char *layer, u64 index);

void virtax_heal_init(void);
bool virtax_heal_survives(void);
bool virtax_heal_bad(struct page *page);
bool virtax_heal_read(struct page *into, struct page *from);
bool virtax_heal_read_part(struct page *into, struct page *from, size_t offset, size_t length);
void virtax_heal_tag(struct page *page, u64 carried);
u64 virtax_heal_tag_of(struct page *page);
u64 virtax_heal_sum(struct page *page, u64 seed);
void virtax_heal_combine(struct page *into, struct page *with);
struct mutex *virtax_heal_lock_new(void);
void virtax_heal_lock_free(struct mutex *lock);
void virtax_heal_lock(struct mutex *lock);
void virtax_heal_unlock(struct mutex *lock);
struct frame_watch;
void virtax_watch_init(void);
void virtax_watch_exit(void);
struct frame_watch *virtax_watch_new(int descriptor, int *failed);
void virtax_watch_free(struct frame_watch *watch);
void virtax_watch_signal(struct frame_watch *watch);
bool virtax_watch_next(struct frame_watch *watch, u64 *frame);
bool virtax_watch_missed(struct frame_watch *watch);
void virtax_watch_miss(struct frame_watch *watch);
void virtax_frame_lost(u64 frame);
struct page *virtax_frame_page(u64 frame);
u64 virtax_now_us(void);
int virtax_heal_destroy(struct page *page, bool marked);
void virtax_heal_allocates(bool now);
void virtax_hold_heal_off(void);
void virtax_hold_heal_fold(void);
void virtax_hold_heal_safe_read(void);
void virtax_hold_heal_switch(void);
void virtax_hold_heal_rebuilt(void);
void virtax_hold_heal_back(void);
void virtax_hold(uint *hook);
bool virtax_heal_alloc_fails(void);

u64 virtax_held_pages(void);
#define VIRTAX_RUN_PAGES 64

void virtax_away_free_slot(u64 slot);
int virtax_page_to_user(u64 to, struct page *page);
int virtax_page_from_user(struct page *page, u64 from);
int virtax_store_set(struct xarray *store, u64 index, struct page *page);
void virtax_store_move(struct xarray *from, struct xarray *to, u64 index);
bool virtax_store_swap(struct xarray *store, u64 index, struct page *lost, struct page *page);
bool virtax_store_next_bad(struct xarray *store, u64 *index, u64 end);
struct page *virtax_zero_page(void);
struct page *virtax_store_unzero(struct xarray *store, u64 index, struct page *page);
bool virtax_page_is_zero(struct page *page);
void virtax_resched(void);
bool virtax_insert_near(struct vm_fault *vmf, long offset, struct page *page);
u32 virtax_fault_waiting(struct vm_fault *vmf);
bool virtax_inode_mapped(struct inode *inode);
void virtax_store_counts(struct xarray *store, u64 *held, u64 *away);
void virtax_kept_add(u64 slot, struct page *page);
struct page *virtax_kept_take(u64 slot);
struct page *virtax_kept_get(u64 slot);
void virtax_away_report_failed(int failure, u64 pages, u64 restored, bool with_next);
u64 virtax_random(void);
bool virtax_store_restore(struct xarray *store, u64 index, u64 slot, struct page *page);
void virtax_store_hold(struct xarray *store);
void virtax_store_put(struct xarray *store);
int virtax_kept_copy(u64 slot, struct page *into);
bool virtax_fail_writeback(void);
bool virtax_fail_read(void);
void virtax_hold_writeback(void);
bool virtax_refuse_runs_buffer(void);
void virtax_hold_written_taken(void);
void virtax_hold_written_protected(void);
void virtax_hold_write(void);
u64 virtax_names_as_loaded_anew(void);
void virtax_hold_freeze_protect(void);
void virtax_hold_freeze_faults(void);
void virtax_hold_merge_gathering(void);
void virtax_hold_merge_gathered(void);
void virtax_hold_copied(void);
void virtax_hold_looked(void);
void virtax_fault_release(struct vm_fault *vmf);
u32 virtax_fault_retry(void);
u32 virtax_fault_nopage(void);
bool virtax_fault_of_processor(void);
void virtax_file_tidy(struct file *file, u64 listed);
u64 virtax_file_cached(struct file *file);
int virtax_away_read(u64 slot, struct page *into);
u64 virtax_away_work(void);
u64 virtax_away_now(void);
void virtax_away_kick(void);
void virtax_away_writer_waits(void);
void virtax_away_writer_done(void);
bool virtax_away_hurried(void);
void virtax_away_found_full(void);
void virtax_away_pause(void);
void virtax_away_rest(void);
void virtax_away_hold_read(void);
void virtax_away_hold_judged(void);
u32 virtax_away_steered(void);
void virtax_away_hold_listed(void);
bool virtax_away_dying(void);
void virtax_away_flush_soon(void);
void virtax_away_flush(void);
bool virtax_away_listed(void);
void virtax_away_freed(void);
u64 virtax_away_seen(void);
int virtax_away_wait(u64 seen);
int virtax_away_start(void);
void virtax_away_stop(void);
struct page *virtax_store_read(struct xarray *store, u64 index, struct page *bounce, int *failed);

void virtax_parallel(void (*run)(void *context, u32 part, u32 parts), void *context, u32 parts);
void *virtax_alloc(size_t size);
void virtax_free(void *pointer);
int virtax_copy_to_user(u64 to, const void *from, size_t size);
void virtax_lock(void);
void virtax_unlock(void);
struct mutex *virtax_buckets_new(u32 count);
void virtax_buckets_free(struct mutex *table);
void virtax_bucket_lock(struct mutex *table, u32 bucket);
void virtax_bucket_unlock(struct mutex *table, u32 bucket);
void *virtax_store_new(void);
void virtax_store_free(struct xarray *store);
struct page *virtax_store_get(struct xarray *store, u64 index);
struct page *virtax_store_get_ref(struct xarray *store, u64 index);
u64 virtax_store_slot(struct xarray *store, u64 index);
u64 virtax_store_entry(struct xarray *store, u64 index);
struct page *virtax_store_look(struct xarray *store, u64 index, u64 *entry);
bool virtax_store_absent(struct xarray *store, u64 index);
struct page *virtax_store_offer(struct xarray *store, u64 index, struct page *page, int *failed);
int virtax_store_lay(struct xarray *store, u64 first, u64 count, struct page **pages, bool *fresh, u64 offset,
		     u64 bytes, u64 *laid);
bool virtax_store_put_away(struct xarray *store, u64 index, struct page *page, u64 slot);
struct page *virtax_store_bring(struct xarray *store, u64 index, u64 entry, struct page *page, bool *brought);
struct page *virtax_store_take(struct xarray *store, u64 index);
bool virtax_store_drop(struct xarray *store, u64 index, struct page *page);
void virtax_store_mark_absent(struct xarray *store, u64 index);
bool virtax_store_next(struct xarray *store, u64 *index);
bool virtax_store_next_page(struct xarray *store, u64 *index);
int virtax_store_export(struct xarray *store, struct file *file, u64 *reached);
struct page *virtax_page_new(void);
void virtax_page_put(struct page *page);
void virtax_page_get(struct page *page);
bool virtax_page_mapped(struct page *page);
u64 virtax_page_frame(struct page *page);
vm_fault_t virtax_insert(struct vm_fault *vmf, struct page *page, bool write);
struct file *virtax_file_open(const char *path, bool write, u64 *size);
void virtax_file_close(struct file *file);
int virtax_file_page(struct file *file, u64 index, struct page *page);
int virtax_file_data(struct file *file, u64 from, u64 *data, u64 *hole);
bool virtax_fail_look(void);
struct file *virtax_file_open_away(const char *path, u64 *size);
bool virtax_file_in_memory(struct file *file);
int virtax_file_write_at(struct file *file, u64 index, struct page *page);
int virtax_file_read_at(struct file *file, u64 index, struct page *page);
int virtax_file_write_run(struct file *file, u64 first, struct page **pages, u32 count);
int virtax_file_read_run(struct file *file, u64 first, struct page **pages, u32 count);
int virtax_file_start(struct file *file, u64 first, u64 last);
void virtax_file_finish(struct file *file, u64 first, u64 last);
int virtax_file_written_back(struct file *file);
struct file *virtax_file_open_direct(const char *path);
void *virtax_inode_new(void);
void virtax_inode_free(struct inode *inode);
void virtax_zap(struct inode *inode, u64 first, u64 count);
bool virtax_protect(struct inode *inode, u64 first, u64 count);

int virtax_pages_init(void);
void virtax_pages_exit(void);
int virtax_inodes_init(void);
void virtax_inodes_exit(void);

extern const struct vm_operations_struct virtax_memory_vm_operations;
extern struct miscdevice virtax_control_device;
extern struct miscdevice virtax_memory_device;
extern struct miscdevice virtax_storage_device;

#endif
