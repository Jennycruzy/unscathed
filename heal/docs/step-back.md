# Setting a machine back where it is

`Vm::set_in_place` (`worker/vmm/src/vm/mod.rs`) sets a machine that is held
still back to a state taken of it earlier by the same vmm. The machine keeps its
VM, its processors and its devices; nothing is made again. It sets everything but
the machine's memory: whoever calls it puts the memory back to what it was when
the state was taken, before the machine is resumed. A machine that is healed goes back to its last safe
step so ([steps.md](steps.md#going-back)), and nothing else calls it.

It is for a machine on x86-64, of any number of processors: all of them go back together.
On arm64 it is refused.

## The order

1. The state is read whole and compared with the machine. Whatever cannot be set
   is refused here, with the machine as it was (`NotSetBack::Refused`).
2. The devices are quieted, as for a save.
3. The clocks are put back to where they stood as the machine was held, so that
   it does not count the time it was held.
4. The processor, then the interrupt controllers.
5. The devices. Each is reset as its driver would reset it, set as the state has
   it, and starts at the next resume.
6. The interrupt of every running queue is raised once, and the serial port is
   set.

An error after step 3 leaves the machine half set (`NotSetBack::Torn`): it must
not run on.

Why the order matters:

| What | Goes | Because |
|---|---|---|
| Processor state (`mp_state`) | after the special registers | KVM makes a processor at the reset vector runnable as they are set |
| MSRs | after the local APIC | setting the APIC cancels the timer armed since |
| TSC deadline | after every other MSR, and after the TSC's offset | KVM arms the timer when the deadline is written, from the TSC as it is then |
| Pending events | after the registers | setting the registers drops a pending exception |
| Interrupt controllers | after the processor | an interrupt waiting in the IOAPIC goes to the local APIC as it is set |
| Devices, serial port | after both | what they raise lands in them |
| Rings | at the resume | vhost-net reads the used index from the machine's memory as it starts |

## Time

The machine's time is not set back. The TSC's offset and the clock KVM gives the
machine stay as they are, so no clock it reads ever reads less than it did. To the
machine, the time since the state was taken has passed. A timer that was to fire
in that time fires at once.

One thing is undone: if the machine wrote its own TSC since, the offset is moved
back by as much (`IA32_TSC_ADJUST` says how much).

## What is set

- The processor: registers, special registers, XSAVE area, extended control
  registers, debug registers, local APIC, processor state, pending events, and
  every MSR in the state but the TSC and KVM's two counters of time for Hyper-V's
  machines (`0x40000010`, `0x40000020`).
- Both PICs and the IOAPIC.
- Each virtio device: its PCI configuration, MSI-X table and pending bits, what its
  driver settled, its queues and where each stood; the net's count of queue pairs.
- The serial port, with what was typed in and not yet read; the RTC's index
  register; the PCI address register.

## What is not

| What | What happens |
|---|---|
| Memory | the caller's to put back |
| The contents of disks | the caller's to put back; [disk.md](disk.md) says how a storage server does it |
| TSC, KVM clock, ACPI timer, the RTC's time | run on |
| Connections over vsock | reset; the machine is told its transport was reset. The host's ports go on from where they are |
| A block's link that went down since | joined again as the block starts; until it can be, the resume is refused, as after a pause. A block whose writes are kept pending is joined again only here |
| Requests a storage server has in flight | waited for as the devices are quieted; if one is not answered in time the set is refused |
| What was typed into the serial port since | gone |
| What the machine wrote to its serial port since | stays written |
| What the machine sent on its net since | stays sent, unless its frames are kept pending: [network.md](network.md) |
| How much memory the machine is asked to have | stays what it is asked now, and the machine is told again |
| A disk's new size | stays, and the machine is told again |
| An event of the vmm's (a processor or a device to add or remove, the power button) the machine read since | not raised again |
| A processor running a machine of its own | refused: KVM holds that machine's state apart, and it is not in ours. One that has such a machine but is not running it is set back, and what KVM holds of it is not |
| Devices or memory plugged or unplugged since | refused |
| Fewer processors running than the machine may have | refused: one that is not there has no state to go back to |

An interrupt or a queue's kick from the time since may still arrive after the
resume. It finds nothing new, as a spurious one does.

## Trying it

    worker/vmm/try/step-back-here

boots a machine of one processor and 256 MiB on this host, on a vhost-user disk
and a vhost-net tap, and runs `worker/vmm/try/unbroken.c` in it: sums whose results
it knows, clocks that may not go back, 1 ms sleeps that must end, writes to the
disk read back past the page cache, and answers to the host by UDP. It needs KVM,
`/dev/vhost-net`, gcc and sudo. Two of its tests (`worker/vmm/tests/step_back.rs`) are of
this alone, one of a [disk set back with its machine](disk.md), and three of a
[net whose frames are kept pending](network.md):

- `a_machine_set_back_to_the_state_just_taken_again_and_again_works_on_unbroken`:
  held, its state taken, set back to that state and resumed, 10,000 times, a few
  milliseconds apart.
- `a_machine_set_back_with_its_memory_goes_on_from_then_and_its_clock_from_now`:
  its state is taken and the test copies its memory and its disk. It runs on for 20 ms or
  more and is told a number, which it answers it has. It is held, the test writes
  back the pages that differ, and it is set back, 300 times. Each time it must
  answer the number it was told before the state was taken, and a clock later than
  the last it answered.

On an AMD host that is itself a virtual machine (Linux 6.18), both passed.
Microseconds, median / 99th percentile / largest:

| | Same state, 10,000 times | Ran on since, 300 times |
|---|---|---|
| Quieting the devices | 218 / 1269 / 5582 | 427 / 6672 / 8212 |
| Processor and interrupt controllers | 45 / 141 / 960 | 60 / 99 / 124 |
| Devices | 143 / 531 / 2803 | 200 / 4935 / 6915 |
| The whole of `set_in_place` | 453 / 1718 / 5881 | 752 / 7689 / 9304 |

In the first the devices were already quiet from the save before it, so its
quieting is the cost of asking them.

The machine in these tests has no vsock driver. That a vsock set back tells its
machine of the reset is held by a test of the device alone
(`a_vsock_set_back_tells_its_machine_of_the_reset_and_connects_from_ports_not_used_yet`,
`worker/vmm/src/vm/virtio/vsock/mod.rs`). What a transport does when it is set back
is tested in `transport_tests.rs` beside it, and what a processor does, its TSC and
its timer among it, in `worker/vmm/src/vm/arch/x86_64/state.rs`.
