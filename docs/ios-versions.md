# Supported iOS and tvOS versions

**iOS 27.2 is the only iOS version simee is tested on now** (owner decision, 2026-12-26). The results
below for iOS 18.0 through 27.1 were true on the dates given with them and are not run again, so a later
change may have broken one of those versions without anyone noticing. simee doesn't refuse an older
runtime for that; where it does refuse one, the method says so.

What worked on each simulator runtime, run feature by feature against a fresh device of
each. Measured 2026-11-26 on an Apple silicon Mac (M3 Max, macOS 26.6.2) with Xcode 26.6
(17F113, CoreSimulator 1174.21). The host was heavily loaded by other work that day, so no timings
are given here; see [benchmarks.md](benchmarks.md) for those.

How: `simee create` an iPhone 16 (iOS 18), iPhone 17 (iOS 26 and 27) or iPhone Duo (the only
device type of the iOS 27.1 and `iOS-27-2-iPhone19-4` runtimes), `simee boot`, wait a minute, then
`scripts/ios-matrix.sh <udid>`, `scripts/parity.sh <udid>` and
`SIMEE_E2E_UDID=<udid> cargo test -p simee --test e2e`; frame callbacks with
`cargo run -p simee-coresim --example frame_watch -- <udid>`. The AutoMobile harness
(`scripts/automobile-harness.sh`) ran on the oldest and newest runtimes.

