# Frame-path QoS: which threads a frame crosses, and what each should run at

A YouTube video in an Android guest dropped to 24 fps (frame gaps p50 36 ms, p90 51 ms) while the
Mac compiled (load about 15 on 16 cores). The hypothesis: threads on the frame path run at
`QOS_CLASS_DEFAULT` and tie with cargo and clippy, which run there too, while the vCPUs run at
`USER_INITIATED`. This note inventories the threads, proposes classes, and plans the measurement.
**Nothing here was measured on a Mac**: this session had no Mac, no device and no hypervisor.
Everything about macOS comes from reading Apple's sources (cited), and is marked **unverified**
where it says what a Mac will do.

Summary:

- The hypothesis is half right. Threads emu's code spawns got no class at all (display-server's
  clients, `post-ticker`, `display-frames`), and every thread gfxstream creates starts at
  `QOS_CLASS_DEFAULT`: libpthread's default attribute is `THREAD_QOS_LEGACY`, and a new thread
  doesn't inherit its creator's class. Default is priority 31, `USER_INITIATED` 37, `USER_INTERACTIVE`
  46. All of those are timeshare priorities that decay with CPU use, so against 15 busy compiler
  threads the difference is a few points and a different timer tier, not a guarantee.
- `QoS` also picks the **timer latency tier**. My reading of the source said a tier-0 *request*
  can't beat the class (2.2); #1621's Mac measurement says it does on `USER_INITIATED` vCPUs, so the
  reading is wrong or incomplete.
- Measured on a Mac (section 6, noisy host): under load the guest itself misses frames, and
  `USER_INTERACTIVE` vCPUs help but don't fix it.
- Only `USER_INTERACTIVE` and a real-time policy get a different treatment under contention.
  Real-time is for the one thread that hands each frame to the client, not the vCPUs.
- gfxstream's own threads can't be classed from outside through the QoS API. What can be done is
  classing the thread our callback runs on (done for the fence callback) and, if measurement says
  it matters, real-time policy by thread port, which is allowed on other threads.

## 1. The threads a frame crosses

