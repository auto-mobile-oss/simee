# Tooling updates: download, apply and clean up SDK tools, Xcode and simulator runtimes

How simee could keep the tools it depends on current: the Android SDK packages (platform-tools,
the emulator package's renderer, system images), Xcode and its simulator runtimes. It covers
finding updates, a two-step flow (stage, then apply) where each step can wait for a person's
approval, and keeping track of and cleaning up tools, images and devices nobody uses. Issue
[#834](https://github.com/auto-mobile-oss/simee/issues/834).

- Written 2026-11-29 from simee's sources (paths and line numbers are for `origin/main` at
  `69f444a3`) and from listing commands on one Mac (Apple M3 Max, 128 GB, macOS 26.6.2, Xcode
  27.2 27B52, xcodes 2.2.1). **Nothing was downloaded, installed, selected or deleted.** Sizes are
  from `du`, `simctl ... -j` and Google's manifests as cached in `$ANDROID_HOME/.downloads`
  (fetched 2026-11-26 and 2026-11-27). They describe this host on this day. They are not
  benchmarks and don't belong in `docs/benchmarks.md`.
- **[measured]** marks a number read on this host. **[sourced]** marks a fact from a cited tool's
  help or documentation. **[proposal]** marks a design choice still to be made.

## Summary

- **Android:** simee already provisions without Java (`crates/emu-sdk`): it reads Google's
  manifests, downloads with resumable curl, checks size and sha1 and swaps directories with
  rollback on failure. What's missing is a view of *what's out of date*, a split between
  downloading and switching over, a check that no running device uses the files being replaced,
  and any cleanup. On this host 6 of 19 installed system images, the emulator package and
  platform-tools have newer stable revisions **[measured]**.
- **Apple:** simee reads the developer directory (`DEVELOPER_DIR`, else the `xcode-select` link)
  and never installs anything. `xcodes` 2.2.1 is installed here. It lists Xcodes and runtimes,
  installs both and selects an Xcode, but it can't delete a runtime and has no JSON output
  **[sourced: `xcodes --help`]**. `xcrun simctl runtime` covers the rest: `list -j` with
  `sizeBytes` and `lastUsedAt`, `delete` with `--dry-run`, `--notUsedSinceDays` and `--outdated`,
  and `match list` **[sourced: `simctl runtime` help]**.
- **Cleanup potential on this host [measured]:** about 23 GB of system images that no AVD in the
  default AVD home uses, about 12 GB recoverable by rewriting two dense images sparse, 475 MB of
  simee renderer that emu doesn't load (the SDK's own `emulator/lib64` wins), 20 empty AVD
  directories with no `.ini`, and 71.8 GB of simulator runtimes, each in use within the last 10
  days.
- **Recommendation:** add `tooling_*` methods to `sim-api` (inventory, check, stage, apply,
  rollback, cleanup, pin). The CLI, MCP and desktop all get them from there. Staging downloads and
  verifies into a directory on the same volume. Applying is a rename, made only when no running
  device uses the target, and the replaced copy is kept for rollback. Every download, apply and
  delete goes through one approval policy: `ask` by default (CLI prompt, MCP confirmation, desktop
  dialog), `auto` for unattended farms (driven by a pinned lock file, not "latest"), or `never`.

## 1. What simee depends on today

### Android

| Dependency | Who uses it | How simee gets it | Where |
|---|---|---|---|
| `platform-tools` (adb) | `sim-android` (every adb call), `apps/emu` (none) | `emu -provision` installs it if missing. Otherwise `adb` on the `PATH` | `crates/sim-android/src/lib.rs:632` (`Android::adb`: `Env::sdk_adb`, then `PATH`), `apps/emu/src/provision.rs:62` |
| System images | `apps/emu` (boots them); `sim-android` lists them as runtimes | `emu -provision <api> [-tag] [-abi]`, or whatever Android Studio / sdkmanager installed | `crates/sim-android/src/lib.rs:374` (`runtimes`: any `system-images/*/*/*` holding `system.img` or `kernel-ranchu`), `apps/emu/src/provision.rs:63-78` |
| gfxstream renderer | `apps/emu` on Apple silicon and x86_64 Linux software mode | `emu -provision` (if none), `emu -provision-renderer` (update), unpacked from the `emulator` package into `<sdk>/simee/renderer/<rev>/` with a `current` link | `crates/emu-sdk/src/renderer.rs:1-37`, `crates/emu-sdk/src/lib.rs:362-395` |
| The SDK's own `emulator` package | emu loads its `lib64` **in preference to** simee's renderer | Android Studio / sdkmanager only | `crates/emu-sdk/src/renderer.rs:131-136` (`find_lib64`) |
| Android Auto DHU (`extras;google;auto`) | `sim-android`'s `car_start` | `emu -provision-dhu -accept-licenses`, never without accepting | `crates/emu-sdk/src/dhu.rs:1-20`, `apps/emu/src/provision.rs:211-261` |
| `emu` itself | `sim-android` starts it | built from this repo; `$SIMEE_EMU`, beside the executable, `target/release/emu`, `PATH` | `crates/sim-android/src/lib.rs:741-760` (`emu_binary`; prints a "stale" note but never rebuilds) |
| AVDs, goldens | `apps/emu`, `sim-android` | `emu -create-avd`, `simee create`/`clone`; goldens under `<avd home>/.simee-golden/` keyed by image identity | `crates/emu-avd/src/golden.rs:1-37` |
| Not used | | `cmdline-tools`, `build-tools`, `platforms`, `ndk`, `sources` are never read by simee. They're present here (4.4 GB together **[measured]**) for Android Studio builds | |