Observe's keyboard `type` on iOS is read from the keys (docs/observe.md "Keyboard"). For each new
runtime, capture the keyboard keys per field type like `crates/sim-a11y/testdata/a11y-ios-keyboard-keys-*.json`
and add it to `IOS_KEYS` in `crates/sim-a11y/src/keyboard_tests.rs`: its tests fail if the number pad's
blank key gets a label (the phone-pad rule, #2837) or a layout reads wrong.

## A new Mac

With nothing but simee on the Mac, from no Xcode to a simulator:

1. Run `simee tooling setup --xcode 27.2`. It shows what it will do, with the page it opens and the license it
   accepts, and asks once.
2. Your browser opens at developer.apple.com. Sign in with your Apple Account there. simee doesn't see that
   page, your account or your password.
3. The browser downloads one file, `Xcode_27.2.xip` or a name like it: a few gigabytes (Xcode 27.2's is
   2.0 GB). Leave it in Downloads. simee waits, checks that the file is Apple's, and installs it.
4. When macOS wants your password for the license, simee stops and prints the command. Run it in your terminal,
   then run the command of step 1 again: it goes on where it stopped. The simulator runtime comes last.

You need no Homebrew and no other tool. If the download takes more than 30 minutes, or simee can't open a browser
(over SSH, for example), it stops and prints the address: open it in any browser, put the file in Downloads on that
Mac, and run the same command again. The first time, macOS may ask whether your terminal may read Downloads. If you
say no, move the file to another folder and run `simee tooling xcode install 27.2 --xip <file>`.

The downloaded file stays where it is. You can delete it once Xcode is installed.

Not yet: this whole path hasn't been tried on a clean Mac, with a real sign-in and download. Its parts are tested with
stand-ins for the browser and for Apple's tools. It also hasn't been tried whether Safari expands the `.xip` by itself and
leaves only `Xcode.app` in Downloads. If it does, simee says so and installs nothing from that app: turn off Safari's
"Open 'safe' files after downloading", move the app out of Downloads, and run the command again.

## Set up Xcode

`simee tooling setup` (the API's `tooling_setup_plan` and `tooling_setup`, #1357) gets a Mac to an
Xcode and its simulator runtimes. It
plans first from what is there: each
Xcode with whether its license is accepted and its first launch done, the runtimes its SDKs are
paired with, and the `xcode-select` path; it also shows `xcodes`, `aria2c` and Homebrew with their versions, and
needs none of them. The plan is the exact commands, in order:

| When | Command |
| --- | --- |
| `--xcode` names a release that isn't installed | `simee tooling xcode install 26.4 --dir /Applications`, which setup runs itself: [your browser gets the file](#through-your-browser) |
| The same, with `--backend stock` | `xcodes install 26.4 --directory /Applications --experimental-unxip --no-superuser --no-color` (with `--aria2 <aria2c>` when that is installed). `xcodes` has to be installed already |
| The license isn't accepted | `sudo <Xcode>/Contents/Developer/usr/bin/xcodebuild -license accept` |
| The first launch isn't done | `sudo <Xcode>/Contents/Developer/usr/bin/xcodebuild -runFirstLaunch` |
| `--select`, and `xcode-select` names another | `sudo /usr/bin/xcode-select -s <Xcode>/Contents/Developer` |
| A `--runtime` (default iOS) isn't paired with an installed runtime | `<Xcode>/Contents/Developer/usr/bin/xcodebuild -downloadPlatform iOS` |

Without `--xcode` it sets up the Xcode simee uses, else the one `xcode-select` names, else the
newest installed. The plan also names every license it accepts: the Xcode and Apple SDKs
Agreement, with its version (`licenseID` in the app's `LicenseInfo.plist`) when the Xcode is
installed already; it covers the runtimes `-downloadPlatform` fetches.
A `--runtime` outside `--os`, or outside the host's `SIMEE_APPLE_OSES`, is refused ([farm.md](farm.md#only-the-oses-a-host-serves)).

**One consent.** The plan carries a token that hashes the options, every command and the page a browser is sent to. The CLI shows
the plan and asks once; `--plan-token` runs a plan reviewed earlier. `--json` goes only with
`--plan` (the plan as JSON) or `--plan-token`, so the question is never asked for a plan you
haven't seen. Planning installs and runs nothing, but saves the plan under its token in
`<state dir>/tooling/setup/plans/` (the newest 20, none older than a day), which a run checks its
token against. The API runs nothing without
the token, and a plan that changed (another Xcode, a new step) needs a new one. A plan that is a
part of the reviewed one, because steps were done since, runs what is left. A plan saved by an older simee that
installs Homebrew or `xcodes` runs nothing and shows the new plan. The MCP server asks the
user before every `tooling_setup`, so an agent can't accept a license on its own.

**What stays yours.** For a user who can use sudo, a step that needs root runs as `sudo -n`: when sudo wants a password the run
stops and names the command to type in your terminal, then `simee tooling setup` again finishes the
plan. You sign in to Apple on Apple's page: simee never reads, stores or types your account or
password. With `--backend stock`, when xcodes has no session, the run stops and asks you to run `xcodes signin` in your own
terminal. One run at a time: a second `tooling setup` while one runs is refused (`run.lock`). Each
command runs in its own process group, so cancelling the call stops what it started (xcodes and its
downloads, sudo and the command it runs): SIGINT, then SIGTERM and SIGKILL 5 seconds apart. Each
step (a failed one with its exit status and reason) and each accepted license (name, version,
Xcode, time) is logged to `<state dir>/tooling/setup/log.jsonl`, which only you can read (0600, in
a 0700 directory).

**Runtimes from a shared cache.** `simee tooling stage --platform ios` can take a runtime from a cache the hosts share
before it asks Apple: a directory, an https mirror, or a bucket on AWS or a compatible store
(`--cache s3://bucket/prefix`, #6014), which it reads with the host's own credentials. `--cache-write` stores a runtime this host fetched in the bucket (#6104).
The hash simee checks is the cache's own, so give the hosts that don't fill it a read-only role: [farm.md](farm.md#a-shared-runtime-cache).

**A user without sudo.** When an Xcode has to be downloaded first, the plan is `blocked` and nothing is downloaded:
this user couldn't accept its license. An administrator installs it (`simee tooling xcode install 26.4 --dir
/Applications`) and runs the script below, and then setup goes on. With the Xcode there already, a service user that is neither root nor in the `admin` group can't take the
license, first-launch and `--select` steps, and simee doesn't try `sudo` for one (#6016). The run
does what needs no root, then ends with `status: needs_admin` and the path of
`<state dir>/tooling/setup/xcode-prepare.sh`. That file is the service user's, so an administrator
copies it to where only root can change it, reads the copy and runs the copy:

```bash
sudo /usr/bin/install -o root -g wheel -m 0600 <path> /private/var/root/simee-xcode-prepare.sh
sudo /bin/cat -v /private/var/root/simee-xcode-prepare.sh
sudo /bin/sh /private/var/root/simee-xcode-prepare.sh --accept-license
```

Once that has run, the same call goes on to the runtimes without sudo; an image that comes prepared
never needs it. `simee tooling xcode prepare --print` (`tooling_xcode {prepare: "plan"}`) prints the
script at any time; `--xcode 26.4` for another installed release, `--select` for `xcode-select` too.
The script:

- takes, as root, only an Xcode in `/Applications` and on its volume. For one elsewhere simee
  makes no script and says so (`script` is null).
- runs nothing of an Xcode that someone other than root or the administrator running it could change:
  every file of the app, and each folder above it, belongs to one of the two (the second only when in
  the `admin` group) and is writable by no other user or group (`wheel` and `admin` may write). The app
  has no access lists and no link that leads out of it. An Xcode from the App Store, or one that
  administrator put there, passes. For any other an administrator installs a fresh copy from Apple in
  `/Applications` and makes a new script.
- names the agreement and its version (`licenseID`) and accepts it only with `--accept-license`;
  without the flag, or when the Xcode's `licenseID` isn't the one it names (or couldn't be read), it accepts nothing.
- does only what `xcodebuild -license check` and `-checkFirstLaunchStatus` say is missing, so it can run
  again, in an image build or from configuration management. With nothing left it needs no root.

`simee doctor` (`xcode.installed`) and `tooling_check` (`xcodes`) say for each installed Xcode
`license_accepted`, `first_launch_done` and `needs_root`, `null` where it couldn't be asked. A sudo rule
written for a user outside `admin` can't be read without root: with one, run `simee tooling setup
--try-sudo` (`try_sudo: true`).

With `--backend stock`, xcodes downloads with aria2 when it has one; simee hasn't measured the difference, so it states no
speedup.

## Move an installed runtime

`simctl runtime add` takes a copy of the disk image an installed runtime runs from, so one Mac's runtime can fill
[a farm's cache](farm.md#a-shared-runtime-cache) (`simee tooling stage --platform ios <os>:<build> --source installed --cache <cache>`, #6183).
`simctl runtime list -j` says where the image is (`path`), by the runtime's `kind`:

| `kind` | How it came | `path` |
| --- | --- | --- |
| `Disk Image` | added from a `.dmg` | `/Library/Developer/CoreSimulator/Images/<uuid>.dmg` |
| `Patchable Cryptex Disk Image` | through Apple's MobileAsset service | `/System/Library/AssetsV2/com_apple_MobileAsset_<OS>SimulatorRuntime/<hash>.asset/AssetData`, or the `.dmg` in its `Restore/` folder |

A MobileAsset's `Restore/` has one `.dmg` signed by Apple (`iOSSimulatorRuntime_Cryptex.dmg`, or a name like `094-56758-089.dmg`) and a
`Restore.plist` whose `ProductBuildVersion` is the runtime's build.

What was run, in December 2026:

- macOS 26.7.3 with Xcode 26.6: the `.dmg` of iOS 26.2 (23C54, `Patchable Cryptex Disk Image`) was copied, the runtime deleted with
  `simctl runtime delete`, and `simctl runtime add <copy>.dmg` made it `Ready` again, now as a `Disk Image`. A device booted on it.
- macOS 27.3 with Xcode 27.2: `simctl runtime add` verified a copy of the watchOS 26.5 image (`signatureState: Verified`) and refused it
  only because that runtime was installed.
- The whole way with simee's own commands, on macOS 26.7.3 with Xcode 26.6: iOS 26.5 (23F77, `Patchable Cryptex Disk Image`, 10.6 GB) was
  stored with `--source installed` in 41 s, its build checked against simctl's list and `Restore.plist`. The runtime was deleted, staged
  with `--source cache` and added with `simee tooling apply`. It came back `Ready` as a `Disk Image`, and a device booted on it.

**Not tried:** each of these was done on one Mac. Adding the copy on another Mac than the one it came from, or on another
macOS version, is untried: try one host before a farm relies on it.

## A project's Xcode

A project says which Xcode it builds with in `.xcode-version` (the file `xcodes` reads: one release, such as
`27.2` or `16.0 Beta 3`) or in `.simee/tooling.toml`:

```toml
xcode = "27.2"
xcode_xip_sha256 = "<64 hex digits>" # optional: the SHA-256 of that release's .xip
```

When simee installs that release from the project's directory ([below](#list-install-and-remove-xcodes)), the `.xip`
must have this digest, wherever it comes from. `--xip-sha256` may repeat it; one that differs is refused.

- The digest belongs to the `xcode` in the same file, or without one to the `.xcode-version` beside it. A digest of
  another release isn't used, nor is one that has neither: the install's `note` then names the file.
- It counts even when the project uses another release. simee looks from the working directory up to the repository's
  root or the home folder and takes the nearest digest of the release it installs.
- A `.simee/tooling.toml` on the way that can't be read may have the digest, so the install is refused, whichever release
  it is of. Mend the file or give `--xip-sha256`. One above the file that has the digest doesn't matter, nor does any of
  this for a release that is installed already.

simee takes the first of these that works: `DEVELOPER_DIR`, the project's file, simee's own pin
(`simee tooling xcode <path>`), the `xcode-select` selection, the newest installed Xcode. `simee tooling xcode`
says which one decided and names the file. Without a project file nothing is different.

- **Which file.** The nearest one at or above the working directory, up to and including the repository's
  root (the directory with `.git`) or the home folder. In one directory `.xcode-version` decides; a
  `.simee/tooling.toml` that names another release gets a warning.
- **A release that isn't installed.** The newest installed Xcode of the same major stands in when it is newer
  (`26.6` for `26.5`), with a warning; a beta does so only when no final release can. An older one or another major never does: the file is passed over,
  the reason says so, and simee goes on with the next in the order.
- **Several apps of that release.** The one simee's pin names, then `xcode-select`'s, then the smaller path. An
  app with "beta" in its name comes last, or first when the file asks for a beta; which beta isn't checked.
  A beta for a final release, or the reverse, gives a warning.
- **A file that doesn't read or parse**, or is larger than 64 KB, selects nothing and gives a warning. Only
  `simee tooling xcode remove` fails over it, since it may pin the Xcode to remove.
- **Warnings** go to stderr, or to the server's log, once per process for each message.
- **`build_app`** uses the file of the project it builds, wherever it is called from.
- **Through a server.** The working directory is that of the process that does the work. `simee tooling xcode` always
  runs in the caller. A command that a `simee serve` runs, `simee mcp` and the desktop use their own directory: a
  server started by `SIMEE_AUTOSTART` runs in `/`, so it has no project. `simee doctor` and `simee tooling inventory`
  then report the server's Xcode, the one its device commands use. To use the project's, run the command with
  `--in-process`, or set `DEVELOPER_DIR` for both.

`scripts/xcode-env.sh` picks the same way for simee's own scripts. It reads only the `xcode` line of
`.simee/tooling.toml`, so it doesn't notice a mistake elsewhere in that file.

## List, install and remove Xcodes

`simee tooling xcode list` (`tooling_xcode` with `action: list`, #3662) shows the Xcodes installed in
`/Applications` and `~/Applications`, each as `removable` or with what blocks it, and the releases
Apple has published. Apple publishes no machine-readable list, so the releases come from
[xcodereleases.com](https://xcodereleases.com/data.json), the feed `xcodes` reads. The answer names
that source and where it came from (`origin`: cache, network or stale cache). The feed is cached for
a day under the state dir; `--refresh` fetches again, the response is capped at 8 MiB, and a failed
fetch leaves the installed list with `available_error` (an older cached copy answers when there is
one). Final releases are shown unless `--prerelease`.

`simee tooling xcode remove <16.2 | app path>` (`action: remove`) moves the app to `~/.Trash`, never
deleting it. It refuses, naming every reason at once:

| Reason | Where it comes from |
| --- | --- |
| The Xcode in use, here and outside this project | `DEVELOPER_DIR`, a project's file, simee's pin, `xcode-select` or the newest installed: the reason `tooling_xcode` reports |
| simee's own pin | `<state dir>/xcode-pin` |
| A project's pin | the nearest `.xcode-version` or `.simee/tooling.toml` `xcode` key at or above the working directory; the answer names the file. A pin names a release, so it holds every app of that version. A file that can't be read or doesn't parse holds every Xcode until it is fixed |
| A booted device | any booted device in the default device set while the running CoreSimulatorService executes from that Xcode, or while it can't be told which Xcode that is |

`--dry-run` checks and moves nothing.

`simee tooling xcode install 27.2 --xip <file | folder>` (`action: install`) installs a final release
from a `.xip` you downloaded from [developer.apple.com](https://developer.apple.com/download/all/), with
no Homebrew, `xcodes` or Apple ID on the host. In a folder it takes the one named for the release
(`Xcode_27.2.xip`, `Xcode_27.2_Apple_silicon.xip`), on Apple silicon the Apple silicon one first. `--from <address>` downloads it
[from your server or bucket](#from-a-server-or-a-bucket). Without either,
[your browser gets the file](#through-your-browser).

1. It copies or downloads the `.xip` into a private folder on the destination's volume (`.simee-xcode-install-<uid>`)
   and reads only that copy.
2. `--xip-sha256 <hex>`, or a [project's](#a-projects-xcode) `xcode_xip_sha256`: another digest is refused. It is recommended: Apple's signature says the file is
   Apple's, not that it is the file you chose. The answer has `pinned: true`, and `digest_file` when the project's file had it.
   With neither, every other check still runs, and the answer has `pinned: false`, a `note` that says so, and the digest to pin.
3. `pkgutil --check-signature` must say Apple's own signature. A Developer ID one is refused.
4. The archive is expanded, the app must be the release and build it says, no beta, and must pass
   `codesign` as Apple's Xcode.
5. One rename puts it at `Xcode-27.2.0.app` in `--dir` (default `SIMEE_XCODE_DIR`, else `/Applications`).

A check that fails ends the install. It never replaces an app: one that is in the way is refused, and an
installed release answers `already_installed`. A failed or canceled install (Ctrl-C) removes its folder; after a
crash the next install into the same folder does. A folder that can't be removed is named (`leftover`).
A release candidate calls itself by the final version, so it is refused only when the releases this host knows
(`xcode list --refresh`) have its build; `release_checked: false` says they don't. `--pin` also saves it as simee's pin, which decides wherever no project file names a release.

| `--backend` | Reader |
| --- | --- |
| `native` | simee's own, in this process. It checks the archive's checksums and the free space first |
| `stock` | `/usr/bin/xip --expand`. It asks for free space of 3 times the `.xip`, an estimate. `xip` works in `~/Library/Group Containers/group.com.apple.xip.PKSignedContainer`; a canceled one leaves files there, and the answer says so |
| `auto` (default) | `native`, and `stock` only for a format `native` doesn't read (`fallback_reason`), never after a failed check |

Both write the files with macOS's file system compression, so Xcode 27.2 takes 3.6 GB with `native` and
4.0 GB with `stock`, not the 9.8 GB it takes uncompressed. Both keep the archive's hard links. The native reader
asks for free space of 3 times the `.xip` too. On a volume without that compression (neither APFS nor HFS+) it writes
the files plainly, and asks for room for their full size.

No license is accepted and nothing runs as root. The answer says what is left (`license_accepted`,
`first_launch_done`, `needs_root`, `next`), and an administrator does it with the script of `simee tooling
xcode prepare --print`. That script takes only an Xcode in `/Applications`: a user who can't write
there can install into `--dir ~/Applications`, but the license and first launch still need an administrator.

### From a server or a bucket

For many Macs, keep one `.xip` where they can all read it, and let each install from there:

```bash
simee tooling xcode install 27.2 --from https://files.example/xcode/Xcode_27.2.xip
simee tooling xcode install 27.2 --from s3://bucket/xcode/Xcode_27.2.xip
simee tooling xcode install 27.2 --from s3://bucket/xcode/     # the one named for the release
```

- **An address** is `https` (`http` for this host only) and names the file. A signed one works: its query isn't shown in an
  answer, a message or the MCP audit log. Quote it for your shell. A redirect is followed to `https` only.
- **A bucket** is read as [the shared runtime cache](farm.md#a-shared-runtime-cache) is: the same credentials, region and
  `SIMEE_RUNTIME_CACHE_ENDPOINT`. An object's name ends in `.xip`, a folder's address in `/`. In a folder simee takes
  the file named for the release, as in a folder on this Mac. That needs the right to list the bucket (`s3:ListBucket`);
  without it simee asks for `Xcode_27.2.xip`, Apple's name for that release.
- **Before the download** simee asks for room for the `.xip` and the app: 4 times the `.xip` when a bucket's list gave its
  size, an estimate, and otherwise about 6 GB, by what Xcode 27.2 takes (6 times and about 12 GB on a volume that
  can't compress files). During it, it stops when the volume has less than
  1.1 GB left. A download that breaks off goes on where it stopped, or starts again, once, when the server can only
  send the whole file. A server that sends nothing for a minute is tried again, up to three times.
- **After it**, a file that isn't a `.xip`, such as a sign-in page, is refused as that, before its digest is compared.
- Everything after that is as for a file: the same checks, and nothing left behind when one fails or you press Ctrl-C.

`--from` and `--xip` exclude each other, and `--backend` only picks the reader. `simee tooling setup` doesn't use `--from`:
install the Xcode this way first, then run setup for the rest.

### Through your browser

`simee tooling xcode install 27.2`, with neither `--xip` nor `--from`:

1. It finds the release's file in the release list, and takes from the list only a path it has checked. The site is
   fixed in simee: `https://developer.apple.com/services-account/download?path=…`. When the list has no such path,
   nothing opens and simee says to download the file yourself and use `--xip`.
2. A finished file that is already in Downloads is used, and no browser opens. Numbered copies (`Xcode_27.2 (1).xip`,
   `Xcode_27.2-1.xip`) and names with spaces count. A partial download (`.download`, `.crdownload`, `.part`,
   `.opdownload`) doesn't: the file has to keep its size and be whole by its own table of contents.
3. Otherwise it checks that this Mac's macOS is new enough and that there is room for an Xcode (about 7 GB, by what
   Xcode 27.2 takes, or 13 GB on a volume that can't compress files), and refuses with the reason before anything is downloaded. Then it opens the page and waits, 30 minutes or `--wait-minutes`. You sign in.
4. It installs the file with every check above, and leaves the file where it is. Of several complete files it takes the one
   with the digest you or the project gave; without one, the one for this kind of Mac, then the newest, and names it.

When there is no file yet, the answer is `status: needs_download` with the address, the file's name, the folder and
the reason:

| `reason` | What happened |
| --- | --- |
| `waiting` | the time ran out and no download was seen |
| `downloading` | the time ran out while the browser was still writing the file |
| `expanded_app` | Downloads has an Xcode app of that release from the last day and no `.xip`: the browser expanded it. simee can't check that app as it checks the `.xip`, so it takes nothing from it |
| `no_browser` | simee runs over SSH, in a container or without a desktop session, or the browser didn't open |
| `downloads_unreadable` | macOS doesn't let simee read Downloads: allow it in System Settings, or use `--xip` with another folder |

Run the same command again to go on. The command fails (exit code 1) while there is no Xcode, so `simee tooling xcode
install 27.2 && next` stops. Chrome calls a running download `Unconfirmed 1234.crdownload`, which doesn't say what it is:
simee then opens no page, waits, and says not to start a second download. Ctrl-C ends the wait and installs nothing;
a download your browser began goes on, and the next call finds it. `tooling setup` ends the same way.

`--backend stock` without `--xip` and `--from` uses a tool you already have, which picks its own file, so a digest is refused with it. simee never picks it by itself: `xcodes` when it is
installed, else [`mas`](https://github.com/mas-cli/mas), which gets the App Store's Xcode, so only the newest release and
only into `/Applications`. `mas` needs root and asks for your password itself: simee runs it only where sudo needs no
password, and otherwise prints the command for your terminal (`status: needs_terminal`). Both run without a terminal, so
neither can wait for a password there, and for at most 3 hours. Neither has been tried with a
real download yet.

## iPhone

| Feature | iOS 18.0 | iOS 18.6 | iOS 26.5 | iOS 27.0 | iOS 27.1 (Duo) | iOS 27.2 | iOS 27.2 (Duo) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `parity.sh` (identity, screenshot size and pixels, apps) | pass | pass | pass | pass | pass | pass | pass |
| e2e suite | pass | pass | pass | pass | pass | pass | pass |
| screenshot | pass | pass | pass | pass | pass | pass | pass |
| tap, swipe, button, key, type | pass | pass | pass | pass | pass | pass | pass |
| rotate (orientation and 90°) | pass | pass | pass | pass | pass | pass | pass |
| frame callbacks (`Display::watch_frames`) | pass | pass | pass | pass | pass | pass | pass |
| install, launch, terminate, uninstall, apps | pass | pass | pass | pass | pass | pass | pass |
| privacy grant/revoke | pass | pass | pass | pass | pass | pass | pass |
| location, appearance, open URL, memory warning | pass | pass | pass⁵ | pass | pass | pass⁵ | pass |
| status bar, content size, contrast, biometric, keychain | pass | pass | pass | pass | pass | pass | pass |
| push | pass | pass | pass | pass¹ | pass¹ | pass¹ | pass¹ |
| exec, processes, logs, connections, containers | pass | pass | pass | pass | pass | pass | pass |
| network shaping: proxy | pass | pass | pass | pass | pass | pass | pass |
| network shaping: injected (`inject: true`) | pass | pass | pass | pass | pass | pass | pass |
| audio: state, volume, mute, capture start/stop | pass | pass | pass | pass | pass | pass | pass |
| hardware keyboard on/off (`hardware_keyboard`)⁵ | not run | not run | pass⁵ | not run | not run | pass⁵ | not run |
| hardware keyboard layout (`keyboard_layout`, named)⁴ | not run | not run | pass⁴ | not run | not run | pass⁴ | not run |
| CarPlay attach/detach | pass² | pass² | pass² | not run³ | not run³ | pass³ | not run³ |
| external display (`external_display`)¹² | not run | not run | pass¹² | not run | not run | pass¹² | pass¹² |
| AutoMobile harness (getApple, observe, pressButton) | pass | — | — | — | — | pass | pass (folded and unfolded) |
| `slim` profile (86 jobs): boot, settle, AutoMobile harness⁸ | not run | pass⁸ | pass⁸ | not run | not run | pass⁸ | not run |
| `fold`, the inner screen (`display=inner`) | — | — | — | — | not run | — (one screen) | pass |
| `pinch`, 2-finger `multi_touch`⁶ | not run | not run | pass⁶ | not run | not run | pass⁶ | not run |
| `multi_touch` with 3-5 fingers⁶ | not run | not run | pass⁶ | not run | not run | pass⁶ | not run |
| `drag_path`⁶ | not run | not run | pass⁶ | not run | not run | pass⁶ | not run |
| `drag_and_drop` (list reorder)⁶ | not run | not run | pass⁶ | not run | not run | pass⁶ | not run |
| `drag_and_drop` of a home-screen icon¹⁰ | not run | not run | pass¹⁰ | not run | not run | pass with `icon_drags: true`; no touch moves one without it¹⁰ | not run |
| `act` node actions (accessibility actions, hit-tested presses)⁷ | unsupported⁷ | unsupported⁷ | pass⁷ | not run | not run | pass⁷ | not run |
| `watch` events: announcements, VoiceOver off⁹ | not run | not run | not run | not run | not run | pass⁹ | not run |
| `ui_updates`: update counts, `skips`, causes, file and line¹¹ | not run | not run | not run | not run | not run | pass¹¹ | not run |

1. In the first minute after boot `push` fails with "Simulator device failed to complete the
   requested operation" while the device's `apsd` is still starting; the same call passes once it
   has. Wait for the device to settle (`simee settle`).
2. Verified on iOS 26.5 (23F77, iPhone 17, Xcode 27.2, simee 4279b39a, 2026-12-04, auto-mobile-oss/simee#440): `carplay on`, an 800×480 screenshot of the dashboard (1x pixels), a tap that opened Settings, and `off`/`on` twice. `devices` lists the screen under its phone as `displays`.
   The CarPlay dashboard renders on iOS 26.5 once `carplay on` calls
   `-[SimDevice enableCarPlay:error:]`, which starts CarPlayApp; before that call was added the
   car display stayed black ([form-factors.md](form-factors.md#known-gaps), #831).
3. iOS 27 runtimes render CarPlay through a workaround for an Apple bug: TVOut's 720×480 mode
   (the guest refuses 800×480) and a shim simee injects into CarPlayApp, whose
   `-[CARSession appearancePreference]` call crashes it on every connect ([CarPlay, per Xcode
   release](#carplay-per-xcode-release), #831). Measured on iOS 27.2 (24B8117), iPhone 17: the
   dashboard renders, a tap opens Settings, and on, off, on again renders. The other iOS 27
   runtimes take the same path but weren't run.
4. Measured 2026-12-03 on iOS 27.2 (24B8117) and 26.5 (23F77), iPhone 17 Pro, in Settings' search
   field with the hardware keyboard connected (#1830). Each `keyboard_layout` set, then `key`
   usages sent as soon as the call answered: US `y z -` typed `yz-`; `German` `zyß`;
   `SwissGerman` (`hw=Swiss German`) `zy'`; `French` `q a` typed `aq`; `Dvorak` `d f` typed `eu`;
   `restore` `yz-` again. Writing `AppleKeyboards` alone (before #1830) changed nothing: the keyboard
   in use is each app's input-mode controller's, and only a switch moves it. The call now posts
   AppleKeyboardsPreferencesChangedNotification, waits 300 ms for the device's CoreSimulatorBridge
   to reread the keyboards, and switches with `-[SimDevice setKeyboardLanguage:error:]`, the call
   Simulator.app's "Use the Same Keyboard Language as macOS" makes (Xcode 26.6's Simulator reads the
   Mac input source's first language and makes it); the bridge picks the first enabled keyboard for
   that language, ours with its `hw=`. SpringBoard followed in about 0.5 s, the foreground app in
   0.5 s when idle and 2.3 s when it had typed just before, so the call waits 3 s. A
   `KeyboardsCurrentAndNext` key, or a last-used keyboard other than the new one, held the
   foreground app on its old layout for about 3 s, so a set deletes the one and writes the other.
   `hw=` names are the runtime's `USBKeyboardLayouts.plist` keys (the same on both runtimes): eight
   rows' differ from the Mac names (`Swiss German`, `Italian - Pro`, ...), and an unknown name typed
   the software layout's keys. Not run: `host` on a Mac set to another layout, iOS 18 and 27.0/27.1,
   and the rows other than the five above.
5. Measured 2026-12-03 on iOS 27.2 and 26.5, iPhone 17 Pro, in Settings' search field:
   `hardware_keyboard {on: false}` showed the on-screen keyboard and `{on: true}` hid it again;
   `memory_warning` made 25 or more processes log `Received memory warning.` within 2 s, Settings
   (the foreground app) and SpringBoard among them (also #1244's check on 27.2 and a 26.5 iPad).
6. Measured 2026-12-06 on iOS 27.2 (24B8117) and 26.5 (23F77), iPhone 17 Pro, Xcode 26.6 (#1176),
   in two test apps built for the run: a UIKit view that shows `event.allTouches` on every began,
   moved and ended, and a SwiftUI `List` in edit mode with `.onMove`. **Fingers:** `pinch --scale 2`
   showed `n=2`, 301 to 603 px apart; `multi-touch swipe --fingers 3|4|5 --direction down` and
   `multi-touch tap --fingers 5` showed `n=3`, `n=4` and `n=5`, each finger at its own place, on
   both runtimes. On 27.2 a 3-finger pan moved Apple Maps with the fingers, and on a 26.5 iPad Pro
   11-inch (M5) a 4-finger swipe up from mid-screen in Settings opened the App Switcher (iPadOS's
   own multitasking gesture). A touch message is a hand event and one finger event a contact, and
   the guest makes one digitizer collection of them however many there are. `IndigoHIDMessageForTrackpadEventFromHIDEventRef` given an `IOHIDEvent` hand with N
   finger children did the same, but needs IOKit's private constructors, so it is not used.
   `IndigoHIDMessageForPointerEventFromHIDEventRef` can't carry contacts: it returns NULL for
   anything but a pointer event (type 0x11) and copies only pointer and button children (its
   disassembly in Xcode 26.6's SimulatorKit). **Drags:** `drag-and-drop` from Row 1's reorder
   handle to Row 4's place (`1057 537 1057 1100`, defaults: held 600 ms, dragged 500 ms, paused
   200 ms) made the list `2 3 4 1 5 6 7 8`, and Row 8 back up to the top `8 2 3 4 1 5 6 7`, on
   both runtimes; `drag-path 1057 880 1057 1300 1057 1560 --hold-ms 300` then moved Row 3 to
   seventh place (`8 2 4 1 5 6 3 7`). Not run: iOS 18, 27.0 and 27.1, and Photos.

7. `act` on iOS nodes (#2429, docs/observe.md "Actions on iOS"): UIKit's accessibility action
   numbers were read from iOS 26.5 and checked on 26.5 and 27.2 (iPhone 17 clones, 2026-12-08):
   click, increment/decrement, scroll pages, custom actions, dismiss, activate_link, focus,
   long_click. A runtime outside iOS 26.5 through 27.2 answers `unsupported` for them, before
   anything is sent; `long_click` and `press_and_hold` (simee's input) still run. The hit test
   for simee's presses was checked on iOS 27.2 (24B8117, iPhone 17 Pro, 2026-12-08) in Settings: a
   row under the keyboard and one under the floating search field were refused naming them, with
   nothing sent; a row clear of both was pressed at its center; a row whose center was under the
   search field was pressed at a point of it showing above (it opened); a refused `click`
   (-25200) and a refused `focus` were tapped after a read showed them unchanged.

8. `boot --profile slim --settle`, then warm reboots with `boot --settle`, then
   `scripts/automobile-harness.sh`: iOS 27.2 (24B8117, iPhone 17 Pro, 2026-12-10), 26.5 (23F77,
   iPhone 17 Pro) and 18.6 (22G86, iPhone 16 Pro, 2026-12-11). No job depends on the runtime;
   timings and what was checked are in [farm.md](farm.md#what-a-slim-clone-still-holds-in-memory-2735).

9. `watch`'s `events` on iOS (#3048, docs/observe.md "UI events"): checked on iOS 27.2 (24B8117,
   iPhone 17, 2026-12-25) with `docs/research/announcements/`, which posts
   `UIAccessibility.post(notification: .announcement, ...)` every 2 s or every 0.1 s with VoiceOver
   off: all 197 announcements made while `simee watch --events` ran arrived with their text and the
   app's bundle id, at most 16 ms after the post. Not run on the other runtimes.
10. Home-screen icon drags (#1841, #2811; measurements in docs/research/icon-lift.md), iPhone 17.
    iOS 26.5: `drag_and_drop`'s defaults move an icon; a first move between about 740 and 1,770 ms
    after the press doesn't. iOS 27.2: SpringBoard pauses every icon view and `canStartDrags`
    refuses a paused view, so no synthesized touch moves an icon (XCUITest's
    `press(forDuration:thenDragTo:)` doesn't either). `drag_and_drop` with `icon_drags: true`
    (CLI `--icon-drags true`) installs a shim in SpringBoard that clears that pause: Calendar
    dropped on Settings made a folder and Photos moved, the first call taking 12.7 s because it
    restarts SpringBoard and a second drag 1.8 s. `icon_drags: false` removes it and restarts
    SpringBoard, and a device's shutdown ends it. On 26.5 the shim installed
    and removed left SpringBoard stable and icons still moved. Not run on the iPhone Duo runtime.
11. `ui_updates` (#3283; measurements in docs/research/swiftui-updates.md) reads AttributeGraph's private
    trace, so each runtime needs its own check. iOS 27.2 (iPhone 17, 2026-12-25): the counts match
    the sample app's own count of its bodies, `skips` the inputs it leaves alone, and `file` and
    `line` its source. The counts, file and line were also right on tvOS 26.5, watchOS 27.2 and visionOS 27.2.
12. `external_display` (#6423), 2026-12-31, with `ExternalDisplayFixture`, whose scene fills the screen and writes its size:
    `on`, `screen`, `screenshot` and a recording with display=external, and `off`, by both backends. iOS 26.5 takes
    720x480 only; iOS 27.2 takes 640x480 to 3840x2160 at 1x and 2x. CarPlay and the external display are refused while the
    other is on. An iPhone Duo (27.2): `on` at 3840x2160, `screenshot` and `off`, by both backends.

## Safe areas and the sensor housing (#1511)

`sim_core::ios_display`'s table holds what iOS reports for each iPhone and iPad device type: a
full-screen app's `safeAreaInsets` upright and turned, and `UIScreen`'s `_exclusionArea` (the
Dynamic Island or notch the system keeps out). `scripts/ios-safe-areas.sh` measures one type: it
creates a throwaway simulator in a private device set, installs a small probe app
(`shims/ios-safe-area`, built with the installed Xcode's simulator SDK; nothing is downloaded),
turns the device with simee's own `rotate` to portrait, landscape-left and landscape-right, prints
one JSON line per orientation, then deletes the simulator it created. It exits nonzero when any
orientation has no reading.

```bash
scripts/ios-safe-areas.sh iPhone-17 iOS-26-5
scripts/ios-safe-areas.sh iPad-Pro-11-inch-M4-8GB iOS-26-5
```

The table was measured on 2026-12-02 on an Apple silicon Mac with Xcode 27.2 (27B52): every type
on iOS 26.5 (23F77), the iPhone 17 also on iOS 27.2 (24B8117) and the iPhone 18 Pro only on iOS
27.2 (#1581). The iPad Pro M4 `-16GB` aliases (`iPad-Pro-11-inch-M4-16GB`,
`iPad-Pro-13-inch-M4-16GB`) were not booted; they share the 8 GB types' rows.

## CarPlay, per Xcode release

On Xcode 27 CarPlay moved to Device Hub, whose documentation asks for an iPhone connected over USB
and lists "iOS Simulator is not supported for CarPlay" as a known issue; a feedback report
(FB24785359, open when read on 2026-11-28) says Device Hub's CarPlay plugin asks for an
internal-only entitlement. simee has no real-iPhone path: a cable and a physical device are another
product.

simee renders CarPlay on iOS 27 runtimes anyway, on by default (#831), by working around two
things in the runtime:

- TVOut's only fixed mode is 720×480@60 (it also takes 640×480 up to 3840×2160 at 120 Hz), so
  800×480 is refused (`Unsupported Mode: 800x480@60hz`). iOS 27 gets 720×480, in the StarkConfig
  and the mode both (`sim_core::carplay::plan`).
- CarPlayApp crashes on every connect with `-[CARSession appearancePreference]: unrecognized
  selector` (DashBoard's `-[DBEnvironmentConfiguration effectiveVehicleAppearancePreference]`
  calls it; the runtime's CarKit lacks it). That is an Apple bug. `carplay on` builds a small
  shim (`crates/sim-api-engine/native/carplay_shim.c`, with the simulator SDK, cached like the network
  shaper), puts it in the device launchd's `DYLD_INSERT_LIBRARIES` (another inserted library
  stays) and stops a `com.apple.CarPlayApp` running without it; the shim adds the method, returning 0, only in
  CarPlayApp and only where the class lacks it, so a fixed runtime is untouched. `carplay off`
  takes it out of launchd's environment.
- CarPlayApp keeps running after the display detaches and `enableCarPlay:NO` (in either order),
  and ignores SIGTERM (still running 30 s after one). launchd's own stop, at the next
  `kickstart -k` or the device's shutdown, kills it after the job's 3 s exit timeout, and the host
  writes a CarPlay crash report (`XPC_EXIT_REASON_SIGTERM_TIMEOUT`). A SIGKILL sent with
  `launchctl kill` writes none, so `carplay off` ends with one, and `carplay on` stops a
  CarPlayApp running without the shim the same way, for the attach to launch it with the shim
  (#1084). `launchctl kill` reports no exit status, so each kill is checked against the job: the
  process must be gone, or replaced by one launchd started (it keeps CarPlayApp alive while CarPlay
  is enabled), within 3 s, or `carplay off` reports the kill as refused and names what launchctl
  said (the shim still comes out). After the attach, `carplay on` waits up to 12 s for CarPlayApp
  to be running, runs `launchctl kickstart` if it isn't, and fails (CarPlay left off) if it still
  isn't: an `on` over an attached CarPlay, or one that stopped a CarPlayApp running without the
  shim, depends on that restart (#1180). Measured on iOS 27.2 (24B8117), a debug build, 2026-12-01: `on` over
  an attached CarPlay keeps the running CarPlayApp (same pid, it has the shim); with the shim
  removed from launchd behind simee's back, `on` replaces it (new pid, running within the 6 to 8 s
  the attach takes). `launchctl kill SIGKILL` of CarPlayApp while CarPlay is enabled is answered
  by launchd with a new process at once, so a kill only holds after the display is detached.
- A device shutdown with CarPlay still attached used to write the SIGTERM-timeout report too
  (reproduced on 27.2). `shutdown` now runs `carplay off`'s steps first on an iOS 27 iPhone whose
  CarPlayApp is running (best effort: a device that can't be asked is shut down anyway); the same
  shutdown through simee leaves no report, and takes the shim out of launchd's environment, so the
  next boot starts without CarPlay set up. The same step runs before `network_shape`
  `inject:"boot"`'s reboot, a parked device's delete and the desktop's Shut Down. A shutdown
  through `simctl` or Simulator.app doesn't: it keeps the CarPlay setup and still writes the
  report (#1180). `carplay on` polls CarPlayApp holding the device's launchd environment lock only
  for each `launchctl` call, so a concurrent `carplay off` or `network_shape` isn't blocked for
  the wait.
- iOS 26.5 needs none of this: its CarPlayApp exits on SIGTERM. `carplay off` leaves it running
  (no kill, no shim), and a device shutdown with CarPlay attached, and after `off`, wrote no
  CarPlay report (checked 2026-12-01; a `kickstart -k` of it wasn't tried).

The experiment behind it (2026-11-30, Xcode 27.2, iOS 27.2 24B8117, iPhone 17, headless):

| Variant | `enableCarPlay:` | Display (tag, mode) | CarPlayApp | Renders |
| --- | --- | --- | --- | --- |
| StarkConfig, `carplay on` at 800×480 | YES | TVOut refused: `Unsupported Mode: 800x480@60hz` | starts | no (no surface) |
| no StarkConfig, TVOut 720×480 | YES | AirPlay 0x6, 720×480 | crashes | no |
| StarkConfig, TVOut 720×480@60 | YES | Car 0x20, 720×480 | crashes | no |
| StarkConfig, TVOut 1280×720@120 | YES | Car 0x20, 1280×720 | crashes | no |
| StarkConfig, wireless screen 800×480@60 | YES | AirPlay 0x4 | crashes | no |
| StarkConfig before boot, enable after, 720×480 | YES | Car 0x20, 720×480 | crashes | no |
| StarkConfig, TVOut 720×480 and the CarPlayApp shim | YES | Car 0x20, 720×480 | runs | **yes** (1280×720 stays black) |

**Run the check on each new Xcode release** (and when a new iOS runtime installs), on a quiet host:

```bash
scripts/bench/carplay-check.sh                 # every installed iOS 26+ runtime, in a device set of its own
```

For each runtime it creates an iPhone (the first iPhone type for a runtime that has no `iPhone 17`,
such as the Duo-only ones) with `simee --set`, boots it, calls `carplay on`, takes
`screenshot --display carplay` and calls it rendered when over 1% of the pixels are lit; it prints
the rows below and deletes everything it created. Paste the rows into the table and record the
Xcode build. When Apple fixes CarPlayApp the shim does nothing (it adds the method only where it
is missing); the script reads the shim's log line and adds "shim added" (the release still needs
it) or "shim not needed" (Apple fixed it) to the Renders column. Pass `CARPLAY_BOOT_WRAP="<boot gate> --"` on a shared host.

| Date | Xcode | Runtime | `carplay on` | Renders |
| --- | --- | --- | --- | --- |
| 2026-11-28 | 26.6 (17F113) | iOS 26.5 (23F77), iPhone 17 | ok | no (screenshot all black; before `enableCarPlay`) |
| 2026-11-30 | 27.2 | iOS 26.5, iPhone 17 | ok | yes (with `enableCarPlay`, #831; touches unverified, #1024) |
| 2026-11-28 | 26.6 (17F113) | iOS 27.0 (24A434), iPhone 17 | refused: `Unsupported Mode: 800x480@60hz` | no (no external display) |
| 2026-11-28 | 26.6 (17F113) | iOS 27.1 (24A94401), iPhone Duo | refused: `Unsupported Mode: 800x480@60hz` | no (no external display) |
| 2026-11-28 | 26.6 (17F113) | iOS 27.2 (24B8117), iPhone 17 | refused: `Unsupported Mode: 800x480@60hz` | no (no external display) |
| 2026-11-28 | 26.6 (17F113) | iOS 27.2 (24B91016s), iPhone Duo | refused: `Unsupported Mode: 800x480@60hz` | no (no external display) |
| 2026-11-30 | 27.2 | iOS 27.2 (24B8117), iPhone 17 | ok, 720×480 | yes (TVOut 720×480 and the CarPlayApp shim, #831; a tap on Settings opens it; on, off, on renders) |
| 2026-11-30 | 27.2 | iOS 26.5 (23F77), iPhone 17 | ok, 800×480 | yes (the plain path, no shim, after #831's iOS 27 change) |

Reading it: on iOS 27 the guest rejects 800×480, and at 720×480 CarPlayApp crashes until the shim
is in; with both the dashboard renders. On iOS 26.5 the attach works at 800×480 without the shim
since #831's `enableCarPlay:` call. The screenshots and logs: `bench/results/carplay-<date>/`.

## dtuhidd input switch (Xcode 27)

Xcode 27's CoreSimulator (1174.21 in Xcode 27.2) puts `dtuhidd`, a UniversalHID daemon, and its
own `SimulatorHID` into every runtime it boots. `SimulatorHID`, inside the device's `backboardd`,
watches the Darwin notification `com.apple.coredevice.dtuhidd.active`. When its state turns
non-zero (Device Hub sets it), it disconnects the legacy services that Simulator.app's Indigo HID
messages reach, and those are the messages simee sends. Before #1177 simee didn't notice: `tap`
and `type` reported success and nothing happened.

Measured on iOS 27.2 (24B8117), iPhone 17 Pro, 2026-12-01. The flag was set the way Device Hub
does it (`notifyutil -s com.apple.coredevice.dtuhidd.active 1` and `-p` in the device):

| Case | Result |
| --- | --- |
| Flag set, then `tap` on an icon (×3), `type` | Dropped. Every call reported success. backboardd logged "Disconnecting service" for `ExternalKeyboardService` and the main screen's `ScreenTouchService`, then "Connecting dtuhidd-suppressed service due to IndigoHID event" on the first touch and key, but no touch arrived |
| Flag set, then `button home` | Arrives (`MainScreenButtonsService` isn't disconnected, or comes back on its first press) |
| Flag cleared and posted, nothing else | Touches still dropped |
| `launchctl kickstart -k system/com.apple.backboardd` | Touches arrive again. SpringBoard restarts with backboardd: a tap 6 s after the restart was lost, one at 9 s arrived, and SpringBoard posted `com.apple.springboard.finishedstartup` at 7 s |
| Flag set after a backboardd restart | Only the keyboard service was disconnected and taps still arrived. Which services the switch takes depends on the device's history, so simee refuses every input but buttons while the flag is set |

What simee does now (`sim_core::dtuhidd`, and `sim-coresim`'s `dtuhid.rs` since #2741):

- Before each input call it reads the flag through `-[SimDevice darwinNotificationGetState:name:error:]`,
  at most once every 2 s per device. A CoreSimulator without that selector reads as clear.
- While the flag is set, an iPhone's, iPad's or iPhone Duo's main-screen touches (one or two
  fingers, from an edge or not), keys and buttons (home, lock and side, Siri, volume, play/pause)
  go to `dtuhidd` itself (#2741): an XPC connection from the host to the device's
  `com.apple.coredevice.feature.remote.hid.digitizer` service, looked up in the device's bootstrap
  namespace and connected with libxpc's `xpc_endpoint_create_mach_port_4sim` and
  `xpc_connection_enable_sim2host_4sim` (looked up at runtime). Each event is a plain XPC
  dictionary (`IndigoDigitizerEvent`, `IndigoKeyboardButtonEvent`, `IndigoButtonEvent` in an
  envelope), the format idb publishes (`FBSimulatorControl/HID/DTUHIDModels.swift`). The first
  input waits for the daemon to answer a barrier (it is launched on demand; up to 3 tries of 4 s).
  No `backboardd` restart, and no `dtuhidd` client connects before the first input it carries. A
  daemon that never answers fails the input with an error that names `dtuhidd` and says how to
  repair; the failure is remembered for 60 s (or until a repair or the device boots again), so the calls after it fail at
  once instead of waiting about 20 s each.
- Input with no `dtuhidd` message here (three or more fingers, the pencil, the pointer, an iPhone
  Duo's inner screen, Apple Pay, the Action button) is refused with that error rather than sent
  the legacy way, where the switch drops it while the call reports success
  (`sim_core::dtuhidd::route` is the table).
- Apple Watch and Apple TV input goes through `dtuhidd` too (#2741, measured 2026-12-12 with the
  flag set by `notifyutil` in the device, Xcode 27.2's CoreSimulator, a new Apple Watch Series 11
  on watchOS 27.2 (24S118) and Apple TV 4K on tvOS 27.0 (24J360)). On the watch the crown's press
  (home) opened the app grid, a tap opened Settings and a swipe scrolled it, all through
  `dtuhidd`, with `backboardd` keeping its pid. The crown's turn and the watch gestures have no
  `dtuhidd` message and are refused. On the TV the Siri Remote's arrows are keyboard keys and go
  through `dtuhidd` (two downs moved the focus in Settings); its other buttons (select, menu,
  home, play/pause, volume) keep the remote's own service, which the switch leaves connected:
  select and menu worked before and after the first `dtuhidd` input. The remote's touch surface
  is refused.
- CarPlay and Vision input never goes through `dtuhidd` (unmeasured there): with the flag set
  their touches and keys are refused, and only their buttons are sent the legacy way (the
  buttons service survives the switch while no `dtuhidd` client connects).
- `repair_input` (`simee repair-input <device>`) clears and posts the flag, starts waiting for
  SpringBoard's `finishedstartup`, restarts `backboardd`, waits for the notification and then
  3 s more (a tap 1 s after the notification was still lost). That takes about 10 s and sends the
  app in front to the background. It returns the flag before and after. `repair: true` on an input
  call repairs first and then sends the input the legacy way.
- `info` reports `input`: `{dtuhidd_active, path: legacy|dtuhidd|unknown}` for a booted device:
  `dtuhidd` while the flag is set, the path simee's input then takes.

Live run before #2741 (lane-owned iPhone 17 Pro, iOS 27.2, a fresh boot with the flag set): `button home`
arrived, `tap` failed with the dtuhidd error, `repair-input` printed "input path: dtuhidd before,
legacy after (9780 ms)", and the next tap opened Settings. `tap {repair: true}` with the flag set
also opened Settings.

Live run of the `dtuhidd` transport (#2741, 2026-12-09, throwaway iPhone 17 Pro, Xcode 27.2's
CoreSimulator, flag set after boot): on iOS 27.2 (24B8117), `tap` opened a Settings row (the
device's `dtuhidd` started at that tap), `type wifi` filled Settings' search field, `swipe`
scrolled, `swipe --edge bottom` went home, `pinch --scale 3` zoomed Maps, and `button home` went
home. A legacy `button home` with the flag set still arrived before simee's first `dtuhidd` touch in
that boot and was dropped after it, so buttons go through `dtuhidd` too. iOS 26.5 (23F77) under the
same CoreSimulator also has `dtuhidd`: `tap` opened a Settings row through it. The e2e suite
(`SIMEE_E2E_UDID=<udid> cargo test -p simee --test e2e`) passed on 27.2 with the flag set and
again after `repair-input` (legacy); on 26.5 both transports gave the same result (6 of 7: the
`foreground` test fails on 26.5 either way, reading SpringBoard in front of Settings).

With Device Hub open (#2741, 2026-12-11, throwaway iPhone 17, iOS 27.2 (24B8117), Xcode 27.2's
`DeviceHub.app`): opening Device Hub set the flag on the booted device by itself and started the
device's `dtuhidd`. A `tap` and `type` then landed in Spotlight through `dtuhidd` (the first input
392 ms, the connection; the next 18 ms), and the device's `backboardd` kept its boot pid. Device
Hub also started `dtuhidd` in another booted simulator on the host at the same moment, so it is not
limited to one device. The flag stayed set after Device Hub quit, until `repair-input` (10.35 s, a
new `backboardd`) cleared it. A second launch of Device Hub, its window for the device restored but never focused,
left the flag clear, so the serial e2e run below set it with `notifyutil` with Device Hub open.
Touch-down replies took a median of 1.7 ms through `dtuhidd` and 1.8 ms the legacy way
([benchmarks-pending.md](benchmarks-pending.md), smoke only). The e2e suite run serially
(`SIMEE_E2E_UDID=<udid> cargo test -p simee --test e2e -- --test-threads=1`) passed 8 of 8 on
each transport, with no `backboardd` restart while the flag was set; a home screen `swipe` turned
the page through `dtuhidd`. Run in parallel, `foreground_names_the_front_app` and
`act_runs_accessibility_actions_on_ios_nodes` failed on both transports alike (both drive
Settings at once).

Not measured: watchOS and tvOS input under the flag (refused but for buttons, above).

The Siri button the legacy way (source `0x40_0002`, #3081): with Xcode 27.2's SimulatorKit it
crashes the device's `backboardd` on iOS 18.6, 26.5 and 27.2 (a new pid and a SIGSEGV or SIGBUS
report in `IOHIDEventCreateVendorDefinedEvent` at each press; SpringBoard restarts with it). Home,
lock, Apple Pay and Action the same way leave it running on 27.2. So `button siri` on an iPhone or
iPad is refused (`Unsupported`, naming the runtime) while the flag is clear, and goes through
`dtuhidd` (consumer usage `0xcf`) while it is set (`sim_core::hid::apple_legacy_refusal`). Apple
TV's Siri is the remote's own button and is unaffected; an Apple Watch's is unmeasured.

## iPhone Duo

The iPhone Duo (`iPhone19,4`) is iOS's foldable: simee lists it as `form_factor: foldable`,
sub-platform `ios` ([form-factors.md](form-factors.md)). It has two built-in screens: the outer one (`LCD`, 1398×2034, the
device type's main screen) and the inner one (`LCD-1`, 2007×2853, a landscape panel its
framebuffer holds a quarter turn from upright). SpringBoard shows the device on one at a time and
leaves the other black. Xcode 26.6's Simulator.app has no fold control, and the simulator has no
hinge sensor: the guest boots closed, on the outer screen. The `iOS-27-2-iPhone19-4` runtime does
take a continuous hinge angle through `locationd`'s device-state relay, the route Xcode 27.2's
hinge slider uses ([the spike](research/duo-continuous-hinge.md)): simee sends one with
`fold {angle, continuous: true}` (`simee fold <duo> --angle 60 --continuous`), and the desktop's
hinge slider streams angles that way on that runtime ([api.md](api.md), `fold`).

- **Fold and unfold.** SpringBoard's display tool service (`SBSDisplayToolService`, which its
  internal `suiatool display swap` drives) sweeps a synthetic hinge to a position and moves the
  device to the other screen when the sweep crosses its swap boundary (85°, opening from closed).
  `fold` runs a small in-device program (`crates/sim-api-engine/native/displaytool.m`, built on first use
  with the simulator SDK and cached like the network shaper) that asks it to; SpringBoard serves
  clients with the `com.apple.springboard.sbdisplay.service` entitlement, which the program carries
  in `__TEXT,__entitlements`, where the simulator reads a program's entitlements. `simee fold <duo>
  unfold|fold|half-opened|<angle>`; the answer names the screen in use. The hinge keeps its
  hysteresis: opening to the book posture (100°) from closed moves to the inner screen, closing to
  it from open stays there.
- **Which screen.** `screen`, `screenshot`, `tap`, `swipe` and `touch` take
  `display=main|outer|inner`; `main`, the default, is the screen in use, the one of the two that
  isn't black (the outer one when both are, so pass `inner` for a full-screen black app unfolded).
  The inner screen comes back upright, as the interface faces (#899): 2853×2007 in portrait and
  2007×2853 in landscape, though its framebuffer holds it 2007×2853 in portrait. Coordinates and
  edges (`--edge`) are upright too, mapped back onto the framebuffer, so home is `--edge bottom`
  as on any iPhone; `panel: true` on `screen`, `swipe` and `touch` takes the framebuffer's own
  pixels ([api.md](api.md)).
- **Touch.** Each screen has its own digitizer, addressed by its screen ID with the screen bit
  (`IndigoHIDTargetForScreen`). The main digitizer follows SpringBoard's primary screen, so after a
  fold it lands on the inner screen: on a device with two screens every touch names its screen.
  Other iPhones and iPads keep the main digitizer, unchanged.
- **Rotate.** `rotate` turns both screens without moving the hinge (#3055). A bare `rotate` steps
  clockwise from the orientation the lit screen shows (its `uiOrientation`, the inner screen's a
  quarter back), as the desktop's Rotate does; backboardd's orientation doesn't follow a Duo.
  Where the app in front refused simee's last ask (the screen still shows what it did), the next
  bare `rotate` steps on past it. simee keeps only a refused ask, per SpringBoard, so a turn that
  showed and later came back (Home, another app) or a respring, reboot or erase starts afresh.
  `via` picks the path:
  - `relay`: the hinge relay's orientation picker (`orientation-picker-control`, iOS 27.2), in
    0.3-0.7 s from the CLI. It has no upside-down. After a sweep, SpringBoard ignores it for
    about 10 s and until the relay's hinge moves, so simee moves it 4° off the end it rests at
    and back first (about 3 s); between the ends it doesn't.
  - `sweep`: a display-tool sweep to where the hinge rests, carrying the orientation (2.5-4.5 s).
    The sweep names landscape from the inner screen's face, so for the cover screen simee swaps
    the two: told landscape-right, the cover would show landscape-left, its camera on the left.
  - `auto` (the default) tries the relay, then the sweep, and says why in `fallback_reason`.

  The answer's `shown` is what the lit screen shows after: an iPhone app on the cover screen
  keeps its own orientation when asked for upside-down, and a portrait-only app or the cover's
  home screen keeps portrait. The device turned all the same, so the answer says so in a `note`
  rather than moving the hinge or sweeping: the relay holds SpringBoard's pose until a sweep or
  fold by simee (simee records both), so only the first relay turn after one takes it back. A
  bare rotate whose last ask the app refused steps on from that ask, not from what the screen
  still shows, so it goes round (portrait, landscape-right, upside-down refused, landscape-left)
  instead of asking for the refused one again. `fold`'s `orientation` names landscape the same
  way, for the screen the fold leaves in use: `fold closed --orientation landscape-right` shows
  landscape-right on the cover, its camera on the right. Checked on iOS 27.2 (2026-12-11) with
  Safari: the sweep turned the inner screen to all four orientations and the cover to portrait
  and both landscapes (Safari stays out of upside-down there); the relay turned both screens to
  portrait and both landscapes, with the camera on the same side as the sweep's.
  Earlier, after the book, tent and open postures (#897), the hinge stayed put and screenshots
  showed the inner screen in all four orientations.
- **Recordings** hold how the device was held (`device_state.jsonl`, #6295;
  [record-playback.md](design/record-playback.md)): the hinge from SpringBoard's log, which has one
  to three poses a fold and where each sweep goes and how fast; the lit screen, its rotation, and
  whether the screen is on, locked or off. SpringBoard logs nothing at rest, so the angle at the start
  is the last one in its log, else where simee's `fold` left the hinge (`src.angle: "call"`), else
  closed or open by the lit screen (`"lit"`). A `fold {continuous: true}` that stays on one side of the
  swap boundary is logged nowhere, so the track doesn't have it. As the device closes, the outer
  screen can be the only one lit for up to half a second even where the fold ends on the inner one.
- **The desktop** shows the screen in use, upright, and switches when the device folds; touches
  and edge swipes on the inner screen are mapped back to its framebuffer (#880,
  [desktop.md](desktop.md)). An iPhone Duo's toolbar gets Fold, Half open and Unfold.
- **Not yet:** powering a built-in screen off and on through the service
  (`setPowerState`) leaves it black until the device reboots, so simee never does.

## Apple TV

| Feature | tvOS 26.5 | tvOS 27.0 |
| --- | --- | --- |
| `parity.sh` | pass | pass |
| screenshot, frame callbacks | pass | pass |
| buttons (home, arrows, select, menu, play/pause), `remote-swipe`, type, key | pass | pass |
| launch, terminate, apps, location, memory warning, processes | pass | pass |
| `observe`, `watch`, `focus_navigate` | pass | not run |
| `ui_updates` (counts, file and line) | pass | not run |
| network shaping: proxy and injected | pass | pass |
| audio: state, capture start/stop | pass | pass |
| appearance | unsupported⁴ | unsupported⁴ |
| open URL (`https://`) | unsupported⁵ | unsupported⁵ |
| rotate | unsupported (an Apple TV doesn't rotate) | unsupported |

4. The tvOS runtime has no user interface style: `simctl ui appearance` fails the same way, and
   simee now says why ("Runtime does not support userInterfaceStyle").
5. tvOS has no web browser to open the URL; `simctl openurl` fails the same way.

## Back-to-back installs (#123)

On 2026-11-26, on a heavily loaded host, about 100 back-to-back `install`s of the same app left an
iOS 27.2 iPhone 17 Pro unable to launch it: SpringBoard held the app as being updated
(`LaunchServicesDataMismatch`), each `launch` failed after 12.6 s of SpringBoard retries, and only a
reboot cleared it. It did not happen again on 2026-11-27 (M3 Max, macOS 26.6, Xcode 26.6, a fresh
iOS 27.2 iPhone 17 Pro, settled, host load 12 to 26) with the one-screen app `scripts/ios-matrix.sh`
builds (108 KB), in any of these loops:

| Loop | Installs | Install median / p90 / max | Launch afterwards |
| --- | --- | --- | --- |
| simee `install`, one kept API connection | 200 | 137 / 158 / 361 ms | ok, 37 ms |
| `xcrun simctl install` | 200 | 386 / 504 / 827 ms | ok, 45 ms |
| simee install, launch, terminate, repeated | 100 | 134 / 149 / 396 ms | all 100 ok |
| simee installs over the running app | 100 | | ok, 41 ms |
| simee installs while a second connection launches it (`restart: false`) without pause | 100 | | 100 overlapping launches ok (max 2.6 s); then ok, 0.56 s |

So there is no count at which it starts on an unloaded host (510 simee installs and 200 `simctl`
ones on one boot). SpringBoard's side of each install (`applicationsDidInstall`, then removing the
install placeholder, in its `com.apple.frontboard.ApplicationLibrary` log) was done 10 to 16 ms
before `install` returned, over 10 installs 0.5 s apart: there is nothing for `install` to wait
for, so it doesn't. The state is SpringBoard falling behind the install notifications (each
install registers the app with LaunchServices three times and wakes about 20 daemons), which a
loaded host makes likely.

What simee does about it: when SpringBoard refuses a launch as being updated (FrontBoard's code
`LaunchServicesDataMismatch`, or a reason saying the app "is being updated", anywhere in the
error's underlying errors), `launch` says so and that a reboot clears it, instead of passing on
CoreSimulator's generic "failed to launch". The API server remembers it per device and app: for
the next 60 s in the same boot (the device's `launchd_sim`), a launch of that app fails at once
with the same error instead of spending another 12.6 s. A reboot, or the minute passing, sends
the next launch to the device again. The first refusal still takes SpringBoard's 12.6 s.

Reproduce: `simee serve --socket <s>`, then over one connection send `install` 200 times and
`launch` once (`{"device": "<udid>", "path": "<Tiny.app>"}`, then `{"device": "<udid>",
"bundle_id": "dev.simee.tiny"}`); for `simctl`, loop `xcrun simctl install <udid> <Tiny.app>`.

## What changed in simee for these runtimes

- **Blocks carry signatures.** The screen adapter and framebuffer descriptors are ROCKit remote
  proxies under this CoreSimulator, and ROCKit throws an Objective-C exception (which aborts the
  process: Rust can't catch it) for a block without a signature. `carplay` aborted the API server
  on iOS 18.0, and `Display::watch_frames` (the desktop's frame clock) aborted on iOS 26.5. Every
  block simee hands the service now carries its signature (`rt::ObjBlock` and friends).
- **The shaper loads on iOS 18.** It linked `libdns_services`, which iOS 18 runtimes don't have:
  with `inject: true`, every process the device started afterwards, `launchctl` included, died in
  dyld, so the injection couldn't be undone without a reboot. The library is now weakly linked
  (the Network.framework resolver hook is skipped where it doesn't exist), and injection first runs
  one program with the shaper and refuses if it doesn't load.
- **The iPhone Duo's main screen.** It has two built-in framebuffers, and the inner one (black when
  folded) comes first; simee captured and touched that one. The main display is now the built-in
  framebuffer the size of the device type's main screen (`sim_core::framebuffer::main_port`).
  `parity.sh` asks `simctl` for the `primary` display. The inner screen and the hinge: see
  [iPhone Duo](#iphone-duo).
- **Network shaping on Apple TV.** The shaper and the proxy tool were built for the iOS simulator
  only, and dyld refused them in a tvOS device. They are built per platform now
  (`sim_netshape::Sdk`). watchOS and visionOS devices get a clear error.
- `audio_capture_stop` no longer resolves a default device (it failed with several booted).
- `rotate` refuses devices other than iPhone and iPad instead of reporting success.
