# A machine that goes on in steps

`Healable::heal` (`worker/vmm/src/vm/heal.rs`) has a machine go on in steps, each made
safe before anything it did leaves the machine. It joins what the other pages here tell
of: the [healing](healing.md) of its memory, the pending [writes](disk.md) of its disks
and the pending [frames](network.md) of its nets.

It is turned on and off by the order `Heal` of the vmm's service
(`worker/vmm/proto/virtax/vmm/vmm.proto`), with the length of a step in milliseconds: 100
if none is given, from 10 to 2,000. `Healing` answers how it stands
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

## Turning it on and off

On: the devices are quieted, the module turned on (`HEAL_ON`), and the machine runs on while
its parity is built. Then the disks' writes and the nets' frames are kept pending, and the
first step is taken. The order is answered once that step is safe. If the module or the
parity cannot be had, nothing is changed and the order is refused with why.

Off: one last step is taken and made safe, what it did is let out, the module is turned off,
and the machine runs on, its writes and frames going straight out as before.

It is refused, with why, for a machine that does not run or is paused, that has more than
one processor, a net of more than one pair of queues, a disk that is a file of the host's, a
disk out of the storage server's reach or still being let go of, memory that is not the host
module's or whose size is being changed, and for one that heals already. A machine that
starts again is not healed until it is told to be.

## Orders meanwhile

| Order | |
|---|---|
| Save, Resize, Plug, Unplug | refused: `the machine's memory is being healed: turn healing off first` |
| Pause | waits for the step under way to be let out, at most 10 s, and then no step is taken. A lost page is healed still. Nothing but Resume lets the processor run |
| Resume | the steps go on |
| Throttle | as ever |
| Stop, and a machine that ends or restarts by itself | one last step is made safe and let out first, so that what the machine was told is on its disk is there |

The host is given back none of the memory the machine says is free: the module keeps it
([healing.md](healing.md)), and the balloon takes that for an answer.

A vmm that does not heal its machine takes none of this path. The one branch is
`Healable::healing`, none for such a machine: `pause`, `resume` and `over` go straight to
the machine then.

## When a step cannot be made safe

| What | What becomes of the machine |
|---|---|
| A page of a safe step is lost | it is made again; the machine does not notice |
| A page written since the last safe step is lost | it stops |
| Two pages of one group, or a page and its parity, are lost at once | it stops |
| The storage server went away with writes pending, or the link of a disk broke | it stops |
| The storage server went away in a commit | it stops |
| The storage server does not answer, or has no room | it is asked again until it answers; the machine runs on, and its next step waits |

A machine that stops for this has ended by itself with a fault, and says why (`why_ended`).
What it did since its last safe step is not let out: its frames are forgotten and its writes
abandoned.

The second and the fourth row are losses a machine could be set back from
([step-back.md](step-back.md)), and that is not done yet. `Steps::go_back` is the one place
that is to do it. Until then it answers why the machine stops, and no machine runs on from
memory that was lost.

A lost page the processor comes upon first is healed in the fault, by the module. Only a
page that cannot be made again answers the processor with a bus error, and the vmm has no
handler of that signal yet: a machine that touches such a page before the thread has
stopped it takes the vmm's process with it. Nothing of its step goes out then either.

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
machine's page tables on their own. What a step costs on a host that is not a virtual
machine was not measured.

## Trying it

    worker/vmm/try/heal [PART OF A TEST'S NAME]

boots a stock 6.17 kernel in a virtual machine of its own, since a host's kernel may lack
what marks a lost page (`CONFIG_MEMORY_FAILURE`), and heals machines in it, two hypervisors
deep. It needs KVM with nesting, gcc, sudo, what `worker/kernel/try/in-stock-vm` needs, and
that kernel's headers. The tests (`worker/vmm/tests/heal.rs`) give a vmm its orders over its
socket; the machine's memory is the module's, its disks a storage server's in a process of its
own, and it runs `worker/vmm/try/unbroken.c`, which knows what its work must come to.

The order of a step, and that each failure of one ends as told above, is held by
`worker/vmm/src/vm/heal_tests.rs` with nothing but the step's parts named.
