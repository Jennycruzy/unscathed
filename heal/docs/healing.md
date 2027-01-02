# Healing

Healing has the memory of a machine go on in steps and keeps parity over the
steps that are done, so that a page of them whose memory is destroyed is made
again from others. The calls are on `/dev/virtax-memory`, on a file that has the
memory taken, and act on every region of it. They are part of ABI 3
(`worker/kernel/c/abi.h`, `VIRTAX_MEMORY_HEAL_*`; in Rust, `Memory::heal_on` and
those beside it).

A caller turns healing on (`HEAL_ON`), builds the parity (`HEAL_BUILD`), and
then again and again freezes a step (`HEAL_STEP`) and makes it safe
(`HEAL_SAFE`). When a page is lost that is not safe yet, it takes the memory back
to the last safe step (`HEAL_BACK`) and goes on from there.

The code is in `worker/kernel/zig`: `Heal.zig` (what is kept of a region that
heals; turning it on and off), `steps.zig` (steps, and going back from them) and
`losses.zig` (lost pages). `worker/kernel/c/watch.c` listens for the frames the kernel says are lost.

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
| `healing` | the memory heals already, or a call from when it did has not ended |
| `not_whole` | no take of the memory is sealed: pages may still be laid into it |
| `put_away_in_use` | pages are put away, or a keep is ordered |
| `laying` | a `write()` lays into a region of the memory |
| `too_deep` | a region has more than 61 layers: it can have 64, and healing needs three of them |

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

## Steps

The step the machine writes in is open; under it may lie one that is frozen, and
under that are the safe ones. The step number is 1 once parity is built, and 0
stands for what it was built of.

`HEAL_STEP` freezes the open step in every region of the memory, or in none, and
opens the next. The caller stops the machine for it: the step is the memory as
it is at one instant. Everything it needs is allocated before the first region
is frozen, and it goes through no page of the memory itself, only takes the
write access of those the step wrote. It answers the number of the step it froze.

`HEAL_SAFE` makes that step safe while the machine runs. It goes through the
pages the step wrote, a group at a time. The group's next parity is its parity,
with the bytes each such page has at the safe step taken out of it and its new
ones put in; it is kept in a page of its own, beside the parity there is. Every
page is first copied into one of healing's own, and the parity and the safe
bytes are used only if they are what their sums are of: bytes that changed unseen
would otherwise become part of the parity, which could then no longer tell.

Once every group is done, the new parity and sums take the place of the old,
and the step's layer becomes a safe one, in every region of the memory in one
hold of healing's lock. Until then what was safe is safe still. Just before, it
is looked at again whether a page above the safe step was lost meanwhile. The
memory's state is `on` from the first such switch.

A step that is safe already is answered as such. A call that fails for want of
memory leaves the step frozen, and can be made again.

### Merging the layers of safe steps

Each safe step leaves a layer. Once a region has eight, `HEAL_SAFE` merges them
into one before it returns, the step being safe already: of each page the last
step's that wrote it, the very page, not a copy. No byte the machine sees changes,
and so no parity and no sum. The pages are gathered with no lock held, and the
merged layer is put in place under the module's lock and healing's, if nothing it
was gathered from has changed since; if a page was made again meanwhile, or there
is no memory for it, the merge is given up, counted, and made after the next step.

A region cannot have more than 64 layers. If merges were given up for so long that
it has them all, `HEAL_STEP` merges what is safe before it freezes, and is refused
as `too_deep` only when that fails too.

One merge goes through every page the machine has written since healing was turned
on, as the last merged layer is one of the eight. It costs the caller of
`HEAL_SAFE` that time, once in seven steps, and the machine nothing;
`fold_us_max` is the longest.

### Going back

`HEAL_BACK` gives up what the frozen step and the open one wrote. Each region
gets a chain of its safe layers and a new, empty one on top; the open step then
has the number after the safe one again. Every byte of the memory is what it was
when the safe step was frozen. Parity and sums are the safe step's all along, so
none of them changes. The caller names the safe step, and is refused if it is
another: the memory cannot go back further, and what a caller goes back to has to
be the step it has the rest of the machine's state of.

**Nothing may write the memory during the call**: the machine's processors stand
still, and every device has ended its work. A write that comes all the same does
no harm to the safe step's pages, but may be lost, or be of the next step.

1. Under the module's lock and healing's, everything the new chains need is
   allocated for all regions, or the call fails and no region has changed. Then
   the chains are put in place, and every fault that may have loaded an old one is
   waited for.
