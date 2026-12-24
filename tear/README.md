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
| `audio-ring` | `emu_vmm::audio::Ring`, the emulator's lock-free SPSC frame ring: producer and consumer steps run from one thread in the action's order, with a pop inside a push (`Ring::push_split`) | `conservation`, `never-torn` | none yet |
| `virtio-pci` | `emu_vmm::virtio::pci::VirtioPci`, the x86 board's virtio transport, between a fake device and a driver that negotiates, assigns vectors, masks, rewrites and resets in any order, against a reference | `delivery`, `pending`, `intx`, `doorbell` | a vector left pending across a reset; INTA held up with MSI-X on |
| `x86-timers` | `emu_vmm::x86::machine::Timers`, the x86 board's timer thread, over the real PIT, RTC and HPET and a clock moved by hand, against a twin of the devices polled every 50 µs | `delivery`, `late`, `early`, `spin`, `stopped` | the RTC judged ticks and seconds already past by the rate or alarm the guest had just written, so a tick that was due was lost |
| `x86-ioapic` | `emu_vmm::x86::ioapic::Ioapic` between device lines and a local APIC that answers like KVM's: messages land late and merge, an EOI comes back only for a vector that was announced, while the guest masks, moves vectors and changes trigger modes as Linux does | `served`, `stuck`, `edge`, `once`, `masked`, `quiet` | none yet |
| `kvm-slots` | `emu_kvm::slots::Slots`, the table of KVM memory slots, against a fake kernel that fails calls when told, as blobs are mapped and unmapped in any order | `kernel`, `table`, `peak` | none; reading it for the model showed a slot freed though its delete failed (fixed) |
| `signpost` | `sim_api::frames::signposts`: `frame_stats`, `join`, `stop_all`, the idle watchdog | `join-fed` | #3412 (fixed) |
| `transcode` | `sim_api`'s transcode queue: two processes' workers, the host lock, a shutdown | `drained-once`, `no-job-under-owner`, `shutdown-prompt` | #3413 (fixed by #3457) |
| `hub` | `sim_encode::hub::Hub`: viewers joining, leaving and falling behind on one shared encoder, its loop driven one unit at a time through a `Runner` | `key-first`, `in-order`, `loss-counted`, `last-out-closes`, `loop-never-waits` | none yet |
| `journal` | `sim_core::journal::Journal`, carried out as `sim-api`'s `revert_one` and `settle_where` do, against a fake device: setters, outside writes, lease hand-overs, settles, reverts, failing writes and reads | `restore`, `never-overwrite-foreign`, `first-prior-wins`, `backoff`, `prune-keeps-open` | #3746 (open, masked) |
| `device-queue` | `sim_api::device_queue`'s `take`, `ready` and `leave` (the steps `enter` is built from): four callers entering, being admitted, leaving and timing out; not the `Condvar` wake-up | `fifo`, `one-in`, `no-stall` | none |
| `farm`, `farm-ceiling` | `sim_host::farm`: `Farm`, `Ticket`, `hold_for_queue`, `apply_ceiling`, three handles over one directory, holders that die | `fifo`, `dead-swept`, `seq-unique`, `ceiling` | none yet |
| `loss` | `sim_core::broker::loss::observe`: sweeps over an emulator, a USB phone and an iOS simulator; failed listings, transitional states, reservations, new incarnations, leaving the candidates, a clock | `confirmed-only-after-threshold`, `confirmed-at-threshold`, `presence-resets`, `source-failure-is-not-a-miss`, `withheld-while-reserved`, `once` | none yet |
| `restart-budget` | `sim_core::broker::restart_budget`: `RestartBudget` (begin, check, refund, clear) over two targets and `AdmissionRetry`, on a clock the model keeps, against a reference list of attempt times | `expires-at-window`, `begin-refused-when-full`, `first-refusal-sets-deadline` | none yet |
| `pool-plan` | `sim_core::broker::pool::plan` in a loop against a fake fleet: verdicts, waiting sessions, `max` lowered under the held devices, settles, assignments, quarantines, crashes, members gone from discovery | `boots-only-when-admitted`, `never-over-max`, `warm-up-exact`, `unpark-under-any-verdict`, `only-idle-touched` | none yet |
| `adb-wire` | `emu_proto::adb_wire`'s `Decoder`, `Handshake` and `Stream` as `sim-android`'s native transport composes them, against a fake adbd; bytes split anywhere, streams one after another on a connection | `split-invariant`, `auth-order`, `data-in-order`, `ack-each`, `flow-control` | none yet |
| `aap-frames` | `sim_aap::frame`: `split`, `FrameReader` and `Assembler`; messages of three channels interleaved frame by frame on one byte stream, bytes split anywhere, first frames with a wrong total | `per-channel-round-trip`, `bad-total-refused` | none yet |
| `bt-h4` | `emu_vmm::bt::h4::Parser`: packets of the five H4 types and junk bytes between them, bytes split anywhere, the port closed mid-packet | `round-trip`, `clear-resets`, `skipped-counted` | none yet |
| `vhal` | `emu_proto::vhal`'s `Deframer` and `Tracker`: commands, replies, async changes, strays and undecodable frames in both framings, bytes split anywhere, abandoned commands, a new connection | `frames-whole`, `fifo-by-type`, `abandoned-dropped`, `latest-value`, `bad-counted` | none yet |
| `hpack` | `emu_proto::grpc::hpack` and `sim_netshape::hpack`, block after block, against a reference RFC 7541 dynamic table | `same-fields`, `no-panic` | none yet |
| `android-park` | `sim_api`'s Android park, unpark and automatic unpark (fake emulator and adb) | `balloon-restored`, `clock-restored` | the balloon leak of a park that loses the race (fixed with this model, #3363); #3685 (fixed, found by this model) |
| `lease` | `sim_api`'s `device_lease` on the shared `Store`: two clients, ttl, an owner that disappears | `one-holder`, `non-holder-changes-nothing` | none yet |
| `lease-conns` | `sim_core::device_lease::Leases` itself, against a reference table: `acquire` (rebinding a connection), `renew`, `release`, `force`, `observe` to `MAX_OBSERVERS`, `drop_conn` and `drop_where`, `check`, a clock | `one-holder`, `expired-refuses-nobody`, `dropped-conn-gone`, `observers-capped` | none yet |
| `mcp-tasks` | `sim_mcp::tasks::Tasks`: create, poll, cancel, finish, expire and result, with each task's work held at a gate the model opens | `terminal-once`, `cancel-or-complete`, `expired-gone`, `at-most-8` | none yet |
| `guest-time` | `emu_proto::guest_time::GuestTime`: `freeze`, `resume`, `set_rate`, `advance`, `rebase`, `release` and `host_reaching` across rates 0.001 to 1000 and host steps around the 10 ms quantum | `monotonic`, `frozen-is-flat`, `inverse`, `release-never-back` | `host_reaching` one quantum late at a slow rate, on a whole number of guest quanta (fixed with the model) |
| `recording-ring` | `sim_recording::recording::ring::Ring`: pushes, track lines, clock advances, resizes and snapshots under a byte budget | `budget`, `window`, `ordered`, `evicted-monotonic` | none yet |
| `recording-feed` | `sim_recording::recording::feed::FeedQueue` against a reference deque: pushes past the cap, pops, lost sends, abandon | `conservation`, `oldest-first` | none yet |
| `avcc-stream` | `sim_recording::avcc_stream`'s `Framer` and `Reader`: keyframes, deltas, losses, and the bytes handed over in pieces | `no-delta-after-loss`, `round-trip` | none yet |
| `ws` | `sim_netshape::ws::Session`: frames both ways built field by field (masks, fragments, ping and pong between them, 16- and 64-bit lengths), permessage-deflate with or without context takeover, bytes split anywhere, junk | `round-trip`, `no-panic`, `invalid-once` | none yet |
| `breakpoint` | `sim_netshape::breakpoint::Registry`: holds opened, released (edited or not), polled and closed; a due hold stands for a passed deadline (the registry reads the real clock; its `Condvar` wait isn't driven, anomalyco/tear#76) | `ends-once`, `no-late-release` | a release after the deadline, before the relay polled, was accepted (fixed in this model's PR) |
| `perf-store` | `sim_core::perf::Store`'s raw segments: writes, flushes, hour rolls, clock ticks, prunes, reopens and crashes with a torn tail, on an injected clock | `no-garbage`, `durable`, `prune-bounds` | none yet |
| `log-ring` | `sim_core::log_stream::Ring`: stamped and continuation lines past a byte budget, windows of the last 5 s to 10 min | `budget`, `no-gap-no-repeat`, `evicted-counted` | none yet |
| `ext4-image` | `emu_ext4`'s `format`, `Editor` (adds, `writes`, reopen after an apply) and `Reader` over a 16 MiB image in a temp file; `emu_sparse::compact` over the same file; `e2fsck -fn` after each apply when installed | `round-trip`, `refused-stages-nothing`, `untouched-until-apply`, `compact-keeps-bytes`, `fsck` | none yet |
| `sparse` | `emu_sparse`'s `punch_hole`, `zero_runs`, `compact` (and its dry run) and `allocated_bytes` over a 1 MiB temp file; writes of data and zeros inside blocks, punches | `content-unchanged`, `never-grows`, `dry-is-dry` | none yet |
| `bundle-roundtrip` | `sim_bundle`'s `export`, `Manifest::export_against`, `Reader::open_with_deltas` and `extract_with_bases` over a few files and a disk image that shrinks, vanishes and returns; full and incremental exports, directory and `.tar` | `round-trip`, `corrupt-refused`, `delta-needs-base` | none yet |
| `image-caches` | `sim_core::thumbnail::Cache` (byte-budgeted LRU) against a reference LRU; `sim_core::shot::ShotCache` over a fake surface that redraws, ticks its seed, swaps and rotates | `budget`, `accounting`, `lru`, `fresh-only` | none yet |

