# Tear models

[Tear](https://github.com/anomalyco/tear) drives real code through seeded sequences of actions,
checks named invariants at each quiet point, shrinks a failure to its shortest sequence and prints
a `tpbt1_` token that replays it. The models here are a host binary (`tear-host`), served to
`tear test` over Tear's channel. They call simee's own crates; nothing is mocked.

| Test | Code under test | Invariants | Found |
|---|---|---|---|
| `instance-lock` | `emu_avd::Unlocking`, `try_lock_settled`, emu's boot take | `refused-only-while-held`, `exclusive` | #3260 (fixed by #3302) |
| `state-lock` | `sim_android::StateLock` | `one-holder` | #3261 (fixed by #3301) |
| `redir` | `emu_vmm::net::redirect::Redirects` with a running `Nat` | `add-free-port`, `del-listed`, `no-nat-only-if-none` | #3333, #3421 fixed |
| `sdk-channel` | `sim_api::sdk_host::SdkHost` over sockets; `sim_core::sdk_channel::conn` and `ring` | `stored-once`, `batch-whole`, `cursor-monotonic`, `dropped-counts-evicted`, `ring-capped`, `window-of-4`, `urgent-first`, `max-requests`, `late-res-dropped`, `token-binds-bundle` | none yet |
| `clock-gate` | `emu_vmm::clock::Gate`: four workers looping `pass` and a guest section; `hold`, `release`, `stop`, `out` and a rejoin with a fresh `Seen` | `held-means-out`, `offset-once`, `stop-frees` | none yet |
| `audio-tee` | `sim_core::audio_tee`: a `Writer` and a `Reader` over one `MemFile`, the writer's pushes scheduled between the reader's positional reads and the reader's between the writer's writes | `never-torn`, `accounting`, `discontinuity-after-loss` | none yet |
| `signpost` | `sim_api::frames::signposts`: `frame_stats`, `join`, `stop_all`, the idle watchdog | `join-fed` | #3412 (fixed) |
| `android-park` | `sim_api`'s Android park, unpark and automatic unpark (fake emulator and adb) | `balloon-restored`, `clock-restored` | the balloon leak of a park that loses the race (fixed with this model, #3363); #3685 (open, masked) |
| `lease` | `sim_api`'s `device_lease` on the shared `Store`: two clients, ttl, an owner that disappears | `one-holder`, `non-holder-changes-nothing` | none yet |
| `transcode` | `sim_api`'s transcode queue: two processes' workers, the host lock, a shutdown | `drained-once`, `no-job-under-owner`, `shutdown-prompt` | #3413 (open, masked) |

## Running

Install the CLI once (it builds from source; Tear needs a Rust with edition 2024, such as the repository's pinned toolchain):

```bash
git clone https://github.com/anomalyco/tear /tmp/tear && cargo install --locked --path /tmp/tear/crates/tear-cli
```

Then, from the repository root:

```bash
tear test tear/Cargo.toml --runs 200                      # every model; known bugs are masked
tear test tear/Cargo.toml --test redir --masks run        # fail on a known bug instead
tear test tear/Cargo.toml --test instance-lock --plant-bug  # the planted bug: must fail
tear test tear/Cargo.toml --test <id> --replay tpbt1_...  # one failure, exactly (add --twice)
```

`signpost` and `transcode` reach private code through `simee-api`'s `tear` feature (a seam only the models turn on): the signpost stream's idle limit and watchdog tick, and the transcode queue with its job replaced by a counting function. `transcode` waits real seconds (a shutdown's 5 s) when it hits its known bug.

`android-park` and `lease` reach `sim-api` through `tear_seams` (the `tear` feature): the park functions at a records directory of the model's own, the guest's skew reading, and `table_action` on a table the model holds. `android-park` needs `simee-android`'s `testing` feature (the fake emulator and adb) and runs its two-park round without threads (the first park's settle check runs the second), but its unpark-and-park round is two real threads, so a token for #3685 reproduces it most of the time, not every time. `lease`'s round is two clients' threads on one table; the order they took its lock in is the order the model checks. Their `--plant-bug`s (`lost-park-keeps-balloon`, `release-skips-holder`) are the model's own copy of the pre-fix or missing behavior, since the code under test is fixed or never had the bug; each fails and replays.

`clock-gate` runs real threads: its `--plant-bug` (a rejoin with a reused `Seen`) fails within 100 runs, but a replay of its token reproduces the failure about a third of the time (the gate loses track of the worker only until its guest section ends).

`audio-tee` runs no threads: its interleavings are in the actions (a `MemFile` that counts calls and runs the other end after the one an action names), so a replay of its token is exact. Its `--plant-bug` (a reader without the second seq check) fails and replays every time.

Exit codes: 0 pass, 1 a failure, 2 inconclusive, 3 a build or usage error.

## Writing a model

Follow Tear's skill (`tear skill`): one target, two to four actions, one or two named invariants,
`max_steps` around 10. Keep state only for what the code can't show (`observe` is the code's own
view). Prove each model fails: plant a bug in the code under test, see the shrunk failure and its
token, replay it, revert. A real bug the model finds gets an issue with the trace, then a
`Failure::known_bug(name).with_issue("#N")` so runs keep exploring past it; the fix removes the mask.

Races between real OS threads aren't scheduled by Tear: a replay of one reproduces it only
sometimes, and `--twice` may diverge. Say so in the issue, with the rate measured.
