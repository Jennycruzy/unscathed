# Healing

Healing keeps parity over the memory of a machine, so that a page whose memory
is destroyed can be rebuilt from others. The calls are on `/dev/virtax-memory`,
on a file that has the memory taken, and act on every region of it. They are
part of ABI 3 (`worker/kernel/c/abi.h`, `VIRTAX_MEMORY_HEAL_*`; in Rust,
`Memory::heal_on` and those beside it).

What this module does so far is to turn healing on, build the parity, count
what is lost, and turn healing off. It makes no step safe and rebuilds no page:
a memory comes as far as `built`, never to `on`, and `HEAL_STEP`, `HEAL_SAFE`,
`HEAL_BACK` and `HEAL_PATROL` are refused as `not_healing`.

The code is `worker/kernel/zig/Heal.zig`.

## Turning it on

`HEAL_ON` freezes each region of the memory, as `control.freeze` does. The
layer that was the region's own, and those below it, are its safe layers from
then on; the machine writes into a new layer on top, named
`heal-<16 hexadecimal digits>-<count>`. The machine may run meanwhile: it is
held up as by a freeze. The call returns before any parity is built.

It is refused, and changes nothing, as

| Failure | When |
|---|---|
| `cannot_survive_bad_read` | the kernel cannot mark a lost page or check a sum, or the processor cannot read a lost page and go on ([Pages whose memory is destroyed](marked-pages.md)) |
| `healing` | the memory heals already |
| `not_whole` | no take of the memory is sealed: pages may still be laid into it |
| `put_away_in_use` | pages are put away, or a keep is ordered |
| `laying` | a `write()` lays into a region of the memory |
| `too_deep` | a region has 64 layers, which is as many as it can |

A page a device is writing while the memory is frozen is not held up by the
freeze. A caller that lets devices write into the memory turns healing on while
none does.

## Parity and sums

`HEAL_BUILD` goes through the safe pages while the machine runs. A region of
*n* pages has *n*/8 groups, rounded up, and page *i* is in group *i* modulo
that: the pages of a group lie as far apart as they can. Each group has a
parity page, the exclusive or of its pages; one that would be all zeros is not
kept. Each page and each parity page has a sum, the kernel's `xxh64` with a
seed drawn when healing is turned on.

Parity takes one page for every eight of the region, and the sums 8 bytes a
page.

A safe page that cannot be read has no parity to be rebuilt from. The call then
fails as a read of the page does (`EHWPOISON` for a lost one) and turns healing
off again.

## While it heals

- `control.regions` names the layer the region had as its own before, with that
  layer's pages. A worker that starts again meanwhile finds the region as it
  knew it.
- `control.freeze`, `merge` and `write` on a region of the memory, `map` into
  it, `export`, `create` and `/dev/virtax-storage` on the layer that was its
  own, and any order to put pages away are refused as `healing`. `remove` is
  refused as `region_in_use`, as for every taken memory.
- `VIRTAX_MEMORY_RELEASE` gives back no page.

A page found lost by an access to it is answered as with healing off, a bus
error. The memory's state is then `stopped`: a page is lost for good. `HEAL_NOW`
answers `stopped` with how many were found; with none found it is refused as
`not_healing`.

`HEAL_COUNTS` is never refused. These counts are moved so far, summed over the
memory's regions; the others stay 0:

| Count | |
|---|---|
| `state` | off, building, built or stopped |
| `step` | 1 once parity is built |
| `hits_found`, `before_on` | pages found lost by an access, each once |
| `last_bad_frame`, `last_bad_index` | the last of them |
| `stopped`, `stop_reason` | 1, and 4 (lost before healing was on), once one was |
| `parity_pages` | parity pages held |
| `heal_layers` | layers healing has on top |

## Turning it off

`HEAL_OFF` moves the pages of healing's layers into the layer the region had as
its own, none of them copied, and gives the region its chain back as it was. It
allocates no memory but the index nodes of that layer, for which it waits, so it
cannot fail. The machine may run: an access that needs a fault while the pages
move waits until the chain is back.

When the file whose call turned healing on is closed, its process killed among
the ways, healing is turned off in the same way.

## Trying it

The module's tests are in `worker/kernel/tests/memory/heal.rs`
(`VIRTAX_TRY_FILTER=heal:: worker/kernel/try/stock 6.17`). A build with test
hooks has these parameters for them, beside those that destroy pages:

- `heal_audit`: a memory's name written has every group checked against its
  pages, their sums and its parity; read, it is the first wrong group plus one,
  or 0.
- `fail_heal_alloc`: *N* has the *N*-th allocation that healing makes from then
  on fail.
- `hold_heal_off`: holds the turning off of healing once a region's pages are
  moved, before its chain is put back.