## Running and writing models

[docs/tear.md](../docs/tear.md): installing the CLI, running through `scripts/tear.sh` (which
rebuilds first, so a change in a path dependency is never tested on a stale binary), writing a
model, Tear's limits, and the nightly CI job.

`signpost`, `transcode` and `device-queue` reach private code through `simee-api`'s `tear` feature (a seam only the models turn on): the signpost stream's idle limit and watchdog tick, and the transcode queue with its job replaced by a counting function. `transcode` waits real seconds (a shutdown's 5 s) when it hits its known bug.

`android-park` and `lease` reach `sim-api` through `tear_seams` (the `tear` feature): the park functions at a records directory of the model's own, the guest's skew reading, and `table_action` on a table the model holds. `android-park` needs `simee-android`'s `testing` feature (the fake emulator and adb) and runs its two-park round without threads (the first park's settle check runs the second), but its unpark-and-park round is two real threads, so a token for a race there (#3685 was one) reproduces it most of the time, not every time. `lease`'s round is two clients' threads on one table; the order they took its lock in is the order the model checks. Their `--plant-bug`s (`lost-park-keeps-balloon`, `release-skips-holder`) are the model's own copy of the pre-fix or missing behavior, since the code under test is fixed or never had the bug; each fails and replays.

`mcp-tasks` runs `Tasks`' own threads, one per call, but holds each call at a gate the model opens, so its order is in the actions and a replay is exact. Its planted bug goes through `simee-mcp`'s `tear` feature (`tasks::plant`).
`farm` reaches a crash (a lock dropped, its text left) and the planted sweep by age through `simee-host`'s `tear` feature, and runs no threads. `audio-ring` reaches the ring's two stores through `emu-vmm`'s `tear` feature (`Ring::push_split`), `virtio-pci` plants its bug there (`VirtioPci::forget_pending`), and `x86-timers` reads the thread's wake flag there (`Timers::take_wake`).

`clock-gate` runs real threads: its `--plant-bug` (a rejoin with a reused `Seen`) fails within 100 runs and a replay of its token reproduces the failure every time: a worker the gate lost track of stays in its guest section until the next release or stop, so the hold that miscounts it always finds it there (`cargo test --manifest-path tear/Cargo.toml clock_gate` replays the trace 50 times for each worker). Its other races aren't scheduled by Tear, but its checks don't depend on their timing.

`aap-frames`, `adb-wire`, `audio-ring`, `audio-tee`, `avcc-stream`, `bt-h4`, `breakpoint`, `bundle-roundtrip`, `device-queue`, `ext4-image`, `guest-time`, `hpack`, `hub`, `image-caches`, `journal`, `kvm-slots`, `lease-conns`, `log-ring`, `loss`, `perf-store`, `pool-plan`, `recording-feed`, `recording-ring`, `restart-budget`, `sparse`, `vhal`, `virtio-pci`, `ws`, `x86-ioapic` and `x86-timers` run no threads: their interleavings are in the actions, so a replay of a token is exact.
`hub`'s encode loop runs on the hub's own thread, but each action finishes its unit before the next, so it runs no model threads.

`bundle-roundtrip` writes megabytes per step into a temp directory, so the dev profile builds `simee-bundle`, `blake3`, `lz4_flex` and the model optimized (tear/Cargo.toml); 2000 runs take about 8 minutes.

The planted bug of `restart-budget` is the model's copy of the budget with `<=` in the window test (the real code is correct); `pool-plan`'s hands `plan` a snapshot without the quarantined members, as a runner that forgot they hold a device would.

The planted bugs of `recording-ring`, `recording-feed` and `avcc-stream` are modeled in the host (the real code is correct, so the model does what the buggy code would: skip `Ring::resize`, drop the newest line on a full queue, put the framer back to its state before the loss).

`ws` takes about 0.4 s a run (Tear's cost per step grows with the number of choices a model offers): `--runs 2000` is about fifteen minutes. `breakpoint` drives a hold's end through `poll`, never `wait`: the `Condvar` side is for Tear to schedule once it records thread order (anomalyco/tear#76).
