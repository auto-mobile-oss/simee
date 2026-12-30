# The stock emulator's arm64 board (API 36, emulator 37.2)

Captured from a running stock instance (`/sys/firmware/fdt`, `/proc/iomem`, `/proc/interrupts`,
`/sys/block`, `getprop`). simee reproduces the parts the system image depends on.

## Memory map

| Address | Device | Interrupt (SPI → INTID) | simee |
| --- | --- | --- | --- |
| `0x0800_0000` | GICv2 distributor (+ CPU iface `0x0801_0000`, v2m MSI `0x0802_0000`) | — | GICv3 in-kernel: dist `0x0800_0000`, redist `0x080a_0000` |
| `0x0900_0000` | PL011 UART (`ttyAMA0`) | 1 → 33, level | same |
| `0x0901_0000` | PL031 RTC | 2 → 34, level | same |
| `0x0902_0000` | fw-cfg | — | — |
| `0x0903_0000` | PL061 GPIO (power key via gpio-keys) | 7 → 39 | todo |
| `0x0a00_0000 + 0x200·n` | virtio-mmio slot n (32 slots) | 32+n → 64+n, edge | same slots, level |
| `0x0a02_0000` | goldfish_fb | 16 | — |
| `0x0a03_0000` | goldfish_audio | 18 | — |
| `0x0a04_0000` | goldfish_battery | 17 | todo |
| `0x0a05_0000` | goldfish-events keypad | 19 | todo |
| `0x0a06_0000` | goldfish_pipe | 20 | todo (graphics transport) |
| `0x0a07_0000` | goldfish_sync | 21 | todo (graphics fences) |
| `0x1000_0000` | PCIe MMIO window; ECAM at `0x3f00_0000`; 64-bit window `0x8_0000_0000` | INTx map | todo |
| `0x4000_0000` | RAM (`hw.ramSize`; the stock launcher pads 2048 MB to 2560 MB) | — | exactly `hw.ramSize` |

## virtio-mmio slots in use

| Slot | Address | Device | Block name |
| --- | --- | --- | --- |
| 25 | `a003200` | rng | |
| 26 | `a003400` | net (simee: virtio-net, link only so far) | |
| 27 | `a003600` | blk: `system.img` (GPT: vbmeta, super) — `androidboot.boot_devices` | vda |
| 28 | `a003800` | blk: cache | vdb |
| 29 | `a003a00` | blk: userdata (fstab mounts `/dev/block/vdc` on `/data`) | vdc |
| 30 | `a003c00` | blk: encryptionkey.img (GPT: metadata) mounted by path on `/metadata` | vdd |
| 31 | `a003e00` | blk: vendor.img (GPT: vendor) | vde |

simee adds vsock at slot 24 and, for images that enable `VirtioSndCard` and for Automotive, virtio-snd at slot 18,
and with Wi-Fi the mac80211_hwsim radio at slot 13 (stock puts all three on PCI; the guest drivers bind on either
transport). With `-balloon` (off by default) simee also adds virtio-balloon at slot 14, which the stock board leaves
empty; without it the board is unchanged.

