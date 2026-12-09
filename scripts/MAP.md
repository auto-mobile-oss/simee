# scripts: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

- `adb-build.sh` (adb and fastboot for arm64 Linux from AOSP's platform-tools sources, static, packed as the `platform-tools` package; `crates/emu-sdk/adb-pin.txt` is its one pin; `.github/workflows/adb-arm64.yml` runs it, #2238)
- `android-bench.sh`
- `android-jank.sh` (frame pacing under launcher swipes)
- `arm64-kvm-run.sh` (one run on an arm64 Linux KVM host, once per host kind: host record, `kvm-smoke.sh --native`, headless Android boots per API through `bench/android-boot.sh`) (#2240)
- `automobile-farm.sh` (every device through one private AutoMobile daemon; `automobile-daemon.sh` starts, joins and stops it, and the harnesses join it through `AM_DAEMON_ENV`)
- `automobile-harness-android.sh`
- `automobile-harness.sh`
- `bench/ios-clone.sh` (iOS device creation: a clone of a golden against `simctl create`, time to a booted device and disk per device; `bench/run-all.sh` lists it as `ios-clone`)
- `bench/ios-disk.sh` (iOS disk growth of a clone's boot, default against the slim profile, private bytes by directory at settle, after idle and after shutdown; `bench/ios-disk.py` snapshots a device's files and diffs them)
- `bench/linux-matrix.py` (the Linux KVM matrix of `.github/workflows/bench-linux-matrix.yml`: `plan` picks the cells (API, tag, vCPUs and RAM, renderer) and says which are left out and why, `cell` compares one `linux-kvm.sh --arms "emu stock"` result (medians, p95, simee over stock), `aggregate` writes the cells-by-measures table; `test` is its self-test)
- `bench/test-checkpoint.sh` (the partial results and round budget of `bench/lib.sh`, on a run killed between rounds) (#2267)
- `bench/ui-observe.sh` (`observe` and `watch` on an AVD: cold and warm time to a parsed tree, reply bytes, input to first diff, the reader's CPU, idle pushes per minute; `ui-observe-call.py` makes the calls) (#2104), beside AutoMobile's CtrlProxy and `uiautomator dump` on the same AVD and screen (`ui-observe-ref.py`: CtrlProxy's WebSocket and the dumps) (#2122)
- `brand.sh` (redraws `assets/brand/` from `sim_body::mark`)
- `check-map.py`: checks every crate's `MAP.md` against its modules (#1763); `check-map-baseline.txt` lists the modules that predate it and only shrinks
- `chrome-fetch.sh` (the same for the Chrome for Testing build `simee-whep-tests` plays streams in)
- `ci/` (the self-hosted Mac pool: `mac-pool-routing.sh` sends `lint-test` to the owner's `simee-mac` runners (idle, or busy with a short queue) or hosted macOS, `mac-queue-watchdog.sh` warns on a long queue, `mac-runner-lost.sh` warns when a job ended because its runner was stopped (#1662), `test-mac-pool.sh` tests them; the `self-hosted-mac` action readies and cleans a job there; docs/development.md "Self-hosted macOS runners"; `ffmpeg-fetch.sh`, the pinned static ffmpeg CI's Linux jobs test with (#2631); `apt-install.sh`, every CI apt install with each download bounded and a slow Azure mirror dropped, #1716; `cache-mtimes.sh`, the Linux jobs' cached workspace crates: dates every tracked file by what changed since the commit the cache was built from, records that commit when main saves, else falls back to a full workspace build, docs/build.md "Caching the workspace crates", tested by `test-cache-mtimes.sh`, #2629)
- `desktop-app.sh` (the desktop as `simee.app` with its icon; `--target` for release.yml)
<<<<<<< HEAD
=======
- `gen-ctrlproxy-spec.py`: regenerates `sim-core`'s CtrlProxy message tables and fixtures from AutoMobile's `android/protocol` Kotlin sources (#2457)
- `hive-repair.sh`: repairs what a Hive Snapshot restore drops (rustup's proxies, the mold linker config, `/usr/local/bin` links, the `~/.bashrc` checkout path); `--check` only reports
>>>>>>> 8cadca3d9 (scripts: hive-repair.sh puts back what a Hive Snapshot restore drops)
- `inspect-image.py` (what a system image expects of the board, unpacked without booting: fstab, modules, input names, vendor HALs)
- `ios-matrix.sh` (every iOS feature on one device: the `docs/ios-versions.md` table)
- `low-disk.sh`: the low-disk build mode for small VMs (one target dir, pruning, a preflight that refuses to start without room) (#1769)
- `mediamtx-fetch.sh` (the pinned, SHA-256-checked MediaMTX release: version and hashes live there; CI's `mediamtx` and macOS `lint-test` jobs run `simee-rtc`'s tests against it)
- `mediamtx.sh` (MediaMTX on free ports by hand)
- `net-bench.sh` (idle CPU with the NAT and link only, throughput through the NAT)
- `ondevice-build.sh` (builds `ondevice/android` (Gradle, a debug APK) and `ondevice/ios` (xcodegen, `xcodebuild build-for-testing`) into one out directory and prints the artifact paths; `ci.yml`'s `ondevice-android` job and `lint-test` run it) (#2453)
- `parity.sh`
- `pf-shape.sh` (pf/dummynet, needs sudo); Android: `sign-run.sh` (the cargo runner: hypervisor entitlement)
- `release/` (release.yml's packaging: `make-dmg.sh`, `simee.app` in a `.dmg` with an Applications link; `macos-sign.sh`, Developer ID signing and notarization; `windows-msi.sh`, the per-user MSI with WiX (release.yml, windows-install.yml); `windows-sign.sh`, Authenticode; each signing step skipped without its secrets, docs/release-packages.md)
- `sccache-env.sh`: opt-in shared sccache for local builds: `RUSTC_WRAPPER`, one cache dir, `SCCACHE_BASEDIRS`, and `--lane` for `CARGO_INCREMENTAL=0` (#2595)
- `sim-core-modules.py`: sim-core's module coupling (#2634): per module its lines, what it uses, what uses it, the crates outside, the cycles and the leaves; `--json`, `--detail`; each step of the split (#2633) reruns it
- `sdk-shim.sh` (SDK overlay whose `emulator` is simee)
- `tcg-bench.py` (an image under plain QEMU TCG with stock's disk layout: the software-mode CPU spike, no KVM or GPU needed).

- `test-check-map.sh`: `check-map.py` on a fixture tree
- `test-ci-scope.sh`: `ci-scope.py changes` on this tree: which ci.yml jobs representative paths reach (docs none, macOS-only files no `linux`), and no unresolved names
- `test-farm-bench-ios.sh`: `farm-bench-ios.sh`'s `set_dir` and `device_dir`: the farm's device set, else the default
- `test-hive-repair.sh`: `hive-repair.sh` on a fake restored home: what it finds, repairs once and leaves alone
- `test-low-disk.sh`: `low-disk.sh`: when the mode applies, what it sets and prunes, and the preflight refusal
- `test-sim-core-modules.sh`: `sim-core-modules.py` on a fixture tree: the edges, the cycle, leaves, outside crates, stable JSON
- `test-sccache-env.sh`: `sccache-env.sh` with a fake `sccache`: what it sets and keeps, `run`, the refusal without sccache
- `test-windows-matrix-summary.sh`: `windows-matrix-summary.sh` on fixture cell files
- `test-worktree-init.sh`: `worktree-init.sh` with fake `uname`, `cp` and `cargo`: refusals, spaces in paths, which fingerprints are stripped
- `test-x86-boot-stage.sh`: `x86-boot-stage.sh` on fixture logs
- `windows-matrix-cell.sh` (one cell of `windows-matrix.yml`: provision an x86_64 image, boot its kernel under WHPX, record the furthest stage) and `windows-matrix-summary.sh` (the job summary's table) (#2251)
- `windows/`: the desktop's live-window smoke on Windows (`desktop-smoke.ps1`, with `SimeeDesktop.psm1`, `uia-tree.ps1`, `window-shot.ps1`; #2071), and `install-check.ps1`, the MSI or Scoop install, launch, smoke and uninstall on a fresh profile (windows-install.yml, #2252)
- `x86-boot-stage.sh` (the boot stages an x86 console log reached and the furthest, for `windows-x86-boot.yml`'s summary) (#2250)
- `worktree-init.sh`: seeds a new git worktree's target dirs by APFS clone from a donor checkout (#1771)
