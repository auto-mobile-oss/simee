# crates/sim-coresim: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the service boundary: `Context` (service + device set), `Device` (lifecycle, apps, settings, orientation, CarPlay), `Display` (framebuffer surface, capture; main or external), `Hid` (touch, buttons, keyboard, the Digital Crown, watch gestures, the Siri Remote's touch surface, CarPlay touches)

- `ax.rs` (a device's accessibility tree read the way idb's `ui describe-all` does (#671): `AXPTranslator` with a bridge-token delegate, no agent in the device or app)
- `axserver.rs` (the iOS observe client, #2118: runs `native/axserver.m`, the in-device accessibility helper, on a Unix socket and asks it for every on-screen window's tree; parsing is `sim_core::a11y::ios_ax`; a read the interface turned under is made again, #4455. Automation mode, #2120: reports it, asserts it on request under a locked marker, and an assert puts the switches back with the helper run as a one-shot setter once it has exited. Preferences, #2744: `defaults` answers what the device's `defaults` prints, through CFPreferences in one round trip. `act`, #2429: an accessibility action on an element of the last read, by its identity)
- `axwatch.rs` (the iOS watch loop, #2119: the helper's trigger stream and simee's pokes in, `sim_core::a11y::watch`'s debounce, settle and read, a `Change` with its causes out; a turn of the interface alone is a change too, #4455)
- `bundle.rs` (the simulator service as `sim-bundle`'s iOS `Service` (#421), so export and import read and make devices in process)
- `carplay.rs` (attaching the CarPlay display)
- `coalition.rs` (the CPU time of a process's coalition, which the kernel tells any user, #3987)
- `display.rs` (the framebuffer: a retained `IOSurface` handle for zero-copy display, its change counter and capture)
- `dtuhid.rs` (the `dtuhidd` input transport, #2741: an XPC connection from the host to the device's `dtuhidd` digitizer service that answered a barrier; `Hid` sends touches, keys and buttons through it while the device's input switch is set; messages are `sim_core::dtuhidd`'s)
- `error.rs` (`Error` for service calls, `Unavailable` naming the missing private class, method or symbol and the Xcode to pin)
- `external.rs` (the external screen as a plain display, #6423: its state and sizes, on at a size, off; refused while CarPlay has it)
- `hid.rs` (HID input: touches, buttons, keys and each form factor's own inputs (Siri Remote, Digital Crown, CarPlay screen, pointer, Pencil), via `dtuhidd` once the device uses it; the messages are `sim_core::indigo`'s)
- `hid_builders.rs` (SimulatorKit's own builders of the same messages: `SIMEE_HID_BUILDERS=1` sends theirs, and a test compares every message with the installed Xcode's)
- `hinge.rs` (the iPhone Duo's hinge at any angle (#887): the in-device relay program feeding `locationd` vendor-defined HID events)
- `host.rs` (kernel values for `sim-host`: `sysctlbyname` reads, thermal state and low-power mode, one call each, no process spawned)
- `launchctl.rs` (the in-device `launchctl` helper's transport, #2740: runs `native/launchctl.c`, which makes launchd's routine calls for the environment, the job list and the system domain's jobs in well under a millisecond, over its stdin and stdout; the framing is `sim_core::launchctl_helper`'s, and a broken helper is killed)
- `line_program.rs` (a program in the device that takes a line per event on stdin and answers each: started, written by its own thread, killed when it hangs; the hinge relay's and the Pencil's)
- `nstat.rs` (NetworkStatistics, what `nettop` reads: when each TCP flow was opened). `rt.rs` holds the Objective-C runtime helpers.
- `pair.rs` (watch-phone device pairs (#423): `SimDevicePair`s listed, checked, made, activated and removed in process)
- `pasteboard.rs` (a device's pasteboard through CoreSimulator's `SimPasteboardInterface` and a host pasteboard of its own, #2535: read and write in a few ms, no `simctl`, the host's clipboard untouched)
- `pencil.rs` (the Apple Pencil with pressure, tilt and hover, #4124: `native/pencil.m`, an in-device program that owns the virtual stylus digitizer, and where its tip was left)
- `procs.rs` (host processes through libproc: the process table, a process's arguments and its CPU time split by QoS, instead of spawning `ps`)
- `service.rs` (the service context: the developer directory, SimulatorKit loading, device sets and devices)
- `surface_port.rs` (IOSurfaces between processes over Mach: how an emulator hands simee a frame without copying (`emu -gpu metal`, #356))
- `videotoolbox.rs` (VideoToolbox: the real-time H.264 compression session over framebuffer surfaces and the persistent decompression session (H.264, VP9) behind the player (#1055))
- `watch.rs` (host file changes through kqueue, so a preferences feed wakes on a cfprefsd write instead of polling)
