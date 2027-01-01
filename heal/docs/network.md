# Keeping a net's frames pending

A machine that may be set back to an earlier step must not have told anyone of what it
did since. The vmm can keep the frames a machine sends in its own memory, in the order
they came, and give them to the tap only when told that their step will stand. When the
machine is set back instead, it forgets them. A machine that goes on
in steps asks for it ([steps.md](steps.md)).

The frames a machine receives are its own as they arrive. Those of a step abandoned are sent
to it again ([below](#what-a-machine-is-sent)).

## Who serves which queue

vhost-net moves frames between the tap and the machine's queues in the host's kernel, and
the vmm sees none of them. Each queue is given its tap on its own (`VHOST_NET_SET_BACKEND`),
and vhost-net leaves alone a queue that has none. So while a net's frames are kept:

| Queue | Served by |
|---|---|
| Receive | vhost-net, as ever |
| Transmit | the thread `virtax-heal-tx` of the vmm (`Serving`, `worker/vmm/src/vm/virtio/net_pending.rs`) |
| Control | the same thread, so that one lock stops all of the net that writes to the machine's memory from the vmm |

The thread copies each frame out of the machine's memory with the virtio-net header
before it, gives it the next number and a CRC-32C, and answers the machine at once. A
frame that is sent is one `write` to the tap, header included.

The machine's driver is told nothing and settles nothing anew. A checksum or the cutting
of a large segment that it leaves to the device is said in the header, and the tap does
both from there, as it does for vhost-net. So neither is turned off while frames are kept.

A net whose frames are not kept runs on vhost-net alone, by the same calls as before.
`Net::activate` has one branch on it, and says so there.

## The orders

| Order (`Vm`, `Pending`) | What it does |
|---|---|
| `pend_net` | quiets the net, has its frames kept from here on, starts it again. The machine may be running |
| `cut_net` | has the net stand still and ends the step; says where each ring stands |
| `go_net` | lets the net go on. After a save the resume does it |
| `Pending::send` | gives the frames of the steps up to one to the tap, lowest number first |
| `Pending::abandon` | forgets the frames since a step |
| `pend_net_no_more` | gives the transmit queue back to vhost-net. Refused while a frame is pending |

- A net that stands still for a cut stays set up. vhost-net is given no tap for the
  receive queue and asked where it stands, and to go on it is told that and given the
  tap again: four ioctls. The thread stops between two frames. Until the net goes on,
  nothing of it reads or writes the machine's memory.
- `send` goes on while the machine runs and sends. A step is sent once; asked again, it is
  answered as done. A step not cut is refused.
- `abandon` is refused while the thread may take frames, and for a step before one that
  was sent. So the net is quiet, or stands still, before the machine is set back.
- As the queue changes hands, whoever serves it next begins where the other ended: no
  frame is lost or sent twice.
- A disk's writes are committed before the frames of the same step are sent
  ([disk.md](disk.md)). Whoever gives the orders has to see to that; nothing here does.

## What a machine is sent

vhost-net gives the machine what comes, past the vmm. A packet socket on the tap
(`worker/vmm/src/vm/virtio/net_again.rs`) has a copy of each frame the host gives to the tap,
with its virtio-net header, and the kernel keeps them until the next cut. As a step is about to
be cut, what the socket has is noted as of that step, and what is of a safe step is dropped.

A machine that went back to a step has lost what came since with the memory it was in. Once it
runs again, all of it goes to the tap once more, in the order it came. It goes straight to the
tap (`PACKET_QDISC_BYPASS`), so that what the node has attached to the tap does not see it
twice.

Without this a peer has to find out by itself: TCP sends again after a time it doubles with each
loss. A database whose machine lost an eighth of its memory every half second spent most of its
time waiting for requests that had been sent.

- A frame may come twice: one given to the tap just as a step is cut counts as of the next. So
  may one come after another that was sent later. Both happen on a wire.
- 64 MiB are kept of a net. What is over that, or finds no room in the tap as it is sent again,
  is lost as on a wire.
- It needs `CAP_NET_RAW`. Without it the vmm says so once, and what came in a step abandoned is
  lost as on a wire.

## What does not go as sent

| What | What happens | Counted in `Stands` |
|---|---|---|
| A frame's sum is wrong as it is to be sent | it is not sent; those after it are | `damaged` |
| The tap does not take a frame | it is lost, as vhost-net would lose it | `refused` |
| What the machine laid cannot be read as a frame: outside its memory, for the device to write, longer than 1 MiB, or of parts that do not end | the machine is answered and nothing is kept | `unread` |
| 4,096 frames or 64 MiB are pending | the transmit queue is left alone until a send or an abandon makes room; the machine's frames wait in its own queue. The last frame may go over the bytes | `waits` |
| The ring says more waits than it holds, or a request has more parts than the queue has places | the queue is taken from no more until the driver sets the device up again, as for virtax's other devices | logged |
| The vmm ends | the pending frames are gone | |

## Why not a queue on the host's side of the tap

Linux can keep packets in a queue of its own (`sch_plug`) and let them go when told, with a
second device to bring a tap's incoming packets to it. That was not used:

- It lets packets go or keeps them. It cannot forget those of one step and keep the ones
  before.
- What it sees depends on what else the node has attached to the tap: virtax's packet
  programs run there.
- It would be state in the node's network that outlives the vmm, to be found and taken away
  after a crash. The frames here go with the process.

## What is not covered

- The order of frames between a net's transmit queues. A machine of several processors has
  one for each; all are taken by one thread and sent on through one queue of the tap. Each
  queue's frames keep their order, and a program moved to another processor may overtake
  what waits in the queue it left, as on a machine that does not heal.
- What a machine was sent in a step it goes back on, where it cannot be kept (above). Before it
  was, a machine taken back several times a second for minutes lost three answers in a row to
  who has the host's address, gave it up, and dropped datagrams itself before it sent them: 38
  frames missing at the host, 38 `unresolved_discards` in the machine's `arp_cache` counts.
- What a machine sends another way: its serial port and vsock are not kept.
- A frame waits for its step, so whoever talks to the machine sees its answers later by
  as much.
- Moving or saving a machine with frames pending: they are in this vmm's memory and in no
  state. They must be sent or abandoned before.
- Memory of the vmm's that goes bad under a pending frame is noticed only by its sum, as it
  is sent. A page of the machine's that is lost as a frame is read from it (`copied`) is dealt
  with as [any other](steps.md#a-lost-page-that-is-touched): the frame is of a step the
  machine goes back on, and is forgotten.
- Who decides that a step stands, and when to cut one, is not here.

## Trying it

    cargo test --package virtax-vmm --lib -- --include-ignored net_pending    # as root, with KVM and vhost-net
    worker/vmm/try/step-back-here no_frame_of
    worker/vmm/try/step-back-here pings_and_carries
    worker/vmm/try/step-back-here a_net_cut

- `net_pending_tests.rs` holds the frames alone, then a ring that a driver of the test's
  own fills, then the net with vhost-net on a tap. In one, 30,000 frames are sent through a
  ring of 16 places, cut into tens of thousands of steps meanwhile, and what serves the ring
  is ended and started anew at every seventh: each frame is heard once and in order.
- `no_frame_of_a_step_abandoned_reaches_the_host_and_every_frame_of_one_sent_does_in_order`
  (`worker/vmm/tests/step_back.rs`) boots a machine that sends the host numbered datagrams
  without end. It counts them in its own memory, so set back it sends the same numbers
  again, with a later clock and with what it was told since. A frame of an abandoned step
  that got out would be a number heard twice; a frame lost would be one missing.
- `a_machine_whose_frames_are_kept_pending_pings_and_carries_tcp_both_ways_as_it_did`: ping
  and 23 MB of TCP each way, compared byte for byte, first with the frames straight to the
  tap, then kept with a step every 10 ms.
- `a_net_cut_as_it_stands_goes_on_and_what_that_takes_is_told` times a cut.

On an AMD host that is itself a virtual machine (Linux 6.18), with a machine of one processor
and 256 MiB, all three passed. In the first the machine was set back 300 times: 16,909 of its
frames were sent and 22,528 forgotten. Its frames were then kept no more, each time while it
was held, and kept again, each time as it ran, 100 times over. The host heard numbers up to
20,496, each once and in order.

What the net takes of a cut, 300 times, microseconds, median / 99th percentile / largest:

| | The machine at its own work | The host sends it 20,000 datagrams of 1,200 bytes a second as well |
|---|---|---|
| `cut_net` | 35 / 3898 / 6006 | 32 / 202 / 594 |
| `go_net` | 11 / 23 / 27 | 12 / 58 / 148 |
| Both | 46 / 3918 / 6033 | 46 / 218 / 615 |
| Quieted by a save instead, beside it | 239 / 5537 / 6736 | 253 / 5221 / 8242 |

The medians are the same from run to run, the tails are not: in another run of the same code
the 99th percentile of both was 63 and 282. Other work ran on the host.

537 MB over one TCP connection from the machine, ten times each, MB a second, least / median /
most:

| Straight to the tap | Kept, with a step every 10 ms |
|---|---|
| 119 / 124 / 135 | 119 / 121 / 127 |

The machine makes the bytes with `dd` and sends them with `nc`, on its one processor. The two
being so near says that this machine is held up by neither, not that neither ever costs more:
in one run before these, of nearly the same code, it was 188 straight to the tap and 122 kept.
