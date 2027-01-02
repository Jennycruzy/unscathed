# Healing from vx

```console
$ vx machine heal web-1          # heal its memory while it runs
$ vx machine get web-1           # "Memory healed: yes", and why not when it cannot be
$ vx machine heal web-1 --off
```

The SDK has the same as `client.machine(id).heal(true)`.

## Where it is kept

The machine gets the label `virtax.heal=on`. Labels are in the cluster's record of a machine
already: every control node has them, they go where the machine goes, and a cluster whose nodes
run different builds agrees on them. A field of its own would have been a change of the rules
the nodes agree by, for one bit. `vx machine update --label` replaces a machine's labels, and
leaves this one as it was unless it is named.

A worker of a build that does not know the label ignores it.

## What the worker does

The worker that runs the machine tells its monitor to heal it, with the steps' length left to
the monitor (`worker/bin/src/work/healed.rs`, [steps.md](steps.md)). It asks every five seconds
how healing stands, since a machine that restarts by itself is no longer healed, and turns it
on again.

The monitor does not save a healed machine nor change its devices. So the worker turns healing
off before each of these, and on again at its next look at the machine:

| | Healed |
|---|---|
| A capture | off while the machine is held still, then on |
| A disk or a net given or taken, a new size | off for the change, then on |
| A move | off from its start, since its rounds read the memory; on where the machine lands, or where it stays when the move is called off |
| A pause, a hibernation | off before; on once the machine runs again |
| A stop, a start | on again once it runs |

## When memory is lost

The worker's log says it, with the pages made again and whether the machine went back:

```
WARN virtax_worker::work::healed: memory of this server was lost under the machine, and it is healed: the kernel's log names the frames id=mch_… rebuilt=45794 went_back=1
```

A command that `vx machine exec` is running in the machine at the moment it goes back is cut:
the channel it runs over, vsock, is reset ([step-back.md](step-back.md)). `vx` exits with 125
and says that init does not answer. The next command is answered. The worker does not run a cut
command again by itself, since it cannot know whether running it twice does harm.

## Seen on a cluster

[`heal/through-vx`](../through-vx) makes a machine on a running cluster, heals it with `vx`,
destroys an eighth of its memory at one instant several times, sums what the machine holds after
each, and captures, pauses and resumes it to see it healed again. What it makes it removes.

```console
$ MEMORY=2G heal/through-vx 5
```

### What the first runs on a cluster found

They found a fault that no test before had. A page lost while the machine is writing it has to
take the machine back. The monitor first made everything else again, 0.3 s for 64 MiB, and until
it went back the machine ran on, with that page as it was at the safe step. Going back undid
whatever came of it, and so the tests saw nothing. But virtax's own guest powers the machine off
when its command dies, and its init tells the worker over vsock, which is not kept back: the
worker then ended a machine that was about to go back. Losing one certain 64 MiB of a 512 MiB
machine ended it each time.

A processor is now stopped at the touch and held until the machine has gone back, and going back
comes before anything else is made again ([healing.md](healing.md#lost-pages)). The same loss was
then survived 25 times of 25. `an_eighth_of_the_memory_lost_at_once_is_made_again` holds it: a
thread in the machine writes its pages and reads them back at once, and says so on the console,
which going back does not undo, if one reads as it was before.

## When it cannot

What the monitor refuses is said on the machine, as what it waits for, and asked again every
five seconds: a host without the module's healing, an arm64 worker, a machine with fewer
processors than it may have, no room for the parity. The machine runs on unhealed.
