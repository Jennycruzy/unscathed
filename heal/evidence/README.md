# The runs the README's numbers come from

`heal/verify` reads these files and nothing else.

| File | What it is |
|---|---|
| `real-guests.log` | What `heal/run guests` printed on 31 December 2026, from 12:39 to 13:15 UTC, at commit `2de8f57da`: all 23 tests of real machines healed, one after another |
| `real-guests-again.log` | `heal/run guests a_hit_on_a_page_being` at commit `8a750a64f`, the same day |
| `units.log` | The monitor's unit tests run as root, those that need root too, at commit `230dc49f2`; no line of the monitor has changed since |

In the first run `a_hit_on_a_page_being_written_steps_the_machine_back_and_it_runs_on` stopped on a limit of the test program's own: `unbroken.c` took a sleep that ends more than a second late for broken, and a machine that goes back over steps of 2 s loses more than that. The test now tells the program how much its machine may lose (`8a750a64f`), and its run is the second file. `heal/verify` takes each test's last run.

The server: 4 processors of an AMD EPYC and 16 GiB, itself a virtual machine (Linux 6.18). The tests boot a stock Ubuntu 6.17.0-42 kernel in a virtual machine on it and heal machines of one processor and 256 MiB inside that.
