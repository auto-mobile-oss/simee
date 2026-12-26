# Debugging

What simee exposes that the stock tools do not, and how to reach it. The short version is in
[comparison.md](comparison.md).

## iOS debug surface

Because a simulated iOS device's processes run on the host under their own `launchd_sim`, and its
filesystem is a host directory, simee can expose far more than the stock simulator:

| Area | What you get |
| --- | --- |
| Processes | every device process with CPU, memory and uptime; signal any of them |
| Network | open sockets per process (TCP/UDP, peer, state) and bytes in/out per process |
| Storage | every app's data and bundle container with sizes; list, read, write, delete files; empty an app's data; reveal in Finder |
| Preferences | read and write any `defaults` domain inside the device |
| Logs | the device's unified log (`log show`, with predicates) |
| In-device exec | run the runtime's own tools inside the device: `defaults`, `launchctl`, `notifyutil`, `log`, `heap`, `leaks`, `vmmap`, `sample`, ... |
| Rendering | Core Animation overlays: flash updated regions, blended layers, off-screen rendering, copied and misaligned images, cache hits |
| Device state | status bar overrides, Dynamic Type size, Increase Contrast, hardware keyboard, keyboard language, Dynamic Island, backlight, keychain reset, memory warning |
| Events | push notifications, Darwin notifications (with state), Face ID / Touch ID enroll, match and no-match, location |
| Launch | launch apps with arguments and environment (e.g. `CFNETWORK_DIAGNOSTICS=3`) |

All of it is available three ways: the CLI, the desktop panel, and a JSON-lines unix socket API.

```bash
simee call processes '{"device":"booted"}'
simee call push '{"device":"booted","bundle_id":"com.example.app","payload":{"aps":{"alert":"hi"}}}'
simee exec booted launchctl list              # run a program inside the device
```

Android devices' equivalents go through adb (`adb shell`, logcat) and the emulator console
(`simee console`); the desktop shows their guest console.

## iOS network shaping (no root)

simee shapes an iOS device's network without root, MDM or a network extension:

```bash
simee boot <device> --shaped            # or: simee call network_shape '{"device":"…","inject":"boot"}'
simee call network_shape '{"device":"…","preset":"3g"}'
simee call network_shape '{"device":"…","latency_ms":300,"down_kbps":1500,"loss_pct":5,
  "rules":[{"pattern":"api.example.com","offline":true},{"pattern":"10.0.0.0/8","latency_ms":20}]}'
simee call network_shape '{"device":"…","inject":true,"fail":{"kind":"refused","host":"api.example.com","limit":2}}'
simee call network_shape '{"device":"…","inject":true,"bundle_id":"com.example.app","offline":true}'
simee call network_clear '{"device":"…"}'
```

`bundle_id` (iOS) shapes one app and its extensions and leaves the rest of the device alone: any value above, `rules`
and `fail` included. The shaper in the app's own process does it, so the app must have started after the injection, and
the shaping proxy stays off. Background URL sessions load in a system process, which stays online. WebKit loads an app's web
pages in a process of its own, which only `inject: "boot"` reaches: with it the app's web views are shaped too, and without it
the answer's `warnings` says they aren't.

