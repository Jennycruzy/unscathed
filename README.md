# Unscathed

**Destroy a piece of a server's memory under a running [virtax](VIRTAX.md) machine. The machine runs on, and nothing it has told the outside is lost or wrong.**

<!-- heal/verify: lead -->
We destroyed a page that a running machine was writing, 1,000 times in a row. Every time it went back to its last safe step, in 5.8 ms at the median, and ran on: 62,895 numbered network frames reached the host, each once and in order, and no clock went back. 50 pages at rest were destroyed too: each was rebuilt from parity within 8.9 ms, and the machine never noticed. Then we gave the processor 30 machine checks from outside the server while it ran the machine, each for a page destroyed under it: the machine ran on after every one. With healing off, one ends it.
<!-- heal/verify: end -->

**Then we destroyed an eighth of its memory at one instant.** On [a physical server](#on-a-physical-server) we wiped 32 MiB of a working 256 MiB machine in one go, 100 times in a row. It ran on all 100 times: 677,555 pages were rebuilt, and what the machine kept in its memory was right after every loss.

**Then we did it to a database at work.** PostgreSQL ran in the machine, and 16 clients outside it moved money between its accounts. We wiped an eighth of the machine's memory 61 times in 60 seconds. No connection broke. It confirmed some 6,800 transfers in that minute and 77,786 in the whole run; every one is in its books, and the books balance.

A machine of four processors also went back 1,000 times out of 1,000 there, and healing took 3% of its computing. The code that decides what may leave the machine was taken through 2,094,884 orders of events, and it held in every one; of 19 mistakes planted in it, that walk found all 19.

Picture a shop's checkout on a Friday evening, in one machine on one server. A memory chip under it fails in the middle of a payment. Linux answers the next touch of that memory with a bus error, the monitor ends, and the machine is gone with everything it held in memory. In Google's fleet, [1.3% of machines a year](https://research.google/pubs/dram-errors-in-the-wild-a-large-scale-field-study/) had a memory error the hardware could not correct (Schroeder, Pinheiro and Weber, SIGMETRICS 2009).

With healing on, the same machine goes back a fraction of a second, takes the payment again and runs on. The operator reads in the counters which frame failed, and that frame is kept out of use. Healing is turned on per machine, while it runs, and stays with the machine wherever it goes:

```sh
vx machine heal web-1
```

We installed a whole virtax cluster on the physical server, with this build's worker, and did it there with `vx` alone: a machine of 2 GiB lost 256 MiB at one instant, 20 times, and one of 6 GiB lost 768 MiB, four times. Each ran on every time with its memory right, was then captured, paused and resumed, and was healed again after each without being told.

## Judges: start here

| Path | What you get | Needs | Time |
|---|---|---|---|
| Read the result | [The result](#the-result): what was destroyed and what the machine did, and right under it [what healing costs](#what-it-costs) | nothing | 1 minute |
| Check our numbers | `heal/verify --readme` recounts the numbers of the result and the cost on this page from the raw logs in [`heal/evidence`](heal/evidence), and fails if the page says anything else | Python 3 | 1 minute |
| See our mistakes found | `heal/orders --planted` goes through every order of events with the code the monitor runs, then plants 19 mistakes in it, one at a time, and finds each | Linux, after `./setup` | 15 minutes |
| Run it | `heal/run` heals real machines on your server, destroys their memory, and prints the same table from your run | x86-64 Linux with KVM, see [Run it](#run-it) | about an hour |
| Read the code | [What was built](#what-was-built-during-the-hackathon) lists every part by file, and [Properties](#properties-and-the-tests-that-hold-them) names the test behind each claim | nothing | as long as you like |

## The result

<!-- heal/verify: result -->
| What was done to a running machine | What happened |
|---|---|
| A page the machine was writing destroyed, 1,000 times in a row under load (128 of them straight after the one before) | **went back 1,000 times and ran on every time**, in 282 s. Held for 5.8 ms at the median, 11.3 ms at p99, 15.0 ms at most. **62,895 numbered frames** reached the host, each once and in order. No clock went back, and all it wrote to its disk read back right |
| 50 pages at rest destroyed, all over the memory | **50 of 50 rebuilt from parity**, each within 8.9 ms. The machine was taken back 0 times for them: it never noticed |
| A page destroyed in a step in which the machine wrote a file and synced it | **5 of 5 such writes never reached the disk**, and the machine has no such file: the step never was |
| 1,000 steps under load, nothing destroyed | all made safe in 101 s; the machine was never held longer than 8.5 ms |
| 30 machine checks taken by the processor that ran the machine, each for a page destroyed from outside the server | **the machine ran on after all 30**: 20 of 20 pages it was writing took it back, held for 7.1 ms at the median, and 10 of 10 at rest were rebuilt. The kernel logged 30 of 30 at their address, and 144,994 numbered frames reached the host, each once and in order. Not counted: 7 that never reached the server's kernel, by its own count, so that nothing told it of the loss; another machine was booted each time |
| The same machine check, healing off | the monitor ended with a bus error (SIGBUS), and the machine with it |
| Every real-machine test | **25 of 25 passed** |
| The unit tests | 457 of 457 passed |
| The code that takes a machine through its steps, in every order in which things can happen to it | 2,094,884 orders of events, and it held in every one; 19 of 19 planted mistakes found |
<!-- heal/verify: end -->

How the memory is destroyed, in every row but the machine checks: a hook in the host module writes random bytes over the page and hands its frame to Linux's own `memory_failure()`, the function a machine check ends in ([`worker/kernel/c/heal.c`](worker/kernel/c/heal.c), `virtax_heal_destroy`). The bytes are gone and the frame is marked as after a hardware error; the processor's trap is not part of those runs.

The machine checks have the trap, and nothing of ours in the server takes part in the damage. A [tool outside the server](worker/vmm/try/machine-check) stops it while its processor is running the machine, writes random bytes over a page of the machine's memory, and has QEMU give that processor a machine check for the address, as QEMU does when its own host's memory fails. Ubuntu's own kernel takes the trap, marks the page and signals the monitor. No memory chip was harmed: the check comes from the hypervisor.

The machines run a stock Ubuntu 6.17 kernel's KVM, two hypervisors deep, on a 4-processor AMD server. Inside each machine [`unbroken.c`](worker/vmm/try/unbroken.c) does work whose results it knows: sums, clocks that may not go back, 1 ms sleeps, disk writes read back past the page cache, and numbered datagrams to the host.

What the same damage does, by where it lands:

| Memory destroyed in | Healing off | Healing on |
|---|---|---|
| a page at rest | the next touch is a bus error: the monitor ends, and the machine with it | rebuilt from parity before anyone reads it |
| a page the machine is writing | the same | the machine goes back to its last safe step and runs on |
| a parity page | there is none | made again from its group while the machine runs |
| two pages of one group at once | the same as one | the machine stops and says why; nothing it did since its safe step gets out |

## What it costs

Parity takes one page for every eight of the machine's memory, and the checksums 8 bytes a page. A step's frames wait for the end of their step, so an answer takes up to one step longer, and a TCP connection carries one window a step. After each freeze every page the machine touches faults once.

<!-- heal/verify: cost -->
| | TCP to the host | Disk, 64 KiB writes | Disk, 4 KiB writes one by one |
|---|---|---|---|
| healing off | 194 to 240 MB/s | 14.1 to 19.4 MB/s | 1,866 to 2,678 a second |
| a step every 1000 ms | 0.1 MB/s | 9.9 to 12.8 MB/s | 1,643 to 1,691 a second |
| a step every 300 ms | 0.3 MB/s | 9.8 to 10.5 MB/s | 1,374 to 1,429 a second |
| a step every 100 ms | 1.8 to 2.2 MB/s | 5.1 to 6.1 MB/s | 597 to 654 a second |

A machine that goes back loses the time since its safe step. Across the 1,000 step backs, with a step every 100 ms, its longest sleep of 1 ms took 352 ms.

Across the 30 machine checks, with a step every 500 ms, the longest sleep of 1 ms took the machine 0.7 s, and 0.7 s the test server's own processor beside it, which is stopped to be given a check and at times wakes late from it.
<!-- heal/verify: end -->

These are from machines two hypervisors deep, where each change of a page table is followed by both hypervisors; [steps.md](heal/docs/steps.md#what-it-costs) has the pauses and the work done at each step length. The step length is the dial: longer steps carry more and go back further.

### On a physical server

The same tests on a server with no hypervisor under it: an Intel Xeon E3-1240 v3 (4 cores, 2013) with Ubuntu's stock 6.17 kernel, its machines one hypervisor deep as they are in use. All four processors of a machine stop, go back and run on together.

<!-- heal/verify: physical -->
| Machine | Went back and ran on | Held for, median / p99 / most | Frames heard | Longest sleep of 1 ms | Every real-machine test |
|---|---|---|---|---|---|
| one processor | **1,000 of 1,000**, in 226 s | 5.4 / 17.7 / 18.1 ms | 426,964, each once | 419 ms | 26 of 26 passed |
| four processors | **1,000 of 1,000**, in 222 s | 7.2 / 18.7 / 19.1 ms | 574,794, each once | 233 ms | 26 of 26 passed |

| | Sums done, one processor | Sums done, four | TCP to the host | the same, its send buffer 16 MiB | Disk, 64 KiB writes | Disk, 4 KiB writes one by one |
|---|---|---|---|---|---|---|
| healing off | 100% | 100% | 370 to 404 MB/s | 417 to 422 MB/s | 116 to 136 MB/s | 9,825 to 11,610 a second |
| **healing on, as it is unless told** | 94% | 97% | **114 to 123 MB/s** | not measured | 107 to 111 MB/s | 10,156 to 11,984 a second |
| a step every 100 ms | 95% | 97% | 2.0 to 7.7 MB/s | 4.5 to 5.9 MB/s | 75.7 to 107.3 MB/s | 10,661 to 11,189 a second |
| a step every 50 ms | not measured | not measured | 15 to 19 MB/s | 24 to 60 MB/s | 99.8 to 104.0 MB/s | 10,443 to 11,039 a second |
| a step every 20 ms | 76% | 87% | 57 to 61 MB/s | 184 to 190 MB/s | 80.4 to 92.3 MB/s | 8,972 to 10,158 a second |
| a step every 10 ms | 57% | 75% | 104 to 113 MB/s | 194 to 199 MB/s | 77.5 to 87.4 MB/s | 7,180 to 9,035 a second |

An eighth of the machine's memory lost at one instant, again and again while it works:

| Machine | Ran on | Lost at once | Pages the host lost, in all | Rebuilt from parity | Went back as well | Until the last was rebuilt, median / most | Frames heard |
|---|---|---|---|---|---|---|---|
| one processor | **100 of 100** | 32 of 256 MiB | 660,521 (2.5 GiB) | 653,959 | 56 times | 189 / 242 ms | 154,852, each once |
| four processors | **100 of 100** | 32 of 256 MiB | 685,520 (2.6 GiB) | 677,555 | 59 times | 200 / 264 ms | 166,736, each once |

A database under load, losing as much:

| PostgreSQL 18 in the machine, pgbench on the host | |
|---|---|
| 32 of its 256 MiB lost at once, again and again | **61 times in 60 s, and it ran on every time** |
| Connections that held from the first transfer to the last | 16 of 16 |
| Transfers answered before, between and during the losses, and in its books | 77,786, and **77,786**; all four sums of its books are the same |
| Transfers a second | 3,353 unhealed, 217 healed, 113 healed with the losses |

Larger machines of a whole virtax cluster on that server, healed with `vx machine heal` and then captured, paused and resumed:

| Machine | Ran on, its memory right | Lost at once | Pages lost that had to be made again | Rebuilt, as the worker's log says | Went back | `vx machine exec` cut and asked again |
|---|---|---|---|---|---|---|
| 2 GiB | **20 of 20** | 256 MiB | 1,310,720 | 1,310,720 | 12 | 2 |
| 6 GiB | **4 of 4** | 768 MiB | 785,808 | 785,808 | 3 | 1 |
<!-- heal/verify: end -->

The eighth is one stretch of the machine's memory, at a new place each time. The hook destroys every page of it the machine could still come to use, of the safe step, the frozen one and the open one, before healing can see the first. The pages of a group lie an eighth of the memory apart, so a stretch takes one page of each group, and each is rebuilt from the other seven and the parity. What the machine had written there since its safe step it does again. Before each next loss it sums 100 MiB of random bytes it holds in memory, and the sum has to be the first one.

The database is asked for pgbench's own transfer, its statements sent as one, by clients that each wait for the answer. An eighth is lost as soon as the last one is rebuilt and half a second has passed. Every transfer a client was answered for has to be in the books once, the four sums have to be the same, its indexes have to match its tables, and the machine's kernel may have nothing wrong in its log. It answers fewer transfers healed than unhealed, since each answer waits until its step is safe. What the clients had sent in a step that is undone is given to the machine again ([network.md](heal/docs/network.md#what-a-machine-is-sent)), so that no client has to find out by itself.

Unless it is told a length, a step is 100 ms and ends early where that gains much or costs little: once 256 KiB wait to be sent, or once anything does and the machine is half idle ([steps.md](heal/docs/steps.md#how-long-a-step-is)). So a machine that computes is cut seldom, and one that sends or answers is cut often.

The machines' disks are kept in the server's memory there, as its SSD takes 50 ms for each synced write. Their disk speeds are therefore of the path and not of a disk.

Healing takes a machine on x86-64, of any number of processors and with a queue for each, whose disks are served by virtax's storage server. It refuses any other machine with the reason. Connections over vsock and the serial console are not kept back: a command that `vx machine exec` runs at the moment the machine goes back is cut, and the next one is answered ([vx.md](heal/docs/vx.md#when-memory-is-lost)). The host kernel's own memory and the module's own bookkeeping are outside what parity covers.

## Why it only works on virtax

Healing is not a layer on top of virtax. Each part of it stands on something virtax already does.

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

## How it works

A machine that heals goes on in steps, 100 ms long or shorter unless told otherwise. At any moment there are three kinds:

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

One step, in order ([`worker/vmm/src/vm/heal.rs`](worker/vmm/src/vm/heal.rs), `Steps::take`):

1. The disks and nets come to a stand, then the processor is parked. This is the only time the machine is held: a few milliseconds.
2. The processor's and the devices' state is read, and the module freezes the step: the open step becomes the frozen one.
3. The machine runs again.
4. While it runs, the module puts the frozen step into parity. For each page the step wrote it takes the page's old bytes out of its group's parity and puts the new ones in. Every page and every parity page has a checksum, and nothing whose checksum is wrong is used.
5. When every group is done, the new parity takes the place of the old in one move. The step is now safe.
6. The storage server writes the step's disk writes to the disk. Then the monitor gives the step's network frames to the host. Writes go first, because a frame may tell someone about a write.

So nothing a machine did is seen outside until the memory it did it with can be rebuilt.

When a page is lost that is not safe yet, its bytes are nowhere else. The machine goes back (`Steps::go_back`): the processor is parked, the kept writes and frames of the lost steps are forgotten, the module drops the layers of the frozen and the open step so that every byte of memory is the safe step's again, and the monitor sets the processor and every device back to the state read at that step, in the machine that is already there. Nothing is made again and nothing is booted. The machine's clocks are not set back: to the machine a little time has passed.

More on each part: [steps](heal/docs/steps.md), [the module's healing](heal/docs/healing.md), [pages whose memory is destroyed](heal/docs/marked-pages.md), [setting a machine back where it is](heal/docs/step-back.md), [pending disk writes](heal/docs/disk.md), [pending network frames](heal/docs/network.md), [counters](heal/docs/counters.md).

## What we found in virtax and built on

Each of these is a fact of the code that decided a part of the design.

- **Linux marks a lost frame and does nothing more for a kernel module's pages.** They are on none of its lists, so it neither unmaps nor replaces them. The module itself has to make sure a marked page is never mapped, copied up, put away or read out. That is the first commit, and it is useful with healing off too: branch [`marked-pages`](../../tree/marked-pages).
- **Network frames never pass through the monitor.** vhost-net moves them in the host's kernel. But each queue is given its tap on its own, and vhost-net leaves a queue alone that has none. So while frames are kept, the monitor serves the transmit queue itself and vhost-net keeps the receive queue. The machine's driver is told nothing.
- **A disk has no way back, but it has one door.** Every request goes through the storage server's `Block` trait. `Pending<B>` wraps it: writes become numbered entries in memory, reads see them over the disk, and a commit writes a step's entries in order.
- **Nothing put state into a running machine.** Saved state was only ever loaded into a new one. `Vm::set_in_place` is new, and the order it sets things in matters at seven points, each written down with its reason in [step-back.md](heal/docs/step-back.md).
- **A region can have 64 layers.** A step every 100 ms would use them up in seconds, so safe steps are merged, eight at a time, while the machine writes on.
- **The worker owns a machine's layers and may restart at any time.** Healing's layers are private to the module. A worker that lists the region meanwhile sees it as it knew it, and when healing is turned off, or the monitor is killed, the region gets its chain back.
- **A frame's `page->private` belongs to the page's owner.** Each page carries its index there, so when the kernel reports a lost frame the module finds the page in one step instead of searching the memory.
- **A machine asks its neighbour's address again after a few seconds.** Frames kept longer than that make it drop the neighbour. Steps held for 8 s showed it: the machine counted 230 datagrams dropped, the same 230 the host missed. That is why no step may be longer than 2 s.
- **Some kernels cannot mark a lost page.** The test rig boots a stock Ubuntu 6.17 kernel in a virtual machine of its own and heals machines inside it. On a host that cannot survive a bad read, the module loads as ever and refuses to turn healing on, with the reason.

## Properties and the tests that hold them

| Property | Test | In |
|---|---|---|
| A page of a safe step that is lost comes back with its very bytes | `a_thousand_lost_pages_are_each_made_again_with_their_very_bytes` | [module](worker/kernel/tests/memory/heal/losses.rs) |
| The machine does not notice | `a_hit_on_a_safe_page_is_not_noticed_by_the_guest` | [real machines](worker/vmm/tests/heal.rs) |
| A page lost before it is safe takes the machine back, and it runs on | `guest_time_never_goes_back_across_a_thousand_step_backs` | [real machines](worker/vmm/tests/heal.rs) |
| All processors of a machine go back together, with what one had told another | `a_machine_of_four_processors_goes_back_whole_and_its_time_never_does` | [real machines](worker/vmm/tests/heal.rs) |
| After going back, every byte of memory is the safe step's | `after_a_step_back_every_byte_is_the_safe_steps` | [module](worker/kernel/tests/memory/heal/back.rs) |
| What a step did is seen outside only once the step is safe | `what_a_step_did_is_seen_outside_only_once_the_step_is_safe` | [real machines](worker/vmm/tests/heal.rs) |
| A write made in a step that was lost never reaches the disk | `a_hit_on_a_page_being_written_steps_the_machine_back_and_it_runs_on` | [real machines](worker/vmm/tests/heal.rs) |
| No frame of a step that was lost reaches the host, and every frame of a step sent does, in order | `no_frame_of_a_step_abandoned_reaches_the_host_and_every_frame_of_one_sent_does_in_order` | [real machines](worker/vmm/tests/step_back.rs) |
| A page lost while its step is being made safe never gets into parity | `a_page_lost_while_its_step_is_made_safe_never_reaches_parity` | [module](worker/kernel/tests/memory/heal/steps.rs) |
| Memory that changed with nothing to tell of it is found by its checksum and rebuilt | `a_safe_page_changed_without_a_mark_is_found_by_the_patrol_and_rebuilt` | [module](worker/kernel/tests/memory/heal/losses.rs) |
| A rebuilt page whose checksum is wrong is never put in place | `a_page_made_again_that_is_not_what_its_sum_is_of_is_never_put_in_place` | [module](worker/kernel/tests/memory/heal/losses.rs) |
| A machine check the processor takes while it runs the machine is survived | `machine_check_after_machine_check_the_machine_runs_on` | [real machines](worker/vmm/tests/heal.rs) |
| Healing is what survives it: without, the monitor ends | `machine_check_with_healing_off_ends_the_machine` | [real machines](worker/vmm/tests/heal.rs) |
| An eighth of the memory lost at one instant is rebuilt | `an_eighth_of_the_memory_lost_at_once_is_made_again` | [real machines](worker/vmm/tests/heal.rs) |
| A database under load loses an eighth of its memory again and again, and no transfer it answered | `a_database_under_load_loses_an_eighth_of_its_memory_and_no_transfer` | [real machines](worker/vmm/tests/heal.rs) |
| In every order of events nothing of a step that was lost is seen outside | `in_every_order_of_events_nothing_of_a_step_that_was_lost_is_seen_outside` | [monitor](worker/vmm/src/vm/heal_orders_tests.rs) |
| What a machine was sent since its safe step is given to it again, in order | `what_came_since_the_safe_step_is_given_again_in_its_order_and_nothing_else` | [monitor](worker/vmm/src/vm/virtio/net_again_tests.rs) |
| No processor runs on over memory of two different steps | `an_eighth_of_the_memory_lost_at_once_is_made_again` | [machines](worker/vmm/tests/heal.rs) |
| A machine wanted healed is captured, paused, hibernated and given disks, and heals again after | `a_healed_machine_is_captured_and_heals_again` and those beside it | [worker](worker/bin/src/work/tests/healed.rs) |
| What cannot be rebuilt stops the machine, with the reason | `a_page_and_its_parity_lost_at_once_stop_the_machine_with_the_reason` | [real machines](worker/vmm/tests/heal.rs) |
| A lost frame is never given out again | `a_bad_frame_is_never_given_out_again` | [module](worker/kernel/tests/memory/heal/losses.rs) |
| A step is safe in every region of a memory or in none | `a_step_of_two_regions_is_safe_in_both_or_in_neither` | [module](worker/kernel/tests/memory/heal/steps.rs) |
| Running out of memory at any point of a step changes nothing | `a_step_that_runs_out_of_memory_at_any_point_changes_nothing` | [module](worker/kernel/tests/memory/heal/steps.rs) |
| A step that cannot go on never lets the machine run on, nor its output out | `a_step_that_cannot_go_on_never_lets_the_machine_run_on_nor_its_output_out` | [monitor](worker/vmm/src/vm/heal_tests.rs) |
| A pending write whose checksum is wrong is never written, nor any of its step | `a_pending_write_whose_sum_is_wrong_is_never_written_nor_any_of_its_step` | [storage](worker/storage/src/vhost/pending_tests.rs) |
| A storage server killed in a commit says what is gone | `a_server_killed_in_a_commit_leaves_the_first_of_its_writes_and_says_they_are_gone` | [storage](worker/storage/tests/server/pending.rs) |
| A machine set back in place 10,000 times under load works on | `a_machine_set_back_to_the_state_just_taken_again_and_again_works_on_unbroken` | [real machines](worker/vmm/tests/step_back.rs) |
| A monitor killed while healing leaves a region the worker can use | `the_vmm_killed_while_healing_leaves_a_region_the_worker_can_use` | [real machines](worker/vmm/tests/heal.rs) |
| A bus error that is not of the healed memory still ends the monitor, as before | `a_bus_error_that_is_not_ours_still_ends_the_vmm` | [real machines](worker/vmm/tests/heal.rs) |
| A disk whose writes are not kept has every request passed straight through | `a_disk_whose_writes_are_not_kept_has_every_request_passed_through` | [storage](worker/storage/src/vhost/pending_tests.rs) |

The module's tests also make every allocation of a step, of a step back and of turning healing on fail in turn, and hold each of them at the points where a second caller could slip in (`hold_heal_*`, [healing.md](heal/docs/healing.md#trying-it)).

## What was built during the hackathon

All of it: more than 28,000 lines on top of virtax `e03ca43`, none of them written before the hackathon. Everything else in this repository is virtax's. The repository keeps virtax's whole history, so most of its commits are virtax's; `git log e03ca43..` lists only ours, and `git diff e03ca43` shows every line of it.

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

## Earlier work

Remus (Cully et al., NSDI 2008) keeps a second server in step and holds output until it has the step. Healing holds output the same way, and needs no second server: the copy is parity inside the same machine's memory. Diskless checkpointing (Plank, Li and Puening, 1998) kept parity of checkpoints across processors. Memory mirroring gives up half the memory to survive what this survives with an eighth. Linux's own handling of lost memory (`memory_failure`) answers the process that maps the page with a bus error, which is where this starts.

## Run it

On Ubuntu 24.04, x86-64, with KVM and nested virtualization:

```sh
./setup                 # once: installs what the build needs
heal/run                # the module's healing tests, then real machines healed
heal/run guests thousand_step_backs    # one test by part of its name
heal/run checks         # machine checks from outside the server; on AMD, VIRTAX_TRY_QEMU=a QEMU of 9.1 or later
VIRTAX_TRY_HERE=1 worker/vmm/try/heal   # on this server itself, if it runs Ubuntu's 6.17 kernel: loads the module into it
heal/orders --planted   # every order of events through the steps, and with mistakes planted in them; neither KVM nor root
MEMORY=6G heal/through-vx 3   # on a cluster that runs this build: the same through vx alone
heal/verify             # the numbers of heal/evidence
heal/verify --readme    # fails if this page says anything else
```

`heal/run` fetches a stock 6.17 kernel from Ubuntu's archive, boots it in a virtual machine of its own, loads the host module there and heals machines inside it. It keeps what the tests print in `target/heal-run` and prints the result table from your run. `VIRTAX_TRY_BACKS`, `VIRTAX_TRY_HITS` and `VIRTAX_TRY_STEPS` set how many times.

To heal a machine of your own on a cluster that runs this build: `vx machine heal <machine>` ([vx.md](heal/docs/vx.md)). Its monitor takes the order `Heal` by itself too, with a step length from 10 to 2,000 ms if you want one ([`vmm.proto`](worker/vmm/proto/virtax/vmm/vmm.proto)), and `Healing` answers the counters.

## License

Unscathed is a change to virtax and keeps virtax's licenses for each part it touches; see [LICENSE](LICENSE). virtax's own README is [VIRTAX.md](VIRTAX.md).
