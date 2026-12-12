# AutoMobile's iOS provisioning defaults, and simee's `automobile` profile (#871)

What AutoMobile ([kaeawc/auto-mobile](https://github.com/kaeawc/auto-mobile), read at `9064fa8e98`)
changes on an iOS simulator it provisions, how that compares with simee, and the option simee
gained for it. References are `path:line` in that repository.

## What AutoMobile applies

AutoMobile changes almost nothing on a new simulator. Its one default is a launchd profile written
before the first boot; everything else is opt-in or happens when a pooled session is released.

| what | how (domain / key / value or command) | when | default | why (source) |
| --- | --- | --- | --- | --- |
| Wallpaper rendering off | `com.apple.PosterBoard` => `true` in `/private/var/tmp/com.apple.CoreSimulator.SimDevice.<UDID>/disabled.plist` (AutoMobile writes it as a binary plist, where launchd_sim's own files are XML, and simee's reader leaves a binary one alone; directory 0700, merged with what's there, atomic rename) | after `simctl create`, before the first boot | on (`minimal`) | Poster extensions and PosterBoard were about 120 of 775 first-boot CPU-s; -25 % alone. `src/utils/ios-cmdline-tools/SimulatorPrebootProfile.ts:26-44,153-167`, `src/utils/iosDeviceResourceCatalog.ts:5`, `docs/devlog/2026-10-24-simulator-load-reduction-measurements.md:74,106` |
| Widget refresh off | `com.apple.chronod` => `true`, same file | same | on (`minimal`) | -23 % alone (devlog, same file). `iosDeviceResourceCatalog.ts:6` |
| Live Activities off | `com.apple.liveactivitiesd` => `true`, same file | same | on (`minimal`) | With the two above: 442 against 775 CPU-s, -43 %, quiet about 100 s sooner (`docs/devlog/2026-10-24-simulator-load-reduction-defaults.md`, Decision). `iosDeviceResourceCatalog.ts:7` |
| Profile selection | `AUTOMOBILE_IOS_PREBOOT_LEAN_PROFILE` = `minimal` (default), `none`, `catalog-cpu` | read at creation | `minimal` | Owner decision 2026-10-24 (#15287). `src/config/envDevices.ts:234-238`, `SimulatorPrebootProfile.ts:77-87` |
| `catalog-cpu` profile | `minimal` plus healthServices (5 labels), photoAnalysis, assistantSuggestions (5), appleIntelligence (4), searchIndexing (5): 23 labels | before the first boot | off | -50 % but removes Health, Apple Intelligence and search, so opt-in. `SimulatorPrebootProfile.ts:31-40`, `iosDeviceResourceCatalog.ts:8-86` |
| apsd log suppression | `<set>/<UDID>/data/Library/Preferences/Logging/Subsystems/com.apple.apsd.plist`: `DEFAULT-OPTIONS.Level.Enable` = `Persist` = `off` | before the first boot | off (`AUTOMOBILE_IOS_SUPPRESS_APSD_LOG`) | Log volume only; no CPU win claimed. `SimulatorPrebootProfile.ts:185-214`, `envDevices.ts:240-245` |
| Settled template clones | `simctl clone` of a booted-once, shut-down template, UDID relocated | creation | off (`AUTOMOBILE_IOS_TEMPLATE_CLONE`) | -46 % alone, but clones shared Safari data (#15327). `envDevices.ts:228-233`, `docs/how-it-works/plat/ios/simulator-load-reduction.md` |
| Where it runs | `applyPrebootProfile` after every create, and `exactDeviceProvisioning` with the request's `resources` | creation | | `src/devices/deviceProvisioning.ts:953-968`, `src/devices/exactDeviceProvisioning.ts:628-632` |
| Host state removed | the `/private/var/tmp/...<UDID>` directory | after delete | | `SimulatorPrebootProfile.ts:215-229` |
| Calendar guard | refuses `calendarServices: disabled` on a running simulator (booting out calaccessd spins MobileCal); allowed before first boot | `setDeviceResources` / provisioning | | `src/utils/iosDeviceResourceHazards.ts:17-22` |
| Pool release baseline | `simctl keychain reset`, `privacy reset all`, `ui appearance light`, `ui content_size large`, empty pasteboard, journaled installs uninstalled | when a pooled session is released (`reuse.ios.mode: "minimal"`) | pool mode only | Return a reused simulator to simulator defaults. `src/daemon/sessionBroker/iosMinimalReset.ts:22-28,150-162` |

Searched for and not found as provisioning defaults: keyboard autocorrect, prediction or
autocapitalization `defaults write`s (AutoMobile only reads `com.apple.Preferences` `Keyboard*`
keys to detect session residue, `src/utils/ios-cmdline-tools/SimulatorResidueReader.ts:21-31`),
hardware keyboard, slow animations or reduce motion, Siri, analytics, location or permission
prompts, iCloud, notifications, and status bar overrides. Those exist only as on-demand tools
(`setDeviceResources`, preferences, accessibility, status bar, permissions) or in session revert.

## Compared with simee

simee already had the mechanism: `boot {profile}` writes a profile's disables into the same
`disabled.plist` before booting a shut-down device (and passes them as the boot's `disabled_jobs`
on iOS 18.0, whose launchd reads `/private/tmp`), then reads back what launchd used, and
`profile {name}` disables and boots out the jobs on a booted device
(`crates/sim-api/src/ios.rs`, `boot_device`, `preset_profile`, `apply_profile`).

| | AutoMobile `minimal` | simee `slim` | simee `automobile` |
| --- | --- | --- | --- |
| PosterBoard | off | off | off |
| chronod | off | off | off |
| liveactivitiesd | off | **kept** (Live Activities) | off |
| other jobs | none | 71 more (Siri, Health, Store, watch companions...) | none |
| written | at create | at boot (shut-down device) | at create, or at boot |

Overlaps: `slim` holds two of AutoMobile's three. Gaps: `slim` keeps liveactivitiesd, and simee
had no create-time write. AutoMobile's `catalog-cpu`, apsd log suppression and clones are opt-in
there and not copied: `slim` already covers most of `catalog-cpu`'s labels with simee's own
measurements, and `clone` exists as a method.

## The option

A second launchd profile, `automobile`, beside `slim`:

- The data is a table in `crates/sim-trace/src/launchd_profiles.rs` (`AUTOMOBILE`: three `Job`s
  with AutoMobile's measured savings and what breaks), checked at compile time like `SLIM`.
  liveactivitiesd moved from `KEPT` to `SLIM_KEPT` (left on by `slim`), since AutoMobile itself
  turns it off and no simee method needs it.
- `create {profile}` (iOS) writes the disables right after creating the device, before any boot,
  as AutoMobile does: any later boot, `simctl boot` and AutoMobile's included, starts without the
  jobs (iOS 18.6 and newer read that file). The result carries `profile: {name, preset, path}`, or
  `preset_error` with the device still made. An unknown name fails before anything is created;
  Android refuses the parameter.
- `boot {profile: "automobile"}` and `profile {name: "automobile"}` work as for `slim` (a booted
  device, or a clone, whose database has none of them).
- No respring or reboot is needed when written before the first boot. On a booted device
  `profile` boots the jobs out at once; how the screen looks after that wasn't checked.

Why a profile rather than a new method or a `provision` flag: AutoMobile's default is exactly a
set of launchd labels written before the first boot, which is what simee's profiles are; a profile
reuses the preset, read-back, undo and keep-list checks, and the CLI and MCP get it from the
method table. Default behavior is unchanged: without `profile`, nothing is written.

## Device evidence (2026-11-29, iOS 27.2, iPhone 17, Xcode 27.2)

- Without the option (`simee create`, then `simctl bootstatus -b`): no `disabled.plist`; after
  settling, `launchctl list` showed PosterBoard, chronod and liveactivitiesd running, none in
  `print-disabled`; the home screen drew its wallpaper and live widgets.
- With `simee create ... --profile automobile`: `disabled.plist` held the three labels before
  boot; after a plain `simctl bootstatus -b` boot, `print-disabled system` listed all three
  `disabled`, `launchctl list` none of them, no such process; the home screen was black with blank
  widgets; settle took 52 s against 92 s for the baseline (one run each, not a benchmark).
  `simee profile <udid> automobile` then answered `disabled=3 failed=0`.

## Not in simee yet

- AutoMobile's pool release baseline (keychain, privacy, appearance, content size, pasteboard)
  is per session, not provisioning; simee has each piece as a method but no combined reset.
- apsd log suppression (a logging preferences plist) has no simee method.
- AutoMobile's `setDeviceResources` resource names (`wallpaperRendering`, ...) aren't simee
  parameters; simee names profiles, not groups.
