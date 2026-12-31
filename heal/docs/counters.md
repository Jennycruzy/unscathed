# What is counted

`Healing` (`worker/vmm/proto/virtax/vmm/vmm.proto`) answers these. Those of the host module are
of this machine's memory since healing was last turned on, but for `retired_frames`, which
is of every memory of the host. Those of the vmm are of the same
time.

| Counter | Of | What it counts |
|---|---|---|
| `step` | module | the step the machine writes in |
| `safe_step` | module | the last safe one |
| `steps_made`, `steps_safe` | module | steps frozen, and made safe |
| `hits_found` | module | lost pages found in this memory |
| `rebuilt` | module | pages made again from their group |
| `parity_made` | module | parity pages made again |
| `stepped_back` | module | times the memory went back to its safe step |
| `stopped` | module | times healing stopped for good |
| `silent` | module | pages found changed though the kernel marked none |
| `not_ours` | module | lost frames the kernel told of that are not this memory's |
| `before_on` | module | lost pages found before healing was on |
| `patrolled` | module | safe pages read after a step to see that they are whole |
| `retired_frames` | module | lost frames kept out of use |
| `parity_pages`, `heal_layers` | module | parity pages held now, and layers of steps |
| `last_bad_frame`, `last_bad_index` | module | the last lost frame, and the page of the memory it was |
| `walk_us_last` | module | how long the last look for lost pages took |
| `fold_us_max`, `folds_given_up` | module | the longest merge of safe steps, and those put off |
| `pause_us_last`, `pause_us_max` | vmm | how long a cut held the processor: from asking it to park to letting it run |
| `safe_us_last` | vmm | how long the last step took to be made safe |
| `back_us_last`, `back_us_max` | vmm | how long the machine was held to go back: from asking its processor to park to letting it run |
| `pending_write_bytes` | storage server | bytes of writes pending as the last step was cut |
| `pending_frames` | vmm | frames pending now |
| `frames_not_sent` | vmm | frames a tap refused, or that were not whole |
| `ring_waits` | vmm, storage server | times a ring was left alone since as much was pending as may be |
| `interval_ms` | vmm | how long a step is |

Times are in microseconds.
