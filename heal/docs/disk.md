# Keeping a disk's writes pending

A machine that may be set back to an earlier step must not have changed its disk
since. `virtax-storage` can keep a volume's writes in its memory, in the order they
came, and write them to the disk only when told that their step will stand. When the
machine is set back instead, it forgets them. A machine that goes on
in steps asks for it ([steps.md](steps.md)).

`Pending<B>` (`worker/storage/src/vhost/pending.rs`) lies around the disk of every
volume a vmm attaches. It passes everything through until it is told to keep the
writes.

## What a request does while writes are kept

| Request | What happens |
|---|---|
| Write | becomes an entry: the next number, the place, a copy of the bytes, a CRC-32C of place and bytes |
| Zeroes, discard | an entry without bytes; a discard is zeroes, as on the disk itself |
| Read | what is pending, over what the disk has. The disk is not read if what is pending covers it all |
| Flush | answered at once |

A flush answered at once is only right because nothing the machine says leaves the
worker before its step is committed. Whoever has the writes kept has to see to that;
nothing here does.

## The orders

The vmm that has the volume sends five orders over the storage server's socket
(`storage.proto`). `Storage` in `worker/vmm/src/storage.rs` has a call for each.

| Order | What it does | Asked again |
|---|---|---|
| `Pend` | keeps the writes from here on, or, with none pending and the disk flushed, no longer | answers the same number |
| `Cut` | has every request taken answered, takes no more, and ends the step; says where each ring stands | the same, until the `Go` |
| `Go` | takes requests again | nothing changes |
| `Commit` | writes the steps up to one to the disk, lowest number first, then flushes it | done at once |
| `Abandon` | has every request taken answered, then forgets the writes since a step | nothing is left to forget |

- After `Pend`, `Cut` and `Abandon` nothing is taken from the rings until a `Go`, also
  from a ring that starts meanwhile.
- `Commit` goes on while the machine runs and writes. An entry is read over the disk
  until the disk has it.
- `Commit` checks the sum of every entry of its steps before it writes the first. If
  one is wrong it answers that, writes nothing, and never writes that step.
- `Abandon` answers what was taken into the machine's memory as it is then, so it goes
  before that memory is put back. It is refused for a step before one that a commit
  has begun to write.
- The machine's other devices must be quiet before its memory is put back. A resume
  that is refused because a block is lost leaves them running: they are quieted again.
- A read does not check sums. An entry damaged in memory can be read back wrong by the
  machine; it cannot reach the disk.

## Room

At most 256 MiB is kept for a volume, 256 bytes counted for each entry besides its
own. Past that the rings are left alone: requests wait in the machine's memory,
untaken, reads too, until a commit makes room. It can go over by one request a ring.
No write ever waits on a thread of the storage server, so a cut or the stop of a ring
waits for no room. Each time a ring is left alone is counted; `Cut` answers the count.

## When something goes away

What is pending belongs to the vmm's process, not to its link. It goes by a number that
is never given twice.

| What goes | What becomes of the writes | What the vmm sees |
|---|---|---|
| The link, the storage server lives | kept | the block is lost; `Pend` after the next attach answers the same number |
| The storage server, between commits | gone; the disk is at the last commit | `Cut` and `Go` answer `Undone::Gone` with that step; `Abandon` to that step is done |
| The storage server, before or in the commit of a step the machine can no longer be set back before | gone; the disk has the first of the step's writes, or none | `Commit` answers `Undone::Lost`, however often it is asked. The machine must stop |
| The vmm | forgotten, as its process ends. A commit under way goes on; one that waits for room in the pool stops where it is | |

The storage server cannot tell the second row from the third: it knows nothing after
it starts again. The vmm can, since it knows which commits it asked for and which were
answered. An order with no answer is `Undone::Unanswered`: it is not known whether it was
done, and it is asked again.

A vmm joins a block whose link broke to a new session by itself, and the machine goes
on. It does not do so for a block whose writes are kept: the machine was answered writes
the next session may not have. `VhostUserBlock::activate`
(`worker/vmm/src/vm/virtio/vhost_user.rs`) refuses it unless the machine was set back. It
is checked there because that is the one place where rings start on a new link, whoever
asks: the mending of a broken link, a resume or the machine's driver. Until then the
block is lost, its requests wait in the ring, and a resume is refused.

As the machine set back starts, the vmm attaches the volume, sends `Pend`, and starts no
ring if other writes than it knows of are missing.

## What is not covered

- The entries are in the storage server's memory and nowhere else.
- A storage server that ends in a commit leaves a step half written. There is no log to
  finish it from.
- A snapshot of the volume, or a move to another worker, has what is committed. Neither
  waits for what is pending.
- A block unplugged while its writes are kept keeps them until the vmm ends.
- Who decides that a step stands, and when to cut one, is in [steps.md](steps.md).

## Trying it

    cargo test --package virtax-storage --lib -- vhost::pending taking
    cargo test --package virtax-storage --test server -- carry::pending
    worker/vmm/try/step-back-here kept_pending

- `pending_tests.rs` holds `Pending` alone to the above. In one test eight threads write
  over each other while each step is committed as the next runs: after each of 40 commits
  the disk is byte for byte what was read at the cut.
- `taking_tests.rs` does the same for the rings: the cut, the most that is kept, a stop, a
  new session.
- `worker/storage/tests/server/pending.rs` runs a real storage server, in some tests as a
  process that is killed: each row of the table above has a test there. In the one killed
  in a commit, it kills itself after 37 of 96 writes, and the disk then holds the 37 (one of
  them of zeroes, which cannot be told from none) and none of the others.
- `a_machine_whose_writes_are_kept_pending_is_set_back_with_its_disk_though_its_link_breaks`
  (`worker/vmm/tests/step_back.rs`) boots a machine of one processor and 256 MiB. It runs
  `unbroken.c`, which writes to its disk and reads back past the page cache. A step is cut and
  committed, the machine runs on for 20 ms or more, its memory is put back by hand and its
  disk by `Abandon`. It has a storage server of the test's own, which serves a file
  through the same `Pending`.

On an AMD host that is itself a virtual machine (Linux 6.18) the last set the machine back
300 times, 100 of them after its link broke and 100 after what was pending was gone too.
Microseconds, median / 99th percentile / largest, with about three writes a step,
while other work ran on the host:

| `Cut` | `Commit` | `Abandon` |
|---|---|---|
| 396 / 5215 / 8530 | 418 / 8331 / 8524 | 461 / 4729 / 19410 |

Each includes the call to the storage server and the thread the test makes it from.

What it costs a disk that does not keep its writes is one atomic load a request and one
each time a ring is looked at. On the same host, with a disk in memory, one ring four
requests deep and half of them 4 KiB writes, requests a second, over 15 runs of each
(`what_a_disk_that_could_keep_its_writes_costs_while_it_does_not`):

| | Least | Median | Most |
|---|---|---|---|
| The disk alone | 98,332 | 115,079 | 146,112 |
| Through `Pending`, not keeping | 101,824 | 114,157 | 150,520 |
| Through `Pending`, keeping | 72,649 | 87,090 | 121,005 |

The first two differ by less than two runs of either do.
