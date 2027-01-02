# Measured

Every table here is written by [`heal/verify`](../verify) from the raw logs in [`heal/evidence`](../evidence), whose [README](../evidence/README.md) says how each was made. `heal/verify --readme` fails if a number here differs from the logs.

## On a physical server

An Intel Xeon E3-1240 v3 (4 cores, 2013) with Ubuntu's stock 6.17 kernel. All processors of a machine stop, go back and run on together.

<!-- heal/verify: physical -->
| Machine | Went back and ran on | Held for, median / p99 / most | Frames heard | Longest sleep of 1 ms | Every real-machine test |
|---|---|---|---|---|---|
| one processor | **1,000 of 1,000**, in 226 s | 5.4 / 17.7 / 18.1 ms | 426,964, each once | 419 ms | 26 of 26 passed |
| four processors | **1,000 of 1,000**, in 222 s | 7.2 / 18.7 / 19.1 ms | 574,794, each once | 233 ms | 26 of 26 passed |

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

**The eighth** is one stretch of the machine's memory, at a new place each time. Every page of it is destroyed in the safe step, the frozen one and the open one, before healing can see the first. Between losses the machine sums 100 MiB of random bytes it holds in memory, and the sum has to be the first one.

**The database** runs pgbench's own transfer, its statements sent as one, for clients that each wait for the answer. The next eighth is lost half a second after the last page is rebuilt. Every transfer a client was answered for has to be in the books once, the four sums have to be the same, the indexes have to match their tables, and the machine's kernel log has to be clean.

## What healing takes

<!-- heal/verify: speeds -->
| | Sums done, one processor | Sums done, four | TCP to the host | the same, its send buffer 16 MiB | Disk, 64 KiB writes | Disk, 4 KiB writes one by one |
|---|---|---|---|---|---|---|
| healing off | 100% | 100% | 370 to 404 MB/s | 417 to 422 MB/s | 116 to 136 MB/s | 9,825 to 11,610 a second |
| **healing on, as it is unless told** | 94% | 97% | **114 to 123 MB/s** | not measured | 107 to 111 MB/s | 10,156 to 11,984 a second |
| a step every 100 ms | 95% | 97% | 2.0 to 7.7 MB/s | 4.5 to 5.9 MB/s | 75.7 to 107.3 MB/s | 10,661 to 11,189 a second |
| a step every 50 ms | not measured | not measured | 15 to 19 MB/s | 24 to 60 MB/s | 99.8 to 104.0 MB/s | 10,443 to 11,039 a second |
| a step every 20 ms | 76% | 87% | 57 to 61 MB/s | 184 to 190 MB/s | 80.4 to 92.3 MB/s | 8,972 to 10,158 a second |
| a step every 10 ms | 57% | 75% | 104 to 113 MB/s | 194 to 199 MB/s | 77.5 to 87.4 MB/s | 7,180 to 9,035 a second |
<!-- heal/verify: end -->

Unless it is told a length, a step is 100 ms and ends early where that gains much or costs little ([steps.md](steps.md#how-long-a-step-is)). A given length is the dial: short steps send more, long ones compute more.

The machines' disks are in the server's memory here, so the disk columns measure the path and not a drive.

Parity takes one page for every eight of the machine's memory, and the checksums 8 bytes a page.

## In a virtual machine

The same tests with the whole server itself a virtual machine, as `heal/run` runs them for you. Every change of a page table is then followed by two hypervisors, so steps cost far more than on a physical server.

<!-- heal/verify: lead -->
We destroyed a page that a running machine was writing, 1,000 times in a row. Every time it went back to its last safe step, in 5.8 ms at the median, and ran on: 62,895 numbered network frames reached the host, each once and in order, and no clock went back. 50 pages at rest were destroyed too: each was rebuilt from parity within 8.9 ms, and the machine never noticed. Then we gave the processor 30 machine checks from outside the server while it ran the machine, each for a page destroyed under it: the machine ran on after every one. With healing off, one ends it.
<!-- heal/verify: end -->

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