`fail` makes calls fail as a dead server (`refused`) or a missing name (`dns`) would, on iOS and on
Android under simee's `emu` (which needs no `inject`), for a number of calls or seconds (#4769).
Timeouts and TLS failures are [mock rules](api.md#mock-rules-network_mock).

- **Socket shaper (recommended):** a small dylib injected into every device process through the
  device's boot environment. It interposes socket and DNS calls and applies offline, latency,
  bandwidth and loss live from a profile file. Covers URLSession (HTTP/1.1, HTTP/2, HTTP/3/QUIC),
  WebSockets, WebKit, raw TCP/UDP and Network.framework, with per-host rules by hostname or CIDR.
  Going offline (the device, or one host by a rule) also ends the TCP connections already open to
  what went offline, usually within half a second: a WebSocket reports closed, a kept-alive
  connection fails its next request. The proxy below does the same for what it relays.
- **Shaping proxy:** an HTTP/SOCKS proxy set in the device's own `configd_sim`; shapes proxy-aware
  HTTPS without decrypting it and logs every host (`network_flows`). With `network_inspect` on
  (#182) it decrypts HTTPS with the host's simee CA and logs each request with its status, URL,
  headers and bodies, on iOS and Android: [api.md](api.md#https-inspection-network_inspect).
- **Kernel shaping:** `scripts/pf-shape.sh` (needs sudo) adds pf/dummynet pipes for the shaper's
  source-port range, for exact queuing and packet loss.

**What `loss_pct` means.** It isn't the same thing on every path, and on iOS it isn't packet loss:

| Path | `loss_pct: 5` |
|---|---|
| iOS, socket shaper (`inject`), TCP | TCP hides loss by sending again, so the app sees time, not errors: each new connection has a 5% chance of waiting 1 s longer (then again 2 s, 4 s and so on; it times out after 6 waits, which takes a high `loss_pct`), and each read or write a 5% chance of stalling 200 ms plus `latency_ms`. A congested link's shrinking window, and so its falling throughput, isn't modeled. |
| iOS, socket shaper, UDP and QUIC | 5% of datagrams are dropped (a batch sent in one call goes as a whole). |
| iOS, shaping proxy (`proxy`) | 5% of new connections stall for 10 s and are closed; the rest are unharmed. |
| Android, simee's `emu` | 5% of the guest's packets are dropped, each way. |

For real packet loss under an iOS app's TCP, use the kernel path (`scripts/pf-shape.sh`).

**What `latency_ms` costs.** The shaper charges a round trip for the connect and for each turn from
sending to receiving. HTTP/2 can take more turns than its requests need (control frames sent while a
response arrives), so it can come out slower than the same latency on a real link.

**Offline.** With the socket shaper an app sees what airplane mode shows it: no network path, and
`URLSession` failing with -1009. A rule that takes one host offline leaves the path up, so calls to
that host fail as unreachable instead (-1004 in the coverage runs).

Measured coverage and limits: [docs/research/network-shaping.md](research/network-shaping.md).

## iOS audio (no driver)

An iOS device's processes are ordinary clients of the host's Core Audio server, so simee captures or
silences exactly one device with a Core Audio process tap (macOS 14.2+), no loopback driver needed:

```bash
simee call audio_capture_start '{"device":"…","path":"/tmp/device.wav","mute":true}'   # → capture_id
simee call audio_capture_stop  '{"capture_id":"cap-1"}'                                 # → rms, peak, duration
simee call audio_mute  '{"device":"…","on":true}'                                       # per-device null sink
simee call audio_route '{"device":"…","scope":"output","uid":"BlackHole2ch_UID"}'       # any host device
```

The app that started simee needs the System Audio Recording permission: setting it up on a headless
Mac, and what a capture says without it, is in
[ios.md](ios.md#audio-capture-on-a-headless-mac).

Microphone injection still needs a loopback device. Details: [docs/research/audio-camera.md](research/audio-camera.md).

On Android, `audio_state`, `audio_volume` and `audio_mute` act on the guest's media stream over adb
(`dumpsys audio`, `cmd media_session volume`, and `cmd audio adj-mute` from API 35; before API 35 a
mute sets the volume to 0 and the unmute restores it). API 34 refuses the shell's volume command
(AudioService logs a SecurityException for the app op `AUDIO_MEDIA_VOLUME`), so simee sets it as
root there. `audio_capture_start` records what the guest plays through emu's playback tap, under
`-no-audio` too, and the stop measures it, the strongest tone included:

```bash
simee call audio_capture_start '{"device":"pixel","path":"/tmp/guest.wav"}'   # → capture_id android-pixel
adb -s emulator-5554 shell su 0 tinyplay /data/local/tmp/tone.wav -D 0 -d 0   # a known tone, straight to the card
simee call audio_capture_stop  '{"capture_id":"android-pixel"}'               # → frames, rms, dbfs, peak_hz
```

The device is silent on the host unless it was booted with `audio`; routing is iOS-only.


## Android

- `emu -verbose` prints per-vCPU exit counts (MMIO reads and writes, sysreg traps, WFI) at
  shutdown, so a slow guest shows where its time goes.
- `EMU_FRAME_STATS=1` prints per-stream frame timings, and the display's frames, reads (every client's) and renderer readbacks over the same window: with several clients sharing, readbacks stay near frames, not reads; `SIMEE_FRAME_TRACE=<prefix>` writes every frame's per-stage times (docs/android.md "Performance notes"); `EMU_GPU_TRACE=1` prints fence timing.
- `simee console <device> <command>` speaks the whole emulator console, plus emu's own
  `touch`, `clipboard`, `frames`, `sms list`, `xr` and `car`.
- Per-device state is plain files in `<avd>/simee/`: `console.log` (the guest console),
  `emu.log`, `display.sock`.
- The desktop window shows the live guest console beside the screen.
- `adb`, logcat and `adb emu` work unchanged.

## Host daemons that starve devices

`simee call host` lists `hogs`: host processes outside simee's devices that stay at or over 30% of a
core in each third of 30 s, or daemons (children of pid 1, launchd or systemd, which restarts a
crashed one) that respawn (one instance at a time, replaced by a new pid or start time) at least 3
times in a minute and 4 or more times a minute. A tool a script runs in a loop (`gh` every few
seconds) has a shell for a parent, so it is not a respawning daemon. Each hog has `process`, `pid`,
`cpu_pct`, `respawns_per_min` and `since` (Unix seconds). A known offender also has a `hint`, and
holds the verdict with a reason in the same shape as the others, such as
`host_daemon: bluetoothd is respawning 12 times a minute`; any other hog is reported and doesn't
hold, since the load check already weighs it. A device's own processes and simee's are never hogs.

Hogs are read each second while `host` is being read, without forking: `/proc/<pid>/stat` on Linux;
on macOS libproc's process table and one `proc_pid_rusage` per process, in the same pass that
attributes the devices' usage (`hogs_read_cost` below measures it). Windows sets `hogs_unavailable`. A crash
loop faster than one sample (a process that starts and exits between two seconds) reads as no
respawns.

Root daemons on macOS: `proc_pid_rusage` reads only the processes of the user simee runs as, so for
`bluetoothd`, `mds`, `WirelessRadioManagerd` and the rest simee reads the CPU time of their
*coalition*, which the kernel tells any user. launchd starts each daemon in a coalition of its own
and what the daemon starts joins it, so its `cpu_pct` counts them together. Against `ps` (which is
setuid root) the totals of `logd`, `mds`, `bluetoothd` and `WindowServer` agreed within 3%. What is
left without a CPU time is another user's process in a coalition with one of yours, such as a `sudo`
command in a terminal: it is reported when it respawns but not when it spins, and `hogs_note` says
how many there are. Run `simee serve` as root to see those too.

Measure the read cost with
`cargo test -p simee-host --release --lib -- --ignored --nocapture hogs_read_cost`.

Hints match the OS they are shown on, from one table in `crates/sim-host/src/hogs.rs`. What simee
can't fix without root: stopping or unloading a system service. Fixes for an admin:

| Daemon | OS | What it is | Fix |
|---|---|---|---|
| `bluetoothd` respawning | Linux | restarts when its controller doesn't answer | `sudo systemctl disable --now bluetooth.service` if Bluetooth isn't needed; `journalctl -u bluetooth.service` says why it fails |
| `bluetoothd` respawning | macOS | restarts when no controller answers (a Mac with no Bluetooth in use) | `sudo launchctl bootout system/com.apple.bluetoothd`, or keep Bluetooth on |
| `WirelessRadioManagerd` spinning | macOS | follows radio state changes | turn Wi-Fi and Bluetooth off if the host doesn't need them, or reboot |
| `mds`, `mdworker` busy | macOS | Spotlight indexing, often a device's data directory | as admin, `sudo mdutil -i off <volume>` (per volume) |

A hog with no row is reported with no hint and doesn't hold the verdict.

Per-user settings that avoid the trigger, checked on a farm Mac (2026-12-12):
- Spotlight: simee doesn't create `.metadata_never_index` in device directories, and no simulator
  or AVD directory there had one. The data volume had indexing off (`mdutil -s /System/Volumes/Data`
  printed `Indexing disabled.`), and `mdfind -onlyin` found no indexed files under
  `~/Library/Developer/CoreSimulator/Devices` or `~/.android/avd`. No current Apple documentation
  says Spotlight honors `.metadata_never_index`, so `mdutil` (admin) is the documented fix.
- Bluetooth: `launchctl print system/com.apple.bluetoothd` showed `runs = 1`, and
  `WirelessRadioManagerd` had `runs = 1` too: no loop on that host. simee found no per-user switch
  that keeps simulators from waking Bluetooth; the admin fixes above apply.
