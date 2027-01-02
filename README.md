# Unscathed

**When a server's memory fails, the [virtax](VIRTAX.md) machine on it dies. With Unscathed it keeps running, and nobody connected to it notices more than a short pause.**

We destroyed an eighth of a running machine's memory 61 times in one minute, with PostgreSQL inside serving 16 clients. No connection broke, and every transfer the database confirmed is in its books.

```sh
vx machine heal web-1     # while it runs; nothing changes inside the machine
```

[![The project's page: a machine's memory drawn as a grid with its parity. Press a page to destroy it and watch it come back.](heal/docs/pictures/page.png)](https://jennycruzy.github.io/unscathed/)

**[Destroy a page yourself](https://jennycruzy.github.io/unscathed/)** in your browser, or go straight to [the evidence](heal/evidence).

## The result

On a physical server (Intel Xeon E3-1240 v3, Ubuntu's own 6.17 kernel), every machine under load throughout:

<!-- heal/verify: proof -->
| What we did to a running machine | What it did |
|---|---|
| Destroyed 32 of its 256 MiB at one instant, again and again, while PostgreSQL in it served 16 clients | Ran on all **61 times in 60 seconds**. All 16 connections held, and all **77,786** transfers it confirmed in the whole run are in its books |
| Destroyed an eighth of its memory at one instant, 200 times, half with one processor and half with four | Ran on **200 of 200** times, and its memory was right after each |
| The same on a virtax cluster, healed with `vx machine heal`: 2 GiB, 256 MiB at once, 20 times; 6 GiB, 768 MiB at once, 4 times | Ran on **every time**, and was healed again after a capture, a pause and a resume |
| Destroyed a page it was writing, 2,000 times | Went back and ran on **2,000 of 2,000** times, held for 7.2 ms at the median. The host heard 1,001,758 numbered datagrams, each once |
| Gave its processor 30 machine checks, the signal it gets when memory fails | Ran on after **all 30**. With healing off, the first one ends the machine |
| Took the step code it runs through every order in which things can happen, then planted mistakes in that code | 2,094,884 orders of events, and it held in every one; 19 of 19 planted mistakes found |
| Ran every real-machine test, with one processor and with four | **26 of 26** and **26 of 26** passed |
<!-- heal/verify: end -->

Every number on this page comes from a raw log in [`heal/evidence`](heal/evidence), and `heal/verify --readme` recounts them. The full tables are in [measured.md](heal/docs/measured.md).

**How the memory is destroyed.** A hook in the host module overwrites the page with random bytes and hands its frame to Linux's own `memory_failure()`, the function the kernel runs when memory really fails ([`heal.c`](worker/kernel/c/heal.c), `virtax_heal_destroy`). The machine checks go one step further. They run in a virtual machine on that server, where a [tool outside it](worker/vmm/try/machine-check) overwrites the page and has QEMU raise the processor's own trap, so Ubuntu's unmodified handler does all the rest.

## How it is tested

- **Every order of events.** The step code the monitor runs is taken through 2,094,884 orders in which a machine, a device or a loss can come between any two actions. Nothing of a lost step is seen outside in any of them. Of 19 mistakes planted in the code, the walk finds all 19 ([steps.md](heal/docs/steps.md#every-order-of-events)).
- **Real machines.** A program in each machine does work whose results it knows: sums, clocks that may not go back, 1 ms sleeps, disk writes read back past the page cache, and numbered datagrams to the host ([`unbroken.c`](worker/vmm/try/unbroken.c)).
- **The module.** Every allocation of a step, of going back and of turning healing on is made to fail in turn, and each is held at the points where a second caller could slip in.

[properties.md](heal/docs/properties.md) names the test behind each thing we claim.

## Judges: start here

| Path | What you get | Needs | Time |
|---|---|---|---|
| Try the idea | [The page](https://jennycruzy.github.io/unscathed/): destroy memory in a small model with real parity sums | a browser | 1 minute |
| Check our numbers | `heal/verify --readme` recounts this page from the raw logs, and fails if it says anything else | Python 3 | 1 minute |
| Read the code | [`losses.zig`](worker/kernel/zig/losses.zig) rebuilds a page, [`steps.zig`](worker/kernel/zig/steps.zig) makes a step safe and goes back, [`vm/heal.rs`](worker/vmm/src/vm/heal.rs) runs the machine through its steps | nothing | 10 minutes |
| Break the logic | `heal/orders --planted` runs the real step code through every order of events, then plants 19 mistakes in it, one at a time, and finds all 19 | Linux, after `./setup` | 15 minutes |
| Destroy memory yourself | `heal/run` heals real machines on your server and prints the result table of your own run | x86-64 Linux with KVM, see [Run it](#run-it) | about an hour |

## Why it matters

Picture a shop's checkout on a Friday evening, in one machine on one server. A memory chip fails in the middle of a payment. Linux answers the next touch of that memory with a bus error, the monitor ends, and the machine is gone with everything it held in memory.

In Google's fleet, [1.3% of servers a year](https://research.google/pubs/dram-errors-in-the-wild-a-large-scale-field-study/) had a memory error that the hardware could not correct (Schroeder, Pinheiro and Weber, SIGMETRICS 2009). The usual answers are a second server kept in step, or mirrored memory that costs half of what you bought. Unscathed needs no second server and uses one page in nine.

## How it works

A healed machine runs in short steps, at most 100 ms each. Its memory is split into groups of eight pages with one parity page each, the way RAID protects disks. What the machine sends or writes to disk is held until the step it was done in can be rebuilt.

```
            safe steps              the frozen step              the open step
            (41 and before)         (42)                         (43)

memory      in parity:              being put into parity,       the machine
            1 page for every 8      only the pages it wrote      writes here

disk        on the disk             kept in the storage          kept
                                    server's memory

network     sent                    kept in the monitor          kept

a page      rebuilt from the        both steps are dropped; the machine is set
lost here   other 7 and parity      back to step 41 and runs on from there
```

**A page at rest is lost:** it is rebuilt from the other seven and the parity. The machine does not notice.

**A page the machine was just writing is lost:** there is no parity for it yet, so the whole machine goes back to its last safe step, a fraction of a second ago, and runs on. Nothing it did since was let out, so nobody outside has heard of it. What it was sent meanwhile is given to it again.

One step, in order ([`Steps::take`](worker/vmm/src/vm/heal.rs)):

1. The disks and nets stand still, then the processors are parked. This is the only time the machine is held, about half a millisecond for a busy machine of four processors.
2. The state of the processors and devices is read, and the module freezes the memory.
3. The machine runs again.
4. Meanwhile the module updates the parity from only the pages the step wrote. Every page and every parity page has a checksum, and nothing with a wrong one is used.
5. The new parity replaces the old in one move. The step is now safe.
6. The step's disk writes go to the disk, and then its network frames go out. Writes go first, because a frame may tell someone about a write.

Going back (`Steps::go_back`) happens in place: the module drops the unsafe layers, and the processors and every device are set to the saved state inside the machine that is already running. Nothing boots. The machine's clocks are not set back; to the machine, a little time has passed.

## Why it only works on virtax

Healing is built out of virtax's own parts, and each does work here that nothing outside virtax could do.

| virtax has | Healing uses it for | Without it |
|---|---|---|
| Copy-on-write layers for memory ([`Chain.zig`](worker/kernel/zig/Chain.zig), [`fault.zig`](worker/kernel/zig/fault.zig)) | When a step writes a page, the old copy stays in the layer below. Parity is updated from the old and the new bytes of that page alone | every step would read the whole machine again |
| Freeze ([`freeze.zig`](worker/kernel/zig/freeze.zig)) | One exact instant of all of a machine's memory, with the races already solved. That instant is a step | no line to go back to |
| A layer is the list of the pages written since the freeze ([`store.c`](worker/kernel/c/store.c)) | Making a step safe walks that list and nothing else | a scan for dirty pages every step |
| Merge ([`merge.zig`](worker/kernel/zig/merge.zig)) | Eight safe steps become one layer by moving the very pages, so no byte and no parity changes, and the chain stays short | the 64 layers a region can have are used up in seconds |
| One memory mapped by many ([`memory.c`](worker/kernel/c/memory.c), [`inode.c`](worker/kernel/c/inode.c)) | A lost page is taken out of the monitor, KVM and the storage server in one place | a fix in every process |
| Saved state of processor and devices ([`vm/mod.rs`](worker/vmm/src/vm/mod.rs), `save_timed`) | The state of each step, in a format that is already tested | a new format to get wrong |
| Its own storage server behind one trait ([`vhost/mod.rs`](worker/storage/src/vhost/mod.rs), `Block`) | A step's disk writes are kept pending around that trait and forgotten with the step | writes already on the disk |
| Its own monitor ([`vcpu.rs`](worker/vmm/src/vm/vcpu.rs)) | It catches the bus error, holds the processor and takes the machine back | the process dies |

## What we found in virtax and built on

- **Linux marks a lost frame and does nothing more for a kernel module's pages.** They are on none of its lists, so it neither unmaps nor replaces them. The module now makes sure a marked page is never mapped, copied, put away or read out. This helps every virtax machine, healed or not, and stands alone on the branch [`marked-pages`](../../tree/marked-pages).
- **Network frames never pass through the monitor.** vhost-net moves them in the kernel. But it leaves a queue alone that has no tap, so the monitor takes over the transmit queue while frames are held and vhost-net keeps the receive queue. The machine's driver is told nothing.
- **A disk has no way back, but it has one door.** Every request goes through the storage server's `Block` trait. `Pending<B>` wraps it: writes become numbered entries in memory, reads see them over the disk, and a commit writes a step's entries in order.
- **Saved state was only ever loaded into a new machine.** `Vm::set_in_place` puts it into a running one. The order matters at seven points, each written down with its reason in [step-back.md](heal/docs/step-back.md).
- **A region can have 64 layers.** At a step every 100 ms they would be used up in seconds, so safe steps are merged eight at a time while the machine writes on.
- **The worker may restart at any time.** Healing's layers are private to the module. A worker that lists the region sees it as it knew it, and gets its chain back when healing is turned off or the monitor is killed.
- **A processor must not run on over memory of two steps.** When a page being written is lost, the older copy below it shows through. A processor that touches memory then is held until the machine has gone back, and going back comes before any other repair.

## What it costs

<!-- heal/verify: price -->
| | Healing off | Healing on |
|---|---|---|
| Computing done, one processor | 100% | 94% |
| Computing done, four processors | 100% | 97% |
| Disk, 64 KiB writes | 125 MB/s | 109 MB/s |
| Disk, 4 KiB writes one by one | 10,473 a second | 11,012 a second |
| One TCP connection to the host | 385 MB/s | 115 MB/s |
| PostgreSQL, 16 clients that each wait for their answer | 3,353 transfers a second | 217 |
<!-- heal/verify: end -->

An answer leaves the machine only once the memory behind it can be rebuilt, so work that waits for each answer slows the most, and work that computes hardly slows at all. Healing is turned on machine by machine, while they run. [measured.md](heal/docs/measured.md#what-healing-takes) has every step length.

## What it covers

| Memory destroyed in | Healing off | Healing on |
|---|---|---|
| a page at rest | the next touch is a bus error: the monitor ends, and the machine with it | rebuilt from parity before anyone reads it |
| a page the machine is writing | the same | the machine goes back to its last safe step and runs on |
| a parity page | there is none | made again from its group while the machine runs |
| two pages of one group at once | the same as one | the machine stops and says why; nothing it did since its safe step gets out |

The pages of a group lie an eighth of the memory apart, so one damaged stretch, up to an eighth of the machine, takes only one page from each group.

Healing takes x86-64 machines with any number of processors, whose disks virtax's storage server serves, and refuses any other with the reason. It protects the machine's memory; the host kernel's own memory is outside it. A `vx machine exec` under way at the moment the machine goes back is cut, and the next one is answered ([vx.md](heal/docs/vx.md#when-memory-is-lost)).

## What was built during the hackathon

Over 28,000 lines on top of virtax `e03ca43`, tests included, all written during the hackathon. The repository keeps virtax's whole history: `git log e03ca43..` lists only our commits, and `git diff e03ca43` shows every line.

| Part | Where | What it is |
|---|---|---|
| Lost pages in the module | [`heal.c`](worker/kernel/c/heal.c), [`watch.c`](worker/kernel/c/watch.c), changes in [`fault.zig`](worker/kernel/zig/fault.zig), [`Chain.zig`](worker/kernel/zig/Chain.zig), [`Away.zig`](worker/kernel/zig/Away.zig), [`read.zig`](worker/kernel/zig/read.zig), [`store.c`](worker/kernel/c/store.c) | Reads that survive destroyed memory; a marked page is never mapped, copied, put away or read out; the kernel's reports of lost frames |
| Healing in the module | [`Heal.zig`](worker/kernel/zig/Heal.zig), [`steps.zig`](worker/kernel/zig/steps.zig), [`losses.zig`](worker/kernel/zig/losses.zig) | Parity and checksums, steps, making a step safe, merging safe steps, rebuilding, going back, the patrol, turning it on and off under a running machine |
| The module's interface | [`abi.h`](worker/kernel/c/abi.h), [`worker/kernel/src/heal.rs`](worker/kernel/src/heal.rs) | Nine new calls on `/dev/virtax-memory` (`VIRTAX_MEMORY_HEAL_*`), ABI 3 |
| Setting a machine back where it is | [`vm/mod.rs`](worker/vmm/src/vm/mod.rs) (`set_in_place`), [`arch/x86_64/state.rs`](worker/vmm/src/vm/arch/x86_64/state.rs), the virtio transports | Processor, interrupt controllers and every device set back to a state taken earlier, in the machine that is running |
| The steps | [`vm/heal.rs`](worker/vmm/src/vm/heal.rs) | The thread that takes a machine through its steps, goes back, and decides what a failure means |
| The bus error | [`vm/lost.rs`](worker/vmm/src/vm/lost.rs), [`vcpu.rs`](worker/vmm/src/vm/vcpu.rs) | A signal handler that allocates nothing and takes no lock: it has the module heal, holds the processor and wakes the steps |
| Pending disk writes | [`pending.rs`](worker/storage/src/vhost/pending.rs), [`taking.rs`](worker/storage/src/vhost/taking.rs), [`worker/vmm/src/storage.rs`](worker/vmm/src/storage.rs) | Writes kept in the storage server until their step is committed; five new orders |
| Pending network frames | [`net_pending.rs`](worker/vmm/src/vm/virtio/net_pending.rs), [`net.rs`](worker/vmm/src/vm/virtio/net.rs) | The transmit queue served in the monitor while frames are kept |
| What a machine was sent | [`net_again.rs`](worker/vmm/src/vm/virtio/net_again.rs) | A copy of what came since the safe step, given again to a machine that goes back |
| Orders | [`vmm.proto`](worker/vmm/proto/virtax/vmm/vmm.proto), [`orders.rs`](worker/vmm/src/orders.rs) | `Heal` turns it on and off, `Healing` answers how it stands, with every counter |
| `vx machine heal` | [`work/healed.rs`](worker/bin/src/work/healed.rs), [`cli/src/machine.rs`](cli/src/machine.rs), [`sdk/rust/src/machines.rs`](sdk/rust/src/machines.rs) | The command and the SDK's call; the worker keeps the machine healed as it is wanted, off while it is saved, moved or changed and on again after ([vx.md](heal/docs/vx.md)) |
| Tests | [`worker/kernel/tests/memory/heal`](worker/kernel/tests/memory/heal), [`tests/heal.rs`](worker/vmm/tests/heal.rs), [`tests/step_back.rs`](worker/vmm/tests/step_back.rs), and beside each part | 95 of the module's healing, 26 of real machines healed, 6 of machines set back, and unit tests of the monitor and the storage server |
| Test rigs | [`worker/vmm/try/heal`](worker/vmm/try/heal), [`step-back-here`](worker/vmm/try/step-back-here), [`unbroken.c`](worker/vmm/try/unbroken.c), [`heal/run`](heal/run), [`heal/verify`](heal/verify) | Real machines healed in a kernel that can mark a lost page; the recount of this page's numbers |

More on each part: [steps](heal/docs/steps.md), [healing in the module](heal/docs/healing.md), [lost pages](heal/docs/marked-pages.md), [going back in place](heal/docs/step-back.md), [disk writes](heal/docs/disk.md), [network frames](heal/docs/network.md), [vx](heal/docs/vx.md), [counters](heal/docs/counters.md).

## Earlier work

Remus (Cully et al., NSDI 2008) keeps a second server in step and holds output until it has the step. Unscathed holds output the same way and keeps its copy as parity in the machine's own server. Diskless checkpointing (Plank, Li and Puening, 1998) kept parity of checkpoints across processors.

## Run it

On Ubuntu 24.04, x86-64, with KVM and nested virtualization:

```sh
./setup                 # once: installs what the build needs
heal/run                # the module's tests, then real machines healed
heal/run guests thousand_step_backs    # one test, by part of its name
heal/run checks         # machine checks; on AMD, VIRTAX_TRY_QEMU=a QEMU of 9.1 or later
heal/orders --planted   # every order of events, and the planted mistakes; neither KVM nor root
```

`heal/run` fetches a stock Ubuntu 6.17 kernel, boots it in a virtual machine of its own and heals machines inside that, so your server keeps its own kernel. It prints the result table of your run.

On a server kept for testing, with Ubuntu's 6.17 kernel:

```sh
VIRTAX_TRY_HERE=1 worker/vmm/try/heal   # on the server itself
MEMORY=6G heal/through-vx 3             # through vx alone, on a cluster that runs this build
```

To heal a machine of your own on a cluster that runs this build: `vx machine heal <machine>` ([vx.md](heal/docs/vx.md)).

## License

Unscathed is a change to virtax and keeps virtax's licenses for each part it touches; see [LICENSE](LICENSE). virtax's own README is [VIRTAX.md](VIRTAX.md).
