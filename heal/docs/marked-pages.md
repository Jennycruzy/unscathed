# Pages whose memory is destroyed

When memory a page lies in is destroyed, the kernel marks the page's frame
(`PageHWPoison`). It does no more for the host module's pages: they are on no
list of the kernel's, so it neither unmaps nor replaces them. What the module
does with a marked page, whether or not its memory is healing:

| Where the module meets it | What it does | Code |
|---|---|---|
| A fault on the page | Never maps it. The page is taken out of the region's mappings and the access is answered with a bus error that says memory is gone, and where (`BUS_MCEERR_AR`). KVM's lookup of the page is answered the same way | `worker/kernel/zig/fault.zig`, `served` |
| A write that would copy it up from a layer below | Does not read it. The own layer is given nothing, nothing is told written, and the write is answered as above | `worker/kernel/zig/Chain.zig`, `owned` |
| A fault nearby, mapping the pages around one brought back | Leaves it out | `worker/kernel/zig/fault.zig`, `around` |
| Putting pages away | Leaves it in memory: brought back it would come in another frame, unmarked. A page of a layer's file is dropped, and read again from the file | `worker/kernel/zig/Away.zig`, `evict` |

A copy up may also be the first to read destroyed memory. It copies with
`copy_mc_to_kernel`, which ends in an error where a plain copy would panic the
server, and has the frame marked (`worker/kernel/c/heal.c`, `virtax_heal_read`).
That needs a processor with fast string copies (ERMS) and a kernel with
`CONFIG_MEMORY_FAILURE` and `CONFIG_X86_MCE`. On a host without them the module
loads and runs as ever, and refuses to turn healing on
(`cannot_survive_bad_read`).

## The calls

The calls on `/dev/virtax-memory` that heal a memory are part of ABI 3
(`worker/kernel/c/abi.h`, `VIRTAX_MEMORY_HEAL_*`; in Rust, `Memory::heal_on`
and those beside it). This module declares them and heals no memory yet:
`HEAL_COUNTS` answers that healing is off, and every other call is refused as
`not_healing`.

## Trying it

The module's tests destroy pages with the parameters of a build with test hooks:

- `heal_hit`, written `<memory> <region> own|below <page>`: writes random bytes
  over the page the region's own layer holds, or the one a write would copy,
  has the kernel mark its frame, and unmaps the page. Regions are counted from
  the one last mapped into the memory. The bytes are gone and the frame is
  marked; there is no hardware trap.
- `heal_frame`: the number of the frame last destroyed.
- `heal_no_erms`: set to 1, the module takes the processor for one without ERMS.

    VIRTAX_TRY_FILTER=heal:: worker/kernel/try/stock 6.17
