# Disk use and cleanup

Devices, system images and simulator runtimes add up: a Mac that runs lanes for a few weeks can hold
dozens of simulators, dozens of AVDs and a few runtimes of several GB each. `simee storage` shows
where the space goes, and `simee reclaim` frees it by a rule, after showing what it would delete.
Both are API methods (`storage`, `reclaim`, `storage_mark` in [api.md](api.md)), so the CLI, the
socket API and the MCP server ([mcp.md](mcp.md)) do the same thing.

## See it

```bash
simee storage                       # every item, largest first, then totals by kind and suggestions
simee storage --platform android --kind device
simee storage --json                # the method's result, for scripts
simee storage --no-sizes            # the same list at once, without measuring sizes
```

Measuring sizes is most of the time `storage` takes: every file under every item is counted. It is
walked by several threads at once (twice the host's cores, at most 16) sharing one queue of
directories, so one large tree (a system image) keeps them all busy; each directory is read once
per call, and only the items `storage` lists are measured (never an Xcode or the SDK's own
`emulator` and `platform-tools`, which `tooling_inventory` lists). Nothing is cached between calls:
the sizes are what is on disk now. On a terminal, `simee storage` shows what it is doing on stderr,
one line rewritten in place (`simee storage: 31 of 84 measured, ...`), and clears it before the
table; with `--json`, or when stdout or stderr isn't a terminal, it prints nothing but its output.
A call a running `simee serve` answers shows only its first line until the reply. The MCP tool is a
task, and reports the same steps as its status and progress.

Each row is one item: a device (an AVD or a simulator), an Android system image, an Apple
simulator runtime, a golden (`snapshot`, the base simee clones AVDs from), a recording, or a cache
(simee's renderer revisions, the SDK's `.downloads`). It says the size, when it was last used and,
when it can't be reclaimed, why: a running device, one in a link (a watch and its phone), an image
or runtime a device or an Xcode SDK uses, or something marked kept. Broken AVD stubs are listed
too (what a failed create or delete leaves):

- an `.avd` directory no `.ini` points at that is empty, or holds nothing but empty directories and
  empty lock or temp files (`*.lock`, `*.tmp`). One with a `snapshots/` or `data/` directory, any
  other file, or any file with a byte in it is not a stub: `--broken` never removes it (`simee
  tooling clean --device <path>` can, after its own checks);
- a `<name>.ini` that leads nowhere, resolved exactly as the emulator boots it: `path=` when it is
  a directory, else `path.rel=` (so an AVD home that was moved or copied, with a stale `path=` and
  a good `path.rel=`, is a device, not a stub). A `path=` on a volume that isn't there (an
  unmounted disk) can't be told, so it isn't listed as a stub. Whether one is in use comes from the
  same running check as its AVD's.

An AVD's emulator snapshots (`<avd>/snapshots/<name>`) are listed too, one `snapshot` item each with
`source: avd_snapshot`, the id `<avd>/<name>`, its size, and its directory's modification time as
last use. Their bytes are inside the AVD's `bytes` already, so `totals` counts them apart under
`avd_snapshot` and leaves them out of the grand `bytes`, `private_bytes` and `reclaimable_bytes`.
They are reclaimable, but simee never removes one on its own: no rule (`unused_days`, `orphaned`,
`created_by`, a `kinds` filter) selects a snapshot, only naming it in `items` does
(`simee reclaim <avd>/<name>`). A running or kept AVD protects its snapshots, and the removal
checks again that the AVD isn't running (a lock, or an emulator's advertisement: a `-read-only` boot holds no lock) and that the path is a plain directory directly in a
`snapshots/` directory. Removing a snapshot deletes only that directory; the AVD and its other
snapshots stay. A reclaim that chooses an AVD and its snapshot removes the AVD and counts its bytes once. The desktop lists them in their own `AVD snapshots` group, out of the bar. A boot that used the removed snapshot is a cold boot.

