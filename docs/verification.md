# Verification: concurrency models

Schedule-exploring tests for the places threads (or processes) meet, where a bug needs one
interleaving in thousands (#2285, part of #2280). Each is registered here with how to run it and
what it covers.

| Model | Tool | Covers | Run |
| --- | --- | --- | --- |
| `crates/sim-seqlock/tests/ring.rs` | loom 0.7, exhaustive (no preemption bound) | The frame ring slot's seqlock: a read the reader accepts holds one whole frame. Uses `simee_seqlock`'s own steps, which the display server (`apps/emu`'s `Ring::publish`) and the client (`sim-android`'s `Ring::read_into`) call. | `RUSTFLAGS="--cfg loom" cargo test -p simee-seqlock --release` |

## Frame ring

The model has one slot and one writer publishing frames 1 and 2 while the reader asks for each.
The data bytes are relaxed atomic words, since loom can't model a racy memcpy. About 6 s on the CI
class of Linux host (a cold build adds about 45 s; use a separate `--target-dir`, because
`--cfg loom` rebuilds every dependency).

Checked by mutation: removing the writer's `fence(SeqCst)` in `begin_write`, or the reader's two
`fence(Acquire)` calls, makes the test fail with "accepted a torn or rewritten frame". A change
to either side's ordering must keep the model passing; a change to the protocol changes
`crates/sim-seqlock`, so the model follows.

A failing schedule prints loom's trace. Loom is deterministic: the same code explores the same
schedules, so a failure replays by re-running the command, with no device. To save the failing
schedule, set `LOOM_CHECKPOINT_FILE=<file>` and `LOOM_CHECKPOINT_INTERVAL=1`; `LOOM_LOG=trace`
prints each step.

## Not yet covered

The issue (#2285) names more paths. None has a model yet; each needs a sync shim (std in
production, shuttle under a cfg) in the crate that owns it:

- vCPU start, stop and cancel, including a vCPU blocked in the hypervisor (#2275's leaked timer
  thread when `start_vcpus` failed).
- Machine timer threads.
- WHPX partition setup (#2256's parallel partitions that failed to map).
- Vhost ring restore at 4 vCPUs (#2266).
- A CI step: the loom command above needs a path-gated step in a Linux job of `ci.yml`
  (changes to `crates/sim-seqlock`, `apps/emu/src/display_server.rs` or
  `crates/sim-android/src/display.rs`). Workflows are not edited in this change.
