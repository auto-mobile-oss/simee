# The Android backend: emu

simee's Android devices run on `emu`, its own Android emulator (called emu-rs before the project
was renamed simee), imported from
[kaeawc/auto-mobile-emulator](https://github.com/kaeawc/auto-mobile-emulator) at `f0ccf83`. This
page is that project's README, kept for its status, provisioning, benchmark and performance notes;
paths are this repository's. How it fits the combined project: [architecture.md](architecture.md);
which Android form factors work: [form-factors.md](form-factors.md).

simee is an Android emulator written from scratch in Rust for Apple silicon. It boots the SDK's
unmodified arm64 system images on Hypervisor.framework (and its x86_64 images on x86_64 Linux, on
KVM or, without it, on [simee's own x86-64 CPU](#software-mode-linux-without-kvm)) and presents the same board, ports and
control surfaces as the official emulator, so existing tooling (`adb`, `adb emu`, test
harnesses such as [AutoMobile](https://github.com/kaeawc/auto-mobile)) can drive it unchanged.
The goals are to be able to run in the official emulator's place, to be measurably faster, and
to use fewer resources.

## Status

| Area | State |
| --- | --- |
| VM core | vCPUs, the framework's in-kernel GICv3, PSCI (SMP, power off and reset), arch timer, PL011 console, PL031 RTC |
| Board | Stock memory map and virtio-mmio slots, so the image's own fstab and first-stage init find `vda`–`vde` and their by-name paths |
| Storage | virtio-blk with indirect descriptors, event-idx, and discard/write-zeroes (hole punching). System and vendor are copy-on-write in memory; userdata, cache and metadata persist per AVD. Userdata is created by a native ext4 formatter (no `mkfs.ext4`) |
| Boot | Full Android boot to `sys.boot_completed`: 9.5 s cold, 3.5 s warm (stock, likely on software graphics: 22.9 s and 17.1 s; [benchmarks](benchmarks.md#which-graphics-the-sdk-emulator-used)); first boot formats and encrypts `/data`. System images from API 29 on; emu refuses older ones up front with the reason (`EMU_ALLOW_OLD_IMAGES=1` boots them anyway, to work on them). API 29 and 30 draw with the GLES encoder over the goldfish `opengles` pipe: each pipe gets a render channel of its own in the renderer, as stock gives it ([performance notes](#performance-notes)); API 30 `google_apis` first-boots in 18.0 s (stock 17.0 s), and both idle at 2.1–2.9% of a host core (stock 3.7–5.4%; [benchmarks](benchmarks.md#api-29-and-30-first-boots-and-idle-host-cpu)); the board has no virtio-gpu for them (their kernels oops on it, and stock gives them none). They also get adb over `qemud:adb` (a client that connects first waits for adbd's `accept`), the reference RIL's `qemud:gsm` modem, and `logcat -Q`'s `logcat` stream from stock's `qemu.cmdline` and `qemu.logcat` properties. API 29 `default` warm-boots in 4.8 s (stock 6.4 s) and first-boots in 3.7 s (stock 4.8 s); its first boot runs the host GLES on SwiftShader, since ANGLE on Metal faults there ([performance notes](#performance-notes)); API 29 `default` and API 30 `google_apis` pass the AutoMobile harness (40 of 41 on API 30, 35 of 41 on API 29; device snapshots and video recording fail, and rotation and dark theme on API 29 fail on stock too; since the touch screen became stock's `virtio_input_multi_touch_1` (#69), AutoMobile's injected taps, multi-touch and pinch are canceled on API 30, 2026-11-26). API 31 and 32 draw over the same pipe with no virtio-gpu (bootconfig `gltransport=pipe`, as stock gives every image): the gralloc mapper inside their `media.swcodec` opens the GLES transport to read color buffers, and their SELinux policy denies `mediaswcodec` the render node (`avc: denied { read write } ... name="renderD128" scontext=u:r:mediaswcodec:s0 tcontext=u:object_r:gpu_device:s0`) but not the goldfish pipe, so over virtio-gpu `screenrecord`'s encoder crashed ([#64](https://github.com/auto-mobile-oss/simee/issues/64)). API 33 guests set up address-space graphics with the protocol before the renderer's; the GPU translates it (`virtio/legacy_asg.rs`, [#39](https://github.com/auto-mobile-oss/simee/issues/39)). API 31 to 33's GLES is the encoder on a renderer with GL, as stock runs them, since their ANGLE finds SurfaceFlinger no EGL config. Images without `AndroidbootProps2` (API 30 and older, kernels without bootconfig) get stock's legacy kernel command line (`qemu.*` names) instead of bootconfig |
| adb | virtio-vsock with a host bridge on `console port + 1`, announced to the adb server. `adb shell`/`root`/`push` work, and the device shows up about 8 s after launch on a warm boot. The host's key (`~/.android/adbkey.pub`, made before the boot when there is none, #5662) is pre-authorized through bootconfig (`androidboot.qemu.adb.pubkey`) on API 31 and newer. API 29 and 30 user-build images (`google_apis_playstore`) can't take it: their adbd reads no key property (only `/adb_keys` on the verity-checked system partition and `/data/misc/adb/adb_keys`), and their `/data` is metadata-encrypted with `/data/misc` under an FBE policy init sets itself, so the host can't seed the file either ([#2278](https://github.com/auto-mobile-oss/simee/issues/2278)). So emu authorizes the key on their first boot (no user data yet: a new AVD, or `-wipe-data`): that boot is a debug boot (`-debug-boot`'s ramdisk), and once it completes emu runs `adb root`, pushes the key to `/data/misc/adb/adb_keys` (`chown system:shell`, `chmod 640`, `restorecon`) with the SDK's adb, sets `persist.sys.usb.config=adb` so init stores it, and reboots the guest, which boots normally in the same process (the image says `none`; on a plain first boot system_server turns adb on near the end and init stores `adb`, but the debug boot already has adb on, so without the setprop nothing is stored and the normal boot starts no adbd and stays `offline`, [#3554](https://github.com/auto-mobile-oss/simee/issues/3554); an AVD first-booted before the fix needs `-wipe-data`); `emu: boot completed` is printed for that second boot, so `-create-avd` builds its golden on these images too ([#2295](https://github.com/auto-mobile-oss/simee/issues/2295)). Until the key is read back from the device, `<avd>/simee/authorize-pending` marks the AVD, so a start after an interrupted first boot (emu killed in the debug boot or the push) debug-boots and authorizes again. adb's directory is `ANDROID_USER_HOME` when set, else `~/.android`. With no `~/.android/adbkey.pub`, emu takes the key from `adbkey`, or makes the pair in adb's format first, as adb does on first use. It needs the `google_apis` image of the same level (for the debug boot's SELinux policy) and the SDK's adb: without either, emu warns (with the `emu -provision <api> -tag google_apis -abi <abi>` line), boots unauthorized as before, and tries again on the next first boot. `-read-only` and `-debug-boot` boots skip it. `google_apis` (userdebug) images of those levels don't check keys |
| Apps | The API's `install`, `uninstall`, `launch`, `terminate`, `apps` and `open_url` run on Android devices through the host's `adb` (the SDK's platform-tools, else the PATH), so they work on a stock emulator's AVD too, with iOS's parameters and result shapes. `install` is `adb install -r` for an `.apk` (an `.aab` through `bundletool` when it is on the PATH, else an error that says so); `uninstall` is `pm uninstall`; `launch` starts the package's own first launcher activity (`cmd package query-activities --brief --components`, so an app with two, as a debug build with LeakCanary's "Leaks" alias has, never gets the system's chooser), runs `am start -W` (`-S` when `restart` is true, the default, as iOS terminates first) and returns the app's `pid` from `pidof`, polled for up to 3 s: the process named for the package, else the one the activity is declared in (null when neither shows up), with the `activity` it started; `terminate` is `am force-stop`; `apps` lists third-party packages (`all` adds the system's) as bare package names, without labels, which need `aapt` or a `dumpsys` per package; `open_url` is `am start -a android.intent.action.VIEW -d`. Package names and URLs are validated and quoted before they reach the guest's shell. Every adb call has a deadline (an install or `pm uninstall` 300 s, `am start` 30 s, the rest 10 s); one past it is killed and reported by its command line, and each `.aab` install builds in a scratch directory of its own. `launch`'s `args`, `env` and `shaped` are refused on Android. Tested against a fake adb; not yet timed on a booted device |
| Console | `adb emu` / telnet console with token auth: `avd name`, `ping`, `kill`, `sensor set\|get\|status`, `event send\|text`, `geo fix`, `finger touch\|remove`, `power`, `rotate`, `sms send`, `gsm call\|accept\|busy\|cancel\|hold\|list\|voice\|data\|status\|signal` (`gsm data` in any state but home or roaming drops the guest's IP packets both ways at eth0's NAT until data is registered again. Wi-Fi is off by default (`EMU_VIRTIO_WIFI=1` turns it on), so on a default device that is all guest IP traffic, DNS included, and only adb, which doesn't cross the NAT, keeps working; with `EMU_VIRTIO_WIFI=1` Wi-Fi traffic is unaffected. The guest sees the change as stock's does: on API 31+ the modem reports one registration for voice and data, so either one off puts both out of service in `dumpsys telephony.registry` and suspends the mobile network, while calls still ring; API 30 shows the two apart. Two differences: stock lets the traffic through, and after `gsm voice off`, `gsm data home` stock's guest is back in service, simee's only once voice is home too (stock 37.2.13, API 30, 35 and 36, #160)), `screenshot` turned upright as the guest rotated its display (as `adb screencap` is), `network speed|delay|status` (stock's presets, numbers and report, seeded by `-netspeed`/`-netdelay`; applied live in the NAT, `crates/emu-vmm/src/net/shape.rs`: a token bucket per direction, 0 = unlimited, each direction holds about a second of its rate and drops past that, as a bottleneck does (except small control frames, ARP replies and payload-free TCP segments, which take a bounded reserve of 16 frames past it), with TCP held back by the download queue's room; unshaped devices take the plain path with no shaper; inbound frames are delayed by a latency between min and max, in order. Verified in unit tests over loopback only: not yet measured in a guest under `network speed edge`, and `network speed` doesn't change the radio's reported data type), simee's `network loss <percent>|<up>:<down>|none` (stock has no loss command: each direction drops that percent of the guest's TCP, UDP and ICMP packets at the NAT, never ARP and never adb, which doesn't cross the NAT; drawn from a random stream per direction seeded once per boot; `network status` adds a download and an upload loss line while either is set; unit-tested with fixed seeds, not yet measured in a guest), simee's `network flows` (`tcp <guest end> <remote> <unix ms>` a line: when each TCP connection the guest opened reached the NAT as a SYN, on the host's clock, kept after the flow closes until the same ends open again, the 4096 most recent; `connections {bytes:true}`' Android `opened`, since the guest kernel keeps no open time), simee's `network dns` (`dns <id> <asked ms|-> <answered ms|-> <type> <rcode|-> <name> [<TYPE>=<value>/<ttl>]...` a line: the last 512 DNS messages to or from port 53 that crossed the NAT, kept raw in reused buffers behind their own lock, apart from the TCP path's (the NAT never waits on it: a message that arrives while the console copies the log goes unlogged) and joined into lookups when asked; `connections`' Android `host` and its `dns` rows, #651), `redir add\|del\|list` (stock's syntax and replies; TCP and UDP, see Network), `avd snapshot` (answers as stock does without snapshot support: `save`/`load` are a `KO`, `list` is empty, `del` succeeds), plus simee's `touch`, `clipboard` (`get`/`set` join words with single spaces; `get-hex`/`set-hex <hex>` carry the exact UTF-8 bytes, and a bare `set-hex` clears; `status` answers `pending`, `delivered` or `no-guest`; a command line is at most `clipboard set-hex ` plus the hex of the 16 MiB clipboard the pipe takes from the guest, so a saved clipboard always fits back: a longer line gets `KO: line over <n> bytes` and the session ends, #1420; before authentication a line is at most 4096 bytes, stock's line buffer, and at most 16 sessions wait to authenticate (64 sessions in all): a newcomer past that takes the place of the oldest one still unauthenticated after 500 ms, or is told `KO: too many console connections` and closed, #1586), `frames` (and `frames stats [window_s]`: the always-on frame monitor's rate, intervals and long frames, every guest post stamped on the host, #665), `sms list`, `xr` (Android XR), `car` (Automotive), `clock` (guest time: freeze, resume, step, rate; [Guest clock](#guest-clock)) |
| Discovery | `-list-avds`, `pid_<pid>.ini` running-instance file, `emulator-<port>` serial on stdout |
| Graphics | Home screen and apps render. virtio-gpu with gfxstream contexts on the host GPU: the guest's GLES through ANGLE on its Vulkan and, on images that map it (API 36 and newer, `VulkanVirtualQueue`), its UI and SurfaceFlinger drawn with Skia on that Vulkan, as stock's `GuestAngle` mode does, so the renderer runs without a GL backend (see "Vulkan-only renderer" below) (only on ANGLE images; see "Which images get the Vulkan-only renderer"); Vulkan on MoltenVK (lavapipe fallback); Vulkan composition without GL, GL composition (as stock) when the renderer keeps GL for a guest on the GLES encoder (#1542). Host-visible memory via blob mapping; goldfish address space (PCIe, shared-slot allocator) and goldfish pipe (refcounted color buffers) for the ranchu gralloc; guest `screencap` and host screenshots both work |
| Input & sensors | `type_text` types US ASCII as key events, one every 5 ms, and pastes text with any other character whole (its control keys still pressed): it sets the guest clipboard to the exact text (`clipboard set-hex`), waits until `clipboard status` says the guest has taken it (the pipe counts the bytes the transport wrote into the guest; `no-guest` while no agent is connected), then presses Paste with `adb shell input keyevent 279`, which returns once the app has handled it. Images before API 34 map no Ctrl or Paste key (`qwerty2.idc` picks `qwerty.kl`), so `clear` there is Alt+Down, Shift+Alt+Up, Backspace (#1410, "Typing non-ASCII text: device check"). The clipboard keeps the pasted text; only with `restore_clipboard` does it save the old contents first and put them back after `clipboard_settle_ms` (default 500). Nothing tells the host when the app has read the clip, so a slow app can still paste the old text after a restore: raise the wait. A paste waits 50 ms after `delivered` and, when more text follows, 50 ms after Paste: the guest sets its clip, and Gboard learns of the paste, a moment after each step returns ("Typing non-ASCII text: device check", #1120). An app can read at most about 1 MB of clip: `clipboard_set` warns over 1,000,000 bytes ("Typing non-ASCII text: device check"). Not yet checked on a device: the clipboard pipe on API 32, and clear and select on API 29 and 32 (#1420). virtio-input touchscreen, keyboard and rotary, plus stock's dual-mode mouse on XR images. The keyboard is stock's `qwerty2` (0627:0001, stock's key set), so goldfish's `qwerty2.kl` applies: HOME, D-pad center (`KEY_CENTER`), Recents (580), media and stem keys arrive. The console takes every stock `KEY_*` name and numeric codes. `qemud:sensors` lists the AVD's sensors by stock's rules (`hw.sensor*` flags; heart rate and wrist tilt on Wear OS API 28+; the hinge on foldables) with live values, sent every `set-delay` tick as stock does, or with `-sensors-on-change` once on enable and then only on a change (at most once per `set-delay`; `boot_many` passes it, a lone `boot` doesn't, #2722; the audit in #204 found the every-tick feed at 65–75 host wakeups a second on an idle phone, not yet re-measured with the flag). The flag needs API 31+: those images' multihal sensors HAL replays each continuous sensor (accelerometer, gyroscope, magnetometer) from its last value at the app's rate and already drops repeated on-change values, so apps see little change. API 29's and 30's HALs pass on only what the host sends, so continuous sensors would stop streaming; below API 31 emu prints a notice and keeps the stock feed; GNSS over `qemud:gps`; goldfish battery; fingerprint; clipboard |
| Telephony | AT modem on a virtio-console `modem` port: the radio HAL registers on LTE with a loaded SIM; incoming SMS and calls from the console |
| Bluetooth & UWB | A built-in Bluetooth 4.2 controller on stock's `bluetooth` port and a UCI responder on its `uwb` port (a named console, the guest's `hvc2`), with no peers: the stack starts at boot and stays up, `cmd bluetooth_manager disable`/`enable` both work, UWB reports READY, and `IUwb` is looked up once instead of about once a second (API 36, 5 minutes of logcat, 2026-11-25). Discovery finds nothing by default; with a netsim group (`-bt-netsim`, a `bt-netsim` link) devices discover and bond through netsimd ([Bluetooth and netsimd](#bluetooth-and-netsimd), [research](research/bluetooth.md), [#31](https://github.com/auto-mobile-oss/simee/issues/31), [#435](https://github.com/auto-mobile-oss/simee/issues/435)) |
| Audio | virtio-snd as ALSA card 0 (one playback and one capture stream; S16/S24/S32/float, 8–48 kHz, mono or stereo), on images that enable `VirtioSndCard` (phone, Wear, TV, XR) and on Automotive, like stock. The ranchu audio HAL plays through it: guest output reaches the host's default output device through CoreAudio, resampled to the device's own rate. A host stream is open only while the guest's PCM stream runs, so a device that plays nothing opens no host audio. Capture is silence unless `-allow-host-audio`, which records the host's default microphone, as stock; `-no-audio` keeps the card but opens no host device. Devices simee starts (`simee boot`, `boot_many`, the API) are silent (`-no-audio`) unless booted with `audio` (`simee boot --audio`); the desktop app boots with audio, since a person is watching. Booted with the card on phone API 35, 36, 37, Wear (API 37) and TV (API 36). API 29, 30 and 31 images don't enable `VirtioSndCard`; like stock, emu gives them an Intel HDA controller (`8086:2668` at 00:01.0, or 00:18.0 on the x86 board, QEMU's duplex codec; [stock-board.md](reference/stock-board.md#intel-hda-api-29-30-and-31), [#2269](https://github.com/auto-mobile-oss/simee/issues/2269)) as card 0 (without it, API 31's audio HAL aborts with `Assertion failed: !mSource` each time something opens the mic, [#2094](https://github.com/auto-mobile-oss/simee/issues/2094)), with the same host output, `audio capture`, `audio tee` and injection as virtio-snd: a 440 Hz tone played through each image's audio HAL reached the host's speakers and `audio tee` (2026-12-07), and 10 minutes of swipes and recordings left no audio HAL tombstones. Not yet: recording from the host's microphone (`-allow-host-audio`) on HDA. `EMU_INTEL_HDA=0` leaves the card out; API 30 then records the HAL's generated tone (`androidboot.audio.tinyalsa.simulate_input=1`, [#2094](https://github.com/auto-mobile-oss/simee/issues/2094)), and API 29's audioserver and API 31's audio HAL crash whenever something records |
| Network | virtio-net at stock's net slot (26, MAC `52:54:00:12:34:56`), so the guest has the `eth0` the radio HAL configures from the modem's `+CGCONTRDP` reply (10.0.2.15/24, gateway 10.0.2.2, DNS 10.0.2.3). Behind it, a user-mode NAT in the emu process (`crates/emu-vmm/src/net`, smoltcp for TCP; no root, entitlement or host interface): TCP, UDP and ping (unprivileged ICMP sockets) to anywhere the host reaches; 10.0.2.2 is the host's loopback (except port 41000, the SDK channel's native endpoint: a connection there goes to the Unix socket `<avd>/simee/sdk.sock`, and gets RST when nothing listens; not on Windows, where it answers unsupported until the channel has another transport) and 10.0.2.3 forwards to the host's resolver (`/etc/resolv.conf`), as on stock. The cellular network validates (NetworkMonitor's HTTPS probe returns 204). The guest is untrusted, so its flows are capped by emu's open-file limit (raised at start to 10240 on macOS): 1024 TCP connections (256 still connecting; a SYN past that is reset), 512 UDP and 64 ICMP flows, with 128 descriptors kept for the console, adb bridge and display; a DNS flow closes at its last answer. `EMU_NET=link` keeps the link and drops the NAT (for `scripts/net-bench.sh`). Inbound port forwarding through the console's `redir add (tcp|udp):<host>:<guest>` (#3149): emu listens on the host's loopback at `<host>`, and each TCP connection there becomes a connection from 10.0.2.2, at the client's port, to 10.0.2.15:`<guest>`, under the same TCP cap; each UDP client's datagrams reach the guest from 10.0.2.2 at the client's port (at another gateway port when a guest-started flow already uses that pair), and the guest's replies to that address go back from `<host>` (a client idle for a minute is forgotten). A listener whose `accept` runs out of descriptors (EMFILE, ENFILE) is left alone for 250 ms and the failure logged once. `redir add` answers `KO` (reading as unavailable to `car`, not as a taken port) when the machine has no NAT at all (a guest with no eth0, `EMU_NET=link`, a NAT that couldn't start); while the NAT is still coming up at boot it is kept and served once the NAT attaches. `redir del` closes the port, while TCP connections already open run until either end closes them; redirections outlive a guest reboot and end with emu (`crates/emu-vmm/src/net/redirect.rs`). Not yet: IPv6 (and so `redir add-ipv6`, which answers `KO`), IP fragments from the guest, VPN-scoped resolvers |
| Wi-Fi | Images that enable `VirtioWifi` (API 31 and later), with `EMU_VIRTIO_WIFI=1`: a virtio mac80211_hwsim radio (slot 13; stock's `virtio-wifi` on PCI), so the guest's `wlan0` (`02:<port>:00:00:00`) associates with an open access point in emu, "AndroidWifi" (stock's BSSID, channel 6, legacy rates to 54 Mbps), and gets 10.0.2.16/24 from the AP's DHCP server; its traffic goes through a second NAT with eth0's limits split between the two and the console's `network` conditions applied to both. Android saves the network at every boot (`googlesdksetup`) and makes it the validated default network, as on stock; `svc wifi disable` falls back to `eth0`. Code: `crates/emu-vmm/src/net/wifi/` (802.11, hwsim's netlink messages, DHCP; unit-tested on any host) and `virtio/wifi.rs`. Stock comparison: `docs/reference/stock-board.md` "Wi-Fi". Not yet: on by default, WPA networks, more than one station, IPv6, Wi-Fi between devices |
| Images | Phone API 35, 36, 37 and Wear boot (5–8 s warm; Wear gets stock's +512 MB below 1 GB). Phone API 31, 32 and 33 (`google_apis`) boot to the launcher and API 31 and 33 show Gboard (2026-11-26; boot times not yet measured); the Bluetooth stack on API 31 and 32 stays up since the controller answers Read Encryption Key Size (#78; an API 32 phone's adapter stayed on for 5 minutes with no stack restart and 0 crashes, 2026-11-26), and `screenrecord` records on both since they draw over the goldfish pipe (#64; 5 s while swiping: 159 frames at 720x1280 on API 31, 168 on API 32, 2026-11-26). AutoMobile's harness (booted `-no-audio`): API 31 and 33 pass 40 of 43 tools and API 32 39 (all fail the two audio tools and snapshots; API 32 also `recentApps`, over virtio-gpu too, 2026-11-26). Automotive boots to its launcher, with the vehicle HAL channel (`qemud:car`) and the virtio-snd card ([Automotive](#automotive)). Android XR (`google-xr`, `android-xr-*`, `ai-glasses`; provisioned from the `google_xr` site) gets the dual-mode mouse and `qemud:xr_service` (console `xr`); `ai-glasses` 36 and `google-xr` 34 boot ([Device check](#device-check-435-1455)), the XR behavior is not yet exercised: it gets the virtio-snd card too |
| Wear OS | New AVDs: 512 MB (booted with stock's +512 MB), `hw.mainKeys=yes`, no D-pad, and for round screens `boot.prop`'s `ro.emulator.circular=true`, which reaches the guest as a `qemu-props` property and bootconfig `androidboot.emulator.circular=1`. The rotary turns 15 units (degrees) per click, like stock; the console's `EV_REL:REL_WHEEL:<n>` stays raw |
| TV | New AVDs: 2 GB, `hw.mainKeys=yes`, `hw.dPad=yes`. The D-pad keys, center included, reach the guest through `qwerty2.kl`; not yet checked on a running TV image |
| Hardware keys | `qemu.hw.mainkeys` follows the AVD's `hw.mainKeys` (stock's default yes hides the navigation bar); phone, tablet, foldable and automotive AVDs created by simee write `no` |
| AutoMobile | [The harness score](automobile-tool-matrix.md#harness-score), API 36. `device_snapshot` saves and restores apps, their data and settings; VM snapshots are open ([#173](https://github.com/auto-mobile-oss/simee/issues/173)). The console answers `avd snapshot` the way stock does when it can't snapshot |
| Desktop app | simee's window (`desktop/`), shared with iOS devices: AVD list, start/stop, live guest console, live screen with touch and form-factor controls (Back/Home/Recents/Power, rotate, hinge, rotary, D-pad) over `<avd>/simee/display.sock` (on Windows an owner-only named pipe, `\\.\pipe\simee-display-<hash>`; under an AVD home deep enough that this path passes a Unix socket's limit, 103 bytes on macOS and 107 on Linux, emu serves `/tmp/simee-<uid>/<hash>.sock` instead, the hash being the AVD directory's canonical path, so every client computes the same name) |

## Quick start

```bash
cargo run -p simee-emu -- -list-avds
cargo run -p simee-emu -- -avd <name> -show-kernel -verbose   # first boot formats and encrypts /data
adb -s emulator-5554 shell                              # once adbd is up
adb -s emulator-5554 emu kill
make shim && export ANDROID_HOME=~/.simee/sdk          # make tools launch simee as "emulator"
cd desktop && cargo run                                 # the desktop window (iOS and Android)
simee list --platform android                          # the same AVDs through simee
```

`cargo run` signs binaries with the `com.apple.security.hypervisor` entitlement
(`scripts/sign-run.sh` is the cargo runner); Hypervisor.framework refuses unsigned callers.

Flags: `-avd`/`@name`, `-port`, `-cores`, `-memory`, `-read-only` (all disk writes kept in
memory, several instances per AVD), `-writable-system` (the system and vendor disks are the
AVD's own copies, `<avd>/simee/system.img` and `vendor.img`, APFS clones of the SDK's made at the
first such boot, and the boot carries `androidboot.verifiedbootstate=orange` as stock 37.2.13's
does, so `adb root` and `adb remount` work: the first remount puts its overlayfs scratch in the
super partition's free space and asks for a reboot, as on stock; files pushed to `/system` stay
for later `-writable-system` boots, and a boot without the flag sees the SDK's images and refuses
`adb remount` ("Device must be bootloader unlocked"), as stock does; `-wipe-data` removes the
copies, as stock starts its overlays over; with `-system` or `-vendor` the copy starts from that
file, and its `.source` record names it, so a different file is copied again, dropping the
guest's earlier writes; #3593, #3592), `-wipe-data`, `-show-kernel`, `-verbose` (prints vCPU exit
counts at shutdown), `-no-boot-anim`, `-prop NAME=VALUE` (to the guest's `qemu-props`, as stock;
recent images set most names as `vendor.NAME`, so it can't change the image's own properties),
`-debug-boot` (one boot of a user-build Play Store image in which `adb root` works: a debug
ramdisk with the userdebug SELinux policy of the `google_apis` image of the same API level, and
`androidboot.verifiedbootstate=orange`; refused, with the `emu -provision` line, when that image
isn't installed; what it changes is measured in
[device-links.md](design/device-links.md#play-store-phones-424)). What emu does with every other
SDK emulator flag is in [SDK emulator flags](#sdk-emulator-flags-3274).

## What emu changes in the Android image

emu never writes to the SDK's image files. A few things it changes in memory, for the running device only. These are on by default,
because they make a boot faster or keep known faults away.

**To boot the image exactly as shipped,** start emu with `-unmodified-image`, or put `simee.image=unmodified` in the AVD's `config.ini`
(`fast` is the default). It turns off everything in this section at once, and the log says
`emu: the Android image boots as shipped, nothing of it changed in memory`. The CPU, the board and the renderer stay the same. What it costs:

| What stays off | What you see |
| --- | --- |
| `/init` without its wait | x86_64, API 31 and later: a boot takes about 2 s longer |
| The GPU driver in the first stage | x86_64, API 33 and later: on a busy host the graphics allocator can crash and the boot never ends (#5423); with kernel 6.12 and later (API 37) a boot takes about 5 s longer, and surfaceflinger restarts once |
| The fix to the Vulkan driver's extension lists | x86_64 and arm64, API 35 and 36: an app that starts graphics on two threads at once can crash, Google Maps among them |
| The fixes to vendor files | API 35, and API 34 on XR and Automotive: playing a video can crash its decoder or restart the display; on API 35's x86_64 `default` image a wait for the GPU can hang; on Wear OS 34, 35 and 36 the sensor service restarts as the screen goes off or on |
| The log's own port | API 31 and later: `logcat`'s stream to the host takes more CPU, most of all while Android starts its apps. Production images (Play Store, TV, Wear OS 36) send no log, so the saved log is empty and emu doesn't notice when a phone's screen turns |
| Longer timeouts on an emulated CPU | without KVM, Android can stop apps, or its own services, for being slow; API 37.2 keeps its own 3 times |
| The USB properties of API 36 watches | Wear OS 36 and 36.1: in some boots adb goes `offline` as Android finishes booting and stays so until the next boot |
| The debug boot that brings in adb's key | API 29 and 30 Play Store images on arm64: a new AVD's adb says `unauthorized` |

What would change the image is refused beside it, by name: `-debug-boot`, `-balloon`, `EMU_TIMEOUT_MULTIPLIER` above 1 and a CA
declared for the AVD.

**`/init`, to boot faster (#4826).** On x86_64 images of API 31 and later, emu changes two bytes of `/init`, the first program Android
runs. As shipped, it waits twice, 1 s each time, for a link (`/dev/block/by-name/system`) that these images never make, then goes on
without it. emu sets the limit of that wait from 1000 ms to 0, so `/init` looks once, sleeps 50 ms and goes on the same way.

- Only the copy that the boot unpacks into the guest's memory differs. `ramdisk.img` and the other files stay as they are, and
  Android replaces this `/init` with the one from its system partition a moment later.
- What is verified and mounted stays the same: the same signed vbmeta, the same dm-verity root digest.
- The log says what happened: `emu: Android's /init is changed in memory: ...` or `... is as shipped, ...` and why.
- An `/init` that doesn't look as emu expects (another build, a custom `-ramdisk`) boots as shipped.
- arm64 images don't have the wait, and emu leaves theirs alone.

To turn off only this, set `EMU_INIT_WAIT=stock` for one boot, or put `simee.init.wait=stock` in the AVD's `config.ini`. The variable goes
first; `short` is the default. Why it isn't done without touching `/init`: [first-stage-wait.md](research/first-stage-wait.md).

**A watch's USB properties, to keep adb (#5275).** Google's API 36 Wear images (36 and 36.1) start adbd from a script, while Android's
USB service takes adb for off. As the boot ends, that service sets `sys.usb.config` to `none`, which stops adbd, and then to `mtp`. If
`init` handles the `none` before the `mtp` comes, the service waits 1 s for an answer that no line of the image gives, and sets `none`
again. By then the script has started adbd for the last time. emu sets `persist.sys.usb.config` and `sys.usb.state` to `mtp` from the
start, in a `build.prop` added to the ramdisk. Both boots end there anyway, so the service has nothing to change and adbd keeps running.
The log of `-verbose` has a line `adb` for it. `adb_enabled` stays 0, as the image has it. Other images don't get the file: Wear images
before API 36 are userdebug builds, and those of API 37 turn adb on in Android's settings.

Measured on simee's x86 board on KVM (GitHub's `ubuntu-24.04` runners, 2026-12-26), boots that ended with adb `offline`:

| Image (x86_64) | As shipped | With the properties set |
| --- | --- | --- |
| 36 | 38 of 417, and 1 of 60 with `-unmodified-image` | 0 of 546 |
| 36.1 | 5 of 36 with `-unmodified-image` | 0 of 72 |

As shipped, adb also loses the device for about 1 s at the end of each good boot; with the properties set it doesn't. QEMU's board, which emu had then, was
offline in 1 of 60 boots before and in 0 of 42 after, too few to tell. The arm64 image of 36 has the same init files and `services.jar`;
its boots weren't counted.

**The wrist tilt sensor of Wear OS 34, 35 and 36, to keep the sensor service running (#5447).** Android turns this sensor on as
the screen goes off or on, to wake the watch when the arm is raised. In these images the sensor HAL
(`android.hardware.sensors@2.1-impl.ranchu.so`) has no first value for it and ends its own process (`unexpected sensor type: 26`), so
the sensor service restarts each time, on the stock emulator too. Google's images from Wear OS 36.1 on have the missing case: the
sensor starts with the value 1. emu adds the same to the older builds, one per version and ABI, known by the file's SHA-256
(`sim_core::vendor_fix::WRIST_TILT`). The watch keeps the sensors stock gives it. The line `vendor` of `-dry-run` says when it is
there. A tilt from the console, `sensor set wrist-tilt 1`, goes to the watch with a number of its own, as stock sends it: the HAL
drops one without.

Measured on the x86_64 images of Wear OS 34, 35 and 36 on KVM (GitHub's `ubuntu-24.04` runners, 2026-12-27), 2 boots each with the
same result on all three. The screen went off and on 10 times in each boot, and later 3 tilts were sent to a sleeping watch:

| | Ends of the sensor service, per boot | An app can turn the sensor on | A tilt wakes the watch |
| --- | --- | --- | --- |
| Stock emulator | 20 | no | no |
| emu | 0 | yes | yes, 3 of 3 |
| emu with `-unmodified-image` | 20 | no | no |

The first value doesn't wake the watch: 5 s after each time the screen went off it was still asleep.

**The graphics driver's extension lists, so that apps don't crash (#6310).** The guest's Vulkan driver asks the renderer for its lists of
extensions once per process and keeps them without a lock: a list is given its size, then filled when the answer comes. A thread that asks in between
reads blank entries and is told there is no swapchain. HWUI then aborts (`!hasKHRSwapchainExtension`), or ANGLE fails `eglInitialize` and the app
dies in libEGL or at `eglChooseConfig`. Google Maps starts graphics on two threads at once and hits this. emu changes two instructions of
`vulkan.ranchu.so` in memory, so that every call fills the list before it reads it. It does so for the drivers of API 35, 36 and 36.1, x86_64 and
arm64 (`sim_core::vendor_fix::EXTENSION_LISTS` and `EXTENSION_LISTS_ARM64`), Apple silicon Macs included, not yet for API 34 or API 37. Measured with a test whose new processes start graphics on two
threads at once (API 36 Play Store on KVM, three of GitHub's runners, 2026-12-31, 3,618 processes per arm): 118 were told a short list by the driver as
shipped and 4 with the change; with the sleeps below, 300 and 2
([run 52959245667](https://github.com/auto-mobile-oss/simee/actions/runs/52959245667)). What is left is expected from two threads that find the
list empty at the same moment, which the driver as shipped has too. On arm64, the same test on an Apple silicon Mac (API 36 `google_apis` and Play Store and
API 35 `google_apis`, 2026-12-31): 155 of 1,347 processes were told a short list by the driver as shipped, 2 of 1,343 with the change.

**The graphics driver's waits, for less CPU, off unless you ask (#5470, #6310).** When Android's graphics driver needs an answer from the renderer, it looks for it
again and again, and sleeps only after 50 million empty looks, so in practice never. In a scroll that took 47% of the guest's CPU. emu leaves the driver as shipped
unless the boot has `EMU_GUEST_WAITS=sleep`, because apps crashed more with the change. On GitHub's runners (API 36 x86_64 on KVM, 2026-12-31),
Google Maps started again and again crashed 51 times in 3,330 starts with the sleeps and 20 times in 3,312 without (one-sided P 0.00017,
[#6310](https://github.com/auto-mobile-oss/simee/issues/6310)). The sleeps make the wait longer during which an extension list is half filled (above). With `EMU_GUEST_WAITS=sleep`, on x86_64 Linux
with KVM, emu makes the driver of the `default` and `google_apis` images of API 34 to 37, and of the watch and TV images below, sleep after 20,000 looks: the limit, at six to nine places
in each of `vulkan.ranchu.so` and `libOpenglSystemCommon.so`, on the phone images of API 34 only the second.
The driver's own sleeps are 1 µs and then 2, and setting timers that short took about 20% of the guest's busy CPU, so emu makes them 50 and then 100 µs
(#5582): the first length, at five or six places in each library. Those sleeps are still shorter than the time KVM itself looks for work before it lets a halted
CPU's thread sleep (200 µs on GitHub's runners), so emu also turns that off for its own VM once Android has booted. Only this VM changes, and
no root is needed; a kernel without the setting (before 5.11) keeps its own. Other images have other builds of the driver, and emu leaves them alone.
With the sleeps the driver's two threads meet more often, so a race of the driver's own that refuses `vkBindImageMemory` shows more often
([Limits of simee's own CPU](#limits-of-simees-own-cpu), #6134). Measured on GitHub's runners, the sleeps of 1 and 2 µs cut all CPU by 13% in a Settings scroll and by 14% in launcher swipes on API 36, by 8 to 11%
on API 35 and 34, and boots take no longer than before ([benchmarks](benchmarks.md#linux-with-kvm-androids-graphics-driver-sleeps-while-it-waits-5470)).
The longer sleeps take another 3 to 9% off launcher swipes, and 6 to 7% off a Settings scroll on three of the five images measured, with no clear change on `default` of API 35 and 34
([benchmarks](benchmarks.md#linux-with-kvm-longer-sleeps-in-the-graphics-drivers-waits-5582)).
On API 37.2, 37.0 and 36.1 the two together take 7 to 14% off a Settings scroll and 4 to 11% off launcher swipes
([benchmarks](benchmarks.md#linux-with-kvm-the-graphics-drivers-sleeps-on-api-37-and-361-5623), #5623).
With 16 KiB pages (`google_apis_ps16k` of API 37.2, 36.1, 36 and 35, the same builds of the driver) they take 8 to 16% off a Settings scroll, and 9 to 21% off launcher swipes on all but API 36.1, which shows no clear change there
([benchmarks](benchmarks.md#linux-with-kvm-the-graphics-drivers-sleeps-with-16-kib-pages-5623)). On the watch images of API 37.2, 36 and 34 they take 7 to 15% off a Settings scroll, and on the API 36 TV 22%
([benchmarks](benchmarks.md#linux-with-kvm-the-graphics-drivers-sleeps-on-watches-and-tv-5623)). The API 36.1 car image has the same builds as the phones, so it gets the change too, unmeasured. The Play Store phones of API 35 and 36
keep the driver compressed in an EROFS `/vendor` without room for a second copy, so emu packs only the changed blocks again, each into its own place; a block that doesn't fit leaves the driver as shipped (#5968).
With the change a Settings scroll takes 13% less CPU on API 36 and 10% less on API 35, and launcher swipes 14% less on API 36, with no clear change on API 35
([benchmarks](benchmarks.md#linux-with-kvm-the-graphics-drivers-sleeps-on-play-store-images-5968)).

**The log's own port, for less CPU (#2720).** simee keeps every device's log in `<avd>/simee/logcat.txt`. Android's `goldfish-logcat` service writes it to
`/dev/hvc1`, which is a terminal: the guest's kernel sends the text before each tab, each tab and each line end by itself, and spins until the host has taken it.
A line of a stack trace is four such stops. On API 31 and later, when there is a log stream, emu gives the guest a plain virtio port, number 11, and changes the service's line in
`/vendor/etc/init/hw/init.ranchu.rc` to write there. The port takes an entry of any number of lines whole, and nothing waits for it. The new line has the path of the modem's port, which the guest
publishes, with a `1` after it; where that isn't published it is `/dev/hvc1` again. It takes its room from the file's comments, and an image whose file can't be read or has another line keeps it (`emu_avd::log_port`). `EMU_GUEST_LOG=stock` turns it off.
On x86_64 Linux without a GPU, a new API 36 `google_apis` device is quiet 1.2 s sooner after its boot (14.3 s instead of 15.5) and costs emu 4.5 CPU-seconds less in its first 40 s (59.0 instead of 63.5), on average,
close to what it saves to keep no log at all ([benchmarks.md](benchmarks.md#linux-with-kvm-the-guests-log-through-a-port-2720)). A Mac isn't measured.

**The log of production images (#5860).** On a production build (`ro.build.type=user`: Play Store images, API 36 TV and Wear OS) Android's init may not run `logcat`, so as shipped `goldfish-logcat` never
starts there: the saved log stays empty, and emu, which reads a phone's rotation from that log, takes a turned screen for an upright one. The image's SELinux policy does let init start
a shell as `adb shell` runs one, and lets that shell run `logcat`. So on these images the new line of the service is that shell, which starts `logcat` on the port. The policy isn't changed, and the
service keeps its user and groups. The Play Store images keep `/vendor` as EROFS, with this file compressed, so emu adds the new file in the unused blocks after the filesystem and has the directory point at it
(`Editor::replace_file`), in memory like the rest. The fixes to an image's graphics files (`sim_core::vendor_fix`) go in the same way there (#4729):
the allocator that videos need on API 35 and on Automotive of API 34. Every such patch of a boot is computed over the ones before it, so that they don't take the same blocks. With `EMU_GUEST_LOG=stock` or `-unmodified-image` these images send no log.

**The rest**, each where it is described: longer timeouts on an emulated CPU, by a file added to the ramdisk and, on API 37.2, one byte
of `/vendor/build.prop` ([software mode](#software-mode-linux-without-kvm)), the
GPU driver loaded earlier ([x86, API 33 and later](#the-gpu-driver-in-first-stage-init-x86-4983)), and fixes to a few known vendor
files (`sim_core::vendor_fix`, the `vendor` line of `-dry-run`). `-debug-boot`, `-balloon`, `-allow-suspend` (two jumps in the vsock driver,
[guest clock](#guest-clock)) and a CA you declare change the guest only
when you ask for them.

## SDK emulator flags (#3274)

A script that passes a flag emu doesn't implement must find out when it starts, not from what the
device does. Every stock flag emu doesn't act on is classed in `crates/sim-core/src/emu_flags.rs`,
and each prints a stderr line naming it, without `-verbose`. The Harmless and Unsupported ones are
not refused by default, so a script written for stock keeps starting; `-strict-flags` refuses every
one of them, naming each. The Boot-changing ones are refused by default (owner decision,
2026-12-12): ignoring `-kernel` or `-system` boots a different device than the script asked for.
`-simee-lenient-flags` ignores them with the warning instead. When emu implements one, its name
leaves its table in `emu_flags.rs` and gains a `parse` arm: one table line.
A flag stock doesn't have either is refused as stock refuses it: the same two stderr lines
(`unknown option: -bogus-flag`, then `please use -help for a list of valid options`) and exit
status 1, naming the first such flag.

The inventory is every name `emulator -help-all` prints in SDK emulator 37.2.13 (stored in
`apps/emu/testdata/help-all-37.2.13.txt`; the help cuts a few long names short and lists the
`-debug-`, `-debug-no-` and `-help-` families by prefix). A test parses each of them and fails
for one that is neither implemented nor classed, and another checks that this table names every
flag of the code's tables. A flag in none of the lists is "unknown" and refused; if a newer stock
emulator accepts it, that is a reason to file an issue (the fixture is then replaced).

| Class | Flags | What emu does |
|---|---|---|
| Implemented | `-avd`/`@name`, `-port`, `-report-console`, `-quit-after-boot`, `-ports`, `-id`, `-android-serialno`, `-delay-adb`, `-shell`, `-shell-serial stdio`, `-cores`, `-memory`, `-read-only`, `-writable-system`, `-wipe-data`, `-show-kernel`, `-verbose`/`-debug-init`, `-logcat`, `-logcat-output`, `-no-boot-anim`, `-no-window`, `-no-audio`/`-noaudio`, `-audio none`, `-allow-host-audio`, `-gpu`, `-grpc`, `-netspeed`, `-netdelay`, `-netfast`, `-dns-server`, `-http-proxy`, `-tcpdump`, `-no-ethernet`, `-camera-back`, `-camera-front`, `-camera-hq-edge`, `-webcam-list`, `-screen`, `-vsync-rate`, `-prop`, `-timezone`, `-change-locale`, `-change-language`, `-change-country`, `-selinux`, `-lowram`, `-append-userspace-opt`, `-bootchart`, `-dalvik-vm-checkjni`, `-feature` (the names below), `-phone-number`, `-no-sim`, `-sysdir`, `-kernel`, `-ramdisk`, `-system`/`-image`, `-vendor`, `-data`, `-partition-size`, `-cache`, `-cache-size`, `-encryption-key`, `-sdcard`, `-accel`/`-no-accel` (x86_64 Linux only), `-accel-check`, `-list-avds`, `-version`, `-help` | acts on it |
| Harmless | `-save-path`, `-wifi-mac-address`, `-datadir`, `-initdata`, `-init-data`, `-skin`, `-skindir`, `-keyset`, `-scale`, `-dpi-device`, `-metrics-to-file`, `-metrics-collection`, `-idle-grpc-timeout`, `-grpc-tls-key`, `-grpc-tls-cert`, `-grpc-tls-ca`, `-grpc-allowlist`, `-engine`, `-debug`, `-charmap`, `-studio-params`, `-audio-in`, `-audio-out`, `-cpu-delay`, `-onion`, `-onion-alpha`, `-onion-rotation`, `-trace`, `-code-profile`, `-shared-net-id`, `-nand-limits`, `-gps`, `-waterfall`, `-stdouterr-file`, `-sim-access-rules-file`, `-rootcanal-default-commands-file`, `-rootcanal-controller-properties-file`, `-icc-profile`, `-help-keyset-file`, `-accel`, `-window-size`, `-lcd-scaling-factor`, `-display-modality`, `-crash-report-mode`, `-perf-stat`, `-google-maps-key`, `-adb-path`, `-monitor-adb`, `-vulkan-validation-exclude-filter`, `-vulkan-validation-include-filter`, `-qt-hide-window`, `-grpc-use-token`, `-grpc-use-jwt`, `-no-skin`, `-noskin`, `-no-jni`, `-nojni`, `-use-system-libs`, `-no-hidpi-scaling`, `-no-mouse-reposition`, `-no-location-ui`, `-no-metrics`, `-metrics-to-console`, `-restart-when-stalled`, `-ranchu`, `-no-cache`, `-nocache`, `-no-snapshot`, `-no-snapshot-load`, `-no-snapshot-save`, `-no-snapshot-update-time`, `-skip-adb-auth`, `-is-restart`, `-dynamic_skin`, `-enable-kvm`, `-raw-keys`, `-useaudio`, `-fixed-scale`, `-no-nested-warnings`, `-detect-image-hang`, `-no-accel`, `-log-detailed`, `-log-nofilter`, `-grpc-ui`, `-hands-in-space`, `-no-display-layout`, `-no-snapstorage`, `-use-keycode-forwarding`, `-vulkan-validation`, `-debug-<tag>`, `-debug-no-<tag>`, `-help-<option>` | no effect on the guest here; `emu: no effect here, ignored: ...` (`-no-snapshot*` and `-no-cache` match emu: every boot is a full boot) |
| Unsupported | `-packet-streamer-endpoint`, `-feature` (the names emu doesn't act on, below), `-virtualscene-poster`, `-snapshot`, `-snapstorage`, `-radio`, `-gsm-modem`, `-wifi-client-port`, `-wifi-server-port`, `-wifi-tap`, `-wifi-tap-script-up`, `-wifi-tap-script-down`, `-wifi-user-mode-options`, `-acpi-config`, `-check-snapshot-loadable`, `-camera-delay-adjust`, `-netsim-args`, `-record-session`, `-ui-only`, `-systemui-renderer`, `-gnss-file-path`, `-gnss-grpc-port`, `-multidisplay`, `-avd-arch`, `-modem-simulator-port`, `-net-socket`, `-net-tap`, `-net-tap-script-up`, `-net-tap-script-down`, `-network-user-mode-options`, `-vmnet-bridged`, `-vmnet-end-address`, `-vmnet-start-address`, `-vmnet-subnet-mask`, `-virtio-console`, `-usb-passthrough`, `-unix-pipe`, `-wifi-socket`, `-qemu-top-dir`, `-snapshot-list`, `-no-passive-gps`, `-force-snapshot-load`, `-netsim`, `-no-netsim`, `-wait-for-debugger`, `-xts`, `-google`, `-fishtank`, `-hotplug-multi-display`, `-no-direct-adb`, `-legacy-fake-camera`, `-vmnet-isolated`, `-vmnet-shared`, `-qcow2-for-userdata`, `-share-vid`, `-qemu ...` | the guest or a client behaves differently from stock; `emu: not implemented, ignored: ...` |
| Boot-changing | `-fuchsia` | stock boots another OS with it, so ignoring it boots a different device; refused by default, and with `-simee-lenient-flags` a `emu: not implemented, ignored (stock boots something else with it): ...` line |
| Unknown | any other name | refused as stock refuses it: `unknown option: -name` and `please use -help for a list of valid options` on stderr, exit status 1 |

The Boot-changing row is an error by default (exit 1 and `refusing stock flags that change what boots`, naming each flag and `-simee-lenient-flags`); with `-simee-lenient-flags` it is a warning. `-strict-flags` turns the Harmless, Unsupported and Boot-changing rows into errors (exit 1, all offenders named), lenient or not. The
gRPC service Android Studio's Running Devices talks to is partly there (`-grpc`: `streamAudio`,
`injectAudio`, `getStatus`, `sendTouch`, `sendKey`, `getScreenshot` and `setVmState`); every other
method answers UNIMPLEMENTED. On x86_64 Linux emu's own board serves it, with KVM and without (#5050).

Network flags (#3596):

- `-dns-server <name|ip>[,...]`: up to four servers. The first answers at 10.0.2.3, which the guest's
  network settings name, and the rest at 10.0.2.4 to 10.0.2.6. A server may carry a port
  (`127.0.0.1:5353`), which stock doesn't take.
- `-http-proxy [http://][user:password@]host:port`, else the `http_proxy` variable: each TCP connection
  the guest opens to the outside is a `CONNECT` tunnel through the proxy, by IP address (the NAT sees no
  names). The console's `proxy set <url>` and `proxy clear` change it for the next connections. Stock
  rewrites port 80's requests for the proxy instead of tunneling them, so a proxy that refuses `CONNECT`
  to port 80 (Squid does by default) serves plain HTTP on stock and not here. UDP, so HTTP/3, doesn't go
  through it.
- `-tcpdump <file>`: every Ethernet frame between the guest and emu's NATs, in libpcap's format, from
  the first. The console's `network capture start <file>` and `network capture stop` do the same on a
  running device. eth0's and Wi-Fi's frames share the file, told apart by the guest's address
  (10.0.2.15 and 10.0.2.16). A file that exists and isn't a capture is refused, where stock
  overwrites it.
- `-no-ethernet`: an Android TV device with Wi-Fi (`-feature VirtioWifi`) boots without eth0. It does
  nothing on any other device, as on stock.
- `-wifi-mac-address` does nothing: stock applies it only when it loads a snapshot read-only.

`-report-console` and `-quit-after-boot` (#3594) follow stock 37.2.13 as measured on API 36 AVDs:
the report is the bare decimal port (no newline) sent before the guest starts, with stock's error
texts for a bad value or a failed connection; `-quit-after-boot N` exits 0 as soon as the guest
reports boot completed. Stock's help says "or after timeout in seconds", but with N = 1 and N = 15
its boots (19.6 s, 28.5 s) still ran to boot completed and exited 0, so emu's timeout doesn't end a
boot early either.

Where emu differs from stock on purpose:

- A failed report (nothing listening, a bind or send error) exits 1 before the guest starts; stock's
  launcher prints the error and exits 0.
- The report's options must be spelled in full (`server`, `ipv6`, `max=<n>`); stock also accepts
  a prefix of each.
- A TCP port above 65535 is refused; stock truncates it to 16 bits.

A `unix:<path>,server` report removes the socket file it bound once it has served (or its accept
failed), so the same command can run again.

`-kernel`, `-ramdisk`, `-system` (and its old name `-image`), `-vendor` and `-data` (#3592) boot
those files instead of the AVD's, measured against stock 37.2.13 on fresh API 36 AVDs (google_apis
arm64) on 2026-12-13. A relative path is taken from the working directory; a flag replaces only its
own file, in the stock slot (`docs/reference/stock-board.md`), and the AVD's cache and metadata
disks stay in `<avd>/simee/`. Nothing is written beside the files, which stock does:

- `-kernel` and `-ramdisk`: stock boots them (`kernel.path`, `disk.ramdisk.path`) and writes the
  initrd it builds from the ramdisk to `initrd` in the ramdisk's directory; emu builds it in memory.
- `-system` and `-vendor`: emu attaches them read-only (writes stay in memory), as stock attaches
  system images. Stock logs `Using initial system image: <file>` and records it in
  `hardware-qemu.ini`, but its QEMU command line still attaches the sysdir's `system.img` and
  `vendor.img`; emu boots the files the flags name, as stock's help says. The vendor fixes and
  declared CAs are laid over the named system image. Stock also refuses to start (`no init
  encryptionkey.img`) unless an `encryptionkey.img` is in the directory of the images it was given (`-system`'s and `-data`'s, one directory in the run), and writes its
  overlay there; emu keeps the AVD's own metadata disk.
- `-data`: a missing file is created as an empty ext4 filesystem of `disk.dataPartition.size`, as
  stock does. Stock then writes the guest's changes to a `<file>.qcow2` overlay beside it; emu
  writes them to the file itself (in memory with `-read-only`), and `-wipe-data` recreates it.
  Writing in place would change files stock relies on, so emu refuses (naming the file and why,
  symlinks resolved) a file inside the SDK (an image's `userdata.img`), stock's files in the AVD's
  directory outside `simee/` (`userdata-qemu.img`, `*.qcow2`, `cache.img`, ...), and a file with
  a `<file>.qcow2` overlay beside it; with `-read-only` any file is fine, since nothing is
  written. One instance writes a file at a time (a lock per resolved path in
  `~/Library/Caches/simee/data-locks/`). With `-read-only` a missing file is an error: emu
  doesn't create it.

The other disk flags (#3592), measured against stock 37.2.13 on an API 30 AVD (google_apis arm64) on
2026-12-26 by the paths, sizes and QEMU arguments its `-verbose` log prints:

- `-partition-size MB`: emu makes a new user data disk of that size (a first boot, `-wipe-data`, or
  a missing `-data` file) instead of `disk.dataPartition.size`. A disk that exists keeps its size and
  emu says so. Stock differs: asked for 99999999 it logs `userdata partition is resized from 6144 M to
  99999999 M`, and `-wipe-data -partition-size 4096` still made the AVD's 6 GiB. Sizes outside 10 to
  8796093022207 MB and values that aren't numbers are refused in stock's words.
- `-cache F` and `-encryption-key F` replace the AVD's cache and metadata disks in their stock slots,
  with `-data`'s rules above. Stock attaches the same files through a `<file>.qcow2` overlay.
  `-cache-size MB` sizes a cache disk emu makes (66 without it, as stock).
- `-datadir` changes nothing in stock with an AVD: every path in the log stays the AVD's and the
  directory stays empty. A missing directory only logs `Invalid -datadir directory`. emu prints that
  the flag has no effect.
- `-initdata` (`-init-data`): stock records the file as `disk.dataPartition.initPath` and still makes
  new user data from the image's `data/` directory. All seven images checked (API 30 to 37, phone,
  car and watch) have that directory, so emu prints that the flag has no effect.
- `-sdcard F`: with `hw.sdCard=no` stock logs `Emulated hardware doesn't support SD Cards. -sdcard
  option ignored.` and boots without it; emu does the same. With `hw.sdCard=yes` stock attaches the
  card first and moves every other disk down one slot, and an arm64 API 30 image then never boots
  (`docs/reference/stock-board.md`). emu attaches it in a slot of its own as `vdf`, which the guest
  mounts as its SD card. The file follows `-data`'s rules, must exist, and `-wipe-data` leaves it. An
  AVD's own `sdcard.img` isn't attached without the flag. Stock leaves it out too on arm64 from API 30
  (`INFO: ignore sdcard for arm at api level >= 30`, seen on API 35).

`-screen`, `-vsync-rate` and `-webcam-list` (#3597), measured against stock 37.2.13 on an API 30 AVD
(google_apis arm64) on 2026-12-26:

- `-screen no-touch`: stock's guest loses all eleven `virtio_input_multi_touch` devices, as emu's loses
  its touch screen; `touch` and `multi-touch` keep them. Android still lists the touch screen features,
  which are the image's. Another word is refused.
- `-vsync-rate HZ` replaces `hw.lcd.vsync`: with 30, stock's `dumpsys display` says the only mode is
  720x1280 at 30 Hz and `ro.kernel.qemu.vsync` is 30. A rate outside 1 to 240 is refused here.
- **Above 60 Hz emu draws at the display's rate; stock doesn't.** With `hw.lcd.vsync=120`, both give Android a 120 Hz display. The images'
  default refresh rate is 60, and on API 36 that keeps apps drawing at 60. Once the guest has booted, emu sets its `min_refresh_rate` to
  the display's rate (the developer option "Force peak refresh rate"), unless something set it before. The setting stays in the AVD's
  user data; `settings put system min_refresh_rate 0`
  turns it off for good. With `-unmodified-image` emu leaves it alone.
  simee's gestures move the finger at least once a frame of the AVD's `hw.lcd.vsync` too: every 8 ms or less at 120 Hz,
  about every 17 ms up to 60 Hz. That holds for swipes on any display, scrolls, drags, pinches and other multi-finger gestures, the pen
  and a touchpad. The display socket sends every client the display's rate, not 60 frames a second at most, and a trace's frames are judged against that rate.
  Drawing twice as often costs CPU, and without KVM the guest can't keep up with 120 Hz: each frame takes longer there, so leave
  such an AVD at 60 Hz unless the test needs the rate.
- `-webcam-list` prints stock's lines, in the same order with the same ids. `-camera-back` and
  `-camera-front` take those ids too, as stock's do.
- `-camera-hq-edge`: stock passes `qemu.camera_hq_edge_processing=0` on every boot and leaves it out
  with the flag, so the camera HAL's own default applies. emu does the same; it used to send nothing.

What is left of #3597:

- `-multidisplay` and `-hotplug-multi-display` need a second display (#104). On this image stock logs
  `MultiDisplayPipe is not up yet` and Android lists one display.
- `-gnss-file-path` names raw GNSS measurements in Cuttlefish's format, not a GPX or KML route
  (`location_route` plays those).
- `-no-passive-gps` and `-record-session`.

`-delay-adb`, `-shell` and `-shell-serial` (#3594), measured against stock 37.2.13 on fresh API 36
AVDs (google_apis arm64) on 2026-12-12:

- `-delay-adb`: stock's help says "delay adb communication till boot completes", but stock didn't
  hold adbd there: `adb devices` showed the device `offline` from 1.4 s, `device` at 37.5 s and
  `sys.boot_completed` at 51.1 s (without the flag: 1.1 s, 18.3 s, 26.3 s), so adb answered for
  14 s before boot completed. emu does what the help says, on purpose: host clients stay connected
  and unanswered (`offline`) until the guest reports boot completed, then go to adbd (`offline`
  from 0.9 s, first `device` poll at 9.5 s already with `sys.boot_completed` 1), and on emu's own boards a
  reboot holds them again. A script that waits for `device` then gets a booted guest.
- `-shell`: stock sets `androidboot.console=ttyAMA0` and joins the serial port to the terminal; on
  this image init's `start console` then fails (`Couldn't open console '/dev/ttyAMA0': Permission
  denied`), so no shell appears. emu sets the same bootconfig and gets the same init line; stdin
  goes to the PL011 and its output to stdout as well as `console.log`, a line at a time or when the
  guest's transmit queue runs dry, so a prompt shows. Input waits in the pipe, as stock leaves it,
  until the console is attached and while 4 KiB of it is still unread, so piped input is neither
  lost before boot nor buffered without bound. A shell started on `/dev/ttyAMA0` from `adb root` answers typed commands. The
  terminal keeps its line editing and Ctrl-C stops the emulator, as stock's help says. Software
  mode shows the console but doesn't send it stdin, and x86 boards don't read it either.
- `-shell-serial stdio` is `-shell`; stock's other character devices (`tcp::4444,server,nowait`,
  `fdpair:3:6`) are refused with an error naming `stdio`.

### Guest configuration flags

These flags (#3595) follow stock 37.2.13 as measured on google_apis arm64 AVDs of API 30 and API 36
on 2026-12-25. "Bootconfig" is `/proc/bootconfig` on API 31 and later; older images get the same
entries on the kernel command line, under the same name unless one is given. The parsing and the
names are in `crates/sim-core/src/guest_flags.rs`.

| Flag | What the guest gets |
|---|---|
| `-timezone Europe/Paris` | the boot property `qemu.timezone`, which the guest stores in `persist.sys.timezone`, and the zone in the modem's network time, which is where API 30 takes it from on a first boot. A name without a `/` (`CET`, `UTC`) isn't taken: the host's zone is used, as in stock, and emu says so |
| `-change-locale fr-FR`, `-change-language fr`, `-change-country CA` | `persist.sys.locale` (`fr-FR`; `fr-CA` for the language and country together, `fr` for the language alone), with `persist.sys.language` and `persist.sys.country` for their flags, set through adb once the guest has booted, then a restart of the framework (`ctl.restart zygote`), so the screen goes back to the boot animation once. `-change-country` alone leaves the locale as it was, as in stock |
| `-selinux permissive` | bootconfig `androidboot.selinux=permissive`; `disabled` is permissive too, with stock's notice. Any other mode is refused |
| `-lowram` | the AVD's `hw.ramSize` with no memory added to it, `androidboot.dalvik.vm.heapsize` a quarter of it (576 MB at most), and with 512 MB or less the boot property `ro.config.low_ram=true`. The guest has to accept it: under SELinux enforcing the API 30 and 36 images refuse it from `qemu-props`, from stock and emu alike, so `ro.config.low_ram` stays unset there |
| `-append-userspace-opt K=V` | bootconfig `K=V` as typed, no prefix added (repeatable; it replaces an entry of emu's own) |
| `-bootchart N` | bootconfig `androidboot.bootchart=N`, 1 to 900 (0 is none). `/data/bootchart` stayed empty in stock's own API 36 boot: init records only when `/data/bootchart/enabled` exists |
| `-dalvik-vm-checkjni` | bootconfig `androidboot.dalvik.vm.checkjni=1`; `android.checkjni=1` on API 30 and older |
| `-phone-number 5551234567` | the SIM's own number (`EF_MSISDN`), which the guest shows as `+5551234567`, as in stock. Up to 15 digits |
| `-no-sim` | no SIM card: `gsm.sim.state` is `ABSENT` and the phone is out of service |
| `-feature Name`, `-feature -Name` | turns an image feature on or off for this launch, over the image's `advancedFeatures.ini`; several can be joined by commas. `ANDROID_EMULATOR_FEATURES` takes the same list, and the flag wins |

Where emu differs from stock on purpose:

- `-no-sim` works on every image. Stock 37.2.13 ignores it on API 36, whose modem is its modem
  simulator (`gsm.sim.state` stayed `LOADED`); on API 30 the SIM is `ABSENT` in both. A phone with no
  SIM has no mobile data, and emu gives images no Wi-Fi by default, so such a guest is offline
  unless it joins emu's access point (`-feature VirtioWifi`, API 31 and later; then
  `adb shell cmd wifi connect-network AndroidWifi open` if the guest doesn't by itself).
- A guest that is already in the locale the flags name isn't restarted: the property persists, so only the first boot pays. Stock
  restarts the framework on every boot with the flag.
- A Play Store image has no `su`, so its guest may refuse the locale; emu then prints a warning.
- `-append-userspace-opt` refuses a key the kernel's bootconfig parser can't read, which would lose
  every other property.

The `-feature` names emu acts on are `DeviceSkinOverlay`, `DeviceStateOnBoot`, `GuestAngle`,
`VirtioDualModeMouse`, `VirtioSndCard`, `VirtioWifi`, `VulkanVirtualQueue`, `YUV420888toNV21` and
`YUVCache`. `GuestAngle` takes effect on API 34 and later: emu draws older guests with the image's
own GLES driver whatever it says. Every other name is ignored with a warning (`-strict-flags` refuses it), because emu has
one fixed answer for what it switches:

- the board: `VirtioInput`, `VirtioMouse`, `VirtioTablet`, `VirtioVsockPipe`, `VirtconsoleLogcat`,
  `ModemSimulator`, `MultiDisplay`, `Uwb`, `CarVHalTable`, `HardwareDecoder`, `VirtioGpuNext`. Each device
  is there because the image needs it, and emu has no second one to swap in. (Stock with
  `-ModemSimulator` on API 36 has no working telephony at all);
- how the guest is booted: `AndroidbootProps`, `AndroidbootProps2`, `DynamicPartition`, `SystemAsRoot`,
  `EncryptUserData`, `KernelDeviceTreeBlobSupport`. They follow from the image, and another answer
  doesn't boot it;
- the renderer: `Vulkan` and the other `Vulkan*` names, `GLDirectMem`, `GLDMA`, `GLAsyncSwap`,
  `HostComposition`, `RefCountPipe`, `Minigbm`. gfxstream gets its feature list from emu;
  `EMU_RENDERER_FEATURES` changes it. `ForceSwiftshader`, `ForceLavapipe` and the like are `-gpu`'s modes;
- the host: `HVF`, `KVM`, `HYPERV`, `WindowsHypervisorPlatform`, the snapshot, window, netsim and
  camera names. emu has no such part, or one that isn't optional;
- `Wifi`: older images' `virt_wifi`, which emu doesn't offer.

## Linux hosts with KVM

**x86_64.** `emu` boots x86_64 images to a drawn launcher on its own x86 board, in one process and
with no QEMU (#4791, #4826). The steps are in [install.md](install.md#linux-android-with-kvm), the
board in [design/x86-machine-model.md](design/x86-machine-model.md), and what it shares with software
mode (images, renderer, display profile) in [that section](#software-mode-linux-without-kvm). It
needs KVM with ioeventfd, irqfd and `KVM_CAP_IMMEDIATE_EXIT` (Linux 4.13), and Linux 5.16 for the
[guest clock](#guest-clock). CI boots API 36 on it on GitHub's runners. A foldable folds as on a Mac
(`fold`, `unfold` and `posture`; folded, the screen is the outer one's size) (#5274). Not there yet: `-balloon` and stdin for `-shell`. Its boot time and
memory haven't been measured on a quiet host ([owed](benchmarks-pending.md)).

**adb no longer loses its connection in the middle of a large copy or a long log** on guests whose kernel can run out of the memory
one large packet takes ([#5894](https://github.com/auto-mobile-oss/simee/issues/5894)); `adb pull` is slower on them
([why](#performance-notes)). Up to 0.7.0, `adb exec-out` could end early there with exit code 0 and part of the output.

**Freed memory goes back after each boot** (#6433). glibc's heaps keep what a boot's threads freed, so `emu` trims them about a
second after `boot completed` and again between a reboot's two machines. In 40 reboots on three GitHub runners (2026-12-31,
API 36, lavapipe), what `emu` holds beside the guest's RAM was 259 to 282 MiB with that trim and 259 to 352 MiB without it,
where it sat at either of two levels about 60 MiB apart; a trim took 8 to 9 ms at the median. `malloc_stats` showed
130 to 133 MiB in use after each of 40 boots, so it isn't a leak.

**arm64.** The rest of this section. Android has booted on arm64 KVM in a nested VM only, not on bare metal.

`emu` also runs the stock board on arm64 Linux under KVM
([#54](https://github.com/auto-mobile-oss/simee/issues/54)). The same arm64 system images, board and GIC
model are used; only the hypervisor backend differs (`crates/emu-vmm/src/hv/kvm.rs` over
`crates/emu-kvm`).

Host requirements:

- **An arm64 Linux host with KVM**: Graviton or Ampere bare metal, Asahi, or any arm64 machine
  whose kernel booted at EL2. `emu -accel-check` reports whether KVM is usable and, if not, how
  to fix it. The kernel needs KVM's stable API with ioeventfd, irqfd, in-kernel PSCI 0.2 and
  `KVM_CAP_IMMEDIATE_EXIT` (any kernel since 4.13); `emu` checks these when it starts.
- **A GICv3 interrupt controller.** The stock board is GICv3, and KVM can only offer a guest the
  GIC generation the host has. GICv2-only hosts, such as the Raspberry Pi 5 (GIC-400), are
  refused with that reason. Owner decision (2026-12-07, [#2241](https://github.com/auto-mobile-oss/simee/issues/2241)):
  a GICv2 board variant, chosen only on a GICv2-only host (GICv3 hosts keep the stock board).
  The variant is in the tree but opt-in (`SIMEE_KVM_GICV2=1`) until it is verified: it keeps the
  stock addresses (distributor `0x0800_0000`, CPU interface `0x0801_0000`) and the same SPI
  numbers, describes an `arm,cortex-a15-gic`, and caps the guest at 8 vCPUs. Still to do, both
  needing a GICv2 host and the SDK's images: check that each API 30 to 36 kernel's `config.gz`
  includes `irq-gic` (an API level without it must refuse with the reason), and boot an API 36
  phone on a Raspberry Pi 5 with the boot time, frame pacing and RSS recorded. Then the opt-in
  and the refusal go away.
- **Access to `/dev/kvm`, without root**: join the group that owns it (`sudo usermod -aG kvm
  $USER`, then log in again). `emu` checks this up front and prints that fix when access is
  denied, or how to get KVM when there is no `/dev/kvm` (module, firmware, nested
  virtualization).
- **A renderer and its host libraries.** Google ships no arm64 Linux gfxstream renderer, so the
  fork's is the one that loads ([#2239](https://github.com/auto-mobile-oss/simee/issues/2239)): `emu -provision`
  and `emu -provision-renderer` install it with simee's lavapipe ("The fork's renderer release"
  below). Rendering is software Vulkan on lavapipe for every `-gpu` mode; `-gpu swiftshader` runs
  SwiftShader only where the renderer's `lib64/vulkan` has it, and there is no host GPU backend.
  The overlay has no Vulkan loader, so the host needs `libvulkan1`; lavapipe needs
  nothing beyond glibc and the C++ runtime. Without a renderer `emu` refuses the boot and names
  `emu -provision-renderer`; `-no-renderer` boots anyway, as far as Android gets without graphics
  ([#2270](https://github.com/auto-mobile-oss/simee/issues/2270)).
- **An image whose GLES is ANGLE**: API 35 or newer, or an API 34 image that lists `GuestAngle`
  (API 34 phones and Automotive 34 only [on x86-64](#api-34-on-x86-64-linux)).
  Older ones draw with the host's GL, which arm64 Linux's renderer comes without, so `emu` refuses them
  with that reason. On x86-64 Linux they [boot](#api-29-to-33-on-x86-64-linux).

What KVM does in the kernel, where Hypervisor.framework makes `emu` do it in userspace:

| | Hypervisor.framework | KVM |
| --- | --- | --- |
| Device interrupts | `hv_gic_set_spi`, then `emu` kicks the routed vCPU out of the guest (`wake.rs`) | `KVM_IRQ_LINE` from the device's thread; the in-kernel vGICv3 kicks the vCPU |
| WFI and the arch timer | host-side waits for the timer deadline, polled every 1 ms while an SGI could arrive | in the kernel; the vCPU thread sleeps inside `KVM_RUN` |
| PSCI CPU_ON/OFF/SUSPEND | `emu` (`hv/hvf.rs`) | in the kernel (`KVM_ARM_VCPU_PSCI_0_2`); only SYSTEM_OFF/RESET return, as system events |
| virtio QueueNotify | an MMIO exit to userspace per notify | an ioeventfd per queue: the store completes in the kernel, and a dispatcher thread passes it to the device |
| MMIO decoding | from the data abort's syndrome | decoded by the kernel |
| Graphics memory the guest maps | Metal's, the renderer's own pages (`HvWindow`), which Hypervisor.framework keeps; with lavapipe, or MoltenVK without heaps, as under KVM ([#5219](https://github.com/auto-mobile-oss/simee/issues/5219)) | the buffer's descriptor, mapped by `emu` (`BlobWindow`): KVM follows the host's mapping, so the memory has to stay until the guest's mapping is gone ([#5056](https://github.com/auto-mobile-oss/simee/issues/5056)) |

Interrupts use `KVM_IRQ_LINE` rather than irqfd because the board's SPIs are level-triggered
(the DT says so, as stock's does). An irqfd raises an edge and needs a resample eventfd and an
EOI round trip to emulate a level. `KVM_IRQ_LINE` sets the level directly, with the same cost (one
syscall from the device thread) and no vCPU involved. `emu-kvm` has irqfds for device threads in
another process (vhost-user), which only hold a file descriptor.

Android, verified once (2026-12-30): an API 36 `google_apis` arm64 image in a Lima VM with nested
virtualization on an Apple M3 Max (macOS 27.3, Ubuntu 24.04 with the 7.0 HWE kernel, 8 vCPUs; guest
`-cores 4 -memory 4096`). Cold boots reached `sys.boot_completed` every time, the fork's renderer and
lavapipe drew the launcher, and a touch sent through the console opened Chrome. The times are nested
and aren't published. The same setup on macOS 26.6 did not finish a boot in 10 minutes
([#2240](https://github.com/auto-mobile-oss/simee/issues/2240)); which change made the difference
hasn't been isolated. To do it again: `limactl start --vm-type=vz --nested-virt`, install
`linux-generic-hwe-24.04`, and run `emu` there. simee publishes no arm64 Linux `adb` yet
([#2238](https://github.com/auto-mobile-oss/simee/issues/2238)), so install the distro's.

Two settings that help some x86_64 KVM guests were tried on arm64 in the same kind of VM (2027-01-01, API 36, a Settings scroll; a shared Mac, not publishable) and
left out ([#6505](https://github.com/auto-mobile-oss/simee/issues/6505)). Turning KVM's halt polling off made no difference in 30
paired rounds: a gain of about 10% in the first 14 was gone in the next 16, on a quieter Mac. 2 MiB pages behind the graphics buffers
made no clear difference in three boots each and took about 4% more memory. Guest RAM already gets 2 MiB pages. Of some 7,800 exits a
second in that scroll, 29% were halted vCPUs, 27% interrupts between vCPUs, 22% host interrupts and 22% device registers. An exit
costs far more in a nested VM than on a plain host, so what fewer of them would save has to be measured on a plain one.

`scripts/kvm-android.sh` (the "KVM arm64 Android" workflow, run by hand or when it changes) boots an
API 36 `default` arm64 image under `emu` on KVM inside an emulated arm64 machine (QEMU TCG), waits for
emu's `boot completed` line and takes a console screenshot; it needs no `adb`. Three of three runs passed
on 2026-12-31 ([#6224](https://github.com/auto-mobile-oss/simee/issues/6224)). Boot times there vary
widely between hosted runners and are emulated, so they aren't published. It checks that Android boots,
not what is on the screen.

Also verified: `scripts/kvm-smoke.sh` boots an arm64 Linux kernel on the board under KVM. The
guest brings up its secondary vCPUs through in-kernel PSCI and writes 2000 lines through
virtio-console, whose QueueNotify stores all complete in the kernel. It then powers off through
PSCI SYSTEM_OFF. With no arm64 KVM host available, the script runs KVM inside an emulated arm64
machine with EL2 (QEMU TCG, `virt,virtualization=on,gic-version=3`). That proves the backend is
correct, not that it is fast. GitHub's hosted arm64 runners don't expose `/dev/kvm` (their kernel
logs `kvm: HYP mode not available`), so CI runs the emulated smoke test on x86_64. On an arm64
KVM host, run it natively with `scripts/kvm-smoke.sh --native`, or dispatch the `kvm-arm64`
workflow on a self-hosted runner. Not yet verified: a bare-metal host, images other than API 36
phone, `adb`-driven use, guest clock and debugging
([#2571](https://github.com/auto-mobile-oss/simee/issues/2571)), GICv2 hosts, and numbers against stock
on the same host ([benchmarks](benchmarks-pending.md)). Hosts with 16 or 64 KiB pages are untested too:
KVM maps a blob only when its address, offset and length are whole host pages, and `emu` fails
the guest's map request otherwise.

## ARM-only native libraries on x86_64 guests (#3046)

An app that ships `arm64-v8a` libraries only needs a native bridge on an x86_64 image: the
runtime loads the library named by `ro.dalvik.vm.native.bridge` (stock images from API 30 ship
`libndk_translation.so`). The properties come from the image's own build.prop, which emu doesn't
change, so emu should match stock; that is not yet checked. `info` on a running Android device
reports `abis`: `supported` (`ro.product.cpu.abilist`), `bridge_library`, `native_bridge` and, when
the device runs only x86 code without an active bridge, a `note` saying why an arm64-only app can't
load its libraries. It is `null` when the device isn't running or adb can't answer, and on a parked
device (its guest is frozen, so adb hangs; `abis_note` says to unpark).

Not yet done: the per-API-level table (API 30-37 `google_apis` x86_64: the three properties,
`/system/lib64/libndk_translation.so`, `/proc/sys/fs/binfmt_misc/status`, an arm64-only APK that
loads a JNI library, under emu and the stock emulator), `install`'s error naming the missing
bridge, and the cost of translated code. They need a Linux host with `/dev/kvm`.

## Layout

| Path | What |
| --- | --- |
| `crates/emu-hvf` | Safe wrappers over Hypervisor.framework: VM, vCPUs, GIC, guest RAM with zero-copy file I/O. One of the few crates allowed `unsafe` (see AGENTS.md). |
| `crates/emu-vmm` | The machine: memory map (`layout.rs`), device tree (`board.rs`), the hypervisor seam and its backends' vCPU loops (`hv/`; HVF's PSCI is in `hv/hvf.rs`), what the loops share (`vcpu.rs`), MMIO bus, PL011/PL031, virtio-mmio transport, blk, rng, vsock, snd, host pipe services (adb bridge, `qemud:boot-properties`, `qemud:car`, ...) |
| `crates/emu-avd` | AVD discovery and config (`~/.android/avd`, `config.ini`, system image), form factor (`Avd::profile`), running-instance advertisements, bootconfig encoding |
| `crates/emu-sdk` | Java-free SDK provisioning: repository manifests, verified downloads, unpacking, the on-demand renderer (`emu -provision`, `-provision-renderer`) |
| `crates/emu-ext4` | Native ext4 formatter for first-boot userdata: writes only metadata, so a fresh 10 GiB image takes under 1 MB on disk |
| `crates/emu-fdt` | Flattened device tree writer |
| `crates/emu-container` | Host probe, backend selection (KVM, container, TCG) and the Redroid-style container launcher for Linux hosts with binder ([below](#container-backend-linux-with-binder-and-no-kvm)) |
| `crates/emu-hostart` | Android's runtime (ART) on a plain Linux host, no emulator and no KVM: the launcher behind `host_test`, which runs a module's JUnit tests on it ([host-test.md](host-test.md)), and `host_app`, which starts an app's activity on it ([host-app.md](host-app.md), experimental) |
| `apps/emu` | The `emu` CLI: SDK-emulator-compatible flags, per-AVD instance state, console server, display server |
| `crates/sim-android` | The client front ends use: AVDs as devices, starting `emu`, the console and display-socket clients |
| `desktop/` | simee's Rune window (both platforms), its own workspace |
| `docs/` | [Stock board reference](reference/stock-board.md), [desktop and display design](design/desktop-and-display.md), [roadmap](roadmap-android.md) |
| `scripts/` | Cargo runner that signs with the hypervisor entitlement, SDK overlay (`make shim`), AutoMobile harness (`make harness-android DEVICE=emulator-5554`) |

simee's state for an AVD lives in `<avd>/simee/` (disks, `console.log`, `emu.log`,
`display.sock`, `thumbnail.png`; a frame ring is POSIX shared memory `/simee-<pid>-<n>` with an empty `frames-<pid>-<n>.shm` beside it to find it by after a crash, or a `frames-<pid>-<n>.ring` file where the host has no shared memory); the stock emulator's files beside it
are never touched. Logs and frames can show what is on the device's screen, so the directory is
the user's alone (0700) and the logs, ring files, marks and thumbnail are 0600 (#1553). Whatever makes the
directory first (emu, its launcher, a clone, the `thumbnail` method) goes through
`emu_avd::private`, which also tightens a wider directory left from before when it is the
user's own (another user's, or a link, is left as it is). Windows has no modes: there the
per-user directory's access list keeps it private.

## simee's own adb client (#2237)

simee speaks the adb protocol itself to devices its `emu` runs: straight to the guest's adbd over
emu's adb port (the console port + 1), with no `adb` binary and no adb server on the path. emu's
bridge makes each TCP client its own vsock connection to adbd, so these connections sit beside a
running adb server's and `adb devices` keeps listing the device. It signs adbd's token with
`~/.android/adbkey` (made in adb's format, mode 0600, when there is none), the key emu
pre-authorizes, so simee and stock adb are one host to the device.

Phase 1 moves `adb shell`, `push`, `pull` and `install -r` of an APK (streamed into `cmd package install -S`
as `adb install` does, #4387; push, `pm install -r` and remove on Android 6 and older); every other call still runs the binary. `SIMEE_ADB` picks the transport: `auto` (the
default) uses it for simee's emu and falls back to the binary when adbd can't be reached and
nothing ran; `native` uses it for every emulator and never falls back (a device that doesn't know
the key is offered it, as adb does); `binary` never uses it. Informal, not a published number:
`shell echo` took about 2.3 ms against 12.7 ms through the `adb` binary (median of 20, API 35,
2026-12-07); a 10 MiB push was slower than the binary's (28 ms against about 10 ms), since simee
keeps one write in flight and adb uses `delayed_ack` and `sendrecv_v2`.

## Which `emu` simee starts, and AVDs the stock emulator runs

`simee boot`, `simee boot-many` and the desktop start the release `emu`, because a debug guest
boots several times slower. In order: `$SIMEE_EMU` (or `$EMU_BIN`) as given; an `emu` beside the
running executable, then beside the file it links to (#6027), unless that is a debug build's; this checkout's `target/release/emu`; an `emu`
beside the executable or `target/debug/emu` only when no release build exists; `emu` on the PATH.
A release `emu` older than the sources (`apps/emu`, `crates/emu-*`, `crates/sim-core`) is still
used, with a note on stderr; simee never builds it for you (`cargo build --release -p simee-emu`, then
`codesign -s - -f --entitlements scripts/hypervisor.entitlements target/release/emu`).

An AVD that `emu -create-avd` makes runs under the stock emulator too. Its `config.ini` has no
`fastboot.*` keys, so stock keeps its own default and quick-boots it from a snapshot as it would
an avdmanager AVD; emu has no snapshots and ignores those keys. (Earlier builds wrote
`fastboot.forceColdBoot = yes`, which made every stock boot of such an AVD cold: 15 s instead of
2.8 s. Delete that line from an older AVD's `config.ini` to get quick boots back.)

AVDs the stock emulator runs list as `Booted`. simee's `emu` advertises itself in a
`pid_<pid>.ini` in `~/Library/Caches/TemporaryItems/avd/running` (the stock discovery directory,
which macOS or a cache cleaner may empty: `emu` watches the directory (kqueue on macOS, inotify on
Linux; no timer, #2722) and writes its file back, #832; on Windows it checks every 200 ms). On Linux it also writes it where
stock does and other tools look: `$XDG_RUNTIME_DIR/avd/running`, or `/run/user/<uid>/avd/running`
without that variable (#5050).
A stock emulator run with `-grpc` empties that directory at its start and exit and keeps only
entries whose process's executable path has `emulator` in it or is stock's qemu binary, so simee
starts `<dir>/emu` as `<dir>/emulator/emu`, a hard link to it (#984): `sim-android` links it before
a launch, `scripts/sign-run.sh` after signing (codesign replaces the file, so the link comes
second; `cargo run -p simee-emu` goes through it too), the release archive ships the link, and the
SDK overlay's `emulator/emulator` already qualifies. A symlink doesn't: the kernel runs its
target's path. The process is still named `emu`, and `emu` itself runs as before. Where the link
can't be made (an unwritable directory, a bare `emu` from the PATH), emu runs as is and the watch
restores what stock removes.
The stock emulator 36.x (macOS) writes none. Stock 37.x (checked on 37.2.13, macOS, #927) writes
its own `pid_<pid>.ini` to the same directory, but only while its gRPC service runs (`-grpc
<port>`): a plain `-no-window` run, with or without `-grpc-use-jwt`,
writes none. Its keys are `port.serial`, `port.adb`, `avd.name`, `avd.id`, `avd.dir`, `cmdline`,
`emulator.version`, `emulator.build`, `launcher.dir`, `grpc.port` and `grpc.allowlist`, with no
`emulator=simee`. Setting `ANDROID_EMULATOR_DISCOVERY_DIR` didn't move it (the console's `avd
discoverypath` still names the default path; the qemu binary lists that variable among those its
crash reports record), so neither `emu` nor simee reads it. Every stock run holds
`<avd>/multiinstance.lock` and, unless `-read-only`, writes the qemu PID to
`<avd>/hardware-qemu.ini.lock`. simee takes a stock advertisement's PID first, else that lock's,
checks it is alive and a qemu started with the exact pair `-avd <name>`, and takes the ports from
the advertisement, else `-port N` (adb is N + 1) or `-ports C,A`, else from the emulator-range port
it listens on. The process facts come from the kernel for that one PID, with nothing spawned:
`/proc/<pid>` on Linux, libproc on macOS (`sim-android`'s `host.rs`), where a host-wide `ps -axo`
and `lsof` cost ~60 ms each. A call on one AVD reads only that AVD's lock. A server remembers a
qemu's command line and ports by (PID, start time), so a PID the kernel hands to another program
is asked about again; an emulator is never listed from memory alone, as every call reads the locks
and checks the PID is alive. The parsed pointer and `config.ini` of each AVD are remembered by
(path, mtime, ctime, size, inode) in `emu-avd` (the change time catches a same-size file put back with its old mtime), except files changed in the last 2 s, so resolving a
device reads no AVD file that hasn't changed. The listing of the AVD home is remembered too, by the
directory's own stamp, which an entry that comes, goes or is renamed over changes; a listing
with a link among the pointers or a failed read is not remembered.
`simee info` shows `running.emulator` (`stock` or `simee`), the serial, ports and PID. What needs
simee's `emu` (touch, keys, wheel and frames over `display.sock`, the touchpad) says so and names
the fix instead of failing on a missing socket. `shutdown` interrupts the qemu process
(`kill -INT`, a clean exit for the stock emulator with no console session), after re-checking
that the PID still is a qemu running that AVD. `simee list` does not mark the emulator yet: `DeviceInfo` has no
field for it.

## Rendering modes

`emu -gpu MODE` takes the stock emulator's names, and an AVD's `hw.gpu.mode` in `config.ini`
applies when no `-gpu` flag is given (the flag wins). An unknown mode is an error that lists
the valid ones. Every mode renders through gfxstream; what differs is the Vulkan driver under it.

| Mode | Runs on | Use it when |
|---|---|---|
| `auto`, `host` (default) | the host GPU through MoltenVK/KosmicKrisp; lavapipe if MoltenVK fails here | a normal desktop session |
| `lavapipe`, `swangle`, `angle_indirect` | lavapipe, software Vulkan on the CPU | no GPU, CI, headless hosts |
| `swiftshader`, `swiftshader_indirect` | SwiftShader, software Vulkan on the CPU (Linux hosts only; see below) | comparing against lavapipe |
| `software`, `guest` | lavapipe, with stock's notice that guest rendering isn't supported | an AVD configured that way keeps booting |
| `off`, `none` | lavapipe, with stock's notice, as stock 37.2 does: no SDK image renders in the guest, and a guest with no renderer never finishes booting (its hwcomposer needs the host connection, #2270), so every mode is refused at boot when the renderer is missing (`emu -provision-renderer` installs it; `-no-renderer` boots anyway) | scripts written for stock (flag only; `hw.gpu.mode=off` in `config.ini` is ignored) |
| `metal` (flag only, experimental) | `host`, and posted frames also go to simee's encoder as IOSurfaces copied on the GPU instead of read back | measuring the Metal present path (#356, docs/research/metal-present.md) |

SwiftShader doesn't work on macOS hosts: the renderer aborts at init with "Failed to find memory
type for ColorBuffers" (6 of 6 boots on API 30 and 36, M3 Max, 2026-11-27, #397). So `emu -gpu
swiftshader` (or `swiftshader_indirect`) is refused up front with "use -gpu lavapipe", and an AVD
whose `hw.gpu.mode` says `swiftshader` runs lavapipe instead and prints a notice.

On Linux hosts the driver depends on the renderer that loads. With simee's own (the fork's release,
which `emu -provision` and `emu -provision-renderer` install and Linux loads by default, #4160),
drawing runs on its lavapipe:

| Mode (flag or `hw.gpu.mode`) | Runs on, Linux with simee's renderer | Notice |
|---|---|---|
| unset, `auto`, `lavapipe`, `swangle`, `angle_indirect` | simee's lavapipe | none |
| `host` | simee's lavapipe: there is no host GPU backend on Linux yet | yes |
| `software`, `guest`, `off`, `none` | simee's lavapipe | stock's in-guest notice (the flag; `off` and `none` in `config.ini` are ignored) |
| `swiftshader`, `swiftshader_indirect` | SwiftShader (x86_64; the arm64 renderer has none and runs lavapipe) | on arm64 |

lavapipe needs no X11 packages: it links glibc and the C++ runtime, and loads the X11 client libraries only for
a program that draws into an X11 window, which `emu` doesn't. On x86_64, when `ldd` can't resolve something it
links (a glibc older than 2.35), `emu` names it and runs SwiftShader, which is slower.

A renderer installed before `lavapipe-26.2.8-13` does link them. `emu -provision-renderer` installs the current one, or on Debian and Ubuntu:
`apt-get install -y libx11-6 libx11-xcb1 libxcb1 libxcb-dri3-0 libxcb-present0 libxcb-randr0 libxcb-shm0 libxcb-sync1 libxcb-xfixes0 libxshmfence1`.

lavapipe trades memory for speed. Four API 35 or 36 phones at once on a 4-CPU GitHub runner (one run
each, not a quiet host): emu used 1.3 to 1.5 GB for all four, against about 0.8 GB on SwiftShader.
`-gpu swiftshader` goes back.

With Google's renderer (`SIMEE_RENDERER_SOURCE=prebuilt`, or simee's not installed) on x86_64, only
`-gpu lavapipe` or `hw.gpu.mode=lavapipe` runs lavapipe, Google's, which can crash `emu` late in boot
(#4033). Every other mode runs SwiftShader, with a notice for `host` and for the other software modes.

On macOS the memory a guest maps under lavapipe is shared memory the renderer makes (#5219). Google's
37.2.13 can't make any there, so a guest with a virtio-gpu (API 33 and newer) is refused before the boot,
with the fix: `emu -provision-renderer` installs a renderer that can (`emu -provision` keeps a 37.2.13 the
SDK has).

`emu -gpu-driver FILE` names any Vulkan driver by its loader manifest (for example
`/usr/share/vulkan/icd.d/radeon_icd.json`). It is passed as `VK_DRIVER_FILES` and
`VK_ICD_FILENAMES`, and `ANDROID_EMU_VK_ICD` is unset so gfxstream uses the manifest it is given.
A manifest named `lvp_icd*.json` keeps `ANDROID_EMU_VK_ICD=lavapipe`, because gfxstream special-cases
lavapipe (and then loads the renderer's own `lib64/vulkan/lvp_icd.json`, not the named file).
`ANDROID_EMU_VK_SELECT_GPU` passes through to gfxstream, which picks a device by index or name.

Each boot on Linux prints the device that draws and how its memory reaches the guest, for example
`emu: rendering on llvmpipe (LLVM 22.1.8, 256 bits), memory shared as OpaqueFd`. The renderer asks
for opaque file descriptors, which simee's lavapipe and SwiftShader both offer.
`EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf` asks for dma-bufs instead. On lavapipe they need a
`/dev/udmabuf` that `emu` may open (the `kvm` group's on Ubuntu); without it the renderer aborts. A driver that
doesn't offer what is asked stops the boot with the reason (#4159): Android would boot to a black screen.

### Which images get the Vulkan-only renderer

The Vulkan-only renderer (see "Vulkan-only renderer" under the performance notes) applies only to
guests whose GLES is ANGLE on their own Vulkan. Every other image keeps the GLES encoder over a
renderer with GL, so it still pays the readback and retiling the Vulkan-only renderer removes. The
choice is `default_egl` in [`crates/emu-avd/src/pick.rs`](../crates/emu-avd/src/pick.rs); `EMU_GUEST_EGL`
overrides it, and `simee doctor --recommend` lists it per installed image ([host-settings.md](host-settings.md)). A guest also needs bootconfig for the Vulkan-only renderer (`guest_on_angle`).

| Image | Guest GLES | Renderer | Why |
|---|---|---|---|
| API 29 to 33, every form factor | GLES encoder | GL, GL composition (Vulkan composition on Linux, [why](#api-29-to-33-on-x86-64-linux)) | their ANGLE finds no EGL config for SurfaceFlinger on the renderer's Vulkan (API 33 aborts "no suitable EGLConfig found" and restarts forever) |
| API 34 phone, TV, Wear, Automotive (no `GuestAngle`) | GLES encoder | GL, GL composition | their 2024 ANGLE (2.1.24303) feeds a float vertex format to a `uvec2` shader input: black on every host driver, and MoltenVK drops the pipelines (#1290). Boot 15.8 s on the encoder against 9 to 10 s on ANGLE (research note; not in [benchmarks](benchmarks.md)). TV and Automotive 34 weren't checked on a device |
| API 34 phone, Wear OS and Automotive on x86-64 Linux | ANGLE | Vulkan-only | their ANGLE draws right there with the memory shared (#5317) and fences kept (#5355), and it is what stock's `GuestAngle` mode uses ([more](#api-34-on-x86-64-linux)) |
| API 34 google-xr (`GuestAngle`) | ANGLE | Vulkan-only | its 2026 ANGLE draws with no pipeline errors |
| API 35 | ANGLE | Vulkan-only | draws on ANGLE |
| API 36 and newer | ANGLE, UI drawn with Skia on Vulkan (`VulkanVirtualQueue`) | Vulkan-only | as stock's `GuestAngle` mode |
| `ai-glasses`, any API | GLES encoder | GL, GL composition | their projection client draws decoded YUV frames with GL, which fails on ANGLE and leaves the display black (#1519) |

The API 34 history, including why API 34 went back and forth between MoltenVK, KosmicKrisp and the
encoder, is in [docs/research/api34-moltenvk.md](research/api34-moltenvk.md).

Rendering inside the guest (virtio-gpu 2D with Mesa in the image) isn't possible with SDK
images: a scan of the API 34 to 37 system images found none that ships a guest renderer, and
stock 37.2.13 reports "the system image does not support guest rendering" and falls back to
lavapipe for an AVD configured for it. `emu` does the same and prints that notice once.

## Typing non-ASCII text: device check

[#1120](https://github.com/auto-mobile-oss/simee/issues/1120)'s device check found that `type` didn't enter non-ASCII
text on any level ([#1410](https://github.com/auto-mobile-oss/simee/issues/1410)). After #1410's fix, 2026-12-01: `simee call
type` with `clear: true` on an Apple silicon Mac, simee's `emu`, one fresh AVD per level from the installed
`google_apis` arm64 image, in Settings' search bar, the text read back from the focused `EditText` with
`uiautomator dump` and compared exactly; 5 runs of each string per level. API 32 and 35 weren't rerun (32 has
33's layout, 35 has 34's and 36's). Compose and WebView fields were checked on 2026-12-06, below.

| API | Ctrl and Paste keys in the layout | `héllo wörld` | `日本語テキスト` | `emoji 😀👍🏽` | `mixed ASCII then ünïcödé` | `mixed ASCII then ` (`mode: keys`) | `abc def` (`mode: keys`) | `restore_clipboard: true` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 31 | no (`qwerty.kl`) | 5/5 | 5/5 | 5/5 | 5/5 | 5/5 | 5/5 | pass |
| 33 | no (`qwerty.kl`) | 5/5 | 5/5 | 5/5 | 5/5 | 5/5 | 5/5 | pass |
| 34 | yes | 5/5 | 5/5 | 5/5 | 5/5 | 4/5 (one gave `mixed `); 10/10 of a longer string | 5/5 | pass |
| 36 | yes (`qwerty2.kl`) | 5/5, and 10/10 more | 5/5 | 5/5 | 5/5 | 5/5; 10/10 of a longer string | 5/5 | pass |

Before the fix, every non-ASCII string failed on API 31 to 33 (`héllo wörld` gave `ahvllo wvrld`), `héllo wörld`
gave `höllo wörld` on 34 to 36, and `mixed ASCII then ` typed as ` then `. What changed, and why:

- **No Ctrl before API 34, under stock too.** Those images' `qwerty2.idc` says `keyboard.layout = qwerty`, and
  `qwerty.kl` maps neither Ctrl (scan code 29) nor Paste (135): `dumpsys input` shows
  `KeyLayoutFile: /vendor/usr/keylayout/qwerty.kl`. The file is chosen by the keyboard's name and ids, which are
  stock's (`qwerty2`, 0627:0001), so stock's emulator gets the same layout; giving the guest a Ctrl would mean a
  keyboard stock doesn't have. So the paste is KEYCODE_PASTE injected with `adb shell input keyevent 279` on every
  level, and `clear` before API 34 is Alt+Down, Shift+Alt+Up, Backspace (keys `qwerty.kl` has; TextView and Compose
  both take them). `adb shell input keycombination 113 29` (Ctrl+A) selects on API 33 but types `a` on API 31.
- **Each modifier of the no-Ctrl select-all is pressed once** (#2213). qwerty2's key character map is `type ALPHA`,
  so TextView's `MetaKeyKeyListener` treats Shift and Alt as chorded or toggled: one released before a key TextView
  handled stays RELEASED and its next press locks it, and `ArrowKeyMovementMethod.isSelecting` reads that state, not
  the event's Shift. With Shift released and pressed again between Shift+Alt+Up and Shift+Alt+Left, `type` then
  `select all` left nothing selected and the caret at the start (the input method's `mCursorSelStart=0
  mCursorSelEnd=0`, composing the first word) in 1 to 5 of 10 or 20 runs on API 29 and 33 (Contacts' First name,
  Settings' search; the dispatcher's recent queue showed the Left with Shift in its meta state). Alt held across all
  four steps and Shift across the last two: 20 of 20 in each field on API 29, 33 and 35, 2026-12-06.
- **The paste waits for the app.** `input` returns once the app has handled the key, so the clip has been read before
  the next `set-hex` and before later keys. The guest never echoes a clip the host set back over the pipe (checked on
  33 and 36), so there is still no signal that the guest clipboard holds it; a fixed pause covers the agent's read
  (below).
- **Text with a non-ASCII character is pasted whole** (control keys still pressed). Gboard commits a typed key
  asynchronously, so a key just before a paste could land after it: split into keys and pastes, `héllo wörld` gave
  `héllo öwrld` in 2 of 10 runs on API 36; pasted whole, 10 of 10 passed.
- **Keys are paced, 5 ms apart.** The ASCII loss was a burst: every `event send` written to the console at once.
  On API 36 a 34-character string sent that way lost stretches in 3 of 3 runs. A 64-character one with each
  stroke answered before the next and no pause lost text in 2 of 5 runs; with 3, 5 or 10 ms between strokes, in none
  of 10 each. The host was busy (1-minute load 50 to 110 on 16 CPUs) throughout.
- `restore_clipboard: true` puts the old clip back on every level.

**A pause on each side of a paste (2026-12-06).** `olé\nnaïve` in `auto` mode (a paste, Enter, a paste) came out
right in 0 of 8 runs in Google Contacts' Notes field on API 36 (`\nnaïve`, `olénaïve`): the field autocorrects
(`inputType` 0x2c001), and an Enter sent milliseconds after Paste reached Gboard before Gboard had seen the paste,
so it dropped the Enter or replaced the pasted word. A test app with a clip listener showed the other gap: the guest
sets its clip about 10 ms after `delivered`, and a Paste pressed in that window pasted the old clip once in 56 runs
(`olé\nolé`). With 20 ms between the steps 8 of 8 passed; `type` now waits 50 ms after `delivered` and 50 ms after a
Paste that more text follows (`textedit::ANDROID_PASTE_SETTLE`). After it, on simee's `emu`, fresh `google_apis`
arm64 AVDs, read back exactly (a test app's text listener, or `uiautomator dump` of the focused field):

| Field | API 36 | API 31 |
| --- | --- | --- |
| Contacts Notes (View, autocorrects), `olé\nnaïve` `auto` | 45/45 | 15/15 |
| Test app multi-line `EditText`, `olé\nnaïve` `auto` | 15/15 (0x2c001), 40/40 (0x20001) | 15/15 |
| Messages "To" (Compose on 36; `MultiAutoCompleteTextView` on 31), `Zoë 東京 🎉` with `clear` | 10/10 | 4/4 |
| Compose "To": `abc naïve 漢字 👍 x`; `select all` then `done 😀` | 5/5; pass | not run (no Compose field on the image) |
| `android.webkit.WebView` `<textarea>` and `<input>`: `Zoë 東京 🎉`, mixed with `\n`, `clear`, `select all` | pass | not run: WebView 91's renderer crashed at start until #2178 (below) |
| View, WebView: `select word_left` (36) or `left` 5 (31), then `Ünïcode` | pass | pass |

**WebView on API 31 (#2178, 2026-12-06).** WebView 91's renderer died at start: its seccomp SIGSYS handler
faults at the syscall's number, and the minidump's fault address was `0xe2` (`mprotect`, `x8`) with
`AUDIT_ARCH_AARCH64` in `x25`. Hypervisor.framework passes the M3's `ID_AA64PFR1_EL1.BT` through, so the guest
had `bti` in `/proc/cpuinfo`, bionic maps BTI-marked libraries with `PROT_BTI`, and Chrome 91's renderer policy
allows only read, write and exec in `mprotect`. Stock 37.2.13 on the same AVD shows no `bti` and its WebView runs.
`emu` now clears `BT` (`vcpu::guest_id_aa64pfr1`); the license viewer's WebView then renders with no tombstone
or minidump. The other `/proc/cpuinfo` differences from stock on an M3: `emu` shows `i8mm`, stock shows `ssbs`.

Typed keys go through the input method like a hardware keyboard's: in a field that asks for capitals (Compose's
"To", a WebView input, Contacts after `clear`), Gboard turned a typed `hello` into `Hello`. A paste isn't changed.

**After #2179 (2026-12-06, #1420).** Same setup, AVDs `google_apis` arm64, every call through `simee call`:

| Check | API 30 | API 35 | API 36 |
| --- | --- | --- | --- |
| `olé\nnaïve` `auto` with `clear`, Contacts Notes | not run | not run | 30/30 |
| `olé\nnaïve` `auto` with `clear`, Chrome `<textarea>` (a host page through `port_reverse`) | not run (Chrome 83 never drew the page) | not run | 10/10 |
| Chrome `<input>`: `naïve 漢字 👍` with `clear`; `select word_left` then `Ünï`; `select all` then `ok` | not run | not run | pass |
| Settings search: `clear`, `select all`, `select left` 3, `left` 2 then `right` 1, `word_left` (35) or its error (30), `clear` on an empty field | pass, no stray character | pass, no stray character | not run |
| Messages "To" (Compose): `Zoë 東京 🎉` with `clear`; `select all` then `done 😀` | not run | pass | not run |

- In Messages' Compose "To" on API 35, a `clear` right after typed keys left text in 2 to 5 of 6 runs
  (`hello world`, `hell`, `hello wor`) on a freshly started Messages, and in none of 12 with 1 s between them. The
  same happens with no simee at all: `adb shell 'input text hello%sworld; input keycombination 113 29; input keyevent
  112'` left text in 7 of 18 runs. The app puts back its own copy of the query after the field empties; it isn't a
  key-order bug, and settings search (a View) cleared 6 of 6 with no pause.
- **A long clip.** emu takes 16 MiB and `clipboard_get` gives back all of it (it reads emu's copy), but an app reads
  the clip in one binder reply (`IClipboard.getPrimaryClip`), the clip's UTF-8 bytes plus a header of 112 (API 30) to
  252 bytes (36), and a process's binder buffer is 1 MiB less two pages (1,040,384 bytes). 1,040,000 bytes pasted on
  35 and 36; 1,048,576 killed the app that pasted (`binder_alloc_buf ... failed, no address space`,
  `DeadSystemException`) on 30, 35 and 36, and Gboard with it on 30 and 35. Nothing is truncated, so `clipboard_set`
  sets the text and answers a `warning` over 1,000,000 bytes (`sim_core::clipboard::ANDROID_APP_READ_MAX`); `type`
  pastes at most 5000 characters, far under it.

## App preferences

The `prefs_*` methods ([docs/api.md "App preferences"](api.md#app-preferences-prefs_)) read,
write and watch an app's preferences with no SDK in the app. On Android they reach the files the
app keeps in its data dir, over adb (`crates/sim-prefs-links/src/prefs/android.rs`):

| Store | File in the app's data dir | Store id | Read and written as |
| --- | --- | --- | --- |
| SharedPreferences | `shared_prefs/<name>.xml` | `shared_prefs/<name>.xml` | Android's `XmlUtils` map, written as `FastXmlSerializer` writes it (`android/xml.rs`) |
| DataStore preferences | `files/datastore/<name>.preferences_pb` | `datastore/<name>.preferences_pb` | Jetpack DataStore's `PreferenceMap` protobuf, with no schema compiler (`android/datastore.rs`) |

- `prefs_stores` lists the files of both kinds that the app has. Any other file (a Proto
  DataStore's `<name>.pb`, a database) isn't a preference store here.
- `prefs_read` reads each file's bytes back through one adb shell in the data dir and parses them
  on the host. While `<name>.xml.bak` exists, a SharedPreferences store reads as the backup,
  since that is what the app loads: Android renames the file to `.bak` while it rewrites it and
  restores it after a crash. What a map can hold that no type here holds exactly (`<null>`,
  `<double>`, the arrays and nested maps `XmlUtils` knows, a DataStore `Value` with nothing set)
  reads as `unsupported`, and a write keeps it as it was, so editing one key never drops another
  the app reads. Android 12's binary XML (`ABX`) is used for system files, never an app's
  preferences, and is refused by name.
- `prefs_write`, `prefs_delete` and `prefs_batch` change one store; a batch is checked whole and
  written once.
- `prefs_watch` follows the app's stores (or one) as described below.

**Why a write stops the app.** A running app keeps its preferences in memory and writes the
whole copy back on its next `apply`/`commit` (or DataStore update), over a write made under it.
Each of its other processes (`<package>:<name>`, a sync service) does the same. So a write that
changes something, while any of the app's processes runs, goes in this order:

1. Stop the app with `am force-stop`, which ends every process of it. When its processes can't
   be listed, the app is stopped whatever runs.
2. Read the store again, since the app's last write may have landed after the first read.
3. Apply the ops and write the file atomically: a temp file beside it, renamed over it, with the
   owner, mode and SELinux label the file had.
4. Remove a stale `<name>.xml.bak`, which the app would otherwise restore over the write.
5. Launch the app again if its main process was running (`app: "relaunched"`). A background
   process alone isn't restarted: it starts again when the app or the system asks for it. When
   the launch fails, the answer is `app: "stopped"` with a note, and the app reads the new values
   when it next starts.

A value the file can't take is refused before anything is stopped. A write that changes nothing
(a delete of a key that isn't there, a value the key already has) touches neither the file nor the
app (`app: "untouched"`). `visible` is always `now` on Android: the app either wasn't running or was
stopped, and reads the new file when it starts.

**How the feed polls.** `prefs_watch` keeps one adb shell open in the app's data dir and polls it
every 250 ms (`POLL` in `prefs/android.rs`). Each poll is one script: the `cksum` of every store
file, backups first, with no file read back. Only the stores whose checksum moved are read and
diffed key by key. A file that doesn't parse, or that went away between its checksum and its read
(a write caught halfway), is read again on the next poll. A store one poll doesn't find is
reported removed only when the next poll doesn't find it either, since a write in progress can
rename it away for a moment. When the shell ends, the feed opens one new shell; when that fails
too (the device stopped), the feed ends.

**inotifyd instead of the poll (evaluated, not adopted; #179).** Toybox's `inotifyd`, run as
`run-as <package> inotifyd - shared_prefs:wMymnd files/datastore:wMymnd`, runs as the app and sees
every write on API 36: SharedPreferences renames the file to `.bak`, writes the new one and closes
it (`m`, `y`, `n`, `w`, `d`); DataStore writes `<name>.preferences_pb.tmp` and renames it over the
store (`n`, `w`, `m`, `y`). A DataStore file moves almost as soon as `edit` returns, and a
SharedPreferences file only after `QueuedWork`'s 100 ms `apply` delay, so on the poll most of the
feed's latency is the poll interval and the read after it, not the app. An event-driven feed would
answer in about one read after the file lands, but the guest's `inotifyd` outlives the adb client
that started it (the feed would have to kill it by pid through the same `run-as`), and it watches
only directories that exist, so an app with no `files/datastore` yet needs the poll anyway.

**Apps that aren't debuggable.** Every call reaches the data dir the way the app-file methods
do (`sim_android::files`), trying these in order:

1. `run-as <package>`, which runs as the app's own uid. Android allows it only for a debuggable
   app, so a debug build works on any image, Play Store images included.
2. Root, for an app that isn't debuggable: adbd already running as root, or `su 0`. Both exist
   only on userdebug and eng system images, such as `google_apis`, not on the production
   `google_apis_playstore` images. `su 0` leaves adbd and the forwards through it alone.

The preferences methods never run `adb root`, unlike the file methods' `root: true`: it restarts
adbd, which drops the device's adb forwards and open shells. Through root, reads, writes and the
feed work as they do through `run-as`. A write keeps the file's owner, mode and SELinux label, so
the app can still read a file root wrote. A release app on a production image is refused, and the
error gives why each way failed (`run-as: package not debuggable`, no root) and what would work: a
debuggable build of the app, or a userdebug or eng system image (`google_apis`, not
`google_apis_playstore`).

## Window modes (#2483)

`tasks` lists the device's tasks (id, package, windowing mode, bounds, the activity stack from root
to top, which task is resumed) and `window_mode` moves one between fullscreen, freeform, split
screen and picture in picture. Both run over adb. `tasks` also has a native path from API 30:
simee's guest agent (the `app_process` server behind `settings`) asks the activity service for the
same `activities` dump through its binder, with no shell, and the same parser reads it, so both
paths answer alike. `window_mode`'s native path (ActivityTaskManager's calls from the agent) isn't
built. The parser reads `dumpsys activity activities` in each layout of
API 24-36: the task header's `mode=` (API 30+), else the enclosing `Stack #N:` or `RootTask #N:`
header's (API 28-31), else the top activity's `mWindowingMode`; bounds from the resolved
`bounds=[l,t][r,b]` (API 30+), the task's `mBounds=Rect(...)`, its root task's, or the top
activity's (an empty `Rect(0, 0 - 0, 0)` means "inherit"). API 24-27 print no mode.

`window_mode` doesn't trust any one command. Each mode has an ordered list, and the dump is read
back after each for up to 3 s (every 250 ms); the first that shows the mode wins, a command a
release lacks is a `failed` or `not_reached` attempt in the result, and none winning is an error
that lists them:

| Mode | Commands |
| --- | --- |
| `fullscreen` | from split on API 32+: the WM Shell's `exitSplitScreen <task>`; then `am start ... -n <root component> -f 0x10200000 --windowingMode 1` (the launcher icon's flags, so the running task comes forward) |
| `freeform` | `enable_freeform_support` and `force_resizable_activities` set to 1 when they aren't (their earlier values come back as `settings_before`, and `restore` lists the `settings` calls that put them back; the call doesn't make them), then the same start with `--windowingMode 5`; `bounds` then `am task resize <task> <l> <t> <r> <b>`, which only a freeform or multi-window task takes. Phone images whose `config_freeformWindowManagement` is false can refuse freeform with both settings on |
| `split` | API 32+: `dumpsys activity service SystemUIService WMShell splitscreen moveToSideStage <task> <0 top/left \| 1 bottom/right>`, then the same without `splitscreen` (12L and 13 register it bare; 14+ with the module name). A freeform task is made fullscreen first, which the shell can't split. No ratio is set |
| `pip` | no shell command puts an arbitrary app there: the task is brought forward (fullscreen start) unless it already is, then `input keyevent KEYCODE_HOME`. The app has to declare `supportsPictureInPicture` and enter it when the user leaves (`setAutoEnterEnabled(true)` on API 31+, else `onUserLeaveHint`); otherwise the mode isn't reached and the call errors |

The system may clamp freeform bounds to the display or the app's minimum size: that is an error
naming the bounds it read back, not a success. Element coordinates need no mapping in a window:
`observe` and `tap` use absolute display pixels. Not verified on a device yet: the commands come
from the AOSP sources and AutoMobile's notes on them; the fixtures in `sim-core` are
reconstructed, so a local lane should run the device checks in the pull request for #2483.

## Benchmarks

`scripts/android-bench.sh` boots an AVD the same way under either emulator and measures it. The
current numbers, cold and warm, and how they were taken are in [benchmarks.md](benchmarks.md).

Both run guest code natively on the CPU. The differences are in the VMM: no
userspace GIC, fewer device threads, and RAM that is only committed when touched.

## Provisioning without Java

simee needs a system image, platform-tools (adb) and, for graphics, the gfxstream renderer.
Java, sdkmanager, avdmanager, Python, e2fsprogs and the full emulator package aren't required
(userdata is formatted natively by `crates/emu-ext4`). The `emu` binary provisions the rest
itself:

```bash
emu -list-images -tag google_apis                       # stable arm64 images for this host
emu -list-images -refresh                              # fetch the manifests again (also with -provision), whatever the cache's age
emu -provision 36 -create-avd small36                   # platform-tools + google_apis image + renderer + AVD
emu -provision 35 -tag google_apis_playstore -create-avd play35 -lcd 480x800@240 -cores 2 -memory 1536
emu -provision 36 -dry-run                              # resolve only: URL, size, sha1, install dir
emu -provision 36 -no-renderer                          # skip the renderer (Android then stops short of boot_completed; booting that AVD is refused
                                                        # until `emu -provision-renderer` runs, or unless you pass -no-renderer)
emu -provision 34 -tag android-automotive               # no plain 34 image: picks the newest, 34-ext9
emu -provision-renderer                                 # install or update just the renderer
emu -provision-package platform-tools                   # install one package: platform-tools, build-tools;36.0.0, platforms;android-36
emu -provision 37 -channel canary                      # a preview image: -channel stable (default), beta, dev or canary
# which renderer emu loads: -renderer <lib64 dir> or SIMEE_RENDERER=<dir> wins (invalid: an error); else the SDK emulator package unless it is
# built for another architecture or simee's own copy is newer. The plan line says which and why.
emu -provision-dhu -dry-run                             # Android Auto's Desktop Head Unit: URL, size, sha1, license
emu -provision-dhu -accept-licenses [-dhu-beta]         # install it into <sdk>/extras/google/auto
emu -provision-tracing 1.0.1 [-dry-run]                    # libtracing_perfetto.so for ui_updates trace: URL, size, SHA-256 pinned
emu -create-avd NAME -sysdir system-images/android-36/google_apis/arm64-v8a -lcd 720x1280@320
emu -create-avd NAME -sysdir ... -no-golden             # a pristine first boot: no golden user data
emu -create-avd NAME -sysdir ... -profile software-lite # a phone for software mode: 540x960, 30 Hz (below)
```

**The license (#3029, #3622).** Every package `-provision`, `-provision-package` and
`-provision-renderer` downloads from Google is under a license the repository manifest names
(the [Android Software Development Kit License](https://developer.android.com/studio/terms), or a
preview or vendor license that names itself). Before the first download emu prints its name and
URL. At a terminal it asks once; with no terminal it downloads nothing and refuses naming
`-accept-licenses` and `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1` (`simee tooling install` and
`simee create --install`: `--accept-android-sdk-license`; the API and MCP:
`accept_android_sdk_license: true`). An acceptance is recorded the way `sdkmanager --licenses`
records it: `<sdk>/licenses/<license id>` gets a line holding the SHA-1 of the license text as
sdkmanager reads it (whitespace trimmed and collapsed; `24333f8a63b6825ea9c5514f83c2829b004d1fee`
for the current Android SDK License). So an SDK set up by Android Studio or `sdkmanager` needs no
flag, a later simee run isn't asked again, and the stock tools see simee's acceptance. A revised
license text has a new hash and asks again. `-dry-run` names the license and needs no acceptance.

**No JDK, for what runs on the device (#6012).** `observe`, `watch`, UI actions and simee's own path for settings
run small Java programs on the device. simee carries both already built (`crates/sim-android/native/*.dex`, 160 KB), so
a host needs no JDK, no `build-tools` and no platform for them, and `simee doctor` asks for none. It writes them to its
cache directory (`SIMEE_CACHE_DIR`) and pushes them from there.

**A JDK, to change those programs (#5575).** A checkout whose `SimeeUi.java` or `SimeeSettings.java` differs from what
the checked-in dex was built from compiles it on the host instead, once per version; `crates/sim-android/native/build.sh`
rebuilds the dexes, and a test fails until they are. Compiling on the host needs the SDK's `build-tools`, a platform from
API 34 on, and a JDK, 11 or later: the first of `SIMEE_JAVAC`, `JAVA_HOME`, the `PATH` and Android Studio's own whose `java -version` answers.
The SDK's `d8` is run with the same one, although by itself it takes the `PATH`'s `java`. `simee doctor` says which JDK
is used then, and what was wrong with any it skipped.

**A JDK, for Gradle projects (#4396).** `emu -provision-package` installs Android packages only. Building an app with Gradle (`simee build-app`, `./gradlew assembleDebug`,
`connectedDebugAndroidTest`) needs a JDK on the `PATH` or in `JAVA_HOME`: JDK 17, which the Android
Gradle plugin has needed since 8.0. `sudo apt-get install -y openjdk-17-jdk-headless` on Debian and Ubuntu,
`brew install --cask temurin@17` on a Mac, `winget install EclipseAdoptium.Temurin.17.JDK` on Windows. A
newer one works up to what the project's Gradle supports. `build_app` puts that command first in `errors` when
the build found no JDK, or one it can't run on. A project built with Bazel can download its own.

**System images by short name (#3673).** `simee tooling images [list|install|remove] [NAME...]`
(API method `tooling_images`) names an image as `API[/tag]`: `36`, `36/play`
(`google_apis_playstore`), `34/aosp` (`default`), `37.0/google_apis_ps16k`. The ABI is always the
host's. `list` shows what the SDK has, what uses each image and, when a `simee.toml` (or
`.simee/android.toml`) at or above the working directory has `[android] images = [...]`, which of
those are installed. `install` goes through `tooling_install`'s policy, space and license checks,
one image after another, and with no names takes the project file's. `remove` is
`tooling_cleanup`'s plan limited to the named images: a dry run, then `--run` with the plan's
token. An image an AVD or a golden references, a running device uses, or a pin or the lock file
names is refused, and the refusal names what holds it. The stock path (`sdkmanager`, the Android
CLI) is not wired into this method yet.

`-create-avd` (and `-provision ... -create-avd`) also keeps one settled "golden" user data per
system image: the first AVD of an image boots to the launcher (with adb, twice: #2720) and is stopped, and every later
AVD of that image starts from a copy-on-write clone of it, skipping the first boot's extra minutes
(apexd decompressing the image's compressed APEX files, `system_server`'s first-boot work). How it
is keyed, locked and invalidated, and what it saves, is in [farm-android.md](farm-android.md#golden-user-data-per-system-image).

`-provision-dhu` fetches Google's Android Auto Desktop Head Unit (`extras;google;auto`) only when
asked. It is under the `android-sdk-license` terms, which don't allow redistribution, so simee
never bundles it and refuses to install it without `-accept-licenses`; `-dry-run` needs no
acceptance. The archive is chosen per host (macOS arm64 and x64, Linux x64, Windows x64; any other
host is told which have one), stable (r2.0) by default and `-dhu-beta` for r2.1, checked against
the manifest's size and sha1, unpacked beside its final name, `desktop-head-unit` made executable
and the directory moved in whole (the replaced copy is set aside under `.downloads`). Archive members
that are absolute or contain `..` are refused, and so is a program that is a symlink. It lands in the
SDK's own `extras/google/auto`, so an install by Android Studio's SDK Manager is reused when it is
the requested revision or newer. simee records the revision and channel it installed in `.simee-dhu`; a
newer revision installs over it, and so does `-dhu-beta` over the same revision's stable install. A
stable request over a newer beta installs nothing; to go back to stable, delete
`<sdk>/extras/google/auto` and rerun.

`-provision-tracing VERSION` fetches `libtracing_perfetto.so` (Apache-2.0, from Google's Maven)
only when asked, for `ui_updates {source: "trace"}` on apps that bundle Compose's runtime-tracing
without it. Each pinned version carries the AAR's size and SHA-256 in `emu-sdk`'s `tracing.rs`; an
archive that differs is deleted and never unpacked, and a version that isn't pinned is refused
naming those that are. `jni/<abi>/` is unpacked into `<sdk>/simee/tracing-perfetto/<version>/` and
moved in whole. `$SIMEE_MAVEN_BASE_URL` points at a mirror (the pin still applies).

**adb on arm64 Linux** ([#2238](https://github.com/auto-mobile-oss/simee/issues/2238)). Google ships no
platform-tools for arm64 Linux. `.github/workflows/adb-arm64.yml` (on `ubuntu-24.04-arm`) runs
`scripts/adb-build.sh`, which builds `adb` and `fastboot` from AOSP's platform-tools sources
(the nmeum/android-tools CMake build, Apache-2.0 with the third-party licenses shipped in the
archive), statically linked, and uploads `platform-tools_r<version>-linux-arm64.zip` to a simee
release. `emu -provision` installs it as the `platform-tools` package on that host, through the
usual stage, rollback copy and history, after checking its size and SHA-256 against
`crates/emu-sdk/adb-pin.txt`; an archive that differs is deleted. Google's archive always wins
where the repository has one. The pin file is the one place a version bump edits (`version`,
`android_tools`, `release`, then the size and hashes the workflow prints); a weekly job compares it
with Google's newest stable platform-tools and opens an issue when they differ.
`$SIMEE_ADB_BASE_URL` points at a mirror (the pin still applies). The android-tools project lags Google (its newest tag was 37.0.1 against Google's 37.0.3 when this was pinned), so the build's `adb version` can trail the stock release until it tags a newer one. Not yet: the first build is
unpublished until the workflow has run, so until the pin carries a SHA-256 `emu -provision` says
it has no build for the host. Not yet measured on an arm64 Linux host: `adb devices` and
`adb install` against an emu device.

`crates/emu-sdk` reads Google's repository manifests (`repository2-3.xml`, and
`sys-img/<tag>/sys-img2-3.xml` per tag), picks the newest stable archive for the host
(platform-tools for the machine it runs on; system images are host-independent; the renderer is
Apple silicon's on macOS and the host's own elsewhere, so Linux x86_64 gets the `.so` one; Google
publishes none for arm64 Linux), downloads it with the system's curl (`/usr/bin/curl` on macOS,
System32's `curl.exe` on Windows; resumable, into `$ANDROID_HOME/.downloads`), checks size and
sha1, unpacks it in-process (the `zip` crate, one code path on every host, so no `unzip` is
needed; each member's CRC-32 is checked and a member or link that would leave the directory is
refused, #3671) into a staged directory
(`.downloads/staged/<package-path>/<revision>/`, with a `staged.json` naming the package,
revision, sha1, URL, time and size; built in a hidden directory beside it and renamed into
place whole) and then applies it: a rename into the standard SDK layout.
A complete install it replaces is kept as the package's one rollback copy
(`simee/previous/<package-path>/<revision>-<unique>/`, its `previous.json` written before the
copy moves in), until the next apply of that package or 7 days, and every apply and rollback is
a line in `simee/tooling/history.jsonl` (revisions as the manifest writes them: `36`, not
`36.0.0`). Staging, applying and rolling back a package hold its lock
(`simee/locks/<package>.lock`), so two installs of one package take turns. What an interrupted
run leaves (scratch under `.downloads/scratch/`, half-built stages, rollback entries with no
package) is removed by the next run on that package or by pruning, except a scratch directory
marked `KEPT` after an undo failed, which holds what to move back by hand.
Installed packages are skipped, manifests are cached for a day, and the archive is deleted once
unpacked. Disk images (`*.img`) don't go through a plain unpack: each streams out of the archive
into a file where only non-zero 4 KiB blocks are written, so zero runs stay holes.
Most of a system image is zeros: TV 34's 8.6 GB `system.img` takes 1.4 GB and reads back
byte-identical. Unpacking TV 34 took 64 s instead of 4 min 48 s (unzip writing 8.6 GB, then a pass
reading it back to punch holes) on a Linux VM, against a 40 s floor for inflating it at all. The SDK is `$ANDROID_HOME` (stock's preference), then `$ANDROID_SDK_ROOT`, else Android Studio's default
(`~/Library/Android/sdk` on macOS, `~/Android/Sdk` on Linux). `SDK_TEST_BASE_URL` (the variable sdkmanager honors) points provisioning at another repository,
a mirror or a `file://` copy. `SIMEE_SDK_CACHE` names a directory of archives keyed by sha1 shared by several hosts (docs/farm-android.md "One download cache"). An API level a tag publishes only
at extension levels (Automotive's API 34 and 35) resolves to the newest of them. Provisioning
works on Linux too: on x86_64 `-provision` installs Google's renderer and simee's over it (both x86 boards render with
that; 267 MB on disk from a 350 MB archive, 37.3.10), and on arm64, which Google has none for, the
fork's with its lavapipe. Hosts that render no guests skip it; `-provision-renderer` installs it
anyway.

**The renderer** comes out of the SDK's `emulator` package, fetched on demand: the archive
(420.6 MB for 37.3.10) is verified like any other, but only `emulator/lib64/**` minus
`lib64/qt/**` (the stock window's Qt libraries) is unpacked, plus `LICENSE` and `NOTICE.txt`:
498 MB on disk instead of the package's 1.32 GB. That keeps everything the renderer loads: the
backend and its `@rpath` libraries, the shader translator it opens by name, `gles_angle`, and
the Vulkan loader, ICDs (MoltenVK, lavapipe with its LLVM, SwiftShader) and validation layers.
It goes to `$ANDROID_HOME/simee/renderer/<revision>/` (with a `renderer.properties` marker
recording revision and sha1, and a `current` symlink to the newest), never `emulator/`, so
sdkmanager's own package tracking is never confused. `-provision` installs it unless the SDK
already has a renderer; `-provision-renderer` updates to the newest stable revision. Older revisions
are not removed at install (a running emu may still load a library from the one it started
with): the one `current` named before is recorded in `simee/renderer/previous.json` as the
rollback copy, and pruning (`Sdk::prune`) removes the others, and that one after 7 days.

At boot emu takes Google's from the SDK's own `emulator/lib64` when present, unless simee's copy is
newer, else from the revision `current` names (the newest complete one if `current` names none). On
Linux and Apple silicon simee's own renderer, laid over it, loads instead ([below](#the-forks-renderer-release-3098)).
emu points gfxstream's launcher directory at its parent (where it
finds `lib64/vulkan` and `lib64/gles_*`). `emu-gfxstream` preloads the backend's dependencies
leaves-first from that directory (`@rpath` load commands on macOS, `DT_NEEDED` on Linux, whose
backend has no `RUNPATH`), so they resolve without any rpath. On macOS libraries gfxstream
`dlopen`s by bare name resolve through the binary's rpaths (`@executable_path/lib64`, which emu
links to the chosen `lib64`, then the build machine's `emulator/lib64` and
`simee/renderer/current/lib64`); on Linux they're preloaded too, since glibc matches a bare name
against what is already loaded: the shader translator, and ANGLE's `libEGL.so`/`libGLESv2.so`
from `gles_angle`, which the backend opens during init even without a GL backend (it crashes when
it finds no EGL). The Linux backend's symbol table is stripped, so the direct Vulkan readback
macOS uses isn't there; without a GL backend the exported `FrameBuffer::readColorBuffer` reads
the Vulkan image instead (byte-exact, 1.3 ms for 720×1280 on lavapipe; with GL it returned
wrong pixels and took 7 ms), so Linux runs the Vulkan-only renderer too. To check an install
without a VM: `cargo run -p simee-emu-gfxstream --example renderer_caps -- [-vulkan-only] <lib64>
[moltenvk|lavapipe|swiftshader]` prints capsets 3, 8, 9 and checks a 720×1280 readback.

### The fork's renderer release (#3098)

simee releases `libgfxstream_backend` from its own fork, [auto-mobile-oss/gfxstream](https://github.com/auto-mobile-oss/gfxstream)
(first tag `simee-2026.12.12`: upstream's pin, unpatched; macOS arm64, Linux x86_64 and arm64;
since `simee-2026.12.14` also macOS x86_64, Windows x86_64 and Windows arm64, #4248).
`crates/emu-sdk/renderer-pin.txt` pins the tag and, per host, the archive's size and SHA-256
(the values are the release's `SHA256SUMS`, checked against `sha256sum` of the downloaded
assets); `emu_sdk::fork` installs it with the verified download (a differing archive is deleted,
never unpacked) as an overlay: a copy of Google's `lib64` (hard links where the volume allows)
with only `libgfxstream_backend` replaced, in `$ANDROID_HOME/simee/renderer-fork/<tag>/` with a
`fork.properties` marker naming the tag, asset and base. ANGLE, SwiftShader, the Vulkan loader
and the ICDs keep coming from Google. It lives beside `simee/renderer/`, never in it: that
directory's names are SDK revisions, and a fork tag would be ignored or win by number. The
newest two tags are kept; `Sdk::prune` removes older ones.

Which loads: `SIMEE_RENDERER_SOURCE=prebuilt|fork`, else the fork's on Linux (its lavapipe is
much faster than SwiftShader, #4160), on Apple silicon Macs (since 2026-12-26, #2102) and on arm64 Windows, and Google's prebuilt
on x86_64 Windows and Intel Macs (where emu boots no guest). Google
ships none for arm64 Linux or arm64 Windows, so there the overlay holds the backend alone. A preferred source that isn't installed
falls back to the other, and `Choice::skipped` says so, unless `SIMEE_RENDERER_SOURCE` names it: then a boot is refused with the reason, and `-dry-run` fails with it (`-no-renderer` waives both). An invalid value is ignored: the host's default is used, and `Choice::skipped` names the value. Only the pinned tag loads as the fork, so pinning back to an older installed tag rolls a bad release back; `prune` keeps the pinned tag. `SIMEE_RENDERER` still wins over both.
`SIMEE_GFXSTREAM_BASE_URL` points the download at a mirror (the pin still checks it).
The Windows archives carry `lib64/libgfxstream_backend.dll` (MinGW/clang, Itanium-mangled C++
exports without a leading underscore, `uint64_t` as `unsigned long long`), the name
`emu-gfxstream` opens on Windows; `emu_sdk::renderer::file_arch` reads the PE machine of x86_64
and arm64 DLLs. `emu-gfxstream`'s `FrameBuffer` lookups use the same names on Windows as on
macOS, read from the release's DLLs; they are untested on a Windows host (no Windows run yet).

**On a Mac (#2102).** `emu -provision API`, `emu -provision-renderer` and `simee tooling setup --platform android` install simee's
renderer (a 2 MB download) over Google's, also where the SDK already has the stock emulator. A boot never downloads: on a
Mac that has only Google's, or after an update of simee that pins a newer release, Google's runs and stderr says that
`emu -provision-renderer` installs simee's. The release has only `libgfxstream_backend`; MoltenVK, KosmicKrisp, lavapipe
and ANGLE stay Google's. To go back to Google's:

```bash
export SIMEE_RENDERER_SOURCE=prebuilt    # for every emu started from this shell; unset it for simee's again
```

The two haven't been compared for speed on a Mac yet ([pending](benchmarks-pending.md)).

**Google's in its place when it doesn't run (#2102).** Where the fork is the default and Google's renderer is
installed too, a boot checks the fork before it derives anything from it (`apps/emu/src/renderer_check.rs`). Today that is
Apple silicon. On x86_64 Linux
a boot keeps the fork, and ends with its error when it doesn't load: Google's renderer has never run on simee's own x86 board.

| What is wrong with the fork's library | What a boot does |
|---|---|
| Not installed, its file is missing, or it is built for another architecture | Google's loads (`emu_sdk::renderer::choose_pinned`) |
| The download fails its size or SHA-256 | nothing is installed; `emu -provision` warns and Google's loads. An installed library isn't hashed again |
| It doesn't load: damaged, blocked by macOS, a missing dependency or symbol | a child process (`emu -probe-load <lib64>`) finds out, and Google's loads when it passes the same check |
| It loads but doesn't start on a Mac's GPU, or crashes there | the MoltenVK probe finds out, and Google's loads when its own probe passes |
| It loads but doesn't start on lavapipe or SwiftShader (all of Linux; `-gpu lavapipe` on a Mac) | the boot fails with the renderer's error: no fallback |

One line on stderr names the renderer that runs and why, and for one that doesn't load, how to install it again. When both
renderers fail a check, the fork is kept: the host is at fault. It is also kept when its check gives no answer (the child
can't be started, or is still running at its deadline), and the next boot asks again; a child killed by a signal is a failure. The checks run in children because a renderer has no teardown, so a second one is never loaded into a
process that loaded a first. A pass is recorded per library and emu in `~/Library/Caches/simee`, so later boots
start no child; a library that breaks without changing size, time or inode after that ends the boot with its load error.
A renderer named by `-renderer`, `SIMEE_RENDERER` or `SIMEE_RENDERER_SOURCE` is never replaced. The CI boots on x86_64 Linux name the fork, and the benchmarks that boot through
`scripts/bench/lib.sh` or `scripts/android-bench.sh` fail when emu says it runs Google's in its place, so neither passes on the wrong one.

#### lavapipe in the overlay (#4158)

Google's lavapipe crashes or draws a black screen, and arm64 Linux has no software driver at all,
so the overlay also carries simee's own: Mesa 26.2.8's `libvulkan_lvp.so` (LLVM 22.1.8 linked
statically; exports only the three `vk_icd*` entry points; glibc 2.35 or newer; built with X11,
which gfxstream's native swapchain needs, but the host's `libX11`, `libxcb*` and `libxshmfence` are
loaded at the first X11 call, not linked), released from
simee's Mesa fork ([auto-mobile-oss/mesa](https://github.com/auto-mobile-oss/mesa)) as `lavapipe-26.2.8-15`. `crates/emu-sdk/lavapipe-pin.txt` pins it by
size and SHA-256 for `linux-x86_64` and `linux-arm64`; macOS has none (it has MoltenVK) and installs
the renderer alone. The install puts `lib64/vulkan/libvulkan_lvp.so` and `lvp_icd.json` over
Google's copies in `renderer-fork/<renderer tag>/` and the archive's `licenses/` beside `lib64`
(the Mesa and LLVM notices are in `THIRD_PARTY_NOTICES.md`); the SDK's `emulator` directory is
never written, and the overlay's files replace links, never write through them.
The two are released separately, so each is fetched only when no installed overlay holds that
archive's digest: a new lavapipe tag keeps the installed backend, a new renderer tag keeps the
installed lavapipe. A lavapipe-only update replaces the overlay of the same renderer tag in place;
retention still counts overlays (`KEEP`). The history records the renderer as
`simee;renderer-fork` and lavapipe as `simee;lavapipe`; `SIMEE_GFXSTREAM_BASE_URL` serves both.
The overlay (not a separate `VK_DRIVER_FILES` directory, which needs the driver choice of #4031)
is how lavapipe reaches x86_64 installs, so it loads whenever the fork does: by default on Linux. gfxstream reads `lib64/vulkan/lvp_icd.json` of the
`lib64` that loads when `ANDROID_EMU_VK_ICD=lavapipe`.
`emu -provision-renderer` installs the pinned tag after Google's renderer (its base), and redoes
it when Google's moves to a new revision under it; `-dry-run` prints its URL, size and SHA-256.
Plain `emu -provision` installs it only when the fork is the source in force. A failed fork
install is a warning while another renderer can load, and an error when none can or `SIMEE_RENDERER_SOURCE` names one. A boot that loads the
fork, or passed a source over (the fork is the default and isn't installed, so Google's runs),
says so on stderr and in its plan line. `tooling_inventory`'s `renderer_source` names
the source selected (`prebuilt`, `fork` or `override`), the preference, what was passed over and
the sources installed beside the pinned tag. The fork's `simee/exports.txt` is checked in as
`crates/emu-gfxstream/exports.txt` and a test keeps it equal to the `stream_renderer_*` names
`emu-gfxstream` looks up. Booting API 36 on the fork's build and comparing it with Google's is
#2102.

A guest process that dies between `vkAllocateMemory` with `VkMemoryDedicatedAllocateInfo` and
the `vkBind*Memory` (an app force-stopped mid-frame) kills emu on macOS with Google's renderer
37.3.10 and with the fork's `simee-2026.12.12` (#3878). The renderer's process cleanup destroys
the dead process's buffers and images before its memory. MoltenVK records a dedicated resource in
its memory at allocation, and an unbound resource never takes itself out when destroyed, so
`vkFreeMemory` then calls through the freed object (SIGSEGV in `MVKDeviceMemory::~MVKDeviceMemory`,
under `FrameBuffer::Impl::cleanupGuestProcess`). MoltenVK 1.4.1 and newer write through it
instead of calling it, which still corrupts the heap. The fix frees the memory first, in
`destroyDeviceObjects`: auto-mobile-oss/gfxstream PR #2, in simee's releases since `simee-2026.12.13`.
It covers teardown only: a guest app that destroys an unbound dedicated resource and then frees
its memory still hits the same use-after-free. `scripts/gfxstream/dedicated-exit.sh <serial> <emu pid>` triggers
it on demand. Google's and `simee-2026.12.12` die on its first round; the patched fork survived 50 rounds.

AVD defaults favor cheap, fast boots: 720×1280 screen, 2 GB RAM, 4 vCPU, 4 GB data.
Benchmarks of the stock emulator found that smaller screens boot markedly faster and that RAM
above 2 GB slows cold boots down.

## Software mode (Linux without KVM)

Cloud and CI workers often have no `/dev/kvm` and no GPU, so every guest instruction has to be translated in
software and every frame drawn on the CPU ([#55](https://github.com/auto-mobile-oss/simee/issues/55)). On an x86_64
Linux host without a usable KVM, `emu -avd NAME` boots an AVD made from an x86_64 image this way. simee's own x86-64
CPU, a translator in emu's process ([design/x86-translator.md](design/x86-translator.md), #4827), runs the guest on the
same x86 board as on KVM, and there is no QEMU. The console port, adb, `display.sock` (screenshots and input) and `emu
kill` work as on a Mac.

v0.6.0 was the first release to work this way (#4841), and the last one that could run the guest in QEMU
([In QEMU, until v0.6.0](#in-qemu-until-v060)). The software-mode numbers in
[benchmarks.md](benchmarks.md#android-software-mode-linux-without-kvm) were all measured in QEMU. Those of simee's own CPU
against it are from [shared hosted machines](benchmarks.md#linux-without-kvm-simees-own-x86-64-cpu-and-patched-qemu-4841): boots, app starts,
file transfers and most else are faster, and memory and idle CPU lower; starting programs from `adb shell`, random loads in a large area of
memory and some interpreters are slower. A quiet host's are [owed](benchmarks-pending.md).

```bash
emu -provision 36 -tag default -abi x86_64 -create-avd phone
emu -accel-check            # what would run the guest, and why not KVM
emu -avd phone              # KVM where it is usable, else simee's own CPU
emu -avd phone -accel off   # simee's own CPU even where KVM is usable (-accel on: KVM or fail)
```

### What runs the guest

| `EMU_X86_BOARD` | `-accel` | KVM usable | What runs |
| --- | --- | --- | --- |
| unset | `auto` (the default), `on` | yes | simee's own board on KVM |
| unset | `auto` | no | simee's own board on simee's own CPU |
| unset | `off` | either | simee's own board on simee's own CPU |
| unset | `on` | no | nothing: an error |
| `native` | `auto`, `on` | yes | simee's own board on KVM |
| `native` | `auto`, `on` | no | nothing: an error, as `native` means simee's own board on KVM |
| `native` | `off` | either | nothing: an error |
| `qemu` | any | either | nothing: an error, as QEMU is gone (also with anything in `EMU_QEMU`) |

- **The log says which.** A start's first lines have `guest CPU on KVM` or `guest CPU is simee's own x86-64 CPU`. When KVM was left out, the next line says why.
- **KVM is probed first**: `/dev/kvm` opens with what a guest needs (`emu_kvm::open`, whose error says how to fix a
  missing or denied device), and it creates a VM (which fails with EBUSY on kernels before 6.12 while VirtualBox or
  VMware holds VT-x). KVM is much faster than a translator, so fix it where you can.
- **`EMU_X86_CPU`** names the CPU of simee's own board. `soft` is simee's own even where KVM is usable.
  `interpreter` is the same without translated code, for finding the translator's mistakes. No Android boot was tried on it. It is much slower: a test
  kernel took about 47 s to its first program's line, against 1.0 s with translated code
  ([run](https://github.com/auto-mobile-oss/simee/actions/runs/52342235497), a hosted runner). `-accel on`
  contradicts either, and ends the start. `kvm` is KVM or an error, like `-accel on`.
- **`EMU_X86_CODE_CACHE_MB`** is how many MiB of translated code simee's own CPU keeps, from 64 to 1024 (512 without it). It is taken as it
  fills. Against 256, apps open sooner with 512, three in turn in 0.82 and 0.85 of the time, and `emu` takes some 440 MiB more
  ([run](https://github.com/auto-mobile-oss/simee/actions/runs/52695589319), two hosted runners): set 256 where several
  devices share a host. `emu -code-cache-mb N` sets it for one start and wins; `simee boot --lower-memory yes` is 256. A value out of range ends the start. On KVM nothing reads it.
- **The Java heap starts larger on simee's own CPU** ([#4837](https://github.com/auto-mobile-oss/simee/issues/4837)): see
  [A larger Java heap](#a-larger-java-heap-on-simees-own-cpu). `EMU_GUEST_HEAP=stock` keeps the image's values.
- **A host that can run neither** gets an error with both reasons, before anything starts. simee's own CPU needs a host CPU with
  SSE3, SSSE3, SSE4.1, SSE4.2, POPCNT and CMPXCHG16B, and a system that lets a process run code from a memory file.
  [install.md](install.md#hosts-that-cant-run-android) has the fix for each.

### A larger Java heap on simee's own CPU

On simee's own CPU emu changes three of the image's Java heap properties, in memory:

| Property | Images' value (API 36 `default`) | On simee's own CPU |
| --- | --- | --- |
| `dalvik.vm.heapstartsize` | `8m` | `32m` |
| `dalvik.vm.heapminfree` | `512k` | `8m` |
| `dalvik.vm.heapmaxfree` | `8m` | `32m` |

- **The garbage collector runs on another schedule than on a stock image.** ART collects less often while an app's heap is small, and an
  app's heap may hold more memory that it doesn't use. A test of allocation, GC timing or memory use sees that. `EMU_GUEST_HEAP=stock`
  boots with the image's values.
- **Only this CPU.** A guest on KVM, Hypervisor.framework, the Windows Hypervisor Platform or in a container, and `-unmodified-image`,
  keep the image's values.
- **What was measured: synthetic Java loads, not apps.** Four loads (maps, sorting, arithmetic, garbage) on the API 36 `default`
  image took 0.72 and 0.64 of the time with the image's values, as the geometric mean on two hosted runners
  ([run](https://github.com/auto-mobile-oss/simee/actions/runs/52770843714), [run](https://github.com/auto-mobile-oss/simee/actions/runs/52809544719)).
  Scroll frame times of two apps, cold starts and `emu`'s memory showed no change outside the runs' noise. Those runs set the properties
  with `setprop` after the boot and restarted the framework; emu sets them as the guest boots.
- **How.** The values go into the ramdisk's `build.prop`, which init loads first, and the image's own lines in `vendor`'s `build.prop` are
  made comments over the system disk's copy in memory. The image files aren't written. The start says which values it used
  (`emu: Java heap: ...`), and `-dry-run` shows them.
- **Android 12 and later.** init of API 30 and older doesn't read the ramdisk's properties: those keep their own values, and emu says so.
  If a property file can't be changed, all three stay as the image has them.

### Limits of simee's own CPU

**Races in Android's own code show more often than on KVM** ([#5377](https://github.com/auto-mobile-oss/simee/issues/5377)). In 345 rounds of
continuous use on this CPU, the API 36 Play Store image had three crashes, and none in 401 rounds on KVM beside it. The other images tried this
way on this CPU, API 36 `default` and Google TV, had none either. The fault that each of the three points to has since been seen on KVM:

| Crash | Fault in the guest | On KVM |
| --- | --- | --- |
| WebView | the graphics driver sometimes refuses to give an image its memory (`vkBindImageMemory`) while another thread makes images | [refuses too](https://github.com/auto-mobile-oss/simee/actions/runs/51986219276); a call refused on purpose gives [the same crash](https://github.com/auto-mobile-oss/simee/actions/runs/51961094469) |
| the Google app, in the garbage collector of Android's runtime (ART) | the collector meets a proxy class that is half made | [4 of 20 rounds](https://github.com/auto-mobile-oss/simee/actions/runs/51986241253) of a test app |
| Google Maps | two threads that start Vulkan at once can be told a list with extensions missing | [6.7% of processes](https://github.com/auto-mobile-oss/simee/actions/runs/51989359154) of a test that does that, 5.3% on this CPU; emu changes the driver on API 35 and 36 ([#6310](https://github.com/auto-mobile-oss/simee/issues/6310)) |

That those faults are what happened in the three crashes themselves can't be shown any more. The collector's race comes more often here because the
guest is slower: KVM made [about as slow](https://github.com/auto-mobile-oss/simee/actions/runs/52090432832) has it about as often. The graphics driver's refusals depend on how the
driver waits for the renderer ([#6134](https://github.com/auto-mobile-oss/simee/issues/6134)). It spins, as shipped, on this CPU and on KVM,
unless a boot on KVM asks for sleeps ("The graphics driver's waits, for less CPU", #5470). A driver that spins on KVM rarely has its two threads meet: they take turns at the renderer. On
[six hosted machines](https://github.com/auto-mobile-oss/simee/actions/runs/52814119354), with a test that binds images on one thread and makes them on another:

| Against KVM with the driver spinning, on the same machine | Refused binds per try |
| --- | --- |
| this CPU (driver spinning) | 4.5 to 28 times as many |
| KVM with the driver sleeping (`EMU_GUEST_WAITS=sleep`) | 7.4 to 24 times as many |

So this CPU refuses about as often as KVM does with the sleeps: 0.46 to 1.27 times as often here, and 0.49 to 0.96 times on
[six more machines](https://github.com/auto-mobile-oss/simee/actions/runs/52802031884). The same runs noted inside the driver when one thread looked an
object up and when the other changed the table: over 99% of the refusals fell where the two met, and a meeting refused about as often on this CPU as on spinning KVM
(0.66 to 1.83 times). No fault of this CPU showed.
If an app crashes here and not elsewhere, run it on a host with KVM, and open an issue with what you saw.

**API 35 with 16 KB pages (`google_apis_ps16k`) crashes now and then, on KVM too.** Of 18 first boots on GitHub's hosted runners,
5 had a crash in Android's own code on this CPU and 7 on KVM; `system_server` was among them in 1 and in 3, and Android restarted
it. So it isn't particular to this CPU. It needs the image's emulation of 16 KB pages: on KVM, 13 of 36 first boots had such a crash as
shipped, and none of 36 without `page_shift=14` on the kernel's command line
([run](https://github.com/auto-mobile-oss/simee/actions/runs/51986423447)). What in it goes wrong isn't known yet (the same issue).

**On a slow host, Automotive images before API 36 can lose their apps** ([#5402](https://github.com/auto-mobile-oss/simee/issues/5402)). The API 34 and API 35
images boot and draw. But their audio service and car service have time limits that a slow host can miss, and then the
launcher, System UI and other apps can go down with the service. It is the speed, not a wrong result: KVM had none of it in 18 boots, but 4 failures in
8 boots of API 35 with each vCPU held to 12% of a CPU. On this CPU it was 4 of 8 boots of API 35 and none of 10 of
API 34 on 2026-12-26 ([run](https://github.com/auto-mobile-oss/simee/actions/runs/51985515261)). On 2026-12-29, with a faster version of this CPU, it was
[none of 24 boots](https://github.com/auto-mobile-oss/simee/actions/runs/52605798879) of API 35. That run had no EPYC 7763, the host on which 3 of the 4 failures came, so expect them on a host that slow.
In 10 of the 12 first boots the car service crashed once, early, and started again by itself; no app went with it. The limits can't be
changed: they are constants in Android 14 and 15, and the multiplier below doesn't reach them. API 36.1 had none of this in two boots.

### Images tried on simee's own CPU

On GitHub's hosted runners, 2026-12-26, with 4 vCPUs, 2 or 4 GB of RAM, no usable `/dev/kvm` and no QEMU. Each image booted at least
twice in a row on one AVD, and each boot reached `sys.boot_completed`. That is too few boots to show a rare crash.

| Image | Draws | Crashes |
| --- | --- | --- |
| API 35 `default`, `google_apis`, `google_apis_playstore` | yes | none |
| API 35 `google_apis_ps16k` | yes | now and then, on KVM too (above) |
| API 36 `default`, `google_apis`, `google_apis_playstore`, `google_apis_ps16k` | yes | none |
| API 36 `google_atd` | nothing, as on KVM: it is a test image | none |
| API 37.0 `default`, `android-desktop` | yes | none |
| API 37.2 `default`, `google_apis`, `google_apis_playstore`, `google_apis_ps16k` | yes | none |
| Android TV and Google TV, API 36 | yes | none |
| Wear OS, API 36 (`android-wear-signed`) | yes | the image's sensors service (`android.hardware.sensors-service.multihal`), 3 and 5 times a boot; 5 and 3 on KVM |
| Wear OS, API 37.2 (`android-wear-signed`) | yes | the image's UWB service (`android.hardware.uwb-service`), 67 and 39 times a boot; 31 and 29 on KVM. Fixed since: it got the wrong kind of port (#5676) |
| Automotive, API 36.1 | yes | none |
| Automotive, API 34 and 35 | yes | on a slow host (above) |
| Android XR headset, API 34 (`google-xr`) | yes | none in 4 boots. On KVM, System UI crashed twice in 1 of 2 boots and Android restarted each time; not explained yet |

The other x86_64 images of Google's lists from API 34 on, 2026-12-27, on the same kind of runners with 4 GB: 42 of these 45 booted, each
twice in a row on one AVD, and `emu` refused 3. First boots took 43 to 250 seconds (median 117), second boots 28 to 145 (median 48).

| Image | Draws | Crashes |
| --- | --- | --- |
| API 35 extension 15 `google_apis`, `google_apis_playstore` | yes | none |
| API 35 `google_apis_tablet`, `google_apis_playstore_tablet`; API 36 the same two | yes | `com.android.hotwordenrollment.okgoogle` in every boot: a class is missing from the image |
| API 35 `google_apis_playstore_ps16k` | yes | Google Play services in both boots, in Android's runtime and with a missing field; like `google_apis_ps16k` above |
| API 36 extension 19 `google_apis`, `google_apis_playstore`; API 36 `google_apis_playstore_ps16k` | yes | none |
| API 36.1 `google_apis`, `google_apis_playstore`, `google_apis_ps16k`, `google_apis_playstore_ps16k` | yes | none |
| API 37.0 `google_apis`, `google_apis_ps16k`, `google_apis_playstore_ps16k` | yes | none |
| API 37.0 `google_apis_playstore` | yes | the launcher in 1 of 2 boots ("synchronization barrier token has not been posted"): a race in Android's own code, on KVM too when System UI is slow to start ([#5377](https://github.com/auto-mobile-oss/simee/issues/5377)). It starts again by itself |
| API 37.1 `google_apis_ps16k`, `google_apis_playstore_ps16k` | yes (black at first, below) | none |
| API 37.1 `android-desktop` | yes | Google Play services in 1 of 2 boots: a time limit of its own ran out |
| API 37.2 `google_apis_playstore_ps16k` | yes | none |
| API 38.0 beta 2 `google_apis_ps16k`, `google_apis_playstore_ps16k`; canary 20261209 `google_apis_ps16k` | yes (black at first, below) | none |
| `aosp_atd`, API 35, 36, 37.0 and 37.2; `google_atd`, API 35, 37.0 and 37.2 | nothing: they are test images | none |
| Google TV, API 36 (`google-tv-ps16k`) | yes | `com.google.android.apps.mediashell` in every boot: its library is made for 4 KB pages |
| Wear OS, API 35 and 35 extension 15 (`android-wear`), API 36.1 and 37.0 (`android-wear-signed`) | yes | none, but on API 35 `screencap` aborts as it ends, after it wrote its picture |
| Automotive, API 36.1 (`android-automotive-playstore`, `android-automotive-ps16k`) | yes | none |
| Automotive, API 35 extension 15 (`android-automotive-playstore`) | yes, until the crash in 1 of 2 boots | the car service in both boots ("Not registered power policy ID"), and the audio service in one, as on a slow host (above) |
| Android XR headset, API 34 (`android-xr-v3-playstore`, `android-xr-preview-playstore`) | yes | Bluetooth in the first boot of each, when its start took longer than its limit, and Settings in 1 of 2 boots of each |
| Automotive, API 34 extension 9 (`android-automotive-playstore`); API 34 `android-desktop`; AI glasses, API 36 (`ai-glasses`) | refused then | they boot with KVM since #6013 ([more](#api-29-to-33-on-x86-64-linux)) |

In 1 of 2 boots of three images with 16 KB pages (API 37.1 `google_apis_ps16k`, API 38.0 beta 2 `google_apis_playstore_ps16k` and the
canary), a screenshot taken as soon as Android called Settings displayed, 10 to 22 seconds after it was started, was black. One taken later in the same boot was
not. The first boots of the two XR images had a black one too. None of these images was compared with KVM in this run.

Android starts the two Wear OS services again after each crash, and nothing else went down with them. Runs:
[most images](https://github.com/auto-mobile-oss/simee/actions/runs/51957724935), [the other phones](https://github.com/auto-mobile-oss/simee/actions/runs/51962252818),
[Wear OS, TV, XR and the API 37.2 Play Store image beside KVM](https://github.com/auto-mobile-oss/simee/actions/runs/51991870223),
[the second table](https://github.com/auto-mobile-oss/simee/actions/runs/52103262213), and of that
[`android-automotive-ps16k`](https://github.com/auto-mobile-oss/simee/actions/runs/52114149810) and
[`ai-glasses`](https://github.com/auto-mobile-oss/simee/actions/runs/52111338663).

**Slower than v0.6.0's QEMU with simee's patches**, on both hosts compared:

- code that another process has run before, in a program that starts: a library is at another address in each process, and its
  code is translated again for each. Code that nothing has run since the boot is faster here than in QEMU;
- loads from random places in a large area of memory;
- an interpreter whose operations are short and close together.

On one of the two only: starting programs from `adb shell` (`echo`, `getprop`, `pm`, `dumpsys`), SHA-256 in C, and four `md5sum` at once.

**Faster than it:** first and second boots, frames while scrolling and swiping, app starts, file transfers, installs and `dex2oat`, floating
point, copying and setting memory, page faults, system calls and `mprotect`. emu also takes less memory, and less CPU while the guest is
idle. Both lists are from 2026-12-26, 5 rounds behind the quiet gate: everything on [GitHub's hosted runners](https://github.com/auto-mobile-oss/simee/actions/runs/51993431363) (EPYC
7763 and 9V74), and all but boots, frames, app starts, idle CPU and memory on a cloud VM too (Xeon at 3.6 GHz). One runner for each part is too few for a row
in the benchmarks, so there are no numbers here yet ([what is owed](benchmarks-pending.md)).

**What doesn't work on it:**

- The console's `clock` changes and `profile start` answer `KO`, and with them `park` and `profile_vm`. They
  work on KVM.
- The guest's CPU has no AVX. Android's x86_64 ABI doesn't ask for it, but native code that uses it without
  looking crashes.
- It doesn't protect emu's memory from a guest that reads it through speculative execution. Use KVM for guests
  you don't trust.
- Only simee's renderer runs with it, as on KVM.
  The host libraries it needs are in [install.md](install.md#linux-android-in-software-mode).
- `-balloon` and stdin for `-shell` are missing on x86_64 Linux whatever runs the guest.

### Waits and timeouts

Client waits scale with it (#4389). The guest's CPU is emulated, so the same work takes several times
longer: simee's UI server gets 120 s to start (20 s with acceleration). Whether a guest is in software
mode is read from that guest (its `/proc/cpuinfo` names simee's own CPU, or the TCG CPU of the SDK emulator's QEMU), not from the host, so `-accel off`
on a KVM host counts and a client that can't open `/dev/kvm` doesn't turn a KVM guest into one. `observe`
and `watch` notice a server process that exited within seconds: one that printed nothing is launched again
(three launches), one that printed something fails at once with what it printed; only a process still
starting gets the whole budget. A server whose UiAutomation connect timed out (`connect: ... TimeoutException`, system_server still
busy right after a first boot, #4538) is launched again until the budget ends (these launches don't use up the three), and
the error says how many times and how long it tried; `busy`, another client holding the connection, and any other refusal
return at once. A `plan_run` `waitFor` step holds the start to the step's own `timeout`
and ends it on a cancel. `settle`'s default `cpu_pct` is 60
instead of 10 (an idle guest in QEMU read 44 % of a core). A `cpu_pct` you pass stands. A `settle` that times out
names the busiest process of its last window. The 60 and 120 s are first estimates from that report, not
yet measured on a guest; they go to `docs/benchmarks-pending.md` until they are.

Android's own timeouts are stretched too (#4490): on an emulated CPU, emu boots API 31 and later with
`ro.hw_timeout_multiplier=10`, so System UI's services, the phone app and others that start slowly during boot no longer
time out, which put an "isn't responding" dialog over the screen. Every framework timeout that follows the property stretches with
them: an app has 50 s instead of 5 to answer a touch. `EMU_TIMEOUT_MULTIPLIER` (1 to 100) sets the multiplier on any CPU, KVM and
Hypervisor.framework included, where the image's own holds otherwise; `EMU_TIMEOUT_MULTIPLIER=1` leaves the image's timeouts as they are.
A real hang takes as much longer to be reported.
simee's own arm64 CPU (`EMU_ARM_CPU=interpreter`) is far slower, and gets 50. It also boots without the boot animation
(`EMU_ARM_TRIMS=none` keeps it; [boot trims](design/arm64-translator.md#boot-trims)).

The number goes into the ramdisk's `build.prop`, which `init` reads before the partitions' own, so a partition that sets the property
too wins. The API 37.2 images do (#5297): `/vendor/build.prop` says 3 in every one of them, x86_64 and arm64; the images looked at of
API 31 to 37.0 don't. When emu stretches the timeouts, it makes such a line a comment (its first byte becomes `#`) in the system
disk's copy in memory, whichever partition and number it is. A line in another form, or a compressed file, stays, and stderr says so.
In QEMU on a GitHub runner the dialog had stopped every scroll of Settings before (9 of 9 boots, 2 to 6 ANRs each); with
this no boot logged one, first boots included, and Settings scrolled ([run](https://github.com/auto-mobile-oss/simee/actions/runs/51319001790)).

### Images, display and guest settings

x86_64 has no 16 KB pages, so Google's x86_64 `google_apis_ps16k` images run a 4 KB kernel that emulates them
(`page_shift=14` in the image's `kernel_cmdline.txt`). `mmap` there asks for whole 16 KB pages, and virtio-gpu
refuses (`EINVAL`) a mapping longer than the blob, which it rounds to 4 KB. The guest's Mesa sizes its blobs by the
`blobAlignment` of the renderer's capsets, the host's 4 KB page, and only since September 2025 also by its own page:
API 36's image never got a connection to the renderer (#4968). For such an image emu raises `blobAlignment` to 16 KB
(`emu_gfxstream::capset::GuestPages`). Through API 35 it also clears `deferredMapping`, because Android
15's Mesa maps a small allocation at the end of its blob, not where the GPU has it (#1133). arm64's 16 KB images have
real 16 KB pages and need none of this.

- **CI on GitHub's KVM.** GitHub's x86_64 hosted runners expose `/dev/kvm` as root:kvm 0660;
  `.github/actions/enable-kvm` opens it to the runner user. `linux-x86-boot.yml` boots simee's own board
  there, and once with `/dev/kvm` removed, on simee's own CPU. `bench-linux.yml` compares it with the stock emulator, a
  pinned release checked against its SHA-256 in an SDK of its own, on the same runner. (The published comparison,
  2026-11-27, ran emu's guest in QEMU:
  [benchmarks](benchmarks.md#android-software-mode-on-kvm-githubs-x86_64-runner).) GitHub's
  arm64 hosted runners have no `/dev/kvm` (probed in #56), so the arm64 KVM backend can't run
  natively there.
- **Host:** x86_64 Linux and simee's renderer (`emu -provision` or `emu -provision-renderer`); no GPU. AVDs from
  arm64 images are refused with the reason, on KVM too: an x86_64 host has only x86 boards. The smallest host
  tried had 4 cores and 3.8 GiB, with the guest in QEMU.
- **Images:** API 29 or newer. The GLES of API 35 and newer, and of most of API 34's, is ANGLE on the guest's Vulkan
  ([API 34 on x86-64 Linux](#api-34-on-x86-64-linux)). The others draw with the host's GL: simee's own renderer serves them
  through its ANGLE on lavapipe ([API 29 to 33 on x86-64 Linux](#api-29-to-33-on-x86-64-linux)). With Google's renderer
  `emu` refuses API 29 to 32 and says to run `emu -provision-renderer`. On ANGLE, video
  plays from API 36, and on API 35 images whose allocator emu knows how to fix
  (`sim_core::vendor_fix`): the fix is a few bytes laid over the vendor partition in memory (#4723). That covers `default` and `google_apis`. On any other API 35 image,
  `google_apis_playstore` included (its vendor partition isn't ext4), the renderer's YUV cache stays
  off and the image's decoder crashes, since with it on the whole display would restart. API 35's
  `default` image gets a second fix the same way (#4726): its Vulkan driver works out the deadline
  of a fence wait with no timeout wrongly, so a wait during which the guest's clock passed a whole
  second never ended, and a boot could stay on its animation. `google_apis` ships the corrected
  driver.
- **Idle cost.** Settled, a software-mode device took about 0.7 of a host core in QEMU (simee's own CPU has no quiet-host number yet). A quiet
  Perfetto trace of a clean guest (2026-11-27) puts about a third of that on vsync: the ranchu
  composer marks its present fences unreliable, so SurfaceFlinger keeps hardware vsync on and
  handles 60 composer callbacks a second while nothing draws (SurfaceFlinger and the composer: 2.4
  s of 8.2 s busy). Next come system_server (1.9 s) and the sensors HAL (0.9 s): system_server's
  rotation listener keeps the accelerometer at 15 Hz. An AutoMobile session adds its own sensor
  listeners and log readers on top.
  `hw.lcd.vsync=30` in the AVD's `config.ini` (emu honors it as stock does) settles 0.12 cores
  lower, with no frames lost at software mode's rate
  ([benchmarks](benchmarks.md#software-mode-through-emu--avd)).
  Under the hypervisor, vsync is not worth adapting: an idle API 36 device takes about 0.05 of a
  host core, SurfaceFlinger and the composer about 0.01 of it, and the image's composer offers one
  display mode, so SurfaceFlinger's idle timer has nothing to drop to. emu also can't set those
  properties at boot (qemu-props' `vendor.` prefix and SELinux). Measured 2026-11-29 on a loaded
  host, not publishable: [research/idle-vsync.md](research/idle-vsync.md).
- **The software-lite profile** (`emu -create-avd NAME -sysdir system-images/android-36/default/x86_64
  -profile software-lite`, also with `-provision … -create-avd`): a 540x960 screen at 240 dpi and
  `hw.lcd.vsync=30` together, for hosts where the guest and SwiftShader share a few cores. Measured
  against the default 720x1280 at 60 Hz on one 4-vCPU host, the guest in QEMU (2026-11-28, median of 3 warm boots
  each, [benchmarks](benchmarks.md#software-mode-a-smaller-screen-and-30-hz)):

  | | default | software-lite |
  | --- | --- | --- |
  | Idle host CPU | 0.59 cores | 0.53 (30 Hz alone: 0.49) |
  | Host CPU while swiping | 2.43 cores | 2.01 (the screen alone: 2.15) |
  | Launcher frames in 20 swipes, warm / cold | 185 / 121 | 185 / 118 (the same) |
  | p90 frame time | 300 ms | 200 ms |
  | Warm boot to `sys.boot_completed` | 169.8 s | 181.9 s (spreads overlap) |
  | Memory (PSS) | 2868 MB | 2828 MB (no real change) |

  The two halves do not add: 30 Hz is what lowers the idle cost and the smaller screen is what
  lowers the swiping cost and frame times, and the profile gets about a tenth less idle CPU and
  about 17% less swiping CPU, with no more frames and no faster boot or less memory. It is
  a created AVD stays 720x1280 at 60 Hz because apps see the smaller, slower display. **A
  headless boot on x86_64 Linux defaults to it** (#1655): with `-no-window`, `CI` set in the
  environment, or no `DISPLAY`/`WAYLAND_DISPLAY`, `emu -avd NAME` boots the guest at 540x960 and
  30 Hz for that boot only and prints which display it chose (`emu: display profile
  software-lite (...): the default for a headless boot on x86_64 Linux (-no-window); -profile full keeps the
  AVD's own display`). `-profile full` keeps the AVD's own display, `-profile software-lite`
  forces the profile on a phone's boot with a window (a TV, watch or other form factor keeps its
  screen and the banner says why), and an AVD that sets its own `hw.lcd.vsync` keeps
  its refresh rate, and one whose screen isn't the created 720x1280@320, or was given by `-create-avd -lcd` (recorded as `simee.lcd.chosen=yes`, even at 720x1280@320), keeps its screen. Only
  phone images are shrunk. x86_64 Linux reads `-profile` at boot, with KVM or without, and has the same
  headless default on both; a boot on Apple silicon or arm64 Linux gives the guest the AVD's own display, accepts `-profile full` and
  refuses `-profile software-lite` with what to do instead (#1681). The AVD's files are not touched, so an existing AVD boots at the
  smaller size over user data settled at its own (the guest re-lays out its density; boot a fresh
  AVD from `-create-avd -profile software-lite` for a settled golden). It applies to phone images only (the other form factors have screens of their own and are refused),
  RAM and vCPUs stay as `-memory` and `-cores` say, and an explicit `-lcd` wins over its screen. An image's
  golden user data is keyed by screen size, so the first software-lite AVD of an image boots once
  to settle its own golden. At tag v0.6.0, `scripts/bench/software-profile.sh --qemu <qemu-system-x86_64> --arms "default lcd540 vsync30 lite shipped"` reproduces the table (the software-lite column is its `shipped` arm).
- **KFENCE sampling off** (`kfence.sample_interval=0` on the x86 board's command line). These
  kernels build KFENCE with static keys, so every 500 ms its sampler flips a branch inside every
  slab allocation, live-patching kernel text through an `int3`. Under QEMU's multi-threaded TCG another
  vCPU can run the breakpoint after the patch finished: that was the `int3` panic in
  `__kmem_cache_alloc_node`, three CPUs at once. Turning it off cost nothing measurable
  ([benchmarks](benchmarks.md#software-mode-through-emu--avd)).
- **Interrupt time counts against the thread it interrupts** (`tsc=noirqtime` on the x86 board's
  command line, #5009). Linux holds real-time threads to 95% of a CPU, but a kernel that trusts its time stamp counter
  counts interrupt time apart, and a thread polling with sleeps shorter than arming its timer takes then stays under the
  limit while nothing else runs. Beside such a thread (1 µs sleeps, API 36, KVM inside a VM), an ordinary one got 0% of the CPU
  in 5 s on simee's own board, and 3.9% with this option, on the QEMU board emu had then or 2.4% on the stock emulator, whose guests use
  kvm-clock. Without it, 1 of 48 first boots of the XR image stalled.
- **Guest: the x86_64 images on x86_64 hosts**, with stock's x86 board (virtio-pci: `system.img`
  at `00:03.0`, so `androidboot.boot_devices=pci0000:00/0000:00:03.0`, and the fstab's metadata at
  `00:06.0`). In QEMU they run guest code 1.8 to 2.0 times as fast as arm64 images, which take 13% longer to
  reach zygote. arm64 images under QEMU's `virt` board work too: its memory map and virtio-mmio
  slot order are stock's arm64 board's. There the debug console is `hvc0`, and `goldfish-logcat`
  expects `hvc1`.
- **Rendering, as first built: gfxstream on SwiftShader** (simee's lavapipe is the default now, "Rendering modes"), both from the SDK's Linux `emulator` package
  (`lib64` carries `libgfxstream_backend.so`, its lavapipe and SwiftShader; 238 MB without the Qt
  UI). gfxstream picks the driver itself (`ANDROID_EMU_VK_ICD`; it refuses the host's own
  lavapipe). The SDK's lavapipe (Mesa 26.2-devel, LLVM 21) crashes in a render thread minutes
  into a boot (a SIGSEGV inside `libvulkan_lvp.so` under `RenderThread::main`, every lavapipe
  boot); SwiftShader ran without one and booted faster.

### In QEMU, until v0.6.0

Through v0.5.1 `emu` ran x86_64 guests in QEMU, on KVM or in QEMU's own translator (TCG), and served it emu's devices. v0.6.0 did so with
`EMU_X86_BOARD=qemu`, and on hosts that can't run simee's own CPU. No later release has it (#5252): the start ends with an error when
`EMU_X86_BOARD=qemu` is set, or anything in `EMU_QEMU`, so unset both. `emu -provision` downloads no QEMU, and one it fetched before, in
`<sdk>/simee/qemu/`, can be deleted.

To compare with QEMU, or on a host that can run neither KVM nor simee's own CPU, use v0.6.0:

```bash
cargo install --locked --git https://github.com/auto-mobile-oss/simee --tag v0.6.0 simee simee-emu
EMU_X86_BOARD=qemu emu -provision 36 -tag default -abi x86_64 -create-avd phone   # fetches a QEMU too
EMU_X86_BOARD=qemu emu -avd phone
```

How it worked is in [that release's docs/android.md](https://github.com/auto-mobile-oss/simee/blob/v0.6.0/docs/android.md#in-qemu),
and what simee's patches to QEMU did for Android in [research/tcg-performance.md](research/tcg-performance.md). The
benchmark scripts take another `emu` with `--emu` or `BENCH_EMU`, v0.6.0's too, and pass `EMU_X86_BOARD` and `EMU_QEMU` on to it.

## Container backend (Linux with binder and no KVM)

Experimental ([#210](https://github.com/auto-mobile-oss/simee/issues/210)): Android 15's own programs in a
container on the host's kernel, as Redroid does, with no virtual machine. It is for hosts that have binder and no
usable KVM, and runs as an unprivileged user.

```sh
emu -backend container -accel-check                  # what this host lacks for it, each with its fix
emu -create-avd phone -backend container             # an AVD for it; needs no system image
emu -avd phone -backend container -container-pull    # the first time: downloads the image (about 730 MB)
emu -avd phone -backend container
```

The AVD is one of API 35 for the host's architecture, and its system image needn't be installed. The container runs simee's pinned image, an AOSP build of Android 15
without Google Play services, and not the AVD's system image; the AVD gives the name, the screen and a place for the
device's files (`<avd>/simee/container`, removed by `-wipe-data`). The device is `emulator-<console port>` to adb, which
needs the host's key, is among the running instances, and has a console that answers `avd name|id|status`, `event`
(keys, text and the wheel), `geo` (a test provider of Android's location service, so an app that looks sees that the
fix is a mock), `ping`, `help` and `kill`. Every other console command says it isn't available, as a container has no battery or camera
of its own. `sensor` and `rotate` set the sensors a virtual machine has, `gsm` and `sms` its modem, `finger` its fingerprint reader, `audio` its sound. `-memory` and `-cores` limit what the container takes of the host (its control group's `memory.max` and
`cpu.max`); without them it has no limit, whatever the AVD says, and Android sees the host's memory and processors either way.
`-dry-run` prints what a boot would run, what it would download first and what the host lacks.
AutoMobile's harness drives it on both architectures (`.github/workflows/container-launch.yml`, weekly): what fails there is
the missing hardware, listed in `scripts/ci/x86-harness-expected.tsv`.
**Not yet:** metered network limits (Data Saver), VPN lockdown and data usage by traffic tag, and choosing it without being asked.

**The screen** is on `display.sock`, as a virtual machine's is, for simee's window, `simee` and any other client. A
program of simee's in the container (`crates/emu-container/native/SimeeScreen.java`) mirrors the main display and copies
each frame into a file it shares with emu, so nothing is encoded; it runs its mirror only while a client takes frames. It
also injects the clients' touches (several fingers too), keys and wheel. It starts when Android has booted, so the
boot itself isn't shown.

**Sensors.** The image has none, so the container adds a sensors HAL of simee's: `crates/emu-container/native/SimeeSensors.java`,
which Android's init starts before the framework and which serves `android.hardware.sensors@1.0`, the version that needs no
shared-memory queue and so no native code. Its sensors and their values are those of a virtual machine (a watch's heart rate and
wrist gesture and the color sensor aside), from the same service in emu, over a Unix socket (`apps/emu/src/container_sensors.rs`).
A value crosses when it changes; the HAL repeats a continuous sensor's at the rate its listeners ask for.

**Calls and messages.** The image's radio has no modem, so the container adds a radio HAL of simee's
(`crates/emu-container/native/SimeeRadio.java`, version 3 of the AIDL interfaces), which speaks AT commands over a Unix socket with
the modem emu gives a virtual machine. Android registers for voice, and calls and text messages go both ways. It has no mobile
data: the network is the container's Ethernet, which `gsm data off` cuts all the same. The same program keeps Android's `apexd` running:
a second one couldn't tell which modules are mounted, as a container has no loop devices, and the framework couldn't start again after a crash.

**Fingerprints.** The image has no reader, so the container adds a fingerprint HAL of simee's
(`SimeeFingerprint.java` in `crates/emu-container/native/`, version 3 of the AIDL interface), which hears from emu, over a Unix socket, of
the fingers the console's `finger touch <id>` puts on it. `simee biometric <device> enroll --pin <PIN>` enrolls one in Settings, and the lock
screen and apps take it. Wrong fingers lock the reader for a while, as on the emulator. As the emulator's, its tokens aren't signed;
whether an app's Keystore key that needs a fingerprint accepts one wasn't tried.

**Sound.** The image has no sound card, so a program of simee's in the container (`crates/emu-container/native/SimeeAudio.java`,
run by Android's init as the shell user once Android has booted) records Android's own mix while something listens, and an audio
policy of its own gives apps that record what emu sends. (Android has that policy's microphone only while a track plays into
it, so one plays for as long as something is injected; otherwise apps hear the image's silent microphone.) In emu both ends are a virtual machine's
(`apps/emu/src/container_audio.rs`), so gRPC's `streamAudio` and `injectAudio` (`-grpc`) and the console's `audio` work as they do
there. Three differences: a capture is at full volume whatever the device's, it holds the silence between sounds too, and nothing plays on the host. When a call starts or ends, Android
switches its audio mode, and what is injected can have a gap of a few hundred milliseconds.

**Graphics** are drawn on the CPU by a Vulkan driver inside the guest: the image's SwiftShader, or with `-gpu lavapipe`
simee's own build of Mesa's lavapipe for Android, which `-container-pull` downloads (about 21 MB, pinned by
`crates/emu-sdk/guest-lavapipe-pin.txt`) into `<sdk>/simee/guest-lavapipe`. SwiftShader is the default: with
lavapipe, Android's compositor took about 300 MB instead of 100 MB in CI. The host's GPU isn't used yet.

The research, environment matrix and the cited Redroid numbers are in
[research/container-backend.md](research/container-backend.md). How it works:

- **Selection.** Owner decision 2026-11-27: with no `-backend`, KVM first; the container only on
  a host without usable KVM that has what it needs; then software mode, which that crate calls `tcg`. `-backend
  kvm|container|tcg` forces one, and a forced backend that can't run is an error naming why, never a
  fallback. That is `select.rs`; `emu` has only `-backend container` so far. The container is considered only for a guest of the host's own architecture.
- **Host probe.** Required: Linux, binder (binderfs in `/proc/filesystems` that, test-mounted in a
  throwaway user namespace, holds `binder`, `hwbinder` and `vndbinder`: a plain `modprobe
  binder_linux` gives an empty one), memfd, the unified cgroup hierarchy, user namespaces (also for
  root: the container's process runs unprivileged), and, for an unprivileged user, `newuidmap` and
  `newgidmap` with a 65,536-id range in `/etc/subuid` and `/etc/subgid`; overlayfs on Linux 5.11
  or newer (`userxattr`); and a way to give the container a network namespace of its own: `ip`,
  plus `/dev/net/tun`, or root for a veth pair. Reported but not blocking: cgroup memory/cpu/pids controllers.
  Each missing piece prints its fix.
- **Image.** One pinned image: `redroid/redroid:15.0.0_64only-250627`, by per-architecture
  manifest digest and layer digest (`image.rs`). It is downloaded only when asked (`skopeo copy` of
  the manifest by digest) and every blob is hashed against the pin before it is unpacked.
- **Launcher.** `unshare` into new user, mount, pid, uts, ipc, cgroup and network namespaces.
  Container root is never host root and never the launching user: an unprivileged user's container
  ids are their `/etc/subuid` range (`newuidmap`), so container root is its first subordinate id
  and the user's own uid is not in the map; run as host root, the container's process drops to a
  range of its own (root's `/etc/subuid` range, else 2,000,000,000 + 65,536) before it creates the
  namespace. Either way the state directory is handed to that range. The unprivileged process has
  an uid the map doesn't contain, so `unshare --keep-caps` keeps its capabilities across `exec`
  and the helper's `become-root` waits for the maps, clears the supplementary groups and becomes
  uid and gid 0, in a first `unshare` that makes every namespace but the pid one; a second
  `unshare --pid --fork` then runs the script. A subordinate range must have 65,536 ids and must
  not contain the user's own uid or gid (all of the user's `/etc/subuid` and `/etc/subgid` lines
  are read, and the first range that qualifies is used); when none does, the fix names a range
  after the highest one in the file. `chown` and `rm` on the container's files run in a short
  admin namespace where the user is root and container id `n` is id `n + 1` (no guest code runs
  there; the user's uid appears in that map only). The script mounts an overlay of the
  unpacked image over a per-device writable layer, a `/dev` tmpfs with the nodes Redroid's init
  expects, binderfs (checked for the three devices, linked at `/dev/*`), `/proc` with runc's masked
  and read-only paths (`kcore`, `/proc/sys`, `sysrq-trigger`...), and the host's `/sys` with every
  mount in it read-only. A helper then `pivot_root`s into the overlay and detaches the old root
  (no `chroot`: root inside one can walk out), and execs `/init` with Redroid's arguments
  (`androidboot.redroid_width|height|dpi|gpu_mode`, `androidboot.use_memfd=true`). The helper is
  `emu` itself under a hidden subcommand (`helper::main`) or the crate's `simee-container-helper`
  binary, and it also sets `PR_SET_PDEATHSIG` so a crashed `emu` takes the container down with it
  (start containers from a thread that outlives them: the kernel ties the signal to the thread).
  The kernel clears that signal on a credential change and on any `exec` that gains capabilities,
  so it is set again in `become-root` (checking the launcher is still the parent) and in `pivot`
  just before `/init` (checking that the launcher's control pipe, which stays open, isn't hung up);
  the launcher-death test runs the whole chain. Dropping a `Container` kills it. Removing a rootfs the container made runs `rm` in the admin
  namespace.
- **Network and adb (`net.rs`).** The pinned image's adbd listens on port 5555 on every address and
  the image ships with adb authentication off (`ro.adb.secure=0`, in
  `/system_ext/etc/build.prop`: "GSI always disables adb authentication"; `ro.secure=1`,
  `ro.debuggable=1`; read from the pinned layer, 2026-11-28), and Redroid's own docs say never to
  expose the port on a public network. So the container's namespace is its own and the host
  reaches adb through `127.0.0.1:<port>` only, with nothing in the host's namespace listening on a
  non-loopback address. `eth0` is a TAP device that `emu` holds the other end of, and the NAT of its
  virtual machines (`crates/emu-vmm/src/net`) carries its frames: the guest is 10.0.2.15, reaches the
  host's loopback at 10.0.2.2 and the host's resolver at 10.0.2.3, and the console's `network`,
  `gsm data`, `proxy` and `redir` and the flags `-netspeed`, `-netdelay`, `-dns-server`, `-http-proxy` and
  `-tcpdump` work as they do there. A helper (`tap.rs`) enters the container's user and network
  namespaces, makes the device, sends its descriptor back and stays to connect adb to the guest's
  adbd over the guest's own loopback, so a slow, lossy or offline network never takes adb with it.
  Without `/dev/net/tun`, or with `EMU_NET=pasta` (to compare), the network is another program's and
  those commands say they aren't available: `pasta` (attached to the container's namespaces by pid,
  `eth0` named as Redroid's init expects, one `-t 127.0.0.1/<port>:5555` rule and every other
  direction off: `-T none -U none -u none --no-map-gw`, because pasta's defaults forward every port the
  guest binds on every host address and splice the guest's loopback to the host's), then
  `slirp4netns` (`--disable-host-loopback`; the forward is added through its API socket), then,
  for root, a veth pair (a /30 per container from the first of 10.233.0.0/16, 10.234.0.0/16,
  10.235.0.0/16, 172.29.0.0/16 and 192.168.233.0/24 that the host has no route into, read from
  `/proc/net/route` and from every policy-routing table (`ip -4 route show table all`, and the
  ranges `ip -4 rule` selects on), so Tailscale's table 52 counts: not Tailscale's 100.64.0.0/10,
  behind which a tailnet peer could be hidden. Each /30 is held in a file under `/run/simee/veth`
  while its plan or container lives, claimed under a host-wide `flock`, so containers planned at
  once never share a subnet; a claim whose process is gone is taken over. A host whose `ip rule` consults a table with a default route before main (a Tailscale exit node's table 52, a full-tunnel VPN) is refused the pair, with the fix, because the pair's traffic would leave through that table. Refused with the list
  when every candidate is routed or held; a proxy thread on the loopback port). Root prefers pasta to the veth pair because it gives the guest an uplink without changing
  the host's routing or firewall. The veth pair has no uplink (the guest reaches the host's end of
  the pair and nothing further; services the host binds on all addresses are reachable from it
  there). Authentication: `AdbAuth::Keys` sets `ro.adb.secure=1` as an init argument and writes the
  host's `adbkey.pub` lines to `/data/misc/adb/adb_keys` before the container starts;
  `AdbAuth::Disabled` keeps the image's setting, which leaves the loopback port open to every
  local user. The caller chooses; there is no default.
- **What Android's init needs from a host it doesn't own (`launch.rs`).** Found by booting the pinned
  image rootless on hosted x86-64 and arm64 runners (#210). `/dev/kmsg` is a named pipe that ends in
  the boot log, because init and what it starts before `logd` write their errors only there.
  `kptr_restrict`, `mmap_rnd_bits` and `mmap_rnd_compat_bits` are files of the container's own, because
  init writes them, reads them back and reboots when they differ, and they belong to the whole host.
  `/proc/sys/net` is writable: it is the container's network namespace's, and Android's network stack
  sets `eth0` up through it. `ueventd` is asked for a 64 KB socket buffer in place of 16 MB, which only
  the host's root may have. pasta runs with `--no-netns-quit`: without it, Ubuntu 24.04's stops at
  once, refused the namespace's directory. Root's pasta runs as the container's own user (`--runas`),
  because the `nobody` it would become may not open the container's namespaces.
- **The calls Android's init makes that a container may not.** Mounting `/proc`, `/sys` and `bpf`, loop
  devices for the APEXes, loading BPF programs, and raising limits and priorities take host root. A
  supervisor process answers them through seccomp user notification (`crates/emu-supervisor`, Linux
  5.11): it is root of the container's user namespace and outside its pid namespace, and `become-root`
  starts it, for a user's container and for root's. An APEX's loop device mounts as the directory its
  image was unpacked to under `/simee/apex`: the helper's `unpack-apexes` reads each package's ext4
  itself while the image is unpacked, so nothing is mounted and no host root is needed. BPF maps and programs live in the supervisor and no program ever runs.
  Android's per-app firewall (app standby, battery saver, doze, background) and data usage work all the same: the supervisor
  reads the rules from Android's maps and has the kernel's nftables apply them in the container's own network namespace, and adds
  what nftables counted to the maps Android reads (`rules.rs`, `nft.rs`, `usage.rs`). nftables knows a packet's app only on the
  way out, so a connection's first packet out says whose the packets in are; before that, and after a minute of silence, they
  count as the system's. A host without nftables (`CONFIG_NF_TABLES_INET`) boots the container without both, and the log says so. Raised limits and socket
  buffers stop at the user's own, and a raised priority or real time is accepted and ignored. Android's video
  codecs take their buffers from a DMA-BUF heap, which only host root may open: with software graphics `/dev/dma_heap/system`
  is an empty file and the supervisor answers its requests with shared memory; an init rule of simee's
  (`simee-codecs.rc`) undoes the image's own that turns the codecs off without a real heap. So `screenrecord` and apps' encoders and
  decoders work. Every other call goes on to the kernel. The supervisor is no security boundary: it can do nothing that the
  container's root can't, and the user namespace is what holds.
- **Control group (`cgroup.rs`).** init starts no service without a control group that belongs to the
  container's root, so the container starts in a systemd scope of its own with `Delegate=yes`, handed to
  container root: the user's systemd for a user (a host without login sessions needs
  `loginctl enable-linger`), the host's for root. A host without systemd can't run the container.
- **Verified:** the plan, the script, the probe and the selection against fake hosts; and on a Linux
  VM without binder, as root and as an unprivileged user, a real user namespace with the id maps,
  the overlay, `/dev`, devpts, `/proc` and its masks, `/sys` read-only throughout, and the pivot:
  the container's mount table has the overlay as its only root, no host device, no path to the
  host's files, and uid 0 maps to a non-zero host id; setup stops at binderfs with its message
  there. Also that a helper's child dies when its parent is killed, and that a tree owned by
  subordinate ids is removed from inside the namespace. Unprivileged, container root maps to the
  first subordinate id (`0 165536 65536`, not the user's uid), the process is uid 0, gid 0 with no
  groups, and the unpack and removal go through the admin namespace. As root, with the veth pair
  (this VM has no `/dev/net/tun`): the guest's namespace differs from the host's, it has only `lo`
  and `eth0`, the host listens on the adb port on `127.0.0.1` and nowhere else, a connection from
  the host reaches a listener in the guest over the pair, and the listener is gone when the
  container stops. Killing the launcher takes the whole container tree with it, as root and as an
  unprivileged user (it failed before `pivot` set the signal again: `/init` outlived `unshare`).
- **Booted on hosted runners:** `container-launch.yml`'s `boot` jobs boot it as an unprivileged user on Ubuntu 24.04, x86-64 and
  arm64, from directories closed to other users, and check adb, the network, the home screen, Settings, the console
  and that nothing is left after `kill`. No boot time or memory is published: nothing was measured on a quiet host.
  slirp4netns was not run end to end. `SIMEE_E2E_CONTAINER=1 cargo nextest run -p simee-emu-container` runs the namespace tests
  against the host's kernel.

### Does a Hive VM qualify? A probe, 2026-12-10

Answers the owner's question on [#210](https://github.com/auto-mobile-oss/simee/issues/210) for
the VM that ran this session. **No: it has no binder and no KVM, so `select` picks TCG, and a
forced `-backend container` fails naming binder.** Same verdict as the 2026-11-27 reading in
[research/container-backend.md](research/container-backend.md), now from the probe code itself.

| | |
| --- | --- |
| VM shape | Firecracker microVM, 4 vCPUs (Intel Xeon @ 2.20 GHz), 8 GiB RAM, Ubuntu 22.04.5 LTS, `uname -r` 6.1.189, running as root |
| Command | `cargo run -p simee-emu-container --example probe` (KVM: `ls /dev/kvm` fails, no such file) |

```text
linux: ok: kernel 6.1.189
binder: missing: this kernel has no binder (not in /proc/filesystems) and can't load modules (fix: boot a kernel with CONFIG_ANDROID_BINDER_IPC=y, CONFIG_ANDROID_BINDERFS=y and CONFIG_ANDROID_BINDER_DEVICES="binder,hwbinder,vndbinder" (or CONFIG_MODULES=y and the redroid-modules package))
memfd: ok: memfd_create works
cgroups v2: ok: the unified hierarchy is mounted at /sys/fs/cgroup
cgroup limits: ok: memory, cpu and pids controllers are available
user namespaces: ok: available to unprivileged processes
subordinate ids: ok: running as root: the container's ids map to a range of their own, not to root's
networking: ok: a network namespace of its own through a veth pair; adb only on 127.0.0.1
overlayfs: ok: overlay is registered
dma-buf heaps: missing: no /dev/dma_heap/system and no /dev/ion (fix: sudo modprobe system_heap (CONFIG_DMABUF_HEAPS_SYSTEM); software rendering may still boot without it)
container: -backend container: binder: missing: this kernel has no binder (not in /proc/filesystems) and can't load modules (fix: ...)
```

| Need | Here |
| --- | --- |
| binderfs | missing (the one blocker; the kernel has no module loading either) |
| memfd, cgroups v2, user namespaces, overlayfs | ok |
| KVM | no `/dev/kvm` (the example reports KVM as unchecked; `emu` checks it for real) |

What would qualify it: an operator-built guest kernel with the binder options above; nothing a
worker can change from inside the VM. The verdict is pinned by `select_on_a_hive_vm_probe_falls_to_tcg_for_want_of_binder`
in `crates/emu-container/src/select.rs`.

## Bluetooth and netsimd

By default each emu device's `bluetooth` port is a built-in controller with no peers
([research/bluetooth.md](research/bluetooth.md)). With a netsim group the port is bridged to a
netsimd instead, and devices in one group discover, page and bond with each other through
rootcanal, as stock emulators on one host do (#435, #1454).

- **Opt in**: `emu -bt-netsim GROUP`, or `SIMEE_BT_NETSIM=GROUP`, or a `bt-netsim` link (the link's
  id is the group; emu reads `<avd>/simee/links.json` at boot). Glasses and their phone get one from
  `simee link <glasses> <phone>` (#1455). No group: the built-in controller, no netsimd.
- **One netsimd per group** and host user: instance `1000 + hash(group) % 9000`, its ini file
  `$TMPDIR/netsim_<N>.ini`. emu joins a running one or starts the SDK's `emulator/netsimd`
  (`SIMEE_NETSIMD` names another) in its own process group, with its log `<N>.log` in the user's
  own `~/.simee/run/netsim` (`$XDG_RUNTIME_DIR/simee/netsim` when set; `0700`, appended, never
  opened through a link). A stale ini file (its netsimd's PID gone) is ignored. Each member records
  the netsimd it joined (PID, instance, port, its address) in `<avd>/simee/netsim.json`. netsimd stops itself 15 s after its last device left
  (`--idle-shutdown-timeout`): an emu's connection closes when its process exits, however it exits,
  so nothing has to signal it. A different group is a different netsimd, so unlinked devices never
  see each other, and stock's shared netsimd (`netsim.ini`) is never joined.
- **Transport**: netsimd's TCP packet stream (`--tcp-port`), not stock's gRPC. Every frame is a
  big-endian `u32` length and its bytes; the first is a JSON `InitInfo` (the device, its Bluetooth
  chip and its address), each one after it an H4 packet (`sim_core::netsim`, `emu_vmm::bt::netsim`).
  The address is `BB:BB:BB` and three bytes hashed from the AVD's directory, stable across boots so
  bonds survive; netsimd takes it least significant byte first. `avd_path` is sent empty: netsimd
  writes the address into the file it names (stock's `<avd>/netsim.ini`), and simee never writes
  stock files in an AVD directory.
- **Failure**: a group whose netsimd can't be started or reached prints why and boots with the
  built-in controller. A link that drops (netsimd restarted) reconnects every 500 ms and sends the
  device again; the guest's stack restarts its controller as it does on stock.
- **A simulated BLE peripheral** (#2524): `ble_peripheral` (console `ble start|set|status|stop`) puts one
  in the guest's radio range as one more device in the group, with a name, an address and GATT services of the
  caller's (`emu_vmm::bt::ble`). Without a group there is no radio to put it in, and a start says so. The radio
  is netsimd's, so every device in the group sees the peripheral and it can't be shown to one of them alone;
  devices of other groups and stock emulators never see it. One runs per device, one central connects
  at a time, and it doesn't advertise meanwhile. It has no pairing or encryption. It ends with `stop` or with the
  emu process that runs it, not with the API session that started it, and it keeps the group's netsimd running
  while it is there. Checked with an app on a booted AVD (2026-12-30, API 36 `google_apis`, this branch's debug emu,
  `-bt-netsim`): a stamped prototype app (#4095) scanned it by service and name, connected, discovered, read, wrote,
  was notified of `ble set`, and was told of the lost link when the peripheral stopped. netsim reports an RSSI of 20.

### What stock does (evidence, 2026-12-01)

SDK emulator 37.2.13 with netsimd 1.0.23 on this Mac: the stock `qemu-system-aarch64` links netsim's
`packet_streamer_client` and calls gRPC `/netsim.packet.PacketStreamer/StreamPackets`, finding
netsimd through `$TMPDIR/netsim.ini` (`grpc.port`, `pid`, `hci.port`, `tcp.port`). The protos,
decoded from the descriptors embedded in that binary: `PacketRequest {initial_info: ChipInfo, hci_packet:
HCIPacket, packet}`, `ChipInfo {name, chip: Chip {kind, id, manufacturer, product_name, ..., address},
device_info}`. netsimd gives gRPC devices addresses from `BB:BB:BB:00:00:01` up. It also serves the
same devices over the TCP packet stream above (found by probing: a JSON line is "frame size too big",
a length-prefixed JSON missing a field names it), which is what emu uses: no gRPC client in emu.
netsimd's raw HCI port (`--hci-port`) also links devices, but it names them `00:00:00:00:00:0N` in
connect order (the first gets the empty address, and bonds break when the order changes), so emu
doesn't use it.

### Device check (#435, #1455)

2026-12-01, release emu, this Mac (M-series, heavily loaded by other lanes): `d435-phone`
(android-37.0 `google_apis`, tag `ai_glasses_compatible`, no Play Store) and `d435-glasses`
(android-36 `ai-glasses`), both `-bt-netsim d435-test`:

- Both stacks came up on rootcanal (`dumpsys bluetooth_manager`: ON); the glasses advertised (LE
  extended advertising) and showed "Pair phone to this pair of glasses".
- The phone's Settings → Pair new device listed **Glasses Emulator**.
- The phone's Glasses app (`com.google.android.glasses.companion`, on the image; no Google account,
  no Play) → Set up glasses → permissions → Begin pairing → Glasses Emulator → two association
  requests allowed: both devices list the bond (`Bonded devices: 1`, BR/EDR, 16-byte key) and the
  phone has both companion associations (`COMPANION_DEVICE_GLASSES` for the Glasses app,
  `COMPANION_DEVICE_NEARBY_DEVICE_STREAMING` for Glasses Core).
- Through the link API instead of the flag: `simee link d435-glasses d435-phone` (both shut down)
  made a `bt-netsim` link `lnk-27f6c726`; both then booted with no flag and joined its netsimd from
  `links.json`; `simee link-status` said `active` with `paired: false` and the Glasses app steps in
  `needs`; after the Glasses app flow (glasses wiped first, to forget a bond made under the old byte
  order) both list the bond, the phone's association names the glasses' address, and `link-status`
  says `paired: true`, `needs: null`. netsimd stayed up through the glasses' reboot.
- netsimd stopped itself 15 s after both emus exited.
- Once Glasses Core started streaming, the phone's surfaceflinger aborted in RenderEngine
  ("Failed to create a valid texture ... [24,24] ... format:5") and system_server restarted,
  about every 15 s (the bond and the associations survived). Worked around (#1476): RenderEngine
  now stays on Skia GL, and one run streamed 2.5 minutes without an abort. The cause is in that
  image's guest Vulkan driver, fixed in later images (confirmed 2026-12-06): see "Glasses Core's
  BGRA buffers abort SurfaceFlinger on Vulkan" under Performance notes.
- The glasses' display stayed black because their video decoder (`media.swcodec`) aborted on
  every frame: the ranchu mapper reads a decoded YUV buffer back only through the host's YUV
  cache ("Assertion failed: !rcEnc->hasYUVCache()"), and emu's renderer didn't offer it. Stock
  37.2.13 turns gfxstream's `YuvCache` on for images that list `YUVCache` (its `-verbose`:
  "gfxstreamFeature:YuvCache = 1" on `ai-glasses` 36), and emu now does the same
  (`sim_core::image_features::FROM_IMAGE`); `EMU_RENDERER_FEATURES=YuvCache:disabled` brings the
  abort back. Every system image installed here (API 29 to 37, canary, TV, Wear, Automotive, XR,
  glasses) lists `YUVCache = on`, so this turns the YUV cache on for all of them except google-xr (below), on the GLES pipe
  (API 29-30), legacy ASG (31-33) and virtio-gpu alike, matching stock; the boot smoke below
  covers it. google-xr images (tag `google-xr`) keep the cache off, the one departure from stock
  here: see the table's last row (`EMU_RENDERER_FEATURES=YuvCache:enabled` forces it on). With the decoder alive, the glasses' projection client still drew nothing on ANGLE
  (`bindTextureImage: clearing GL error: 0x506`, then `EGL_BAD_SURFACE` on every swap), so the
  glasses now default to the GLES encoder, as stock runs them. 2026-12-01, the canary phone
  (`android-canary-20261104` `google_apis_ps16k`) and `ai-glasses` 36 on one link: the glasses
  show the phone's projected clock each time they wake, `media.swcodec` kept one PID through
  2 minutes of streaming, with no tombstones (#1519).
- Pairing notes: the phone's Location must be on; the glasses stop advertising 5 minutes after
  boot (reboot them to pair again); `adb shell input keyevent 266` wakes them, and they sleep
  again about 15 s later.

Boot smoke with the YUV cache on (#1519), 2026-12-01, release emu, one fresh AVD per image
(`-no-golden`), each checked for `sys.boot_completed`, a non-blank launcher screenshot through
`simee screenshot`, `adb logcat -d -b all` aborts and tombstones after opening the camera intent
(no image exposes a camera to emu: `com.android.camera2` throws on an empty camera list, the same
with the cache off), a 4 s `screenrecord` (the software AVC encoder; the file decodes on the host)
and playing that file back through the image's own player:

| Image | Boots | Launcher drew | Aborts with the cache on |
|---|---|---|---|
| android-30 google_apis (GLES pipe) | yes | yes | none; with `YuvCache:disabled` `media.swcodec` SIGSEGVs on playback (2 tombstones). Played frames show solid green (0,136,0) |
| android-33 google_apis (legacy ASG) | yes | yes | none (Photos didn't start decoding) |
| android-35 google_apis | yes | yes | none (Photos didn't start decoding) |
| android-36 google_apis | yes | yes | none (Photos didn't start decoding) |
| android-36 google-tv | yes | yes | none |
| android-37.0 android-wear-signed | yes | yes (watch face) | none |
| android-35-ext15 automotive-playstore | yes | yes | none |
| android-34 google-xr | yes | yes | with the cache on, playback: SurfaceFlinger's RenderEngine aborts ("Failed to create a valid texture ... format:842094169", YV12) and SystemUI restarts; with it off the decoder SIGSEGVs instead (`media.swcodec`), less disruptive. Stock 37.2.13 on the same image (`YuvCache = 1`) shows neither. emu keeps the cache off here |

The cache is on for every image but google-xr, as on stock: without it the software decoder
crashes on each image whose playback was exercised. google-xr images keep it off (the one
departure from stock here), because with it on the abort above takes SystemUI down, which is
worse than the decoder crash it avoids. The abort is RenderEngine (Skia GL on the guest's ANGLE
over its Vulkan) failing to import the decoder's YV12 buffers, the same family as the glasses'
BGRA abort above; the cache goes on for google-xr (`sim_core::image_features::NO_YUV_CACHE_TAG`)
once that import works (the decode check below shows it).

### Video decode check (#1542)

`scripts/android-decode-check.sh <serial> [out-dir]` checks decoded video on a booted device with
no app installed and no network: it makes a 320x240 H.264 clip of SMPTE color bars with ffmpeg,
plays it with the image's own decoder (MediaCodec, from `scripts/android-decode-check/DecodeCheck.java`
compiled with javac and d8 and run by `app_process`) into a SurfaceControl layer of its own above
everything at the display's top-left corner, and while it plays captures the screen from the host
(`simee screenshot`, or the stock console's `screenrecord screenshot`) and from the guest
(`screencap`). It reads the seven bars back from each (`picture`, `green`, `black` or `wrong`)
and lists the `Fatal signal` / `Abort message` lines logcat recorded meanwhile. Photos, the only
video viewer on the google_apis images, needs onboarding and never started decoding in the boot
smoke above; this path doesn't depend on any app.

Results, 2026-12-02, Apple M3 Max (Mac15,9), macOS 26.6.2, release emu, renderer 37.3.10, one fresh AVD per image
(`lane1542-*`). Reproduce each row with `scripts/android-decode-check.sh <serial> [out-dir]`; the rows that name
`EMU_RENDERER_FEATURES` booted the AVD with that variable set, for example
`EMU_RENDERER_FEATURES=HostComposition:disabled cargo run --release -p simee-emu -- -avd <name>`, then ran the script:

| Image | Renderer config | Host frame | Guest `screencap` | Aborts |
|---|---|---|---|---|
| android-30 google_apis, emu (YUV cache on, the default) | GL + Vulkan composition | green (0,136,0) | picture | none |
| android-30 google_apis, stock 37.2.13 | GL composition (`useVulkanComposition: false`) | picture | picture | none |
| android-30 google_apis, emu, `EMU_RENDERER_FEATURES=HostComposition:disabled` | GL + Vulkan composition | black (no host frame) | picture | none |
| android-33 google_apis, emu | GL + Vulkan composition | green (0,136,0) | picture | none |
| android-34 google-xr, emu, `EMU_RENDERER_FEATURES=YuvCache:enabled` | Vulkan only | none (SurfaceFlinger died) | black | SurfaceFlinger's RenderEngine: "Failed to create a valid texture ... [384,240] ... format:842094169" |
| android-34 google-xr, emu, `YuvCache:enabled,VulkanUseDedicatedAhbMemoryType:enabled` (stock's value) | Vulkan only | black | black | the same abort |
| android-35 google_apis, emu (ANGLE guest) | Vulkan only | white (SurfaceFlinger restarting) | white | the same abort, twice (SurfaceFlinger restarts and aborts again) |
| android-36 google_apis, emu (ANGLE guest, `skiavk` HWUI) | Vulkan only | picture | picture | none |

Rerun 2026-12-05, same machine and renderer, release emu with GL composition for guests on the GLES encoder (lane
`lane1542c-*` AVDs; `EMU_VULKAN_COMPOSITION=1` brings back the old setup):

| Image | Renderer config | Host frame | Guest `screencap` | Aborts |
|---|---|---|---|---|
| android-30 google_apis, emu, `EMU_VULKAN_COMPOSITION=1` | GL + Vulkan composition | green (0,136,0) | picture | none |
| android-30 google_apis, emu (default) | GL + GL composition | picture | picture | none from graphics (the audio HAL's `Assertion failed: !mSource` restarts then seen after `input swipe` are unrelated, and gone since #2276 and #2353: #2094) |
| android-33 google_apis, emu (default) | GL + GL composition | picture | picture | none |
| android-35 google_apis, emu (ANGLE guest) | Vulkan only | white | white | unchanged: "Failed to create a valid texture ... format:842094169", after skia's "Could not create EGL image, err = (0x300c)" |
| android-36 google_apis, emu (ANGLE guest) | Vulkan only | picture | picture | none |

What this shows:

- **Green host frames are host composition, not the decoder.** The guest's own composition of the
  same layer (`screencap`, RenderEngine drawing the YV12 buffer through the guest's GLES) shows the
  bars, so the decoded frames and the YUV upload reach the renderer's GL texture. The host frame is
  the renderer's Vulkan compositor (`useVulkanComposition: true`, from the `VULKAN_NATIVE_SWAPCHAIN`
  flag emu passes), which reads each color buffer's Vulkan image; for a YUV color buffer that image
  holds zeros, which convert to (0,136,0). Stock runs API 30 with GL composition
  (`VulkanNativeSwapchain = 0`, `useVulkanComposition: false`) and its host frame shows the bars.
  It affects every image whose renderer keeps GL under Vulkan composition (API 30 and 33 measured; 29, 31 and 32
  share the setup but weren't run), not only API 30. Turning host composition off leaves no host frame at all.
  Why the Vulkan image is empty: a YUV color buffer's GL side is an RGBA texture plus the YUV
  converter's plane textures, and the Vulkan side is a real multi-planar image, never shared
  with GL. Before composing, `ColorBuffer::invalidateForVk` reads the planes back with
  `glGetTexImage` (`YUVConverter::readPixels`); on ANGLE gfxstream binds that to
  `glGetTexImageANGLE`, and the renderer's ANGLE doesn't offer `GL_ANGLE_get_image` (a host
  program on its `libGLESv2.dylib`, Metal and GL backends: the extension isn't listed, even
  requested, and the read is GL_INVALID_OPERATION, leaving the zeros the buffer was sized with).
  The Vulkan image is then filled with zeros, without an error.
  **Fixed (#1542): emu composes with GL whenever the renderer has GL, as stock does.** GL
  composition used to hang the first `rcCompose`: on macOS gfxstream's GL post worker runs every
  post, compose and screenshot through the host window's `run_on_ui_thread` (stock: its Qt UI
  thread), and the renderer's default (37.2.13, 37.3.10) is an empty function, so the task was dropped
  and `compose` waited forever. emu now installs a `run_on_ui_thread` that runs the task on the
  post worker's own thread (newer gfxstream's default), and reads the composed frame through
  GL alone (`FrameBuffer::readColorBuffer`, without first flushing the stale Vulkan image into
  it). Host frames match the guest's on API 30 and 33. The hook is installed only for renderer
  builds whose window-ops table is known to match: Google's 37.2.13 and 37.3.10 (read from
  `Pkg.Revision` beside the renderer's `lib64`), and simee's fork at the pinned release (known by the
  `LC_UUID` of the loaded library, `emu_gfxstream::FORK_BUILDS`; a test ties it to the pin). With any
  other renderer emu says why and composes with Vulkan. The API 29 and 30 boot and idle rows await a quiet-host re-run under
  GL composition ([benchmarks](benchmarks-pending.md)).
- **google-xr 34's abort is in the guest's import of a YV12 buffer.** Its RenderEngine is
  `skiaglthreaded` on ANGLE over the guest's Vulkan (not Skia on Vulkan), and it aborts the first
  time the decoder's buffer reaches it, with the cache on; offering stock's
  `VulkanUseDedicatedAhbMemoryType` doesn't change it. The remaining guest-visible difference from
  stock on this image is the transport: stock gives it `gltransport=pipe` (no virtio-gpu,
  `VirtioGpuNext = 0`, `opengles.version=131072`), emu `virtio-gpu-asg` (`196609`). The cache
  stays off for google-xr.
- **API 35 phones abort the same way, by default.** They run on ANGLE under emu (stock runs them
  on the GLES encoder), and their RenderEngine aborts on the first decoded YV12 buffer, so any
  video playback restarts SurfaceFlinger there. API 36's guest driver imports the same buffer and
  shows the bars on both captures, so the failing import belongs to the older images' guest
  graphics stack on ANGLE, not to the renderer alone.
- **Fixed for API 35 (#1542, 2026-12-08): emu fixes the image's gralloc allocator in memory.** The
  cause is in the vendor allocator, not the Vulkan driver: API 35's
  `android.hardware.graphics.allocator@3.0-service.ranchu` writes a DRM fourcc into each buffer's
  handle only for `YCBCR_420_888` (`YU12`) and 0 for YV12; `vulkan.ranchu` reports that fourcc as
  the buffer's external format, and ANGLE can't make an image of external format 0. API 36's
  allocator gives YV12 its `YV12` fourcc. The decoder can't be steered off YV12:
  `c2.android.avc.decoder` asks for YV12 unconditionally (a constant in
  `libcodec2_soft_avcdec.so`), the image has one allocator and no property that changes either,
  and no SELinux-allowed boot property reaches them. So on an API 35 image whose allocator is the
  exact build known (`sim_core::vendor_fix`, by SHA-256 and the bytes at each change), emu lays
  seven instructions over the system disk's in-memory copy (`emu_avd::vendor_fix`; the `vendor`
  logical partition has no dm-verity on these boots, `dmctl table vendor` is one linear target):
  the allocator also stores `YV12` for a YV12 buffer. The SDK's files are untouched; another build
  of the file is left alone, and `-dry-run` prints a `vendor    fixed in memory` line when it
  applies. With it the decode check on `lane1542c-api35` (ANGLE, KosmicKrisp) shows host=picture
  and guest=picture, 241 frames, no aborts, where `main` showed white and two SurfaceFlinger
  aborts. Boot to `sys.boot_completed`, three alternating cold boots each against `main` on the
  same AVD: 7.6, 7.5, 7.7 s with the fix and 7.7, 7.7 s for `main` (its first boot, the first run of
  a freshly copied binary, took 22.3 s); medians 7.6 against 7.7 s (smoke timings on a shared
  host, not a quiet-host benchmark).
- **google-xr 34's abort has the same cause, and the same kind of fix (#1542, 2026-12-09).** Its
  allocator (`android-xr` revision 7, a larger build of the same source) also stores `YU12` or 0
  as the handle's fourcc; emu replaces that store with a jump to seven instructions in the page
  after `.plt` that make it, then store `YV12` over it for a YV12 buffer
  (`sim_core::vendor_fix::ALLOCATOR_YV12_XR34`). On one AVD, `EMU_RENDERER_FEATURES=YuvCache:enabled`,
  release emu, the decode check went from 16 frames and SurfaceFlinger's "Failed to create a valid
  texture ... format:842094169" abort (built without the fix) to 241 and 240 frames with no abort
  and SurfaceFlinger never restarting (two boots with it). Both captures read `wrong` either way:
  the check's top-left layer doesn't show in google-xr's home environment, so the bars themselves
  aren't confirmed on this image. The YUV cache still stays off for google-xr by default
  (`NO_YUV_CACHE_TAG`) until that is settled.

## Automotive

What the AAOS sources show (`device/generic/car/emulator`, `hardware/interfaces/automotive/vehicle`,
the emulator's `qemu-setup.cpp`), what simee does with it, and what still needs a real boot.

**Vehicle HAL.** The emulator VHAL (`vhal_aidl/VehicleEmulator`, API 33–36) opens the qemud
`car` pipe only when `ro.boot.qemu` is set; if the open fails it logs and carries on, and its
property values come from the image's own JSON config. So the pipe doesn't gate boot: it is how
the host drives the car. Stock registers the service only for car images (`build.prop`'s
`ro.product.name`, `ro.product.system.name` or `ro.build.flavor` contains `car`); simee does
the same (`Avd::is_car`, falling back to an `android-automotive*` tag when an image has no
`build.prop`) and refuses the pipe on every other image, as before.

The channel is `libqemud` framing (4 hex digits of length; the guest sends 64 KiB and larger
payloads with a 4-byte big-endian `len | 0x8000_0000` header) around proto2
`vhal_proto.EmulatorMessage`. The guest reads into a 2048-byte buffer and ends its read loop on
a payload that fills it, so host frames carry at most 2047 bytes. It answers every command in
order and sends `SET_PROPERTY_ASYNC` on its own from boot, so simee drains the pipe whether or
not anyone is waiting. `sim_core::vhal` is the protocol (a hand-written codec, no protobuf
dependency, checked against hand-encoded stock commands), `emu_vmm::pipe::car` the pipe.

Stock has no console command for the car (its controls live in the UI and in gRPC's
`sendCarEvent`), so simee adds one, as an extension:

```
car set <property> [<area>] <value>    # SET_PROPERTY_CMD, as stock's car page sends
car get <property> [<area>]            # GET_PROPERTY_CMD
car list                               # GET_PROPERTY_ALL_CMD
car names                              # the property names the console knows
```

Properties are VHAL names (`GEAR_SELECTION`, `PERF_VEHICLE_SPEED`, `IGNITION_STATE`, ...; short
`gear`, `speed`, `ignition`, `night`, `parking-brake`) or numeric ids; values are typed by the
id's type bits (`drive`/`P`, `on`/`acc`, `12.5`, `true`, `2,0` for vectors, hex for bytes).
Value lines read `property=<name> id=<hex> area=<n> status=<s> value=<text>`. simee reaches it
as the `vehicle` API method and CLI command (`simee vehicle <avd> gear drive`), for devices
whose form factor is auto.

**Audio.** From API 35 the car audio HAL (`audio.primary.caremu`) calls `mixer_open(0)` and
then `mixer_get_name()` without a NULL check, so without ALSA card 0 it most likely crash-loops.
simee's virtio-snd card (one output and one input stream, S16/S24/S32/float, 8–48 kHz, mono or
stereo, no jacks; virtio-mmio slot 18, where stock uses PCI) is there for car images and for
every image that enables `VirtioSndCard`, the phone, Wear, TV and XR images included, as on
stock. `EMU_VIRTIO_SND=1` (or `0`) forces the card on (or off) for any image.

How it plays (`crates/emu-vmm/src/virtio/snd.rs`, `crates/emu-vmm/src/audio/`): buffers
complete at the stream's nominal rate on the host's clock, so the HAL's blocking writes keep
their timing whatever the host device does. Playback is decoded into a lock-free ring as the
guest queues it, and the host's CoreAudio callback (`cpal`, macOS only; elsewhere the card is
silent) reads it at the device's own rate and channel count through a linear resampler, so
opening the stream never retunes the host device. A host stream opens on the guest's PCM
START and closes on STOP or RELEASE; `-verbose` logs each with its frame counts (frames
played, frames above -80 dB, dropped, skipped, silence-filled). Capture records the default
input only with `-allow-host-audio`; otherwise it is silence. After the host deschedules the
card's thread for longer than a period, only one overdue buffer completes at once and the rest
follow at the stream's rate: returning every queued period in one burst left the guest's
driver queuing nothing more, and every HAL write then timed out (EIO).

**Capturing playback.** The console copies what the guest plays, with or without `-no-audio`
(`crates/emu-vmm/src/audio/tap.rs`; a second reader on the playback path, ahead of the host ring):

```
audio capture start <path|unix:/socket> [wav|raw]   # a file is a WAV by default, a socket raw
audio capture status                                # running or stopped, format, frames captured, frames dropped
audio capture stop                                  # finishes the file, then the same report
```

The bytes are the guest's own, in the guest's format (rate, channels and sample format are in
the WAV header, and in `status` once the guest has played something; 24-bit samples are a
`WAVE_FORMAT_EXTENSIBLE` WAV, left-justified in a 32-bit word as that format says, so the WAV's samples are the guest's shifted up a byte; a raw capture keeps the guest's words as written). With no capture running a buffer costs
one atomic load. With one running it is copied into a 1 MiB queue that a writer thread drains;
the guest never waits for it, and frames the queue can't take (a slow socket) are dropped and
counted. A capture holds what the guest plays, not wall-clock time: silence the guest doesn't
queue isn't in it. A stream that changes format mid-capture has its new frames dropped and
counted. A socket reader that pauses (a write that times out after 2 s) costs the frames it didn't take, counted as dropped; the capture ends when the peer closes, or when it stays paused for more than about 6 s in the middle of a frame. `stop` and emu's exit wait at most about 2 s for a stalled reader, then drop and count what is still queued. A file's WAV sizes are filled in on `stop`, when emu exits (power-off, `kill`, SIGINT/SIGTERM) and once a second while capturing, so a file from an emu that was killed hard opens with at most about a second of audio missing, plus whatever was still queued; a socket's say "unknown". The API's `audio_capture_start` and `audio_capture_stop` drive it (#417): a WAV at
the caller's path or in `<avd>/simee/` (removed once measured), the stop's frames, RMS, peak, dBFS
and `peak_hz` read from the file. Checked on API 34 and 36 `google_apis` phones (2026-12-01,
release emu, `-no-audio`): a 3 s 1 kHz mono S16 tone played with `su 0 tinyplay` came back as
48 kHz mono S16, `peak_hz` 999.98, -9.03 dBFS (the tone's level), no frames dropped. A tone played
through AudioFlinger isn't checked yet: these images have no app for an `audio/wav` VIEW intent.

**The microphone (#2520).** `audio mic <off|silence|tone|file> [hz=] [gain=] [path=] [loop=] [delay_ms=]
[duration_ms=]` feeds the guest's capture a generated source (`crates/emu-vmm/src/audio/mic.rs`; a path's
whitespace is `%XX`-escaped), and `audio mic status` says whether an app is recording it and how much
apps have heard. `mic_source` drives it. The guest pulls it: 300 ms stay queued and more goes in only
as the card reads, so a source starts at its first sample when an app first records, however long after
the call, and stands still while nothing does. A source that has ended leaves silence until `off`. It
shares the one injection slot with gRPC `injectAudio`: whichever runs first refuses the other. The host's
microphone is never opened. There is no stock path: the stock emulator's `injectAudio` opens the host's
microphone, and AutoMobile documents it crashing with no guest recorder open. Measured on
2026-12-23 with `docs/research/mic-input/android` (an app that records with `AudioRecord` and
writes its samples, read back without simee), debug emu, `-no-audio`, API 36 `google_apis`:

| Source | Heard in 2 s |
| --- | --- |
| none, and after `off` | digital silence |
| tone 1000 Hz, gain 0.5, set 2 s before the app started | 1000.0 Hz, -9.1 dBFS, peak 0.500, from 16 ms to the end |
| 0.5 s 660 Hz WAV (44.1 kHz stereo), `loop` false, `delay_ms` 300 | 660.0 Hz from 316 ms to 816 ms, then silence |
| the same WAV, looped | sound throughout |
| tone, `duration_ms` 700 | sound to 716 ms, then silence |

**The audio tee (#1058).** A recording's Android audio comes from a tee beside the capture: while
any holder holds it, emu writes what the guest plays to `<avd>/simee/audio-<pid>-tee.ring`
(`crates/emu-vmm/src/audio/tee.rs`, layout in `crates/sim-core/src/audio_tee.rs`):

```
audio tee start <holder>    # holds the tee (the first hold makes the ring); replies its state and path
audio tee status            # running or stopped, path, holders, records, frames, frames dropped
audio tee stop <holder>     # lets go; the last holder stops it and removes the ring
```

Each buffer is stamped with when its first frame plays by the card's pacing (after everything
queued before it, from the stream's cursor), on the host clock a recording uses
(`sim_hostclock::mono_ns`), and stored as stereo s16 at the guest's rate in fixed 4 KiB slots of a
4 MiB ring (about 10 s of one-period buffers). The tee is a tap listener with its own bounded
queue and thread, so it never delays a buffer's completion: a listener that falls behind loses
buffers (counted), and the next record says it doesn't continue the last, as does one the reader
was lapped on, so the recording starts a new segment there instead of joining across the hole.
Holders are named (`record_start` uses `rec-<pid>-<n>`; no spaces, `,` or `:`), so two takes of one
device share the ring and neither ends the other's. A holder named `rec-<pid>-<n>` whose process
is gone is dropped at the next `audio tee start` or `status` (the tee stops when none remain), so
a recorder that died costs one copy per buffer only until then. A writer that stopped on an error
(a full disk) is replaced by the next `start`, which makes a new ring (a reader of the old one
must reopen), and `start` refuses to name a ring that isn't running. The ring is the user's own
file in the private state directory; emu removes it on an orderly exit (power-off, a signal, `kill`),
and one left by a crashed or force-quit emu is removed by its PID at the next boot, as the
display's rings are. The stock emulator has no tee.

`audio_mute` before API 35 sets the media volume to 0, keeping the index it replaced in the
guest's `/data/local/tmp/simee-media-mute` for the unmute. On API 34 the shell's `cmd
media_session volume` changes nothing (AudioService notes the app op `AUDIO_MEDIA_VOLUME` for the
package `com.android.server.media` on uid 2000, fails and logs a SecurityException), so a set that
didn't apply goes again through `su 0`; checked on an API 34 `google_apis` phone (volume 60, mute,
unmute back to 60, 2026-12-01).

**The gRPC service** (`apps/emu/src/grpc.rs`, #1336). emu serves the part of stock's
`android.emulation.control.EmulatorController` that tools use for audio: `streamAudio` (what
the guest plays, from the tap above, in the caller's rate and channels) and `injectAudio`
(audio the guest records instead of the microphone or silence, one injection at a time, as
stock). AutoMobile's `captureAudio` and `injectAudioInput` use them.

The five unary methods AndroidEnv calls are served too (#3445), each on its own thread, over
`emu_proto::grpc::controller`'s messages: `getStatus` (version, uptime, VM configuration, the
display's `hw.lcd.*` keys, a heartbeat that counts calls), `sendTouch` (fingers by identifier, to
the multi-touch screen), `sendKey` (Linux or USB key codes, DOM `key` names and characters, or
`text`), `getScreenshot` (PNG, RGBA8888 or RGB888 fitted inside the asked width and height as a
maximum, aspect kept, nearest-neighbor (a zero side means the display's own size); display 0 only; `rotation` is echoed, the frame is already upright) and
`setVmState`. Limits: the VMM has no pause or reset control, so `setVmState` accepts RUNNING
and answers `UNIMPLEMENTED` for PAUSED, RESET and the rest; `booted` is set by the guest's `bootcomplete`
event and cleared when it resets. Tests run each method over loopback with fake input, frames and
run state (`grpc::tests`). Every other method answers `UNIMPLEMENTED`.

- Off by default, as stock. `-grpc <port>` turns it on for one launch; `SIMEE_EMU_GRPC=1`
  turns it on on the first free port from 8554 to 8653 (`SIMEE_EMU_GRPC=<port>` on that port;
  `0` or unset leaves it off). Without either, emu binds no port in 8554+. simee's own launches
  (`simee boot`, the API) pass the caller's `SIMEE_EMU_GRPC` on and add no `-grpc`;
  `scripts/automobile-harness-android.sh @<avd>` sets it, and warns when a running device it
  attaches to advertises no service.
- Plaintext HTTP/2 on 127.0.0.1 only. Every call needs `authorization: Bearer <token>`. The
  port and a fresh 128-bit token are in the running-instance file
  (`~/Library/Caches/TemporaryItems/avd/running/pid_<pid>.ini`, on Linux also `$XDG_RUNTIME_DIR/avd/running/`: `grpc.port=`, `grpc.token=`),
  which emu writes 0600 (owner only; on Windows the per-user directory's access list). The
  token is compared in constant time.
- Limits, since anything on the host can connect before it authenticates: 8 connections at
  once (a ninth replaces the oldest connection that hasn't authenticated and is over 500 ms old;
  when all 8 have authenticated or are inside that grace, it is closed on accept. So a peer
  without the token can't lock out a client that has it, and a flood can't evict a client that is
  already connected and authenticates within the grace. It does not help a client that connects
  during a sustained reconnect flood: every slot is then a flooder inside its grace and the
  newcomer is refused at accept, usually every time, until the flood stops); 5 s from connecting to the first authenticated call,
  preface included, or the connection closes; a frame begun must arrive whole within 5 s and a
  write must complete within 5 s (a peer that stops reading is dropped); an authenticated
  connection with no call open closes after 60 s. Per connection: 4 calls at once (announced
  as `SETTINGS_MAX_CONCURRENT_STREAMS`; more get `RST_STREAM(REFUSED_STREAM)`), a header block
  (HEADERS plus CONTINUATIONs) of at most 16 KiB and a decoded header list of at most 16 KiB
  (`SETTINGS_MAX_HEADER_LIST_SIZE`, counted while decoding): past either, `GOAWAY
  (ENHANCE_YOUR_CALM)` and close. Every close after a GOAWAY is staged (RFC 9112 §9.6): emu
  half-closes, then reads and discards what the peer still sends for up to 1 s, so it never
  closes with unread input, which would send a TCP reset that can make the peer's stack discard
  the unread GOAWAY (Windows does). A `SETTINGS_MAX_FRAME_SIZE` outside 2^14..2^24-1 is `GOAWAY(PROTOCOL_ERROR)`, as RFC 9113 says. A writer whose flow-control window stays shut for 10 s
  resets its stream.
- `streamAudio` takes an output rate of 1 Hz to 48 kHz, as stock does. `injectAudio` takes 8 to 48 kHz, at most 1 s of audio per packet (AutoMobile sends 20 ms),
  and paces it into the card at real time with a 300 ms lead on its own thread, never on the
  connection's reader. Its stream window is credited back as the audio is consumed (at most
  64 KiB waiting), so a fast client waits on flow control rather than filling memory. A
  `RST_STREAM`, `GOAWAY` or disconnect ends the injection within about 10 ms and frees the card
  for the next one; at the end of a call, emu waits at most 3 s for the queued audio to play
  before answering.

Checked on API 36 `google_apis` (phone, `android.hardware.audio@7.1-impl.ranchu`): the card
is `/proc/asound` card 0 (`pcmC0D0p`, `pcmC0D0c`); AudioFlinger's primary output (48 kHz,
stereo S16, 1088-frame HAL buffer) plays through it, the HAL setting 544-frame periods in a
2176-frame buffer; a ringtone preview (`am start -a android.intent.action.VIEW -t audio/ogg
-d file:///product/media/audio/ringtones/Andromeda.ogg`) played on the Mac's speakers, about
11 s of it with no underrun on either side and no HAL write errors. Phone API 35 and 37
(`google_apis`), Wear (`android-wear-signed` 37) and TV (`android-tv` 36) boot with the card
(2026-11-25, release emu, `-no-audio -verbose`): each has `/dev/snd/pcmC0D0p`, its audio HAL
opens the playback stream (48 kHz stereo S16, 2176-byte periods in an 8704-byte buffer) for a
UI sound or a ringtone preview, and a minute of logcat after that has no audio HAL errors. The
looping ringtone preview on the phones logs `AudioTrack: pauseAndWait: timeout expired` (a
warning in the player's client, about every 3 s while it loops). Not yet booted with the card:
XR; capture from a real microphone.

An I/O buffer may carry at most the stream's buffer and no more than its ring holds (1 s):
longer chains complete as a bad message without being read, so a guest can't make the card
copy, decode or allocate gigabytes.

**Booted** (2026-12-25, `system-images;android-34-ext9;android-automotive;arm64-v8a` r6, an
`automotive_1024p_landscape` AVD, headless): the image reaches the car launcher in 13 s. The VHAL connects: `car get
gear` and `cmd car_service get-property-value` give the same gear, and a gear set with `vehicle` reads back in the car.
The `virtio_snd` card binds (`/dev/snd/pcmC0D0p` and `pcmC0D0c`). `rotary` drives the car's own rotary service: in Settings, 1, 3 and -2 `ticks` moved
the focus that many rows, `press: down` and `up` went to the navigation bar and back, and `select` opened the row
(`uiautomator dump` restarts that service and loses the focus, so read the focus some other way).

Sound plays through the car's audio HAL (`caremu`) on card 0 (2026-12-25, #5142): a 1000 Hz and a 440 Hz tone, played with `AudioTrack` as
media and as navigation guidance, came back in `audio_capture_start`'s file at 999.98 and 440.05 Hz and at the level they were written
(peak 0.25), and neither the HAL nor `audioserver` restarted. On a busy Mac it slips by about 15 ms now and then, as it does on the stock
emulator (4 of 6 tones there), because that HAL drops what its buffer has no room for; a phone image had none in 4 (#5168). The card's mixer has only the two channel maps.

**Not checked:** the microphone in a car. EVS and the cluster display aren't modeled.

**Checked offline** against `system-images;android-34-ext9;android-automotive;arm64-v8a` r5
(`scripts/inspect-image.py`, `emu -avd Car34 -dry-run`): the image ships `build.prop` beside it,
so simee recognizes it as a car and adds `qemud:car` and the sound card; its first-stage fstab
and modules match the board; its VHAL (`android.hardware.automotive.vehicle@V1-emulator-service`)
opens `pipe:qemud:car`, over vsock first; and every property and gear/ignition value in
`sim_core::vhal` exists in the image's own `vehicle-types-meta.json` (a trimmed copy is a test
fixture). Its vendor also runs EVS, CAN, broadcast radio and remote-access HALs, none of which
simee serves.

## Whole-system profiler

emu samples the guest's vCPUs from the hypervisor (#186), on the console as a simee extension:
`profile start [<rate Hz>] [<seconds>]` (default 1000 Hz for 10 s; 10 to 10,000 Hz, up to 600 s)
answers `running <path>`, `profile status` answers `none`, `running <path>`, `done <path>
samples=<n> rounds=<n> missed=<n> unreadable=<n> dropped=<n> rate_hz=<x> slowed=<n>
overhead=<x> per_sample_ns=<n>` or `failed <why>`, and `profile stop` ends a run early. The raw
stacks (`sim_core::profile::raw`) go to `<avd>/simee/profile-<pid>-<n>.samples`; `profile_vm`
(docs/api.md) runs it, reads the guest kernel's kallsyms over adb as root and writes the folded
stacks and a Perfetto trace beside them. Each `profile start` keeps the newest 5 sessions there
(`sim_core::profile::files::KEEP_SESSIONS`, its own included) and removes the older sessions'
`.samples`, `.folded`, `.perfetto-trace` and `.tmp` files; nothing else in the directory is
touched. It works on Hypervisor.framework and on simee's own x86 board on KVM (#4825). arm64 KVM and
simee's own x86-64 CPU have no vCPU sampler, and `profile start` answers `KO` there. Design and what is left: [research/vm-profiler.md](research/vm-profiler.md);
the evidence for kicking rather than sampling at exits is in "Performance notes" below.

## Guest clock

emu controls the guest's time (#187), on the console as a simee extension (stock has no
command for it): `clock status`, `clock freeze`, `clock resume`, `clock step <duration>` (`1h`,
`90s`, `250ms`, `1h30m`) and `clock rate <x>` (0.001 to 1000). Each answers with one line,
`state=running|frozen rate=<x> guest_ns=<n> host_ns=<n> lead_ns=<n> applied=yes|no`
(`sim_core::guest_time::Status`); a step first says `step substeps=<n> deadlines=<n>`.
`clock vtimer` (#1043) answers `offset_ticks=<n> cntfrq_hz=<n> timebase=<numer>/<denom>`
(`sim_core::clock::Vtimer`): the counter offset the vCPUs run with (`host_ticks = CNTVCT +
offset_ticks`), which a `clock` change moves, so it is asked for rather than written to the
running-instance file. On KVM (either architecture) and in software mode it is a `KO`: a recording there maps the
guest's stamps by its adb pair alone.
The adb pair itself needs root (the kernel's timer list, read through `su 0`): on `user` and
Play Store images it can't be read, a recording says `error: guest clock` and
`clock_unmapped:logcat`, and its logcat lines are placed on arrival (docs/api.md, "Guest
clock"). A root-free guest reader is a follow-up.

How it works (`crates/emu-proto/src/guest_time.rs` is the model, `crates/emu-vmm/src/clock.rs`
the runtime):

- The guest reads its counter as the host's less an offset (`CNTVOFF_EL2`). An offset can't stop
  the counter or change its rate, so every change holds all vCPUs out of the guest at a gate they
  pass before each entry, programs the new offset, and releases them. All vCPUs change together,
  so no vCPU reads time going backwards. KVM's VM-wide `KVM_ARM_SET_COUNTER_OFFSET` needs this
  too: it returns `EBUSY` while a vCPU ioctl runs
  ([KVM API 4.138](https://docs.kernel.org/virt/kvm/api.html)).
- **Freeze** keeps the vCPUs held. Nothing runs, so no timer fires, and device interrupts wait
  in the GIC. On resume the counter continues from the value it had when the last vCPU left.
  Host-side feeds that tick on their own wait too: the stock sensor feed sent a batch every
  `set-delay` into a pipe the frozen guest couldn't read (about 0.3 CPU-s per 120 s, 60–75 % of
  a parked device's host CPU, and a backlog delivered stale at the resume, #2717), so it waits
  for the resume (`GuestClock::wait_thawed`).
- **Step** advances in sub-steps, stopping at each vCPU's armed vtimer deadline in the window.
  At each stop the guest runs until every released vCPU is idle again with its timer re-armed
  past that time (at most 20 ms), so timers fire in order, each at its own time. Deadlines closer
  than `step / 256` fire together, which bounds a step to 256 sub-steps.
- **Rate** cuts host time into 10 ms quanta. Faster than real time, each quantum ends with a
  forward jump. Slower, the guest runs for `rate × 10 ms` of each quantum and is held for the
  rest. Host-side WFI waits scale with the rate. A frozen guest's timers wait for the resume.
- The **RTC** (PL031) adds the clock's lead (guest time minus host time since boot) to the
  host's wall time. The wall time a guest reads at boot or after a suspend then agrees with its
  counter. While running, Linux's `CLOCK_REALTIME` follows the counter by itself.

Where it applies: Hypervisor.framework (Apple silicon), and simee's own x86 board on KVM (#4824). On
arm64 KVM and on simee's own x86-64 CPU the clock stays unbound: `clock status` says `applied=no`, and a change is a `KO`
that says nothing was applied and gives what the model would have done. arm64 KVM needs `ClockBackend`
(the gate before each `KVM_RUN`, and `KVM_ARM_SET_COUNTER_OFFSET`). A reboot starts the clock over at
real time.

On x86 (`hv/kvm_x86.rs`) the counter is the time stamp counter, and three clocks move together:

- Each vCPU sets its own TSC offset (`KVM_VCPU_TSC_OFFSET`, Linux 5.16; `clock` is unbound below that)
  on its thread, after the gate.
- KVM works out when a local APIC timer fires as the guest arms it, from the offset of that moment. So
  a held vCPU puts its deadline away, or it would fire into a frozen guest, and arms it again under the
  new offset.
- kvm-clock, which the guest may read instead of the TSC, is set to follow the counter
  (`clock::PairedClock`), and each vCPU tells the guest it was paused, so its lockup detectors start
  over.

The PIT, RTC and HPET count the same guest time. A halted x86 vCPU waits in the kernel, so a step asks
for its deadline with a kick. `clock vtimer` stays a `KO` there: the TSC isn't the host's monotonic
clock, so a recording maps the guest's stamps by its adb pair. `scripts/ci/x86-native-clock.sh` checks
all of this from inside a guest whose four CPUs are busy reading four clocks.

**A long step restarts Android's framework, unless the device may sleep**
([#5037](https://github.com/auto-mobile-oss/simee/issues/5037)). Each of a day's 256 jumps is 337 s of uptime, and Android's watchdog ends
`system_server`, with every open app, when a thread looks blocked for 60 s. On API 36, one step of an hour and five of a day restarted it
in 50 of 50 runs on KVM, mostly at each day's step; Hypervisor.framework does the same. A phone left alone for a day sleeps through
it, and its uptime stands still meanwhile. An emulated device can do that too:

- **`emu -allow-suspend`**, or `simee.suspend=allow` in the AVD's `config.ini`, lets Android sleep (`-prop qemu.allowsuspend=1` does the same). Google's images hold a wake lock from
  boot on (`emulator_wake_lock`), and the boot property `qemu.allowsuspend=1` has them let go of it. Off by default, as on the stock
  emulator: with its screen off, such a device suspends to RAM by itself, and **adb drops until it wakes**. Its alarms wake it, and so does
  any input (`event send EV_KEY:KEY_POWER:1 EV_KEY:KEY_POWER:0` on the console). On Apple silicon, and
  for x86_64 images on Linux; arm64 images on Linux not yet ([#5550](https://github.com/auto-mobile-oss/simee/issues/5550)).
- **A `clock step` of 5 minutes or more** then passes as sleep: emu takes the device off its charger (on it, Android starts its nightly
  work and stays awake), turns the screen off, waits for the guest to suspend, and moves the clock to its next alarm, again and again. The wall
  clock and `elapsedRealtime()` move, `uptimeMillis()` doesn't, and alarms fire. Then the charger and the screen come back, behind the lock
  screen if there is one (the screen comes on even if it was off before, unless the guest was asleep). The answer says how often it slept: `step substeps=16 deadlines=0 naps=16`.
- **Alarms can be late by up to a sixteenth of the step** (90 minutes of a day), so that a step has about 16 naps at most: Android keeps itself
  awake for about 5 s at each. To test something at a given time, step to that time.
- **If the guest won't sleep** for 30 s, because an app holds a wake lock, emu passes 4 minutes with it awake and tries again, up to 6 times.
  After a boot that is common: Google's dialer waits for a carrier until Android ends its job after 10 minutes. If the guest still won't
  sleep, the rest passes in jumps, and the answer says so; `dumpsys power` lists the wake locks.
- **API 30 `google_apis` never sleeps**: its phone app asks for the signal strength every 20 s and holds a wake lock for the answer, in
  airplane mode too. A long step there is as without the flag.

Tried on 2026-12-26 on an M-series Mac in use (so not benchmark numbers), two steps of a day each, the first 20 s after boot. `system_server`, SurfaceFlinger and the open
Settings app were the same processes after them, and no app stopped responding except one on API 33:

| Image | First day | Second day | Without `-allow-suspend` |
|---|---|---|---|
| API 36 `google_apis` | 72 s, 16 naps | 77 s | 5 s, `system_server` restarted |
| API 36 `google_apis_playstore` | 126 s, 17 naps | 81 s | not run |
| API 35 `google_apis` | 111 s, 16 naps | 86 s | 5 s, `system_server` restarted |
| API 33 `google_apis` | 134 s, 17 naps | 91 s | 5 s, `system_server` restarted |

How the guest sleeps: emu answers as PSCI 1.0 then, and Linux finds `SYSTEM_SUSPEND` (`hv/hvf.rs`), its `deep` sleep. Suspend-to-idle
(`echo freeze > /sys/power/state`) isn't enough: this board has no idle driver, so Linux never stops its clocks and uptime runs on. The
PL031's alarm wakes it. On resume Linux resets every virtio device, and the drivers differ in what they do about it:

- virtio-gpu's (up to 6.6) and vsock's on 5.15 can't suspend and go on with the queues they had, so the device keeps them until it is
  clear which it is (`VirtioDevice::keep`, `virtio/transport.rs`).
- vsock's, from 5.18 up to at least 6.6.66, forgets to reset a count, and after two sleeps gives the device no more receive buffers, so adb hangs.
  With `-allow-suspend`, emu gives the guest the image's own module with two jumps changed, in memory (`emu_avd::suspend`): the driver
  refills its queue whenever it receives, and never once it has stopped for a suspend. With the first change alone its worker could refill
  a queue that was freed already: the guest's kernel panicked in 1 of 12 KVM runs of two `clock step 24h` each.

On x86_64 the board offers ACPI's S3, and the CMOS clock's alarm wakes the guest, up to a year ahead. The guest's write that suspends it
returns when it wakes, with its registers kept, so Linux goes on from there and not from its wake-up vector (`x86/pm.rs`). Such a guest boots
with `no-kvmclock`: with kvm-clock, Linux asks the host how long it slept, and a `clock step` never happened. It counts time with the TSC
either way. A step through sleep needs a host whose KVM can move the guest's clock (Linux 5.16 or newer), as any `clock step` does; on
simee's own x86-64 CPU the guest sleeps, but `clock` commands change nothing.

Virtio Wi-Fi (`EMU_VIRTIO_WIFI=1`, off by default) wasn't tried with sleep, and its driver probably doesn't come back after one.

Without `-allow-suspend`, on a device whose framework has to survive a long step, raise the watchdog's limit around it:

```bash
adb -s emulator-5554 shell settings put global system_server_watchdog_timeout_ms 604800000
# then `clock step 24h` on the console, and when it has answered:
adb -s emulator-5554 shell settings delete global system_server_watchdog_timeout_ms
```

With that, 1 of 50 runs still restarted (API 36 `default` on KVM), and Android reported about 100 apps a run as not responding.
`EMU_TIMEOUT_MULTIPLIER` doesn't help.

Not yet verified on a device (#187's checks, which need a Mac):

- an alarm 1 h ahead fires after `clock step 1h` in under a second;
- a frozen guest's `SystemClock.elapsedRealtime()` stops;
- `clock rate 10` fires a 60 s timer in about 6 s;
- nothing crashes or drifts after a resume.

Android's network time (NITZ from the modem, NTP when automatic time is on) can still set the
guest's wall clock back to the host's, during a step through sleep too. For a wall clock that stays a day ahead, turn it off first:
`adb shell settings put global auto_time 0`.

## Device locales (#4183)

`locale` (`language`, `locale`) stores the list in the `system_locales` setting, sets
`persist.sys.locale` to its first tag as root and, when the configuration in force differs, has
simee's guest agent change it with `updatePersistentConfiguration`, the call Settings' language
list makes (#5160): open apps keep running and get a configuration change. Where the agent can't
run or is refused, and with `backend: stock`, the framework is restarted, which stops every app
(simee 0.7.0 and before always did). To start an app afresh in the new language, `terminate` it. The rest of this
section is about that restart. The settings provider answers `settings put` from memory and writes
`/data/system/users/0/settings_system.xml` about 200 ms later (AOSP's `SettingsState`: 200 ms,
at most 2 s). A framework restart inside that window loses the change, and the restarted
framework takes the list from the file's old `system_locales` before `persist.sys.locale`.
Measured on android-36 google_apis arm64 under emu, 2026-12-15: `settings put system
system_locales it-IT,en-US; su 0 setprop ctl.restart zygote` comes back with the old list; from
`fr-FR,en-US`, `locale` with `de-DE,en-US` waited 90 s and failed reading `fr-FR,en-US`, and a
reset left the file's list in place. A single tag seemed to work only because the file held no
list, so `persist.sys.locale` won. `locale` now reads the file's write time (`stat`, as root)
before the change and waits until it moves, or 2.5 s without root, before it restarts. After that
change, the same sequence (lists, a single tag, resets) stuck every time and each read back from
`am get-config`, with `restart_ms` about 1.9 s (1.7 s before).

## Performance notes

**Resolving `device: "booted"`.** The default device query reads the discovery directory first. With a simee `emu` advertising and more than 100 AVDs (more than 250 on macOS), it loads and checks only the AVDs the advertisements name plus the AVDs the host's qemu processes run (one pass over the process table, which finds a stock emulator that advertises nothing), so the answer is the one the full scan gives and its cost follows the host's process count, not the AVD count. At or below the threshold, or with no simee advertisement, it reads every AVD's lock. The pass reads every process's command line and asks for a start time only of a qemu (to remember it) or of a PID it remembers. Linux VM, synthetic home of ini files on tmpfs, 112 host processes, median of 51: at 200 AVDs and one advertisement 2.1 ms against 2.6 ms for the full scan; the process pass is about 1.9 ms of that and a lock about 12 µs. macOS (M3 Max, macOS 26.6, about 1,100 host processes, synthetic home in the temp dir, one advertisement, no emulator running, not quiet-gated), median of 51 per round, the median of 3 rounds shown:

| AVDs | Process pass, before (start time of every PID) | Fast path, before | Process pass, now | Fast path, now | Lock scan |
| --- | --- | --- | --- | --- | --- |
| 101 | 8.1 ms | 9.1 ms | 4.2 ms | 4.3 ms | 1.4–2.0 ms |
| 200 | 7.8 ms | 7.7 ms | 4.2 ms | 4.4 ms | 3.3–3.9 ms |
| 400 | 7.6 ms | 7.6 ms | 4.2 ms | 4.4 ms | 6.4–7.8 ms |
| 800 | 7.6 ms | 8.1 ms | 4.3 ms | 4.4 ms | 10.4–12.7 ms |

The lock scan's two values are the two runs' medians (13 to 20 µs per lock on this host), so the macOS crossover is about 215 to 330 AVDs, and the threshold there is 250. Reading each command line (`KERN_PROCARGS2`) is the rest of the pass; filtering by process name first would make it cheaper but would miss a qemu whose executable is named otherwise, which the full scan finds. The benches are `cargo test -p simee-android --release booted_paths_bench -- --ignored --nocapture` (both paths and the pass at 101, 200, 400 and 800 AVDs) and `booted_candidates_bench`.

What has mattered so far, measured with `sample` and the `-verbose` exit counters:

- **Launch and warm-boot breakdown (#2724, 2026-12-10).** Where a warm API 36 `google_apis`
  boot (arm64, 4 vCPUs, 2 GB, Vulkan-only renderer, `-no-window -no-audio -no-boot-anim`) spends
  its time, from the spawn to `sys.boot_completed`. `-verbose` prints a launch timeline,
  `emu: launch +N ms: <stage>`, each stage's offset from `main` (`emu_vmm::launch`), and `main`'s
  own time on the host's uptime clock, so a launcher can add exec and dyld; the guest's
  `ro.boottime.<service>` and `boot_progress_*` events are on its own clock from the vCPUs'
  start. `python3 -I scripts/bench/android-boot-timeline.py --avd <avd> --rounds 3` boots an AVD
  and gives each milestone's median in ms from the spawn. Medians of 3 warm boots of one AVD,
  M3 Max, macOS 26.6.2, the two builds back to back; the host was not quiet (1-minute load 6 to
  8 on 16 CPUs, other lanes' emulators running), so these are smoke numbers, not a
  [benchmarks.md](benchmarks.md) row ([benchmarks-pending.md](benchmarks-pending.md)):

  | Milestone, ms from the spawn | Before | After | The stage before it, share of the boot before |
  | --- | --- | --- | --- |
  | `main` entered (exec, dyld) | 5 | 5 | 0.2% |
  | AVD parsed, instance prepared, console listening, boot plan built | 9 | 9 | 0.1% |
  | VM created, guest RAM mapped, kernel loaded (cached), disks opened | 22 | 22 | 0.4% |
  | vCPUs started (first guest instruction) | 336 | 22 | 10.4%: waiting for the renderer's init |
  | Guest: first-stage init starts | 374 | 57 | 1.3%: the kernel |
  | Guest: vold starts (ueventd, servicemanager before it) | 517 | 209 | 4.8% |
  | Guest: probes the GPU (reads its config) | 576 | 264 | 2.0% |
  | Guest: the GPU answers (after: its read waited for the renderer) | 576 | 345 | 0% (after: 2.7%) |
  | Guest: zygote starts (apexd at 715 before, 488 after) | 1148 | 907 | 19.0%: init's own work |
  | Guest: zygote's `boot_progress_start` | 1299 | 1070 | 5.0% |
  | `adb` lists the device (adbd started at 1222 before, 974 after) | 1521 | 1188 | (to `adb`, not on the path below) |
  | Guest: `boot_progress_enable_screen` (system_server) | 2628 | 2414 | 44.2%: the framework's start |
  | `sys.boot_completed` read as 1 | 3005 | 2756 | 12.5%: the framework's finish |

  Stages over about 10%, and what was done:
  - *Waiting for the renderer (10.4%): fixed.* The host's own launch is 22 ms; the vCPUs then
    waited 314 ms for gfxstream's init, which runs on its own thread from 9 ms. The guest first
    touches the GPU (its driver's probe reads the config) 242 ms after its vCPUs start, so the
    vCPUs now start at once, the GPU's slot holds a deferred device (`virtio/deferred.rs`), and
    only that read waits, 81 ms. Boot completed 3005 → 2756 ms (−249 ms, −8%), `adb` 1521 →
    1188 ms (−333 ms). A reboot, and a GLES-pipe guest (API 29 to 32, which opens the renderer
    through its pipes, not a device probe), still wait as before.
  - *Up to zygote (19.0%): the image's init, a reason.* `apexd` starts 139 ms after the GPU
    probe and zygote 433 ms after `apexd`: APEX activation and `post-fs-data`, the image's own
    work on its vCPUs and virtio-blk. emu has nothing pending by then (the GPU answered before
    `apexd` started). It isn't split further: the kernel's log ring has wrapped by the time the
    boot completes, so the mounts' own times are gone.
  - *system_server (44.2%): the framework, a reason.* From zygote's `boot_progress_start` to
    `enable_screen`: `system_run` 509 ms, PackageManager 308 ms, ActivityManager 318 ms, the
    screen 194 ms. ART and Java work on the guest's vCPUs, the same before and after the fix
    (1329 and 1344 ms).
  - *enable_screen to boot completed (12.5%): the framework, a reason.* The framework's own
    finish, which sets `sys.boot_completed`, plus up to 50 ms of the poll and an
    `adb shell getprop` round trip.
  - *Not over 10%, checked:* the vendor-fix ext4 walk (`emu_avd::vendor_fix`) doesn't run on API
    36 (no fix is for it); on API 35, where it does, `emu -avd <api35> -dry-run` takes 6.1 ms
    against API 36's 4.6 ms (`hyperfine -N`, 30 runs), so the walk is about 1.5 ms and isn't
    cached. The kernel loads from its inflated cache in 3 to 6 ms. `adb` lists the device 200
    to 300 ms after the guest starts adbd: the host's adb server finding and connecting to it.

- **The GLES encoder's slow API 35 boot is SurfaceFlinger priming its shader cache on host Metal
  (#1542, 2026-12-08).** API 35 `google_apis` boots in about 15 s on `EMU_GUEST_EGL=emulation`
  against about 8 s on ANGLE (smoke timings: 16.4, 15.4, 14.7, 14.3, 14.8 s on the encoder on a busy
  host). `sample` over the slow stretch shows the host idle except one render thread, 87% of its
  samples in `glLinkProgram` → ANGLE's `ProgramMtl::linkImplDirect` → Metal's
  `newLibraryWithSource`; the virtio-gpu worker waits on that thread's replies, and the vCPUs are
  mostly idle. In the guest, `debuggerd` shows SurfaceFlinger's RenderEngine thread in
  `Cache::primeShaderCache` (each Skia program linked on the host), and SystemUI's main thread
  blocked about 10 s in `SurfaceControl.getGPUContextPriority` behind it, so the keyguard isn't
  drawn (`Keyguard drawn timeout`) and the boot animation runs 13 to 14 s. The goldfish pipe
  transport instead of virtio-gpu doesn't change it (15.4 s). A framework restart in the same emu
  process primes in about 2 s (programs cached in-process), so the cost is cold Metal compiles.
  Removing it would mean `service.sf.prime_shader_cache=0`, which no bootconfig key or
  `qemu-props` property can set on these images, or a persistent host program cache, which the
  SDK's prebuilt renderer doesn't offer; API 35 stays on ANGLE, with the YV12 fix above
  ("Video decode check").

- **The whole-system profiler kicks the vCPUs; it can't wait for their exits (#186).** On an API
  35 `google_apis` guest (4 vCPUs, macOS 26, 2026-12-06) `-verbose` counted no WFI and no vtimer
  exits at all: Hypervisor.framework's in-kernel GIC handles both, and an idle vCPU waits inside
  `hv_vcpu_run`. The exits left are device MMIO (vcpu1: about 37,000 in 150 s from boot, bunched at I/O),
  and a CPU-bound vCPU makes almost none, so sampling at exits would see neither busy code nor
  the rate asked for. `profile_vm` instead forces every vCPU out together each round
  (`hv_vcpus_exit`, one call) and each samples itself at that exit; a kick that finds a vCPU just
  past a `wfi` is counted idle (all 40,854 kernel samples in `cpu_do_idle` of a first run were at
  the instruction after its `wfi`), and so is a round answered at a trapped WFI exit, where the PC
  is still on the `wfi` (#2141). At 1 kHz the time each sample held its vCPU out of the guest
  was 350 to 550 ns (0.04% of the vCPUs' time, emu's own count, which leaves out the exit and
  re-entry); `dd if=/dev/zero of=/dev/null` throughput, four runs each interleaved, was 2.19 s
  median without and 2.24 s with, inside its run-to-run spread (2.08 to 2.38 s). Smoke numbers
  from a spike on a busy host, not a quiet-host benchmark: not for the README or
  docs/comparison.md until the run in [Not yet measured](benchmarks-pending.md) (#2141) is a row.
- **Thread classes on the frame path (a hypothesis, not yet measured).** Every thread a frame
  crosses, the QoS class and timer tier each gets, and the plan for measuring frame gaps with and
  without a compile running: [research/frame-path-qos.md](research/frame-path-qos.md).
- **Frame trace: where a frame's time goes, per stage, in nanoseconds.** `emu -verbose` and the
  HUD show only the ends (fps, jank, a frame reaching `display.sock`). With
  `SIMEE_FRAME_TRACE=<prefix>` set, `emu` and the desktop each keep a ring of the last 4096 frames'
  stage times (host monotonic clock, `CLOCK_UPTIME_RAW` on macOS, comparable across processes;
  `sim_core::frame_trace`) and write `<prefix>-<process>-<pid>.jsonl` about once a second
  (`SIMEE_FRAME_TRACE_PERIOD_MS` changes that; tests use it). Off
  (the default) a mark is one load and a branch: 2.1 ns per call in a release build on a Linux
  x86_64 VM (`cargo test --release -p simee-core --test frame_trace_off -- --nocapture`; a debug
  build 24 ns); on, it is the clock read and a few atomic stores, with no allocation or lock.
  Frames are keyed by the number the emulator counts and the stream already carries, so the two
  files join with no wire change. The stages, in order: `post` (the guest's post noticed,
  `FrameStore`'s stamp), `woken` (the display server's stream thread woke), `paced` (its GCRA
  wait is over), `read_start`/`read_end` (the renderer readback or surface copy; absent when
  another reader already read that frame), `ring_write` (the frame is in the ring slot or socket
  buffer), `sent` (the announcement is on the socket) in `emu`; `recv` (the client took up the
  announcement), `ready` (its pixels copied out of the ring), `handed` (given to the toolkit's
  `Pixels`), `shown` (the window's view was built with the frame; a build is not a draw, so
  don't count frames by it) and `presented` (a main-window frame that drew it reached the
  display, from Rune's `on_frame_presented`, Metal's presented handler on macOS; stamped once, at
  the first presentation, #3858) in the desktop. After the frame count and the lane names, the report counts the
  frames reaching each stage, so `sent` against `handed` against `presented` says where frames went
  missing. To capture on the Mac:

  ```bash
  SIMEE_FRAME_TRACE=/tmp/ft emu -avd <name> &            # or: simee start <avd> with it exported
  SIMEE_FRAME_TRACE=/tmp/ft simee-desktop                # same prefix, the same boot
  # ... scroll something for 10 s, then stop both (the files are current to a second)
  cargo run --release -p simee-core --example frame_trace -- $(ls -t /tmp/ft-emu-*.jsonl | head -1) $(ls -t /tmp/ft-desktop-*.jsonl | head -1)
  ```

  Name one file per process, from the same run: frame numbers restart each boot, so the report
  refuses two `emu` files (or two `desktop` ones) rather than joining frames of different runs.
  Each `display.sock` stream stamps `woken` to `sent` on its own lane (a `lane` field in the
  file), so a second client (a recording, a WHIP publisher) doesn't overwrite the desktop's
  times; a stage that more than one stream stamped for a frame is left out of that frame's
  report, since the desktop's stages can't be matched to one of them. The desktop does the same
  on its side: each device's display connection takes a lane when it connects
  (`frame_trace::client_lane`, 1 up in connection order; a reconnect takes a new one) and stamps `recv` to `presented` on it, so
  two devices' frames with one number keep separate times. Joined whole, a desktop file with two
  devices leaves out the stages both stamped for a frame number; `Trace::only_lane` keeps one
  device's lane to join with its `emu` file. Past seven lanes in one process the lane numbers
  keep counting but the rings are shared (lane 8 with lane 1): clients sharing a ring evict each
  other's frames, and rarely a stage can land on the other's lane, so keep a trace to seven
  connections (reconnects count) per desktop process.

  The desktop also names each lane: when a connection takes its lane it writes
  `{"lane_name":N,"device":"<udid>"}` (`frame_trace::name_lane`, the device's AVD name or serial)
  into its file, and the report prints a `lane N: <device>` line for each. Files from before this
  have no such lines and parse as before. `--lane N` keeps one lane of the desktop's file (through
  `Trace::only_lane`; `emu`'s own stream lanes are left whole) and the report then names only that
  device:

  ```bash
  cargo run --release -p simee-core --example frame_trace -- --lane 2 /tmp/ft-emu-<pid>.jsonl $(ls -t /tmp/ft-desktop-*.jsonl | head -1)
  ```

  Name the one `emu` file of that lane's device: with two devices there are two, and the report
  refuses both. The file is named by the emulator's pid: take the pid of the emulator running
  the AVD the `lane N:` line names (for example from `ps`), since emu's own file doesn't carry
  its AVD yet. A `--lane` the desktop's file has no records for is an error.

  The report gives each interval between two stages a frame passed (n, p50/p90/p99/max in ns, its
  share of the end-to-end time, and the frames where that interval alone took over 16.7 ms), the
  end-to-end distribution, and for each stage the frames that reached it more than 16.7 ms after
  their post. Frames seen by one process only still give that process's intervals. The ring holds
  4096 frames (68 s at 60 fps): capture a short window. No number from it is published yet;
  `docs/benchmarks.md` gets rows when a quiet-host run on a Mac exists (this was built and tested
  on Linux, with no device).
- **GLES over the goldfish pipe (API 29–30): the renderer's own render channels.** These
  images' GLES encoder writes its stream to an `opengles` pipe per guest GL thread. The stock
  emulator serves that pipe from `libandroid-emu-shared` (`EmuglPipe`), not from the renderer
  library: `libgfxstream_backend` has no `opengles` service, and its exported
  `android_pipe_guest_*` API only reaches the services it registers (`GLProcessPipe`,
  `refcount`, adb), with no exported hook for host wakeups. What it does export is the class
  `EmuglPipe` sits on, `RenderChannelImpl` (constructor, `tryWrite`, `readBefore`,
  `waitUntilWritable`, `stop`, destructor): one channel is one render thread, and its two
  buffer queues take their own lock. emu constructs one per pipe
  (`crates/emu-gfxstream/src/channel.rs`), after checking the shape it relies on: the size
  `createRenderChannel` allocates, decoded from its code, and the vtable of what it built. Guest
  writes go into the channel from the vCPU (one copy into the channel's buffer); a reader thread
  per pipe sleeps in `readBefore` and hands replies to the pipe device, which wakes the guest.
  The alternatives were worse for a farm: virtio-gpu contexts with `PIPE_BUFFER` transfers
  (`VirtioGpuRenderThreadPipe`) read exactly the size asked, block for it, and must stay on the
  single thread that makes `stream_renderer_*` calls, so every guest process would wait on every
  other; loading `libandroid-emu-shared` would bring AppKit, Qt-era agents and the stock
  emulator's globals into emu. Like stock, each connection has its own render thread running in
  parallel; emu adds one sleeping thread per connection. `GLProcessPipe` tells the renderer when
  a guest process starts and exits (`FrameBuffer::createGraphicsProcessResources`,
  `cleanupProcGLObjects` on a cleanup thread), as the stock pipe does. The renderer offers these
  guests neither the virtio-gpu extensions (`VirtioGpuNext`, `VirtioGpuNativeSync`) nor shared
  host-memory slots: API 29's gralloc takes a shared slot for each color buffer update and fails
  on the large ones ("lockAndWriteDma: ERROR: No DMA context bound!"), so system_server's
  software-drawn windows never post and its watchdog restarts it; stock doesn't offer slots to
  these images either (its `HostComposition ext` line, 2026-11-26).

- **Over virtio-gpu, a guest process's number is the context its process pipe is on (#5285, #5288).**
  From API 33 on, the renderer frees the GL objects of owner N when virtio-gpu context N is
  destroyed. A guest process asks once for a number over a `GLProcessPipe`, and every thread sends
  that number with `rcSetPuid` as the owner of what it makes. On API 33 each thread that uses GL has
  a context of its own; the API 34 Automotive and API 35 images have one for the process.
  Google's renderers 37.2.13 and 37.3.10 answer with a count of their own from 1: when context 21
  went, the app numbered 21 lost its GL contexts and drew black. gfxstream since 3e2c11b7 (and
  simee's fork release) answers -1, which leaves each thread's own context as the owner: a context
  or surface made on a thread that had ended drew nothing on another thread, with no EGL error
  (API 33, 2026-12-25). `virtio::gpu` answers with the pipe's context instead. It belongs to the
  first thread of the process that used GL or Vulkan, and the guest keeps the pipe's buffer mapped, so it
  lasts until the process ends, also when that thread ends before.

- **API 29's first boot runs the host GLES on SwiftShader (#94).** On ANGLE's Metal backend a
  fresh API 29 `default` AVD (or `-wipe-data`) stops before the launcher: `sys.boot_completed`
  comes, then system_server's watchdog fires and restarts it, again and again (5 of 5 first
  boots, 2026-11-26; warm boots of the same AVD reach the launcher). A guest `glClear` on a user
  framebuffer (a 16x32 texture attached at `GL_COLOR_ATTACHMENT0`, no EGL surface current;
  lldb on the faulting render thread, 2026-11-26) reaches
  `rx::FramebufferMtl::clearWithLoadOpRenderPassNotStarted` with a color attachment whose Metal
  texture is gone (`EXC_BAD_ACCESS` at `0x38`). gfxstream's Mach exception handler
  (`MacSegvHandler`) answers a fault outside its registered ranges with success, so the thread
  re-runs the faulting load forever at 100% CPU while holding ANGLE's global lock, and every
  other render thread waits on that lock; the composer HAL and bootanimation then spin on their
  `O_NONBLOCK` `opengles` pipes (36.5M goldfish-pipe `CMD` writes in 40 s), a symptom. The fault
  is timing-dependent: with lldb attached from launch the same first boot reached the launcher
  (2 of 2), and the texture and framebuffer are the guest's Skia objects, which emu doesn't
  create or size, so emu has no input to change; the bug is in the SDK's ANGLE build
  (`fbf66f49c7cc`). Stock renders a headless first boot with `swangle` (ANGLE on SwiftShader)
  too. So emu runs ANGLE on SwiftShader for an API 29 image's first boot (no `userdata.img`
  yet, as stock tells a first boot) and on Metal afterwards; `-verbose` says so.
  `ANGLE_DEFAULT_PLATFORM` overrides it (`metal` reproduces the hang). Times to the launcher are
  in [benchmarks](benchmarks.md#api-29-gles-over-the-goldfish-pipe). API 30 `google_apis` and
  API 36 first-boot on Metal to the launcher.

- **API 29–30's reference RIL gets the stock modem's answers (#83).** These images' `rild`
  (the goldfish `libreference-ril`, over `qemud:gsm`) polls `AT+CREG?`, `AT+CGREG?` and
  `AT+CTEC?` and reads a fifth `+CREG` field as the voice radio technology, an Android
  `RIL_RadioTechnology`. emu answered as it answers the radio HAL, with TS 27.007's `<AcT>`
  (`7`, E-UTRAN), which the RIL read as `EVDO_0`: the phone switched to CDMA, the next GPRS
  report switched it back, and the device idled at 149–156% of a host core with
  `com.android.phone` and `system_server` busy. Once a guest opens `qemud:gsm`, the modem answers
  in stock's formats (`crates/emu-vmm/src/modem/mod.rs`): `+CREG` without a technology,
  `+CGREG`/`+CEREG` with the Android one in hex (LTE `000e`), and `+CTEC` with technology
  indices (emu's own values, not stock's GSM-only ones). Idle CPU fell to 2.9% and 2.1% of a core (stock: 5.4% and 3.7%;
  [benchmarks](benchmarks.md#api-29-and-30-first-boots-and-idle-host-cpu)).

- **In-kernel GICv3.** The stock board emulates a GICv2 in userspace. Here interrupt
  acknowledge, EOI and the virtual timer never leave the guest, and an idle vCPU parks inside
  the framework (zero WFI exits in practice).
- **No kick on interrupt (macOS 26 and later).** An earlier macOS left a vCPU idling inside the framework asleep
  until its own timer fired when a device raised an SPI, and kicking vCPUs out of
  `hv_vcpu_run` after raising one cut first-boot `/data` encryption from 22 s to 8 s. On macOS
  26.6 `hv_gic_set_spi` alone wakes the target, as other VMMs on macOS 26 found, and the kicks
  only cost exits. The guest routes every SPI to vCPU0 (Android has no irqbalance), so each
  device completion cost vCPU0 an InterruptStatus read, an InterruptACK write and a kick, and
  the kicks were 28% of its guest entries. A/B on an API 36 phone (720×1280, 4 vCPUs), M3 Max,
  macOS 26.6.2, 2026-11-26, interleaved, `scripts/android-bench.sh`, median boot to
  `sys.boot_completed` (runs), targeted kicks → none. The first-boot row is the runs at a 1-minute
  load of 7.7 to 8.1 on 16 CPUs; an earlier set at load 9.5 to 20 had starved runs in it and is
  not used. The warm row was measured at load 9.6 to 13.2.

  | Boot | Targeted kicks | No kicks | vCPU0 guest entries at boot | emu CPU-s at boot |
  | --- | --- | --- | --- | --- |
  | First (`-wipe-data`: format, `/data` encryption, dexopt) | 11.4 s (11.4, 11.5, 11.4) | 11.6 s (11.8, 11.4) | 348k → 257k | 21.7 → 22.1 |
  | Warm | 4.2 s (4.7, 3.5, 3.6, 3.9, 4.6, 4.4) | 3.7 s (3.7, 3.7, 3.7, 3.7, 5.2, 4.8) | 59.7k → 41.4k | 9.3 → 8.7 |

  First boot is a tie: no kicks is 0.2 s slower on a median of two, inside the spread, with a
  quarter fewer vCPU0 guest entries. Owed: a third low-load `none` run and more of both (the host
  load climbed past 14 during the rest of the rerun, and those boots, 12.6 to 22.8 s, are not
  published). The warm-boot, vCPU0-entry and jank rows are what the default rests on. The
  default is chosen from the macOS version (`Mode::default_for_macos`): `none` on 26 and later,
  `targeted` below 26 and when the version can't be read, because the 22 s to 8 s stall was
  seen on an earlier macOS and nothing here measured those.

  Without kicks vCPU0 had 1 canceled exit per boot instead of about 16k (warm) or 100k (first).
  Launcher swipes (`scripts/android-jank.sh`, a minute after boot, 2 boots per arm, 3 runs
  each, interleaved, host load 5 to 11) didn't move: janky frames median 0.4% with kicks and 0.2%
  without, p90 5 ms in both, emu 28% and 25% of a core. (At host load 16 to 54 both arms were
  janky, 2–66%, in step with the load, not the arm.) No boot or frame got slower, so `none` is
  the default; `EMU_VCPU_WAKE=targeted` brings the targeted
  kicks back (only the SPI's `GICD_IROUTER` target, only while it is in the guest, once per
  entry; `crates/emu-vmm/src/wake.rs`) and `EMU_VCPU_WAKE=all` the old kick-everyone. Moving
  SPIs off vCPU0 or suppressing more notifications would not pay yet: the MMIO handlers took
  0.15 s of vCPU0's 20.7 s over a boot and 15 s of use (`EMU_EXIT_PROFILE=1`), and blk requests
  arrive one at a time, so each is one QueueNotify and one interrupt with or without event-idx.
  Checked again for #1650 (API 36 `google_apis`, 4 vCPUs, 2026-12-06; smoke on a host at load
  36 to 124, not a benchmark). The guest leaves every SPI's mask at `f` and the GICv3 driver
  picks the first CPU, so all of them land on CPU0; the stock emulator on the same AVD does the
  same, MSI-X queues included, so spreading would exceed stock rather than match it. The
  in-kernel GIC honors a changed route: as root, writing `/proc/irq/<n>/smp_affinity` for
  gpu, vsock and blk moved their SPIs to CPUs 1 to 3. Interleaved, 2 runs per arm, 20 s of
  Settings swipes and 15 s of `screenrecord`: CPU0's `/proc/stat` irq time was about 20 ticks
  (USER_HZ) against 8 or 9 on the others, and spreading moved those extra ticks to CPU1 (gpu)
  instead of removing them; `scripts/android-jank.sh` swung 5% to 51% janky with the host load,
  not with the arm. No change: spreading from the VMM would mean rewriting `GICD_IROUTER`
  behind the guest's back, so `effective_affinity` would lie and a CPU the guest takes offline
  could keep receiving interrupts it believes are on CPU0; worth it only with a measured win.
- **Where a boot's host time goes** (same phone, `sample <pid> 5` during boot and during
  `scripts/android-jank.sh`, 2026-11-26). Nearly all of emu's CPU is the guest running inside
  `hv_trap`; VMM code (MMIO handlers, `preadv`/`pwritev`, the wake bookkeeping) was under 2% of
  the samples. Ranked by what a user waits for:
  1. *The renderer's Metal shader compiles.* With Metal's cache warm the init takes 0.33 s;
     cold it took 4.5 and 5.1 s (2 of 20 launches that day), and the boot waits for it. Mostly
     ANGLE's own Metal shader library, which a renderer without GL no longer compiles (host
     ANGLE on SwiftShader, cold 1.5 s), and why it went cold: "Renderer init and Metal's shader
     cache" below.
  2. *The renderer's ring polling.* gfxstream's render threads yield-spin on the
     address-space-graphics ring (`RingStream::readRaw` → `cthread_yield`) while the guest
     draws. Measured again after the Vulkan-only renderer: about 1% of a core; see "Ring
     polling" below.
  3. *Interrupt round trips on vCPU0*, now without the kicks (above): three exits per block
     request, 0.15 s of handler time per 20 s.
  4. *Teardown.* A stop takes 0.2–0.6 s; releasing the userdata disk took 0.3 s once (its
     worker's last writes). `-verbose` prints every teardown step over 250 ms, and a stop that
     overruns 5 s says which step it was waiting for and prints the exit counts before exiting.
     That limit is a signal's. Any other stop (console `kill`, `-quit-after-boot`, the guest's
     power-off, reset or fault) gives each step 10 s, then does the same and exits 1 (#5170). A
     disk's release, which writes out what the guest wrote, has no limit there and comes before
     the other devices'; nor do emu's own last writes once the machine is down.
     Once the machine is down, emu flushes stdout, stderr and `console.log`, drops the
     running-instance advertisement and the display socket, then calls `_exit` with the same code
     (#829): the renderer's C++ static destructors no longer run beside threads the guest started
     in it. It moved no time: SIGINT to process gone took 140, 162 and 162 ms before (median
     162) and 140, 170 and 179 ms after (median 170), on an API 36 google_apis phone 20 s after
     `sys.boot_completed` (M3 Max, 2026-11-29, host load 17 to 27, no quiet gate, so not a
     `docs/benchmarks.md` row). Console `kill` and the guest's power-off still exit 0, SIGINT
     130, and none left the advertisement or `display.sock` behind.
- **Teardown on a loaded host (#838): no stop came near 5 s.** Loaded-host smoke numbers, not a
  `docs/benchmarks.md` row (no quiet gate): an API 35 google_apis phone (a throwaway AVD), the
  release `emu -verbose`, stopped 5 s after `sys.boot_completed` with `kill -INT <pid>` or
  `adb -s emulator-<port> emu kill`; M3 Max, 16 CPUs, macOS 26.6, 2026-11-30, with other lanes'
  devices and builds running. A watcher polling every 2 ms (`kill -0 <pid>`, the
  `pid_<pid>.ini` advertisement, `<avd>/simee/display.sock`) timed the stop to each one gone,
  and emu's stderr was timestamped line by line.

  | Host | Stop | Runs | Signal to process gone: min / median / max | 1-min load |
  |---|---|---|---|---|
  | quiet | SIGINT | 8 | 0.128 / 0.147 / 0.158 s | 4.5–7.4 |
  | quiet | console `kill` | 8 | 0.139 / 0.146 / 0.163 s | 5.2–7.2 |
  | 48 CPU spinners and other lanes | SIGINT | 6 | 0.136 / 0.152 / 0.182 s | 20–36 |
  | 48 CPU spinners and other lanes | console `kill` | 6 | 0.146 / 0.165 / 0.196 s | 25–36 |

  Where it goes: about 0.1 s from the signal to the machine down (vCPU joins, device release,
  VM and RAM; no step over 250 ms, so `-verbose` printed none), about 1 ms to flush the logs and
  remove the advertisement and `display.sock`, then 30–40 ms inside `_exit` (the kernel tearing
  the process down). The logcat drain (#964) never waited and no run dropped logcat bytes. No
  run went over 2 s, so there was no slow teardown to `sample`. An earlier 8 timed with a slow
  shell poll (two Python starts per poll) read 0.34–1.46 s at load 9–38, but each saw the
  advertisement, the socket and the process go in the same poll, and in the one with stderr
  timestamps (1.46 s) the machine was down at 0.16 s: that tail is the poll, not emu. The 5 s
  overrun #33 saw (1 stop in 18, during a farm benchmark) did not reproduce in 36 stops.
  `-verbose` now also marks the orderly exit's own steps (flushing the logs, removing the
  advertisement, removing the display socket), so a slow one is printed by name, and a stop
  that overruns names it.
- **Guest flushes reach the drive once a device's first boot is over (`-disk-cache auto`, #3273).** A first
  boot syncs thousands of files that a second try would write again, so its flushes end in the host's
  memory. Its disks have names of their own until Android reports boot completed
  (`.userdata.img.first-boot`, `apps/emu/src/first_boot.rs`). Then, while the guest runs on, flushes
  start to reach the drive, everything written so far is synced, and the disks get their names, the
  user data first. A power cut before that leaves no device, and the next start runs the first boot
  again; one after it leaves a whole one. `-disk-cache fsync` flushes from the start, and `unsafe`
  never: the disks sync when the machine stops. An `emu` crash loses nothing the guest had written in
  any mode, during a first boot too, as the host's memory outlives it. Without KVM
  it is the same on simee's own CPU.
- **A flush on macOS is `F_BARRIERFSYNC`.** Plain `fsync` leaves the drive free to write in any order,
  and `F_FULLFSYNC` (`std`'s `sync_all`) empties the drive's cache each time, which made a first boot
  take minutes. A barrier keeps the order, which is what a guest's journal needs. What was synced in
  the last moments can still be in the drive's cache when the power goes. Power cuts were tested on
  Linux (`scripts/ci/hard-kill.sh`) and on a Mac (`scripts/mac-power-cut.sh`): there the device goes on from a clone of its disk's image made in
  one moment, without what macOS held in memory. That can't show what a drive's own cache loses, so no test covers it.
- **What `-disk-cache auto` costs.** Boots take about as long as with `unsafe`. Large
  writes on Linux wait for the drive: an install, push or copy of a gigabyte can take a few times as long on a slow one, and hardly
  longer on a fast one. Making a device from its image's golden doesn't wait for the drive on Linux: its next start
  puts the copy there while it boots, and makes it again from the golden if the host stopped before that (#5786). On a Mac the difference was
  small. This comes from shared machines and a Mac in use, so [benchmarks.md](benchmarks.md) has no row for it yet.
- **To go back,** start `emu` with `-disk-cache unsafe`, or set `SIMEE_DISK_CACHE=unsafe` for every device simee boots. An existing
  device can change at any start. What a power cut then takes is in [farm.md](farm.md#with-no-notice).
- **Zero-copy disk I/O.** `pread`/`pwrite` go straight between the image and guest RAM, one
  worker thread per disk, so the vCPU that kicked a queue goes back to the guest at once.
- **One syscall per block request, no kicks while draining.** Linux sends a 128 KiB request as
  one indirect table of up to 32 scattered pages; virtio-blk issued a `pread`/`pwrite` per page.
  Now a request is one `preadv`/`pwritev` (guest-adjacent pages merged, at most 1024 iovecs a
  call), an ephemeral disk checks its overlay once per request, and a whole-chunk write to an
  ephemeral disk no longer reads the base chunk it replaces. In-process A/B medians on a loaded
  Mac (`cargo test --release -p simee-emu-vmm disk_vectored_vs_per_segment -- --ignored`), per
  request: persistent read 20 → 7.2 µs, persistent write 62 → 9.9 µs, ephemeral read 20 → 7.5
  µs; the skipped base read takes ephemeral writes to fresh chunks from 16 to 10.5 µs. The
  worker turns notifications off while it drains and back on with a recheck (QEMU's
  `virtio_queue_set_notification`; publish `avail_event`, full barrier, reread `avail.idx`), so
  a guest that publishes while a request is being served doesn't kick. With a driver thread
  racing the worker (`blk_kicks_while_draining`), kicks per request at queue depth 2 went from
  1.0 to 0.001 with event-idx, and at every depth ≥ 2 from 1.0 to under 0.005 without it; at
  depth ≥ 4 with event-idx the old code already rarely kicked. Each saved kick is an MMIO exit
  on a real guest. Popping a 34-entry indirect chain into a reused `Chain`, with the table read
  in one copy, takes 82 ns instead of about 400 (`queue_pop_indirect`).
- **Sparse, lazily committed memory.** Guest RAM is an untouched anonymous mapping and the
  userdata image is a sparse file.
- **Discard punches holes.** virtio-blk `DISCARD`/`WRITE_ZEROES` become `F_PUNCHHOLE` on
  persistent images (an in-memory zeroed-range set on ephemeral ones), so space the guest frees
  goes back to the host: with `/data` mounted `-o discard`, writing then deleting 512 MiB grew
  the image by 525 MB and shrank it by 524 MB. A whole-disk FITRIM takes 90 ms. `/data` sits on
  dm-default-key metadata encryption, which passes discard through but not write-zeroes, and
  zeroes it writes land as ciphertext. So discard is the only way to free space, and a fresh
  first boot (about 610 MB allocated) has only about 2 MB left to trim.
- **AVD disks are copy-on-write clones (#203).** Every disk an AVD is made from (a golden's,
  `-clone-avd`'s, `boot.prop`) goes through one helper, `emu_avd::clone::clone_file`:
  `clonefile(2)` on APFS, `FICLONE` on Linux file systems with reflinks, else a copy of only the
  data extents (`SEEK_DATA`/`SEEK_HOLE`), keeping the source's mode and extended attributes. On
  one APFS volume it was already a clone (`std::fs::copy` tries `fclonefileat` first):
  `-clone-avd` of an AVD with a 6 GiB userdata takes 11 ms and no disk before and after, and
  `-create-avd ... -no-golden` 11 ms and 20 KiB (only the ini files; median of 5, M3 Max, macOS
  26.6.2, 2026-11-27, host load about 7). What changed is the fallback: from an AVD whose disks
  are on another APFS volume (`EXDEV`; a 6 GiB userdata holding 1 GiB of data), `std::fs::copy`'s
  `fcopyfile` filled the holes, 2.97 s and 6.1 GiB per clone; the extent copy takes 0.57 s and
  1.0 GiB (median of 5, same host and day).
  The key is the one disk written at boot, so `emu_avd::clone::clone_file_atomic` copies
  `encryptionkey.img` under `.encryptionkey.img.partial` and renames it into place: a kill mid-copy
  leaves no half-written key at the final name. A symlink at that path, dangling or not, is
  refused with an error naming it (the old `std::fs::copy` wrote through it). The tests run the
  real `FICLONE` where the file system has it; `SIMEE_REFLINK_DIR=<dir on Btrfs or XFS>` points
  them at one (a loop-mounted `mkfs.xfs -m reflink=1` image works).
- **Screenshots: fast PNG, no re-encode, no needless copies.** Automation takes a screenshot
  after nearly every step. On a 2480×1740 screen (`cargo run --release -p simee-core --example
  frame_bench`), PNG encoding at the `png` crate's default level took 74 ms and BGRA→RGBA
  conversion 11 ms; `Fast` (fdeflate) encodes in 11.5 ms for a file 1.7× larger, and a conversion
  loop per pixel format (no per-pixel `match`) takes 7.8 ms: 86 → 19 ms. The API passes the
  emulator's PNG straight through (with `path`, emu writes the file itself) instead of decoding
  and re-encoding it. A smaller or JPEG screenshot is made by emu too: the console's `screenshot <path>
  jpeg scale=0.5 80` (`png`, `jpeg`, or `hash`, 16 digits in place of a picture; `full`, `scale=` or `max=`; the quality) resizes and encodes the
  capture emu holds, so no pixels go to another process (#5152). The display socket's frame loop no longer clones the whole frame just
  to read its size. The display socket's per-frame downscale (a box filter) went from 22.7 to
  7.2 ms at factor 2 (16.4 to 7.5 ms at 3): const-generic kernels for factors 2–4 and division by
  a reciprocal, identical output.
- **The frame path: no copy per post, one readback per frame, a shared-memory ring.** The path
  is described in [the display design](design/desktop-and-display.md#frame-path-built). Stage by
  stage for the desktop's stream (`hello 1080`) on a 4-core Linux VM (memcpy 5.4 GB/s), medians,
  tablet 2480×1740 / phone 1080×2400:

  | Stage | Before | After | Benchmark (`--ignored --nocapture`) |
  | --- | --- | --- | --- |
  | Post callback (renderer thread) | 3.9 / 1.6 ms copy | 0.0002 ms (size only) | `cargo test --release -p simee-emu-vmm present_cost` |
  | Readback | per stream and per screenshot: Vulkan → CPU → GL → CPU under the FrameBuffer lock | once per frame, shared by streams and screenshots (a full-size ring stream reads straight into its slot): Vulkan → CPU | needs a Mac (below) |
  | Scale (/3 / /1) | 8.0 ms / 1.8 ms copy | 2.0 ms (2.8 on one thread) / none | `cargo test --release -p simee-core downscale_cost` |
  | Emulator → socket (1.9 / 10.4 MB) | 0.86 / 3.7 ms of writes | a 32-byte notice | `cargo test --release -p simee-emu transport_cost` |
  | Emulator CPU per frame besides the readback | ≈12.8 / ≈7.1 ms | ≈2.0 / ≈0 ms | sum of the above |
  | Post → client holds the pixels | — | 8.1–9.0 / 8.0–8.8 ms (ring), 7.8–10.3 / 8.5–9.3 ms (socket), across runs | `CASE=2480,1080,true cargo test --release -p simee-emu frame_path_latency` |

  End to end the ring and the socket tie on this VM: the latency is mostly two memory-bound
  copies, the stand-in readback (a memcpy of the frame) and the client's copy into the buffer it
  hands to `Pixels` (its `pread` costs what a socket read did). What the ring removes is the
  emulator's work: no payload writes, and frames are scaled (or read back) straight into shared
  memory. A new ring is written out in full when it's made (so a full disk is an error rather than a
  `SIGBUS`), which costs its first frames 20–60 ms here, once per ring. Frames scale on one thread below 16 MiB of input and in up to 4
  bands above: two threads were slower than one on this VM (likely SMT siblings), four faster.
  A ring is POSIX shared memory (`/simee-<pid>-<n>`, #1652), so its dirty pages have no file to
  be written back to; where `shm_open` fails it is a file in `<avd>/simee/` as before. It is made
  once for the screen's whole size (width × height, which every turn and every fold posture of
  it fits within), so a rotation or fold reuses it instead of paying the write-out (#1653); only a
  screen that grows past it gets a new ring. The macOS disk-write and first-frame-after-rotation
  measurements are still owed (`docs/benchmarks.md`, "Not yet measured"). With a GL backend the direct Vulkan
  readback is checked against the GL one on its first 3 frames and turned off if they differ
  (`EMU_READBACK=gl` turns it off outright); a Vulkan-only renderer has only the direct one.
- **Vulkan-only renderer.** With a GL backend, gfxstream gives every color buffer a GL texture
  beside its Vulkan image, and after each guest queue submit copies the image into it on the CPU:
  a Vulkan readback, then `glTexSubImage2D`, which Apple's driver retiles on the CPU
  (`agxsTwiddleAddressCommon` was a fifth of a core in `sample` while a tablet animated). Two
  full-frame copies per frame, so the cost grows with the screen: 16 MB each on a 2560×1600
  tablet, whose launcher missed 9.5% of its frames with GL (the "emu with GL" row in
  [benchmarks](benchmarks.md#frame-pacing); an earlier 37% reading is not in a table, #3270). The guest's GLES runs on ANGLE over its own
  Vulkan, so nothing reads the GL side, and emu starts the renderer without GL (gfxstream's
  `GuestVulkanOnly`): no GL texture, no copy. Frame pacing then beat stock's
  on the phone and the tablet, though stock most likely drew on the CPU in that run
  ([benchmarks](benchmarks.md#frame-pacing), #5426). Two things change with it. gfxstream's post
  callback needs GL (registering it and every post read back through GL), so a `PostTicker`
  stands in: each renderer fence pokes it, and while they come it marks a new frame for the
  display store at most every 16 ms, and for 50 ms after the last, which covers the post the
  renderer's post worker makes after the composer's fence; a quiet guest costs nothing. And host
  frames are read only by the direct Vulkan readback, so emu chooses Vulkan-only only when the
  renderer build has it. `EMU_GUEST_EGL=emulation`, `EMU_GL_COMPOSITION`, `EMU_RENDERER_GL=1`
  and `EMU_READBACK=gl` keep GL, and with it they switch a guest on ANGLE to GL composition too
  (#2093; `EMU_VULKAN_COMPOSITION=1` composes with Vulkan anyway). Host screenshots matched the guest's `screencap` on every form factor, the stream ran
  40 fps at full tablet size during swipes (GL: 24–33), and the AutoMobile harness gave the same
  results under both on phone, tablet, foldable, watch, TV, car, XR headset and glasses.
- **A turned device: frames and touches follow the guest's display rotation, turned where it's
  cheapest, never when upright.** The panel never turns; a guest that rotates draws its turned
  layout sideways into the same scanout. Whether it rotates is the guest's call: with
  auto-rotate off, with a portrait-locked app (a phone's launcher) and when a phone is turned
  upside down (it refuses 180°, staying in landscape) the accelerometer turns and the display
  doesn't, and a device lying flat turns nothing. So emu turns frames and touches by the
  rotation the guest reports, not by the accelerometer: each rotation is logged at info, as
  `WindowManager: Display id=0 rotation changed to N` (API 36 and later) and as
  `ActivityTaskManager: Config changes=... mDisplayRotation=ROTATION_N` (API 33 and later), or
  `mRotation=ROTATION_N` in the same line where `mDisplayRotation` isn't (API 31 and 32; checked
  under simee on API 31, 33, 34 and 36, 2026-11-26; on API 33 with auto-rotate on (`simee rotate`) and off (`wm user-rotation`; `simee rotate` left the locked guest upright), `simee screenshot` matched `adb screencap` in each turn, console `rotation` reported it and a `simee tap` at a uiautomator element's center opened it), and emu asks the guest's `goldfish-logcat` for
  those two tags at info (`androidboot.logcat`, beside whatever `-logcat` asks for, which still
  sees only its own lines) and reads them off the logcat console as they arrive
  (`sim_core::rotation::guest_rotation`, only under those two tags, so an app logging the same
  words turns nothing; no polling and no adb). The reader runs inline on the console worker,
  before the spool that feeds `-logcat`'s output (a utility-priority thread that drops chunks
  when it falls behind), so a slow or verbose `-logcat` never loses a rotation line. It is
  still a log: a rotation reaches emu a few milliseconds after the guest relayouts, so a tap at
  bounds read from the turned layout and sent in that window maps with the old turn; a caller
  that rotates then taps should read `rotation` (the console, or `simee screen`) until it shows
  the new turn. `simee rotate` (the API's `rotate`, the desktop's Rotate) reads the guest's
  `dumpsys window displays` over adb before the turn (at most 1 s) and after it, for up to 3 s
  in all: it returns the
  rotation the guest turned to, or says why it stayed ("the guest stayed upright: the app in
  front (`<package>`) doesn't rotate", auto-rotate off, an app kept to landscape or portrait, or
  a turn upside down; `sim_core::window`), which the desktop shows in its status line. It stops
  after one read only when the guest can't turn: the app pins its orientation (portrait,
  landscape, nosensor, their reverses, locked), or auto-rotate is off and the app doesn't ask for
  the sensor over it (sensor, full sensor, sensor landscape and portrait do, as AOSP's
  `DisplayRotation.rotationForOrientation` reads them); any other state is read until it turns
  or the 3 s are over (so a locked guest whose app's orientation can't be read polls the full 3 s: with it unknown, the guest may still turn). It reads display 0, the `Display:` section whose `mDisplayId=0`, wherever the guest dumps it. The two tags add little log: on an API 36 phone (720x1280, 2026-11-26, this Mac at load 19 to 62), 4.3 KB in 17 lines from boot to boot complete, nothing in 2 minutes idle, and 11.4 KB in 50 lines over four rotations and five Settings launches (2 rotation lines each), against 1.9 MB in 10,385 lines that the guest logged under all tags in the same window (`adb logcat -d -s WindowManager:I ActivityTaskManager:I`; one run, not a benchmark). API 29 and 30 aren't followed: their filter
  goes through `qemu.cmdline`, at most 91 bytes, which the two tags would overflow, so emu
  leaves it as the user's and `rotation` says `unknown` there (frames and touches stay as the
  panel lies). Phones, tablets and foldables follow it; TVs, cars, watches and XR headsets and
  glasses never turn (`sim_core::rotation::turns`). A guest reset starts upright again. Screenshots,
  frames, the API's `screen`, `tap`, `swipe`, `touch`, `stylus` and the console's `touch` and
  `pen` are then all in one space, the guest's layout: what `adb screencap` and uiautomator's
  bounds are in, in every case above (the console's `rotation` says how far it is turned).
  Stock differs here: its window and its gRPC and `screenrecord` screenshots follow the
  accelerometer's coarse orientation, so with auto-rotate off or after a phone's 180° they show
  the guest's layout sideways while `adb screencap` doesn't (checked on 37.2.13). The readback is a renderer copy into host memory with no turn of its
  own, so the turn happens after it, once per frame, and only for readers that need it: the
  desktop sends `rotates` and gets frames as the panel lies with an `EMUO` record saying how far
  to turn them, and Rune turns the picture as it draws (a GPU transform; no CPU turn anywhere);
  screenshots and other stream clients get the frame turned upright, from a turned copy the
  store makes once per frame and shares (1.2–1.4 ms for 1080×2400, 1.6–1.9 ms for 2560×1600 on
  this Mac, 32-pixel tiles: `cargo test --release -p simee-core rotate_cost -- --ignored
  --nocapture`), which goes with the other buffers when nobody reads. Upright, readers get the
  capture itself and a full-size ring stream still reads straight into its slot; a unit test
  pins that no turned buffer is made. Touches on the display socket and the console's `touch`
  and `pen` are in the upright screen's (the guest layout's) pixels; emu maps each onto the panel pixel shown there
  (and a folded foldable's view origin), which is what the touch screen, fixed to the panel,
  reports. Stock's gRPC touches, by contrast, stay in panel pixels when turned (checked on
  37.2.13: a `sendTouch` at 300,900 on a turned phone reached the guest as panel 300,900).
- **Gboard's blank keyboard: the UI draws with Skia on Vulkan, as stock's does.** On MoltenVK
  Gboard's keyboard was one flat panel: its buffer came out fully transparent (guest `screencap`
  and host frame alike), on 3 of 3 boots; on KosmicKrisp it drew. emu ran every app's HWUI as
  Skia GL on ANGLE on the guest's Vulkan, and that stack on MoltenVK loses Gboard's drawing.
  Stock 37.2.13 with `-gpu host` drew it, but there the guest's GLES is the `emulation` encoder,
  not ANGLE, so it was not the same stack. Stock with `-feature GuestAngle` (emu's stack) draws it
  too, and its `/proc/bootconfig` showed why: on an API 36 image a `GuestAngle` guest gets
  `androidboot.debug.hwui.renderer=skiavk`, `androidboot.debug.renderengine.backend=skiavkthreaded`
  and `androidboot.hardware.angle_feature_overrides_disabled=exposeN*`, and the renderer runs with
  `VulkanVirtualQueue`, without which HWUI on Vulkan aborts every app (`VulkanManager::initialize`
  asserts its queue family has two queues). Only images that advertise `VulkanVirtualQueue` (API
  36 and newer) take that: API 34 and 35 map `ro.boot.debug.hwui.renderer` but not RenderEngine's
  backend (35 hard-codes `skiaglthreaded`), and on google-xr 34, which enables `GuestAngle` but
  not `VulkanVirtualQueue`, stock gives `hwui.renderer=skiagl` and the `exposeN*` overrides and
  leaves RenderEngine alone. emu now passes the same per image, so on API 36 and newer apps
  draw with Skia on Vulkan and only apps' own GLES goes through ANGLE (SurfaceFlinger's
  RenderEngine is `skiavkthreaded` as stock's, except on the android-37.0 r6 build: see
  "Glasses Core's BGRA buffers abort SurfaceFlinger on Vulkan" below); API 35
  phones and Automotive (neither feature) keep Skia GL on ANGLE, and there the bug remains. API
  34 images without `GuestAngle` now take the GLES encoder, as stock does, since their own ANGLE
  draws a black screen on this host (#1290, docs/research/api34-moltenvk.md), and so do
  `ai-glasses` images, whose ANGLE can't draw the phone's decoded stream (#1519); before that, on an
  API 34 phone, Gboard's keyboard and the Settings search page behind it came out blank (one boot). In the recorded A/B on an API
  36 phone (consecutive boots at host load 5), the build before stayed blank on 2 of 2 boots and
  this one drew Gboard on 2 of 2 (`Pipeline=Skia (Vulkan)`), guest `screencap` and host
  screenshot alike. Launcher frame pacing didn't move: `scripts/android-jank.sh` on that
  1080×2400 phone, 3 runs per boot, janky frames median 0% before and after, p90 5 ms, emu 21% →
  22% of a core. A second pair ran while other work loaded the host to 21–37; both arms were
  janky (1–20%) at different loads, so it isn't compared.
- **Glasses Core's BGRA buffers abort SurfaceFlinger on Vulkan on one build, so RenderEngine stays Skia GL there (#1476, #2232).** With
  stock's `skiavkthreaded`, an API 37 phone's SurfaceFlinger aborted ("Failed to create a valid
  texture. [24,24] ... format:5", in `GaneshBackendTexture` from
  `mapExternalTextureBuffer`) as soon as Glasses Core streamed to paired glasses, and again
  after every restart. Format 5 is `AHARDWAREBUFFER_FORMAT_B8G8R8A8_UNORM`, an input buffer.
  Skia's Vulkan import has no BGRA entry, so it imports the buffer by its external format; the
  image's guest Vulkan driver (`vulkan.ranchu.so`) reports that as `AR24`
  (`format 44, externalFormat 0x34325241`) and then refuses `vkCreateImage` with it
  (`VK_ERROR_VALIDATION_FAILED_EXT`, in the guest: its fourcc table lacks `AR24`; current Mesa
  gfxstream has it). A probe that does Skia's import steps in the guest: BGRA by external
  format fails at `vkCreateImage`; BGRA as `VK_FORMAT_B8G8R8A8_UNORM`, and RGBA either way,
  import (2026-12-01). Nothing reaches the host, so the renderer can't fix it. The image's own
  default, `skiaglthreaded`, imports the buffer through ANGLE: with it set on the same phone,
  SurfaceFlinger ran through 2.5 minutes of streaming with no abort. HWUI stays on Vulkan (the
  Gboard fix above is HWUI's). Stock with `-feature GuestAngle` gives the same driver
  `skiavkthreaded` (not run with glasses); stock's default on macOS (no `GuestAngle`) keeps
  `skiaglthreaded`. Not every BGRA buffer takes the external-format path: a test app
  (a NativeActivity posting 24×24 format-5 `AHardwareBuffer`s, CPU- or GPU-usage, through
  `ASurfaceTransaction`) composited on the same API 37 phone under `skiavkthreaded`, client
  composition forced, with no abort (2026-12-01), so what sets Glasses Core's buffer apart is
  not yet known.

  Confirmed in the image, not emu (2026-12-06, release emu and stock 37.2.13, this Mac). The
  phone above was android-37.0 `google_apis` **r6**, the last 37.0 revision tagged
  `ai_glasses_compatible`; the repository now publishes r8, which carries neither the tag nor the
  Glasses apps, and the only phone images tagged `ai_glasses_compatible` are the
  `android-canary-*` `google_apis_ps16k` ones. A guest probe doing Skia's import of a 24×24
  `AHardwareBuffer` (`vkGetAndroidHardwareBufferPropertiesANDROID`, then `vkCreateImage` with
  `VK_FORMAT_UNDEFINED` and `VkExternalFormatANDROID`): format 5 reports `format 44, externalFormat
  AR24` on every image, but `vkCreateImage` by external format gives
  `VK_ERROR_VALIDATION_FAILED_EXT` on r6 (fingerprint `CE2A.260420.019`) under emu and under stock
  with `-feature GuestAngle` alike, and succeeds on r8 (`CE2A.260420.051.A3`) and on
  `canary-20261104` r18 under emu; RGBA (format 1, `AB24`) imports on all three. API 36
  `google_apis` reports no external format for BGRA at all (`vkCreateImage` gives
  `VK_ERROR_INITIALIZATION_FAILED`). The abort itself, with SurfaceFlinger restarted on
  `skiavkthreaded` (`setprop debug.renderengine.backend skiavkthreaded; stop; start`) and the
  glasses woken every 15 s: r6 on emu aborted 12 times in 2.5 minutes (tombstone: `abort` from
  `GaneshBackendTexture::GaneshBackendTexture` ← `SkiaRenderEngine::mapExternalTextureBuffer`,
  "Failed to create a valid texture. ... [24,24] ... format:5"), and ran 3 minutes with no abort on
  `skiaglthreaded`; `canary-20261104` on emu streamed 2.5 minutes on `skiavkthreaded` with one
  SurfaceFlinger PID and the glasses showing the phone's clock. Stock with `-feature GuestAngle`
  gives r6 `skiavkthreaded` by itself, but in that run (headless, its host Vulkan llvmpipe) the
  Glasses app bonded and then failed "WORKER_GLASSES_CORE_CONNECTION_FAILED" (ERR_PAIRING P1001),
  so Glasses Core never streamed there; the probe, which needs no glasses, fails the same way on it.

  So emu gives `skiaglthreaded` only to that build, keyed on `build.prop`'s `ro.build.id`
  (`CE2A.260420.019`, android-37.0 `google_apis` r6), and every other image that advertises
  `VulkanVirtualQueue` stock's `skiavkthreaded` (#2232), because Skia GL was the slower
  SurfaceFlinger. Measured 2026-12-07 on this Mac (Mac15,9, macOS 26.6.2, release emu) on one
  720×1280 AVD of android-37.0 `google_apis` (`CE2A.260420.051.A3`, `Pkg.Revision` 7), the arms
  differing only in RenderEngine (the GL arm a clone of the image whose `build.prop` names r6's
  build), alternated cold boots after one discarded first boot, 4 runs each, 60 s settle, then
  10 s of up and down swipes in Settings. The host was not quiet (1-minute load 18–43 at each
  start on 16 cores, one GL run rising to 99), so this decides the design and is not a
  published row:

  | median of 4 | `skiaglthreaded` | `skiavkthreaded` |
  |---|---|---|
  | boot to `sys.boot_completed` | 12.4 s | 8.2 s |
  | frames posted to the host in the 10 s (`frames stats 10`) | 315 | 557 |
  | frame interval p95 (same) | 50.0 ms | 19.3 ms |
  | Settings frames (`dumpsys gfxinfo`) | 307 | 569 |
  | Settings janky frames | 15.7% | 0.7% |
  | emu CPU during the scroll | 58% | 40% |

  Vulkan won each of the 4 alternated pairs on frames posted and janky frames; the GL run at the
  lowest load (18) still posted 328 frames with 15% janky. SurfaceFlinger kept one PID through every
  Vulkan run with nothing in the crash buffer. The glasses streaming repro can't run on r7 or
  r8: neither carries the `ai_glasses_compatible` tag nor the Glasses apps.
- **The NAT acknowledges a guest's data at once.** smoltcp's default waits 10 ms before it
  acknowledges less than a full segment. A guest socket with Nagle on holds its next small write
  until then, so a request sent as headers and then a small body took 10 ms more. Two one-byte
  writes 2 ms or so apart from the guest's `nc` reached the host 12.1 ms apart before and 3.4 ms
  after (medians of 120, API 36, M3 Max, not a quiet host, 2026-12-25). Bulk transfers are as fast:
  200 MB up at 793 and 812 MB/s, down at 2.79 and 2.80 GB/s, medians of 24 before and after (#3936).
- **vsock without intermediate copies.** adb (and every qemud pipe) rides vsock. Host bytes were
  copied into the connection's queue, out of it into a packet `Vec`, and then into the guest's
  buffer; now the adb forwarder hands its buffer over, the worker takes it over when nothing is
  queued, and packets are written straight from the queue into the guest's descriptors
  (`Chain::write_parts`). Host→guest through one pipe with the guest posting Linux's 4 KiB
  receive buffers (`cargo test --release -p simee-emu-vmm vsock_throughput -- --ignored`): median of 5,
  284 → 512 MiB/s on a 4-core Linux VM. Guest→host (`vsock_throughput_to_host`, 64 KiB
  packets) runs at about 4 GiB/s, so host→guest's limit is the guest's small receive buffers.
- **vsock: a small window for guests that need one.** Linux before 6.17 (and before 6.12.68 in that series) puts a vsock packet
  of up to 64 KB in one piece of memory, which with its header takes a free block of 128 KB. A guest that has none fails adbd's
  `write` with `ENOMEM`, adbd closes the connection, and a command's output ends early. So `emu` reads the kernel's release from
  its image (under 1 ms) and gives such a guest 32,000 bytes of credit on a connection instead of 256 KB: the largest packet
  then takes a block of 32 KB, which the kernel waits for. That is every image up to API 36 checked so far; API 37.0 keeps
  256 KB. Android's newest 6.6 kernels have the fix, but their release doesn't say so, and they get the small window too (#5966). x86_64 on KVM, API 35 and 36, GitHub's shared machines, 2026-12-28:
  a connection was cut in 37 of 40 boots with 256 KB and in none of 72 with 32,000 bytes. A 256 MB `adb pull` took 1.24 s
  instead of 0.56 s on API 35 and 1.67 s instead of 0.71 s on API 36; `adb push` was about as fast (#5894).
  On a busy M3 Max, 2026-12-29, copies of 64 MB in the first minute after a boot, 3 boots each: 12 of 727 were cut on API 35 and 36
  with 256 KB, in 4 of 6 boots, and none of 649 with 32,000 bytes. A 256 MB pull took 0.70 s instead of 0.52 s on API 35 and
  0.58 s instead of 0.43 s on API 36 (medians of 9), a push the same. API 37.0 (Linux 6.12.81) keeps the 256 KB: none of 312 was cut.
- **vsock backpressure: a stalled client stalls only itself.** One worker thread serves every
  pipe, and the adb forwarder used to `write_all` to its client on it, so an adb client that
  stopped reading (`kill -STOP`) froze sensors, GPS, the vehicle HAL and every other adb session
  once its socket filled. Now the worker advertises `fwd_cnt` only for bytes a pipe has
  delivered (`PipeHandler::backlog`), as Firecracker and Cloud Hypervisor do, and sends the
  credit update itself, because Linux guests never send CREDIT_REQUEST. The forwarder sends
  without waiting and queues the rest for a writer thread, at most the 256 KiB the guest was
  allowed. A guest that sends past its credit is reset, as Linux resets one. The other
  direction is bounded too: a client is read only while less than 1 MiB waits for the guest
  (`guest_took`). The stock emulator's vsock path buffers without limit both ways. Connections
  take turns for rx buffers (a ready queue rather than a scan per buffer), and tx waits while
  a queue's worth of replies waits for rx buffers, as vhost-vsock does. Medians of 10
  interleaved runs on a 4-core Linux VM, before → after: `vsock_throughput` 474 → 597 MiB/s,
  `vsock_throughput_to_host` 5.9 → 6.4 GiB/s (its guest now honors credit),
  `adb_throughput_to_guest` (TCP client → guest, end to end) 498 → 870 MiB/s,
  `adb_throughput_to_host` 1382 → 1433 MiB/s.
- **Renderer init and Metal's shader cache.** A cold renderer init is about 4.3 s of Metal shader
  compiles and a warm one under 0.1 s (`cargo run --release -p simee-emu-gfxstream --example
  renderer_caps -- -emu <lib64>`, which inits as an API 36 boot does: cold 4.31, 4.36, 4.39 s,
  warm 70 to 96 ms, M3 Max, 2026-11-26). `sample` of a cold init: the time is ANGLE's Metal
  backend compiling its built-in shader library (`DisplayMtl::getDefaultShadersLib`, waited on
  by the first context's `ProvokingVertexHelper`), which gfxstream sets up even without a GL
  backend (`EmulationGl::initDispatchers` → the EGL display ANGLE provides); the compositor's
  Vulkan pipelines through MoltenVK are the remaining ~0.9 s. Why it goes cold: Metal keeps its
  cache per bundle identifier, in `$DARWIN_USER_CACHE_DIR/<bundle id>/com.apple.metal/`, and a
  process without one (emu was one) uses the single cache under
  `$DARWIN_USER_CACHE_DIR/com.apple.metal/` that every unbundled process of the user shares:
  CLI tools, test binaries, every lane's emu. On this host that cache held 460 MB in 8 rotating
  shards and rotated several times a day; a fixed `emu` binary that had initialized warm went
  cold again within minutes (4.69 s and 1.01 s inits in 2 of 3 repeat boots of one binary that
  had just initialized warm, and 2 of 3 launches of the probe binary in another 10-minute
  window; [benchmarks](benchmarks.md#emulator-internals)). With its own cache, 4 of 4 such
  boots initialized in 0.33 to 0.36 s and reached `sys.boot_completed` in a median 7.8 s instead
  of 11.7 s (7 boots in all; a third interleaved round had the shared cache warm in its 3 before
  boots too, 7.8 s median, so the gain is the misses, which come and go with what else runs). Entries also seem tied to the executable's location: the first launch of the same
  binary copied or moved to a new directory was cold in 4 of 6 tries (3.86 to 5.42 s, then
  warm), while touching, re-signing, symlinking or another cwd kept it warm; what else keys
  them wasn't established. So `emu` now carries an `Info.plist`
  (`__TEXT,__info_plist`, `apps/emu/build.rs`) naming bundle `dev.simee.emu`: its shaders sit in
  a cache only emu writes (the renderer's init, guest shaders), every emu build and instance at
  one path shares it, and other processes can't rotate it out. And `emu -provision-renderer`
  (and `-provision`) end by initializing the renderer in two children, the probe's GL-backed
  init and an API 36 boot's own (`emu_vmm::warm_renderer`), so the first boot of a fresh install
  finds the cache warm (0.9 s for both when warm). Whether that pays on a fresh install isn't
  established yet: a fresh copy's boot-shaped init took 0.78, 1.00 and 0.78 s after
  `-provision-renderer` from its path, against 5.42, 0.83 and 0.73 s without (`-warm-renderer`
  timed, host load 180 to 210), a win in only one of three rounds; the quiet-host rerun is under
  "Not yet measured" in [benchmarks](benchmarks.md). Still cold
  once, sometimes: the first launch from a new path without provisioning there, and, not yet seen, likely the first after a macOS update
  (the cache's subdirectories look keyed by compiler and GPU: `32024`, `16777235_419`).
  KosmicKrisp wasn't measured.
  A renderer without GL (guests on ANGLE: google-xr 34, and API 35 and newer) doesn't need that library at all:
  nothing draws with the host's GLES, yet gfxstream opens ANGLE's display at init anyway
  and makes one context there (`EglOsEglDisplay`), and on Metal that context's
  `ProvokingVertexHelper` waits for ANGLE's whole built-in shader library. So emu runs the host
  ANGLE on SwiftShader whenever the renderer will run without GL (`emu_vmm::runs_without_gl`,
  which reads the renderer file's direct-readback symbols before it loads, since
  `ANGLE_DEFAULT_PLATFORM` must be set while the process is single-threaded), as it already did
  for an API 29 first boot; `ANGLE_DEFAULT_PLATFORM=metal` brings Metal back. ANGLE's display then
  takes about 30 ms and compiles no Metal shaders, and what a cold cache still costs is the
  compositor's MoltenVK pipelines (`CompositorVk::setUpGraphicsPipelines`, about 0.6 s of the
  rest, in `sample`). Cold, the boot-shaped init went from 4.59 to 1.54 s and an API 36
  phone's boot from 15.06 to 12.10 s; warm, both are unchanged (0.35 s, 7.45 s), as is frame
  pacing during swipes, and the guest still draws on MoltenVK. A cold boot still takes about
  4.6 s longer than a warm one, and only 1.2 s of that is the renderer's init. Numbers in
  [benchmarks](benchmarks.md#emulator-internals). Guests on the GLES encoder (API 31 to 33) keep
  ANGLE on Metal, since their GLES runs there, and so keep the cold 4 s.
- **Ring polling.** When its address-space-graphics ring is empty, `RingStream::readRaw` polls
  it with `ring_buffer_yield()` (`sched_yield`) 30 times per round for 8 rounds, then marks the
  ring as needing a notification and blocks until the guest pings (disassembly of the SDK's
  37.2.13 renderer; the counts are immediates). No renderer flag, feature, `stream_renderer_init`
  parameter or environment variable selects another wait. With the Vulkan-only renderer the
  polling is small: in `sample` of the API 36 phone during launcher swipes, 43 and 51 of about
  4,400 samples per thread were in `swtch_pri` (about 1% of a core) out of 30 to 45% for the
  whole process. The renderer links with a flat namespace, so an executable can supply its own
  `ring_buffer_yield()`; emu tried one that skips the system call for the first 256 calls of a
  streak, and it changed neither emu's CPU during `scripts/android-jank.sh` swipes (30 and 38%
  of a core with it, 28 and 38% without, one run on each of two boots per arm, host load 9 to
  22) nor what `sample` showed (51 samples in `swtch_pri`, now under emu's function), since
  most polling streaks run past the first episode's 240 calls. It was dropped: the renderer's internals would change for no
  measured gain. The SDK's 37.2.13 renderer lists no ring or wait feature either (its
  feature list in `emu -verbose`). Measured again on 2026-11-27 (`sample` during swipes, API 36
  phone): the render threads spend about 0.5% of a core yielding in `readRaw`, and they spend the
  rest of their waits blocked in `MessageChannelBase::beforeRead`. Polling less would mean
  changing `RingStream::readRaw` in gfxstream's source.
- **Launch to first guest instruction.** Most images ship a gzip `kernel-ranchu` (an API 37
  kernel is 16 MiB that inflates to about 40 MiB). It used to be read whole, inflated into a
  `Vec` with miniz_oxide and copied into guest RAM on every launch. QEMU, and so the stock
  emulator, inflates on every launch too, while Firecracker and crosvm take only raw images. Now
  the first launch inflates it in 1 MiB chunks straight into guest RAM with zlib-rs and writes
  the image to `~/Library/Caches/simee/kernel-<path>-<stamp>`, keyed by path, size, mtime,
  inode and the gzip trailer's CRC32 and ISIZE (one 8-byte `pread`, so a kernel rewritten in
  place with its mtime kept is a miss), through a temp file that is synced before the rename. A
  hit must be exactly ISIZE bytes long: a short entry would read as zeros past its end. Older
  versions of the same path, and temp files over a minute old (a launch killed mid-write), are
  removed. Later launches `pread` that file into guest RAM, as they do a raw `Image`. Medians of
  7 interleaved runs on an M3 Max under CI load (`cargo test --release -p simee-emu-vmm kernel_load --
  --ignored --nocapture`): 115 ms before (miniz_oxide), 71–76 ms to inflate with zlib-rs, 86–95
  ms on a miss (the synced cache write adds 15–20 ms), 3.5–3.9 ms on a hit. The gfxstream
  renderer's load and init (about 400 ms, `renderer_init_off_thread`) now starts on its own
  thread once the console port is bound and the boot files are found. The vCPUs no longer wait
  for it (#2724): on a virtio-gpu guest the GPU slot holds a deferred device
  (`virtio/deferred.rs`) whose first config read, the driver's probe, waits for the renderer
  instead ("Launch and warm-boot breakdown" below); a GLES-pipe guest (API 29 to 32) and a
  reboot still take the renderer before the vCPUs start. A launch that fails before its vCPUs
  start waits for the init to finish before it exits, so the process never exits mid-dlopen,
  and an init that fails after they started stops the machine with its error. The thread stays
  parked afterwards, as the main thread did. Reading the 1.8 MiB ramdisk straight into guest RAM instead of through a `Vec` saved
  0.06 ms, so it was left as it was. `-verbose` prints the kernel source and time, how long the
  boot waited for the renderer (or how long after the vCPUs started it was ready), when the
  vCPUs started relative to launch, and the launch timeline's `emu: launch +N ms` stages.
- **Quiet console.** The PL011 traps twice per byte, and a boot printed ~230 KB on it: 88% of
  all vCPU exits. Without `-show-kernel` the cmdline now adds `loglevel=3`: only emergencies,
  alerts and criticals print, and dmesg still has everything. Stock passes `console=0` then and
  prints nothing. Measured with `EMU_EXIT_PROFILE` (`scripts/farm-bench-android.sh`, details in
  docs/farm-android.md): exits to boot_completed 516k → 77–109k, idle 4.5k → 122–154 exits/s.
- **adb's first connection.** The adb server connects before the guest's adbd listens, and a guest
  refuses that vsock connection. emu asks again every 25 ms for the first 30 s, then every 500 ms
  (one thread per waiting client), so adb has the device sooner after adbd starts: on a warm API 36
  boot `adb get-state` says `device` 113 ms after init starts adbd instead of 210 ms (medians of
  nine boots each, polled every 50 ms, M3 Max under other load, 2026-12-25). `sys.boot_completed`
  doesn't move (#3933).
  A guest can also take the first request and never answer it: emu sends it as soon as the guest turns its vsock device on.
  API 34's kernel (6.1) lost it in 9 of 13 boots on KVM, API 31's (5.10) and 36's (6.6) in none of 26, and adb then said
  `offline` until `adb reconnect offline`. So a request that isn't answered within 250 ms is made again (then after 500 ms,
  and so on up to 8 s). A guest reboot that resets the vsock device while emu goes on drops any request
  the old guest hadn't answered: that is made again too (#5275).
- **goldfish-logcat.** `init.ranchu.rc` runs `logcat -f /dev/hvc1` all the time (since #2720 emu has it write to a port of its own instead,
  [what emu changes](#what-emu-changes-in-the-android-image); this is the way it falls back to). hvc1 had no
  backend, so logcat restarted every ~5 s. The virtio-console's third port (unnamed, so a console
  port, which makes it hvc1) now backs it. Its output is discarded with filter `*:S` unless
  `-logcat TAGS` or `-logcat-output FILE` is given (through a bounded queue that drops rather
  than stall the console worker; FILE rolls over at 4 MiB). Before an exit, emu waits up to
  500 ms for that queue's writer thread; for a regular FILE the exit writes the queue itself: it
  stops the writer thread taking new chunks, waits for the one chunk it may be in (even one
  preempted mid-write), then writes the rest, so a utility-priority thread that gets no turn on a
  loaded host doesn't lose the last lines (#1592, #1674). That drain has no time bound: a FILE on
  a filesystem that stops answering holds the exit up. It never does that for stdout or a FIFO,
  where a reader that stopped would leave the exit stuck. sim-android starts emu with
  `-logcat '*:I' -logcat-output <avd>/simee/logcat.txt`, which `logs` answers from when adb can't
  read the device.
- **Giving guest memory back to the host.** `GuestRam::discard` uses `hv_vm_unmap`, then
  `mmap(MAP_FIXED)`, then `hv_vm_map` on whole 16 KiB pages. It is the only method measured that
  both lowers `phys_footprint` and reads back as zeroes. Measured with a VM in a test (64 MiB,
  half written by the host, half by the guest; Apple M3 Max, macOS 26.6.2, 2026-11-24; run each
  with `cargo test -p simee-emu-hvf --test discard_probe -- --ignored --nocapture --exact <name>`):

  | Method | Footprint | Guest reads after | Host reads after | Host and guest share pages after |
  |---|---|---|---|---|
  | `madvise(MADV_DONTNEED)` | 66.1 → 66.1 MiB | old data | old data | yes |
  | `madvise(MADV_FREE)` | 66.1 → 66.1 MiB | old data | old data | yes |
  | `madvise(MADV_FREE_REUSABLE)` | 66.1 → 34.1 MiB | old data | old data | yes |
  | `mmap(MAP_FIXED)` alone | 66.1 → 34.1 MiB | old data | zeroes | **no** |
  | `hv_vm_unmap` + `mmap(MAP_FIXED)` + `hv_vm_map` | 66.1 → 2.0 MiB | zeroes | zeroes | yes |

  - The shipped method costs 30–80 µs per MiB and 0.6–1.9 ms for 32 MiB (`guest_ram_discard_in_a_vm`).
  - A page that both the host and the guest touched counts twice in `phys_footprint`: the host
    reading the guest-written half raised it from 66 to 98 MiB, with nothing discarded.
  - The goldfish address space's clearing thread now discards freed runs of 1 MiB or more. In a
    model of the device (no guest), freeing 64 MiB of buffers left 64 MiB resident before this
    change and 0 MiB after (`cargo test -p simee-emu-vmm --lib clear_cost -- --ignored --nocapture`).
    Not yet measured with real gralloc traffic.
  - A virtio-balloon or free-page reporting would have to use the same unmap and remap path.
    `madvise` alone either keeps the old data or doesn't lower the footprint of pages the guest
    touched.

- **Thread QoS.** A thread doesn't inherit its spawner's QoS class on Darwin, so emu sets one on
  each thread: user-initiated on vCPUs and device workers, utility on housekeeping (signal
  handling, adb announcements, the logcat writer, the address-space clearer). Lowering works as
  documented: utility threads run at priority 20. Raising doesn't always: launched from an agent's
  shell on this Mac (M3 Max, macOS 26.6.2, 2026-11-24), threads set to user-interactive,
  user-initiated and default all ran at priority 31 (`ps -M`), so the process's QoS ceiling was
  default there. Whether vCPUs reach a higher tier when emu is started from Terminal or a
  launchd job, and whether that changes boot or settle time, is not yet measured.
  Since #1641 emu takes the foreground application role, so the classes hold (vCPUs 47, device
  workers 37); `SIMEE_EMU_ROLE=0` leaves it off, and then every thread above utility runs at 31
  (`ps -M`). Smoke A/B, not publishable (M3 Max, 2026-12-06; the host never passed the quiet
  gate; `jank60-api36`, release emu, `-no-window -no-snapshot`, a fresh boot per round, arms
  interleaved ABBA, 16 busy loops from the lane on top of other lanes' load 17-49): under load
  `scripts/android-jank.sh` janky frames 54, 63, 59% with the role (p50 38-42 ms, host CPU
  87-98%) vs 42, 41, 16% without (p50 10-22 ms, 70-82%). The role did not help frame pacing under
  load in this smoke and may hurt it (vCPUs at 47 above the renderer at 37 is one candidate); it
  needs the quiet-host run in research/frame-path-qos.md section 5 before the default changes.
  For a farm of headless devices, `SIMEE_EMU_QOS=farm` runs every class emu sets one lower
  (#2721): vCPUs, the main thread (it sets up the machine, then waits for the stop) and the frame path at user-initiated,
  device workers and the renderer's threads at utility; housekeeping stays at utility. The role
  stays on, and with it the main thread would run at 47 unless classed, so emu classes it in this
  profile. `-verbose` prints the profile that runs (`emu: thread QoS profile: ...`); a value other
  than `farm` or `default` keeps the default and prints a warning naming it. `ps -M` on one API 36 google_apis
  phone, release emu, `-no-window`, booted (M3 Max, 2026-12-09, a loaded host; priorities, not
  timings): default 10 threads at 47, 68 at 37, 1 at 31, 6 at 20; farm 2 at 47 (the main thread
  and one thread emu doesn't class through `emu_hvf::host`), 9 at 37 (the 4 vCPUs among them), 82
  at 20. With the main thread classed (emu -verbose, release emu, `q21` API 36 google_apis phone,
  `-no-window`, M3 Max, 2026-12-09, smoke: a host loaded 4-15): farm 10 at 37 and 74-75 at 20,
  and in 2 of 5 boots one thread at 47: a gfxstream `RenderThread` (one per guest connection,
  read from `sample` matched to `ps -M`'s thread order), which neither emu's start hook nor
  the fence callback classes, so emu can't lower it. One device alone shows no cost or gain:
  boot to `sys.boot_completed` 3.5 s in both arms (0.5 s polling; ABBA, 3 boots each), warm
  Settings launches (`am start -W`) 85-160 ms default and 107-182 ms farm, and a host-side 2 ms
  sleep probe's p99 overshoot 0.5-1.0 ms in both. Off by default: `boot_many`'s headless boots take it once the farm A/B
  (`scripts/bench/android-farm.sh --sizes "4 8"`, settle and step time per device, quiet host)
  shows it helps.

- **The renderer's threads (#1645).** gfxstream creates its own threads (the render thread per
  guest connection, the thread pool, the sync and post threads) and never calls back into emu on
  most of them, so they ran at the default class (priority 31), level with a host compile. Under
  load the guest's frame work waits on them: each frame makes several guest-to-renderer round
  trips. emu now installs a pthread introspection hook before any thread starts
  (`emu_hvf::host::class_new_threads`): every thread starting without a class makes itself
  user-initiated (37) as its first act, which needs no privilege. emu's threads that set a
  class afterwards keep it (those that never set one, such as the console, gRPC, golden and adb
  pipe threads, move from 31 to 37 too); the vCPUs stay above at 47. `SIMEE_EMU_RENDER_QOS=0` turns it
  off. Smoke A/B (not publishable: the host never passed the quiet gate; M3 Max, 2026-12-05; one
  API 36 google_apis phone, release emu, `-no-window`; 24 busy loops from the lane on top of
  other lanes' load; arms interleaved ABBA, each a fresh boot): under load, cold Settings launch
  medians 322, 273, 354 ms on vs 387, 582, 1153 ms off; `scripts/android-jank.sh` janky frames
  73, 28, 42, 20, 38% on (load 12-59) vs 41, 44, 50, 31, 68% off (load 13-142), medians 38 vs
  44%. The vCPUs don't starve: `sample` during the swipes shows 1475 and 1937 vCPU samples in
  `hv_trap` on vs 2333 and 3464 off. Quiet (load 6-12): jank 0-2% and launch 110-137 ms on, 0-6%
  and 121-159 ms off, so no cost there. The janky-frame spread under load is wider than the
  difference; the launch result is the clearer one.

- **GPU state across guest resets.** The renderer is process-wide and outlives each boot, but a
  reset left the guest's virtio-gpu contexts and resources in it. An orderly `adb reboot` hid
  that, since the guest's processes close their contexts on the way down. A hard reset (a kernel
  panic, a watchdog, `echo b > /proc/sysrq-trigger`) didn't: the next boot's contexts of the same
  ids failed (`Failed to create process resource for puid 1`), SurfaceFlinger never started and
  the boot never completed. Now a reset removes the guest's blob mappings at once and releases
  its resources and contexts when the device next activates, on the GPU worker before the
  guest's first command. Released at the reset instead, a shutdown destroyed contexts just
  before exit: the renderer's cleanup thread was then still destroying their Vulkan instances
  while `exit` ran its static destructors, and one stop in four ended in SIGSEGV. The deferred
  release costs nothing measurable (`-verbose` prints it): a hard reset of a 720×1280 phone
  leaves 50 resources and 14 contexts, released in under 1 ms, and after an `adb reboot` the
  guest has already given back everything (0 and 0). A reset first gives the fences the guest
  still waits on up to 100 ms to signal (none were pending in either kind of reset), and fences
  signaled after the device stopped reach no one. The renderer gets the device's fence ids, from
  a counter that never restarts, not the guest's, which start again at 1 each boot: a fence of
  the last boot that the renderer signals after the next one started (fence 4000 on context 1,
  ring 0) is known by its id and completes nothing, where with the guest's ids it would have
  completed the new boot's requests up to 4000 before their work was done. Between a reset and
  the next boot's first post, host screenshots and streams show black instead of the last boot's
  final frame; a Vulkan-only renderer's post notices are held until the renderer posts a buffer
  of the new boot (a color buffer's handle can be the guest's resource id, which every boot
  allocates alike, so creation of that id counts too), and a notice already under way when the
  hold is set finishes before the screen goes black. Before, once the new boot signaled fences,
  screenshots failed (`Failed to read from ColorBuffer:3, not found`) until its first post. An
  earlier measurement had `adb reboot` 0.3 s slower with this change; that was the benchmark: its
  all-black test (0.3 s a screenshot) ran on every poll of the black screen, and it timed
  `sys.boot_completed` only after the first frame. Numbers in
  [benchmarks](benchmarks.md#emulator-internals).

- **The balloon on stock images (#914).** With `-balloon`, an API 36 google_apis image
  (BE2A.250530.026.F3) boots with the device present and no driver: the guest lists it as
  `virtio:d00000005v554D4551` with no driver bound, and `virtio_balloon.ko` sits in
  `/system_dlkm/lib/modules` with `alias virtio:d00000005v* virtio_balloon` in that directory's
  `modules.alias`. The device id and features are right; nothing loads the module:
  - First stage loads the ramdisk's `modules.load` (virtio_mmio, blk, console, rng, pci, vsock;
    no balloon). The vendor's `dlkm_loader` (Cuttlefish's, started from `init.ranchu.rc` at
    early-init) loads `/vendor/lib/modules/modules.load` (51 modules, no balloon), and
    `/system_dlkm/lib/modules/modules.load` is empty. The ranchu rc's only other `modprobe` is
    for `zram.ko`.
  - ueventd's modalias loading is off: neither `/system/etc/ueventd.rc` nor the vendor's has
    `modalias_handling`. It would only search `/vendor` and `/odm` anyway.
  - The stock emulator never gets this far: its board has no balloon, so no image lists the
    module. A device or device tree change can't make the guest load it.
  So with `-balloon`, emu loads it at first stage (#2719): it reads `virtio_balloon.ko` from the
  image's `system_dlkm` (API 35+, an LZ4-compressed EROFS), else `vendor_dlkm`, else the vendor
  partition's `/lib/modules` (API 33-34), so its vermagic is the image kernel's, and appends an
  archive after the ramdisk holding it and the ramdisk's `modules.load` and `modules.dep` with it
  added. Checked 2026-12-09 on API 34, 35 and 36 google_apis and API 36 google_apis_playstore
  (a user build): `init: Loaded kernel module /lib/modules/virtio_balloon.ko` at 0.1 s,
  `memory` says `active` with no adb, and boot completed (10.7-24.7 s, a busy host). API 34 and
  35's vendor `dlkm_loader` also lists the module and loads it again later, harmlessly. The
  command line also sets `page_reporting.page_reporting_order=2` (0 on a `-16k` kernel), which
  6.0+ kernels keep when the driver registers (API 33's 5.15 overwrites it).
  Before that, `sim-android`'s `memory` (the API's and MCP's `memory`) loaded it. When emu's console says
  `waiting` and the guest has booted, it runs `modprobe -d /system_dlkm/lib/modules
  virtio_balloon` over adb as root (`sim_core::memory::LOAD_DRIVER`; adbd's uid 0 or `su 0`), then
  waits up to 3 s for the device to start. A guest with no `su` (google_play images, user builds)
  or no module reports `balloon: no_driver` instead of waiting for good. emu's console `memory`
  (`adb emu memory`) keeps saying `waiting` until something loads the driver.
- **Balloon statistics.** Linux queues its first statistics buffer and kicks the stats queue in
  `virtballoon_probe`, before DRIVER_OK. The mmio transport ignores notifies until DRIVER_OK, so
  the device never held a buffer to return and `guest_*` stayed `-` for good. The balloon now
  serves every queue's pending buffers when it activates (QEMU re-polls the stats queue on
  DRIVER_OK the same way). Checked on a lane AVD of the same image, 2026-11-29: `memory` went
  `active` with no manual step, and its `guest` totals matched `/proc/meminfo` read right after.
  `MemTotal` matched exactly (2,022,008 kB). On a guest still settling, `MemFree` and
  `MemAvailable` were within 0.5% on two of three calls 5 s apart and within 18% and 4% on the
  third, where free memory moved between the two reads.

- **A balloon target for farm devices (#2719).** A target taken from a settled guest is taken
  from its page cache and cached apps first: on a 2 GiB API 36 google_apis phone, lowmemorykiller
  killed no app after a 256 MiB inflate, 6-17 cached apps after 512 MiB and 27-33 after 768 MiB
  (smoke runs, [benchmarks-pending.md](benchmarks-pending.md)), while the host footprint fell by
  less than the target (free page reporting had already given some of it back). No target both
  kept the kills at the no-balloon level and saved 300 MB, so `boot_many` sets none by default;
  `docs/farm-android.md` says which to pick.
- **Free page reporting alone on golden clones (#2719).** Golden clones cold-boot through the
  kernel and the initrd, so `-balloon`'s first-stage driver load and its reporting order on the
  command line apply to farm boots as they are, on google_apis_playstore (a user build) too. With
  no target, 5 minutes after boot an API 36 clone's `footprint` was about 150 MB (7%) lower than
  its pair's without the balloon, on both images, and boot time and lowmemorykiller kills did not
  change (smoke, [benchmarks-pending.md](benchmarks-pending.md)). This differs from the
  2026-12-08 experiment, where reporting started by a late root `modprobe` gave nothing back in
  60 s; likely because from first stage, reporting at order 2 runs through boot while the guest
  frees boot-time memory (not isolated). The guest reported 650-850 MB, but most of it was touched again before the measurement,
  so `reported` overstates what the host keeps. Reporting alone saves less than a target and
  evicts nothing; a target still decides the larger savings.
- **Where an idle emu's memory goes (#997).** `ps` and `phys_footprint` said about 4 GB for a
  2 GB guest. About half of that is guest RAM counted twice. Measured on a throwaway API 36
  `google_apis` AVD (720x1280, 2048 MB), each emulator about 160 s after `sys.boot_completed`,
  one run each, Apple M3 Max, macOS 26.6.2, stock emulator 37.2.13, 2026-11-30. The host was
  busy (1-minute load about 6, other lanes' emulators running; `scripts/bench/quiet.sh check`
  failed), so these numbers can't be published and aren't in `docs/benchmarks.md`. Commands:
  `emu -avd <avd> -port <p> -memory 2048 -no-audio [-balloon] [-gpu lavapipe]` and
  `emulator -avd <avd> -port <p> -no-window -memory 2048 -no-audio -no-snapshot [-gpu host]`,
  then `footprint <pid>`, `vmmap --summary <pid>` and `vmmap <pid>`. Guest RAM is the
  `shared memory` regions of the guest RAM mapping (from `0x300000000`, 128 MiB each in `vmmap`;
  `footprint` files the same pages under `untagged (VM_ALLOCATE)`). Graphics is
  `IOAccelerator (graphics)` plus `Owned physical footprint (unmapped) (graphics)`, and heap is
  the `MALLOC_*` rows. In MB, from `footprint`'s dirty column, which counts each page once:

  | | emu (default: host GPU) | emu `-gpu lavapipe` | stock `-no-window` (picks lavapipe + SwANGLE) | stock `-no-window -gpu host` |
  |---|---|---|---|---|
  | Guest RAM resident | 1750 | 1708 | 2273 (of 2560) | 1940 (of 2560) |
  | Graphics (Metal, IOAccelerator) | 214 | 0 | 0 | 73 |
  | Heap (`MALLOC_*`) | 55 | 362 | 552 | 329 |
  | The rest (page tables, stacks, `__DATA`, other) | 23 | 40 | 35 | 26 |
  | `footprint` total | **2042** | 2110 | 2860 | 2368 |
  | `ps` RSS | 3907 | 4266 | 5493 | 4894 |
  | `phys_footprint` | 4078 | 4146 | 5421 | 4916 |

  - `ps` RSS and `phys_footprint` count twice any guest page that both the host and the guest
    have touched, once for each mapping. The discard table above found this in a test.
    `phys_footprint` is also Activity Monitor's Memory and `devices_usage`'s `footprint_bytes`;
    `memory`'s `host_rss_bytes` is the RSS. On a running guest that is most of guest RAM, since
    every disk read reaches guest page cache through the host's mapping. Checked on a live
    device: inflating the balloon by 1 GiB released 520 MB (`released_bytes`). `footprint`'s
    total fell 403 MB, while `phys_footprint` fell 800 MB and RSS 838 MB. Stock's QEMU is
    counted the same way. So the RSS comparisons in `docs/benchmarks.md` are like for like, but
    both emulators' figures include their resident guest RAM twice. The second count is
    bookkeeping, not memory the host holds: in a VM in a test, 1 GiB of guest RAM the host
    wrote raised RSS, `phys_footprint` and the host's anonymous pages (`vm_stat`) by 1 GiB each;
    the guest then writing a word in every 4 KiB page raised RSS and `phys_footprint` by another
    1 GiB, and the host's anonymous pages moved by −56, −146 and +116 MiB in three runs (other
    processes' noise, no growth; M3 Max, macOS 26.6, 2026-11-30, host load above 200;
    `cargo test --release -p simee-emu-hvf --test discard_probe -- --ignored --nocapture --exact
    probe_double_count_host_and_guest_touched`).
  - The stock emulator gives an API 36 guest 2560 MB whatever `-memory` says ("Increasing RAM
    size to 2560MB"; `MemTotal` 2,531,868 kB against emu's 2,022,008 kB), so its guest RAM row
    is larger by design. Without a window, stock picks software rendering (lavapipe and
    SwANGLE). That mode's 552 MB of heap is most of what stock uses beyond emu's default mode.
  - With no window, emu's host-GPU renderer holds 214 MB of Metal memory (stock with
    `-gpu host`: 73 MB). Software rendering costs more in heap (362 MB with lavapipe), so the
    host GPU stays the lighter mode. macOS hosts refuse `-gpu swiftshader`, and `-gpu off` is
    lavapipe, as it is in stock (#2270). Not yet measured: what fills the
    140 MB of Metal memory emu has beyond stock (color buffers, the display server's readback,
    MoltenVK's heaps).
  - Not in the process: the frame ring (shared memory `/simee-<pid>-<n>`, or `<avd>/simee/frames-*.ring`) is mapped only while a
    client asks for it (none did in these runs). Disks are read and written with `preadv` and
    `pwritev`, so their cache is the host's file cache, not emu's footprint.
  - `-balloon` at idle: 2183 MB in total before the driver loaded (guest RAM 1875 MB, on a
    different boot). Inflating to 1 GiB released only 520 MB. The guest gives back 4 KiB pages,
    and a 16 KiB host page goes back only once all four of its frames are in the balloon.
    After deflating, `footprint` read 1718 MB (guest RAM 1413 MB), 465 MB under the first
    reading: the guest dropped page cache to fill the balloon and hasn't read it back yet.
  - `reported_bytes` stays 0 on a settled guest because Linux has nothing to report. The queue
    is served: the reporting queue is served on every notify (`virtio/balloon.rs`,
    `Role::Report`), and the console and API pass the count through unchanged. This kernel
    (6.6, 4 KiB pages) reports only free blocks of `pageblock_order` (`/proc/pagetypeinfo`:
    "Page block order: 10", 4 MiB). `page_reporting_process_zone` reports nothing while a
    zone's free memory is under its low watermark plus 32 such blocks (128 MiB). A settled
    Android guest keeps its RAM in page cache: `MemFree` was 134 MB at idle, under that line,
    and lower still while the balloon held memory. Deflating 1 GiB brought free memory to
    971 MB, and `reported_bytes` rose to 172 MB within 30 s.
  - So loading the driver (`sim_core::memory::LOAD_DRIVER`) now also sets the reporting order
    to the host's 16 KiB page (`page_reporting_order` 2 on a 4 KiB-page guest, 0 on a 16 KiB
    one; the knob is read at each reporting pass). The margin above the low watermark falls from
    128 MiB to 512 KiB, so a settled guest's free memory goes back to the host. Measured on a
    throwaway API 36 `google_apis` phone (1080x2424, 2048 MB, `-balloon -no-window -no-audio`),
    the release emu at 292575ed, M3 Max, macOS 26.6, 2026-11-30, one boot, host load 50 to 110
    with other lanes' devices and CI (`scripts/bench/quiet.sh check` failed, so not in
    `docs/benchmarks.md`). In MB; `footprint` is its dirty total (each page once), guest RAM is
    `guest_ram_resident`, graphics is `IOAccelerator` plus unmapped graphics:

    | When | `ps` RSS | `footprint` | Guest RAM | Graphics | Heap | `reported` | Guest `MemFree` / `Cached` / swap used |
    |---|---|---|---|---|---|---|---|
    | 2 min after boot, driver loaded by `memory` | 4050 | 2228 | 2048 | 284 | 61 | 0 | 145 / 758 / 585 |
    | 6 apps open (Settings, Chrome, Maps, YouTube, Photos, Calendar) | 4093 | 2438 | 2048 | 462 | 80 | 0 | 135 / 655 / 821 |
    | Those apps force-stopped, 20 s later | 4092 | 2352 | 2048 | 375 | 81 | 0 | 153 / 744 / 646 |
    | 2.5 min later, order 10 (the default) | 4093 | 2346 | 2048 | 367 | 82 | 0 | 152 / 769 / 696 |
    | 45 s after setting order 2 | 3911 | 2259 | 1953 | 367 | 82 | 109 | 213 / 770 / 736 |
    | 2 min later, order 2 | 3967 | 2308 | 1981 | 390 | 83 | 143 | 169 / 798 / 725 |
    | 2 min after setting order 10 again | 3864 | 2244 | 1942 | 390 | 83 | 240 | 167 / 812 / 724 |

    - Every page of guest RAM was resident 2 minutes after boot: the guest was already swapping
      to zram (a 1080x2424 phone in 2 GB), so free memory sat near the watermark. Order 2 gave
      back about 100 MB of it (about 4% of the single-counted figure), and the guest takes
      pages back as it needs them (1953 to 1981 MB in 2 minutes). The 97 MB reported after
      returning to order 10 came in the first minute; it then held at 240 MB for 80 s, so a pass
      already running probably finished at order 2.
    - With the new load command, on a second boot of the same AVD: the knob read 2 after
      `memory` loaded the driver, and 396 MB had been reported and given back 90 s later, while
      the AutoMobile harness drove the device.
    - Idle emu CPU was the same either way: 7.6 s of CPU in 2 minutes at order 2, 7.4 s at
      order 10 (`ps -o time`, a loaded host).
    - RSS counts guest RAM twice and leaves out the renderer's unmapped graphics memory: RSS
      minus guest RAM was 226 to 393 MB under `footprint`, which is the unmapped graphics (150 to
      315 MB) plus 73 to 78 MB in every row. No other host buffer holds the gap. Graphics is what moves
      with apps: 284 MB idle, 462 MB with six apps open, 367 to 390 MB once they closed. At this
      screen size it is larger than at 720x1280 (214 MB above).
  - For farm density, an idle emu device here takes about 2.0 GB, and stock takes 2.4 to
    2.9 GB. Admission seeds Android at 2.8 GB (a seed value from an undated farm run, docs/benchmarks.md) and then moves toward the `footprint_bytes` of
    the idle devices it sees, about 4 GB here, so it would admit fewer devices than the host
    can hold. A figure that counts each page once needs the guest RAM's resident size. emu
    takes it with `mincore` over its own mapping (#1004) and reports it as
    `guest_ram_resident` in `memory` (and alone in `memory resident`, which skips the balloon's
    statistics wait). `devices_usage` reads it for each `emu` row and subtracts it from
    `footprint_bytes` (`sim_core::memory::single_count`), so admission's estimate counts each
    device once, about 2.3 GB here instead of 4.1. It is the second count of the resident guest
    pages, so it can sit a little above `footprint`'s own 2.0 GB. A process outside emu would
    need the region walk that `vmmap` does. Not yet checked on a host: boot devices until memory
    pressure and compare the admitted count with what the host holds.

- **CPU profiling in the guest (simpleperf, #745).** The software clock events sample as they do
  on stock; hardware events work on neither. Both emulators ran the same commands on two fresh
  AVDs of the API 36 `google_apis` arm64 image (M3 Max, macOS 26.6.2, stock emulator 37.2.13,
  2026-11-29, 1-minute host load about 11), with a debuggable Compose app scrolled by
  `adb shell input swipe`:

  | Command (`adb shell simpleperf ...`) | emu | stock |
  |---|---|---|
  | `record --app <pkg>` (default event `cpu-cycles`) | `Event type 'cpu-cycles' is not supported` | the same |
  | `list hw` | empty | empty |
  | `record --app <pkg> -e cpu-clock -f 1000 -g --duration 6`, app scrolling | 1,526 samples | 1,917 samples |
  | the same, app idle on its first screen (`--duration 8`) | 0 samples | 0 samples |
  | `record -e cpu-clock -f 1000 -p <busy loop> --duration 3` (root) | 3,009, 3,007 | 3,007, 3,005 |
  | `record -e task-clock`, the same loop | 3,011, 3,008 | 3,005, 2,994 |
  | `record -a -e cpu-clock -f 1000 --duration 3` (4 vCPUs, mostly idle) | 11,818, 11,064 | 12,032, 12,033 |

  - `Samples recorded: 0` means the app used no CPU while recording: an idle Compose screen draws
    nothing, and its process's `utime` and `stime` didn't move over 3 s. Sample counts follow how
    long the app runs, so the scrolling rows differ by run, not by emulator. Under a 1-minute host
    load near 60 both emulators got about a third of the 1 kHz rate for a busy loop (emu 1,168,
    stock 971 in 3 s).
  - `cpu-cycles` needs the guest's armv8 PMU driver, which binds only when `ID_AA64DFR0_EL1.PMUVer`
    is non-zero. Hypervisor.framework's default vCPU reports `PMUVer` 0
    (`hv_vcpu_config_get_feature_reg` gives `ID_AA64DFR0_EL1` = `0x10305006`). Stock's device
    tree has a `pmu` node (`arm,armv8-pmuv3`, PPI 7) and its kernel has `CONFIG_ARM_PMUV3=y`, but
    the driver never binds: `/sys/bus/platform/devices/pmu` has no `driver`, and
    `/sys/bus/event_source/devices` lists no `armv8_pmuv3`. emu's board has no `pmu` node; adding
    one would change nothing while `PMUVer` is 0.
  - The framework emulates a PMU only for a VM with EL2 enabled (`hv_vm_config_set_el2_enabled`,
    macOS 15 and later; this M3 Max's `hv_vm_config_get_el2_supported` says yes). With EL2
    disabled, as both emulators run, PMU registers trap to the VMM, and emu reads them as zero and
    ignores writes. Running guests at EL2 changes the boot contract and puts the guest kernel
    under nested virtualization. Its cost, and whether the emulated counters raise the overflow
    interrupts sampling needs, are not yet measured.
  - Profile apps with `-e cpu-clock` (or `task-clock`) on both emulators. Perfetto's `linux.perf`
    callstack sampling needs the same: a `SW_CPU_CLOCK` timebase, not a hardware counter.

### The GPU driver in first-stage init, x86 (#4983)

The image's `dlkm_loader` loads `virtio-gpu.ko` in the background while init starts the services that
need it, and nothing makes them wait. Two things go wrong when the driver comes too late:

- On a busy host, such as four devices starting at once, the boot never ends (#5423). The graphics
  allocator opens the GPU once, when it starts, and keeps a null connection if that fails. Its first
  allocation then crashes. init restarts it, but the composer's allocations keep failing, and
  surfaceflinger aborts every 5 s. The SDK emulator doesn't have this: its allocator uses the goldfish
  pipe, whose driver `dlkm_loader` loads much earlier.
- With a 6.12 kernel (API 37), the kernel's memory self-test (`test_meminit.ko`) holds `dlkm_loader` for
  1.7 to 3.8 s on any host (#4983). surfaceflinger aborts (`Could not initialize Vulkan RenderEngine!`)
  and init restarts it 5 s later.

So emu adds `virtio-gpu.ko` and its dependencies to the ramdisk archive `-balloon` uses
(`emu_avd::balloon_driver::gpu`), and first-stage init loads it before any service starts. This is for
every x86_64 image whose board has virtio-gpu (API 33 and later). The module comes from the image:
`system_dlkm`, `vendor_dlkm` or vendor's `/lib/modules`. A missing module or dependency is one line on
stderr and the boot goes on as before. arm64 is left alone: the one API 37 image tried on a Mac (Wear OS)
loads the driver 0.6 s or more before surfaceflinger starts. Not done: blocking the test with
`module_blacklist=test_meminit`, which makes `dlkm_loader` fail its last check and keeps
`bt_vhci_forwarder` from starting.

Measured in the issue (GitHub runner, KVM, 37.2 `default`, 4 CPUs, 4096 MB, arms taking turns, medians
of 6): boot completed 18.0 s (17.7 to 18.1) before, 13.2 s (12.9 to 13.4) with the driver loaded early.

### The touchscreen's driver in first-stage init, x86 (#5643)

`dlkm_loader` also loads `virtio_input.ko`, and on API 37 Android's input service starts at about the same
time. A touchscreen that the kernel adds after the service has started is sometimes never picked up: `getevent`
shows its events, `dumpsys input` doesn't list it, and taps and swipes from the host do nothing until the next
boot. Why Android misses it is not known; it logs nothing about it. From the service's start to the
touchscreen, in 24 warm boots each on GitHub runners: -4150 to -2970 ms on API 36 `default`, -1697 to +286 ms on
37.2 `default`, where 2 boots were late and one of them had no touchscreen.

So emu loads `virtio_input.ko` in first-stage init too (`emu_avd::balloon_driver::input`), in the same archive
and on the same boards as the GPU's driver. With and without it, 66 boots each per image, taking turns on 6
GitHub runners: boots without a touchscreen went from 4 to 0 on 36.1 `google_apis`, 2 to 0 on 37.0 `default` and
3 to 0 on 37.2 `default`, with no clear change in warm boot time. The stock emulator and arm64 images weren't
checked for this.

### Vulkan memory on API 34 and older (#5317)

These guests map host-visible Vulkan memory through a block of the goldfish address space
(`GlDirectMem`): the renderer asks the VM to put its pages at the block's address. API 35 and newer map a
virtio-gpu blob. gfxstream has no C API for the first way, and its default does nothing and reports
success. `emu_gfxstream::DirectMemory` fills in the renderer's table (`gfxstream_vm_ops`), only for the
builds whose tables were checked; `GuestRam::cover` replaces the guest's view of the block.

- 37.3.10 doesn't unmap at `vkFreeMemory`. It waits for the address space device to say that the guest
  freed the block, as stock's does, so the block's free takes the memory out.
- Hypervisor.framework refuses to map over a mapping, so a replacement leaves a gap: 14 us for 256 KiB
  (M3 Max, macOS 26). A vCPU that reads there meanwhile exits and tries the instruction again.
- With a renderer build emu doesn't know, API 34 goes without `GlDirectMem` and maps blobs; `screencap`
  and a Vulkan app were right that way on API 34 Automotive. API 33 asks the renderer for the blob's size
  (`vkGetMemoryHostAddressInfoGOOGLE`). Google's 37.3.10 and fork releases before `simee-2026.12.30` never
  fill it in, and `vkAllocateMemory` then aborts the app, so API 33 maps blobs only with a newer fork
  release (`Renderer::tells_blob_size`). With the others nothing is shared, and emu says so on stderr.
- Because the memory outlives `vkFreeMemory`, it has to be Metal's: Hypervisor.framework keeps those
  pages, and `malloc`'s go to their next owner (`discard_probe`'s `guest_ram_cover` tests). So emu does
  this only with KosmicKrisp, or MoltenVK with `MVK_CONFIG_USE_MTLHEAP=1`, which emu sets unless the user
  has, and without the `EMU_RENDERER_FEATURES` that take the memory from elsewhere (such as
  `VulkanAllocateHostMemory:enabled`). Otherwise, as with lavapipe, API 34 goes without `GlDirectMem` too:
  its blobs are shared memory there, which emu holds until the unmap ([#5219](https://github.com/auto-mobile-oss/simee/issues/5219)).
  API 33 does the same with a renderer that tells it the size.
- On Linux the renderer gets no such functions, and API 34 always goes without `GlDirectMem` and maps
  blobs, as does API 33 with such a renderer. emu maps each blob's own descriptor and keeps that mapping until KVM has let go of it, so the
  guest never sees memory that was freed and used again. google-xr 34 maps blobs even with
  `GlDirectMem`.
- On x86_64 KVM a new blob of 1 to 256 MB is filled before the guest uses it (`Vm::make_ready`, #5591). A new memory slot is
  empty, and the guest stops at each 4 KB page it touches first. google-xr 34's SystemUI fills about 500 MB of new texture buffers
  as its launcher opens: 62,000 to 125,000 stops, 1.7 to 4.2 s on GitHub's machines (KVM in a VM), and it drew no frame in that
  time and crashed. `KVM_PRE_FAULT_MEMORY` (Linux 6.11) does it in one call, through a spare vCPU that never runs, because the call
  waits until its vCPU is out of the guest. KVM also drops all of a guest's mappings when a slot goes, unless told not to
  (`KVM_X86_QUIRK_SLOT_ZAP_ALL`, Linux 6.12): on its own that changed neither the wait nor the crashes, but it cost RAM's mappings too.
  On older kernels the guest maps its blobs page by page. 36 warm boots of google-xr 34 (4 vCPUs, 4 GB) on six of GitHub's machines,
  2026-12-28: SystemUI crashed in 5 of 18 without this and in 0 of 18 with it, and copying took 4.3 to 8.0 s of a boot against 0.6 to
  1.1 s. The device settled at 7.0 GB of host memory either way, about 80 MB (1%) more with it.
  emu doesn't do this where KVM has no accessed bits in its second-level page tables (`/sys/module/kvm_intel/parameters/eptad` is
  `N`): there KVM gives a page filled ahead no access, and the guest stops at each all the same. Those are Intel CPUs before Haswell
  (2013), and VMs whose hypervisor hides the bits, as some of GitHub's machines do. Intel machines with the bits turned off,
  2026-12-28: a guest wrote 1 MB in 3.9 ms after 0.4 ms of filling, and in 4.4 ms without (six machines), and SystemUI crashed in 8 of 24
  warm boots with it and in 9 of 24 without (eight machines). There, and on kernels before 6.11, a headset's blobs come in 2 MB pages
  (`MADV_COLLAPSE`, Linux 6.1), so the guest stops once for each 2 MB
  ([#5900](https://github.com/auto-mobile-oss/simee/issues/5900)). Host address, guest address and blob have to line up for it, so the
  capsets ask for 2 MB blobs and `deferredMapping` is off. On eight Intel machines with the bits turned off, 2026-12-29, SystemUI crashed
  in 0 of 16 warm boots with aligned 2 MB pages and in 10 of 32 without
  ([one](https://github.com/auto-mobile-oss/simee/actions/runs/52611433250), [two](https://github.com/auto-mobile-oss/simee/actions/runs/52618202349)),
  and in 0 of 36 on six machines with the change as it is now ([run](https://github.com/auto-mobile-oss/simee/actions/runs/52629057982)).
  The pages took about 0.9 s of a boot to make, and emu's peak was about 200 MB (3%) higher.
- Not done: Windows hosts, where emu boots no guest with graphics yet (#247).

### API 29 to 33 on x86-64 Linux

These guests draw with the GLES encoder: the image's GLES driver sends each call to the renderer, which draws it with the host's GL
(#6013). simee's own renderer has a GL there, ANGLE on lavapipe; Google's comes without what API 29 to 32 need. Those four levels
send their calls over the goldfish `opengles` pipe, and the renderer's `stream_renderer_gl_channel_*` functions (from release
`simee-2026.12.31`) take them. API 33 sends them over virtio-gpu.

First boots of a fresh AVD on GitHub runners with KVM (4 vCPUs, 4 GB), 2026-12-29, one each. "Video" is color bars played in the guest
and compared in the host's and the guest's pictures (`scripts/android-decode-check.sh`):

| Image | Boots and draws | Video |
|---|---|---|
| API 29 `default`, `google_apis` | yes | right |
| API 29 `google_apis_playstore` | yes | not checked |
| API 30 `default`, `google_apis` | yes | right |
| API 30 `google_apis_playstore` | yes | not checked |
| API 31 `default`; API 32 `google_apis`; API 33 `default`, `google_apis` | yes | right |
| API 31 `google_apis`, `google_apis_playstore`; API 33 `google_apis_playstore`, `android-automotive`, `android-wear` | yes | not checked since the fix below |
| API 34 `android-desktop`, API 36 `ai-glasses` (GLES encoder too) | yes | right |

They were at `sys.boot_completed` after 13 to 35 seconds. No process crashed but the decoder below.

Without KVM, on simee's own CPU, API 29 didn't finish booting and API 30 was very slow. One first boot each on a GitHub runner,
2026-12-29 ([run](https://github.com/auto-mobile-oss/simee/actions/runs/52614305550)):

| Image | Boot |
|---|---|
| API 36 `ai-glasses` | 62 s |
| API 33 `google_apis` | 94 s |
| API 30 `default` | 730 s, and about 50 s since [#6113](https://github.com/auto-mobile-oss/simee/issues/6113) (below) |
| API 29 `google_apis` | none in 1,500 s: its kernel used PCLMULQDQ, which that CPU didn't offer yet |

API 29 has a 64-bit and a 32-bit zygote, and `system_server` dies when the 32-bit one doesn't answer, which restarts both. While
this CPU interpreted 32-bit code, `default` and `google_apis` restarted this way for 1,500 s even with PCLMULQDQ offered (#6112,
[run](https://github.com/auto-mobile-oss/simee/actions/runs/52794330172)), and `emu` refused to boot them without KVM. Since
#6113 they boot: in 33 s (`default`) and 44 s (`google_apis`), one first boot each on 2026-12-30, without a crash
([run](https://github.com/auto-mobile-oss/simee/actions/runs/52818430184)).

API 30's time went to 32-bit code (its `dex2oat32` and second zygote), which this CPU interpreted: 1,827 of the 2,074 vCPU seconds
a first boot didn't halt. It translates a program's 32-bit code since #6113. Three first boots each, in turns on one hosted runner
on 2026-12-30 ([run](https://github.com/auto-mobile-oss/simee/actions/runs/52801802469)): API 30 `default` took 645 to 670 s
before and 49 to 54 s after; API 36 `default` 50 to 56 s before and 52 to 55 s after. No boot had a crash.

- **Video on API 31 to 33** needs the renderer's YUV cache, which their images ask for: without it the image's decoder crashes. `emu`
  keeps that cache from guests on ANGLE before API 36 unless it can fix their allocator (#4723). Guests on the encoder have it.
- **Composition** is Vulkan's on Linux, where a Mac uses GL for these guests because Vulkan's drew their videos solid green (#1542).
  On lavapipe the pictures were right.
- **API 29 and 30** take their boot settings on the kernel's command line, and `androidboot.boot_devices` names two devices on this board.
  `emu` joins them with a comma; with a space init sees one, links no partition by name, and Android restarts every 6 seconds.
- **Sound** on API 29, 30 and 31 is stock's Intel HDA card, at 00:18.0 here (#6080).
- **arm64 Linux** has no such GL, so `emu` still refuses these images there.

### API 34 on x86-64 Linux

An API 34 image draws with its own ANGLE there. The phones and Automotive were black until the memory was shared (above). What each does now,
on GitHub runners with KVM and lavapipe, 2026-12-26:

| API 34 image | Launcher, Settings, a WebView page | Video | Unfinished screenshots of a still screen | By default |
|---|---|---|---|---|
| Automotive (`34-ext9`, Google APIs) | right | plays, with a fix to its allocator (`sim_core::vendor_fix`) | 0 of 1200 | boots |
| Automotive (`34-ext9`, Play Store) | right | plays, with the same fix (#4729) | not counted | boots |
| Phones (`default`, `google_apis`, Play Store) | right | plays, with a fix to its Vulkan driver | 0 of 7200 with #5355 fixed, 27 of 4800 before | boots |
| Wear OS | right | plays, with the same fix | 0 of 2800, also before #5355 was fixed | boots |
| google-xr | as before | as before | not counted | boots |
| TV | there is no x86-64 image | | | |

- **Unfinished screenshots** came from the renderer (#5355), and the phones need the renderer that fixes it. An app
  may export a `VkFence` as a sync fd and destroy the fence at once. The export reaches the renderer through
  virtio-gpu and the destroy through the ring, so the destroy could be first; the renderer then found no fence to wait
  for and said that the GPU was done. With the fix, a test program saw that for 0 of 800 fences on `default`
  and `google_apis`; without it, for 308 of 800. The counts above are of the home screen on a busy 4-CPU runner,
  1600 a phone image and renderer (22 bad on `default`, 4 on `google_apis`, 1 on the Play Store image before), and with
  the fix also 1200 of Settings on `default` and `google_apis` each. `screencap` was right in all 1200
  captures on API 35 and 800 on API 36 before the fix. Wear OS's Settings on battery (its charging screen moves) was right in all
  2800 captures with either renderer, so that count says nothing about the fix; the test program does: 102 of 400
  fences early on Wear OS before it, 0 of 400 after.
- **Which phones:** those whose Vulkan driver is the build that was checked (`known_34_driver`): `default` r4,
  `google_apis` r14, the Play Store's r14, and its extension levels 8, 10 (r2), 11 and 12. Another build draws with the
  host's GL instead, as API 33 does (#6013).
  Wear OS is held to the same check (r1).
- **Video:** the image's software decoder writes its pictures through the renderer's YUV cache and crashes without
  it. Its pictures are YV12, and the allocator of every API 34 image records no format for them. Automotive's
  Vulkan driver, like API 35's, tells ANGLE that missing format, and SurfaceFlinger aborts (#1542). So `emu` keeps
  the cache off unless it can fix the allocator, and then the decoder is what stops. Automotive's allocator has a
  field for the format, and the fix fills it in. The phones' and Wear OS's have no such field. Their driver
  tells ANGLE Android's own format instead, so nothing aborts with the cache on, but without the recorded one it
  takes the V plane for U: yellow showed as cyan wherever the guest draws the picture. Their fix is in the
  driver (`YV12_COLORS_API34_X86`): with no recorded format it goes by Android's. Color bars were right in the host's
  and the guest's pictures on `default`, `google_apis`, the Play Store images of extension levels 7, 10 and 12, and
  Wear OS. Play Store r6 (September 2023) and level 10's r1 have an older build of the driver and get no fix. With
  `EMU_GUEST_EGL=angle` they boot, but apps get no window surface from their ANGLE (`EGL_BAD_SURFACE`), so Settings, the
  launcher and System UI crash over and over, with or without a fix. Update those images.
- **"Wear OS isn't responding"** was the image's Vulkan driver, not a slow host. A wait on an imported fence with no
  timeout spins forever when the clock passes a whole second during it, the fault API 35's `default` image has
  (#4726). In the ANR's trace the render thread is in that wait, called by ANGLE as it destroys a window. Of 23 fresh
  boots with the shipped driver 8 hung (3 of 16 on a quiet 4-CPU runner, 5 of 7 with four busy loops beside it), and
  Android said so in 3. With the fix (`FENCE_WAIT_WEAR34_X86`) none of 23 did, nor did 23 of Wear OS 36. The
  phones' and Automotive's driver has the same code in `libandroidemu.so`, and gets the same fix. A test program that
  waits on an imported sync fd in a loop hung within seconds in 15 of 15 runs on the three phone images, Automotive and Wear
  OS, and in none of 15 with the fix.
- **The watches' sensor service crashes and restarts**, on Wear OS 34 and 36 alike: 5 times in each of 12 boots, 6 of
  each, in the 2 minutes watched. The images' sensor HAL aborts when an app turns on the wrist tilt sensor (`unexpected sensor
  type: 26`), which the watch's UI does at its start and whenever the screen goes on or off. `emu` lists that sensor on Wear OS because stock does.
  The service is back in under 5 s; the tilt sensor never works, so raising the wrist can't wake the screen.
- `EMU_GUEST_EGL=angle` puts any image on its own ANGLE. `EMU_GUEST_EGL=emulation` and `-feature -GuestAngle`
  take it off, onto the host's GL.
- **When the fix can't be applied** (another build of the file, or `-writable-system`), `emu` says at
  boot that videos won't play.
- **AutoMobile's harness** passes 53 of 54 steps on the phone and tablet (`google_apis`), 49 of 54 on Automotive and 48 of 54 on
  Wear OS, where the same six steps fail on API 36. All the failures are ones expected on API 36 too.

### Post-boot tail of a golden clone (#2720)

What a clone of a settled golden does between `sys.boot_completed` and settled (the API's
`settle` rule: the guest's processes under 10% of one core over 10 s), per guest process. Smoke
numbers: 2026-12-10, M3 Max, release emu with `-no-window -no-audio -logcat '*:I'`, 4 vCPUs and
2 GB per AVD, `google_apis` arm64 images, one device at a time through the boot slot, on a shared
host whose 1-minute load stayed between 40 and 70; the quiet gate wasn't run, so nothing here is a
[benchmarks.md](benchmarks.md) row ([benchmarks-pending.md](benchmarks-pending.md) has the owed
run). Each probe is the API's own (`sim_android::settle::PROBE`, one `adb shell` a second reading
every `/proc/<pid>/stat`); a process's CPU-seconds are its `utime + stime` at settle less at
`boot_completed` (all of it for one started in between). Process names are the kernel's 15-byte
`comm`.

| Clone's first boot | API 36 before | API 36 after | API 35 before | API 35 after |
|---|---|---|---|---|
| tail, `boot_completed` to settled, median | 27.9 s (n=6, 23.2-38.5) | 27.2 s (n=6, 23.1-29.6) | 25.9 s (n=3) | 25.0 s (n=3) |
| guest CPU in the tail, median | 28.8 CPU-s | 26.9 CPU-s | 19.9 CPU-s | 16.9 CPU-s |

"Before" is a golden built by `main` (one boot, stopped at under 25% of the guest busy), "after"
one built with this change (the same, then one reboot and a second settle). API 35's arms and
three of API 36's were interleaved (before, after, before...); API 36's other three per arm ran
one arm after the other. API 35 is lower in all three pairs; API 36 is within its run-to-run
spread, so its tail length doesn't move measurably.

Top processes by CPU-seconds in the tail (medians of the same runs):

| Process (`comm`) | What it is | API 36 before | API 36 after | API 35 before | API 35 after |
|---|---|---|---|---|---|
| `system_server` | the framework | 3.22 | 2.75 | 2.33 | 1.98 |
| `.gms.persistent` | Play services, persistent process | 3.16 | 2.71 | 3.68 | 2.12 |
| `kswapd0` | the kernel reclaiming memory (2 GB guest) | 3.02 | 2.46 | 1.71 | 1.36 |
| `s.nexuslauncher` | the launcher | 2.00 | 2.51 | 1.06 | 1.59 |
| `gle.android.gms` | Play services, main process | 1.42 | 1.35 | 1.20 | 1.05 |
| `.apps.messaging` | Google Messages | 1.36 | 1.04 | 0.89 | 0.69 |
| `surfaceflinger` | the compositor | 1.29 | 2.39 | 0.34 | 0.47 |
| `.android.dialer` | the Phone app (not in API 35's tail) | 0.89 | 0.77 | 0 | 0 |
| `logcat` | the `-logcat` stream to `logcat.txt` | 0.71 | 0.71 | 0.16 | 0.14 |
| `gle.android.tts` | text-to-speech | 0.70 | 0.70 | 0.92 | 0.65 |
| `earchbox:search` | the Google app's search process | 0.69 | 0.61 | 0.85 | 0.73 |

What the tail is: a burst of about 7 s at 3.5 of the 4 cores just after `boot_completed` (the
`BOOT_COMPLETED` broadcast starting every app that listens for it), then 15 to 20 s at 10 to 25%
of one core, which is what keeps the 10 s window from reading quiet. In the last 15 s before
settle the CPU is `system_server` (0.34 CPU-s), Messages (0.34), the launcher (0.20) and
SurfaceFlinger (0.13). None of the work the issue suspected shows up: no `dex2oat` (background
dexopt doesn't run in the tail), the media provider under 0.35 CPU-s, no package scan. The older
"20-90 s at 100-200%" in [farm-android.md](farm-android.md#settled-and-the-benchmark) is from a
loaded Linux host and an older build.

**On x86_64 Linux without a GPU** (2026-12-28, GitHub's `ubuntu-24.04` runners with KVM, API 36 `google_apis`, 4 vCPUs, 720x1280, each arm a new clone of a golden in every
round; quiet: emu under half a core over the next 4 s). With 2 GB and the log as it was, emu is quiet 13.1 s after `boot_completed` on average. Means of the changes paired by round, with twice
their standard error, 63 rounds on 6 runners ([run](https://github.com/auto-mobile-oss/simee/actions/runs/52404475773)):

| Change | Quiet, s | emu's CPU in the first 40 s, CPU-s |
|---|---|---|
| 2.5 GB of memory | -0.71 ± 0.23 | -2.41 ± 0.49 |
| 3 GB of memory | -1.26 ± 0.25 | -4.45 ± 0.55 |
| no log | -0.87 ± 0.23 | -3.22 ± 0.53 |

The log was the part that could go without giving something up: it now leaves through a port instead of a terminal
([the log's own port](#what-emu-changes-in-the-android-image)). The default stays at 2 GB, as more memory is a cost for every device on the host; `-memory 3072` buys the time back.

Each top job, and what was done:

- **The golden builds it (taken).** A clone's later boots used 20 to 26 CPU-s against 26 to 33 for
  its first (API 36, same clones rebooted; 180 s more uptime before a reboot changed nothing), so
  a user data's second boot does one-time work of its own. The golden build now reboots the
  guest once and settles it again before keeping it (`apps/emu/src/golden.rs`): about 30 s more,
  once per image (API 36: 74 s against 42 s; API 35: 102 s against 81 s). Settling the golden
  harder instead (the API's 10% of a core, not 25% of the guest) cost 26 s and changed nothing
  (29.1 s, 27.9 CPU-s on 3 clones) and isn't kept.
- **`profile slim` (unchanged).** On the third boot of API 36 clones (n=3 each, so the same
  boot count): no profile 26.2 s and 24.1 CPU-s; `slim` as it was 26.7 s and 23.2; `slim` plus the
  Google app, Settings' search, Safety Center and Android Auto 26.1 s and 21.4, with `kswapd0`
  from 2.41 to 1.00 CPU-s. Slim shortens no tail: the processes that set its length are kept on
  purpose (Messages for the console's `sms send`, the launcher, the framework). It saves CPU and
  memory pressure. The Google app (three processes, about 1.3 CPU-s a boot; the home screen and
  Settings still worked without it on the clone) stays out of slim anyway: it holds the assistant
  role, the launcher's search bar and the web and voice search intents an app under test may fire,
  and slim disables nothing such an app reaches. Settings'
  search stays (a test of Settings may use it); Safety Center (0.12 CPU-s) and Android Auto (0.02)
  save too little to add.
- **Left alone.** `system_server`, Play services, SurfaceFlinger, the launcher, Messages, the
  dialer and TTS: every profile keeps them (`crates/sim-android/src/profile.rs` says why).
  `kswapd0` is the 2 GB guest's memory pressure, a shape choice. `logcat` is the `-logcat '*:I'`
  stream simee starts every device with (0.7 CPU-s a boot on API 36).

Reproduce: the per-process sampler and its run scripts are not in the repository; the probe is
`sim_android::settle::PROBE`, and `settle {settle_trace: true}` gives the same window from the API.

**What sets the tail's length, and three cuts tried in the golden (second pass).** Smoke numbers:
2026-12-10, the same machine, release emu and flags plus `-verbose`, API 36 `google_apis`, 4 vCPUs
and 2 GB. The host's 1-minute load was 11 to 51 when each boot queued, and the quiet gate wasn't
run. Each arm's clones come from one user data that was booted once more from the golden and
powered off, with or without that arm's step. So every arm is at the same boot count, and the arms
ran interleaved.

| Clone of a golden whose last boot also ran... | tail, median | guest CPU, median |
|---|---|---|
| nothing (the control), n=6 | 27.5 s (25.9-28.0) | 21.0 CPU-s |
| `cmd package bg-dexopt-job`, the stock idle dexopt job (35 s), n=6 | 25.2 s (24.9-30.2) | 22.1 CPU-s |
| `cmd package compile -m speed -f` on the 7 apps at the top of the table (73 s), n=3 | 26.9 s (26.9-27.1) | 19.8 CPU-s |
| `pm disable-user com.google.android.apps.messaging`, n=3 | 23.8 s (22.8-24.0) | 20.9 CPU-s |

- **Google Messages' deferred startup sets the tail's end.** `BugleStartup` (SIM state, RCS
  provisioning, the MMS config) runs about 16 s after `boot_completed`, and the queued startup
  actions (`FixupMessageStatusOnStartupAction`, `ProcessPendingMessagesAction`) run about 6 s after
  that. Each is 0.25 to 0.33 CPU-s at once, with `system_server` answering it. The settle window
  reads quiet about 10 s after the last one. Messages and `system_server` lead the last 15 s of
  every control run. With Messages disabled the tail is 3.7 s shorter, and the guest's CPU doesn't
  change. The launcher, SurfaceFlinger and the composer HAL then lead the last 15 s.
  **Taken (owner decision 2026-12-11).** The golden's build turns Messages off for user 0 after
  its first settle, before its reboot (`apps/emu/src/golden.rs`, `emu_avd::golden::OFF_IN_GOLDEN`),
  so every AVD started from the golden has it off, and leaves `/data/local/tmp/simee-messages-off`
  (`emu_avd::golden::MESSAGES_OFF_MARKER`) in the user data the clones copy. simee's `sms` turns
  Messages back on at a device's first SMS: one adb call before each SMS (at most 10 s) checks for
  the marker, and only where it is is Messages enabled and given the SMS role when no app holds
  it (turning it off took the role away, and turning it on doesn't give it back at once; an app
  under test that took the role keeps it, and API 28 and older have no `cmd role`, which the
  result's `messages_note` says); the marker goes last, so two first SMSs at once both find
  Messages back before they send. The call then waits up to 15 s for Messages' process after the
  SMS and returns `messages_started: true`. A device without the marker (Messages turned off by
  its user, a test or an app under test) is left as it is. The console's own `sms send` (`console`, `adb emu`) doesn't turn it on,
  and a Messages that is off doesn't show what it delivers. Smoke numbers (2026-12-11, the same
  machine, debug `emu`, 4 vCPUs and 2 GB, 1-minute load 5 to 7, no quiet gate, n=3 per arm,
  interleaved, first boot of each clone): API 36 clones of a golden with Messages on settled
  23.9 s after `boot_completed` (22.8-24.9) with 15.7 CPU-s; with it off 20.7 s (17.6-22.0) with
  12.1 CPU-s. The first `sms` to such a clone took 0.57 s and reached Messages (inbox row,
  notification, SMS role back); the second took 0.01 s. A golden built before this change keeps
  Messages on until it is rebuilt. With Messages off, the top of the tail is Play services'
  persistent process (1.6 CPU-s), `system_server` (1.5), `kswapd0` (1.2), the launcher (1.0),
  Play services (0.9), SurfaceFlinger (0.8), TTS (0.7) and the dialer (0.6); none of them is
  turned off without an owner decision.
- **The images ship no AOT code for the apps that run in the tail.** The launcher, SystemUI, Play
  services and Messages are `verify` (`reason=prebuilt`). `dalvik.vm.systemuicompilerfilter` is
  unset, and the images carry no profiles. So `speed-profile` (both `compile -m speed-profile -a` and
  `bg-dexopt-job`) leaves them at `verify`. Compiling them `speed` saved about 1 CPU-s and no tail
  time. It cost 1.27 GB more of `/data` (0.88 to 2.15 GB) and 73 s per golden, and `kswapd0` rose.
  Not taken.
- **`bg-dexopt-job` (inconclusive).** Its median is 2.3 s lower, but its spread covers the
  control's, and its CPU didn't fall. It changed no top app's compile state, so there's no
  mechanism yet. It needs a quiet-host run before the golden runs it.
- **Host side.** In the trickle, `sample <emu pid> 5` shows the vCPU threads in `hv_trap` about 7%
  of the time. `-verbose` counted 10^4 to 10^5 MMIO exits per vCPU for the whole run, so the host
  isn't what holds the guest back. Two simee-side findings came out of this. `-logcat '*:I'`
  dropped 0.3 to 3.8 MB a boot ("logcat bytes dropped (its output fell behind)"). And on this
  host, clones booted to `boot_completed` in 3 s after the first two boots following the golden
  build, against 11 to 12 s for those two. That did not repeat (#3937; smoke, 2026-12-30, M3 Max,
  release `emu` 0.7.1, API 36 `google_apis`, 4 vCPUs and 2 GB, no quiet gate): the first boots of
  the five clones after a golden took 3.1, 3.0, 3.1, 3.1 and 3.5 s (1-minute load about 6), and
  after a second golden 3.8, 3.4, 3.4, 5.8 and 3.9 s (load 51 to 58). With the image's and the
  clone's files dropped from the host's file cache before each boot, three took 3.9, 3.8 and 3.8 s
  (load 64 to 74). So neither the golden build nor a cold cache costs the first clones 8 s. The
  earlier figure came from a debug `emu` on a loaded host; its cause was not found.

### Fold and unfold frames (#3056)

Measured 2026-12-10 on Apple silicon (a loaded host, 1-minute load about 50 on 16 cores; debug
`emu`), API 36 `google_apis` Pixel Fold and dual-screen AVDs, Settings in front: a `display.sock`
client (`hello 300`, `rotates`) logged every record with its arrival time, beside the guest's
`wm size` and `dumpsys window` rotation (polled over adb) and its WindowManager and
ActivityTaskManager log.

- **Before.** The view moved at the console's `fold`, while the guest's display size changed
  only when its `wm size` arrived over adb (about 100 ms later here, its configuration logged with
  it) and its display-change transition played after that (another 210-220 ms, logged as
  WindowManager's `Finish Transition`). Folding with Settings in front, the first folded frame was
  the middle of Settings' unfolded layout (with the lock screen in front: a black frame, or the
  guest's redrawn one). Unfolding, the first unfolded frame was the folded layout as a strip in
  the middle of the whole panel (both unfolds checked), then the guest's own crossfade.
- **After.** The view waits for the guest (`sim_core::fold::ViewFollow`): its frames keep the
  old view until its configuration reports the new size (`mMaxBounds`), its frames are then held
  (readers keep the last old-layout frame) until the display-change transition it sends next
  finishes, and the view goes out with the turn the guest reported last. Over 3 folds and 3
  unfolds on the Pixel Fold and 2 of each on the dual-screen (one folded rotated, one unfolded
  rotated), every first frame at the new size was the guest's new layout, no strip or cropped
  frame was sent, and each turn record came with the first frame it applies to. From the console command to
  that first frame: 390-440 ms folding and 370-390 ms unfolding on the Pixel Fold, 350 and
  295-330 ms on the dual-screen. Unfolded rotation is unchanged: each `rotate` ended in one turn,
  0.5 s after the command, with no extra turns.
- **Limits.** A guest that logs no transitions (before API 34) is held up to 1 s after its new
  configuration; one whose log emu doesn't follow (API 29, 30) gets the view at once, as before,
  and one whose size never arrives gets it after 3 s.

Folding and unfolding while turned, measured 2026-12-11 the same way (a quiet host, 1-minute
load 5-10 on 16 cores; debug `emu`), on a Pixel Fold and a dual-screen AVD (API 36
`google_apis`), Settings in front, auto-rotate on in every posture, one `rotate` before the first
fold, the keyguard dismissed after each fold, and the guest's log read beside the stream:

- **Before.** The guest's log reaches emu after its frames do, and folding while turned the
  Pixel Fold first lays out the folded screen at the old turn, then turns it upright (its
  keyguard won't turn) in a second display change; its rotation line and the first change's end
  share a millisecond. On one fold the folded screen went out sideways (the old turn, as the
  guest drew it) for 350 ms before its turn record; on the next the turn record came with the
  first folded frame, but that frame was still drawn sideways and the one after it was the
  guest's rotation animation. Unfolding while turned, the frame before emu read the guest's new
  size was its rotation animation, sent in the folded view.
- **After.** On a guest that logs its transitions, a fold's frames are held from the console
  command on, not from the guest's new size; a turn the guest makes once laid out at the new
  size makes the view wait for that turn's display change too, whichever order its lines
  arrive in; and, for a fold or unfold made while turned, the view goes out 50 ms after the
  awaited change ends (`sim_core::fold::FINISH_GRACE_NS`), so a turn logged in the same
  millisecond is seen first. A turn alone and a fold made unturned have no grace (#3184), and a
  guest that logs no transitions keeps its old settling time when it turns.
  Over 2 folds and 2 unfolds while turned on each AVD, plus 2 of each with the keyguard in front
  and a fold, 4 `rotate`s, unfold and 4 `rotate`s on the Pixel Fold, every frame at a new size was
  the guest's settled layout, upright, with its turn record. From the console command to that
  first frame: folding while turned 880-950 ms on the Pixel Fold (it waits for the second change),
  unfolding while turned 635-710 ms; with the keyguard in front 425-450 ms both ways; on the
  dual-screen, which stays turned folded, 440-460 ms folding and 375-390 ms unfolding.

Rotation, measured 2026-12-10 the same way (loaded host, 1-minute load 50-120; debug `emu`), on
a Pixel Fold AVD (API 36 `google_apis`) under emu and under the stock emulator 37.2.13, Settings
in front, the keyguard dismissed after each fold, and auto-rotate on in both postures:

- **Against stock.** Folded, both answered `wm size`'s 1080x2092 (stock as its physical size,
  emu as an override of 2208x1840) and turned 270, 270, 90, 0 on four `rotate`s, the configuration
  2092x1080 at `ROTATION_270` on both. Unfolded, both stayed 2208x1840; stock turned 270, 180, 90,
  0 and emu 270, 270, 90, 0: the guest decides once whether it may turn upside down
  (`mAllowAllRotations`) and only forgets it when its physical display changes, which stock's
  second display does and `wm size` doesn't (#104). The earlier "folded, it didn't rotate" was
  Android's per-posture auto-rotate (`device_state_rotation_lock`): auto-rotate turned on while
  unfolded stays off folded, on stock too.
- **Before.** The guest logs a turn about 200 ms before its rotation transition starts and
  re-projects its display; emu turned its frames at the log line. The two frames after the
  turn record were the old projection drawn upside down (or sideways), then two frames of the
  guest's rotation animation, in the rotates checked frame by frame. A screenshot taken right after
  `simee rotate` returned could be either.
- **After.** On a guest that logs its transitions, a turn waits like a fold's view
  (`sim_core::fold::ViewFollow`): its frames are held from the turn until its rotation's
  `CHANGE` transition finishes, and the turn goes out with the new layout. It waits at most
  1 s: a timer shows the turn then on a screen that draws nothing more, and a turn the guest
  undoes before its transition releases the held frames at once. Over
  four `rotate`s folded and four unfolded every streamed frame was upright, and `simee rotate`
  returns once emu shows the turn, so the screenshot after it is the new layout (1840x949
  folded). Left: a turn the guest makes inside another transition (the keyguard going away
  after a fold, rotating to the sensor's side) is logged after its frames and still shows one
  sideways frame, and the frame shown at the transition's end can be the animation's last,
  slightly tilted one.
- **After #3184.** The rotation timings above stand: a plain `rotate` has no 50 ms grace (it
  only applies to a fold made while turned), so its path is the one measured on 2026-12-10. They
  were not re-measured for this change (no device was available); it is covered by unit tests
  in `sim_core::fold`.
- **`fold` waits for the layout (2026-12-11).** `fold`, `unfold`, a posture and a hinge angle
  used to return on the console's OK, in 15-24 ms, while emu still held the old view, so a
  screenshot right after showed the old layout. emu's `fold status` now says `view: waiting`
  while a fold's view or a turn waits for the guest, and `fold` polls it (every 50 ms, up to
  5 s, then an error naming the size the guest didn't reach). On `pixel_fold_37.0` (API 37,
  release emu, Apple silicon), fold and unfold x4 each took 0.5-1.2 s, and every screenshot
  right after was the new layout (949x1840 folded, 2208x1840 unfolded). Rotate x4 folded and
  fold or unfold while turned matched the guest's `cur=` size every time.

## Whole-system profiler (in progress, #186)

emu can sample its vCPUs from outside the guest: PC, exception level and a frame-pointer stack
walked through the guest's own page tables, symbolized against the kernel's kallsyms and the
native libraries' ELF symbols, out as folded stacks (flame graphs) and a Perfetto trace of
`PerfSample` packets. Nothing runs in the guest, and the guest needs no PMU. The pure core is in
(`emu_vmm::profile`: the stage-1 walk, the unwinder and the sampler's schedule;
`sim_core::profile`: symbols and output). The Hypervisor.framework sampler, a `profile_vm`
method and its measured overhead are not done yet. Design, options compared and limits:
[research/vm-profiler.md](research/vm-profiler.md).

## Development

```bash
cargo c && cargo lint && cargo t    # check, clippy -D warnings, tests (no hypervisor needed)
make run AVD=<name>                 # boot with the console on stdout
cd desktop && cargo test            # headless Rune view tests
```

## Fault injection

`fault` and `fault_state` (#165, #2514) put a device in a condition over adb's shell (the stock backend; the native
path, emu's guest channel and an on-device lmk-pressure helper, is not built yet; `fault` has no `backend` parameter and
isn't in `backend::DECLARED` until it is).

- `package_disable`, `package_hide` and `hibernate` (API 31+) take `bundle_id`, read the state back after the command
  (`pm` and `cmd` exit 0 on a refusal) and are recorded in the AVD's `simee/fault.json`, so `reset` puts each back.
- `selinux_permissive` (`setenforce`) and `readonly_data` (`mount -o remount,ro /data`) need root: adbd as root, else `su 0` (a
  `google_apis` or userdebug image; `adb root` is not run), and the error says so when there is none. A device already
  permissive or read-only is left alone, and so is an app already disabled, hidden or hibernated: neither is recorded, so a reset
  doesn't put them back. A reset reads the mode first, so after a reboot (enforcing, writable again) it clears the record instead of failing,
  and it makes `/data` writable before anything else writes to it.
- `package_hide` runs as root the same way: Android 16 refuses `pm hide` to adb's own user (MANAGE_USERS). Without root it is still
  tried, and the refusal is the error.
- `inactive` unplugs the battery first, as Doze and battery saver do: Android calls no app idle while the device charges. Some
  system apps (Google's Clock on API 36) stay active all the same; the answer's `inactive` is what Android says, with a `note`.
- `trim_memory` at a level the process already has or is past answers `already: true`; `am` calls that repeat an error.
- `memory_pressure {mb}` keeps a shell process holding `mb` MiB of random bytes (at most 8192, for an hour at most).
  Stock backend has no helper binary to build, so the holder is a shell variable; peak use while it fills is about twice `mb`.
- `kill_profile {profile, bundle_id}` does what a phone maker's battery manager does to an app: AutoMobile's 21 recipes
  by the same ids (`samsung-deep-sleeping`, `xiaomi-autostart-off`, `huawei-powergenie`, …), as data in
  `sim_core::kill_profile::PROFILES`, plus simee's own `doze-restricted`. `fault_state {profiles: true}` lists them with
  their steps, what each leaves out, and how well it is grounded: most are inferred from community reports. They
  reproduce what the app sees, not the vendor's firmware or its trigger.
  - `on: false`, or `reset`, puts back the battery, buckets, app ops, permissions, hibernation and screen as they were
    before the first step, in reverse. A force-stop can't be undone: open the app.
  - An app op Android keeps at another mode is a `note` in that step's result, not an error: API 36 leaves
    `SCHEDULE_EXACT_ALARM` at `default` for an app that never asked for it.
  - `boot_receivers` predicts whether the app would hear a boot, from its receivers, permission and stopped state. Adb
    isn't allowed to send `BOOT_COMPLETED`.
  - `screen-off-stop` waits a minute with the screen off before it stops the app.
- `integrity` is what the device shows an app's root and emulator checks: AutoMobile's 11 signals. `signals` or a
  `preset` plants or hides an `su`, `Superuser.apk` and `otacerts.zip` as apps see them and sets SELinux's mode;
  `reset` puts it back. The files are overlays in zygote's mount namespace, which each app started later copies, so the
  AVD needs no `-writable-system`, nothing is written to the image, and adb keeps its own `su`. The overlays show in an
  app's `/proc/self/mounts`. `ro.*` properties and `Build` fields are the image's own and stay as they are.