2. With neither lock held, the pages of the layers dropped are unmapped, each
   under its bucket. This comes second: a page unmapped while the old chain was
   still there could be mapped from it again. A frame of theirs that the kernel has
   marked is counted, and kept out of use. `control.written` tells each page as
   written, as whoever reads the region in rounds may have read what is no more.
3. Under both locks the layers are let go of; their pages are freed once the
   locks are released.

Between the first and the last of these every other call answers that the memory
must go back, a second `HEAL_BACK` is refused, and healing is not turned off.
`pages` is how many pages were dropped, one written in both steps counting twice.

A `HEAL_SAFE` under way is called off: it ends with the answer `called_off` and
makes nothing safe. The step after has the same number, and until that call has
returned no other `HEAL_SAFE` is taken. It is called off also when `HEAL_BACK`
fails for want of memory, so that the call can be made again for the same step. A
merge of safe layers under way is given up, and made after the next step.

A call that answers `stopped` has done nothing: the machine must not go on.

| Failure | When |
|---|---|
| `not_healing` | the memory does not heal, its parity is not built, or, for `HEAL_SAFE`, the step is not the frozen one. `HEAL_BACK`: no step is safe yet |
| `step_not_safe` | `HEAL_STEP`, `HEAL_OFF`: a step is frozen and not yet safe. `HEAL_SAFE`: another call is making it safe, or has not ended since it was called off. `HEAL_BACK`: the step is not the safe one, or another call is going back |
| `too_deep` | `HEAL_STEP`: a region has 64 layers, and they could not be merged |

## Lost pages

A page is lost when its frame is marked, or a read of it ends in an error, or
its bytes are not what its sum is of. What is done depends on where it lies:

- **A safe page** is made again: the exclusive or of the group's parity and its
  other pages, each checked against its sum, and the result too. The new page
  takes its place in the layer it lay in, and the lost one is taken out of the
  mappings of every region over that layer, healing or not.
- **A page of the open or of the frozen step** has its bytes nowhere else. It is
  taken out of its layer, so that the machine sees the safe step's page there,
  and the memory must go back to the safe step: `HEAL_STEP`, `HEAL_SAFE`,
  `HEAL_PATROL` and `HEAL_OFF` answer `back`, and do nothing; `HEAL_NOW` answers
  so at once, and leaves what else is lost to the call after `HEAL_BACK`, which
  ends that. Until then a processor of the machine's that touches memory it has
  not mapped gets a bus error (`BUS_MCEERR_AR`) and does not run on: it would see
  a page as it was before it last wrote it. Which thread runs a processor is told
  by KVM's having asked to hear of its preemption. Anything else that reads the
  memory, as a device does, gets what the chain has: what it makes of that is
  forgotten with the step.
- **A parity page** is made again from its group.

Healing stops, for good, when a page cannot be made again: two of a group are
lost at once, or a page and the group's parity, or the page of zeros every
machine shares, or a page is lost before the first step is safe. The calls then
answer `stopped`, and an access to a page lost a bus error.

- **A page under a newer one**, which the machine does not see: it is taken out
  where the layer is healing's own, and left where it is a layer other regions may
  lie on. Either way it is counted and stops nothing.

Who comes upon a lost page has it healed before going on: a fault, a copy-up,
the module's read call, an export, the storage device, and `HEAL_SAFE` itself. A
read call of a region that must go back fails with `EHWPOISON`: what the region
has then is of two steps.

The frame of a lost page is kept out of use until the server starts again: the
module never gives its reference back, whether or not the kernel has marked the
frame.

### `HEAL_NOW`

The kernel tells the module of each memory error the processor reports
(`mce_register_decode_chain`), after it has marked the frame itself. One that was
corrected, or that does not say where, is passed over. The number of the frame is
kept for every memory that heals, up to 64 for each, and the eventfd given to
`HEAL_ON` is signalled; it is signalled too when an access finds a page lost that
cannot be made again.

`HEAL_NOW` takes those frames one after another. Each page of a region that heals
carries, in the field of its frame that the kernel leaves to the page's owner
(`page->private`), its index plus one, and a parity page its group with the
highest bit set. The page is taken for the memory's only if it is found at that
place. A frame that is nowhere in it is counted (`not_ours`) and left alone.

Where the kernel told of none, or of more than were kept, the call looks at the
frame of every page and parity page instead, for the kernel's mark. It answers
how many lost frames it found, pages it rebuilt and parity pages it made; with
`stopped`, `found` is all that were found since healing was turned on. It ends as
soon as the memory must go back, and the next call goes on with what it left.

A page of the frozen step's new parity that is lost is dropped, and `HEAL_SAFE`
goes through its group again before it switches the step in.

