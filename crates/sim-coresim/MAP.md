# crates/sim-coresim: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the service boundary: `Context` (service + device set), `Device` (lifecycle, apps, settings, orientation, CarPlay), `Display` (framebuffer surface, capture; main or external), `Hid` (touch, buttons, keyboard, the Digital Crown, watch gestures, the Siri Remote's touch surface, CarPlay touches)

- `axserver.rs` (the iOS observe client, #2118: runs `native/axserver.m`, the in-device accessibility helper, on a Unix socket and asks it for every on-screen window's tree; parsing is `sim_core::a11y::ios_ax`. Automation mode, #2120: reports it, asserts it on request under a locked marker, and an assert puts the switches back with the helper run as a one-shot setter once it has exited. Preferences, #2744: `defaults` answers what the device's `defaults` prints, through CFPreferences in one round trip. `act`, #2429: an accessibility action on an element of the last read, by its identity)
- `axwatch.rs` (the iOS watch loop, #2119: the helper's trigger stream and simee's pokes in, `sim_core::a11y::watch`'s debounce, settle and read, a `Change` with its causes out)
- `carplay.rs` (attaching the CarPlay display)
- `dtuhid.rs` (the `dtuhidd` input transport, #2741: an XPC connection from the host to the device's `dtuhidd` digitizer service that answered a barrier; `Hid` sends touches, keys and buttons through it while the device's input switch is set; messages are `sim_core::dtuhidd`'s)
- `launchctl.rs` (the in-device `launchctl` helper's transport, #2740: runs `native/launchctl.c`, which makes launchd's routine calls for the environment, the job list and the system domain's jobs in well under a millisecond, over its stdin and stdout; the framing is `sim_core::launchctl_helper`'s, and a broken helper is killed)
- `nstat.rs` (NetworkStatistics, what `nettop` reads: when each TCP flow was opened). `rt.rs` holds the Objective-C runtime helpers.
