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

## When it cannot

What the monitor refuses is said on the machine, as what it waits for, and asked again every
five seconds: a host without the module's healing, an arm64 worker, a machine with fewer
processors than it may have, no room for the parity. The machine runs on unhealed.
