# A machine that goes on in steps

`Healable::heal` (`worker/vmm/src/vm/heal.rs`) has a machine go on in steps, each made
safe before anything it did leaves the machine. It joins what the other pages here tell
of: the [healing](healing.md) of its memory, the pending [writes](disk.md) of its disks
and the pending [frames](network.md) of its nets.

It is turned on and off by the order `Heal` of the vmm's service
(`worker/vmm/proto/virtax/vmm/vmm.proto`), with the length of a step in milliseconds,
from 10 to 2,000, or none: then the vmm chooses ([below](#how-long-a-step-is)). `Healing` answers how it stands
([counters.md](counters.md)).

## A step

One thread of the vmm, `virtax-heal`, takes the machine through its steps. Each goes so
(`Steps::take`):

| | What | The machine |
|---|---|---|
| 1 | The module heals the lost pages it knows of (`HEAL_NOW`) | runs |
| 2 | The storage server cuts each disk and says where its rings stand; each net and every other device stands still | runs |
| 3 | The processor is parked | held |
| 4 | Each net's frames are cut; every device is seen to stand; the machine's state is read | held |
| 5 | The module freezes the step (`HEAL_STEP`) | held |
| 6 | The processor runs, then the devices and the disks go on | runs |
| 7 | The module makes the step safe (`HEAL_SAFE`) | runs |
| 8 | The storage server commits the step's writes | runs |
| 9 | The tap is given the step's frames | runs |
| 10 | The state of the step before is dropped; 256 safe pages are read and checked (`HEAL_PATROL`) | runs |

Why the order matters:

- The devices stand before the processor is parked (2 before 3), since waiting for them is
  most of what a cut takes. A device the machine's driver starts anew between the two
  stands no more, and is had to stand again in 4.
- Nothing may write the machine's memory between 4 and 5, or the state read would not be of
  the memory frozen. A device that does not stand refuses to have its state read
  (`Transport::save_standing`).
- The writes go before the frames (8 before 9): a frame may tell another machine of a write.
- The state of the last safe step is kept until the next one is safe: it is what the
  machine goes back to.

The thread waits between steps on the event the module writes when it finds a lost page, so
that one is healed at once and not at the next step.

## How long a step is

With a length given, every step is that long. With none, a step is 100 ms and ends early, 5 ms
after the one before at the soonest, when that gains much or costs little:

| Ends early when | Why |
|---|---|
| a net has kept 256 KiB since the last cut | a connection carries one window a step, so one that sends this much waits for its step |
| a net has kept any frame, and the machine is idle | someone may wait for the answer, and a cut takes little from a machine that waits itself |

A net tells the thread of the steps through an event (`Crowd`, `net_pending.rs`), which looks
at nothing while no frame is kept. How much the machine used is the processor time of the
vmm's process, from one cut to the first that comes 100 ms or more later. A machine at work that says little is cut every 100 ms
as before.

A machine is idle once it leaves half of its processors' time unused, and until it leaves less
than a quarter. Steps that end early take processor time themselves. With one bound for both, a
database was cut early four or five times, looked busy for it, and waited out a whole step.

## Every order of events

The steps are code over a trait, `Parts`, that says what the machine, its memory, its disks and
its nets do. `heal_orders_tests.rs` has the very `Steps` that the vmm runs go over a machine in
miniature, and goes through every order in which the machine, a device or a loss of memory can
come between any two things the steps do. At each it asks that nothing is let out which is not
of a safe step, no frame before the write it tells of and nothing twice; that the machine never
runs on a memory and processors of two different times; that it stops only where it has nothing
to go back to; and, once healing is off, that the disk and the host have all the machine did,
once and in order.

    heal/orders            # the steps as they are, a minute or two of building first
    heal/orders --planted  # the same with each of the mistakes in the script planted

What the host's module, the storage server and the nets do inside one call is not gone through
there: the miniature stands in for them. Their own tests hold them at such points
([healing.md](healing.md)).

## Turning it on and off

On: the devices are quieted, the module turned on (`HEAL_ON`), and the machine runs on while
its parity is built. Then the disks' writes and the nets' frames are kept pending, and the
first step is taken. The order is answered once that step is safe. If the module or the
parity cannot be had, nothing is changed and the order is refused with why.

Off: one last step is taken and made safe, what it did is let out, the module is turned off,
and the machine runs on, its writes and frames going straight out as before.

It is refused, with why, for a machine that does not run or is paused, that has fewer
processors than it may have, a disk that is a file of the host's, a
disk out of the storage server's reach or still being let go of, memory that is not the host
module's or whose size is being changed, and for one that heals already. A machine that
starts again is not healed until it is told to be.

## Orders meanwhile

| Order | |
|---|---|
| Save, Resize, Plug, Unplug | refused: `the machine's memory is being healed: turn healing off first` |
| Pause | waits for the step under way to be let out, or the machine to be back, at most 10 s, and then no step is taken. A lost page is healed still. Nothing but Resume lets the processor run |
| Resume | the steps go on |
| Throttle | as ever |
| Stop, and a machine that ends or restarts by itself | one last step is made safe and let out first, so that what the machine was told is on its disk is there. If that step is lost: [below](#a-machine-that-is-paused-or-that-ends) |

The host is given back none of the memory the machine says is free: the module keeps it
([healing.md](healing.md)), and the balloon takes that for an answer.

A vmm that does not heal its machine takes none of this path. The one branch is
`Healable::healing`, none for such a machine: `pause`, `resume` and `over` go straight to
the machine then.

## When a step cannot be made safe

| What | What becomes of the machine |
|---|---|
| A page of a safe step is lost | it is made again; the machine does not notice |
| A page written since the last safe step is lost | a processor that touches it is held there, the machine goes back to that step and runs on, and what else was lost is made again after |
| The storage server went away with writes pending, or the link of a disk broke | it goes back, once the disk is joined again |
| Two pages of one group, or a page and its parity, are lost at once | it stops |
| The storage server went away in a commit | it stops |
| The storage server does not answer, or has no room | it is asked again until it answers; the machine runs on, and its next step waits |

A machine that stops for this has ended by itself with a fault, and says why (`why_ended`).
What it did since its last safe step is not let out: its frames are forgotten and its writes
abandoned.

It stops too where it would go back and cannot: before its first step is safe, when a device
cannot be quieted or a disk has requests in flight that nothing answers, when the module has
no room for 5 seconds to take the memory back in, or when its state cannot be set.

## Going back

What did not become safe never was (`Steps::go_back`). It is a turn of its own, as a step
is, and goes so from wherever in a step the machine was:

| | What | |
|---|---|---|
| 1 | The processor is parked | `Vm::park` |
| 2 | Every device is quieted | `Root::quiesce` |
| 3 | What the safe step did is let out, if it was not all: its writes, then its frames | `Commit`, `Pending::send` |
| 4 | The writes since are abandoned, then the frames | `Abandon`, `Pending::abandon` |
| 5 | The memory goes back | `HEAL_BACK` |
| 6 | The state read at the safe step is set | `Vm::set_in_place` ([step-back.md](step-back.md)) |
| 7 | The devices start, each disk joined to its storage server again if its link broke | |
| 8 | The processor runs, then the disks go on | |

Why the order matters:

- Output is abandoned before the memory goes back (4 before 5). The storage server answers
  what it took before it forgets it, into the memory as it is; after, that would write
  answers into a machine that never asked.
- The memory goes back before the state is set (5 before 6): the state is of that memory,
  and a device reads its rings there as it starts.
- Nothing of the machine runs before 8.

A step that was being made safe is lost with the one after it. The machine's next step has
the number of the first one lost, for the module, the disks and the nets alike. The state of
the safe step is kept until the next is safe, so that a machine hit again goes back to the
same one. What is lost while it goes back has it go back again, from 1.

To the machine, the time since the safe step has passed, with the time the go-back took: no
clock it reads goes back, and a sleep that was to end meanwhile ends late. What was typed on
its console since is gone, and what it wrote there stays written.

### A machine that is paused, or that ends

- An order's pause waits for a go-back as it does for a step. A machine that an order has
  paused is not run by going back: it goes back once it is resumed.
- Turning healing off takes one last step. If that is lost, the machine goes back, and
  another last step is taken.
- A machine that says it ended may have read what was lost, and it may have ended in a step
  that is not safe. The module is asked first, then the last step is taken as it meant to
  end; if either finds something lost, the machine goes back to before it ended and runs on.
  It will end again if it meant to. A processor's thread waits for this instead of ending
  with the machine, and what the machine said of its end before it went back
  counts for nothing (`Ending::WentBack`).
- A machine that is told to stop is not taken back, for it would have to run to come to its
  end again. If its last step is lost its disks have what they had at the safe step, as if
  its power had been cut then, and it ends with a fault that says so.

## A lost page that is touched

The module heals what it can in the fault, whoever touches the page. What cannot be made
again answers with `SIGBUS`, on the thread that touched it: a processor's, which KVM
signals, or one of the vmm's own that reads the machine's memory. The kernel's own reads for
the vmm fail with `EFAULT` or `EHWPOISON`.

While a machine is healed the vmm has a handler of that signal
(`worker/vmm/src/vm/lost.rs`). It has the module heal what is lost, and:

- if the machine must go back or stop, holds the processor and wakes the thread of the steps.
  The page that was touched is by then the safe step's, so the thread goes on and is waited
  for as ever;
- if the machine is lost for good, lays a page of zeros where the lost one was, so that the
  thread that touched it comes to its end. Nothing it reads there goes out;
- if nothing was found lost that this thread did not know of, or a process sent the signal,
  puts back what was done on `SIGBUS` before and has the signal come again. So a bus error of
  anything else ends the vmm as it does one that heals nothing.

The handler is there from before healing is turned on until it is off. It calls the kernel
and writes atomics, and allocates nothing and takes no lock.

The storage server reads the machine's memory from a process of its own, and has no such
handler.

## What it costs

A healed machine's frames wait for the end of their step, so an answer takes up to a step
more, and a TCP connection carries one window a step. A machine asks a neighbour's address
again now and then, and gives up when no answer came in three seconds: it drops what it had
for that neighbour meanwhile. That is why no step may be longer than two. Steps held for 8 s
showed it: the machine's kernel counted 230 datagrams dropped, the 230 the host missed.

After each freeze every page the machine touches faults once. A step must be long enough
for more than that.

Measured by `what_the_steps_cost_is_told` and `what_a_healed_machine_carries_is_told`, one
processor and 256 MiB, on an AMD host that is itself a virtual machine, in a further one of 4
processors. How long a cut holds the processor, in microseconds, median / 99th percentile /
largest, of steps taken for 12 s:

| A step every | Idle | `unbroken.c` at work: sums, sleeps, synced writes, datagrams |
|---|---|---|
| 1000 ms | 1872 / 4665 / 4665 of 12 | 2654 / 3554 / 3554 of 13 |
| 300 ms | 1434 / 2179 / 2179 of 40 | 2555 / 5042 / 5042 of 40 |
| 100 ms | 1277 / 3305 / 3789 of 120 | 2392 / 4773 / 7304 of 120 |
| 20 ms | 1326 / 3366 / 5453 of 579 | not measured: see below |

What the machine gets done, a second:

| A step every | Sums | Sleeps of 1 ms | Synced writes of 64 KiB | TCP to the host | Disk, 64 KiB direct | Disk, 4 KiB direct |
|---|---|---|---|---|---|---|
| never: not healed | 1239 | 672 | 207 | 236 to 350 MB/s | 13 to 21 MB/s | 2250 to 2580 |
| 1000 ms | 963 | 561 | 189 | 0.1 MB/s | 9 to 12 MB/s | 1650 to 1680 |
| 300 ms | 973 | 330 | 103 | 0.3 MB/s | 8 to 9 MB/s | 1230 to 1320 |
| 100 ms | 144 | 92 | 2 | 1.6 to 2.1 MB/s | 4.5 to 5 MB/s | 560 to 640 |

A TCP connection was given 5 s, in which it had not opened its window.

At 100 ms the machine at work does about a tenth of what it does unhealed, and at 20 ms it
does next to nothing but fault: it did not answer in a minute. Its processor waited for
nothing meanwhile: of 24 s it ran, four fifths were in the machine and one fifth in the
kernel that runs it, with 4,500 faults a second. The work done does not account for the four
fifths. We take the rest to go to the hypervisors below, which follow each change of the
machine's page tables on their own.

On a server that is not a virtual machine (Intel Xeon E3-1240 v3, 4 cores, Linux 6.17, the
disks in its memory) the same tests, for 12 s each, say so:

| A step every | Cut, one processor: median / p99 / largest | Sums a second | Cut, four processors | Sums a second |
|---|---|---|---|---|
| never: not healed | | 4426 | | 10086 |
| 100 ms | 337 / 541 / 756 of 120 | 4200 | 495 / 669 / 698 of 120 | 9800 |
| 20 ms | 330 / 635 / 926 of 583 | 3371 | 471 / 609 / 659 of 585 | 8734 |
| 10 ms | 325 / 599 / 826 of 1137 | 2526 | 457 / 542 / 616 of 1133 | 7544 |

What is carried there, by the length of a step, is in the [README](../../README.md#on-a-physical-server).

## Trying it

    worker/vmm/try/heal [PART OF A TEST'S NAME]

boots a stock 6.17 kernel in a virtual machine of its own, since a host's kernel may lack
what marks a lost page (`CONFIG_MEMORY_FAILURE`), and heals machines in it, two hypervisors
deep. It needs KVM with nesting, gcc, sudo, what `worker/kernel/try/in-stock-vm` needs, and
that kernel's headers. The tests (`worker/vmm/tests/heal.rs`) give a vmm its orders over its
socket; the machine's memory is the module's, its disks a storage server's in a process of its
own, and it runs `worker/vmm/try/unbroken.c`, which knows what its work must come to.

Most of these tests lose a page by a hook of the module's, which writes over its bytes and
marks its frame as a machine check would have it marked; the trap itself is not there.

    VIRTAX_TRY_MACHINE_CHECKS=1 worker/vmm/try/heal

runs the two that have the trap. `worker/vmm/try/machine-check` stands outside the server the
machine runs on: it stops that server while its processor is running the machine, writes
random bytes over a frame of the machine's memory, and has QEMU give the processor a machine
check for the address, as it does when its own host's memory fails. The server's kernel takes
the trap, marks the frame and signals the vmm, and nothing of ours has a part in it before
that. On an AMD processor it needs QEMU 9.1 or later, named by `VIRTAX_TRY_QEMU`: an earlier
one does not tell the server that such an error can be recovered from.

A check may be lost between QEMU and the server. The frame is destroyed then and nothing says
so, which no healing can answer. The tests know it by the kernel's own count of machine checks
(`/proc/interrupts`), give that machine up, boot another, and print how many there were. The server may also miss
a timer of its own as it is stopped and given a check. A thread beside the machine, on the
same processor, says how late the server was, and the machine may be no later than that and
the time of three steps.

The order of a step and of a go-back, and that each failure ends as told above, is held by
`worker/vmm/src/vm/heal_tests.rs` with nothing but the step's parts named.
