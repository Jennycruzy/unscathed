# The runs the README's numbers come from

`heal/verify` reads these files and nothing else.

| File | What it is |
|---|---|
| `real-guests.log` | What `heal/run guests` printed on 31 December 2026, from 12:39 to 13:15 UTC, at commit `2de8f57da`: all 23 tests of real machines healed, one after another |
| `real-guests-again.log` | `heal/run guests a_hit_on_a_page_being` at commit `8a750a64f`, the same day |
| `machine-checks.log` | `worker/vmm/try/heal` with `VIRTAX_TRY_MACHINE_CHECKS=1` and `VIRTAX_TRY_CHECKS=30`, on 2 January 2027 on the physical server below, the kernel under test in a virtual machine there, at commit `aa1e1f8b3`: the two tests with machine checks from outside the server |
| `units.log` | The monitor's unit tests run as root, those that need root too, at commit `7a43db4c3`, on the physical server below |
| `orders.log` | `heal/orders --planted` there, at the same commit |
| `physical/one.log` | Every real-machine test, one after another, the machines of one processor, on a physical server on 2 January 2027, at commit `7a43db4c3` |
| `physical/four.log` | The same with machines of four processors |
| `physical/eighth-one.log`, `physical/eighth-four.log` | `an_eighth_of_the_memory_lost_at_once_is_made_again` there with `VIRTAX_TRY_STRETCHES=100`, the machines of one and of four processors, at commit `aa1e1f8b3` |
| `physical/database.log` | `a_database_under_load_loses_an_eighth_of_its_memory_and_no_transfer` there with `VIRTAX_TRY_SECONDS=60`, a machine of four processors, at commit `7a43db4c3` |
| `physical/speeds.log` | `what_a_healed_machine_carries_is_told` there, with steps of 100, 50, 20 and 10 ms |
| `physical/speeds-large-buffer.log` | The same, the machine given a TCP send buffer of 16 MiB |
| `physical/cost-one.log`, `physical/cost-four.log` | `what_the_steps_cost_is_told` there, with steps of 100, 20 and 10 ms, of one and of four processors |
| `physical/speeds-own.log`, `physical/cost-own-one.log`, `physical/cost-own-four.log` | The same two tests at commit `7a43db4c3`, the length of the steps left to the monitor, and 100 ms beside it |

In the first run `a_hit_on_a_page_being_written_steps_the_machine_back_and_it_runs_on` stopped on a limit of the test program's own: `unbroken.c` took a sleep that ends more than a second late for broken, and a machine that goes back over steps of 2 s loses more than that. The test now tells the program how much its machine may lose (`8a750a64f`), and its run is the second file. `heal/verify` takes each test's last run.

Runs of the machine checks before this one found faults in the test itself, each mended before the next: machine checks that QEMU and KVM lost on their way, after which the machine read a destroyed page that nothing had reported, and a test server whose own timers were late. The test now counts the checks its kernel took and measures how late the server was. In a run of 48 that stopped after 21 checks taken, on what a machine said after a lost one, all 21 had been survived.

The server: 4 processors of an AMD EPYC and 16 GiB, itself a virtual machine (Linux 6.18). The tests boot a stock Ubuntu 6.17.0-42 kernel in a virtual machine on it and heal machines of one processor and 256 MiB inside that.

The physical server: an Intel Xeon E3-1240 v3 (4 cores) with 16 GiB, rented by the hour, with Ubuntu's own 6.17.0-42 kernel and no hypervisor under it. The tests run on it directly (`VIRTAX_TRY_HERE=1 worker/vmm/try/heal`), the machines' disks in its memory (`VIRTAX_TRY_STORE`), since its SSD takes 50 ms for a synced write, and the program in the machine leaves its disk alone for 5 ms after each round (`VIRTAX_TRY_APART_US`), since the tests' pool gets no space back and was full after a hundred step backs.

`through-vx-2g.log` and `through-vx-6g.log` are of `heal/through-vx` on the same server, with a whole virtax cluster on it: release 0.1.28 as `virtax-install` puts it on one server, and in it this build's worker, monitor and `vx`, and its host module with the test hooks that destroy the memory. The control and ingress nodes are the release's own. A third of each machine's memory holds random bytes, and their sum is taken inside the machine after each loss.

The database first answered 24 transfers a second while it lost its memory again and again, and 189 with nothing lost. Two causes were in our code. What its clients had sent in a step that was undone was gone, and TCP waited longer before each time it sent it again; the machine is now given it once more ([network.md](../docs/network.md#what-a-machine-is-sent)). And steps that ended early made the machine look busy, so that they stopped ending early ([steps.md](../docs/steps.md#how-long-a-step-is)).

Runs there before these stopped on faults of the tests, each mended before the next. A full pool had the machine wait for room. In three runs some datagrams were missing at the host: the machine's kernel had dropped them itself, having lost the host's address ([network.md](../docs/network.md#what-is-not-covered)); the long test now gives the address for good. And the first four datagrams of a machine of four processors, overtaken before healing was turned on, were taken for repeated ones. A machine of four processors that never heals has datagrams overtaken too: 2 of 147,020 in one run, none in others.

An earlier run on that cluster found a fault in our code. A machine whose freshly written page was lost ran on for a moment before it went back, with the page as it was in the step before, and its kernel could stop on what it read there. The module now holds a processor that touches memory until the machine has gone back, and going back comes before anything else is rebuilt ([healing.md](../docs/healing.md)). `an_eighth_of_the_memory_lost_at_once_is_made_again` fails on a module without that.