How `emu-sdk` provisions today **[sourced: code]**:

- **Repository:** `https://dl.google.com/android/repository/`, or `$SDK_TEST_BASE_URL` for a mirror
  or `file://` (`crates/emu-sdk/src/lib.rs:27-42`). It reads `repository2-3.xml`,
  `addons_list-5.xml` and the `sys-img/<tag>/sys-img2-3.xml` site for each tag (`lib.rs:44-65`).
- **Manifest parsing:** each `remotePackage` gives its path, revision (major.minor.micro and an
  optional preview), channel (via `channelRef`, defaulting to stable), the archives for each host
  (URL, size, sha1), the API level, tags and license (`crates/emu-sdk/src/manifest.rs:208-266`).
  `resolve` picks the newest **stable** archive for the host (`manifest.rs:290-299`);
  `resolve_in` accepts other channels, which only the DHU uses so far (`manifest.rs:301-311`).
- **Cache:** manifests are cached in `<sdk>/.downloads/` for 24 h. If a refresh fails, the stale
  copy is used with a warning (`lib.rs:193`, `lib.rs:248-266`). This host's whole cache is 2.9 MB
  across 19 manifests; `repository2-3.xml` alone is 435 KB **[measured]**.
- **Download:** `/usr/bin/curl -fL --retry 3 -C -` into `<sdk>/.downloads/<file>.part`, so
  downloads resume. If the server refuses byte ranges (curl exit 33), it starts over once
  (`lib.rs:471-497`). It then checks size and sha1 and deletes a bad archive (`lib.rs:399-417`).
- **Unpack:** `/usr/bin/unzip` into a temporary directory under `.downloads`. Archive members
  that are absolute or contain `..` are refused (`lib.rs:146-150`, `lib.rs:420-430`). Disk images
  stream out sparse (`lib.rs:316-336`, `write_sparse` at `lib.rs:512`).
- **Switch:** `replace_dir` moves the old directory aside under `.downloads` and renames the new
  one in. If that rename fails, the old one is put back. On success the old one is **deleted at
  once** (`lib.rs:121-144`). The archive is deleted after unpacking (`lib.rs:353-354`).
- **Renderer:** after installing, `current` is repointed atomically and every other revision is
  **removed** (`lib.rs:379-393`). The comment says "a running emu keeps the libraries it has
  already mapped". A library it hasn't opened yet, such as an ICD or `gles_*` loaded later, would
  be gone.
- **"Installed":** a package counts as installed if its directory has `source.properties` or
  `package.xml` (`lib.rs:211-215`). Plain `-provision` never upgrades an installed package
  (`provision.rs:101-108`). Only `-provision-renderer` updates anything, and it removes older
  renderer revisions as it does.

What "in use" means on Android, from code that already exists:

