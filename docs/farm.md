# Running a device farm

How to start many devices on one Mac, get them quiet fast, and keep them cheap while they idle.
Measured with `scripts/farm-bench-ios.sh` (iOS) on a 16-core (12 P + 4 E) Apple-silicon MacBook
with 128 GB, iOS 27.2 runtime, iPhone 17 devices, while CI jobs shared the host (1-minute load
averages of 10-500 during the runs: treat single numbers as ±30 %).

## iOS simulators

### Quick start

```bash
# The golden: a device that has done its first boot (data migration, indexing) and is shut down.
# Built once (20 s to a few minutes), then reused; rebuilt when the runtime's build changes.
G=$(simee golden ensure "iPhone 17" com.apple.CoreSimulator.SimRuntime.iOS-27-2)

# Per farm: eight clones of it (APFS: ~15 MB of disk each), booted four at a time, each waited for
# until quiet, optionally with the slim profile (per device: a clone doesn't inherit it; written
# before the boot, so the clone never starts those daemons).
simee boot-many --clone-from "$G" --count 8 -j 4 --profile slim
```

`boot-many` waits for each device to settle by default (`--no-settle` doesn't); `--settle` is
still accepted. It exits non-zero only when a device failed to boot: one that booted but didn't
settle in time is printed as `settled=false` (with a `booted, not settled after N s` note on
stderr) and counted in `unsettled=`. `boot --settle` likewise exits 0 for a device that booted
but didn't settle, and prints the note.

Name runtimes by identifier (`com.apple.CoreSimulator.SimRuntime.iOS-27-2`): a host with an
Xcode beta can have two runtimes called "iOS 27.2".

### What "settled" means

`boot` returns when the service reports the device booted (terminal boot status) and its display
has a surface. That is 2-20 s after the call, while the device is still at 300-2400 % of a core:
a first boot migrates data and indexes for one to two minutes, every boot starts 190-300 daemons,
and poster, widget and Siri extensions keep starting for minutes after.

`boot --settle` (and `boot_many {settle}`, and `settle` for a device already booted) also waits
until the device's whole process tree (its `launchd_sim` and every descendant) uses under 10 % of
one core in the foreground over 10 s with SpringBoard running (`settle_cpu_pct`,
`settle_window_s`, `settle_foreground` change the rule; foreground below).
CPU is each process's accumulated CPU time, so it is exact over the window and a process
that exits doesn't make the tree look quieter. The threshold comes from the measurements: an idle
device runs at 1-6 % (no client attached), so 10 % separates "storm over" from "idle" with room
for one busy daemon; 5 % (the research brief's guess) never fired on some idle devices.

The wait reads the tree through libproc (`sim_coresim::procs`) once a second: the host's process
table (pid, parent, name), then the CPU time of the device's own processes. It used to spawn a
host-wide `ps -Ao pid=,ppid=,time=,args=` instead, 6.5-8.4 % of a core during a `boot_many` on a
host with ~2000 processes. Measured on this host with ~1200 processes and no device booted
(`cargo test -p simee-coresim --release poll_cost -- --ignored --nocapture --test-threads=1`, median
of 3): the `ps` listing cost 38.2 ms of CPU per poll; the table costs 0.24 ms, and reading CPU
costs 1.1 µs per process, so a poll of a 100-300 process device costs about 0.35-0.6 ms. Each wait
reads the table itself, so 8 waits at once cost about 4 ms a second, where one shared `ps` listing
cost 38 ms.

Each process's CPU is split by QoS: the `background_cpu_pct` of a result is what ran at the
maintenance or background QoS (launchd jobs of `ProcessType` Background, darwinbg tasks:
priority 4, on the efficiency cores), `foreground_cpu_pct` the rest, `cpu_pct` all of it. Once a
device is past its first-boot storm most of what it still runs is background work on the 4 E-cores
while the P-cores idle. So the rule judges the tree on its foreground CPU only (the default
since 2026-11-26): a device with only background work left counts as settled, and the next
device's boot storm runs on the P-cores beside it. `settle_foreground: false` (`foreground:
false` for `settle`, `--settle-cpu all` on the CLI) judges all of it, as before. The QoS split
itself was checked on the host (`taskpolicy -b yes` lands 99.9 % in background CPU, plain `yes`
0 %: `procs::tests::background_cpu_is_attributed_to_background_qos`). Measured on fresh clones of
a booted-once template, `boot-many --profile slim`, 3 interleaved runs of each (2026-11-26, this
host with other work: 1-minute load 25-550, so read the ranges):

| N, K | judged on | each device settled | all settled | CPU-s per device to settle |
| --- | --- | --- | --- | --- |
| 1, 1 | all CPU | 46.8 s (46.4-79.5) | | 131 (128-138) |
| 1, 1 | foreground | 33.3 s (28.3-44.2) | | 123 (117-128) |
| 4, 4 | all CPU | 107 s (87-134) | 109 s (90-134) | 132 (128-135) |
| 4, 4 | foreground | 41 s (34-71) | 43 s (35-71) | 76 (74-114) |

At N = 4 the devices judged on all CPU wait out each other's background work on the 4 E-cores
(28-35 background CPU-s each); judged on foreground they settle before most of it starts, at
92-120 processes instead of 121-124. CPU-s to settle is lower partly because the wait ends
sooner: the background work still runs after it.

The settle wait has its own budget, `settle_timeout_s` (`--settle-timeout`), counted from the end
of the boot, separate from `timeout_s` (the boot call). Its default is 600 s, and in `boot_many`
150 s per device in flight above K = 4 (K = 8: 1200 s): settle times measured 250-537 s per device
under load, and K storms at once make each one longer. A wait that runs out is not a failed boot:
the result says `settled: false` with `settle_error` (the CPU over the last window and the busiest
process), `busiest` (up to five processes, their share of a core over that window), `waited_s`,
`procs`, `cpu_pct`, `background_cpu_pct` and `foreground_cpu_pct`, and the device stays booted.
The standalone `settle` method still fails when it runs out of time (waiting is all it does), with
the same 600 s default.

Settled is not forever. Deferred work starts two to four minutes after boot (process count
190 → 240 on a clone, with 100-700 % bursts), so a device that settled at 60 s can be busy again
at 200 s. For a farm that is fine: settle says when the boot storm is over and the device can take
work; the later bursts are background work the device does anyway.

### Settle times

| Boot | N | `boot` returned (all) | settled (all, from outside) | simee `--settle` |
| --- | --- | --- | --- | --- |
| first boot, fresh device | 1 | 19 s | 97-107 s | — |
| first boot, fresh device | 2 | 30 s | 68-80 s | — |
| first boot, fresh device | 4 | 47 s | 421-460 s | — |
| first boot, fresh device | 8 | 373 s | 448-508 s | — |
| clone of a booted-once template | 1 | 1.5-20 s | 50-84 s | 50-79 s |
| clones, `boot-many -j 4` | 8 | 125 s | 65-245 s | 45-79 s each, all 124 s |
| clones, `boot-many -j 4`, quieter host | 8 | — | — | 44-85 s each, all 128 s |
| clones, second boot of the same devices | 4 | 16-25 s each | 251-263 s | 250-263 s (round 1: 152-291 s) |

Later boots were not measurably faster than a clone's first boot here (the host was at load 60+
during that run); what removes most of the work is the clone of a booted-once template.

"From outside" is the benchmark's own judge (same rule, sampled once a second from a separate
process); under load its samples are seconds apart, so it lags simee's own wait.

### Booting many at once: `boot_many` and K

`boot_many` boots a list with at most K boots (and settle waits) in flight; each worker thread has
its own service connection, so nothing in simee serializes the boots (the service's `boot` call
itself returns in ~1-20 s). K sweep, 8 clones, time until all settled:

| K | all settled (outside) | simee's own `all_s` |
| --- | --- | --- |
| 2 | 537 s | 537 s |
| 4 | 245 s | 124 s |
| 8 | 528 s | 297 s |

K = 8 starts eight storms at once and every device takes longer than four would in sequence; K = 2
leaves the host idle. The default is a quarter of the logical CPUs, at least 2 (4 here). The answer's
`concurrency` is how many booted at once at most, and `concurrency_why` says where that number comes
from: the call's own `concurrency`, the default, or what allowed no more (`farm_ceiling`'s
`android_boots` and `ios_boots`, or with `admission: "wait"` the host's verdict).

A slot is held through the profile and the settle wait, not just the boot call: what K bounds is
the number of boot storms in flight, which is what the sweep measured. Without the settle wait a
slot would be freed when the service's `boot` returns (1-20 s), long before the storm is over, so
K would bound only those calls and the storms of all N devices would overlap. That is why
`boot_many` settles by default (`settle: false`, `--no-settle`, opts out for a caller that only
wants the service's "booted"); `boot` still settles only when asked, since a single boot has no
slot to hold.

The shaper (`shaped`) is resolved once per `boot_many` call, on the caller's thread, before any
worker starts: K workers building it at once would race on the same cache files.

### Clones: no first boot per device

`clone` (CoreSimulator's `-[SimDeviceSet cloneDevice:name:error:]`, what `simctl clone` does)
copies a shut-down device: its data, settings and apps, as APFS clones. 4 s per clone; `du` says
2.2 GB per device but the volume's used space grows ~10-30 MB per clone. A clone of a template
that has done its first boot skips the data migration and indexing storm. Where the 4 s goes
(`sample` of CoreSimulatorService during one clone, 2026-12-08, #2733): 97 % of the clone's
queue time is `-[SimDevice _onBootstrapQueue_eraseContentsAndSettingsUsingInitialDataPath:...]`
copying the golden's data with Foundation's `copyItem(atPath:toPath:)`, a walk of ~20,000 files
that clones each one (`clonefileat`) and copies its directory's metadata (`mkdir`, `open`,
`fchmod`, `fchown`, `fsetattrlist`, xattrs) one at a time, on one serial queue per device. Each
clone has its own queue, so the service runs clones side by side (4 at once: ~4.7 s each).

The copy is verbatim, and a booted-once template's data records its own UDID in absolute paths:
the LaunchServices store (`var/db/lsd/*.csstore`) maps Safari's and every system app's data
container into the template's directory, and 40 to 100 other files (FrontBoard's application
state, Spotlight's stores, MobileAsset's lockers, preferences) and 5 to 12 symlinks
(`Library/Logs`, Photos, MobileAsset locks) carry it, more the longer the template ran (two
templates on iOS 27.2). An unrelocated clone booted on iOS 27.2 wrote
into its *template's* directory: a page opened in the clone's Safari landed in the template's
WebKit cache and nowhere in the clone, and 190 of the template's files changed (#3278). So simee
relocates each clone after copying it (`clone`, and `boot_many {clone_from}`'s clones): the
template's UDID becomes the clone's in place, in every file (ASCII and UTF-16) and symlink target
outside `var/db/diagnostics`, with each SQLite write-ahead log checkpointed first (WAL frames are
checksummed). Both are UDIDs, so no byte moves, and only the changed bytes are written, so the
clone still shares every other block with its template. A rewritten key can change its place in a
SQLite index's order (the two UDIDs sort differently against other IDs), so each rewritten
database is checked with `PRAGMA integrity_check` and reindexed when that fails. A read-only file
(or a link's read-only directory) is made writable for the rewrite and its mode put back, and a
link target is rewritten as bytes. Mixed-case and UTF-16BE spellings and the UDID in file names
are left as they are. A clone that can't be relocated is deleted, and the error names the file,
the step and the OS error. Defaults written with `defaults write` were never affected: cfprefsd resolves the
device's own `Library/Preferences`. What relocation adds to a clone's time is under "Not yet
measured".

How often relocation fails (2026-12-13, #3278): 50 clones, none failed. Each template was booted
to settled with one Safari page, shut down and cloned 5 times; three were then used more (photos
added, Safari pages, Settings and Photos opened) and cloned 5 more times. Afterwards no file or
symlink in any clone held the template's UDID outside `var/db/diagnostics`, every SQLite database
that can be opened outside the device passed `integrity_check`, none needed a reindex or failed a checkpoint, and the first clone of each
booted and still held none afterwards.

| runtime | device types | clones | failed |
|---|---|---|---|
| iOS 18.6 | iPhone 16, iPad (A16) | 15 | 0 |
| iOS 26.5 | iPhone 17, iPad (A16) | 15 | 0 |
| iOS 27.1 | iPhone Duo (its only device type) | 5 | 0 |
| iOS 27.2 | iPhone 17, iPad (A16) | 15 | 0 |

One cause stays possible: Apple's databases with their own full-text tokenizers (AddressBook's
`ab_cf_tokenizer`, Photos' `_CoreDataTokenizer`, `LEONLTokenizer`, `PSITokenizer`,
`unicode61wrapper`) can't be opened by `integrity_check` outside the device ("unknown
tokenizer"), so a template whose contacts or photo library recorded its UDID would fail every
clone. None of them held it in these templates.

### Goldens

`golden_ensure {device_type, runtime}` (`simee golden ensure`) keeps that template for you: the
golden of a device type on a runtime in the device set, recorded in
`<state dir>/ios-goldens.json` with the runtime's identifier and build, the Xcode that built it,
the date and its UDID. While the runtime's build is unchanged it returns the recorded golden at
once; otherwise (none yet, its device deleted, a runtime update) it creates one, boots it once
until it settles, shuts it down and records it, deleting a stale one first. A boot that doesn't
settle deletes the device and fails, naming the busiest process: a golden is only useful once its
first boot finished. Raise `settle_timeout_s` on a busy host, or `settle_cpu_pct` where that load is
the device's steady state. One build runs at a time on a host.

`on_unsettled: "keep"` (`--on-unsettled keep`) keeps a golden that booted but didn't settle in time,
so its first boot isn't paid for again (#6023). It is shut down and recorded with `settled: false`
and its last load (`unsettled`), `boot_many {clone_from}` clones it with a `warning`, and the next
`golden_ensure` boots that device again until it settles (`settled_again`). If it still doesn't, it
stays, with the new load, and the call fails unless it keeps unsettled goldens too. `rebuild` starts
over with a new device.

A `golden_ensure` canceled while it settles, or whose client has gone, stops at the next settle
sample (#6042): the device it was building is shut down and deleted, the build lock is free, and the
error starts with `canceled` and has the timings so far. `boot`, `boot_many` and `session_open` shut
down the devices they started in the same way, never one another call booted or another owner has
leased since. A `rebuild` with `on_unsettled: "keep"` never puts an unsettled golden in a settled one's
place: the new one is deleted and the call fails.

`golden_ensure {profile: "slim"}` (`simee golden ensure --profile slim`) is the golden's recipe
(#2736): its one boot runs with that launchd profile, so it stores only what a slim first boot
leaves. Its clones inherit that data, not the profile's disables (those are kept on the host by
UDID), so boot them with `profile` too; `session_open` boots a session's clone with the golden's
profile by itself, and its receipt names a profile that was on
the simulator before (#6186). A golden built with another profile than the one asked for
(none when `profile` is absent) is rebuilt. The cost is cosmetic: the wallpaper is black and the
home-screen widgets are blank, because the poster and widget services never stored their state
(keeping PosterBoard on costs 253-410 MB a device, [The `slim` profile](#the-slim-profile)).
A smoke run on iOS 27.2 (iPhone 17, 2026-12-09, host not quiet, 3 clones of each golden booted
with `profile: "slim"`, medians): the golden's data was 0.50 GB against 1.79 GB (MobileAsset
0.10 GB against 1.17 GB) and it built in 43 s against 96 s; each clone settled in 19.9 s against
29.4 s, with 78 CPU-s to settle against 92, 91 processes against 101, a footprint of 702 MB
against 814 MB 30 s after settling, and `clone_s` 1.9 s against 3.0 s. A booted clone's data was
0.50 GB against 1.92 GB in logical size; APFS clones share the golden's blocks, so that is not new
disk per clone. These are not rows for docs/benchmarks.md until a quiet-host run exists.

`boot_many {clone_from, count}` (`simee boot-many --clone-from G --count N`) makes N clones of
the golden, named `<golden> clone <n>`, and boots them as `boot_many` boots any devices (`cloned`
lists each clone and its `clone_s`); a boot that fails as a whole deletes the clones again. Each
boot slot makes its clone just before it boots it (#2733), so clone N+1 overlaps the boot of
clone N and the first device waits for one clone, not N: the simulator service runs clones in
parallel (four at once cost about 1.4x one). The golden's naming lock is held until every clone
of the call has been made, so a second `clone_from` call on the same golden waits until then. A
golden is never booted: `boot_many` refuses one named in `devices`, `devices` labels it (`golden`),
`tooling_inventory` lists it as `ios_golden` (in use while it is booted or being cloned), and
`tooling_cleanup` never offers it or its caches. `simee golden list` shows the recorded goldens
and whether each can still be cloned. Delete a golden's device to drop it; the next
`golden_ensure` builds a new one.

### The `slim` profile

`boot --profile slim` (or `simee profile <device> slim` on a booted one) disables (in the
device's own launchd database) and stops 93 daemons no AutoMobile tool and no simee method needs: PosterBoard and the
16-17 poster extensions it keeps alive (233-345 MB together, below), widgets (chronod), Siri and
suggestions, photo and media analysis, Health, Home, fitness, the Store, iCloud sync, Mail, News,
Weather, Wallet, Game Center, Screen Time, watch and Find My companions, experiments and ML hosts,
App Intents (linkd), account sync, Focus status, Memoji, Apple Intelligence's model catalog, Spotlight's
indexers, accessibility asset downloads (with the speech units they start), Apple Media Services accounts,
Now Playing and media remote control (mediaremoted), alarms and timers (mobiletimerd), Biome's
activity streams (biomed), Apple Intelligence's maintenance tasks (intelligencetasksd,
[below](#what-a-slim-clone-still-spent-its-boot-on)), Ask to Buy (askpermissiond), iCloud notices (ind) and
iCloud Keychain (cdpd; the device's own keychain stays), the Apple Account's own services (appleaccountd), iCloud
subscription features (featureaccessd) and Screen Time's restrictions (ManagedSettingsAgent)
([below](#three-account-daemons-and-why-dmd-stays-on)). Biome, Now Playing and alarms were checked by
booting, settling and the AutoMobile harness on iOS 27.2, 26.5 and 18.6, launching Settings and Maps on 27.2, and playing a video with sound in
Photos on 26.5 and 18.6 ([below](#what-a-slim-clone-still-holds-in-memory-2735)). The Now Playing controls
(Control Center, the lock screen) and alarms and timers were not exercised: the simulator has no Clock
or Music app. An app under test that needs one of these should boot without `slim`.
The list, each job's rationale and safety note, and what was kept on purpose are a table, `SLIM`
and `KEPT` in `crates/sim-trace/src/launchd_profiles.rs` ([ios.md](ios.md#launchd-job-profiles)).

| per device | fresh | clone | slim clone |
| --- | --- | --- | --- |
| processes | 253-297 | 217-244 | 113-153 |
| footprint (dirty memory, shared once) | 2.6-2.8 GB | 2.0-2.2 GB | 1.07-1.2 GB |
| CPU of 8 devices together, 60 s after settle | 869 % | 25 % | 7 % |

A slim device's home and lock screens have a black wallpaper, because PosterBoard is off: nothing
else in the runtime draws one. Leaving PosterBoard on, and nothing more, was measured and rejected (#2736; smoke numbers,
iPhone 17 Pro, n=3, docs/benchmarks-pending.md). A golden built with PosterBoard on stores the
runtime's default (dynamic) poster, and its clones, booted with every other slim job off, cost:

| slim clone, settled | iOS 27.2 | iOS 26.5 |
| --- | --- | --- |
| PosterBoard off (today) | 666-669 MB, settle 19.4-20.4 s | 919-925 MB, settle 15.8-16.8 s |
| PosterBoard on, default poster | 921-922 MB, settle 43.6-44.6 s | 1,329-1,331 MB, settle 27.0-28.0 s |
| PosterBoard and its poster extensions | 233-235 MB, 17 processes | 345 MB, 16 processes |
| cost of the wallpaper | +253 MB, +24 s of settle | +410 MB, +11 s of settle |

The cost is PosterBoard's gallery of poster extensions, which stay alive whatever poster is
chosen: a static photo poster (simee's own gradient image, set through Photos' Use as Wallpaper)
cost the same on iOS 27.2 (909-965 MB, PosterBoard and extensions 237 MB, settle 42.9-46.5 s) and
still rendered black on slim. That is too much farm density for a wallpaper, so `slim` keeps
PosterBoard off.

#### A slim device with its wallpaper

`boot --profile slim-wallpaper --settle` keeps the wallpaper for much less. The gallery is only
needed while PosterBoard draws its previews: PosterBoard starts one poster extension per kind of
wallpaper and then leaves all of them running. Once the device has settled, simee stops the
extensions (`profile.posters_stopped` in the answer). PosterBoard starts the one it shows again and
leaves the rest off: still two processes after 5 minutes, a lock and wake, a switch between dark and
light, and an app launch, with the wallpaper drawn right each time.

| slim iPhone 17 Pro, iOS 27.2, medians of 3 (smoke) | footprint | processes | settle |
| --- | --- | --- | --- |
| PosterBoard off (`slim`) | 671 MB | 81 | 26.6 s |
| PosterBoard on | 898 MB | 98 | 53.7 s |
| PosterBoard on, extensions stopped (`slim-wallpaper`) | 706 MB | 83 | 53.7 s |

So the wallpaper costs about 35 MB and two processes per device, plus the longer boot, whose CPU
(214 against 75 CPU-seconds) goes to drawing the gallery once. Use it where screenshots should look
like a stock device, and `slim` where boot time or density matters more. Things to know:

- Without `settle` the extensions keep running. `simee profile <device> slim-wallpaper` on a booted
  device stops them later.
- Stop them only once the device has settled. Stopped as they start, PosterBoard starts them again
  (135 times in 90 s), and stopping PosterBoard itself makes it load the whole gallery anew.
- `pluginkit -e ignore` doesn't help: PosterBoard ignores it.
- A device that had `slim` before keeps PosterBoard off until that profile is undone.
- The table is iOS 27.2 only. Stopping the extensions works the same way on iOS 26.5, checked once: 16
  wallpaper processes become 2 and stay 2 through the same steps, with the wallpaper drawn each time.

Where the disables live: `launchd_sim` keeps its `launchctl disable`/`enable` overrides on the
host, in `/private/var/tmp/com.apple.CoreSimulator.SimDevice.<UDID>/disabled.plist` (an XML
plist of label → bool, as launchd_sim writes it: 1819 of the 1820 simulator `disabled.plist` files
on one Mac were XML; one file for all of the device's domains, read when it starts; simee reads and
rewrites only XML, and leaves a binary one, such as the one AutoMobile's writer makes, untouched
and unmerged: `sim_core::launchd` answers `None` for it), not in
the device's data directory. That is why a clone, a new UDID, starts with none. `boot --profile`
of a shut-down device writes the profile's labels into that file before the boot
(`sim_core::launchd`, keeping the file's other overrides; the result's `profile.preset` counts the
labels it added), so the boot never starts those jobs. It also passes them as CoreSimulator's
`disabled_jobs` boot option (`simctl boot --disabledJob=`), which CoreSimulator writes to
`/private/tmp/com.apple.CoreSimulator.SimDevice.<UDID>/disabled.plist` instead (and deletes on a
boot without it). Runtimes differ in which file their launchd_sim reads: iOS 18.6 to 27.2 the
`/private/var/tmp` one, iOS 18.0 the `/private/tmp` one (measured, CoreSimulator 1174.21), so one
of the two works on each. After the boot simee reads back the file in the directory where
launchd_sim wrote its `launchd.log` during this boot; when it holds every label disabled, no
`launchctl` runs at all (the result's `profile.verified` is `file`). Otherwise (a device booted
already, a runtime that logs in neither directory, a label enabled since) the profile applies the
old way: `launchctl list` and `print-disabled`, then a disable and a bootout per job still on.
`com.apple.siri.context.service` is left alone when it is disabled and not running: launchd_sim
loads it whatever the overrides say and re-creates it 0.25 s after a bootout. `delete` also
removes both directories (the service leaves them behind, ~1-3 MB of `launchd.log` per device).

Applied after the boot instead (a device booted without it, or `simee profile` on a booted one),
it takes ~20 s on a quiet host, 24-66 s under load (the runtime has no shell, so `launchctl
disable` and `bootout` are a spawn each per job), counted in `settle_s`. A clone's first boot,
`boot-many --profile slim`, fresh clones of a booted-once template, the old way against the
disables written before the boot, both judged on all CPU (2026-11-26, this host with other
work: 1-minute load 25-550; median of 3, interleaved; at N = 4 the median device of each run):

| N, K | | profile | each device settled | all settled | CPU-s to settle | processes at settle |
| --- | --- | --- | --- | --- | --- | --- |
| 1, 1 | after the boot | 32.1 s (27.2-39.1) | 95.0 s (52.7-97.2) | | 159 (133-163) | 139 |
| 1, 1 | written before | 1.6 s (1.5-3.7) | 46.8 s (46.4-79.5) | | 131 (128-138) | 123 |
| 4, 4 | after the boot | 42.9 s (39.0-45.1) | 227 s (167-238) | 229 s (170-238) | 167 (158-211) | 139-158 |
| 4, 4 | written before | 5.4 s (3.7-8.5) | 107 s (87-134) | 109 s (90-134) | 132 (128-135) | 121-124 |

With both changes (written before, judged on foreground) four clones were all settled in 43 s
(35-71) against 229 s.

CPU-s is what the device's process tree used from the boot until it settled (`cpu_s` in the
result; `background_cpu_s` its background-QoS part), sampled once a second: a daemon the profile
stopped before the first sample isn't counted, so the "after the boot" rows read low. The result
reports what launchd did, not what was asked: `disabled` counts the labels `launchctl
print-disabled system` lists as disabled afterwards, `failed` names the others (and any whose
`disable` printed an error; the "Please switch to user/foreground/…" warning a running job's
`disable` prints is not one), `not_loaded` the labels `launchctl list` didn't show before (already
stopped, or not a job in this runtime: `launchctl disable` accepts any label, so a mistyped one
shows up here).

Most disables survive a plain reboot (measured, iOS 27.2: a slimmed device shut down and booted
without `--profile` came up with 133 processes, its sampled jobs still listed disabled and none
loaded). Three used not to: companionappd, NPKCompanionAgent and brookcompaniond came back listed
`enabled` and running after every reboot. They are paired-watch daemons (the runtime's
`System/Library/NanoLaunchDaemons`, `Disabled` in their own plists), and `nanoregistrylaunchd`
enables all 17 of them each time it runs, one to three minutes after a boot (its `Setting service
… to enabled (initiated by nanoregistrylau…)` lines in `launchd.log`, iOS 27.2), which also
started addressbooksyncd, bulletindistributord and pairedsyncd: the ~30 CPU-s burst 50-70 s after
boot. The profile now disables nanoregistrylaunchd itself and those three as well; nanoregistryd,
which asks for it, doesn't spin without it (the devices below settle and idle as before). A clone
doesn't inherit any of the disables (`clone` resets them: a clone of a slimmed template came up
with 221 processes). So pass
`--profile slim` on every boot, not only a clone's first. Applying it again is cheap: it reads
`launchctl list` and `print-disabled` first and leaves alone each job that is still disabled and
not loaded (the result's `already` counts them, and they aren't listed in `not_loaded`), so a
reboot costs those two reads, a disable and a bootout per job that came back, and the final
`print-disabled`. `simee profile <device> slim --undo` (`profile {name, undo: true}`) enables the
same jobs again; they run from the next boot (measured: 59 enabled in 13 s; after a reboot the
sampled jobs were loaded again and none listed disabled, 209 processes at settle against 133 slim).

`com.apple.sleepd` is kept. With it disabled, every later boot of a slimmed device spins:
SpringBoard and mobiletimerd retry the `com.apple.sleepd.sleepserver` mach service in a tight loop
(138k log lines in 3 s, about 350 % of a core), and the device never settles. Measured on iOS 27.2,
3 warm reboots each, judged from outside by a 2 s sampler (same 10 % / 10 s rule), load 4-60:

| warm reboot | settled | CPU-s to settle | processes | footprint |
| --- | --- | --- | --- | --- |
| stock | 48-110 s | 347-383 | 198-208 | 1.79-1.92 GB |
| slim without sleepd | 29-83 s | 69-142 | 94-113 | 733-922 MB |
| slim with sleepd disabled | never | ~350 % of a core, spinning | | |

`com.apple.assistantd` is kept too (#2736). On iOS 26.5 a golden first booted without it never
stores the `Offline Dictation Status` preference (`com.apple.assistant.support`), and Spotlight's
search header loops on dictation availability: its main thread re-reads the dictation languages
on each availability callback (about 3,000 preference lookups a second, 85-90 % of a core, and
diagnosticd as busy logging them). The slim golden took 484.5 s to settle and its clone 217.7 s;
in the clone the loop stopped about 50 s after assistantd was loaded and wrote the preference. No
crash reports. assistantd runs on demand and idles once it has written it. With it kept, the
26.5 slim golden built in 42.9 s and its clones settled in 15.8 s, against 15.2-15.3 s for a
plain golden's (smoke numbers, docs/benchmarks-pending.md). The rest of Siri stays off.

`com.apple.carkitd` is not in the profile: `carplay` needs it. The kept jobs are pinned by a test
per simee method that reaches into the device (`carplay`, `location`, `privacy`, `push`,
`appearance`, the keyboard, `open_url`, `biometric`, `status_bar`, `notify`, `reset_keychain`,
`defaults_*`, install and launch, `logs`, network shaping, audio).

Kept: SpringBoard, backboardd, InputUI (keyboard), the accessibility server and daemons
(AutoMobile reads the screen through accessibility), installd, lsd, runningboardd, tccd,
usernotificationsd, locationd, sharingd, webbookmarksd (Safari), assetsd, sleepd, assistantd, logging, configd_sim,
nsurlsessiond. AutoMobile's tools pass on a slim device (getApple, observe, pressButton, listApps,
launchApp, tapOn, swipeOn, terminateApp, openLink, homeScreen, getLogs).

#### What a slim clone still spent its boot on

With the first 62 jobs off, a fresh slim clone still used 115 CPU-s (iOS 27.2) and 54 CPU-s (iOS
18.6) in its first 120 s, spread over ~110 processes, none above 10 CPU-s. Measured per process
(libproc task times, sampled once a second from the boot, each process mapped to its launchd label
by `launchctl list` and the runtime's launchd plists), median of 3 clones of a booted-once
template, 2026-11-27, this host at 1-minute load 5-16. The top of iOS 27.2's list (CPU-s; — : not seen running on 18.6):

| job | 27.2 | 18.6 | |
| --- | --- | --- | --- |
| SpringBoard | 9.4 | 4.3 | kept |
| diagnosticd | 5.6 | 6.1 | kept: the log stream (`logs`) |
| nanotimekitcompaniond | 5.0 | 1.6 | **off**: watch faces, no watch |
| dataaccessd | 4.7 | 0.4 | **off**: Exchange/CalDAV/CardDAV sync, no accounts |
| AuthenticationServicesAgent | 4.5 | — | kept: password AutoFill, passkeys |
| sharingd | 3.1 | 0.8 | kept |
| Calendar (app) | 2.9 | 0.7 | gone with linkd (below) |
| Spotlight (app) | 2.9 | 0.7 | SpringBoard starts it; not a launchd job |
| mobileassetd | 2.7 | 1.4 | kept: keyboard and font assets |
| callservicesd | 2.6 | 0.5 | kept: CallKit; SpringBoard starts it |
| WidgetRenderer_Default (app) | 2.4 | 0.4 | SpringBoard starts it; not a launchd job |
| MTLCompilerService | 2.4 | — | kept |
| InputUI | 2.2 | — | kept: the keyboard |
| MercuryPosterExtension | 2.2 | 0.3 | an extension SpringBoard hosts; not a launchd job |
| donotdisturbd | 2.2 | 0.4 | kept: notification delivery and Focus |

Most of it is start-up: on iOS 27.2 ~106 of the 115 CPU-s fall in the first 15 s. The rest was one
burst 13-38 s after the boot (a different moment each boot): donotdisturbd's Focus-filter
first-launch task asks linkd (App Intents) to run each app's default Focus action, which starts
the Calendar, Safari and Messages intents extensions and Calendar itself, ~8 CPU-s, and lands
inside or just before the 10 s settle window. With linkd off the task finds no extensions and
nothing starts. The profile also turns off nanotimekitcompaniond, nanoprefsyncd (watch),
dataaccessd, Safari's passwordbreachd, activitysharingd, activityawardsd and fitcore (Fitness;
healthd was off already), StatusKitAgent (Focus status sharing: 2.8 CPU-s on 18.6, most of it
after 20 s), avatarsd (Memoji), modelcatalogd and familynotification: 74 jobs in all. In the
first 120 s a clone then used 86 CPU-s on iOS 27.2 (96 processes) and 40 on 18.6, with no CPU after
15 s beyond trustd and the kept daemons' trickle (N=1 each).
Six more jobs (#199's 2026-12-04 check of a slim clone, iOS 27.2, N=1, host load 3-20) make it 80:
remotemanagementd (MDM; its subscribers used about 3.5 CPU-s in the first 3 minutes), ScreenTimeSettingsAgent
(1.8 CPU-s), AppSSODaemon, GSSCred and finhealthd (about 0.8 together) and healthcontentd. That is about
6 to 8 CPU-s of a slim clone's first 13 minutes, mostly after the settle point: the settle time (a
foreground-CPU threshold) doesn't move, the background CPU and memory per device do. The tables below
and the 62-against-74 benchmark are the 74-job profile's; a before/after row for 80 waits for a device run
of `scripts/bench/ios-slim.sh`.

intelligencetasksd is off because it crash-loops on iOS 27.2 (#3195): every background task the
scheduler (dasd, kept) hands it traps at launch in `XPCPeerRequirement.hasEntitlement` (an XPC API
misuse inside Apple's framework), and launchd respawns it 10 s apart while the task stays due: 3-6
crashes a minute for the first 2-3 minutes of a boot, then one every few minutes to every 20, each
with a host crash report. It is not something `slim` causes: a default clone crashed the same way when the task
ran (2026-12-15, iPhone 17, iOS 27.2, the task's notification posted with `notifyutil` on a fresh
clone of a booted-once template: 3 crashes on the default clone, 2 on a slim one, in the first 10 s),
and a long-used default iPhone Air crashed 39 times over two boots. Fresh clones only start the loop
once the daily tasks fall due, which a long-used golden's clones inherit. With it in `slim` the
notification starts nothing and no crash report is written; a test device loses nothing it can use,
since the tasks never finished. AutoMobile's `catalog-cpu` profile cuts it too.

Kept though heavy, because app flows reach them: donotdisturbd and liveactivitiesd (notification
delivery, Live Activities), AuthenticationServicesAgent, callservicesd, calaccessd (EventKit),
mobileassetd, identityservicesd and diagnosticd. Spotlight, WidgetRenderer and the poster
extension are started by SpringBoard as apps, not by launchd label, so a profile can't stop them.

#### What a slim clone still holds in memory (#2735)

Memory, not CPU, bounds how many idle devices a host holds (a settled slim clone idles at about 1 %
of a core), so the jobs left on were ranked by `phys_footprint`. Method: an iPhone 17 Pro on iOS
27.2, three clones of a booted-once golden, each booted twice with `boot --profile slim --settle`
(the second boot measured); every process under its `launchd_sim` read with `footprint -j` at
settle and 10 minutes later, mapped to its label by `launchctl list`. **Smoke numbers**: one host
shared with other lanes (1-minute load 10-42 during the reads, up to 90 between them), no quiet-host
gate, so nothing here enters [benchmarks.md](benchmarks.md) (#2735 in
[benchmarks-pending.md](benchmarks-pending.md)). 2026-12-09.

The 80-job profile: 741-749 MB and 91-92 processes at settle, 752-759 MB and 93-94 after 10 minutes.
The top 30 after 10 minutes (median of 3, MB):

| # | process (label) | MB | cut, keep or replace | why |
| --- | --- | --- | --- | --- |
| 1 | SpringBoard | 70.2 | keep | the home screen, `launch`, `push`, `open_url`; AutoMobile's observe and home press go through it |
| 2 | Spotlight (app) | 24.9 | replace | SpringBoard starts it, so no label can stop it: an interpose in the injected dylib that skips the launch; the pill must still open (#2736's Spotlight loop) |
| 3 | MercuryPosterExtension | 24.4 | replace | SpringBoard hosts it even with PosterBoard off: an interpose that hands SpringBoard a static poster |
| 4 | WidgetRenderer_Default (app) | 22.9 | replace | SpringBoard starts it: #2736's widget shim, the first stand-in |
| 5 | backboardd | 17.4 | keep | simee's HID input and the display |
| 6 | callservicesd | 14.8 | keep | CallKit |
| 7 | sharingd | 13.5 | keep | the share sheet (`UIActivityViewController`) and AirDrop UI apps open |
| 8 | InputUI | 13.0 | keep | the keyboard: `type`, `keyboard_layout` |
| 9 | locationd | 12.7 | keep | `location` |
| 10 | AccessibilityUIServer | 11.9 | keep | AutoMobile reads the screen through it |
| 11 | assetsd | 11.2 | keep | the photo library and the photos picker |
| 12 | calaccessd | 10.8 | keep | EventKit |
| 13 | axassetsd (`com.apple.accessibility.axassetsd`) | 10.5 | **cut** (in `slim`) | voice downloads and speech; the tree stays. Off with the three speech units below |
| 14 | searchd | 10.5 | **cut** (in `slim`) | Spotlight results; the pill opens |
| 15 | donotdisturbd | 9.8 | keep | notification delivery and Focus |
| 16 | mobileassetd | 9.8 | keep | keyboard and font assets |
| 17 | liveactivitiesd | 9.2 | keep (`SLIM_KEPT`) | Live Activities; `automobile` cuts it, as AutoMobile does |
| 18 | mediaremoted | 9.2 | **cut** (in `slim`, 2026-12-10) | Now Playing and remote commands, which are system UI; playback itself goes through the audio daemons. Off: boot, settle, harness, Settings and Maps unchanged on 27.2; boot, settle, harness and video playback in Photos on 26.5 and 18.6 (below) |
| 19 | rapportd | 9.2 | keep | off with four others, CoreSimulator's boot status never finished (below) |
| 20 | amsaccountsd | 9.2 | **cut** (in `slim`) | Store accounts, which need an Apple Account |
| 21 | identityservicesd | 9.1 | keep | iMessage and FaceTime identity, which many daemons look up; untried |
| 22 | mobiletimerd | 8.9 | **cut** (in `slim`, 2026-12-10) | alarms and timers: the simulator has no Clock app (`com.apple.mobiletimer` doesn't launch), so only an AlarmKit app loses them; AutoMobile's time zone tool writes its defaults domain through cfprefsd, not the daemon. It is the other sleepd client that spins |
| 23 | launchd_sim | 8.8 | keep | the device's launchd |
| 24 | profiled (`com.apple.managedconfiguration.profiled`) | 8.7 | keep | off with the five beside it, nothing a smoke drives broke, but UIKit and Settings query ManagedConfiguration's restrictions synchronously; a per-label run first |
| 25 | geod | 8.5 | keep | MapKit tiles and geocoding, an app flow (Maps launched and read with it off, without tiles) |
| 26 | iconservicesagent | 8.1 | keep | home-screen icons, which AutoMobile's observe reads; not tried |
| 27 | dasd | 8.0 | keep | BGTaskScheduler and every daemon's scheduled XPC activities; AutoMobile's `backgroundWork` tool will drive it |
| 28 | biomed | 7.8 | **cut** (in `slim`, 2026-12-10) | Biome event streams, which feed Siri and suggestions (off already); no app API reads them |
| 29 | usernotificationsd | 7.7 | keep | `push` |
| 30 | sleepd | 7.7 | keep | without it the device spins |

Next come MauiAUSP (7.6), SiriAUSP (7.4) and MacinTalkAUSP (7.4), speech-synthesis units with no
label of their own, which stop starting once axassetsd is off.

Nine labels were tried together (searchd, fileindexerd, axassetsd, amsaccountsd, rapportd,
familycircled, syncdefaultsd, clipserviced, nanoregistryd), each disabled with `launchctl disable` on
a first boot and the second boot measured: 631-672 MB and 77-83 processes, but 2 of 3 boots never
finished. SpringBoard drew and the accessibility tree read, but CoreSimulator's boot status never
became terminal (`simctl bootstatus` waited, `simee boot` timed out after 120 s with
`boot_finished never came`, and datamigrator stayed running). Split in two, the second five
(rapportd, familycircled, syncdefaultsd, clipserviced, nanoregistryd) failed the same way on their
first try. The first four booted, settled and finished 3 of 3 (settled in 20-23 s), at **666-677 MB
and 81-83 processes at settle** against 741-749 MB and 91-92. That is about 75 MB less per device:
searchd 10.5 MB, axassetsd 10.4 and its three speech units 22.4, amsaccountsd 9.2, fileindexerd 6.3,
and fileproviderd (6.3), filecoordinationd (3.7) and SetStoreUpdateService (5.2), which no longer
start. Those four are in the profile now (83 jobs with assistantd back on, #2736). On that device `simctl bootstatus -b` returned,
Settings launched, the accessibility tree read it, a tap opened General, `button home` went home,
and the Spotlight pill opened and took typed text. Which of the other five holds the boot open is
not yet narrowed down; they stay on.

The cut column (2026-12-10, smoke: an iPhone 17 Pro on iOS 27.2, one device booted with
`boot --profile slim --settle` through the boot gate, host load 10-70). Six of the untried labels
went off together with `launchctl disable` (mediaremoted, mobiletimerd, profiled, geod, dasd, biomed):
the boot finished (`simctl bootstatus -b` returned), the device settled in 21.9 s with 78 processes,
`scripts/automobile-harness.sh` passed (getApple, observe, home), and Settings and Maps launched and
read through `simee a11y tree` (Maps without tiles). The simulator has no Clock or Music app to try.
That is evidence those six don't break the boot, simee or AutoMobile; profiled, geod and dasd stay on
anyway for the app flows in the table. The three cut ones, off against on, 3 interleaved warm reboots
each, `footprint` over the `launchd_sim` tree 30 s after settling: **632.7 MB (632.0-635.0) and 80-81
processes against 664.8 MB (661.7-665.0) and 84-85**, 32 MB per device: mediaremoted 9.1, mobiletimerd
8.8, biomed 7.7, and AppIntentsLiveEntityService (5.8), which stops starting. Settle time didn't move
(20.9-21.9 s against 19.3-20.9 s). The harness passed again on the cut arm. They are in `slim` now (86
jobs).

The same three on the older runtimes (2026-12-11, smoke: an iPhone 17 Pro on iOS 26.5 and an iPhone 16
Pro on iOS 18.6, fresh devices, a debug simee, one device booted at a time through the boot gate, host
load 4-15). Both runtimes ship all three LaunchDaemons, and `launchctl print-disabled system` listed
them disabled after a first `boot --profile slim --settle` (`disabled=86 failed=0`). Three warm reboots
with `boot --settle` each, median (runs):

| | iOS 26.5 | iOS 18.6 |
| --- | --- | --- |
| boot | 6.4 s (4.6, 6.5, 6.4) | 3.4 s (3.4, 3.4, 3.4) |
| settled in | 17.8 s (17.2, 18.3, 17.8) | 14.3 s (14.2, 14.3, 14.3) |
| processes at settle | 76 | 73-74 |
| the 84-job profile, 2026-12-10 (one reboot, #2735) | 17.3 s, 80 processes | 14.2 s, 75 processes |

Settle didn't move, so neither runtime spins without them, as iOS 26.5 did without assistantd (#2736).
`scripts/automobile-harness.sh <udid>` (getApple, observe, home) exited 0 with `success: true` on both.
A 20 s H.264 video with an AAC track, added with `simctl addmedia`, played in Photos on both (its
on-screen counter advanced between two screenshots 5 s apart). On 26.5 the MediaRemote subsystem logged
nothing in the 3 minutes around it; on 18.6 the device settled again afterwards in 10.2 s. The cuts stay
unconditional: no runtime needs one of them.

`boot --profile slim --settle`, fresh clones of a booted-once template, the 62-job profile against
the 74-job one, 3 interleaved rounds each (2026-11-27, this host at 1-minute load 8-21), median
(runs):

| runtime, settle judged on | | settled | CPU-s to settle | background CPU-s | processes |
| --- | --- | --- | --- | --- | --- |
| iOS 27.2, foreground (default) | 62 jobs | 33.2 s (40.3, 32.2, 33.2) | 112.0 | 25.1 | 114 |
| | 74 jobs | 20.1 s (20.1, 20.1, 22.3) | 82.3 | 8.6 | 95-96 |
| iOS 27.2, all CPU | 62 jobs | 38.9 s (38.9, 26.2, 39.5) | 114.6 | 26.2 | 108-113 |
| | 74 jobs | 30.2 s (20.0, 30.3, 30.2) | 82.0 | 10.3 | 93-94 |
| iOS 18.6, foreground (default) | 62 jobs | 25.5 s (20.8, 30.6, 25.5) | 42.1 | 13.3 | 91-97 |
| | 74 jobs | 19.7 s (29.3, 19.7, 17.5) | 36.6 | 9.4 | 79-84 |
| iOS 18.6, all CPU | 62 jobs | 31.5 s (30.7, 31.5, 31.6) | 44.0 | 14.5 | 97-102 |
| | 74 jobs | 19.4 s (19.4, 19.6, 18.5) | 33.2 | 8.2 | 79 |

On a lean clone of both runtimes an app installed with `install` launched, took typed text from the
keyboard, got location from `location` (37.3349, -122.0090), received a `simctl push` while in the
foreground (banner and delegate), and picked an image added with `simctl addmedia` through
the photos picker (PHPicker), after the notification and location prompts were allowed. The
AutoMobile harness (`scripts/automobile-harness.sh`: getApple, observe, pressButton) passed on
both, and a reboot of the iOS 27.2 device with `--profile slim` settled in 20 s on all CPU (no
spinning client, unlike sleepd).

##### Why iOS 26.5 takes more than 27.2

A slim device takes more memory on iOS 26.5 in fewer processes, and no single process is the reason. Smoke
numbers (2026-12-29, M3 Max, macOS 27.3.1, 1-minute load 84 to 105, one iPhone 17 Pro per runtime, one run; second
boot with `boot --profile slim --settle`, `footprint -j` 30 s after settling):

| slim iPhone 17 Pro, dirty memory | iOS 26.5 | iOS 27.2 |
| --- | --- | --- |
| all processes | 760 MB in 74 | 597 MB in 81 |
| `__DATA_CONST` (the system libraries' constant data) | 240 MB | 34 MB |
| unused dyld shared cache area | 81 MB | 27 MB |
| `__DATA` | 140 MB | 184 MB |

On 26.5 nearly every process holds its own changed copy of the libraries' constant pages, 3 MB on average and up
to 10; on 27.2 those pages stay shared. That is in the runtime, before any profile applies, and simee has no
way to change it that we know of. So for the most devices on one Mac prefer iOS 27.2, and expect a job turned off on 26.5
to save more than the table above says (`usernotificationsd` 15.6 MB against 7.6, `mobileassetd` 17.8 against 9.3).

Checked and ruled out: macOS builds 26.5's dyld shared cache on the Mac, and at 2.8 GB it overflows and
leaves out about 1,650 libraries (`update_dyld_sim_shared_cache-stderr.txt` beside the cache). Those are not where the
memory goes: in three daemons of a default 26.5 device at most 0.4 MB of 8 to 13 MB of dirty `__DATA_CONST` was in a
library that was left out. Why 26.5 changes the pages isn't known.

##### Three account daemons, and why dmd stays on

Four daemons that serve an Apple Account, Family Sharing or a management server were tried next (2026-12-29, smoke, M3
Max, 1-minute load 11 to 204, one iPhone 17 Pro per runtime): askpermissiond, ind, cdpd and dmd (device management).

- **dmd stays on.** With all four off, one of three iOS 26.5 boots wasn't finished after 300 s and one took 110 s,
  against 17 to 20 s. Each off alone for 3 boots: without dmd 2 of 3 weren't finished after 100 s, with datamigrator still
  up; without any of the others all 9 finished in 16 to 28 s. On 27.2 all three boots without dmd finished.
- **The other three are in `slim`** (90 jobs). Medians of 3 interleaved warm reboots each, 30 s after settling:

| | before | with the three off |
| --- | --- | --- |
| iOS 26.5 | 785 MB, 77 processes | 747 MB, 73 processes |
| iOS 27.2 | 591 MB, 80 processes | 581 MB, 78 processes |

Boot and settle together took 19 to 24 s against 16 to 23 s on 26.5 and 23 to 34 s against 23 to 26 s on 27.2, on a host too busy to
tell those apart. The AutoMobile harness passed on both (12 tools), and Settings, Safari, Maps, Photos and Contacts opened
with all four off. iOS 18.6 wasn't tried. An app that tests Ask to Buy or iCloud Keychain should boot without `slim`.

Five more were tried the same day, each off alone for 3 boots on iOS 26.5; all 15 boots finished, in 16 to 30 s. Three are
in `slim` now (93 jobs): appleaccountd (the Apple Account's services), featureaccessd (iCloud subscription features) and
ManagedSettingsAgent (Screen Time's restrictions). Medians of 3 interleaved warm reboots each (1-minute load 35 to 158):

| | before | with these three off too |
| --- | --- | --- |
| iOS 26.5 | 746 MB, 73 processes | 705 MB, 69 processes |
| iOS 27.2 | 587 MB, 79 processes | 561 MB, 75 processes |

The harness passed on both (12 tools), and the five apps showed the same screens before and after. Signing in to an Apple
Account wasn't tried; do that, or test the ManagedSettings framework, on a device booted without `slim`. The other two stay
on: appprotectiond guards locked and hidden apps, so app launches may ask it, and what needs managedassetsd isn't known.

### Leftover temp and log directories

CoreSimulator leaves `/private/var/tmp/com.apple.CoreSimulator.SimDevice.<UDID>/` (rotated
`launchd.log` files, up to about 22 MB each) and `~/Library/Logs/CoreSimulator/<UDID>/` behind when a
device is deleted by `simctl`, Xcode, a crashed run or an older build. A farm that creates and deletes
devices all day grows them without bound (#2748). `simee storage` lists both as `cache` items
(`coresim_tmp`, `coresim_log`) with their bytes, and `simee reclaim --orphaned` removes the ones whose
device is gone: the plan is a dry run first, and the run takes its `plan_token`, as for any rule.

A directory is removed only when all of these hold, checked again right before it is deleted:

- its UDID is in no known device set: the default set, the process's, Xcode's test and preview sets,
  simee's registered sets, and the same under every other visible home directory in `/Users` (CI runners; a set simee can't read under another user's home, such as a private `~/Library`, is skipped and `notes` says so), and `XCPGDevices` (Xcode Previews) beside the others;
- no `launchd_sim` runs for that UDID;
- its newest file, at any depth, is older than a day.

A device set becomes known to simee when any successful call uses it (`--set`, `SIMEE_IOS_DEVICE_SET`),
not only `create`, `clone` and `import`: the call adds the set to the registry in the state directory
(at most one write a minute per set), and the default set adds nothing. `storage` and `reclaim` read the
registry and never write it. The limit: a device that is shut down and sits in a set that no simee call
has used (made by `simctl --set`, say) or in an unreadable home's set is not seen, so its directories are
treated as a gone device's once a day old. The plan's `notes` says how many registered sets it read, so
that is visible before the plan token is used; name the directories in `reclaim` instead of `--orphaned`,
or run any simee call with `--set` on that set first, to keep them.

On the owner's Mac, 2026-12-13 (simee built from main after #3969): `reclaim --orphaned` took the
temp directories in `/private/var/tmp` from 3,145 to 59 and the directories in
`~/Library/Logs/CoreSimulator` from 3,984 to 63, deleting 7,007 items (8.7 GB by simee's count). The
plan had also selected the directories of a live, shut-down simulator in a custom set that no simee
call had used; the registry change above is the fix.
A directory whose device exists, or runs, is listed as in use and never selected, however old. If a
device set or the process list can't be read, every directory is listed as unknown and kept, and
`notes` says why. Directories of another user's devices that you can't delete fail with the error and
are left. Only macOS lists them.

### Parking spares

A booted spare that waits for a lease still costs the host: a settled iPhone 17 on iOS 27.2 idled
at about 1.25 % of a core (45 CPU-s an hour) and ran deferred bursts. `simee park` stops its
processes with SIGSTOP, so it costs about nothing. `simee unpark` continued them in 70-90 ms, and
an app launch completed about 5 s later, far less than a boot and settle (20-50 s for a slim clone,
105 s for a fresh device).
The measurements are in [#474's research](https://github.com/auto-mobile-oss/simee/issues/474) (a loaded host, so noisy:
none of them is in [benchmarks.md](benchmarks.md) yet); the API's rules are in
[api.md](api.md#parking-park-unpark).

```sh
# Boot four clones and park the last two once they settle: two warm spares at ~0 CPU.
simee boot-many farm-1 farm-2 farm-3 farm-4 --park-spare 2
# A lease takes a spare: continued, then ready once it answers inside and its resume burst ends.
simee unpark farm-4            # device=… continued=… cont_ms=… answer_ms=… ready_ms=…
simee park farm-3              # park a settled device later (refused if it isn't settled)
```

Run the farm through `simee serve` (or `simee mcp`): while any device is parked it stops the jobs
`launchd_sim` starts in it every 5 s. A park from a CLI with no server gets one park's passes and
says so.

The guards, from the research:

- **Park only a spare you expect to idle for more than about 5 minutes.** A resume costs a burst of
  CPU (deferred timers firing at once), about as much as the idle a 1-minute park skipped, so a
  short park saves nothing. A 10-minute park saved about 62 % of the spare's CPU and a 60-minute
  one about 89 %. Parking after the post-boot deferred burst (about 10 minutes after boot) also
  keeps that burst out of every lease. `boot-many --park-spare` doesn't wait for it, by choice:
  it parks each spare as soon as it settles, so the boot returns with the spares at about 0 CPU,
  and the burst lands in the first lease's unpark, inside its readiness wait. A farm that wants
  it out of the lease boots without `--park-spare` and runs `simee park` on the spares about 10
  minutes later.
- **Park only a device nobody is using.** A park refuses a device that a call in the same simee
  process is using (`busy`), and calls that start meanwhile wait and then unpark it. A tool
  outside that process (another server, a CLI with no server) isn't seen: park through the
  server the farm's clients use.
- **Unpark before anything outside simee touches the device.** `simctl io`, `simctl launch`,
  `xcodebuild test` and AutoMobile hang on a parked device until it is unparked. simee's own
  methods that need the device unpark first on their own (the result says `unparked: true`),
  unless the call is refused for its parameters alone: that leaves the device parked (#4541);
  `info`, `processes`, `screen` and `screenshot`, and everything the MCP server reads on its own
  (resources, subscriptions, confirmations), leave it parked. A lease that hands the device to
  another tool calls `unpark` (with `ready`, the default) first.
- **`launchd_sim` is never stopped**, so the simulator service keeps answering for every device.
- `devices` shows each simulator's `parked` and `parked_since`; `devices_usage` shows a parked
  device near 0 % of a core.

**Neither park nor a memory warning returns memory on a host without memory pressure** (#1102).
SIGSTOP leaves a process's pages where they are; macOS compresses or swaps a stopped process's
pages only when it needs the memory, and a host with most of its memory free never does. A
simulated memory warning (`simee memory-warning`) reaches every process, but iOS's stock apps and
daemons hold little cache to drop. So park's case is CPU, and the memory warning stays a manual
tool (for an app under test that handles it); simee runs neither as an idle-memory policy. Two
smoke runs, an iPhone 17 on iOS 27.2 with stock apps open (`devices_usage`'s `footprint_bytes`;
loaded hosts, so not in [benchmarks.md](benchmarks.md)):

| Step | 2026-12-04 (93 % of memory free) | 2026-12-09 (77 % free, 5 apps open), 3 runs |
| --- | --- | --- |
| `memory-warning`, 20 s later | 2867 → 2860 MB idle; 3513 → 3669 MB with 4 apps open | -12, +26, -72 MB of 2.9-3.3 GB; +59, +279, -83 MB 60 s later (apps and daemons starting and settling) |
| `park`, 60-95 s parked | 2045 → 2045 MB (a clone) | 3198 → 3199, 3218 → 3218, 3223 → 3224 MB |
| `unpark` | `cont_ms` 3.8-6.5, `ready_ms` about 2.0 s | `cont_ms` 7.4, 7.4, 8.2; `ready_ms` 6.6, 2.1, 2.1 s (the first while the host's load was near 600) |

Under host memory pressure a parked device's pages are the first the compressor can take, since
nothing touches them; that hasn't been measured.

Android devices on simee's emu park too (#2717): `simee park` freezes the guest's clock, so the
guest runs nothing, and `simee unpark` resumes it, waits for adb's shell and steps the guest's
wall clock forward by the time it was frozen. While parked, `adb shell` hangs although `adb
devices` lists it: skip parked devices in anything that polls adb. `simee boot-many --park-spare N`
works on Android too: it settles each spare after its boot, then freezes it, telling a watching
caller each settle and park (`settling`, `parking` steps); a cancel during that phase parks
none. A single `boot` refuses `park_spare`: park that device once it settles. Admission's idle
estimate leaves parked devices out, so their near-zero CPU isn't learned as an idle device's
cost. The details are in [api.md](api.md#android-2717). `scripts/bench/android-park.sh` measures a
parked device's host CPU and a lease's time to adb (smoke runs in
[benchmarks-pending.md](benchmarks-pending.md)).

Still to measure on a quiet host (#653's device check): 5 park and unpark cycles for the medians
of `cont_ms`, `ready_ms` and the 60-s burst, a parked slim clone, and several parked devices at
once.

### Forwarding to `simee serve`

A CLI call that runs in its own process costs several times more than one forwarded to a running
`simee serve` (measured: screenshot 164 vs 37 ms, tap 321 vs 83 ms; 38 ms with 8 devices
driven through one server). The server itself is cheap: 7 MB idle, 73 MB, 16 threads and 32 file
descriptors with one device driven, 124 MB, 14 threads and 32 descriptors with eight (each
device's input worker lets go after five idle minutes). On a farm run every caller with the
same `DEVELOPER_DIR`, `HOME`, `TMPDIR` and `ANDROID_*`/`EMU_*`/`SIMEE_*` settings as the server
(`PATH` doesn't matter), and set `SIMEE_REQUIRE_SERVER=1` so a caller that can't use the server
fails with the reason instead of silently running slower; `--verbose` prints where each command
ran. See docs/api.md.

### Linked cameras

A simulator app reading a linked camera (`simee camera link`) takes its frames as IOSurfaces
(feed protocol 2, docs/research/camera-feed-v2.md). The feed keeps up to 8 surfaces per reading
app, so host memory per reader is bounded at 8 x width x height x 4 bytes: about 66 MB at 1080p,
29 MB at 720p. In steady state 2 or 3 are in use (the newest frame the shim keeps and those in
flight); the rest are made only while the app holds buffers. Count that per camera-reading app
when sizing a farm, or have apps ask for a smaller size (`SIMEE_CAMERA_SIZE`, docs/ios.md).

### A farm device set outside Spotlight

A device set can be any directory (`--set <dir>` on every command, `SIMEE_IOS_DEVICE_SET` for a
whole farm; `golden ensure --set` and `boot-many --set` work there). Spotlight skips a directory
whose name ends in `.noindex`, so a farm set such as `~/Library/Developer/simee-farm.noindex`
keeps the host's `mds_stores` and `mdworker` off what its devices write (a namespace's own set is
named so already, see "Namespaces" below), at no cost on hosts that
don't index. What that saves on a host that does index is not yet measured (#2737; this farm's Mac
has indexing off on every volume). Xcode, `xcodebuild` and Simulator.app see only the default set,
so devices in such a set are driven through simee or `simctl --set <dir>`.

### Benchmark

```bash
cargo build --release -p simee
scripts/farm-bench-ios.sh 1 2 4 8                                  # fresh devices, one boot each
MODE=clone TEMPLATE=<udid> BOOT=many K=4 BOOT_ARGS=--settle scripts/farm-bench-ios.sh 8
MODE=clone TEMPLATE=<slim udid> BOOT=many BOOT_ARGS=--settle ROUNDS=2 scripts/farm-bench-ios.sh 4
```

One `key=value` line per N and round in `bench/`: wall time until `boot` returned and until all
were settled, each device's settle time, memory (system-wide `vm_stat` delta and `footprint` of the
devices' processes), processes per device, the devices' CPU at settle and 60 s later, disk per
device, failures. Devices are named `perffarm-<label>-<i>`, created for the run and deleted after.

## Android emulators

The same methods drive an AVD farm, with the same names and result shapes:

```bash
# Once: a golden AVD booted under simee and stopped (its settled disks are what clones copy).
simee boot golden && simee shutdown golden
for i in 1 2 3 4; do simee clone golden farm-$i; done   # copy-on-write disks, no first boot
simee boot-many farm-1 farm-2 farm-3 farm-4 -j 2 --first-port 5554
```

`boot_many` on AVDs (`sim_android::Android::boot_many`) starts at most `concurrency` emulators at
once, each on its own console/adb port pair handed out from `first_port` (default 5554, or the
first of `SIMEE_EMU_PORTS`; see "Console-port range") by one
allocator, and waits for each to report `sys.boot_completed`. Each device's result is `device`,
`boot_s`, `console_port` and `serial` (`emulator-<port>`), or `error`; `failed` counts errors and
`unsettled` is always 0. It runs in the calling process (`IN_CALLER`): the emulators are its
children. One call boots one platform's devices.

### Console-port range (`SIMEE_EMU_PORTS`)

Every simee Android boot picks its console/adb pair from one range: 5554-5682 by default (the
range stock's `emulator` uses), or `SIMEE_EMU_PORTS=<first>-<last>` (`5700-5798`: an even first
port; each emulator takes `p` and `p + 1`). It covers the API's `boot` and `boot_many`
(`first_port` must lie inside it), the desktop's Boot button and row click, and `emu` itself when
no `-port` is given (the variable is inherited, and the desktop's `emu_ports` setting is passed on
to the emu it starts). Each boot takes the lowest free even port of the range, and a full range
refuses with `no free console/adb port pair in 5700..5798` (`boot_many` reports how many pairs it
found). A bad value is refused with a message, never replaced by the default. An explicit port
(`emu -port N`) always wins and is not moved into the range.

Farms and lanes on a shared host should set it, so simee never takes 5554-5599, which other
tools and the owner's own emulators use: `emulator-5554` is then left for them. The default stays
5554+ so that adb's auto-discovery of 5555-5585 and every script that addresses `emulator-5554`
upward keep working; emu does announce an instance above 5585 to the adb server (at boot and every
few seconds), but that is not exercised against every client.

There is no Android `settle`: sim-android has no settle rule in Rust (the Android bench script,
`scripts/farm-bench-android.sh`, judges it from the host: `sys.boot_completed`, then the emu
process under 60 % of a core for 5 s). `boot` and `boot_many` refuse
the iOS-only `settle`, `settle_*`, `profile`, `shaped` and `env` on an AVD with the reason,
instead of ignoring them.

Per settled device at idle the bench also records `footprint_mb` (`footprint` of the emu process:
its dirty memory, the guest pages it has touched included) and `idle_wakeups_s` (`top -l 2 -s
IDLE_S -stats pid,idlew`: how often the process woke a core out of idle), with their medians, beside
the host CPU and vCPU exits. On a loaded host few cores are idle, so the wakeup count reads low.

## Maintenance windows: pre-stage, apply, pre-warm

A farm updates its tooling in two steps so a job never waits on a download or a first boot. Both
are API methods (`simee tooling ...`, `docs/api.md`); the policy is `tooling_policy`.

1. **Pre-stage, any time.** `tooling_stage` downloads and unpacks the newest revision beside the
   installed one and changes nothing a device uses. Under `download: auto` it only fetches a
   revision the lock file names; auto mode needs a lock file.
2. **Apply, in the window.** Set the policy once:
   `tooling_policy {apply: "auto", window: "02:00-05:00", lock: <path>}`. Inside the window
   `tooling_apply {when: "idle"}` waits for the last device on a package to stop, switches it in
   (the installed copy is the one rollback copy, kept until the next good apply or 7 days) and
   records it in `history.jsonl`. Outside the window `auto` asks a person. `tooling_rollback`
   undoes it.
3. **Rebuild the golden (Android images).** An applied system image has a new identity, so the
   goldens built from the old revision never match again. The apply result's `golden` field
   lists them as `stale` and gives the command that builds the new one. Only a fresh, never-booted
   AVD builds a golden, and only `emu -create-avd` does it (`simee create` writes the AVD's
   config and builds none); booting an existing AVD on its own userdata builds
   nothing, so the rebuild uses a throwaway AVD and leaves every farm device alone:

   ```bash
   ANDROID_AVD_HOME=~/.android/avd ANDROID_SDK_ROOT=~/Library/Android/sdk \
     emu -create-avd golden-rebuild-3fa9c1d2 -sysdir system-images/android-36/google_apis/arm64-v8a -require-golden \
     && ANDROID_AVD_HOME=~/.android/avd ANDROID_SDK_ROOT=~/Library/Android/sdk \
     emu -delete-avd golden-rebuild-3fa9c1d2   # booting to the launcher builds the golden; the golden stays
   ```

   The command `apply` prints names the AVD home and SDK it was computed for (goldens live under the
   AVD home), a fresh throwaway name each time (a leftover of an interrupted run never blocks a
   rerun), and `-require-golden`: without it `-create-avd` only warns when it can't build a golden
   (an x86_64 image on Apple silicon, a failed boot); with it the command exits non-zero and says why.

   Later `create`s on that image start from the golden, with no first boot.

   `apply` doesn't run the rebuild: it boots a device. Run it in the same window. The golden's
   build removes the stale goldens of the replaced revision when it publishes;
   `tooling_cleanup` offers a golden only once its image is no longer installed, so an in-place
   switch leaves them to the build. After a rollback and re-apply a golden that already matches
   the installed revision is not listed as stale, and `rebuild` is `null`. Without the rebuild the
   next `create` pays the first boot: 381.4 s on a fresh userdata in software mode, in QEMU, one run on
   a Firecracker VM without `/dev/kvm` ([benchmarks.md](benchmarks.md), "Software mode through
   `emu -avd`": "This host's first boot"; GitHub's runner took 243.9 s).

   The throwaway AVD has the default shape, and a golden's key includes the AVD's shape (screen,
   data partition size, hardware keys, `boot.prop`), of which `golden.ini` keeps only a hash. The
   result's `shape` says so: the command covers the default shape only. A farm on a tablet or
   another profile adds its own `-create-avd` flags (`-lcd`, `-profile`, `-cores`, `-memory`) to the command; otherwise the
   build removes the old golden of that image, publishes a default-shaped one, and the farm's next
   `create` still pays a full first boot.
4. **Pre-warm the dyld shared cache (iOS runtimes).** `tooling_apply {platform: "ios"}` builds
   the new runtime's cache after adding it (`prewarm: false` skips it); by hand:
   `xcrun simctl runtime dyld_shared_cache update <runtime id>`. Pass the runtime identifier
   (`com.apple.CoreSimulator.SimRuntime.iOS-26-5`) or its name (`"iOS 26.5"`), not the disk
   image UUID or the build. No sudo is needed. Caches are keyed by the host macOS build, so a
   macOS update invalidates every runtime's: pre-warm them all in the window after one. How long
   a rebuild takes and what it costs on disk is not yet measured.

Not yet measured: how much a pre-warmed cache or a rebuilt golden shortens the first boot and the
settle time of the next device. Until a quiet-host run (`scripts/bench/`, 3 or more rounds) puts
a row in `docs/benchmarks.md`, nothing above claims a speedup.

## Only the OSes a host serves

Every Xcode pairs an SDK with a runtime for iOS, tvOS, watchOS and visionOS, and `tooling_stage {platform: "ios"}` with no
`items` stages every pairing that is missing one. On a host that serves only iPhones and iPads, name what it serves:

- for one call, `os: ["ios"]` (`--os ios`), one or more of `ios`, `tvos`, `watchos` and `visionos`;
- for the host, `SIMEE_APPLE_OSES=ios` (`ios,tvos` for two) in the environment of every simee there. A call's `os` wins over it.

`tooling_stage`, `tooling_inventory`, `tooling_check`, `tooling_setup_plan` and `tooling_setup` read both, and the answer says
`scoped_to` (the OSes) and `scoped_by` (`os` or `SIMEE_APPLE_OSES`). The other OSes' pairings are left out of the inventory's
`mismatches` and the check's counts; what is installed stays in the inventory whatever its OS. An `items` entry or a setup
runtime outside the scope is refused. With neither set, nothing is limited. The desktop's
Tooling pane says when its SDK mismatches are limited. The other methods, such as `tooling_apply` and
`tooling_cleanup`, don't read it.

## A shared runtime cache

A simulator runtime is 4 to 11 GB, and `tooling_stage {platform: "ios"}` can take it from a cache the
whole farm shares before it asks Apple. `cache` (`--cache`), or `SIMEE_RUNTIME_CACHE` on the host, names one of:

- a directory, which simee reads and fills;
- `https://mirror.example/runtimes`, the same files on a web server, read only;
- `s3://bucket/prefix`, the same files in a bucket on AWS or a compatible store (#6014), which simee fills only when asked to.

A cache holds `<os>-<build>/manifest.json` and the disk image it names.

**Filling a bucket.** `simee tooling stage --platform ios ios:24B8118 --cache s3://farm-cache/runtimes --cache-write`
(`cache_write: true`, #6104) stores a runtime this host fetched from Apple's catalog or with `xcodebuild`, and the
other hosts then take it from there. Without the option nothing is written to a bucket. (A directory is always filled; the API's
`cache_write: false` turns that off.)

- The image goes first, in parts of 64 MB that are sent again each on its own, and the manifest last: a manifest in the bucket always has its image.
  The image's name there has the start of its SHA-256, and the manifest is written only where there is none
  (`If-None-Match`), so two hosts that store one build at once leave one good entry. On a store that ignores that condition, the later manifest stays;
  the image it names is whole there too.
- simee never replaces an entry. When the bucket has another image for the build, or one whose size or SHA-256 failed the check when this host
  staged the runtime, `cache_fill` says so and names what to remove. Remove the entry's folder there and stage again. `was_there: true` means that
  the bucket's manifest names this image and the image there has its size; simee doesn't download it to check more.
- When the store refuses the upload, the host has no credentials, or the call is canceled during the upload, the runtime is staged all the same.
  `cache_fill` is then `stored: false` with the `reason` (the CLI prints `not stored in the cache:`). simee removes the unfinished upload
  and its parts, for up to 8 s; what it can't remove, or may have left because the store didn't answer, the `reason` names. A Ctrl-C of the command cancels
  the call on a server (`simee serve`) too. The same command once more, before `tooling apply`, stores the image that is already staged.
- A host that loses its power or its network in the middle can't remove an unfinished upload. Give the bucket a lifecycle rule that ends incomplete multipart
  uploads after a day.
- The role needs `s3:GetObject`, `s3:PutObject` and `s3:AbortMultipartUpload` on the prefix.

**From a runtime that is installed (#6183).** Apple's catalog has no link for a runtime that comes through its MobileAsset
service (iOS 18 and later), and some Xcodes' `xcodebuild -downloadPlatform` installs one without leaving its `.dmg`. When
that happens in a stage that fills a cache, simee stores the installed runtime's own image, and `cache_fill` has
`from: "installed image"`. For a runtime that is already there, without a download:

```bash
simee tooling stage --platform ios ios:23E244 --source installed --cache /srv/runtimes
simee tooling stage --platform ios ios:23E244 --source installed --cache s3://farm-cache/runtimes --cache-write
```

- The installed image is only read. On the volume it is on (APFS) the entry is a clone, which takes no space; elsewhere
  simee checks the free space and copies it. The manifest comes last, and a canceled store leaves no part of an entry:
  a Ctrl-C of any stage that may fill a cache cancels it, on a server too, and with it a download that still runs. What a process that was killed left
  (`*.part`) goes with the next store of that build, once nothing has changed the file for a day. When only the manifest can't be written, the image stays, as another host's
  manifest may name it. A bucket gets it as above.
- The runtime must be `Ready` and have one `.dmg` that nothing changes meanwhile, and where the image has a `Restore.plist` beside it, that must name the
  same build. Otherwise nothing is stored, `reason` says why, and with `--source installed` the item is `failed`.
- An entry whose image has its manifest's size and SHA-256 is left alone (`was_there: true`). In a directory, a damaged one gets a new image and manifest.
- What was tried of taking such an image to another Mac, and what wasn't: [ios-versions.md](ios-versions.md#move-an-installed-runtime).

**Credentials for a bucket.** simee uses `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` (with
`AWS_SESSION_TOKEN` for temporary ones) when they are set. Otherwise it asks the AWS CLI, version 2,
with `aws configure export-credentials --format process`, for up to 30 s, so a profile, a sign-in or
a machine's role works as far as the CLI knows it. simee reads no AWS file, and calls no metadata
endpoint itself unless the host is set to (next). The CLI can't ask you anything then, such as a one-time code: sign in with it first. When simee finds no credentials, the message says what is missing. Each try is signed anew, so a long
download that breaks off goes on where it stopped; when the store answers 400 or 403, simee asks for the credentials once more.

**An EC2 Mac's own role, without the AWS CLI.** Set `SIMEE_RUNTIME_CACHE_CREDENTIALS=instance` on the host (#6184), where
`simee serve` or the command runs. simee then uses the keys in the environment when they are set, and otherwise the role in the
instance's profile, which it asks the instance metadata service for. This holds for reading a bucket, filling one, and an Xcode's `.xip` in one.

- It is a host's setting and not a call's parameter: without it simee sends the metadata service nothing, whatever a call says. Every
  process that may use simee on that host can then read, and with `cache_write` write, what the role can, so keep the role small.
  A value simee doesn't know is an error that names the setting.
- Only version 2 of the service (IMDSv2) is used, at its fixed address `169.254.169.254`, so over IPv4 only, without a proxy. When
  simee runs in a container or a VM on the instance, the instance's metadata hop limit has to allow for it.
- Credentials are kept in memory and replaced 4 minutes before they end, or when the store answers 400 or 403. A long download goes on where
  it stopped, and an upload with its next part.
- What fails is named: no metadata service (the host isn't an EC2 instance, or the service is off), no token (it has version 1 only),
  no role attached, or the role refused. A lookup takes about 5 s at most, the credentials and the region each; on a host that isn't on EC2 it ends after 1 or 2 s. When the store refuses the
  credentials and there are no new ones, the message has both reasons. During a transfer, credentials that have ended are asked for up to three times. The stage then goes on to its next source, as it does without credentials.
- The credentials endpoints of ECS and EKS aren't read.

**Region.** `AWS_REGION`, then `AWS_DEFAULT_REGION`, then `aws configure get region`, then `us-east-1`
when the CLI is missing or names none; a CLI that doesn't answer in time is an error. With
`SIMEE_RUNTIME_CACHE_CREDENTIALS=instance` the instance's own region takes the place of `us-east-1`; when the service doesn't tell it,
that is an error, so set `AWS_REGION` for a store that isn't AWS on a host that isn't an instance.
simee doesn't follow a store's redirect to another region: it says to check the region.
simee knows AWS's addresses in its public regions, GovCloud, China and the European Sovereign Cloud. For another region, such as an isolated one, it asks for
`SIMEE_RUNTIME_CACHE_ENDPOINT` (next).

**A compatible store.** Set `SIMEE_RUNTIME_CACHE_ENDPOINT=https://store.example:9000` on the host. It
is a host's setting and not a call's parameter, so a caller can't choose where signed requests go. It is a scheme, a
host and a port: `https`, or `http` for this host only (reached without a proxy), and no link-local address. The bucket goes in the path there; on AWS it goes in the host name, unless it has a dot.

**What the check covers.** The image must have the size and the SHA-256 the cache's own manifest
gives, because Apple's catalog states no hash. That catches a damaged image or one swapped alone, not someone
who can write to the cache and replaces both files. Give the hosts a read-only role (`s3:GetObject` on the
prefix) and let one trusted job fill the bucket with `--cache-write`.

A 403 can mean that the object isn't there or that the credentials may not read it: S3 answers the same for
both when the role can't list the bucket. The message says both.

simee downloads with the system's `curl`. For a bucket it ignores a `.curlrc`: set a proxy with `HTTPS_PROXY`. A mirror
and Apple's catalog are read with the `.curlrc` as before. Addresses go to curl on its standard input, and messages show them without the query.

A server that stops sending doesn't hold a stage up: under 1 KB/s for a minute, a download ends and is tried again from where it
stopped, up to three times, counted anew after each try that brought 64 MB or more. After that the stage goes on to the next source.
This holds for every source simee downloads from itself. A server that needs more than a minute before the first byte of a file,
such as an archive that restores it first, is passed over the same way, after about four minutes.

**What a stage answers.** `cache` is the cache's address and each item's `source` says what served it. From a bucket the
item also has `object`, `s3://bucket/key`. When the bucket has no entry, refuses the credentials, or holds an image that
fails the check, `native_skipped` says why (the CLI prints it as `not used:`) and `source: auto` goes on to Apple's catalog and then `xcodebuild`;
`source: cache` fails with the same reason. A bad entry is never used and stays in the bucket until someone removes or replaces it there.

**An Xcode from the same place.** `simee tooling xcode install 27.2 --from s3://bucket/xcode/` (or an `https` address of the
`.xip`) downloads Apple's own file from your storage, with the credentials, the region, the endpoint and the retries above, and
installs it once it is checked as Apple's ([ios-versions.md](ios-versions.md#from-a-server-or-a-bucket)). Put the `.xip` there under Apple's name
yourself; simee doesn't upload it. The role needs `s3:GetObject`, and `s3:ListBucket` for simee to find the file in
a folder by its name. Pin its digest in the project's `.simee/tooling.toml` (`xcode_xip_sha256`) or with `--xip-sha256`, so
every host installs the same file.

## Queued boots and the ceiling

Both platforms (#207). Admission ([api.md](api.md#admission)) judges each boot by measured
headroom; two more things are shared by every simee process of one user (a `simee serve`, CLI
calls, `simee mcp`, the desktop): a queue for boots that wait, and an optional ceiling on how many
devices run. They live in that user's state directory, so another user on the same host has a
queue and ceiling of their own.

```sh
# Through a running `simee serve` (or the MCP tools of the same names):
simee call farm_ceiling '{"ceiling": 8}'   # at most 8 devices running on this host; 0 clears it
simee call farm_status                     # the ceiling, devices running, the queue, headroom
```

- **From the CLI.** `simee boot <device> --admission ignore|refuse|wait` and the same on
  `simee boot-many`, with `--admission-timeout <seconds>` for `wait` (default 600); they send the
  API's `admission` and `admission_timeout_s`, and nothing when not given (`ignore`).
- **The queue.** A `boot` or `boot_many` with `admission: "wait"` joins the queue at its end and
  only the head may start: the others wait behind it, first come, first served, whichever process
  they run in, with the boot ahead in their reason (`queue: 1 boot ahead of this one (first: pid
  4242's boot_many of a, b, booting for 31 s)`). The head keeps its place until its boot is over
  (a `boot_many` until its last chunk has booted), so admission judges the next boot with the last
  one's storm already on the host. Inside its turn `boot_many` still boots K at once (above): the
  queue orders callers, it doesn't change K. `admission_timeout_s` counts the time spent behind
  others too. `ignore` and `refuse` don't queue.
- **Sessions in the queue.** `session_open {admission: "wait"}` (#5455) takes a ticket too. One that needs
  the host's room to boot a device waits as a boot does, and the boots behind it wait for it. One whose
  matching devices are all held makes another when the host admits it at one of its looks (#5918; not with `create: never`; a boot queued behind it that finds room lets it look once more before it takes the room itself, which is a look of 2 s and never more than 10 s (#5922)), and meanwhile waits for those devices only: `devices` names them, later sessions leave
  them alone, and no boot waits for it. A free booted device costs the host nothing, so a session gets one
  without waiting for the boots ahead, only for the sessions ahead that wait for the same device.
- **A stuck head.** Only the head's process ending frees its place; there is no age limit. A
  caller that is alive but stuck (a stopped CLI, a wedged boot) holds the queue for as long as its
  call lasts, and the boots behind it time out after `admission_timeout_s`. `farm_status` shows the
  head's `pid` and `waited_s`/`booting_s`: end that process (`kill <pid>`) and the next boot moves
  up at once.
- **The ceiling.** None by default, and then admission is exactly what it was. With one set,
  every admission (`admission_check`, the `admission` of `boot`, `boot_many`, `create` and
  `clone`) counts the devices running on the host (`devices_usage`'s: every simulator and
  emulator, booting ones included, simee's or not; on Linux, the Android devices simee runs) and
  holds a call that would pass it, with `ceiling: …` as the first reason and `admissible` capped
  at the room left. `wait` waits for room, `refuse` fails, `ignore` reports it.
- **Caps beside the ceiling** (#4244). `farm_ceiling` also takes `android`, `ios` and
  `by_form_factor` (`{"tablet": 1}`): at most that many Android devices, iOS devices and devices of
  each form factor (across platforms) running. `android_vcpus` is a budget of vCPUs, not devices:
  the cores the running AVDs asked for, together (the `-cores` an emulator was started with, else
  its AVD's `hw.cpu.ncore`; a boot counts its own `cores`; 4 where nothing says, as `admission_check`
  and `headroom` count). All optional; 0 clears one and a key left out stays.
  Each judges on its own against the same running devices, so an Android cap holds an Android
  boot and says nothing about an iOS one; a call over several caps is held with every reason
  (`cap android: …`, `cap form_factor:tablet: …`) and `admissible` is how many of its devices, in
  the order given, stay within every cap. With none set, nothing changes.
  ```sh
  simee call farm_ceiling '{"ceiling": 8, "android": 4, "ios": 6, "android_vcpus": 16, "by_form_factor": {"tablet": 1}}'
  ```
- **Places** (#5918, #5922). A device being made or started doesn't run yet, so two callers at the same moment would
  both find the last place free. While a ceiling or a cap is set, each `boot`, `boot_many` (a pool's pass too) and `boot
  {companions}` therefore takes a place in `<state dir>/broker/places` before it looks at what runs, and counts the devices of
  the places taken earlier as if they ran, against the ceiling and every cap. `session_open` takes one in the same book, with or
  without a limit set. Of two callers for the last place, the one whose place is first gets it and the other is held, with the
  number of devices on their way in its reason. A device counts once however many places name it, and never against its
  own boot. The place ends when the device has booted or its boot failed, device by device in a `boot_many`; a process that
  exits loses its own. `ignore` takes a place too, and boots past the limit. A boot that waits holds none until it is admitted.
  `create` and `clone` outside a session boot nothing and take none. If the book can't be written, the boot goes on without a
  place and says so on stderr.
- **Boots at once** (#4244). `farm_ceiling`'s `android_boots` and `ios_boots` cap the boots of a
  platform in progress at once, whichever callers they come from; devices already running don't
  count. None by default, and then only the queue and `boot_many`'s K apply. While a cap is set,
  every `boot` and `boot_many` of that platform counts while it boots, in every admission mode:
  with no place free `wait` waits, `refuse` fails and `ignore` reports it and boots anyway
  (`cap ios_boots: …`). A `boot_many` boots no more at once than the places free when it (or its
  next chunk) starts. Waiting boots of a capped platform start beside one that is already booting,
  up to the cap, still in the queue's order. A boot started before the cap was set, or outside
  simee, isn't counted, nor is the one `golden_ensure` does to prepare a golden.
- **`farm_status`**: `ceiling`, `limits` (the host ceiling and each cap: `scope`, `used`, `limit`, `remaining`), `running` and `devices` (each with its CPU, footprint, `lease` (`{owner, session?, expires_in_s, persist}`, null for a free one; `devices` rows have it too) and, on Android, `vcpus`), `queue`
  in order (position, pid, method, devices, `waiting` or `booting`, `waited_s`, `booting_s`) and
  `headroom`: per platform, how many more phones the host admits now booting one at a time,
  ceiling included, the verdict and reasons for one more, and of the devices already running how
  many are `booted`, `held` and `reusable` (free to a session: that many `session_open`s of the
  platform and form factor each take one without a boot, picked as `session_open` picks; null when
  the devices can't be listed; form factors other than phones appear when one is booted); and `recordings`: what the host's
  `recordings/` takes (`bytes`, `kept_bytes`, `quota`, and the `backlog` waiting for the
  transcode with its `ceiling`), with `rings`: the always-on rings of the answering process
  (`devices`, `budget_bytes`, `resident_bytes` and `reserved_bytes`).
- **Rings in admission** (#1049). A device's ring (`record_ring`) holds up to its byte budget in
  memory (48 MiB by default). Admission counts the part not yet held (`reserved_bytes`: each
  budget less what its ring holds now, which the host's free memory already reflects) as memory
  in use, so a farm that arms rings on all its devices admits fewer boots. A ring lives in its
  device's recorder owner, usually `simee serve`; admission and `farm_status` in that process
  see it, and another process's admission doesn't.
- **Where it lives**: `<state dir>/farm` (`$SIMEE_STATE_DIR`, else `~/Library/Application
  Support/simee` on macOS). Each queued boot is a file saying who it is, and a `.lock` file beside
  it held under an exclusive OS file lock for as long as it waits and boots (two files, since a
  Windows lock also keeps everyone else from reading); the kernel drops the lock when its process
  exits, however it exits, so a killed caller's entry is deleted at the next read and blocks
  nobody. The ceiling is the
  file `ceiling`. Without a state directory there is no queue and no ceiling.
- **Not measured yet**: whether the host admits more than four devices at once when headroom
  allows is a device measurement still to run; until then the numbers above (K) are the measured
  ones.

## Keeping the host awake

A farm host sees no keyboard and no display activity, so its idle-sleep policy can suspend it under a
running test. While a device is leased (a session, a warm pool member or an `owner`), streamed or
recorded, one long-lived simee process of the user (`simee serve`, `simee mcp` or the desktop) holds off
idle sleep (#5563): `caffeinate -i -w <pid>` on macOS, `systemd-inhibit --what=idle:sleep` on Linux. The
first use takes it and the last one's end drops it, within 30 and 5 seconds. It ends with its process,
crash or not, and another process that still sees a use takes over.

- The display still sleeps. Closing the lid, an explicit sleep, a shutdown and a low battery still
  happen, and no power setting is changed.
- A device leased by a one-shot CLI call is covered only while such a process runs. A stream or recording
  is covered by the process that makes it.
- `simee call farm_ceiling '{"sleep_hold": "never"}'` leaves sleep to the host, for every simee process
  with this state directory; `auto` (the default) turns it back on.
- `farm_status`'s `sleep_hold` says `setting`, `held`, `since` (Unix seconds) and `pid`, and `error` when
  the host's tool is missing or refused (systemd's policy can deny a service an inhibitor); it is tried
  again a minute later. On macOS, `pmset -g assertions` lists it as `PreventUserIdleSystemSleep`.

## A host service

One file sets a host up, with no environment (#4280):

```toml
# /etc/simee/host.toml
state_dir = "/var/lib/simee"        # and cache_dir, download_dir, run_dir, avd_dir, android_sdk_dir, ios_device_set, xcode_dir, socket, namespace, [ports] emu = "6000-6511"
goldens = ["android-36"]            # `ready` is false while one is missing
lower_memory = "yes"                # Android without KVM: less memory a device, slower app starts (docs/api.md); no, or ask

[ceilings]                          # farm_ceiling
total = 8                           # also android, ios, android_vcpus, android_boots, ios_boots

[[pools]]                           # pool_set; `max` is required
name = "ci"
platform = "android"
candidates = ["ci-1", "ci-2"]
warm_min = 2
max = 2                             # also reset, and [pools.requirements] for devices the pool creates

[sessions]                          # "Session windows" below; seconds
idle_s = 120

[mcp]                               # simee mcp, and simee serve --mcp-http; also toolsets, read_only
http = "127.0.0.1:8377"

[logging]
level = "info"                      # and file, written beside stderr
```

```bash
simee config check                  # says what is wrong with /etc/simee/host.toml, or with the file named
sudo simee service install --systemd --user simee --command mcp     # macOS: --launchd
simee config apply                  # after an edit; or systemctl reload simee-mcp
simee ready                         # {"ready": true, "reasons": [], "capacity": {...}}
```

#### Session windows

When a broker session is released (docs/design/session-broker.md "When a session is released"), in whole seconds, as
`simee serve --session-windows idle_s=60,owner_gone_s=20` (also `simee mcp`), `SIMEE_SESSION_WINDOWS` with the same text, or
the keys of `[sessions]` in the host config. The flag wins over the variable and that over the file, each as a whole.

| Key | Default | What |
| --- | --- | --- |
| `heartbeat_s` | 2 | How often a client is told to heartbeat (`liveness.heartbeat_s`); `simee mcp` does |
| `owner_gone_s` | 8 | Without a heartbeat for this long, the client is gone; the release follows within a 2 s scan |
| `idle_s` | 120 | From the end of the last call |
| `max_idle_s` | 3600 | The longest `idle_s` a one-shot CLI session may ask for |
| `min_owner_gone_s`, `min_idle_s` | 4, 10 | The shortest a session may ask for with `owner_gone_s` and `idle_s` |

At most 3600 each; a running server keeps the windows it started with.

- **`--config PATH`** on `simee serve` and `simee mcp` reads the file. A flag or an environment
  variable wins over it. The pools and ceilings are applied before the server answers, and again at
  each SIGHUP (not on Windows, which has none).
- **`simee config apply`** does the same from the command line. Run it as the service's user: it writes to the
  state directory. Applying again changes nothing. A pool or cap that an earlier apply made and the file no
  longer names is removed; one made by hand stays, under `kept`. A pool with a device leased or in
  a session is not deleted: it is named under `failed`, and a running server tries again after 2 s, then less often, down to every 30 s. `restart` names the
  changed settings that wait for the next start: `namespace`, the directories (`state_dir` and the others), `socket`, `ports`, `mcp` and `logging`.
- **One service for the socket and MCP**: `simee service install ... -- --mcp-http` runs `simee serve` with an MCP
  listener at the file's `mcp.http` ([mcp.md](mcp.md#one-process-for-the-socket-and-mcp)).
- **Goldens** are not built by an apply: build them with `golden_ensure` (iOS) or by creating an AVD of the
  image with `emu -create-avd NAME -sysdir DIR` (Android; `simee create` makes none), as the service's user and with the file's `avd_dir`. The file names an iOS golden by its simulator's name or UDID, an Android one by its image
  (`android-36`, `system-images;android-36;default;x86_64`) or its own name.
- **Pools stay warm by themselves**: `simee serve` and `simee mcp` run `pool_run` every 30 s while a pool
  exists. Several servers can run at once; each pool's lock lets one work on it.
- **`simee service install`** writes `/Library/LaunchDaemons/dev.simee.<command>.plist` or
  `/etc/systemd/system/simee-<command>.service` and starts it; `uninstall` stops and removes it. Both need root,
  and simee never calls sudo. `--dry-run` prints the unit, and `--root DIR` writes it into an image. The
  service runs as `--user`, by default whoever ran sudo, never root unless named. It starts at boot
  and again 5 s after it dies. The emulators it started run on without it, and leases and sessions are on disk.
  On macOS its output goes to `/var/log/simee-<command>.log`, which `install` makes for that account and `uninstall`
  leaves there. With `--root`, make the file yourself: without it launchd doesn't start the service (exit code 78). launchd
  waits at most 60 s for the server to stop (macOS 26), whatever the plist asks for.
- **`ready`** (`simee ready`, and `GET /readyz` of `simee mcp --http`: [mcp.md](mcp.md#over-http)) is true while
  every platform the pools use can run devices, the goldens are there, each pool has `warm_min`
  members booted, and a session would find room under the ceiling or a running device nobody holds.
  `capacity` counts neither the per-form-factor caps nor the host's load: `admission_check` does.

`scripts/ci/service-host.sh` checks all of this on Linux: a unit and one file, `/readyz` while a golden is missing and while
the ceiling is full, and a session that goes on after the server is killed. `service-host-mac.sh` checks the LaunchDaemon the same way, with a simulator.

Set `mcp.http` in the file for `--command mcp`: without it `simee mcp` speaks on stdin, which a service
doesn't have. Its other HTTP flags (TLS, `--token-file`) follow `--`, with `--http` beside them.

## A machine that is taken away

A spot instance gets about two minutes' notice, a power cut none. No EC2 instance was measured for this
section: what it says was tested on Linux machines with KVM, where the notice came from a stand-in for the
metadata service and the power cut was a disk cut off from its machine. Shutting everything down was tested with up to 8
devices at once.

### Shut everything down in time

```bash
simee shutdown --all                        # every running device at once, 90 s at most
simee shutdown --all --force --within 60    # also those in a session, with a lease, or on the stock emulator
```

It prints a line per device: stopped, left running and why, or not down yet. Nothing is killed. If a device isn't down at
the limit, the command exits with an error and the device goes on stopping. Each Android device first writes its files
to its disks, for at most 5 s (`--no-sync` skips that). A setting Android hasn't written out yet can still be lost: it writes
them a moment after they change.

A running server boots its pools' warm devices again within 30 s, so stop the server first.

### On notice, with systemd

`packaging/systemd` has an example for a server installed with `simee service install`:

- `simee-devices.service` runs `simee shutdown --all --force` when it is stopped. It stops after the server, also when the
  machine shuts down in the ordinary way.
- `simee-spot.service` runs `simee-spot-watch`, which asks the EC2 instance metadata every 5 s whether the instance will be
  taken away, and then stops the server and the devices. simee itself never talks to the metadata service.

Set `User=` in `simee-devices.service` to the user the devices run as, and the path of `simee`. If the devices were
started with a `HOME`, `ANDROID_AVD_HOME` or `SIMEE_*` directory of their own, give the unit the same with `Environment=`: it
finds no device otherwise. Then:

```bash
sudo install -m 755 packaging/systemd/simee-spot-watch /usr/local/bin/
sudo install -m 644 packaging/systemd/simee-devices.service packaging/systemd/simee-spot.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now simee-devices.service simee-spot.service
```

A device that must run elsewhere afterwards needs its AVD directory on a volume that outlives the instance.

### With no notice

| What ends | Default (`-disk-cache auto`) | `-disk-cache unsafe` |
|---|---|---|
| `emu` alone (a crash, `SIGKILL`) | Files the guest had synced are kept | The same |
| The host (a power cut, an instance taken away) | Files the guest had synced are kept | **Anything written since the device booted can be lost or damaged**, older settings included |

By default the device boots again in both cases (tested by `scripts/ci/hard-kill.sh` on Linux and `scripts/mac-power-cut.sh` on a Mac).
With `unsafe`, a device can be too damaged to boot after the host went: 1 of 15 cuts did that in a test on Linux, 20 of 24 on a Mac. A device whose first boot hadn't finished when the host went starts it over.
With `unsafe` a guest's `fsync` ends in the host's memory and the disks reach the drive when the device stops, which suits devices
you throw away on a host with a slow disk: start `emu` with `-disk-cache unsafe`, or set `SIMEE_DISK_CACHE=unsafe` for the devices
simee boots.

## Metrics (`--metrics`)

`simee serve --metrics [ADDR]` and `simee mcp --metrics [ADDR]` (with or without `--http`) serve
OpenMetrics text on `GET /metrics`. It is off by default. ADDR must be a loopback `HOST:PORT`
(a bare `--metrics` is `127.0.0.1:9464`); any other address is refused. Labels are the API method and
the error code, never a device or app id; a method name the table doesn't have is `unknown`.

| Family | Type | Labels | Status |
|---|---|---|---|
| `simee_up` | gauge | none | served |
| `simee_calls_total` | counter | `method`, `code` (`ok`, or the `error_detail` code, #4279) | served |
| `simee_call_seconds` | histogram | `method` | served |
| `simee_devices` | gauge | `platform`, `state` (`booted`, `parked`, `shutdown`; a device still booting is `booted`) | served |
| `simee_boot_seconds` | histogram | `platform`, `kind` (`cold`, `warm`, `clone`, `unpark`) | served |
| `simee_leases_active` | gauge | none | served |
| `simee_sessions` | gauge | `state` (`open`, `closed`, `failed`: the sessions on record) | served |
| `simee_pool_warm` | gauge | `pool` (members warm and unassigned) | served |
| `simee_ceiling` | gauge | `platform` (`all`, the host-wide ceiling, `android` or `ios`, its cap); absent while unset | served |
| `simee_admission_refusals_total` | counter | `code` (the `error_detail` codes of class `capacity`) | served |
| `simee_host_cpu_busy` | gauge | none; 0 to 1 over the time since the last scrape (macOS, Linux) | served |
| `simee_host_mem_free_bytes` | gauge | none (macOS: the kernel's free percentage of the total) | served |

Calls are counted from the moment the endpoint starts, in the process that runs them: a `simee call`
that forwards to `simee serve` counts in the server.

Gauges are read as a scrape comes, from simee's state files, the AVD home, the iOS device set a call
without `set` uses, the process table and the host's counters: a scrape starts no process and asks no
device. What can't be read is left out.

A boot counts once it worked, without its wait for admission: `clone` in a `boot_many` with
`clone_from`, `cold` for a device's first boot (or one with `wipe_data`), else `warm`. `unpark` is the
time to resume a parked device, by `unpark` or by a call that needed it. A device `boot_many` gave up
on while it waited for admission is in that call's result, not in `simee_admission_refusals_total`.

## Mapping AutoMobile's daemon settings

How each AutoMobile daemon environment variable, the isolation suffix and the token file map to simee,
read statically from AutoMobile commit `db8e959e07` and simee at the commit
of the porting-map change. Status: `covered`, `partial` or `gap` (with the issue). Companion to the call
map in [automobile-tool-matrix.md](automobile-tool-matrix.md#porting-map-automobiles-platform-calls-to-simee-methods).

How AutoMobile derives the isolation suffix (src/daemon/wire/constants.ts:37-56, 74-90, 115-126): there is no
per-job id. A non-blank `AUTOMOBILE_AUX_SOCKET_DIR` is resolved against the daemon launch directory, hashed with
SHA-256, and the first 10 hex digits become the suffix `-<hash>`. The control socket, PID, lock and token files
become `/tmp/auto-mobile-daemon-<uid>-<hash>.{sock,pid,lock,token}` (unsuffixed when the variable is unset; the
Windows token is `%LOCALAPPDATA%\auto-mobile\daemon-<hash>.token`). An explicit `AUTOMOBILE_DAEMON_{SOCKET,PID_FILE,LOCK_FILE,TOKEN_FILE}_PATH`
beats the derived name. A per-CI-job suffix is therefore "give each job its own aux socket dir".
Legacy `AUTO_MOBILE_*` spellings exist for most variables and are not listed separately.

simee has no derived suffix. Isolation is set per piece: `SIMEE_STATE_DIR` (tokens, audit log, farm queue and
ceiling, parked ledgers, perf store, CA, goldens, auto-start record), `SIMEE_SOCKET` (the `simee serve` socket;
its default is `$SIMEE_STATE_DIR/simee.sock` when that is set (#4204), else `$TMPDIR/simee.sock`),
`SIMEE_EMU_PORTS` (Android console ports) and `SIMEE_IOS_DEVICE_SET` (the iOS device set). A client that
forwards to a server must have the same `SIMEE_*` environment as the server (docs/api.md "Handshake"), except
`SIMEE_SOCKET`, `SIMEE_IN_PROCESS`, `SIMEE_REQUIRE_SERVER`, `SIMEE_AUTOSTART`, `SIMEE_VERBOSE`.

How the repo's harness sets AutoMobile's side (scripts/automobile-daemon.sh `am_daemon_up`): it exports
`AUTOMOBILE_{DATA_DIR,LOG_DIR,DB_DIR,COORDINATION_DIR,ADB_SERVER_COORDINATION_DIR,AUX_SOCKET_DIR,DAEMON_SOCKET_PATH,DAEMON_PID_FILE_PATH,DAEMON_LOCK_FILE_PATH,DAEMON_TOKEN_FILE_PATH,DAEMON_LAUNCH_LOG_PATH,DAEMON_LAUNCHER_PID,PRIVATE_DAEMON_ORPHAN_IDLE_MS,APPEARANCE_SYNC,PROJECT_ROOT}`
under one temp root and starts `--daemon start --plan-execution-lock-scope session`. Nothing there configures simee:
simee devices are reached by serial/UDID and by whatever `simee serve` or `simee mcp` the caller started.

One simee server is isolated per job with `SIMEE_NAMESPACE=<name>` (or `--namespace`, #4243), which derives the four
settings below from the name; or by setting `SIMEE_SOCKET`, `SIMEE_STATE_DIR`, `SIMEE_EMU_PORTS` and
`SIMEE_IOS_DEVICE_SET` together. `simee --state-dir DIR` is `SIMEE_STATE_DIR` as a flag; it moves the default socket to `DIR/simee.sock` and is refused
in a namespace.

Namespaces: a name is 1 to 64 letters, digits, `.`, `_` or `-`. With hash = the first 10 hex digits of its SHA-256, the
socket is `$TMPDIR/simee-<hash>.sock` (under `/tmp` when `$TMPDIR` would push it past 103 bytes, so a deep state directory
never matters), the state directory `<user state dir>/namespaces/<name>` (else `$TMPDIR/simee-<hash>`), the iOS device
set `<state dir>/ios-set.noindex` (made by the first `create` or iOS `session_open`; see below), and the console ports a block of 16 (eight emulators) from the pool 6000-6511, clear of
stock's 5554-5682. The block starts at a stable hash of the name and moves on to the next when another live namespace
holds it; claims are files in `$TMPDIR/simee-ns/`, held while that namespace's socket exists or for ten minutes. Each
of `SIMEE_SOCKET`, `SIMEE_STATE_DIR`, `SIMEE_IOS_DEVICE_SET` and `SIMEE_EMU_PORTS` still overrides its part. The CLI
runs itself again with the derived environment, so `serve`, `mcp` and every command agree, and `doctor` prints the
resolved values. The guard: with a namespace or `SIMEE_STATE_DIR` set, a command that would reach the shared
`$TMPDIR/simee.sock` (named with `SIMEE_SOCKET` or `--socket`: the default is the state directory's own; a server answers there, or auto-start would start one; `serve` always) is refused unless
`--allow-shared` or `SIMEE_ALLOW_SHARED=1`. Not yet: the pool is fixed, ports are claimed only by `simee`'s own CLI (an
`emu` started by hand in the range isn't seen), and the guard is not applied on Windows pipes.

A namespace's iOS device set is named `.noindex` so that Spotlight skips it (#6026). simee called it `ios-set` before,
and one that is there stays in use under that name: simee never renames it, since the simulator service may have it open.
With both there, simee uses the one that has devices, and `ios-set.noindex` when neither or both do. Both do only when
an older simee and a newer one created devices in turn; each command then names the other set on stderr, `doctor` lists
it as `another set`, and `--set <state dir>/ios-set` reaches its devices. Sessions and pools look after their devices in whichever set they are in. `SIMEE_IOS_DEVICE_SET` overrides all of this. To
move an old set out of the index, delete its devices, then remove the `ios-set` directory (an empty one stays in use):
the next `create` makes `ios-set.noindex`.

Until the set is made, `devices` (`simee list`) answers with no simulators, `runtimes` and `device_types` with what the
host has, and `farm_status` with no reusable ones; none of them makes the directory (#6025). A call that needs a simulator
says that the set doesn't exist.

| AutoMobile setting (env var / file / default, source file:line) | what it does | simee equivalent | Status | Issue |
| --- | --- | --- | --- | --- |
| `AUTOMOBILE_AUX_SOCKET_DIR`; default `~/.auto-mobile` (envDaemon.ts:271, SocketServerTypes.ts:87-97, constants.ts:48-56) | Directory of the auxiliary stream and push sockets; a non-blank value also adds the `-<hash>` suffix to the control socket, PID, lock and token names, so a private daemon never touches the resident one | `SIMEE_NAMESPACE=<name>` / `--namespace` derives the socket (`$TMPDIR/simee-<hash10>.sock`, under `/tmp` when too long), state directory, console ports and iOS device set (see "Namespaces" above); or set `SIMEE_SOCKET`, `SIMEE_STATE_DIR`, `SIMEE_EMU_PORTS`, `SIMEE_IOS_DEVICE_SET` one by one. Without a namespace the socket default is `$SIMEE_STATE_DIR/simee.sock` when that is set (#4204), else `$TMPDIR/simee.sock`, and a path over 103 bytes (macOS) / 107 (Linux) is refused. Aux sockets: none, simee has no separate stream sockets for the API (streams ride the same connection or the MCP transport); an Android AVD's own `<avd>/simee/display.sock` follows the AVD | covered | #4243 |
| Derived isolation suffix `-<sha256(aux dir)[0:10]>` (constants.ts:37-56, 74-90) | Names a private daemon's state files with no extra setting | `SIMEE_NAMESPACE`: the suffix is the first 10 hex digits of the name's SHA-256, in the socket name; the state directory, device set and ports follow the name (the PID, lock and token files stay in the state directory, which is per namespace). Without a namespace the caller picks the paths (`docs/design/session-broker.md` "Migration": a per-CI-job suffix maps to `SIMEE_STATE_DIR`, one broker, queue and ceiling per state directory) | covered | #4243 |
| `AUTOMOBILE_DAEMON_SOCKET_PATH`; default `/tmp/auto-mobile-daemon-<uid>.sock` (envDaemon.ts:277, constants.ts:208-210) | Control socket path (JSON-lines, MCP forwarding) | `SIMEE_SOCKET` for server and clients, or `simee serve --socket PATH` / `simee call --socket PATH`. Default `$SIMEE_STATE_DIR/simee.sock` when set, else `$TMPDIR/simee.sock`; Windows `\\.\pipe\simee-<sid>` or a pipe name. Stale socket file replaced when nothing listens (docs/api.md Transport) | covered | - |
| `AUTOMOBILE_DAEMON_PID_FILE_PATH`; default `/tmp/auto-mobile-daemon-<uid>.pid` (envDaemon.ts:284, constants.ts:217-222) | PID record (JSON with pid, port, sockets, version, launch-log owner) that clients and the retention sweep read | `simee mcp --http --pid-file PATH` writes `{pid, addr, url, version, token_file, state_dir}` (the bound address) once listening and removes it on exit (docs/mcp.md "Private daemon"), and `simee serve --pid-file PATH` writes `{pid, version, build, socket, state_dir}` (docs/api.md "Private server"). Liveness is the socket answering the `identity` handshake. An auto-started server is also recorded at `<state dir>/serve/autostart.pid` | covered | #3537, #5463 |
| `AUTOMOBILE_DAEMON_LOCK_FILE_PATH`; default `/tmp/auto-mobile-daemon-<uid>.lock` (envDaemon.ts:291, constants.ts:229) | Serializes concurrent daemon starts (thundering herd between proxies) | Auto-start takes `<state dir>/serve/autostart.lock` while starting, fixed name (`SIMEE_AUTOSTART=1`, docs/api.md "Auto-start"). A second `simee serve` on a live socket does not replace it | partial | unfiled |
| `AUTOMOBILE_DAEMON_TOKEN_FILE_PATH`; default `/tmp/auto-mobile-daemon-<uid>[-hash].token` (Windows: `%LOCALAPPDATA%\auto-mobile\`) (envDaemon.ts:298, constants.ts:80-90, daemonHttpToken.ts:160-166 mode 0700 dir / 0600 file) | File holding the daemon's HTTP bearer token, written by the daemon and read by clients | `simee mcp --http --token-file PATH`; default `mcp-token` in the state directory (`SIMEE_STATE_DIR`), created with a random token on first run and reused; one token per line, so tokens rotate by rewriting the file (crates/sim-mcp/src/http.rs:61, 199). `--no-auth` for loopback only. The `simee serve` socket has no token (unix permissions; Windows pipe ACL) | covered | - |
| `AUTOMOBILE_DAEMON_HTTP_TOKEN` (client override; envDaemon.ts:304, daemonHttpToken.ts:314-326) | Token a client sends instead of reading the token file | Client side lives in the MCP client's config: `simee mcp install <client> --http --token-env VAR` writes `Bearer ${VAR}` in each client's syntax (docs/mcp.md; the harness-neutral convention is `SIMEE_MCP_TOKEN`, which simee itself does not read) | covered | - |
| HTTP port: `DEFAULT_DAEMON_PORT` 3000, scan range 3000-3010, `--port`, `--host`, `--strict-port` (constants.ts:130, 193-194, daemonPort.ts:12-35) | Port of the daemon's internal HTTP/MCP endpoint, with a fallback scan to the next free port | `simee mcp --http [ADDR]`, default `127.0.0.1:8377`, endpoint `/mcp`, bearer token required off by `--no-auth`; non-loopback needs TLS (`--tls-cert/--tls-key`, `--tls-self-signed`) or `--insecure-remote`; OAuth resource server flags. `simee mcp --http HOST:FIRST-LAST` (at most 64 ports) binds the first free port, as the scan does; only a busy port moves on, and the bound address is the stderr line `simee mcp: listening on http://127.0.0.1:8379/mcp` (crates/sim-mcp/src/http.rs `bind_first_free`). A single `HOST:PORT` with a busy port is still an error, like `--strict-port`; no default range | covered | - |
| `AUTOMOBILE_MCP_MODERN_ERA`; default off (envDaemon.ts:186) | Serves MCP 2026-07-28 envelope requests on the HTTP endpoint | none needed: `simee mcp` serves 2026-07-28 and the three earlier revisions with no switch (docs/mcp.md Protocol) | covered | - |
| `AUTOMOBILE_DATA_DIR`; default `~/.auto-mobile` (envDaemon.ts:6, tempDir.ts:53) | Base directory of the daemon's private state (logs, db, caches); relative paths resolve against the launch directory | `SIMEE_STATE_DIR`; default `~/Library/Application Support/simee` (macOS), `%LOCALAPPDATA%\simee` (Windows), `$XDG_STATE_HOME/simee` or `~/.local/state/simee` (crates/sim-core/src/state_dir.rs:19-47). In-process override `use_state_dir` for tests | covered | - |
| `AUTOMOBILE_COORDINATION_DIR`; default `~/.auto-mobile`, must be absolute (envDaemon.ts:13, tempDir.ts:148-163) | Root of state every cooperating daemon shares on purpose (CtrlProxy bundle cache, entitlements, forward leases), deliberately NOT moved by `AUTOMOBILE_DATA_DIR` | none separate: the farm queue, ceiling and (designed) broker store all live under `SIMEE_STATE_DIR` (docs/farm.md "Queued boots and the ceiling"). Two jobs that must share a queue must share a state directory, and then also share the token, audit log and parked ledgers; there is no private-state-but-shared-queue split | partial | unfiled |
| `AUTOMOBILE_ADB_SERVER_COORDINATION_DIR`; default `~/.auto-mobile/adb-servers` (envDaemon.ts:32, tempDir.ts:203-228, used by foreignDeviceOwnership.ts, sharedBootAdmissionGates.ts, sqliteBindingRegistry.ts) | Root of per-ADB-server claims (device claims, boot admissions, emulator port reservations, session bindings) shared by all daemons on one adb server | none: simee keeps no per-adb-server claims. Device ownership is `device_lease {device, action, owner, ttl_s}` (docs/api.md "Device leases and ordering"): another owner's mutating calls on a leased device are refused with `device_owned_by_other`, in the server process only (a restart clears leases). Host boots go through the farm queue; Android console ports are partitioned with `SIMEE_EMU_PORTS` | partial | #2461 |
| Ambient `ADB_SERVER_SOCKET`, `ANDROID_ADB_SERVER_ADDRESS`, `ANDROID_ADB_SERVER_PORT` (env.ts:230-247, adbServerScope.ts:21-37) | Identify the adb server so daemons on one server share claims | The stock path runs the `adb` binary, which reads these itself. The native path (`SIMEE_ADB=auto|native|binary`, crates/sim-android/src/adb.rs:8-11) needs no adb server. emu announces itself only to `127.0.0.1:$ANDROID_ADB_SERVER_PORT` (default 5037), ignoring `ADB_SERVER_SOCKET` and the address (crates/emu-vmm/src/pipe/adb.rs:195-203). No claims are keyed by server | partial | unfiled |
| `AUTOMOBILE_MANAGED_ADB_SERVER` (envDevices.ts:173; AdbServerLifecycle.ts:19-25) | When 1/true the daemon runs `adb kill-server` at shutdown | none: simee never starts or stops an adb server (it only tells the user to run `adb start-server`, emu-container/src/launch.rs:111) | gap | unfiled |
| `AUTOMOBILE_EMULATOR_EXCLUDED_CONSOLE_PORTS` (envDevices.ts:192; EmulatorPortReservations.ts) | Console ports AutoMobile must not use | `SIMEE_EMU_PORTS=<first>-<last>`: boots take the lowest free even port inside the range, a full range is refused, explicit `emu -port N` wins (docs/farm.md "Console-port range"). Positive range instead of an exclusion list | covered | - |
| `AUTOMOBILE_EMULATOR_NETSIM_ISOLATION` (envMedia.ts:161) | Gives each launched emulator a private netsimd so BLE peripherals are invisible to other sessions | `emu -bt-netsim GROUP`, `SIMEE_BT_NETSIM=GROUP` or a `bt-netsim` link: devices in one group see each other, separate groups do not. `SIMEE_NETSIMD` names the binary. Opt in per group, not a per-emulator private daemon | partial | unfiled |
| `AUTOMOBILE_LOG_DIR`; default `<data dir>/logs` (envMedia.ts:50, tempDir.ts:78-92) | Daemon and client log directory | `--log-dir DIR` on `simee serve` and `simee mcp`, or `SIMEE_LOG_DIR`: the directory of the log file (`simee-serve.log`, `simee-mcp.log`) and of an auto-started server's `serve.log` (for that one, `simee --log-dir DIR --autostart <command>`, or `SIMEE_LOG_DIR` on the command). Default `<state dir>/serve`. The MCP audit log is still `SIMEE_MCP_AUDIT_DIR` (or `--audit-log PATH`, `--no-audit-log`), else the state directory | covered | #4242 |
| `AUTOMOBILE_LOG_FORMAT`, `AUTOMOBILE_LOG_SINK`, `AUTOMOBILE_LOG_LEVEL` (envMedia.ts:273, 281, 289) | Log serialization (text/json), destination (file/stderr/both), threshold | `--log-format text\|json`, `--log-sink stderr\|file\|both`, `--log-level` (a level or `RUST_LOG`-style directives such as `warn,sim_mcp=debug`) on `simee serve` and `simee mcp`, or `SIMEE_LOG_FORMAT`, `SIMEE_LOG_SINK`, `SIMEE_LOG_LEVEL`. A JSON line has `time`, `level`, `target`, `message`, and an API call's line adds `method`, `device`, `session` or `lease` (from the call's `owner`), `code` and `elapsed_ms`: a failed call is a warning, its start and success are at `debug`. With any of these set, a heartbeat line every 30 s has `in_flight` and `oldest_ms` ([mcp.md](mcp.md)). Text, stderr and `info` are the default. Client chatter stays `--verbose` / `SIMEE_VERBOSE=1` | covered | #4242 |
| `AUTOMOBILE_DAEMON_LAUNCH_LOG_PATH` (envMedia.ts:399, constants.ts:236) | Launch-capture log inherited from the manager and published in the PID record | none: no manager child process. Auto-start's `serve.log` is the nearest thing and is `serve.log` in the log directory (#4242) | gap | #4242 |
| `AUTOMOBILE_DAEMON_LAUNCH_CWD`, `AUTOMOBILE_DAEMON_LAUNCH_NONCE`, `AUTOMOBILE_DAEMON_LAUNCH_CHECKOUT_VERSION`, `AUTOMOBILE_DAEMON_LIVE_ACCEPTANCE_STARTUP_SECRET` (envDaemon.ts:211, 449, 456, 264; all manager-injected, internal) | Manager to child hand-off: working directory for relative paths, per-launch nonce that readiness must match, checkout version, startup secret | none: simee has no manager-spawned daemon. Auto-start launches `simee serve --socket <path>` itself with working directory `/` and the caller's environment, and accepts it only if the `identity` handshake (same build, executable, environment) matches | covered | - |
| `AUTOMOBILE_DB_PATH`, `AUTOMOBILE_DB_DIR`; default `~/.auto-mobile/auto-mobile.db` (envDaemon.ts:97, 104, database.ts:156-185) | The daemon's SQLite database (sessions, claims, receipts, navigation graph) | none yet: simee has no SQLite store today (state is files and JSON under `SIMEE_STATE_DIR`; perf store under `SIMEE_PERF_DIR` or `<state dir>/perf`). Designed: `<state dir>/broker/broker.db` | gap | #2461 |
| `AUTOMOBILE_MIGRATIONS_DIR`, `AUTOMOBILE_MIGRATION_RECOVERY`, `AUTOMOBILE_MIGRATION_LOCK_TIMEOUT_MS`, `AUTOMOBILE_ALLOW_IN_MEMORY_DB`, `AUTOMOBILE_UNIT_TEST_ISOLATED_DATA_DIR` (envDaemon.ts:111, 118, 125, 133, 166) | Migration source, recovery policy, lock wait, test-only in-memory DB and real-data-dir guard | none yet: the design has versioned schema (`min_reader`, `min_writer`), a bundled SQLite and a busy timeout, with no env switches (design "Storage", "Schema versions") | gap | #2461 |
| `AUTOMOBILE_PRIVATE_DAEMON_ORPHAN_IDLE_MS`; default 900000 (envDaemon.ts:39, privateDaemonOrphanWatchdog.ts:62-65) | A private daemon whose launcher exited, with no clients or sessions for this long, shuts itself down; also shuts down when its control socket file is removed | `simee mcp --http --launcher-pid PID --orphan-idle SECS` (default 900): once the launcher is gone and no MCP session has been open for the window, it drains and exits as SIGTERM does; removing the `--pid-file` ends it at once (docs/mcp.md "Private daemon", crates/sim-mcp/src/daemon.rs). `simee serve` takes the same flags and counts its connections | covered | #3537, #5463 |
| `AUTOMOBILE_DAEMON_LAUNCHER_PID` (envDaemon.ts:443, privateDaemonOrphanWatchdog.ts:76-80) | PID of the launching shell; the watchdog treats the daemon as orphaned when it dies | `--launcher-pid PID` on `simee mcp --http` and `simee serve`, checked every second with `kill(pid, 0)`. Unix only: refused on Windows | partial | #3537 |
| `AUTOMOBILE_HARNESS_PRIVATE_DAEMON`; 1 arms, 0 opts out (envDaemon.ts:463, privateDaemonOrphanWatchdog.ts:84-117) | Marks a daemon as a harness-private one, or infers it from an explicit socket path plus an aux dir | none needed: passing `--launcher-pid` (or `--pid-file`) is the arming; with neither flag the server runs until signaled. No inference from a socket path | covered | - |
| `AUTOMOBILE_ALLOW_SHARED_DAEMON_NAMESPACE` and `--allow-shared-namespace` (envDaemon.ts:499, sharedNamespaceGuard.ts:1-90) | Lifecycle commands refuse to act on the resident daemon when `AUTOMOBILE_DATA_DIR`/`DB_DIR`/`DB_PATH` is set but no private socket namespace is | with `SIMEE_NAMESPACE` or `SIMEE_STATE_DIR` set, a command that would reach the shared `$TMPDIR/simee.sock` server (by `SIMEE_SOCKET` or `--socket`; the default is private to the state directory) is refused unless `--allow-shared` or `SIMEE_ALLOW_SHARED=1` (not on Windows pipes). `SIMEE_REQUIRE_SERVER=1` and `--verbose` only report where a command ran | covered | #4243 |
| `AUTOMOBILE_SESSION_BROKER_CONFIG`; default unset, broker disabled (envDaemon.ts:20, daemon.ts:209, hostConfig.ts:9, EmulatorPortReservations.ts:44) | Operator JSON file that enables the session broker with capacity limits and device defaults | State, not an env var: `broker_config` and `pool_set` methods, with `simee broker import-config <file>` to convert AutoMobile's JSON (docs/design/session-broker.md "Migration"). Partly built: `pool_set` and `pool_delete` write each pool (#2466, #3572; `requirements` and `reset` on a pool are not yet settings), `pool_run` runs the pool runner, and `session_open`, `session_close` and `sessions` are in `METHODS` (#3434). There is no `broker_config` method and no `simee broker import-config` yet, so capacity limits and device defaults are not one operator file | partial | #2465 |
| `AUTOMOBILE_SESSION_CONFIG` and `--session-config <json\|path>` (envDaemon.ts:26, parseArgs.ts:561-577) | Session configuration document read by the CLI | `session_open` (`requirements` {platform, form_factor?, sub_platform?, hardware?, os?, apps?, state?}, `provider?`; docs/api.md, docs/design/session-broker.md "Session"), then `simee mcp --session <id>`. `from_automobile_v1`, which takes AutoMobile's document as is, is not built (docs/design/session-broker.md lists `pool` and `bind` as not yet) | partial | #2465 |
| Sessions: `AUTOMOBILE_DEVICE_POOL_MATCHING` (LATEST/RANDOM/MINIMUM), `AUTOMOBILE_DEVICE_POOL_AUTOLOCK`, `AUTOMOBILE_DEVICE_POOL_TIMEOUT` (envDaemon.ts:421, 428, 435) | Device selection policy, require an acquired session UUID and auto-release on idle, autolock idle seconds | Requirements and pool matching in `session_open`, pools via `pool_*`, leases with `ttl` and `device_lease_renew`. `session_open` matches a device to `requirements` and takes its lease; `pool_set`, `pool_delete` and `pool_run` manage pools; `device_lease` with `action: renew` extends a lease's `ttl_s`; `session_close` resets the device and releases the lease; `sessions` lists them. No `LATEST`/`RANDOM`/`MINIMUM` matching setting, no autolock or pool timeout setting yet; a device addressed by serial/UDID is still open to any process unless it holds a lease | partial | #2465 |
| Session liveness: `AUTOMOBILE_SESSION_HEARTBEAT_TIMEOUT_MS`, `_HEARTBEAT_INITIAL_GRACE_MS`, `_HEARTBEAT_CHECK_INTERVAL_MS`, `AUTOMOBILE_SESSION_IDLE_TIMEOUT_MS`, `AUTOMOBILE_SESSION_PRE_FIRST_HEARTBEAT_GRACE_MS`, `AUTOMOBILE_CLI_SESSION_IDLE_TIMEOUT_MS` (envDaemon.ts:350, 358, 366, 374, 382, 335) | When the daemon considers a session's owner gone and frees its devices | A session has AutoMobile's default rules (docs/design/session-broker.md "When a session is released"): `session_heartbeat` every 2 s, released about 10 s after the last one or 2 minutes after its last call, never during one; a one-shot CLI session asks for up to 60 minutes with `idle_s`. The windows are settings (#5462, "Session windows"): `--session-windows`, `SIMEE_SESSION_WINDOWS` or `[sessions]` in the host config, and shorter per session with `idle_s` and `owner_gone_s`. The scan every 2 s and the first heartbeat's grace (the same `owner_gone_s`, from the open) aren't. A `device_lease` without a session ends at its `ttl_s`, or with its socket connection unless `persist` | partial | #2461 |
| `AUTOMOBILE_DEVICE_RECOVERY_ON_LOSS`, `_MAX_ATTEMPTS`, `_WINDOW_MS` (envDaemon.ts:398, 405, 413) | Restart a session's device when it is lost, within a rolling budget | the policy `{on_loss, max_attempts}` (strict 1 to 10, default 2) and each AVD's restart budget over a rolling window (15 minutes by default) are built as pure logic in `sim_core::broker` (`restart_budget.rs`, #3571, part of #2466), and `sessions` reports a lost device as a failed session. Not yet: a session or pool setting that turns recovery on, and no env var; a call on a lost device is still a failed call | partial | #2466 |
| `AUTOMOBILE_DAEMON_STREAM_AUTH`; on by default, `0` disables (envDaemon.ts:493, SessionScopedStreamAuthenticator.ts:25-37) | Video, WebRTC and observation stream sockets require a session UUID owning the device (viewers may watch) | none: no separate stream sockets. `device_lease` refuses other owners' mutating calls, reads are never refused, and `observe` attaches a read-only connection (`device_observer_read_only`). MCP HTTP access control is the bearer token (and OAuth) | partial | #2461 |
| Plan lock scope: `--plan-execution-lock-scope session\|global`, default `session` (parseArgs.ts:365, 410, 611-619; ServerConfig.ts:12, 43; harness passes `session`) | Whether `executePlan` runs serialize per session or across the whole daemon | `plan_run` over the dispatcher with per-device locks (design "The lease gate"; plan runs are per session, no global scope). `plan_run` is in `METHODS` (#3339, docs/plans.md), with `plan_status` and `plan_cancel`; a run locks its one device until it ends (`owner` goes with each call), so runs serialize per device, not per daemon. No lock-scope setting | partial | #2468 |
| `AUTOMOBILE_ANDROID_MAX_BOOTED`, `AUTOMOBILE_IOS_SIM_MAX_BOOTED`, `AUTOMOBILE_BOOT_CAPACITY_GATE`, `AUTOMOBILE_IOS_SIM_CAPACITY_GATE`, `AUTOMOBILE_ANDROID_BOOT_BUDGET_VCPUS`, `AUTOMOBILE_IOS_SIM_BOOT_CONCURRENCY` (envDevices.ts:67, 87, 229, 253, 74, 80) | Caps on concurrently booted devices, the boot admission gate and boot concurrency | `farm_ceiling {ceiling}` (one cap for the host, shared by every simee process of the user, in the state directory), admission `--admission ignore\|refuse\|wait` with `--admission-timeout`, `boot_many -j K`, the host verdict from `sim-host` (docs/farm.md "Queued boots and the ceiling", docs/api.md Admission). `android`, `ios`, `android_vcpus` and `by_form_factor` caps beside it (#4244). `_BOOT_BUDGET_VCPUS=configured` sizes AutoMobile's own derived limit by the AVD's cores; `android_vcpus` is a number the operator sets. `android_boots` and `ios_boots` cap the boots in progress at once across every caller, where AutoMobile has the iOS one only and derives its default (simee has none until one is set). AutoMobile makes every boot past its limit wait in line; simee's caps hold only a boot with `admission` `wait` or `refuse`, and the default `ignore` boots past any of them. Set by method; from a file or the environment at server start is #4280 | partial | #4280 |
| `AUTOMOBILE_CTRL_PROXY_LEASE_IDLE_MS` (envDevices.ts:118; foreignDeviceOwnership.ts) | Idle time after which a daemon drops its CtrlProxy forwarding lease | none: simee has no CtrlProxy forward leases (its on-device helpers are per device and owned by the serving process) | gap | #2461 |
| `AUTOMOBILE_WEBRTC_STREAM_SOCKET_PATH` (envMedia.ts:414, daemonFiles.ts:132-137) | Path override of the WebRTC stream control socket (default `<aux dir>/webrtc-stream.sock`) | none: WHIP publishing and the display stream are API methods over the one socket or MCP; see docs/streaming.md | covered | - |
| `AUTOMOBILE_TOOL_OUTPUTS_DIR` / `--tool-outputs-dir` (envMedia.ts:326) | Directory for large CLI tool-output artifacts | none: simee writes screenshots and recordings to the path the call names (`path`, `out`) or under the state directory; no global output directory | gap | unfiled |
| `AUTOMOBILE_ENABLED_TOOLS`, `AUTOMOBILE_DISABLED_TOOLS`, `AUTOMOBILE_ALWAYS_LOAD_TOOLS` (envDaemon.ts:475, 481, 487) | Exact tool names to enable or disable, eager registration | `SIMEE_MCP_TOOLS` / `simee mcp --tools` adds exact tools to the named toolsets (`SIMEE_MCP_TOOLSETS`, `core` by default) and `SIMEE_MCP_DISABLED_TOOLS` / `simee mcp --disable-tools` removes them; an unknown name stops the server with the close matches, and a client's policy (docs/mcp-safety.md) can't bring a removed tool back (docs/mcp.md "Exact tools", crates/sim-mcp/src/tools.rs `Toolsets::with_tools`). `ALWAYS_LOAD_TOOLS` has no counterpart because none is needed: simee registers every served tool up front, none is loaded lazily | covered | - |
| `AUTOMOBILE_VERSION` (envDaemon.ts:160) | Pins daemon, APK and IPA to one release | none: one binary carries the daemon, the emulator and the helpers; the handshake rejects a server of another build | covered | - |

Not daemon configuration: 219 `AUTOMOBILE_*` variables are registered in src/config/envDaemon.ts (72),
envDevices.ts (77) and envMedia.ts (70); the rows above name 61 of them, so 158 other vars are tool tuning, not daemon configuration (screenshot and video defaults, WebRTC, CtrlProxy and iOS signing, emulator launch flags, navigation retention, output-reduction flags, tool timeouts, acceptance and benchmark hooks), checked by reading every `name:` and `doc:` line. The 41 ambient entries in `AMBIENT_ENV` (env.ts:30-278) are OS or toolchain variables; the three adb server ones are in the table.