A frame, with a Vulkan-only renderer (the case `PostTicker`'s probe exists for, `display.rs`): the guest app draws, the
guest composer (SurfaceFlinger, HWC) submits a composition to the GPU device, gfxstream composes and
posts it, emu notices the post, a client asks for it and gets the pixels, the desktop draws them.
"Class today" is what the code sets; **unverified** means no Mac confirmed what the kernel keeps
(the task's role can cap a class, see 2.1).

### emu (`apps/emu`, `crates/emu-vmm`)

| Thread | Spawned at | Class today | Waits on |
|---|---|---|---|
| `vcpuN` | `crates/emu-vmm/src/hv/hvf.rs:152`, class set at `:216` | `USER_INITIATED` | `hv_vcpu_run`: an idle vCPU sleeps in the kernel until the guest's timer deadline or an interrupt (#1619) |
| `gpu` (virtio-gpu worker) | `crates/emu-vmm/src/virtio/gpu.rs:323` | `USER_INITIATED` (`device_thread`, `lib.rs:47`) | `mpsc` channel: `Kick` from a vCPU's MMIO write, `Fence` from the renderer. Submits composition commands to gfxstream, writes the used ring, raises the interrupt |
| `gl-pipe-N`, `gl-pipe-wN` | `crates/emu-vmm/src/pipe/opengles.rs:81`, `:174` | `USER_INITIATED` | the render channel (`READ_WAIT`). The GL pipe path only, not the virtio-gpu frame path |
| `post-ticker` | `crates/emu-vmm/src/display.rs:722` | **default** before this change; now `USER_INTERACTIVE` | a condvar while idle; while fences come it sleeps `poll` (a few ms) between probes of the renderer's last-post handle. It is the first to know a post happened |
| `display-frames` | `apps/emu/src/display_server.rs:237` | **default**; now `USER_INTERACTIVE` | `FrameStore::wait_newer` (condvar), then the pacing sleep. Runs the readback (`read_last_posted_to`, the direct Vulkan readback), the downscale and ring write, and the frame notice on the socket |
| `display-client` | `display_server.rs:101` | **default**; now `USER_INITIATED` | blocking socket reads of the client's lines. Input only: it never builds or paces frames |
| `display-server` | `display_server.rs:93` | default | `accept`. Not on the frame path |
| `renderer-init` | `crates/emu-vmm/src/machine.rs:92` | default | parked after init. gfxstream's threads it creates start at default too |

### gfxstream (inside `libgfxstream_backend`; source read: `github.com/google/gfxstream`, `main`)

Every thread is made through `gfxstream::base::Thread` (`common/base/Thread_pthread.cpp:54-76`),
which calls `pthread_create` with an attribute that sets only a stack size and, when given, a name.
No QoS attribute, so each starts at the default class (`libpthread/src/pthread.c:109`,
`pthread.c:1547`). simee never sees these threads.

| Thread | Source | What it does | Our code that runs on it |
|---|---|---|---|
| `RenderThread` | `host/render_thread.cpp:374` | decodes one guest pipe connection's stream (GL) | none |
| "Gfxstream Post Worker" | `host/frame_buffer.cpp:1647`, started `:1821`, command at `:1745-1760` | composition and the post to the display; on completion it calls `SyncThread::get()->triggerGeneral` (`:1754`) | none directly |
| `SyncThread` worker | `host/sync_thread.cpp:389`, `doSyncThreadCmd:429` | waits on fences and runs completion callbacks | the fence callback (`on_fence`, `crates/emu-gfxstream/src/lib.rs:335`), which sends `Event::Fence` to the `gpu` thread (`gpu.rs:177`). **That the fence callback is called from this thread is read from the post-completion path, not traced to `write_fence`: unverified** |
| "Gfxstream Readback Worker" | `host/frame_buffer.cpp:1637`, started `:1866` | GL readback for the post callback | `on_post` (`lib.rs:1065`). Not started for a Vulkan-only renderer, which has no GL backend (`set_post_callback` refuses); emu reads the post back itself on `display-frames` |
| `VsyncThread` | `host/vsync_thread.cpp` (`sleepToUs` loop), created `frame_buffer.cpp:1613` | the renderer's own vsync timer | none known |
| main thread | `frame_buffer.cpp:120` | with GL on Apple, posts only on the main thread (`postOnlyOnMainThread`) | none (not our path with Vulkan) |

Where the guest's submit runs (our `gpu` thread calling `stream_renderer_submit_cmd`, or a
gfxstream thread it hands to) is **unverified**: `lib.rs:436` says the renderer is called from one
thread "as virtio-gpu's worker does", which fits the first.

### Desktop (`desktop/`)

| Thread | Spawned at | Class today | Waits on |
|---|---|---|---|
| `simee-android-frames` | `desktop/src/android.rs:112` | default; now `USER_INTERACTIVE` plus tier 0 | the frame ring or socket (`newest_frame_into`), then `Pixels::replace` |
| Rune's render thread and the main thread | Rune (a git dependency, not available to read here) | **unverified** | not read |

`desktop/` has no dependency on `emu-hvf` and may not hold `unsafe`; its thread now calls a safe
wrapper in `sim-android` (4.2). Its class before this change: default.

### Order of one frame

1. Guest app and composer on vCPUs (`USER_INITIATED`), submit via MMIO kick, woken `gpu` thread.
2. `gpu` thread to gfxstream; gfxstream's Post Worker (default) composes and posts.
3. Post Worker's completion to `SyncThread` (default); fence callback runs, `Event::Fence` to `gpu`,
   which completes the guest's fence and raises the interrupt (guest's vsync-paced composer goes on).
