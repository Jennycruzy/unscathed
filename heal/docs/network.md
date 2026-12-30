# Keeping a net's frames pending

A machine that may be set back to an earlier step must not have told anyone of what it
did since. The vmm can keep the frames a machine sends in its own memory, in the order
they came, and give them to the tap only when told that their step will stand. When the
machine is set back instead, it forgets them. Nothing in virtax asks for it yet.

The frames a machine receives are not kept: they come from outside and are the
machine's as they arrive. One it got in a step abandoned is lost to it, as on a wire.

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

- Only a net of one queue pair. One of several is refused.
- What a machine sends another way: its serial port and vsock are not kept.
- A frame waits for its step, so whoever talks to the machine sees its answers later by
  as much.
- Moving or saving a machine with frames pending: they are in this vmm's memory and in no
  state. They must be sent or abandoned before.
- Memory of the vmm's that goes bad under a pending frame is noticed only by its sum, as it
  is sent. A page of the machine's that cannot be read is not handled yet: every read of a
  frame is in one function, `copied`, which can fail.
- Who decides that a step stands, and when to cut one, is not here.

## Trying it

    cargo test --package virtax-vmm --lib -- --include-ignored net_pending    # as root, with KVM and vhost-net

- `net_pending_tests.rs` holds the frames alone, then a ring that a driver of the test's
  own fills, then the net with vhost-net on a tap. In one, 30,000 frames are sent through a
  ring of 16 places, cut into tens of thousands of steps meanwhile, and what serves the ring
  is ended and started anew at every seventh: each frame is heard once and in order.