### `HEAL_PATROL`

Memory can also change with nothing to tell of it. `HEAL_PATROL` reads safe pages
and parity pages, as many as it is asked for from the page it is given on, checks
each against its sum, and has those that are not right made again. It answers the
page to go on from, 0 once it has read the last; the pages of a memory's regions
are counted through them. A page only a layer's file has is passed over. It is
refused as `not_healing` until the first step is safe.

## Locks

The module's lock, then the healing's lock of the memory, then one bucket of one
region at a time, then the kernel's own. A fault lets its bucket go before it
heals. A page is made again under healing's lock alone, and takes the lost one's
place under the module's lock too, which keeps the list of regions still. What the
kernel tells of a lost frame takes none of these: only a spinlock of its own, which
is taken inside any of them.

## While it heals

- `control.regions` names the layer the region had as its own before, with that
  layer's pages. A worker that starts again meanwhile finds the region as it
  knew it.
- `control.freeze`, `merge` and `write` on a region of the memory, `map` into
  it, `export`, `create` and `/dev/virtax-storage` on the layer that was its
  own, and any order to put pages away are refused as `healing`. `remove` is
  refused as `region_in_use`, as for every taken memory.
- `VIRTAX_MEMORY_RELEASE` gives back no page.

`HEAL_COUNTS` is never refused. Its counts are summed over the memory's regions.

| Count | |
|---|---|
| `state` | off, building, built, on or stopped |
| `step`, `safe_step` | the open step, and the last safe one |
| `steps_made`, `steps_safe` | steps frozen, and made safe |
| `stepped_back` | times the memory went back to its safe step |
| `hits_found` | lost pages found |
| `before_on` | those found before the first step was safe |
| `rebuilt`, `parity_made` | pages, and parity pages, made again |
| `silent` | those of them whose frame was not marked |
| `last_bad_frame`, `last_bad_index` | the last found |
| `stopped`, `stop_reason` | 1 once healing has stopped, and why |
| `patrolled` | pages the patrol has gone through |
| `not_ours` | frames the kernel said are lost that are not the memory's |
| `walk_us_last` | how long the last look at every page took, in microseconds |
| `fold_us_max` | how long the longest merge of safe steps took, in microseconds |
| `folds_given_up` | merges given up, to be made after a later step |
| `retired_frames` | frames kept out of use, for every memory of the module |
| `parity_pages` | parity pages held |
| `heal_layers` | layers healing has on top |

## Turning it off

`HEAL_OFF` moves the pages of healing's layers into the layer the region had as
its own, none of them copied, and gives the region its chain back as it was. It
allocates no memory but the index nodes of that layer, for which it waits, so it
cannot fail. It is refused while a step is frozen and not yet safe, and while the
memory must go back; a memory that has stopped can always be let go. The machine
may run: an access that needs a fault while the pages
move waits until the chain is back.

When the file whose call turned healing on is closed, its process killed among
the ways, healing is turned off in the same way, whatever it was at, and the
memory is left as it was at the safe step: that is all anyone outside was told of.
What the frozen step and the open one wrote is dropped as by `HEAL_BACK`, but with
nothing allocated, so that it cannot fail. Before a first step is safe nothing was
promised, and every page written is kept.

## Trying it

The module's tests are in `worker/kernel/tests/memory/heal.rs` and `heal/`
(`VIRTAX_TRY_FILTER=heal:: worker/kernel/try/stock 6.17`). A build with test
hooks has these parameters for them, beside those that destroy pages:

- `heal_audit`: a memory's name written has every group checked against its
  pages, their sums and its parity, and that no page is taken to be mapped
  writable which the open step has not; read, it is the first wrong group plus
  one, or 0.
- `fail_heal_alloc`: *N* has the *N*-th allocation that healing makes from then
  on fail.
- `hold_heal_off`: holds the turning off of healing once a region's pages are
  moved, before its chain is put back.
- `hold_heal_safe_read`, `hold_heal_switch`: hold the making safe of a step once
  a group is gone through, and before it is switched in.
- `hold_heal_rebuilt`: holds a page made again before it takes the lost one's
  place.
- `heal_report`, written `<frame> <uncorrected> <address>`: a memory error of the
  processor's in that frame, told to the module's listener as the kernel tells it.
  `0` for *uncorrected* is one the hardware corrected, and for *address* one that
  does not say where.
- `hold_heal_fold`: holds a merge of safe steps once their pages are gathered.
- `hold_heal_back`: holds a step back once the regions have their safe layers,
  before the pages dropped are unmapped.