With `hw.sdCard=yes` and `-sdcard F`, stock 37.2.13 puts the card at slot 31 and moves vendor, metadata, userdata,
cache and system down one each, while `androidboot.boot_devices` still names slot 27. Measured on an arm64 API 30
image on 2026-12-26: init finds no `/dev/block/by-name/super`, reboots and starts over, 21
times before the run was stopped. simee puts the card at slot 11, described last, so it is `vdf` (which `fstab.ranchu` has vold manage as
`sdcard`) and the other five keep their slots and names (#3592).

## PCI devices (stock)

virtio-snd, 2× virtio-console (logcat on `hvc1`, modem/bluetooth/uwb vports), 11× virtio-input,
goldfish address space (`607d:f153`, host-visible memory for graphics), virtio-wifi
(mac80211_hwsim, see [Wi-Fi](#wi-fi)), virtio-vsock (guest CID 77).

The virtio-console ports (`/sys/class/virtio-ports/*/name`, emulator 37.2.13, 2026-11-25):

| Stock port | Name | Guest device | simee (one device, slot 19) |
| --- | --- | --- | --- |
| `vport8p0` | (console) | `hvc0` | port 0 |
| `vport8p1` | (console) | `hvc1`, goldfish-logcat | port 2 |
| `vport8p2` | `uwb`, a named console port (a plain named port on `/dev/uwb0` images) | `hvc2`: the UWB HAL opens the tty (`/dev/uwb0`, the vport, on canary images) | port 3 |
| `vport8p3` | `bluetooth` | `/dev/bluetooth0`, `bt_vhci_forwarder` | port 4 |
| `vport9p1` | `modem` | the radio HAL | port 1 |
| none | none, and no console | goldfish-logcat, instead of `hvc1` (#2720) | port 11, only when emu has changed the service to use it |

The guest finds ports by name and numbers console ports in port order, so only the console
ports' relative order matters (uwb must be the third). Images whose `vendor-build.prop` sets
`ro.vendor.uwb.dev=/dev/uwb0` (android-canary-20261104) get `uwb` as a `virtserialport`
instead, on stock (37.2.13, which reads that property) and simee alike. The API 37.2 watch image opens
`/dev/uwb0` too but ships no `vendor-build.prop`: there simee reads the image's `init.ranchu.rc` (#5676). Stock serves bluetooth and uwb from
netsimd; simee from a built-in controller with no peers (docs/research/bluetooth.md).

The touch screen, `adb shell getevent -p` and `dumpsys input` on the same AVDs under both
(emulator 37.2.13, 2026-11-26; API 36 phone 720×1280, API 36 tablet 2560×1600, API 37 Wear 454×454):

| Device | Stock (identical on all three) | simee (identical on all three) |
| --- | --- | --- |
| `virtio_input_multi_touch_1` | keys `BTN_TOOL_RUBBER`, `BTN_STYLUS`; `ABS_X`/`ABS_Y`/`ABS_MT_POSITION_*` 0..32767 whatever the display, `ABS_Z` 0..1, `ABS_MT_TOUCH_MAJOR`/`MINOR` 0..2147483647, `ABS_MT_ORIENTATION` 0..90, `ABS_MT_SLOT` 0..10, `ABS_MT_TOOL_TYPE` 0..15, `ABS_MT_TRACKING_ID` 0..65535, `ABS_MT_PRESSURE` 0..1024; `SW_LID`; no input props; ids 0000:0000 v0 | the same, except no keys: stock's `BTN_TOOL_RUBBER` and `BTN_STYLUS` are left off. Deliberate (#4182): stock has the same bug. Those keys give the screen Android's `STYLUS` source, the IME lists it as a stylus device, and every tap on a text field opens Gboard's "Try out your stylus" sheet instead of the keyboard (checked on stock 37.2.13 and emu, android-36 google_apis arm64, [PR #4211's comment](https://github.com/auto-mobile-oss/simee/pull/4211#issuecomment-7685054081) and its evidence). With them left off the device is `TOUCHSCREEN` only, the keyboard opens and `MT_TOOL_PEN` hover, down, move and up still work. Once any device has the stylus source, Gboard treats finger taps as pen taps again, so the keys live on a separate device (the next row) that exists only when asked for |
| the stylus device (`hw.stylus=yes` in the AVD's `config.ini`; default off) | none: stock's pen rides on the touch screen | `virtio_input_stylus` on virtio-mmio slot 12 (an empty slot otherwise): `BTN_TOUCH`, `BTN_TOOL_PEN`, `BTN_TOOL_RUBBER`, `BTN_STYLUS`, `ABS_X`/`ABS_Y` 0..32767, `ABS_PRESSURE` 0..1024, `INPUT_PROP_DIRECT`. The console `pen` and `Device::stylus` send to it when present, so the eraser and barrel button work; apps then see a stylus device and Gboard's onboarding comes back for finger taps. Without it `pen ... eraser` and `pen ... button` answer `KO` naming `hw.stylus`, and a plain pen still goes through the screen's `MT_TOOL_PEN` |
| guest's view of it | classes `KEYBOARD \| TOUCH \| TOUCH_MT \| SWITCH`; `DIRECT`, `TOUCH_SCREEN` (no input properties: the image's `virtio_input_multi_touch_1.idc` sets `touch.deviceType = touchScreen`, found in every local vendor image from API 31 to 37; without that file, or under another device name, Android would treat it as a pointer); size calibration `GEOMETRIC`, orientation `interpolated`; `RawToDisplay` scale 2560/32768 | the same |
| a finger (stock: its mouse, gRPC `sendMouse`; simee: console `touch`, `display.sock`, the desktop) | down: tracking id (= slot), position, pressure 1024, touch major and minor 0x500; a move: the position that changed; the lift: pressure 0, tracking id -1. Cooked (`dumpsys input`): pressure 1.0, touch major 81.25 on the tablet | the same events and cooked values |
| pixel → axis | `p × 32767 / size`, truncated: a tap at (100, 200) reaches apps at (99.922, 199.951), left of and above the pixel asked for | the smallest value at or past `p × 32768 / size` (Android's mapping back): (100, 200) arrives as (100.000, 200.000), and every pixel of a 2560, 1600, 1280, 720 or 454 axis comes back as itself plus under a pixel. Deliberate: stock's lands outside a view whose edge is the pixel tapped |
| a pen | pen slot 10, tool type pen or `MT_TOOL_MAX` + `BTN_TOOL_RUBBER`, `BTN_STYLUS`; gRPC pressure as sent (0..1024). Hovering sends no tracking id, so the guest sees no hover (`dumpsys input`: no pointer) | the same axes and tool type, but no `BTN_TOOL_RUBBER` or `BTN_STYLUS` events: the eraser and the barrel button are refused unless the stylus device is on (above). A hovering pen takes the slot's tracking id at zero pressure, so apps get hover events (deliberate: more than stock). The console's `pen ... pressure N` is 1..255, scaled to 0..1024; a press without one is stock's 0x81 |
| slot count on API 30 (kernel 5.4; 5.10 does the same) | the same `getevent -p` as above on the API 30 `google_apis` image, classes `TOUCH \| TOUCH_MT \| SWITCH`, configuration `finger` (2026-11-26). That kernel's virtio_input takes the slot count from `ABS_MT_TRACKING_ID`'s config max, then sets the slot axis to 0..slots-1 and the tracking id to 0..65535 itself: stock's slots 0..10 put its tracking id max at 11 | the tracking id's config max is 11 too. With 65535 (before #93) the 5.4 kernel sized 65535 slots, its 5 MiB event buffer failed (`virtio_input: probe of virtio1 failed with error -12`), and the guest had no touch screen (`notouch`: every accessibility gesture canceled). Kernels from 5.15 take the slots from `ABS_MT_SLOT`, so API 33+ see no change |
| how many | 11 (`virtio_input_multi_touch_1`..`_11`), one per display: the guest's `com.android.emulator.multidisplay` associates `_2`..`_11` with its virtual displays (`AssociatedDisplay: displayId='virtual:com.android.emulator.multidisplay:…'`), which a single-display device doesn't have, so they take no input | 1. Deliberate until simee has multiple displays: the extra ten would sit on no display |

## Intel HDA (API 29, 30 and 31)

API 29, 30 and 31 images don't enable `VirtioSndCard` (29 and 30 have no virtio-snd driver; 31's
kernel loads one but has no device for it); stock gives them `-soundhw hda` instead (QEMU's
`intel-hda` with an `hda-duplex` codec). From running stock instances (emulator 37.2.13,
`google_apis` arm64 API 29 and 30, 2026-12-07; API 31, 2026-12-09: the same function, BAR0, MSI and
card 0, `/proc/asound/card0/codec#0` `QEMU Generic`):
`/sys/bus/pci/devices`, the function's config space, `/proc/asound`, `/proc/interrupts` and
`/proc/device-tree/pcie@10000000`.

| | Stock (API 29, 30 and 31 alike) | simee (#2269; API 31: #2094) |
| --- | --- | --- |
| Function | 00:01.0, `8086:2668` (ICH6), class `0x040300`, revision 1, subsystem `1af4:1100` | the same |
| BAR0 | `0x1000_0000`, 16 KiB, 32-bit | the same |
| Interrupt | INTA (pin 1) in config space, but the driver uses MSI through the GICv2m frame at `0x0802_0000` (`MSI 16384 Edge snd_hda_intel:card0`; the MSI capability at `0x60`) | INTA, level, on SPI 4 by stock's interrupt-map (`GICv3 36 Level`): emu's in-kernel GICv3 has no MSI frame on arm64, so the driver falls back to INTx |
| PCIe interrupt-map | `interrupt-map-mask = <0x1800 0 0 7>`; device d's pin p to SPI `3 + (d + p - 1) % 4`, level high, for d 0 to 3 | the same 16 entries, only when HDA is present (API 32 and later: no interrupt-map, as before) |
| Codec | address 0: `QEMU Generic`, vendor `0x1af40022`, revision `0x100101`; node 2 stereo output (wcaps `0x1d`, amp out `ofs=0x4a nsteps=0x4a stepsize=3 mute`), 3 line-out pin (`0x00004010`), 4 stereo input (`0x10011b`), 5 line-in pin (`0x00805020`); 16-bit PCM at 8–96 kHz | identical `/proc/asound/card0/codec#0` |
| ALSA | card 0 `HDA Intel`, `pcmC0D0p` and `pcmC0D0c` (Generic Analog) | the same |
| Driver | API 30 and 31: `snd-hda-*.ko` modules; API 29: built in | the same |
| The rest of PCI | goldfish address space at 00:0b.0 (BAR0 `0x1000_d000`), the virtio inputs, consoles and Wi-Fi | with HDA, the goldfish address space moves to 00:0b.0 and `0x1000_d000` too; without it, it stays at 00:01.0 and `0x1000_0000` |

At rest the guest leaves the codec's amps muted (ALSA's `Master Playback Switch` off, amp-out
`[0x80 0x80]`, on stock and simee alike); the audio HALs set the mixer to full volume, unmuted
(`[0x4a 0x4a]`), when they open the card. API 29's HAL keeps card 0's capture stream running
from boot (16 kHz stereo, 240-frame periods: about 67 interrupts a second on both).

## Wi-Fi

From a running stock instance (emulator 37.2.13, API 36 `google_apis`, 2026-11-29): `iw dev`,
`cmd wifi status`, `dumpsys connectivity`, `/sys/bus/virtio/devices`, and `tcpdump` on `wlan0`
through a reconnect. (`ip link set hwsim0 up`, the radio's monitor interface, rebooted that guest
twice, so the 802.11 frames themselves weren't captured.)

| | Stock | simee (#836) |
| --- | --- | --- |
| Device | `virtio-wifi-pci`: virtio id 29 (`0x001d`, mac80211_hwsim), driver `mac80211_hwsim` | the same device on virtio-mmio slot 13 |
| Guest side | bootconfig `androidboot.qemu.virtiowifi=1`; boot property `net.wifi_mac_prefix=<console port>`, which `init.ranchu-net.sh` passes to `mac80211_create_radios 1 <prefix>`; cmdline `mac80211_hwsim.radios=0` | the same |
| `wlan0` | `02:16:44:00:00:00` on port 5700 (`02:<port>:00:00:00`) | the same |
| Network | open (`[ESS]`), SSID `AndroidWifi`, BSSID `02:15:b2:00:00:01`, 2437 MHz (channel 6), legacy (no HT), DTIM 2, short slot, beacon interval 97 TU as `iw` reports it, signal -50 dBm; the AP is an embedded hostapd | the same, beacon interval 100 TU; an AP in emu (`crates/emu-vmm/src/net/wifi/`) |
| Saved network | added at every boot by `com.google.android.googlesdksetup` (forgetting it and rebooting brings it back) | the same app adds it |
| Address | a second slirp, `user,id=virtio-wifi,dhcpstart=10.0.2.16`: `wlan0` got 10.0.2.28/24 on that boot (slirp's lease table), router and server 10.0.2.2, DNS 10.0.2.3 and 10.0.2.4, a day's lease; IPv6 by slirp's RA (`fec0::/64`) | a second NAT and its DHCP: 10.0.2.16/24, router 10.0.2.2, DNS 10.0.2.3, a day's lease; no IPv6 (the NAT has none) |
| Link speed | 1–2 Mbps reported (`iw`: rx 2.0, tx 1.0 MBit/s; 332k tx retries in 2 minutes) | 54 Mbps both ways, no retries (every frame to the AP is acknowledged) |
| Default network | Wi-Fi (`wlan0`, validated), with `eth0` (10.0.2.15) still up behind the radio HAL | the same |

## Console `redir`

From a running stock instance (emulator 37.2.13, API 35 `google_apis`, 2026-12-10), each reply as
the console sent it (`\r\n` line ends, shown as line breaks). simee's replies are the same
(`apps/emu/src/console.rs`, `crates/sim-core/src/redir.rs`; #3149) except where the table says.

| Command | Stock | simee |
| --- | --- | --- |
| `redir`, `redir <unknown>` | the group's help: `allows you to add, list and remove UDP and/or PORT redirection from the host to the device`, the `redir add tcp:5000:6000` example, the sub-commands `list`, `add`, `del`, `add-ipv6`, `del-ipv6`, then `KO: missing sub-command` (`KO:  bad sub-command`, two spaces, for an unknown one) | the same |
| `redir list` | `no active redirections`, then `OK`; or a line per redirection in the order added, `ipv4 tcp:15000 => 5000 ` (`%s %s:%-5d => %-5d`), then `OK` | the same |
| `redir add tcp:15000:5000`, `udp:...` | `OK`; a listener on `127.0.0.1:15000` (UDP: a socket bound there) | the same |
| `redir add tcp: 15005:+5000` | `OK` (the ports are read with `strtol`: blanks and a sign are taken) | the same |
| the same protocol and host port again | `KO: host port already active, use 'redir del' to remove first` | the same |
| a host port in use | `KO: can't setup redirection, port probably used by another program on host` | the same |
| `redir add`, `tcp:15000`, `tcp:x:5000`, `tcp:1:2x`, `sctp:1:2` | `KO: bad redirection format, try (tcp\|udp):hostport:guestport` | the same |
| `redir add tcp:70000:5000`, `tcp:0:5000`, `tcp:15003:0`, `tcp:-1:5000` | `OK`, listed as typed (`tcp:0` listens on a random port) | `KO: can't setup redirection, port probably used by another program on host`: a port outside 1..=65535 is refused |
| `redir del tcp:15000` | `OK`; the port refuses connections at once | `OK`; the port closes at the NAT's next pass (it is woken) |
| `redir del tcp:15009` (none) | `KO: can't remove unknown redirection (tcp:15009)` | the same |
| `redir del`, `tcp:15000:5000`, `foo` | `KO: bad redirection format, try (tcp\|udp):hostport` | the same |
| `redir add-ipv6 tcp:15006:5000`, `del-ipv6` | `OK` (a listener on `[::1]:15006`, which `del-ipv6` answered `OK` to but left listening) | `KO: IPv6 redirection is not implemented in simee yet (its NAT has no IPv6)` |
| a connection to the host port | reaches a guest `toybox nc -l -p 5000`; bytes both ways | the same; the guest sees it from 10.0.2.2 at the host client's port (slirp's mapping for a loopback client) |

## Kernel command line and bootconfig

Kernel, stock's `-show-kernel` command line (its `console=ttyAMA0,38400` and `printk.devkmsg=on`
appear only in that mode, so that's the mode this capture was taken in): `8250.nr_uarts=1
no_timer_check console=ttyAMA0,38400 keep_bootcon earlyprintk=ttyAMA0 ndns=2 loop.max_part=7
printk.devkmsg=on bootconfig mac80211_hwsim.radios=0` plus the image's `kernel_cmdline.txt`. The
console parameters depend on the mode (`SetupParameters.cpp` `setupVirtualSerialPorts`, QEMU2
on ARM): `keep_bootcon earlyprintk=ttyAMA0` always; `console=ttyAMA0,38400` only with
`-show-kernel`, else `console=0` and the serial port backed by `null`; `printk.devkmsg=on`
(`main-kernel-parameters.cpp`) only with `-show-kernel`, `-shell` or `-shell-serial`. simee
always passes the `-show-kernel` set and, without `-show-kernel`, adds `loglevel=3` (critical
messages and panics only; docs/farm-android.md).

Bootconfig is appended to the ramdisk. Keys: `androidboot.hardware=ranchu`,
`boot_devices=a003600.virtio_mmio`, `qemu=1`, `qemu.avd_name`, `serialno`, `veritymode`,
`vbmeta.{digest,hash_alg,size}` (from `VerifiedBootParams.textproto`),
`dalvik.vm.heapsize=576m`, `qemu.skin=WxH`, `qemu.vsync`, `logcat`, `opengles.version`,
`hardware.gltransport=pipe`, `hardware.vulkan=ranchu`, `qemu.adb.pubkey`,
`qemu.settings.system.screen_off_timeout`, `qemu.virtiowifi`, `qemu.camera_*`, `qemu.hwcodec.*`.
A round screen adds `emulator.circular=1`.

## Boot properties, keys and sensors (from the emulator source, emu-master-dev)

- `qemud:boot-properties` serves `boot.prop`'s lines (the AVD directory's, else the system
  image's) and the host's own: `qemu.hw.mainkeys` is `hw.mainKeys` (hardware-properties.ini
  default yes: no navigation bar), `qemu.sf.lcd_density`, `qemu.timezone`. A truthy
  `ro.emulator.circular` there sets `hw.lcd.circular`, which becomes bootconfig
  `androidboot.emulator.circular=1` (android-qemu2-glue/main.cpp, userspace-boot-properties.cpp).
- The virtio keyboard is `qwerty2`, ids 0627:0001 (hw/input/virtio-input-hid.c), so the guest
  uses goldfish's `qwerty2.kl`. It reports QEMU's qcode keys plus HOME, BACK, SEND, END, SOFT1/2,
  VOLUMEUP/DOWN, POWER, SEARCH, SLEEP, CENTER (232, DPAD_CENTER), GREEN (399), MOVE_HOME/END
  (452/453), APP_SWITCH (580) and STEM_PRIMARY..ASSIST (581–585); it also advertises EV_REP and
  three LEDs. The console's `KEY_*` names are hw-events.h's; codes may also be numbers.
- The rotary's unit is a degree (`virtio_input_rotary.idc`: `device.res = 57.295`); gRPC turns
  15 per click.
- `list-sensors` is built from the `hw.accelerometer`/`hw.gyroscope`/`hw.sensors.*` flags (on by
  default except RGBC light, heart rate, wrist tilt), `hw.sensor.hinge` (angles 1 and 2 by
  `hw.sensor.hinge.count`), and heart rate and wrist tilt forced on for Wear at API 28+
  (android/hw-sensors.cpp).

## CPU features (beyond stock)

Stock shows the guest the host's `ID_AA64PFR1_EL1` with BTI (`BT`, bits 3:0) cleared at every
API level: an M3 guest's `/proc/cpuinfo` has no `bti`. emu keeps the host's BT field from API 33
up and clears it below 33 and when the AVD's level is unknown (`guest_id_aa64pfr1` in
`crates/emu-vmm/src/vcpu.rs`). Below 33 it stays hidden because API 31's bionic maps BTI-marked
libraries with `PROT_BTI`, which WebView 91's renderer sandbox kills (#2178). Every other field
is the host's. Decided 2026-12-07 (#2271). Minor releases count as their major level: 36.1 and 37.x
images see BTI from #5199 on. On an
M3 Max, API 33 (google_apis) and 37.0 (Wear) boot with `bti` in `/proc/cpuinfo` (2026-12-25); the API 30 and 36
boots are not yet checked.

## The x86_64 board, seen from the guest

`scripts/ci/x86-guest-compare.sh` boots API 36 `default` x86_64 on simee's own board and on
stock (emulator 37.3.10), and `scripts/ci/x86-guest-differences.toml` lists every difference with its
reason (#4822; first run 2026-12-25). From stock's tables and sysfs there:

- The DSDT's COM1 (#2301): `_HID` `PNP0501`, `_UID` 1 and a `_CRS` (I/O `0x3f8`, 8 ports, IRQ 4)
  byte for byte the same as emu's. Stock writes `_UID` as `OneOp` where emu writes a byte constant, the
  same number to the guest. Its `_STA` reads the port's enable bit from the PIIX and answers 0x0f; emu
  has none, which ACPI defines as 0x0f. Stock's sits under `\_SB.PCI0.ISA`, emu's under `\_SB`. Both
  guests bind `ttyS0` to it.
- The goldfish address space is a PCI function of class `0x00ff00` (other) with subsystem `1af4:1100`; emu's has both since
  2026-12-30.
- The goldfish devices are ACPI devices at fixed addresses: the battery `GFSH0001` at `0xff010000`
  (interrupt 16), the pipe `GFSH0003` (interrupt 18), `goldfish_sync` `GFSH0006` (interrupt 21).
- The guest's clock source is kvm-clock and its CPU a model of stock's own ("Android virtual
  processor", no AVX, no TSC deadline timer).

## Facts that cost time to find

- Fresh userdata is a qcow2 image that already contains an **empty ext4 filesystem**. The
  `/data` fstab entry isn't `formattable`, so a blank disk sends vold down `mountFstab` with no
  metadata key and init reboots into recovery. With a filesystem present, init mounts it, sees
  metadata encryption, and calls `encryptFstab`, which encrypts it in place.
- Current adbd has no qemu-pipe transport. It listens on guest `vsock:5555` (and `tcp:5555`),
  so the host opens the vsock connection when an adb client connects to `console + 1`.
- Other non-graphics guest pipes connect over vsock to host CID 2, port 5000, and send
  `pipe:<name>\0`. Names seen: `qemud:boot-properties`, `qemud:sensors`, `qemud:camera`,
  `QemuMiscPipe`. Graphics pipes (`opengles`, `GLProcessPipe`, `refcount`) never use vsock:
  they need `goldfish_pipe` or virtio-gpu.
- The image's EGL is `emulation` (gfxstream). `libEGL_angle` is present but sits on
  `vulkan.ranchu`, which also forwards to the host. There is no guest-only software renderer.