- A running emulator (simee's or stock) advertises itself in
  `~/Library/Caches/TemporaryItems/avd/running/pid_<pid>.ini` with its AVD name and directory
  (`crates/emu-avd/src/lib.rs:953-990`). `running_blocker` already combines that with the AVD's
  held lock before delete or erase (`lib.rs:341-357`).
- Each AVD names its image through `image.sysdir.N` in `config.ini` (`emu-avd/src/lib.rs:373-381`).
  emu opens `system.img` and `vendor.img` read-only with an in-memory overlay
  (`DiskMode::Ephemeral`, `crates/emu-vmm/src/disk.rs:5-7`, `apps/emu/src/instance.rs:773`). On
  Unix, an emulator that's running keeps reading the old inode if the directory is renamed or
  deleted. Even so, a device that **reboots** after the switch boots a different image (see §3).
- Goldens are keyed by the image's identity (revision, file hashes, fingerprint). A new revision
  gets a new golden and the old one is removed once the new one is built (`golden.rs:20-25`). So
  the first AVD boot after an image update pays the first-boot cost again.

This host **[measured, 2026-11-29]**: `$ANDROID_HOME` is 90 GB, 84 GB of it system images (19
images plus two empty tag directories, `android-24/google_apis` and `android-27/google_apis`).
`emulator` 37.2.13 is installed alongside simee's renderer 37.3.10 (475 MB), and emu loads the
SDK's 37.2.13 `lib64` (`renderer.rs:131-136`). The AVD home holds 37 GB in 44 `.avd`
directories. 20 of them have no `.ini` pointer and are empty (4 KB each, left by deletes; they
don't show in `list_avds`). Goldens take 2.3 GB.

### Apple

| Dependency | How simee finds it | Where |
|---|---|---|
| Xcode (SimulatorKit, `simctl`, `xcrun swiftc` for the audio helper, the simulator SDKs for the network shaper) | `DEVELOPER_DIR` if set, else the release the project's `.xcode-version` or `.simee/tooling.toml` names (#3662), else simee's own pin (`simee tooling xcode <path>`, `<state dir>/xcode-pin`, #866: used while it has SimulatorKit, passed over when it doesn't; no sudo, `xcode-select` untouched), else the `/var/db/xcode_select_link` target or `xcode-select -p` when it has SimulatorKit, else the newest `Xcode*.app` in `/Applications` or `~/Applications` that has it (equal versions: not a beta app, then the smaller path); read once per process | `crates/sim-core/src/xcode.rs` (the choice), `crates/sim-core/src/xcode_host.rs` (the probe), `scripts/xcode-env.sh` (the same order for scripts); SimulatorKit candidates for Xcode 27 vs earlier in `xcode::simulator_kit_paths` |
| CoreSimulator (system framework) | fixed path `/Library/Developer/PrivateFrameworks/CoreSimulator.framework` | `service.rs:21` |
| Simulator runtimes | the service's runtime list (`Context::runtimes`) | `service.rs:438` |
| Device sets | the default set, or a custom absolute `set` (#409) | `service.rs:288-330` |
| A missing developer directory | `Error::Unavailable` names what was tried and says to run `sudo xcode-select -s` or set `DEVELOPER_DIR` | `crates/sim-coresim/src/error.rs:10` |

This host **[measured]**: `xcode-select -p` prints `/Library/Developer/CommandLineTools`. The only
Xcode is `/Applications/Xcode-27.2.0.app` (3.4 GB), and lanes reach it with `DEVELOPER_DIR`. Before
#875 a simee run with no `DEVELOPER_DIR` found no SimulatorKit; it now falls back to the installed Xcode. 12 runtimes take 71.8 GB, from 3.7 GB (tvOS) to 10.6 GB (iOS 26.5), and all were
used between 2026-11-19 and 2026-11-29. Two are iOS 27.2: the general `iOS-27-2` (24B8117) and a
device-specific `iOS-27-2-iPhone19-4` (24B91016s). The default set has 56 devices using 65.1 GB of
data. 32 of them have no `lastUsedAt` (0.3 GB together), and the largest is 8.7 GB.
`simctl runtime match list` maps the tvOS 27.2 SDK (24K122) to a runtime build that isn't the
installed 24K150, and `xcodes runtimes` lists tvOS 27.2 twice, once installed. Detection should
report that mismatch.

## 2. Update detection

### Android

All the data is in the manifests emu-sdk already parses. Installed packages carry
`source.properties` (`Pkg.Revision`) or `package.xml`. Comparing installed with newest per
package on this host **[measured from the cached manifests]**:

| Package | Installed | Newest stable | Newest any channel |
|---|---|---|---|
| `emulator` | 37.2.13 | 37.3.10 (488 MB) | 37.4.2 (490 MB) |
| `platform-tools` | 37.0.1 | 37.0.3 (17 MB) | 37.0.3 |
| `system-images;android-37.0;google_apis;arm64-v8a` | 6 | 8 (2104 MB) | 8 |
| `system-images;android-35-ext15;android-automotive-playstore;arm64-v8a` | 4 | 5 (1438 MB) | 5 |
| `system-images;android-34-ext9;android-automotive;arm64-v8a` | 5 | 6 (1338 MB) | 6 |
| `system-images;android-32;google_apis;arm64-v8a` | 4 | 8 (1570 MB) | 8 |
| `system-images;android-30;default;arm64-v8a` | 1 | 2 (548 MB) | 2 |
| `system-images;android-34;google-xr;arm64-v8a` | 8 | 7 | 8 |
| the other 13 images | current | | |

The XR row matters: the installed revision came from a non-stable channel and is *newer* than
stable. An update check must compare against the channel the package was installed from and
never offer a downgrade. **[proposal]** Record the channel at install time in a simee marker, as
`dhu.rs` does with `.simee-dhu` and the renderer does with `renderer.properties`. A package with
no marker (installed by Studio or sdkmanager) is compared against all channels at or below the
user's channel setting, and only a strictly higher revision counts as an update.

Other rules for the check **[proposal]**:

- **Archive size** comes from the manifest. **Size on disk** after a sparse unpack isn't known
  until unpacking. On this host the non-zero data was 1.85 GB for google-tv 36 (995 MB archive)
  and 3.64 GB for google_apis 36 (1873 MB archive) **[measured]**. The disk check uses a ratio
  learned from past installs and falls back to the dense size, the sum of `.img` lengths, which a
  dense unzip would write.
- **Licenses:** the manifest names each package's license (`manifest.rs:313-317`). Applying an
  update whose license is not accepted asks for acceptance, as the DHU does. The "accepted" state
  is the SDK's own `licenses/` hashes, which Studio and sdkmanager also write.
- **When to check:** reuse the 24 h manifest cache. `tooling_updates` with `refresh: true` forces
  a fetch. A server (`simee serve`, `simee mcp`, the desktop) may check once a day in the
  background and only *report*. A check never downloads an archive.
- **Offline:** use the cached manifests and report their age (`checked_at`, `stale: true`). With
  no cache at all, report `unknown` per package, never "up to date".
- **Mirrors:** `SDK_TEST_BASE_URL` already redirects everything, which a farm needs.
- **Not covered:** Google is moving from `sdkmanager` to an `android sdk` command in a new
  "Android CLI" **[sourced: developer.android.com/tools/sdkmanager, which now marks sdkmanager
  deprecated]**. The repository XML is what both read, so simee's reader isn't affected.

### Apple

| Question | Source | Notes |
|---|---|---|
| Which Xcodes exist | `xcodes list` (default data source xcodereleases.com, or `--data-source apple`) | 0.36 s wall here **[measured]**; prints "(Installed, Selected)"; text only, no JSON **[sourced: `xcodes list --help`]** |
| Which Xcodes are installed | `xcodes installed`, or read `CFBundleShortVersionString` / `ProductBuildVersion` of `/Applications/Xcode*.app` | the plist read needs no tool |
| Which runtimes exist | `xcodes runtimes [--include-betas]` (Apple's downloadable index) | text; marks "(Installed)"; notes bundled runtimes for the selected Xcode only |
| Which runtimes are installed | `xcrun simctl runtime list -j` | fields: `build`, `deletable`, `identifier`, `kind`, `lastUsedAt`, `mountPath`, `runtimeIdentifier`, `signatureState`, `sizeBytes`, `state`, `supportedArchitectures`, `version` **[measured]** |
| Does the runtime match the SDK | `xcrun simctl runtime match list -j` | the tvOS mismatch above |

**[proposal]** Parse `simctl ... -j` for everything installed. Shell out to `xcodes` for
availability only when it's installed, and report it as `unavailable` (with the
`brew install xcodes` hint) otherwise. Don't scrape Apple's site directly. Apple's runtime index
is what `xcodebuild -downloadPlatform` and `xcodes runtimes` already read, and copying their
parsing would break whenever Apple changes the format. The same caching and offline rules apply:
check at most daily, keep the last result with its time, and report staleness.

## 3. Stage, then apply

```text
check ──▶ stage (download + verify + unpack beside the target) ──▶ apply (rename into place) ──▶ (later) cleanup
             ▲ approval: download                                  ▲ approval: apply              ▲ approval: delete
```

### Android

**Stage** **[proposal]**: `fetch_verified` and `unpack` already exist (`lib.rs:399-469`).
Staging means stopping before `replace_dir`:

- Write to `<sdk>/.downloads/staged/<package-path>/<revision>/` with a `staged.json` (package,
  revision, channel, sha1, URL, staged_at, bytes). That's on the SDK's volume, so applying is a
  rename. Keep the verified archive until applied only if `keep_archive` is set. By default delete
  it after the unpack, as today.
- Check disk space before downloading: archive size plus the estimated size on disk plus a
  margin, against the volume's free space (`host` already samples free disk on the data volume,
  `crates/sim-api/src/methods.rs` "host"). Refuse with the numbers.
- Downloads already resume (`curl -C -`). Staging inherits that, and a staged entry that's
  complete survives restarts. Report progress through `call_step`/`call_progress`
  (`crates/sim-api/src/progress.rs:1-25`) so MCP tasks and the desktop can show it, and check
  `call_canceled` between the download, verify and unpack steps.

**Apply** **[proposal]**:

1. Find what uses the target: AVDs whose `image.sysdir.N` resolves to it, running emulators
   (`running_instances`) among them, and goldens of that image. For the renderer, any running emu,
   since there's no per-instance record yet of which `lib64` it loaded.
2. If a running device uses it, refuse (`busy`, naming the devices), or with `when: "idle"`,
   queue the apply and run it when the last such device stops. "Never change files a running
   device uses" holds even though Unix would let the rename succeed. A farm device that reboots
   mid-run must boot the same image it booted before.
3. Rename the current directory to `<sdk>/simee/previous/<package-path>/<old-revision>/`
   (**kept**, unlike today's `replace_dir`, which deletes it), then rename the staged directory
   in. If either rename fails, put things back, as `replace_dir` does now.
4. Record the switch in `<state dir>/tooling/history.jsonl` (package, from, to, when, who:
   CLI/MCP client/desktop/policy). `state_dir` is `crates/sim-api/src/lib.rs:91`.
5. **Rollback** is the same rename in reverse, from `previous/`, with the same in-use check.
   `previous/` entries are cleanup candidates after a retention period (§4).

Consequences to state in the result, not hide:

- AVDs created from the old revision keep their userdata. The next boot on the new system image
  runs Android's post-upgrade work (dexopt, first-boot steps). This is what sdkmanager updates
  already do to stock users. Its cost under emu is **not yet measured**.
- The image's golden is rebuilt on the next `create`, which costs one first boot
  (`golden.rs:20-25`). A farm should apply and then rebuild goldens in a maintenance window. See
  "pre-staging" in §5.
- The renderer: stop deleting older revisions in `install_renderer` (`lib.rs:390-393`). Keep the
  previous one until no running emu could have it open, and leave the rest to cleanup.
- The SDK's own `emulator/lib64` wins over simee's renderer (`renderer.rs:131-136`). An update of
  simee's renderer has no effect while the SDK's emulator package is installed, and the result
  must say so (today only `-provision-renderer` notes it, `provision.rs:196-198`).
  **[open question]** Should updates also cover the SDK's own `emulator` package (sdkmanager's
  territory) or leave it to Studio?

**Packages simee didn't install** (Studio or sdkmanager installs) **[proposal]**: updating
replaces them in place in the standard layout. That's what sdkmanager does, and it keeps the
directory working for Studio, which reads `package.xml` or `source.properties`. emu-sdk writes
only `source.properties` from the archive (`lib.rs:348-350`), so Studio may show the package as
"installed by another tool", which it accepts today for emu's provisioning.

### Apple

Xcode and runtimes split cleanly into stage and apply with the tools Apple ships:

| Step | Runtime | Xcode |
|---|---|---|
| Stage | `xcodebuild -downloadPlatform <iOS\|watchOS\|tvOS\|visionOS> -buildVersion <v> -exportPath <dir> [-architectureVariant arm64]` downloads a `.dmg` without installing it **[sourced: `xcodebuild -help`]**; or `xcodes runtimes download <version> --directory <dir>` | `xcodes download <version> --directory <dir>` (a `.xip`); needs an Apple ID |
| Apply | `xcrun simctl runtime add <dmg> [--move]` ("staged, verified, and mounted", cloned when possible so no extra space **[sourced: simctl help]**), or `xcodebuild -importPlatform <dmg>` | `xcodes install --path <xip> --directory /Applications [--experimental-unxip] [--no-superuser]`; selection is separate |
| Select | `simctl runtime match set <sdk> <build>` for a given build | see below |
| Rollback | keep the old runtime until cleanup; `match set ... --default` | keep the old Xcode; point simee back at it |

Built for runtimes (#867): `tooling_stage`/`tooling_apply` with `platform: ios` stage into
`<state dir>/apple-staged/<os>-<build>/` and add with `runtime add --move` (`crates/sim-api-tooling/src/tooling/apple_change.rs`,
the decisions in `crates/sim-core/src/apple_tooling/stage.rs`); the xcodes fallback, `match set` and a real
download on a Mac are still open. Xcode stays terminal-only.

Notes:

- **Apple ID.** Xcode downloads require Apple ID sign-in. xcodes prompts for it, takes
  `XCODES_USERNAME`/`XCODES_PASSWORD` or a fastlane session, and stores the password in the
  keychain **[sourced: xcodes README]**. simee must never collect, store or pass an Apple
  password. Through the API or MCP, an Xcode stage is either "run this xcodes command in a
  terminal yourself" or runs only when xcodes already has a keychain session. Runtime downloads
  through `xcodebuild -downloadPlatform` need no sign-in.
- **Superuser.** `xcodes install` asks for root for "optional steps" unless `--no-superuser`
  **[sourced: `xcodes install --help`]**. `xcode-select -s` needs root. **[proposal]** simee
  never runs `sudo`. It selects *its own* Xcode instead: a `developer_dir` pin in simee's
  configuration, exported as `DEVELOPER_DIR` to every simee process and child, which
  `developer_dir()` already honors first (`service.rs:28-33`). That's exactly what lanes do on
  this host today. Changing the system's `xcode-select` stays the user's job, and simee prints
  the command.
- **Reliability.** Apple's forums report `xcodebuild -downloadPlatform` failing under Xcode 27
  for runtimes older than iOS 26 ("not available for download"), with `-architectureVariant
  arm64` as a workaround in betas, and xcodes runtime installs failing where `xcodebuild` worked
  for one beta **[sourced: developer.apple.com/forums threads 847134 and 789568, unverified
  here]**. simee should try xcodebuild first and xcodes second, and show the tool's own error.
- **Old runtimes (pre-cryptex `.dmg`)** go through `simctl runtime add` the same way.
- **Running devices.** `simctl runtime delete` shuts down booted simulators on that runtime
  first **[sourced: simctl help]**, so simee must check booted devices itself before calling it.
  The same applies to `unmount`.
- **First boot after a new runtime** builds the dyld shared cache, which `simctl runtime
  dyld_shared_cache update <runtime>` can start ahead of time **[sourced: simctl help]**. That's
  a pre-staging step for the farm (§5). The time it saves is **not yet measured**.

### Approval

One policy with three action classes (`download`, `apply`, `delete`) and three modes **[proposal]**:

- `ask` (the default for all three): the caller must get a person's yes.
  - **CLI:** an interactive prompt that shows what, how big and which devices are affected;
    `--yes` skips it, and a non-terminal without `--yes` refuses.
  - **MCP:** the existing confirmation model (`crates/sim-mcp/src/safety.rs:1-18`). A client that
    supports elicitation is asked on every call, whatever `confirm` says. A client that can't be
    asked must pass `confirm: true`, which its user is told to leave to a person.
  - **Desktop:** the palette's confirmation sheet, which already asks before destructive tools
    (`desktop/src/palette.rs:380`).
  - **Socket API:** `confirm: true`, like the MCP fallback.
- `auto`: no prompt. Intended for farms, and constrained: `download` auto only within a byte
  budget and only for what the lock file names. `apply` auto only with `when: "idle"` (no device
  using the target) or inside a configured maintenance window. `delete` auto only for candidates
  the policy's rules select (age, unreferenced), never pinned or in use.
- `never`: refused, with what would have happened.

Policy lives in `<state dir>/tooling.json`. The MCP policy file (`crates/sim-mcp/src/policy.rs`)
can tighten it per client (a read-only client can't stage) but can't loosen `ask` to `auto`.

**Pins and a lock file** **[proposal]**: a farm wants every host on the same revisions, not each
on "latest". `simee-tooling.lock` (TOML or JSON) lists exact package revisions with sha1, the
Xcode build and runtime builds, in the spirit of xcodes' `.xcode-version`
**[sourced: xcodes README recommends `.xcode-version`]**. `tooling_check` reports drift from
the lock, and `stage`/`apply` with `lock: <file>` converge on it. A pin (`tooling_pin`) excludes
a package from updates and cleanup, like `brew pin` **[sourced: Homebrew manpage]**.

## 4. Inventory and cleanup

### Inventory

One `tooling_inventory` result per platform, each item with `kind`, `id`, `version/revision`,
`path`, `bytes` (allocated, not apparent), `last_used`, `referenced_by`, `in_use`, `pinned`,
`installed_by` (simee marker or not) and `update` (from §2):

| Kind | Last used from | Referenced by | In use when |
|---|---|---|---|
| Android system image | newest last boot among its AVDs (`<avd>/simee/emu.log` mtime) | AVDs (`image.sysdir.N`), goldens (directory name, `golden.ini`), lock file | a running AVD references it |
| Renderer revision / SDK `emulator` | which one `find_lib64` picks | AVDs whose `sdk_root` holds it | any emu running (until emu records its `lib64` in its running advertisement) |
| platform-tools | `adb` server running from that path | `sim-android` | an adb server from it is running |
| AVD | `simee/emu.log` mtime, else the directory's | goldens cloned from it | `running_blocker` (`emu-avd/src/lib.rs:347`) |
| Orphan AVD directory (`.avd` without `.ini`) | | nothing (invisible to `list_avds`) | never |
| Golden | build time | the image identity | while a build holds its `.lock` |
| `.downloads` leftovers, staged and `previous/` entries | mtime | `staged.json`, history | an apply in progress |
| Xcode | not recorded by any tool used here; simee would record the last time it ran with that developer dir | simee's pin, `xcode-select`, `.xcode-version` | a simee process or `simctl` with that developer dir |
| Simulator runtime | `lastUsedAt` (simctl) | devices in each known set (`runtime` field), `match` mapping | a booted device on it |
| Device set | | its devices | any device booted |
| Simulator device | `lastUsedAt` (simctl JSON on this Xcode; no `lastBootedAt`) | parked ledger, AutoMobile names | booted |

On this host **[measured]**, the default AVD home references 14 of the 19 images. The five it
doesn't reference: `android-34-ext9;android-automotive` (5.6 GB), `android-36;google-tv` (8.1 GB),
`android-36;google_apis_playstore` (2.3 GB), `android-36;google_apis_playstore_ps16k` (2.8 GB)
and `android-37.0;google_apis` (4.3 GB), 23.1 GB in all. Lanes create AVDs in other homes
(`ANDROID_AVD_HOME`), so "unreferenced" is only true for the homes simee knows. The inventory
must list which homes and sets it scanned, and cleanup must treat an image as referenced if any
known home references it. **[open question]** Which AVD homes and device sets should simee
remember (a registry in the state dir, appended by every `create`)?

### Compaction, a cleanup that deletes nothing

Every image on this host is dense: apparent size equals allocated size, so they weren't unpacked
by emu-sdk's sparse path. Scanning for all-zero 4 KiB blocks **[measured, read-only]**:

| Image | `.img` bytes | non-zero 4 KiB blocks |
|---|---|---|
| `android-36;google-tv` | 8.72 GB | 1.85 GB |
| `android-33;google_apis` | 8.73 GB | 3.36 GB |
| `android-36;google_apis` | 4.54 GB | 3.64 GB |

**[proposal]** `tooling_cleanup {compact: true}` punches holes in zero runs of images no running
device uses (`write_sparse`'s hole punch, `lib.rs:505-575`; `emu_hvf::host::punch_hole`). The
contents are byte-identical, and on these two images alone it would recover about 12 GB. It's a
`Set`-like operation (repeatable, loses nothing), but it still writes to files the stock emulator
uses, so it goes through the `apply` approval class.

### Cleanup

Rules **[proposal]**:

- **Dry run first, always.** `tooling_cleanup` returns the plan by default: each candidate with
  its reason (unreferenced, older revision, orphan directory, not used in N days, superseded
  runtime), bytes, and what would keep it. Deleting needs `dry_run: false` *and* approval under
  the `delete` class. The plan is bound to a token (a hash of the candidate list) so the executed
  set is the reviewed set. If anything changed, it re-plans and asks again.
- **Never deleted:** anything in use, pinned, named by the lock file, referenced by any known AVD
  home, set or golden, or the active developer directory and its matched runtimes. Also never
  deleted: the user's AVDs and simulators themselves, which have their own `delete` method.
  Cleanup offers them as candidates only with `include_devices: true`, and each still needs
  confirmation.
- **Least destructive first:** compaction, then `.downloads` leftovers and staged downloads
  nobody applied, then `previous/` past retention (default 14 days **[proposal]**), then
  unreferenced images and renderer revisions, then runtimes. Xcode deletion goes through
  `xcodes uninstall`, which moves to the Trash unless `--empty-trash` **[sourced:
  `xcodes uninstall --help`]**. simee always uses the Trash.
- **Runtimes:** `simctl runtime delete <id>` per candidate, after simee's own booted-device
  check. Prefer explicit identifiers over the bulk flags (`--notUsedSinceDays`, `--outdated`,
  `all`), so the reviewed plan is exactly what runs. `--dry-run` exists for a cross-check
  **[sourced: simctl help]**.
- **Android packages** are deleted by removing their directory, after the in-use check, and the
  empty parents (this host's `android-24/google_apis` and `android-27/google_apis`) go with them.
- **Orphan AVD directories** (no `.ini`, empty or not) are listed with their size. Only empty
  ones are offered automatically.

## 5. API shape, MCP safety and the farm

Per AGENTS.md: `sim-api` methods first (`crates/sim-api/src/methods.rs`), then a CLI subcommand,
and MCP gets a tool with no code in `sim-mcp`. Parameter names get types in `schema.rs`, and
long methods go in `tools::LONG_RUNNING` (`crates/sim-mcp/src/tools.rs:24`). `docs/mcp.md`'s
table and `docs/api.md` are updated with them.

| Method | Params (sketch) | Effect (`catalog.rs` `Effect`) | MCP | Long-running | Open world |
|---|---|---|---|---|---|
| `tooling_inventory` | `platform?`, `kind?`, `sizes?(true)` | Read | read-only | no (sizes can take seconds; cache them) | no |
| `tooling_check` | `platform?`, `refresh?`, `channel?`, `lock?` | Read | read-only | no | **yes** (fetches manifests and indexes) |
| `tooling_stage` | `items` (package/revision, runtime build, Xcode version), `lock?`, `keep_archive?` | Act | **confirm** (downloads up to GBs onto the host) | yes | yes |
| `tooling_apply` | `items` or `staged: all`, `when?(now\|idle)` | Danger | **confirm** | yes (runtime add and Xcode unxip take minutes) | no |
| `tooling_rollback` | `item` | Danger | **confirm** | yes | no |
| `tooling_cleanup` | `dry_run?(true)`, `compact?`, `older_than_days?`, `include_devices?`, `plan_token?`, and as built (#864) `only?`, `devices?`, `all_devices?`, `confirm_all_devices?`, `confirm?` | Destroy (Read when `dry_run`) | **confirm sometimes** (only when `dry_run: false`; add to `CONFIRM_SOMETIMES` and `call_effect`) | yes | no |
| `tooling_pin` | `item`, `unpin?` | Set | no confirm | no | no |
| `tooling_policy` | `download?`, `apply?`, `delete?`, `window?` | Set | **confirm** when loosening any class to `auto` | no | no |

`tooling_check` and `tooling_stage` would be the first open-world methods besides `open_url` and
`stream_start` (`crates/sim-api/src/catalog.rs:136-138`).

CLI: `simee tooling list|check|stage|apply|rollback|clean|pin|policy`, with `--dry-run` as the
default for `clean` and `--yes` as the non-interactive approval. `emu -provision` stays as the
bootstrap path with no server.

Desktop: a "Tooling" pane in `desktop/src/registry.rs`. It shows the inventory with sizes, a
badge for updates, stage/apply buttons with progress, and the cleanup plan with check boxes.
Every action goes through the existing confirmation sheet.

Crate boundaries **[open question]**: `sim-api` doesn't depend on `emu-sdk` today
(`crates/sim-api/Cargo.toml` names `emu-avd` only). `emu-sdk` depends on `emu-hvf` for the hole
punch (`crates/emu-sdk/Cargo.toml:19`, `lib.rs:523`). Either `sim-api` links `emu-sdk` (no
hypervisor code runs, but the crate graph grows), or the hole punch moves to a small host-fs
helper so `emu-sdk` drops `emu-hvf`, or `sim-api` drives `emu -provision`-style subcommands as a
child process, the way front ends already drive emu. Moving the punch is the cleanest. The
Apple side lives in a new macOS-gated module beside `ios.rs`, shelling out to `simctl`,
`xcodebuild` and `xcodes` (no new FFI).

### The farm (density and settle time)

- **Pre-staging:** in a maintenance window, `tooling_stage {lock}` downloads everything the lock
  names while devices keep running. `tooling_apply {when: "idle"}` switches each item as soon as
  its last device stops. Then the farm rebuilds goldens (`create` from each updated image once)
  and starts `simctl runtime dyld_shared_cache update` for new runtimes. Updates then don't land
  their first-boot cost on a test run's boot or settle time. `admission_check` and
  `boot_many {admission: wait}` already pace the boots that follow.
- **No surprise switches:** `auto` apply never happens with devices running from the target, and
  a lock file keeps hosts identical, so a regression across a farm comes from a change someone
  made, not a host that updated itself.
- **Disk as a density limit:** each runtime is 3.7 to 10.6 GB and each dense image 1 to 8 GB
  here. Compaction and unreferenced-image cleanup free room for more device data on the same
  disk.
- **Per-host record:** `history.jsonl` and the inventory belong in the farm's host report next
  to `host` health, so a failing host can be compared with a passing one by tool versions.

## 6. Prior art

- **Android Studio's SDK Manager** lists installed packages with update badges, filters by
  channel (Settings, Updates), shows package details and license acceptance before
  installing, and offers update notifications. Single-revision packages (`emulator`,
  `platform-tools`) are replaced in place, while versioned ones (`build-tools;X`, `ndk;X`) sit
  side by side. There's no rollback and no in-use check for running emulators.
- **`sdkmanager --update`** updates every installed package in place. `--channel=0..3` (stable,
  beta, dev, canary) includes channels up to that one, `--newer` lists only updatable packages,
  and `--licenses` accepts licenses **[sourced: developer.android.com/tools/sdkmanager]**. It's
  now deprecated in favor of the Android CLI's `android sdk install|list|update|remove`
  **[sourced: same page]**.
- **xcodes / Xcodes.app** cover listing, download, install, uninstall (to the Trash), select,
  aria2 downloads with up to 16 connections, `--experimental-unxip`, `.xcode-version`, and
  runtime list/download/install. They have no runtime delete and no JSON output **[sourced:
  `xcodes --help` 2.2.1, README]**.
- **`simctl runtime`** offers `add` (clone, not copy, when possible), `delete` with `--dry-run`,
  `--notUsedSinceDays`, `--unusable`, `--outdated` and `--keep-asset`, plus `unmount`, `verify`,
  `scan-and-mount`, `match list|set` and `dyld_shared_cache update|remove` **[sourced: simctl
  help, Xcode 27.2]**.
- **`xcodebuild -downloadPlatform / -importPlatform / -downloadAllPlatforms`** give the download
  and install split for runtimes **[sourced: `xcodebuild -help`]**.
- **Homebrew** separates update (fetch metadata) from upgrade (install). Old versions stay until
  `brew cleanup`, which runs after installs unless `HOMEBREW_NO_INSTALL_CLEANUP` is set and fully
  every 30 days. Downloads older than 120 days are removed (`HOMEBREW_CLEANUP_MAX_AGE_DAYS`), and
  there's `cleanup --dry-run` and `--prune=<days>`. `brew pin` holds a formula back
  **[sourced: docs.brew.sh/Manpage]**. simee's design borrows the check/stage split, the
  keep-until-cleanup default, dry-run cleanup and pins.

## 7. Plan

Issues in order. "cloud-ready" means Linux-able code with fakes and fixture manifests, no device
and no downloads. "needs-local" needs this Mac (Xcode, simctl, real SDK).

1. **tooling: inventory of Android SDK packages, AVDs, goldens and orphans (sim-api `tooling_inventory`, CLI `simee tooling list`)**
   covers images, renderer and SDK emulator (which one emu loads), platform-tools, AVD homes,
   orphan `.avd` directories, goldens, `.downloads`, allocated sizes, references and in-use state.
   **cloud-ready.**
2. **tooling: update check against the SDK manifests (`tooling_check`, Android)** (implemented, #860: `crates/emu-sdk/src/update.rs`, `crates/sim-api-tooling/src/tooling/check.rs`, docs/api.md) compares
   installed against newest per channel, records the install channel in a simee marker, never
   offers a downgrade, reports offline/stale state, and counts the method as open-world.
   **cloud-ready.**
3. **emu-sdk: split install into stage and apply, keep the replaced copy for rollback** adds
   `staged/` and `previous/`, `staged.json`, `history.jsonl`, and stops deleting older renderer
   revisions at install. **cloud-ready.**
4. **tooling: `tooling_stage`/`tooling_apply`/`tooling_rollback` for Android with the in-use check and `when: idle`** (implemented, #862: `crates/sim-api-tooling/src/tooling/change.rs`, `crates/sim-core/src/tooling_apply.rs`, docs/api.md; `when: idle` waits inside the call, as a cancelable task, rather than queuing; no download byte budget yet)
   adds the disk-space check, progress and cancel, and MCP confirm and LONG_RUNNING entries.
   **cloud-ready** (fakes); a device check follows post-merge.
5. **tooling: approval policy (`tooling_policy`, `tooling_pin`, lock file)** adds the
   `ask`/`auto`/`never` classes, the CLI prompt and `--yes`, the MCP policy tightening, and lock
   drift in `tooling_check`. **cloud-ready.**
6. **tooling: dry-run-first cleanup with plan tokens, and image compaction** covers candidates,
   reasons and protections; executes only the reviewed plan; punches holes in dense images.
   **cloud-ready** for logic, **needs-local** to run against this host's SDK.
7. **tooling: Apple inventory and check (Xcodes, runtimes, match mismatches, device sets)**
   (implemented, #865: `crates/sim-core/src/apple_tooling.rs` with fixtures from this host in
   `crates/sim-core/testdata/`, `crates/sim-api-tooling/src/tooling/apple.rs`, docs/api.md) parses `simctl runtime list -j`, `match list -j` and `list devices -j`, plus `xcodes` when
   installed. **needs-local** (fixture JSON from this host makes the parsing cloud-ready).
8. **tooling: simee's own Xcode selection (`developer_dir` pin exported as DEVELOPER_DIR)**
   means no sudo and no `xcode-select` changes. **cloud-ready** for config, **needs-local** to
   verify.
9. **tooling: Apple stage/apply: runtimes via xcodebuild -downloadPlatform + simctl runtime add, Xcode via xcodes (Apple ID never handled by simee)**
   adds the booted-device check before runtime delete/unmount and dyld cache pre-warm.
   **needs-local.**
10. **desktop: Tooling pane (inventory, updates, stage/apply progress, cleanup plan)** goes
    through the confirmation sheet. **cloud-ready** (headless `--snap` on Linux).
11. **farm: pre-stage and maintenance-window apply (lock file, golden rebuild, dyld cache)** plus
    a `docs/farm.md` section. Measure the post-update first boot and settle before claiming a
    win. **needs-local.**

## Open questions for the owner

1. Should updates cover the SDK's own `emulator` package (sdkmanager's), given that emu prefers it
   over simee's renderer, or should simee steer users to its renderer and leave `emulator/` to
   Studio?
2. Default channel: stable only, or follow the channel each package was installed from (the XR
   image here is from a preview channel)?
3. `auto` for farms: is a lock file (exact revisions) the required input for `auto`, or may
   `auto` follow "latest stable"?
4. Background checks in `simee serve`/`mcp`/desktop: on by default (daily, report only), or
   opt-in? This would be simee's first periodic network access.
5. Crate boundary: move the hole punch out of `emu-hvf` so `sim-api` can link `emu-sdk`, or keep
   provisioning in the `emu` binary and drive it as a child process?
6. Should simee remember every AVD home and device set it has used (a registry), so cleanup knows
   what references an image beyond the default homes?
7. Retention for `previous/` (rollback copies): 14 days, or until the next successful boot of
   each AVD on the new revision?
8. Is it in scope to offer deleting the user's own devices (old AVDs, never-used simulators), or
   should cleanup stop at tools and images?