Last use comes from the tools' own records (simctl's `lastBootedAt`, the AVD's files), or from
simee's own when it is later: every device `boot` boots and every one `boot_many` boots or finds
running is recorded in `<state dir>/storage/booted.json` (the newest 2000), because simctl reports
`lastBootedAt` as never for most devices. Where there is neither, the item's directory
modification time stands in. The JSON says which (`last_used_from`: `inventory`, `simee` or
`mtime`). A boot record that can't be read is a note, and last use comes from the tools alone.
`bytes` is the allocated bytes per item. APFS clones (an AVD cloned from a golden, a
simulator cloned from another) share blocks, so totals of `bytes` are an upper bound of what
deleting frees. On macOS each device and golden also has `private_bytes`: what deleting that item alone frees
(`getattrlist` `ATTR_CMNEXT_PRIVATESIZE`, which needs no root), summed per file under it, and
`totals` and the plan's `reclaimable_bytes` use it. A file APFS compresses reads 0 there, so those
count their allocated bytes. A family of clones all shares the same blocks, so each member's
private bytes are near zero and their sum is a lower bound of what deleting them all frees; the
exact figure is free space before and after. Images, runtimes and caches (deleted whole or by a tool), and every item off macOS, have no
`private_bytes`, and `bytes` stand. A volume that doesn't report a private size (not APFS) counts
allocated bytes per file, so there `private_bytes` equals `bytes`. `totals`' `reclaimable_bytes`
uses it too, so `storage` and `reclaim` agree.

## Free it

```bash
simee reclaim --broken                    # the plan: what goes, what is kept and why, what it frees
simee reclaim --broken --run              # the plan, one question, then the deletion
simee reclaim --unused 14d --kind device  # devices not booted in two weeks
simee reclaim --orphaned                  # images and runtimes no device uses, devices whose runtime is gone
simee reclaim --created-by lane           # devices tagged as made by lanes or tests
simee reclaim lane-1 0D2C...-UDID         # named items
simee reclaim --trim                      # shut-down simulators lose their logs and caches, and stay
simee reclaim --dedupe                    # their identical files become clones of one copy, and they stay
```

Every rule given must hold, and `--kind` and `--platform` narrow further. A reclaim is a dry run
unless `--run` (or `--plan-token` from an earlier plan) says otherwise, and a run asks first
(`--yes` answers for a person who already agreed). A run always reads the plan again and shows it
before the question, on stderr with `--json` (stdout stays the one JSON result); a `--plan-token`
the fresh plan doesn't match deletes nothing and asks nothing. A rule's run carries the plan's token: when what
the rule selects changed since the plan (a device was booted, another was created), nothing is
deleted and the new plan is shown instead.

A `reclaim` call with a parameter it doesn't take (`kind` for `kinds`, `orphan` for `orphaned`)
is refused and selects nothing: an ignored key would silently drop the narrowing it meant. Each of
`storage`'s suggestions carries its `rule` in exactly `reclaim`'s keys, and the command `simee
storage` prints for it is that rule as flags, so running a suggestion selects the items and bytes
its title names.

A reclaim reads every device set the inventory lists, so it can't be limited to one: with `--set`
or `SIMEE_IOS_DEVICE_SET` naming a set, `simee reclaim` is refused rather than reclaiming across
every set; name the devices instead.

`--orphaned` selects a device only when its image or runtime is known to be missing: an AVD says
whether its image is installed the way it boots (an absolute `image.sysdir` outside the scanned SDK
counts), and one that can't say (no SDK found, a config that can't be read, an image path on a
volume that isn't there) is never orphaned.

Never selected, whatever the rule: a running device or one whose state can't be told, a device in
a link, an image or runtime something uses, and anything marked kept. Each item goes the way simee
already removes it: devices through `delete`, stubs after a fresh check that they are still stubs,
recordings through `recording_delete`, and images, runtimes, goldens and caches through
`tooling_cleanup`, so its pins, lock file, Xcode pairings and tooling policy still apply.

## Trim a device instead of deleting it

`--trim` (`trim: true`) keeps the devices a rule selects and removes only data that comes back by
itself (#2751). Alone it selects every shut-down iOS simulator; with other rules (`--unused 7d`,
named UDIDs) it narrows like any rule, and the same protections hold: never a booted device (its
`device.plist` is read again, and no `launchd_sim` may run for it, right before each piece goes), a
linked or kept one, or one whose state can't be told.

| Piece | Where, in the device's `data` | Trimmed on | After a trim |
| --- | --- | --- | --- |
| `diagnostics` | `var/db/diagnostics` | every device | the unified log starts a new store; its history is gone |
| `caches` | `Library/Caches` | every device | written again on demand |
| `poster_store` | `Library/Application Support/PRBPosterExtensionDataStore` | `slim` devices | stays empty: slim keeps PosterBoard off |

A device runs `slim` when simee's launchd ledger for it (`simee-profiles` beside its launchd
overrides) has the profile applied and not undone. Only the entries of each directory go: the
directory stays, and a symlink is removed as itself, never followed. A device whose directory, `data` directory or a piece's parent (`Library`, `var/db`) is a symlink is refused with a "symlink" reason. The plan lists each device's
pieces and what they hold, and the token covers them: a device that would lose other pieces at run
time (its profile was applied or undone since) runs nothing and shows the new plan.

