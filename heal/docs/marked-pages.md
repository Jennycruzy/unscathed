# Pages whose memory is destroyed

When memory a page lies in is destroyed, the kernel marks the page's frame
(`PageHWPoison`). It does no more for the host module's pages: they are on no
list of the kernel's, so it neither unmaps nor replaces them. What the module
does with a marked page, whether or not its memory is healing:

| Where the module meets it | What it does | Code |
|---|---|---|
| A fault on the page | Never maps it. The page is taken out of the region's mappings and the access is answered with a bus error that says memory is gone, and where (`BUS_MCEERR_AR`): the fault answers `VM_FAULT_HWPOISON` | `worker/kernel/zig/fault.zig`, `served` |
| A write that would copy it up from a layer below | Does not read it. The own layer is given nothing, nothing is told written, and the write is answered as above | `worker/kernel/zig/Chain.zig`, `owned` |
| A fault nearby, mapping the pages around one brought back | Leaves it out | `worker/kernel/zig/fault.zig`, `around` |
| Putting pages away | Leaves it in memory: brought back it would come in another frame, unmarked. A page of a layer's file is dropped, and read again from the file | `worker/kernel/zig/Away.zig`, `evict` |
| A page put away and kept in memory until its batch is written back | Answers it as lost until then, and never reads the file in its stead: only the write-back says whether the file has it | `worker/kernel/c/away.c`, `virtax_kept_copy` |
| `control.read`: a region read for a move or a capture | Fails with `EHWPOISON` | `worker/kernel/zig/read.zig`, `copied` |
| `control.export`: a layer written out to a file | Fails with `EHWPOISON`; the file is not the layer | `worker/kernel/c/store.c`, `virtax_store_read` |
| A read of a layer from `/dev/virtax-storage` | Fails with a medium error (`ENODATA`, the error of `BLK_STS_MEDIUM`). A page of a layer's file is read again from the file | `worker/kernel/zig/storage.zig`, `virtax_storage_page` |
| A write to `/dev/virtax-storage` over a part of the page | Fails with a medium error, as the rest of the page is needed. A write over all of it puts a new page in its place | `worker/kernel/c/store.c`, `virtax_store_lay` |

None of these gives out zeros for the page, or what is left of its bytes. A
page is read only into another page of the module's, so that a read which ends
in an error has given nobody anything, and what goes on to the caller or to a
file is that copy.

Any of these reads may also be the first to meet destroyed memory. Each copies
with `copy_mc_to_kernel`, which ends in an error where a plain copy would panic
the server, and has the frame marked (`worker/kernel/c/heal.c`, `virtax_heal_read`).
That needs a processor with fast string copies (ERMS) and a kernel with
`CONFIG_MEMORY_FAILURE` and `CONFIG_X86_MCE`. On a host without them the module
loads and runs as ever, and refuses to turn healing on
(`cannot_survive_bad_read`).

## While a memory heals

Once healing is on, a safe page that a fault, a copy-up, a read call, an export or
the storage device finds lost is made again first, and they go on with it; the
rows above are then what they do when it cannot be. Before that a page lost is
answered as above, as there is nothing yet to make it again from, and the memory
says that it has stopped ([Healing](healing.md)).

## Trying it

The module's tests destroy pages with the parameters of a build with test hooks:

- `heal_hit`, written `<memory> <region> <place> <page>`: writes random
  bytes over a page of the region, has the kernel mark its frame, and unmaps the
  page. The place is `own`, the page its own layer holds; `below`, the one a write
  would copy; `kept`, the one kept until its batch is written back; and, where
  the region heals, `safe`, the one it has at the safe step, `frozen`, the one
  of the frozen step, `parity`, the parity page of the group whose number `<page>`
  is, or `next_parity`, the one it has once the frozen step is safe. Regions are
  counted from the one last mapped into the memory. The bytes are gone and the
  frame is marked; there is no hardware trap.
- `heal_change`: as `heal_hit`, but the frame is not marked, nor the page
  unmapped: memory that changed and told no one. With `sum` for the place, it is
  the sum kept of the page that changes.
- `heal_zero_lost`: set to 1, the module takes its page of zeros for lost.
- `heal_hit_layer`, written `<layer> <page>`: the same for a page of a layer no
  region lies on.
- `heal_frame`: the number of the frame last destroyed.
- `heal_no_erms`: set to 1, the module takes the processor for one without ERMS.

    VIRTAX_TRY_FILTER=heal:: worker/kernel/try/stock 6.17