4. `post-ticker` notices the post (it polls the post's handle) and tells the store.
5. `display-frames` wakes, reads back, writes the ring, notifies the client.
6. `simee-android-frames` wakes, copies into `Pixels`; Rune renders.

Steps 2, 3 and 6 are default class. Step 4 and 5 were too.

## 2. What each mechanism does (sources)

Sources: `apple-oss-distributions/xnu` (`osfmk/kern/sched.h`, `thread_policy.c`, `task_policy.c`,
`sched_prim.c`, `sched_rt.c`, `osfmk/mach/thread_policy.h`) and `apple-oss-distributions/libpthread`
(`src/pthread.c`, `include/sys/qos.h`), `main` branches, read 2026-12-02. Apple ships these as the
source of the current macOS; the branch may differ from the macOS on a given Mac.

### 2.1 QoS class (`pthread_set_qos_class_self_np`)

`sys/qos.h`: `USER_INTERACTIVE` 0x21, `USER_INITIATED` 0x19, `DEFAULT` 0x15, `UTILITY` 0x11,
`BACKGROUND` 0x09; "Threads created by pthread_create() without an attribute specifying a QOS
class will default to QOS_CLASS_DEFAULT". `thread_policy.c`'s table, by class:

| Class | Base priority (`sched.h`) | Latency tier | Throughput tier |
|---|---|---|---|
| `USER_INTERACTIVE` | 46 (`BASEPRI_BACKGROUND`, "i.e. 46") | 0 | 0 |
| `USER_INITIATED` | 37 | 1 | 1 |
| default (`LEGACY`) | 31 | 1 | 1 |
| `UTILITY` | 20 | 3 | 2 |
| `BACKGROUND` | 4 | 3 | 5 |

Under contention: the scheduler picks by priority, so a thread at 46 preempts one at 31 on a core
when it wakes. These are timeshare priorities: a thread that burns CPU loses priority over time
(`runq_scan_thread`, `sched_prim.c`), so cargo's compiler threads drift below 31 while a thread that
sleeps and wakes keeps its base. Which is why a 6 or 15 point gap is a ranking among mostly-equal
threads, not a reservation. The tiers matter for timers (2.2) and, on Apple silicon, for core
choice (the throughput tier; how the AMP scheduler uses it I didn't read, **unverified**).

Two caps that can silently flatten a request (`task_policy.c:830-885`): a process whose role is
`TASK_UNSPECIFIED` gets `USER_INTERACTIVE` and `USER_INITIATED` "squashed to LEGACY"; a daemon's
`USER_INTERACTIVE` is squashed to `USER_INITIATED`; a `TASK_THROTTLE_APPLICATION` is held to
`UTILITY`. How a terminal-started `emu` is typed I can't tell from here, so whether
`set_qos(UserInitiated)` has ever run above the default is **unverified**. `host::qos()` reads the
*request* back (`pthread_get_qos_class_np`), so it can't tell. `ps -M -p <pid>` shows each thread's
scheduled priority, which can: 46/37/31 mean the class held, 31 everywhere means it was flattened.
The measurement plan reads it first.

`ui_is_urgent` (an extra scheduling boost for `USER_INTERACTIVE`) is set only for the
foreground, control and graphics-server roles (`task_policy.c:834-860`). A CLI emulator doesn't
have one, so `USER_INTERACTIVE` here is "46 and timer tier 0", not an urgent class.

A class can't be set on another thread from user space: `thread_policy_set(THREAD_QOS_POLICY)`
returns `KERN_INVALID_ARGUMENT` unless the boot arg `-qos-policy-allow` is set
(`thread_policy.c:280-287`).

**A legacy policy and a class exclude each other, in either order.** `thread_policy.c:311-318`:
"Threads without static_param set reset their QoS when other policies are applied", so
`thread_policy_set` with the latency tier, a time-constraint or a precedence policy removes the QoS
class set before it. And a thread without a class can't take one: `bsdthread_set_self`
(`bsd/pthread/pthread_workqueue.c`) answers `EPERM` to a non-workqueue thread that fails
`thread_has_qos_policy` ("Threads opted out of QoS can't change QoS"), and libpthread writes the
class into the thread's TSD slot, which `pthread_get_qos_class_np` reads, only when that call
succeeds (`libpthread/src/qos.c`, `_pthread_set_properties_self`). Hosted macOS CI showed both:
class then tier read `None` (#1626 at `ef677bd9`), and tier then class read `None` too (#1626 as
merged, failing `lint-test` on main). **The vCPUs, `post-ticker` and `display-frames` ran
unclassed until the fix**: `host::set_frame_thread` now sets only `USER_INTERACTIVE`, whose own
latency tier is 0 (`thread_policy.c`'s `qos_latency_qos` table), so it has the class and tier 0
with no tier policy, and a test pins that a tier and a class exclude each other. Three
consequences: a Mac run with a tier policy on a thread compared no class at all, whatever class it
set; `EMU_FRAME_RT`'s real-time policy drops the class too (the thread is real-time without one);
and what section 6's runs had under the label "UserInteractive" was unclassed threads with tier 0,
so the class's own effect is **unmeasured**.

### 2.2 Latency tier (timer coalescing)

`THREAD_LATENCY_QOS_POLICY` (flavor 7, `thread_policy.h`) and the table above set how late a timer
(a `sleep`, a condvar timeout, the vCPU's idle sleep) may fire to coalesce with others. #1621
measured tier 1 firing 0 to 4.2 ms late and tier 0 within 1 ms for 16.7 ms waits.

The effective tier is, from `thread_policy.c:1801-1812`:

```c
latency_qos = requested.thrp_latency_qos;            // THREAD_LATENCY_QOS_POLICY
latency_qos = MAX(latency_qos, task_effective.tep_latency_qos);
latency_qos = MAX(latency_qos, qos_latency_qos[next.thep_qos]);   // the class's tier
```

and tier 0 is the *smallest* number (`LATENCY_QOS_TIER_0 = (0xFF<<16)|1`, tier 1 is 2). So the tier
is the coarsest of the request, the task's and the class's. By this reading a tier-0 request on a
thread whose class has tier 1 (`USER_INITIATED`, default) yields tier 1: **a request can only make
timers coarser than the class, never finer**; tier 0 comes from `USER_INTERACTIVE`, or from a
thread with no class (table entry 0). #1619 (PR 1621) measured latency tier 0 on the vCPU
threads making the guest's vsync wakeups land within 1 ms (tier 1: 0 to 4.2 ms late), which looked
like a request beating a `USER_INITIATED` class. It wasn't: the tier policy had removed those
threads' class (2.1's last paragraph), so they had none, table entry 0, and the measurement agrees
with this reading. A `USER_INTERACTIVE` thread has tier 0 from its class alone.

Task-level tiers (`task_policy_set(TASK_BASE_LATENCY_QOS_POLICY)`, `task_policy.c:432`) feed the
same `MAX`, so they can't make anything finer either. Not an option for gfxstream's threads.

### 2.3 Real-time (`THREAD_TIME_CONSTRAINT_POLICY`)

`thread_policy.h`: `period` (0: aperiodic), `computation` ("The thread may be preempted after the
computation time has elapsed. If (computation < constraint/2) it will be forced to constraint/2"),
`constraint` ("maximum amount of real time that may elapse from the start of a separate processing
arrival to the end of computation", must be >= computation), `preemptible` (ignored). All in mach
absolute-time units (125/3 ns on Apple silicon).

`thread_policy.c:408-420` refuses a request whose `constraint < computation` or whose computation
is outside `[min_rt_quantum, max_rt_quantum]`, which `sched_rt.c:95-112` sets to **50 us and 50 ms**;
it raises a computation under half the constraint to half (capped at the maximum). Applies to the
calling thread or any thread whose port you hold (no `allow_qos_policy_set` check on this flavor,
only on `THREAD_QOS_POLICY`, and on the `_WITH_PRIORITY` flavor's priority, `:280-298`).

Under contention: a real-time thread runs at priority 97 or above (`BASEPRI_RTQUEUES`,
`sched.h:143`), above every timeshare thread and every QoS class, picked earliest deadline first
(`deadline = wake time + constraint`, `thread_unblock`). It preempts a running timeshare thread
at once. Three things bound it:

- Its quantum is `min(computation, max_unsafe_rt_computation)` (`thread_quantum_init`,
  `sched_prim.c:3935`); `max_unsafe_rt_quanta` is 100 quanta.
- A real-time thread that runs for that long without blocking trips the scheduler's fail-safe and is
  demoted: while `saved_mode` is real-time and `TH_SFLAG_FAILSAFE` is set its priority becomes
  `DEPRESSPRI` (0, `thread_policy.c:1153-1157`), and the kernel logs "triggered fail-safe by
  spinning" (`sched_prim.c:6854-6870`). The trigger condition and how long the demotion lasts I
  read only as far as the report path: **unverified**.
- A thread that joined a work interval with a workload ID that isn't allowed to be real-time gets
  `KERN_INVALID_POLICY` (`thread_policy.c:300-306`). Nothing in emu joins one.

A real-time thread also counts as a reservation for the scheduler's placement of every other
real-time thread (audio, window server), which is why the budget is small and few.

### 2.4 Mechanisms for threads we don't create

| Mechanism | Reaches gfxstream's threads? | Verdict |
|---|---|---|
| `set_qos` from our callback (`host::set_qos_once`) | Only a thread that calls us: the fence callback's | Done (4.1). Costs a thread-local read per call |
| `thread_policy_set(THREAD_QOS_POLICY)` by port | No: refused without `-qos-policy-allow` (2.1) | Not available |
| Task role / `TASK_BASE_QOS_POLICY` | Tiers only coarsen (2.2); roles come from how the process was launched (2.1) | Not an option |
| Inheritance from the creating thread | No: default attribute is LEGACY (`pthread.c:109`) | Not available |
| `THREAD_TIME_CONSTRAINT_POLICY` by port (`task_threads`) | Yes, on any thread of the process | Possible, but picking the Post Worker out of unnamed threads needs a rule (creation order, CPU time) |
| `pthread_override_qos_class_start_np(thread, class, 0)` | Yes, with `pthread_from_mach_thread_np` | A temporary boost meant for priority inversion; semantics I didn't read: **unverified**, not proposed |
| Interposing `pthread_create` (a `__DATA,__interpose` entry in emu) to start threads with a class attribute | Yes, all of them | Reaches every thread, including ones we don't want raised, and adds an `unsafe` hook to `emu-hvf`. Whether dyld applies it to a `dlopen`ed library's calls: **unverified**. Only if measurement shows gfxstream's own threads are the bottleneck |

## 3. Proposal

| Thread | Class | Why |
|---|---|---|
| `display-frames` | `USER_INTERACTIVE`; real-time behind `EMU_FRAME_RT` (experiment) | The last hop in emu: wakes once per frame, readback and copy a few ms (not measured), blocks until the next. The one thread that must finish inside the frame |
| `post-ticker` | `USER_INTERACTIVE` | Tiny work, but its wakeups decide when a post is noticed, and tier 0 timers keep its poll on time (#1619). Not real-time: it wakes every few ms, and polling at that rate as a real-time thread would reserve a core for a probe |
| fence callback's thread (gfxstream `SyncThread`) | `USER_INTERACTIVE`, set on its first callback | A late fence is a late guest frame. Reached only through the callback |
| `vcpuN` | `USER_INTERACTIVE` plus tier 0 (done; section 6 measured it helping, on a noisy host) | Guest timers and so the guest's vsync fire on this thread's wakeups (#1619). Never real-time: a vCPU runs guest code for as long as the guest wants, which trips the fail-safe and would reserve a core per vCPU |
| `gpu`, `gl-pipe-*`, `display-client` | `USER_INITIATED` | Wait on the guest or a client; short work |
| gfxstream Post Worker, `RenderThread`, `VsyncThread` | stays default | Can't be classed from outside (2.4). Candidate: real-time by port if the plan shows it is the late hop |
| `simee-android-frames` | `USER_INTERACTIVE` plus tier 0 (done, through `sim_android::display::prioritize_frame_thread`) | Waits for a frame and copies it. Effect on the desktop **unverified** |

Real-time bounds for `display-frames` (and the Post Worker if it comes to that), for a 60 Hz
stream: **period 16.667 ms, computation 3 ms, constraint 6 ms**. Reasons:

- The computation covers readback, downscale and ring write, which the plan measures
  (`EMU_FRAME_STATS=1`); a 3 ms budget is a guess to check against it. At least 50 us and at most
  50 ms; the kernel raises it to constraint/2 anyway, so 3 ms with a 6 ms constraint is the
  smallest consistent pair.
- A constraint of 6 ms keeps the frame's last hop within a third of the frame interval.
- The period is a hint for the scheduler's placement; the thread isn't strictly periodic (it follows
  the guest's post rate, 24 to 60 fps), which the aperiodic form (`period` 0) would say.
- Total reservation: 3 of every 16.7 ms is about 18% of one core. One thread. Two real-time
  threads is the stated limit.
- How to avoid being demoted and starving others: block every frame (it does: a condvar wait, then a
  pacing sleep), never spin, keep the computation near what the work needs, and fall back to timeshare
  on failure (`set_realtime` returns the kernel's error and the thread goes on as `USER_INTERACTIVE`).
  If the readback ever waits on the GPU by spinning in the driver instead of blocking, the fail-safe
  is where it shows (`sample` and the system log, "triggered fail-safe").

## 4. What this change does

Only helpers in `crates/emu-hvf/src/host.rs` (the one place the thread calls' `unsafe` lives, each
with a `// SAFETY:` comment) and their call sites.

### 4.1 Helpers

- `set_qos` now also records the class it set on the thread, so `set_qos_once` can tell a thread we
  classed from a foreign one.
- `set_qos_once(qos) -> bool`: sets the class on the first call on a thread, then costs a
  thread-local read. For callbacks a native library makes on its own threads. A thread `set_qos`
  already classed is left alone, so a callback the renderer makes on our `gpu` thread doesn't
  raise it.
- `Realtime::new(period, computation, constraint)`: checks what the kernel checks (computation in
  `[50 us, 50 ms]`, constraint >= computation) plus that the constraint fits the period.
  `computation_ns()` is the value the kernel keeps. `set_realtime(Realtime) -> Result<bool, _>`
  and `realtime() -> Option<Realtime>` apply and read back, in mach absolute time through
  `mach_timebase_info`. `Ok(false)` and `None` off macOS.

### 4.2 Call sites

Plan A, decided by the owner: `USER_INTERACTIVE` and latency tier 0 on the frame threads and the vCPUs.

- `host::set_frame_thread()` (`USER_INTERACTIVE`, whose latency tier is 0; no `set_timer_latency_tier0`, which would unclass the thread) on `display-frames`
  (`display_server.rs`); real-time on top only with `EMU_FRAME_RT=1`.
- `post-ticker`: `set_frame_thread` in the spawn closure (#1621).
- vCPUs: `USER_INTERACTIVE` (was `USER_INITIATED`), and so tier 0 (#1619), `hv/hvf.rs`.
- The desktop's `simee-android-frames` (`desktop/src/android.rs`): `desktop/` has no `emu-hvf`
  dependency and may not hold `unsafe`, so it calls the safe wrapper
  `sim_android::display::prioritize_frame_thread()`, which calls `set_frame_thread`. `sim-android`
  gained a direct `emu-hvf` dependency (it already reached it through `emu-avd`); `Cargo.lock` and
  `desktop/Cargo.lock` each gain that one edge. No new `unsafe`.
- `display-client`: `USER_INITIATED`.
- `fence_handler()` (`gpu.rs:177`): `set_qos_once(USER_INTERACTIVE)`.
- Not done, on purpose: the all-threads precedence boost (section 6, point 3: no clear gain, and it
  can exceed `USER_INTERACTIVE`).

### 4.3 Not done

- Rune's render thread (Rune's source wasn't readable here).
- Real-time for gfxstream's Post Worker, and `pthread_create` interposition.
- Everything in these call sites is **unverified on a Mac** beyond section 6's vCPU numbers: the
  class held (`ps -M`), the tier did anything on a `USER_INTERACTIVE` thread, the desktop thread
  improved, and the vCPU change has not been re-measured with the code as merged.

### 4.4 Linux tests

`cargo test -p simee-emu-hvf --lib host::`:

- `set_once_applies_once_per_thread_and_never_over_set_qos`: the once-per-thread rule on a foreign
  thread, and that a thread `set_qos` classed keeps its class. Off macOS the OS call is a no-op, so
  the test runs the rule through an injected applier and, on a Mac, reads the class back with
  `qos()`.
- `realtime_checks_what_the_kernel_checks`, `realtime_converts_to_absolute_time_and_back`: the
  bounds, the half-constraint rule, nanoseconds to mach time and back at 125/3 and 1/1, overflow.
- `realtime_applies_and_reads_back`: on Linux `Ok(false)` and `None`; on a Mac the policy reads back
  within one timebase unit. **That branch is the part only a Mac runs.**
- `cargo test -p simee-android --example frame_gaps`: the probe's percentile and skipped-frame
  arithmetic.

Checked from Linux: clippy for this host and `aarch64-apple-darwin` (`-D warnings`), so the macOS
`unsafe` compiles and links its types against `libc`. It has not run.

## 5. Measurement plan (a Mac, Apple silicon)

Question: do the changes keep a guest at its frame rate while the host compiles? What changes
between runs is the build and the load; the AVD, the clip, the machine and the day are the same.

**Builds.** `A` = `origin/main` (`git worktree add ../simee-base origin/main`, built with its own
`CARGO_TARGET_DIR=/tmp/qos-a`, never the lane's target dir). `B` = this branch. `C` = `B` with
`EMU_FRAME_RT=1`. `cargo build --release -p simee-emu` each, and run it the way `AGENTS.md` does
(`cargo run`, which signs emu with the hypervisor entitlement through `scripts/sign-run.sh`).

**Step 0: what the kernel kept, and the timer matrix** (5 minutes, before any frame work).
For `A` and `B`, boot the AVD and read each thread's scheduled priority:

```bash
ps -M -p "$pid"            # PRI per thread: 46 / 37 / 31 mean the class held; all 31 means it was capped
sample "$pid" 5            # thread names with the time each spends running
```

Expected on `B`: `display-frames`, `post-ticker` at 46 (when the class holds), vCPUs and `gpu`
at 37, the gfxstream threads at 31. Then the timer matrix: a throwaway program (not in the tree)
that, for each of default, `USER_INITIATED`, `USER_INTERACTIVE`, with and without
`THREAD_LATENCY_QOS_POLICY` tier 0, sleeps 16.7 ms 600 times and prints mean and max lateness. It
answers 2.2: whether the tier-0 request does anything on `USER_INITIATED`. Run it unloaded and
under load.

**Load.** A compile that keeps the 16 cores busy for the run, in its own target dir so it
doesn't touch the lane's:

```bash
T=/tmp/qos-load
( while :; do cargo clean --target-dir "$T" -q; cargo build --workspace --target-dir "$T" -j "$(sysctl -n hw.ncpu)"; done ) &
load_pid=$!      # stop with: kill "$load_pid" (the loop's own PID; then its running cargo)
```

Check it holds: `sysctl -n vm.loadavg` at the start and end of each round (at least 14 on 16 cores
both times; a run where it dipped is thrown away and redone).

**One round** (the same AVD, API level and `-no-snapshot` boot for every run; boot, wait a minute
after `sys.boot_completed`, use `emu`'s PID from the start, stop it with `kill -INT <pid>`):

1. Push a fixed 60 fps clip once, to avoid the network: `adb -s emulator-5554 push clip.mp4
   /sdcard/Movies/` and play it in a loop (`adb shell am start -a android.intent.action.VIEW -d
   file:///sdcard/Movies/clip.mp4 -t video/mp4`). It has to be one the guest decodes at 60 fps
   unloaded; check that first.
2. Frame probe, 30 s, over the playing clip:
   `cargo run --release -p simee-android --example frame_gaps -- <avd> 30 1080`
   prints `frames fps p50 p90 p99 max skipped` of the gaps at `display.sock`, the number the
   hypothesis was stated in.
3. Jank: `scripts/android-jank.sh emulator-5554 <emu pid>`: gfxinfo's janky percentage and
   p50/p90/p99 frame times in the guest and the emulator's CPU.
4. `EMU_FRAME_STATS=1` on emu's stderr for the per-frame readback and send time, which gives the
   real-time computation to compare against 3 ms.

**Design.** Each of A, B, C, each with load off and load on = 6 cells, 3 rounds, order
interleaved per round (A, B, C, then A, B, C...) so thermal drift and background activity spread
across cells. Report the median of the three per cell, with the three values.

**Reading it.** Under load, A should reproduce the report (fps near 24, p50 near 36 ms). B is the
class change. C is B plus real-time on `display-frames`. What decides:

- B or C within 10% of its own unloaded fps, p90 within 1.5 times unloaded p90, `skipped` near 0:
  the hypothesis holds and the cheapest change that does it ships.
- Unchanged from A: the cost isn't in emu's threads. `sample "$pid" 5` under load shows which
  thread waits (runnable, not running); candidates are the gfxstream Post Worker and the desktop
  side, neither of which these changes touch. Then: real-time for the Post Worker by port, or
  `pthread_create` interposition (2.4).
- Better with B on a loaded host but unloaded fps worse: the extra priority costs the vCPUs. Look at
  `emu -verbose`'s per-vCPU exit counts and the guest's `gfxinfo` p99.

**What it can't say.** `frame_gaps` times frames at `display.sock`, so the desktop's own draw
(`simee-android-frames`, Rune's render thread) isn't in it; a desktop-side counter is a follow-up
(a visible 24 fps on screen with a clean probe would point there). And these runs aren't publishable:
`scripts/bench/quiet.sh` refuses a host with load, which is the point of this test. Results go in
this note, labeled as a loaded host, with `--no-quiet-gate` where a bench script is used, and not in
`docs/benchmarks.md` (`docs/research/bench-protocol.md`). The unloaded cells could pass the quiet gate
and enter it if a row for this is wanted.

## 6. Measurements (a Mac, 2026-12-02)

Apple silicon Mac, 16 CPUs, **noisy host: other lanes put the load at 17 to 77, so these are not
publishable** and not in `docs/benchmarks.md`. 16 busy loops at default QoS were added as load. An
API 36 phone, 1080x2424; 3 app-drawer swipes per run, frames probed on `display.sock`, and the
guest's `SurfaceFlinger --timestats`. Runs listed in order; one value per run.

| Variant | SF missedFrames | appUnattributedJankyFrames | host frame gap, mean (ms) |
|---|---|---|---|
| Baseline: vCPUs `USER_INITIATED` | 20 / 13 / 13 / 16 | 35 / 16 / 23 / 23 | 23.2 / 24.0 / 22.7 / 27.4 |
| vCPUs and emu workers `USER_INTERACTIVE` | 8 / 8 | 20 / 16 | 20.3 / 20.2 |
| `USER_INTERACTIVE` plus `THREAD_PRECEDENCE_POLICY` importance 10 on every task thread, every 2 s | 7 / 16 | 9 / 25 | 21.4 / 21.6 |

What they say:

1. **The guest misses frames under load, not just the host path.** SurfaceFlinger's own missed
   frames and the apps' unattributed jank are already high at baseline, so a faster path from the
   post to the client can't recover them: the vCPUs (and what feeds them) are late. This moves the
   weight of the proposal (section 3) to the vCPU and worker classes.
2. **`USER_INTERACTIVE` vCPUs and workers help** (missed 20/13/13/16 to 8/8; mean gap about 23-27 ms
   to 20 ms) **but don't fix it.** The vCPU row of section 3 should read `USER_INTERACTIVE`, with
   latency tier 0 (#1621: guest vsync wakeups within 1 ms of the deadline, against 0 to 4.2 ms at
   tier 1). Two runs per variant is not the plan's three rounds; the spread (7/16 below) is as
   large as the difference between variants.
3. **Precedence on every task thread gave no clear gain over 2** on this host (missed 7/16, app jank
   9/25, gap 21.4/21.6 ms). It is how to reach gfxstream's threads at all:
   `pthread_set_qos_class_np` on another thread returns `EPERM` and
   `thread_policy_set(THREAD_QOS_POLICY)` returns `KERN_INVALID_ARGUMENT` (as 2.1 says from the
   source), but `task_threads` plus `thread_policy_set(THREAD_PRECEDENCE_POLICY)` works on other
   threads. (An alternative to 2.4's by-port real-time, and one that reaches the unnamed Post
   Worker without picking it out.)
4. **Bound precedence.** A default-QoS thread given importance 31 from another thread showed
   priority 57 in `ps -M`, against 47 for a `USER_INTERACTIVE` thread (`ps -M` shows 47 where
   section 2.1's source table says 46): importance adds to the class's base, so a large value puts a
   thread above `USER_INTERACTIVE`. Any use caps the importance well below that and applies it to
   named or measured threads, not all of them.
5. The experiment code (`emu_hvf::host::raise_all_threads`, an `EMU_EXP_PREC` loop in
   `machine::run`) is on a local branch only and not in this PR.

Not settled: the second and third variants have two runs each on a host whose load swung from 17 to
77, so "no clear gain" in 3 is an absence of evidence. The plan in section 5 (quiet-as-possible
host, A/B/C interleaved, three rounds, `frame_gaps` for the probe) is still how to decide; add the
guest's `SurfaceFlinger --timestats` and the vCPU class as a fourth variable to it.

## Sources

- xnu: `osfmk/kern/sched.h` (priorities), `osfmk/kern/thread_policy.c` (QoS table at 85-123, the
  time-constraint checks at 391-451, `allow_qos_policy_set` at 280-298, effective latency at 1801-1812),
  `osfmk/kern/task_policy.c` (role ceilings, 830-885), `osfmk/kern/sched_rt.c:95-112` (50 us, 50 ms),
  `osfmk/kern/sched_prim.c` (quantum `3935`, fail-safe report `6821-6870`),
  `osfmk/mach/thread_policy.h`, `osfmk/mach/task_policy.h`.
  <https://github.com/apple-oss-distributions/xnu>
- libpthread: `include/sys/qos.h`, `src/pthread.c:109, 1547`.
  <https://github.com/apple-oss-distributions/libpthread>
- gfxstream: `common/base/Thread_pthread.cpp`, `host/frame_buffer.cpp`, `host/sync_thread.cpp`,
  `host/render_thread.cpp`, `host/vsync_thread.cpp`. <https://github.com/google/gfxstream>
- In this repository: `docs/research/metal-present.md` (the Vulkan readback is emu's frame
  readback), `docs/research/idle-vsync.md`, #1619 and #1621 (timer leeway).
