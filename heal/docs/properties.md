# Properties and the tests that hold them

Each row is something Unscathed promises, and the test that fails if it stops being true.

| Property | Test | In |
|---|---|---|
| A page of a safe step that is lost comes back with its very bytes | `a_thousand_lost_pages_are_each_made_again_with_their_very_bytes` | [module](../../worker/kernel/tests/memory/heal/losses.rs) |
| The machine does not notice | `a_hit_on_a_safe_page_is_not_noticed_by_the_guest` | [real machines](../../worker/vmm/tests/heal.rs) |
| A page lost before it is safe takes the machine back, and it runs on | `guest_time_never_goes_back_across_a_thousand_step_backs` | [real machines](../../worker/vmm/tests/heal.rs) |
| All processors of a machine go back together, with what one had told another | `a_machine_of_four_processors_goes_back_whole_and_its_time_never_does` | [real machines](../../worker/vmm/tests/heal.rs) |
| After going back, every byte of memory is the safe step's | `after_a_step_back_every_byte_is_the_safe_steps` | [module](../../worker/kernel/tests/memory/heal/back.rs) |
| What a step did is seen outside only once the step is safe | `what_a_step_did_is_seen_outside_only_once_the_step_is_safe` | [real machines](../../worker/vmm/tests/heal.rs) |
| A write made in a step that was lost never reaches the disk | `a_hit_on_a_page_being_written_steps_the_machine_back_and_it_runs_on` | [real machines](../../worker/vmm/tests/heal.rs) |
| No frame of a step that was lost reaches the host, and every frame of a step sent does, in order | `no_frame_of_a_step_abandoned_reaches_the_host_and_every_frame_of_one_sent_does_in_order` | [real machines](../../worker/vmm/tests/step_back.rs) |
| A page lost while its step is being made safe never gets into parity | `a_page_lost_while_its_step_is_made_safe_never_reaches_parity` | [module](../../worker/kernel/tests/memory/heal/steps.rs) |
| Memory that changed with nothing to tell of it is found by its checksum and rebuilt | `a_safe_page_changed_without_a_mark_is_found_by_the_patrol_and_rebuilt` | [module](../../worker/kernel/tests/memory/heal/losses.rs) |
| A rebuilt page whose checksum is wrong is never put in place | `a_page_made_again_that_is_not_what_its_sum_is_of_is_never_put_in_place` | [module](../../worker/kernel/tests/memory/heal/losses.rs) |
| A machine check the processor takes while it runs the machine is survived | `machine_check_after_machine_check_the_machine_runs_on` | [real machines](../../worker/vmm/tests/heal.rs) |
| Healing is what survives it: without, the monitor ends | `machine_check_with_healing_off_ends_the_machine` | [real machines](../../worker/vmm/tests/heal.rs) |
| An eighth of the memory lost at one instant is rebuilt | `an_eighth_of_the_memory_lost_at_once_is_made_again` | [real machines](../../worker/vmm/tests/heal.rs) |
| A database under load loses an eighth of its memory again and again, and no transfer it answered | `a_database_under_load_loses_an_eighth_of_its_memory_and_no_transfer` | [real machines](../../worker/vmm/tests/heal.rs) |
| In every order of events nothing of a step that was lost is seen outside | `in_every_order_of_events_nothing_of_a_step_that_was_lost_is_seen_outside` | [monitor](../../worker/vmm/src/vm/heal_orders_tests.rs) |
| What a machine was sent since its safe step is given to it again, in order | `what_came_since_the_safe_step_is_given_again_in_its_order_and_nothing_else` | [monitor](../../worker/vmm/src/vm/virtio/net_again_tests.rs) |
| No processor runs on over memory of two different steps | `an_eighth_of_the_memory_lost_at_once_is_made_again` | [machines](../../worker/vmm/tests/heal.rs) |
| A machine wanted healed is captured, paused, hibernated and given disks, and heals again after | `a_healed_machine_is_captured_and_heals_again` and those beside it | [worker](../../worker/bin/src/work/tests/healed.rs) |
| What cannot be rebuilt stops the machine, with the reason | `a_page_and_its_parity_lost_at_once_stop_the_machine_with_the_reason` | [real machines](../../worker/vmm/tests/heal.rs) |
| A lost frame is never given out again | `a_bad_frame_is_never_given_out_again` | [module](../../worker/kernel/tests/memory/heal/losses.rs) |
| A step is safe in every region of a memory or in none | `a_step_of_two_regions_is_safe_in_both_or_in_neither` | [module](../../worker/kernel/tests/memory/heal/steps.rs) |
| Running out of memory at any point of a step changes nothing | `a_step_that_runs_out_of_memory_at_any_point_changes_nothing` | [module](../../worker/kernel/tests/memory/heal/steps.rs) |
| A step that cannot go on never lets the machine run on, nor its output out | `a_step_that_cannot_go_on_never_lets_the_machine_run_on_nor_its_output_out` | [monitor](../../worker/vmm/src/vm/heal_tests.rs) |
| A pending write whose checksum is wrong is never written, nor any of its step | `a_pending_write_whose_sum_is_wrong_is_never_written_nor_any_of_its_step` | [storage](../../worker/storage/src/vhost/pending_tests.rs) |
| A storage server killed in a commit says what is gone | `a_server_killed_in_a_commit_leaves_the_first_of_its_writes_and_says_they_are_gone` | [storage](../../worker/storage/tests/server/pending.rs) |
| A machine set back in place 10,000 times under load works on | `a_machine_set_back_to_the_state_just_taken_again_and_again_works_on_unbroken` | [real machines](../../worker/vmm/tests/step_back.rs) |
| A monitor killed while healing leaves a region the worker can use | `the_vmm_killed_while_healing_leaves_a_region_the_worker_can_use` | [real machines](../../worker/vmm/tests/heal.rs) |
| A bus error that is not of the healed memory still ends the monitor, as before | `a_bus_error_that_is_not_ours_still_ends_the_vmm` | [real machines](../../worker/vmm/tests/heal.rs) |
| A disk whose writes are not kept has every request passed straight through | `a_disk_whose_writes_are_not_kept_has_every_request_passed_through` | [storage](../../worker/storage/src/vhost/pending_tests.rs) |

The module's tests also make every allocation of a step, of a step back and of turning healing on fail in turn, and hold each of them at the points where a second caller could slip in (`hold_heal_*`, [healing.md](healing.md#trying-it)).