Left alone: `var/db/uuidtext` (the log's string tables, shared by every log) and the UAF model
assets (`private/var/MobileAsset/AssetsV2/com_apple_MobileAsset_UAF_*`, 1-2 GB a device). Those
come back even on a slim device that has subscribed to them: `assetsubscriptiond`, which slim keeps
on, downloaded 2.1 GB of them again within 10 minutes of a boot (iOS 27.2, a slim clone of a
long-used iPhone 17).

## Share identical files between devices

`--dedupe` (`dedupe: true`) keeps the devices a rule selects and replaces each of their files that
is byte-identical to another selected device's file of the same runtime with an APFS clone of one
copy (#2750). Devices of one runtime hold the same downloaded model assets, rendered wallpapers and
log string tables as separate copies; a clone shares the blocks until either side writes. Alone it
selects every shut-down iOS simulator, it narrows like any rule, the same protections hold as for a
trim, and it can't be combined with `--trim` (trim first: it removes data a dedupe would share).

What is matched: regular files of 64 KiB or more under each device's `data` directory, by content
(SHA-256, then byte for byte), never by path: a wallpaper rendered again lands under a new UUID
path with the same bytes. Only within one runtime and one volume. Within each group of identical
files, the first by device UDID then path stays and the others become clones of it.

Left alone: hard links (`nlink > 1`), SQLite databases and their journals (by name or by the
`SQLite format 3` header), symlinks (never followed, and the walk never enters a symlinked
directory or another volume), a device whose directory or `data` is a symlink, a device whose
runtime isn't known, and any pair whose extended attributes or file flags differ (`clonefile`
carries the source's).

Before each file, the run checks again that the device and every device it shares with are shut
down: their `device.plist` before every file (read again only when it changed; CoreSimulator
rewrites it as a boot starts), and that no `launchd_sim` runs for them before the first file and
then at most once a second (it asks `ps`). The first check that fails stops that device's run: the
files not reached are kept as they were, and the result is `stopped` with the bytes already
replaced (`freed_bytes`) and why (`stopped after 12 of its 40 files, the other 28 kept as they
were: device … isn't shut down`); a device stopped before its first file is `failed`.

Each replacement: both files are opened without following a symlink and must still be the plan's
(one link, the planned size, one volume) and compare equal byte for byte; the copy is cloned from
its open descriptor to a temporary name beside the file, which takes the replaced file's owner,
mode and access and modification times; right before the swap the replaced file must be unchanged
since the compare (inode, size, modification and change times); the clone and the file swap names
in one step (`renameatx_np` with `RENAME_SWAP`); the file, now under the temporary name, must still
be as it was compared, and the clone is read back against the plan's hash, or the two swap back so
a write that landed in between is never lost; then the file is removed. A file that fails any step
is left as it was, and the device's result says how many and why. Not kept: a replaced file's birth
time and inode number, and an ACL that differs from the shared copy's (ACLs aren't compared;
simulator data has none).

A run that dies between the clone and the removal leaves a hidden temporary file beside the file
(`.<name>.simee-dedupe-<pid>-<n>`) holding bytes the device already has. The plan's walk and each
run remove those whose name is exactly that pattern, whose process is gone and whose bytes are the
file beside it's, and never take one for a file to share; the plan counts them per device
(`temps_removed`), so a dry run can remove them. One whose bytes differ, or with no file beside it,
is kept and the plan names it (`temps_kept`). When swapping a file back fails, its original is
renamed to `.<name>.simee-dedupe-original-<pid>-<n>`, which no sweep matches, and the device's
result names it.

The plan lists, per device, the files it loses (`files`, `bytes`) and how many of its files others
share (`source_of`); a device that is only a source frees nothing, and a device with no identical
file is kept. The bytes are the replaced files' sizes, an upper bound of what the disk gains: two
devices cloned from one golden already share every file neither has written since, and replacing
one of those with a clone frees nothing. Every replacement is in the plan token.

What it pays for: the shared files are written once, so the sharing lasts on a device that stays
shut down or runs `slim`. A default-profile device renders its wallpapers again and downloads new
model assets on its next boot (one boot took a deduped clone's private size back from 96 MB to
596 MB, iOS 27.2, the issue's experiment), so dedupe right before parking devices, not before
booting them.

## On the desktop

The Tooling page (the left pane's bottom group) opens with **Disk use**: the total and what of it
is reclaimable, a bar of where the space goes by kind, and `storage`'s suggestions as buttons
(`Remove 3 devices not used in 2 weeks (18.4 GB)…`). Below them, Show the items lists every item
grouped by kind, sorted by size or by last use, each with its size, how long ago it was used or why
it stays (running, kept, linked, used by a device), a check box when a reclaim may take it, and a
Keep toggle (`storage_mark`).

Nothing is removed from a press: a suggestion or Remove selected first runs `reclaim`'s dry run,
and the confirmation sheet asks with its plan, naming what goes, what it frees and what is kept.
Only its yes runs that plan, with its `plan_token` and `confirm: true`; if the selection changed in
between, nothing runs and the new plan is asked about instead. The page reads `storage` after the
SDK's and Xcode's reads, the slowest last, with its progress on the page's line and a Cancel. The
grouping, sorting and wording are `sim_core::storage_page`; the headless scenes `pane-tooling`,
`tooling-disk-items` and `tooling-disk-confirm` render it.

## Keep and tag

```bash
simee storage-mark pixel_9 --keep          # never reclaimed (--unkeep undoes it)
simee storage-mark lane-1 --created-by lane
```

Devices made for tests and lanes can be tagged as they are made, so a cleanup never has to guess
from their names:

```bash
simee create lane-1 --platform android --system-image <image> --created-by lane
simee clone golden lane-2 --created-by lane
simee import golden.tar lane-3 --created-by lane
SIMEE_CREATED_BY=test scripts/my-e2e.sh   # every create, clone and import the script runs is tagged `test`
```

`create`, `clone` and `import` take `created_by`. Each writes the AVD's `config.ini` key (below)
on Android and a `storage_mark` tag on iOS, checks the tag before anything is made, and deletes the
new device again if the tag can't be written, so a device a lane made is never left untagged.
`simee reclaim --created-by lane` then selects those and nothing else. A copy never inherits its
template's or its bundle's tag: a person's clone of a lane's golden is theirs.

A kept mark keeps any item `storage` lists: devices, images, runtimes, recordings and stubs. Marking
an id `storage` doesn't list is refused and marks nothing (clearing a mark on something already
gone still works). Marks live in `<state dir>/storage/marks.json`. An AVD can also carry its creator in its
`config.ini` as `simee.created_by=test`. A marks file that doesn't parse stops every reclaim
until it is fixed, rather than forgetting what was kept.

## File systems

simee's directories can be on any mounted drive (options: [api.md](api.md)). `simee doctor` tries each one with small files, which it
removes again, and names what is missing. Its `volumes` rows (in `--json`) have every answer.

| Missing there | What happens |
|---|---|
| Clones | A device made from another copies its disks: slower, and it takes the space. `doctor` gives the size of the largest device there and about how long a copy of it takes |
| Holes (exFAT, HFS+) | Every disk takes its full size at once |
| Giving space back | Works; what a device frees stays taken |
| File locks | `emu` starts no device there, because two emulators could corrupt its disks |
| Unix sockets (exFAT) | A device's screen is served from the run directory instead. A camera there can't show another device's screen |
| Private files (exFAT, and drives macOS ignores ownership on) | Works; other users of the machine can read the files |
| Running programs (`noexec`) | The SDK and simee's helpers can't run from there |

Which file systems have what, tested by `scripts/check-volumes.sh`:

| | Clones | Holes | Locks | Sockets | Private files |
|---|---|---|---|---|---|
| APFS | yes | yes | yes | yes | yes |
| Btrfs, XFS with reflinks | yes | yes | yes | yes | yes |
| ext4, XFS without reflinks, tmpfs, NFS 4.2 | no | yes | yes | yes | yes |
| exFAT | no | no | yes | no | no |

Run the devices of a network drive from one machine only.

`scripts/ci/storage-boot.sh` boots a device on ext4, then moves it with `simee relocate` to XFS and to exFAT and boots it there.

## Moving a device

`simee relocate <device> <directory>` shows what a move would do, and with `--run` moves the device. It copies, checks the copy,
and only then removes the original; after a kill the same command finishes the move.

A simulator goes to another device set, which `--ios-device-set` names. What differs from an Android device:

- **It gets a new UDID.** CoreSimulator gives every copy its own; its name stays.
- **Its apps, their data and the device's settings come along.** The first boot rebuilds the list of installed apps, which holds full paths.
- **A golden, a linked simulator or a paired watch is refused.** Links don't reach into another set: `unlink` first.
- **Runtimes stay on the startup volume.** macOS lets nobody move them.

## A volume that moves to another host

Put what must outlive a machine on the volume, and what can be made again on the machine's own disk:

| On the volume | On the local disk |
|---|---|
| State: `SIMEE_STATE_DIR` | Cache: `SIMEE_CACHE_DIR` |
| The SDK with its system images: `ANDROID_HOME` | Locks and sockets: `SIMEE_RUN_DIR` |
| Devices: `SIMEE_AVD_DIR` | |
| Kept downloads, if you want them: `SIMEE_DOWNLOAD_DIR` | |

Mount it at the same path on every host, and use it from one host at a time: a file system such as ext4 or XFS is damaged when two
hosts mount it at once. simee can't see that a device runs on another host.

The next host then boots the devices without downloading anything, also when the last one went away while they ran. PID files left by
the old host don't count there, on Linux. On macOS, one that names a PID now used by another program can still make a device look
running if your home folder moved along; remove `~/Library/Caches/TemporaryItems/avd/running/pid_<pid>.ini` then. What a device loses
when its host goes away depends on `emu -disk-cache`: by default nothing its apps had synced, with `unsafe` up to everything since its
last orderly stop.
`scripts/ci/moved-volume.sh` tests this on Linux with namespaces standing in for the hosts.

## A full disk

When the host has no space left for something an Android guest writes, the write waits. `emu` tries it again twice a second until there is
space, so nothing is lost. Everything else the guest does goes on: reads, writes to blocks that already have space, flushes. Apps that
wait for the write look hung, and may crash if it takes minutes; Android itself ran on through a wait of 9 minutes.

- `emu` says so once when it starts and once when it ends; `simee info` has `disk_full` meanwhile (the disk, its image file, how many
  writes wait and for how long), and so does the console's `disk status`.
- Shutting the device down still works. The waiting writes fail then, and `emu` says how many.
- Only "no space" and "over quota" wait. Any other write error goes to the guest at once.

What simee itself writes fails with an error instead of waiting:

- A clone leaves no half-made image behind.
- A download names the disk and what is free. What arrived is kept, and the next try goes on from there.
- A recording's event tracks end at the last whole line that fit, and can be read on the full disk.

## A drive that isn't there

A directory option can name a place on an external drive or an attached volume. While that isn't mounted:

- simee and `emu` refuse with the code `volume_missing` and name the drive. Nothing is written at its mount point, where it would fill
  the system disk. An option for devices, images or tools stops only the calls that make or start devices or install something.
- simee knows that a drive belongs there from `/Volumes/NAME` on a Mac, `/media` and `/run/media` on Linux, `/etc/fstab`, or from the
  last time it used the directory (`mounts.json` in the state directory). Give a volume that holds the state directory itself an
  `/etc/fstab` line: simee can't remember that one.
- An Android device whose drive goes away while it runs stops within a few seconds, and `emu` says why. Other devices go on. With the
  drive back, boot it again.

An x86-64 device on QEMU (`-accel off` with that board) isn't stopped: QEMU handles its disks itself.

## Slow disks

simee works on spinning disks and throttled network volumes; boots and stops take longer there. `simee shutdown` waits while a device
writes its disks out, for up to 10 minutes. A boot may take 300 s (`--timeout` sets another limit).

Boot several devices at once (`simee boot-many`), on most slow disks too: with three devices that finished well before one after
another. The exception is a disk that serves only about 120 requests a second (a single spinning disk or a small network volume).
There, one of three devices often came up with Android's "System UI isn't responding" dialog, which fails that boot, and the gain in
time was small or none. Boot one at a time on such a disk (`--concurrency 1`), and give a boot more time if it needs it
(`--timeout`). simee doesn't measure the disk or lower the number itself. More than three devices at once weren't measured, and
neither were iOS simulators on a slow disk.

A guest's `fsync` waits for the drive once the device's first boot is over: boots take about as long, but an app that syncs many
small files waits for a slow disk each time. With `emu -disk-cache unsafe` it doesn't wait, which has a price when the host dies:
[farm.md](farm.md#with-no-notice).

To see how many requests your disk serves while devices boot, run `iostat -x 1` on Linux (`r/s` and `w/s`) or `iostat -d 1` on macOS (`tps`).

## Not yet

- `private_bytes` counts every file whose blocks are shared as shared, even when the clone it was shared with is gone (APFS keeps the flag), and doesn't group a clone family to count each shared block once.
