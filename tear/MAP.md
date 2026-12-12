# tear: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Tear model tests, one binary serving every model to `tear test tear/Cargo.toml`:

- `flock.rs` (`instance-lock`: an AVD's `instance.lock` across erase, clone, bundle import and golden, through the real `emu_avd::Unlocking` and `try_lock_settled`, with a forked child between take and let-go; emu's boot is refused only while a holder holds it; `--plant-bug` lets go by close, the code before #3260)
- `redir.rs` (`redir`: the console's `redir` table against a real `Nat` whose thread runs; an add of a port the table doesn't list succeeds; a del then an immediate add succeeds; a guest reset drops the `Nat` and attaches a new one, and an add racing it is not refused as `NO_NAT`: #3421, masked; `--plant-bug` leaves the new `Nat` unattached)
- `sdk_channel.rs` (`sdk-channel`: the SDK channel's host end: `sim_api::sdk_host::SdkHost` over Unix sockets with two fake SDKs (tokens, batches and acks, a re-send, a disconnect mid-batch and a reconnect, a ring that overflows, requests that time out, answer late or exceed `max_requests`), and `sim_core::sdk_channel::conn` driven directly with its stores held back (the 4-batch window, urgent first, idempotent acks, `busy`, a late `res` dropped); `--plant-bug` stores a re-sent batch again)
- `signpost.rs` (`signpost`: iOS's signpost stream `sim_api::frames::signposts` fed by a fake `log stream`; stats, join, drop, feed, exit, stop-all and the watchdog's tick, with a join landing in the watchdog's window; a joiner is fed until it drops or the log ends (the race there was #3412, fixed); `--plant-bug` stops the stream without looking at joiners)
- `state_lock.rs` (`state-lock`: `sim_android::StateLock` from three workers, two takes racing on real threads; never two holders; found #3261 against the lock-file design #3301 replaced)
- `transcode.rs` (`transcode`: the recording transcode queue through `sim_api`'s `tear` seam; two processes' workers over one directory, live owners, a stalled job, a late take with another process taking the host lock, a shutdown; every take drained once, none under a live owner, shutdown prompt; the retake that ignores the stop flag is #3413, masked; `--plant-bug` leaves the late take)
