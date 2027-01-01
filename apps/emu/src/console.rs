//! The emulator console: a line-oriented TCP control channel on the console port, as used by
//! `adb emu <cmd>` and test harnesses. Same framing and replies as the stock console
//! (`OK` / `KO: <reason>`, CRLF line endings, token auth from `~/.emulator_console_auth_token`).
//!
//! It builds everywhere so its commands are tested on any host; only Apple silicon serves it.
#![cfg_attr(not(hv), allow(dead_code))]
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use emu_vmm::Inputs;
use sim_core::frame::encode_rgba;
use sim_core::screenshot::Shape;

pub struct ConsoleInfo {
    pub avd_name: String,
    /// `-id`'s value, which `avd id` answers; the AVD's name without one, as stock.
    pub instance_id: Option<String>,
    pub stop: Arc<AtomicBool>,
    pub display: Option<Arc<emu_vmm::display::FrameStore>>,
    pub inputs: Arc<std::sync::Mutex<Option<emu_vmm::Inputs>>>,
    /// Held across every `xr pointer` phase, a click's press, hold and release included, so a
    /// concurrent pointer command can't land between them. Separate from `inputs`: other
    /// console commands stay responsive during the hold.
    pub pointer: std::sync::Mutex<()>,
    pub sensors: Arc<emu_vmm::pipe::sensors::Sensors>,
    pub clipboard: Arc<emu_vmm::pipe::clipboard::Clipboard>,
    pub fingerprint: Arc<emu_vmm::pipe::fingerprint::Fingerprint>,
    pub gps: Arc<emu_vmm::pipe::gps::Gps>,
    pub battery: Arc<emu_vmm::devices::goldfish_battery::Battery>,
    pub telephony: Arc<emu_vmm::telephony::Telephony>,
    /// The `qemud:xr_service` link, on Android XR images.
    pub xr: Option<Arc<emu_vmm::pipe::xr::Xr>>,
    pub car: Option<Arc<emu_vmm::pipe::car::Car>>,
    /// What `network speed|delay` asked for (seeded by `-netspeed`/`-netdelay`). Reported by
    /// `network status` and shared with the guest's NAT, which shapes its traffic by it.
    pub network: Arc<std::sync::Mutex<sim_core::network::Conditions>>,
    /// When each TCP connection through the guest's NAT started (`network flows`).
    pub nat_flows: Arc<std::sync::Mutex<sim_core::network::NatFlows>>,
    /// The `redir` table: host ports eth0's NAT forwards to the guest.
    pub redirects: Arc<emu_vmm::net::redirect::Redirects>,
    /// The tap on the sound card's playback (`audio capture`).
    pub audio: Arc<emu_vmm::audio::tap::Tap>,
    /// The tee of that tap into `<avd>/simee/audio-<pid>-tee.ring` (`audio tee`, #1058); `None`
    /// when the state directory can't be made.
    pub audio_tee: Option<Arc<emu_vmm::audio::tee::Tee>>,
    /// What the guest's microphone hears (`audio mic`, #2520).
    pub mic: Arc<emu_vmm::audio::mic::Mic>,
    /// The simulated BLE peripheral in the guest's radio range (`ble`, #2524).
    pub ble: Arc<emu_vmm::bt::ble::Ble>,
    /// A foldable's hinge (`fold`, `unfold`, `posture`).
    pub fold: Option<Arc<crate::fold::Foldable>>,
    /// The virtio-balloon's handle (`-balloon`), for `memory`.
    pub balloon: Option<Arc<emu_vmm::virtio::balloon::Control>>,
    /// The guest's RAM as booted (`-memory` or the AVD's `hw.ramSize`): `memory target` never
    /// asks the balloon for more than this less its headroom, even before the guest says its own.
    pub guest_ram_bytes: u64,
    /// An x86_64 guest: its board has no balloon device, whatever `-balloon` says.
    pub software_mode: bool,
    /// The guest may turn its display without emu knowing (`crate::instance::rotation_unknown`):
    /// `rotation` says `unknown`.
    pub rotation_unknown: bool,
    /// The guest's clock (`clock`); unbound, and so applying nothing, where no hypervisor
    /// backend drives it.
    pub clock: Arc<emu_vmm::clock::GuestClock>,
    /// The whole-system profiler (`profile`), and the directory its profiles are written to
    /// (`<avd>/simee/`; `None`: nowhere to write, so `profile start` refuses).
    pub profiler: Arc<emu_vmm::profile::hub::Hub>,
    /// Disks whose writes wait for space on the host (`disk status`).
    pub disk_waits: Arc<emu_vmm::virtio::blk::Waits>,
    pub profile_dir: Option<std::path::PathBuf>,
}

/// What the console's network commands work on: a virtual machine's NAT or a container's.
pub struct NetState<'a> {
    pub network: &'a std::sync::Mutex<sim_core::network::Conditions>,
    pub nat_flows: &'a std::sync::Mutex<sim_core::network::NatFlows>,
    pub redirects: &'a emu_vmm::net::redirect::Redirects,
}

/// `network`, `proxy set|clear` and `redir`; none for any other command.
pub fn net_command(net: &NetState<'_>, words: &[&str]) -> Option<String> {
    Some(match words {
        ["network", rest @ ..] => network(net, rest),
        ["proxy", "clear", ..] => proxy(net, None),
        ["proxy", "set", url, ..] => proxy(net, Some(url)),
        ["redir", rest @ ..] => redir(net, rest),
        _ => return None,
    })
}

/// Stock's reply to a command group without, or with an unknown, sub-command: the group's
/// description and sub-commands (`dump_help`), then the KO.
fn sub_help(description: &str, subcommands: &[(&str, &str)], ko: &str) -> String {
    let mut s = format!("{description}\r\n\r\navailable sub-commands:\r\n");
    for (name, what) in subcommands {
        s.push_str(&format!("    {name:<15}  {what}\r\n"));
    }
    s.push_str("\r\n");
    s.push_str(ko);
    s
}

/// `network status|speed <speed>|delay <latency>` (stock syntax and replies; names and
/// values in [`sim_core::network`]). Stock reads the whole rest of the line as the argument.
/// simee adds `network loss <percent>|<up>:<down>|none` (stock has no loss command), which the
/// NAT applies to each direction's IP packets and `network status` reports while set, and
/// `network fail <refused|dns> <host|*> <limit> <seconds>|none`: calls the NAT fails
/// ([`sim_core::net_fail`], #4769; alone, how that stands),
/// `network flows`: when each TCP connection the guest opened through the NAT started
/// ([`sim_core::network::NatFlows`]), for `connections`' opened, and `network dns`: the DNS
/// lookups the guest sent through it ([`sim_core::dns::DnsLog`]), for `connections`' host names.
fn network(info: &NetState<'_>, words: &[&str]) -> String {
    const SUBCOMMANDS: &[(&str, &str)] = &[
        ("status", "dump network status"),
        ("speed", "change network speed"),
        ("delay", "change network latency"),
        ("capture", "dump network packets to file"),
        ("loss", "change network packet loss (simee)"),
        ("fail", "refuse connections or fail DNS lookups (simee)"),
        ("flows", "list when each TCP connection through the NAT started (simee)"),
        ("dns", "list the DNS lookups the guest sent through the NAT (simee)"),
    ];
    const ABOUT: &str = "allows you to manage the settings related to the network data connection of the\r\nemulated device.";
    let mut conditions = info.network.lock().unwrap_or_else(|e| e.into_inner());
    match words {
        [] => sub_help(ABOUT, SUBCOMMANDS, "KO: missing sub-command"),
        ["status", ..] => format!("{}\r\nOK", conditions.status()),
        ["fail"] => {
            let flows = info.nat_flows.lock().unwrap_or_else(|e| e.into_inner());
            flows.fail.as_ref().map_or("OK".into(), |f| format!("{}\r\nOK", f.report(std::time::Instant::now()).line()))
        }
        ["fail", "none"] => {
            info.nat_flows.lock().unwrap_or_else(|e| e.into_inner()).fail = None;
            "OK".into()
        }
        ["fail", words @ ..] => match sim_core::net_fail::Fail::from_words(words) {
            Ok(fail) => {
                let failing = sim_core::net_fail::Failing::new(fail, std::time::Instant::now());
                info.nat_flows.lock().unwrap_or_else(|e| e.into_inner()).fail = Some(failing);
                "OK".into()
            }
            Err(why) => format!("KO: invalid <fail> argument: {why}; use <refused|dns> <host|*> <limit> <seconds> or none"),
        },
        ["flows", ..] => {
            let report = info.nat_flows.lock().unwrap_or_else(|e| e.into_inner()).report();
            if report.is_empty() { "OK".into() } else { format!("{}\r\nOK", report.replace('\n', "\r\n")) }
        }
        ["dns", ..] => {
            // The log has its own lock, held only for the copy (the NAT skips a message meanwhile
            // rather than wait), so neither it nor the TCP path's lock waits on a parse.
            let dns = info.nat_flows.lock().unwrap_or_else(|e| e.into_inner()).dns.clone();
            let report = dns.snapshot().report();
            if report.is_empty() { "OK".into() } else { format!("{}\r\nOK", report.replace('\n', "\r\n")) }
        }
        ["speed"] => "KO: missing <speed> argument, see 'help network speed'".into(),
        ["speed", arg @ ..] if conditions.set_speed(&arg.join(" ")) => "OK".into(),
        ["speed", ..] => "KO: invalid <speed> argument, see 'help network speed' for valid values".into(),
        ["delay"] => "KO: missing <delay> argument, see 'help network delay'".into(),
        ["delay", arg @ ..] if conditions.set_latency(&arg.join(" ")) => "OK".into(),
        ["delay", ..] => "KO: invalid <delay> argument, see 'help network delay' for valid values".into(),
        ["capture", words @ ..] => network_capture(info, words),
        ["loss"] => "KO: missing <loss> argument: network loss <percent> or <up>:<down>, each 0 to 100 (none: no loss)".into(),
        ["loss", arg @ ..] => match conditions.set_loss(&arg.join(" ")) {
            Ok(()) => "OK".into(),
            Err(why) => format!("KO: invalid <loss> argument: {why}; use <percent> or <up>:<down>"),
        },
        _ => sub_help(ABOUT, SUBCOMMANDS, "KO:  bad sub-command"),
    }
}

/// `network capture start <file>|stop` (stock's command, #3596): the guest's packets on every
/// interface, in libpcap's format. Stock overwrites any file; this one only an earlier capture.
fn network_capture(info: &NetState<'_>, words: &[&str]) -> String {
    const SUBCOMMANDS: &[(&str, &str)] = &[("start", "start network capture"), ("stop", "stop network capture")];
    const ABOUT: &str = "allows to start/stop capture of network packets to a file for later analysis";
    let capture = info.nat_flows.lock().unwrap_or_else(|e| e.into_inner()).capture.clone();
    match words {
        [] => sub_help(ABOUT, SUBCOMMANDS, "KO: missing sub-command"),
        ["start"] => "KO: missing <file> argument, see 'help network capture start'".into(),
        ["start", path @ ..] => {
            let path = path.join(" ");
            match sim_core::pcap::create(std::path::Path::new(&path)).and_then(|f| capture.start(Box::new(f))) {
                Ok(()) => "OK".into(),
                Err(e) => format!("KO: could not start capture: {e}"),
            }
        }
        // Stopping none is OK on stock too.
        ["stop", ..] => {
            capture.stop();
            "OK".into()
        }
        _ => sub_help(ABOUT, SUBCOMMANDS, "KO:  bad sub-command"),
    }
}

/// `proxy set <url>` and `proxy clear` (stock's): the HTTP proxy of the guest's next TCP connections.
/// The rest of the command is [`crate::stock_console`]'s.
fn proxy(info: &NetState<'_>, url: Option<&str>) -> String {
    let proxy = match url.map(|u| sim_core::http_proxy::Proxy::parse(u, crate::instance::resolve)) {
        Some(Err(_)) => return "KO: Failed to set proxy".into(),
        Some(Ok(p)) => Some(p),
        None => None,
    };
    info.nat_flows.lock().unwrap_or_else(|e| e.into_inner()).proxy = proxy;
    "OK".into()
}

/// `redir list|add|del` (stock syntax and replies; parsing in [`sim_core::redir`]). Stock reads
/// the whole rest of the line as the argument. TCP and UDP; the IPv6 variants are refused, as
/// the NAT has no IPv6.
fn redir(info: &NetState<'_>, words: &[&str]) -> String {
    use sim_core::redir;
    const SUBCOMMANDS: &[(&str, &str)] = &[
        ("list", "list current redirections"),
        ("add", "add new ipv4 redirection"),
        ("del", "remove existing ipv4 redirection"),
        ("add-ipv6", "add new ipv6 redirection"),
        ("del-ipv6", "remove existing ipv6 redirection"),
    ];
    const ABOUT: &str = "allows you to add, list and remove UDP and/or PORT redirection from the host to the device\r\nas an example, 'redir add tcp:5000:6000' will route any ipv4 packet sent to the host's TCP port 5000\r\nto TCP port 6000 of the emulated device";
    match words {
        [] => sub_help(ABOUT, SUBCOMMANDS, "KO: missing sub-command"),
        ["list", ..] => format!("{}\r\nOK", redir::list(&info.redirects.list())),
        ["add", arg @ ..] => match redir::parse_add(&arg.join(" ")) {
            Err(e) => e.reply().into(),
            Ok(r) => match info.redirects.add(r) {
                Ok(()) => "OK".into(),
                Err(emu_vmm::net::redirect::AddError::Active) => redir::ACTIVE.into(),
                Err(emu_vmm::net::redirect::AddError::Bind(_)) => redir::CANT_SETUP.into(),
                Err(emu_vmm::net::redirect::AddError::NoNat) => redir::NO_NAT.into(),
            },
        },
        ["del", arg @ ..] => match redir::parse_del(&arg.join(" ")) {
            None => redir::BAD_DEL.into(),
            Some((proto, Ok(port))) if info.redirects.del(proto, port) => "OK".into(),
            Some((proto, Ok(port))) => redir::unknown(proto, port),
            Some((proto, Err(raw))) => redir::unknown_raw(proto, raw),
        },
        ["add-ipv6" | "del-ipv6", ..] => redir::IPV6_UNSUPPORTED.into(),
        _ => sub_help(ABOUT, SUBCOMMANDS, "KO:  bad sub-command"),
    }
}

/// `avd snapshot ...`, answered as stock answers when it can't snapshot: simee's renderer
/// can't save its state yet (docs/roadmap-android.md, "Snapshots"), so `save` and `load` fail
/// with the stock Snapshotter's unsupported-graphics messages, `list` finds none and `del`
/// has nothing to delete (stock's delete of a missing snapshot succeeds). Tools see a `KO`
/// and fall back to app-level state.
fn avd_snapshot(words: &[&str]) -> String {
    const SUBCOMMANDS: &[(&str, &str)] = &[
        ("list", "list available state snapshots"),
        ("save", "save state snapshot"),
        ("load", "load state snapshot"),
        ("del", "delete state snapshot"),
        ("delete", "delete state snapshot"),
    ];
    const ABOUT: &str = "allows you to save and restore the virtual device state in snapshots";
    match words {
        [] => sub_help(ABOUT, SUBCOMMANDS, "KO: missing sub-command"),
        // qemu_listvms with no snapshots; stock ends that line with a bare LF.
        ["list", ..] => "There is no snapshot available.\nOK".into(),
        ["save"] => "KO: Argument missing, try 'avd snapshot save <name>'".into(),
        ["save", ..] => format!(
            "KO: Unable to save snapshot: This feature is not currently supported with your selected graphics settings. ({SNAPSHOT_RENDERER})"
        ),
        ["load"] => "KO: Argument missing, try 'avd snapshot load <name>'".into(),
        ["load", ..] => {
            format!("KO: Unable to load snapshot: Snapshots are not supported with the current graphics settings. ({SNAPSHOT_RENDERER})")
        }
        // Stock's message names `list` here.
        // The names come from `sim_core::console`, which the MCP server reads to ask before a delete.
        [name] if sim_core::console::is_snapshot_delete(name) => "KO: Argument missing, try 'avd snapshot list <name>'".into(),
        [name, ..] if sim_core::console::is_snapshot_delete(name) => "OK".into(),
        _ => sub_help(ABOUT, SUBCOMMANDS, "KO:  bad sub-command"),
    }
}

/// simee extension: `disk status`, a line for each disk whose writes wait because the host has no
/// space left (#5615), as [`emu_proto::disk_wait::DiskWait`] writes it; none when none waits.
fn disk(info: &ConsoleInfo, words: &[&str]) -> String {
    if words != ["status"] {
        return "KO: usage: disk status".into();
    }
    let line = |(disk, w): (String, emu_vmm::virtio::blk::Wait)| {
        let image = w.image.display().to_string();
        emu_proto::disk_wait::DiskWait { disk, writes: w.writes as u64, seconds: w.since.elapsed().as_secs(), image }.to_line()
    };
    let lines: String = info.disk_waits.list().into_iter().map(|w| line(w) + "\r\n").collect();
    lines + "OK"
}

/// simee extension (stock has no console command for guest time; #187): `clock status`,
/// `clock freeze`, `clock resume`, `clock step <duration>` (`1h`, `90s`, `250ms`, `1h30m`) and
/// `clock rate <x>` (`10`, `0.5`). Each answers with the clock's status line
/// ([`emu_proto::guest_time::Status`]); a step first says how many sub-steps it took and how many
/// timer deadlines it crossed. Where no hypervisor clock drives the guest (this build has none,
/// or software mode), a change is a `KO` that says nothing was applied and what the model says.
fn clock(info: &ConsoleInfo, words: &[&str]) -> String {
    let clock = &info.clock;
    use emu_proto::guest_time::{Rate, parse_duration};
    const SUBCOMMANDS: &[(&str, &str)] = &[
        ("status", "guest time, host time and how far they differ"),
        ("freeze", "stop guest time"),
        ("resume", "let frozen guest time run again"),
        ("step", "move guest time forward, firing the timers due in order"),
        ("rate", "run guest time faster or slower than real time"),
        ("vtimer", "the guest counter's offset from the host's, its frequency and the host timebase"),
    ];
    const ABOUT: &str = "allows you to freeze, step and change the rate of the guest's clock (simee)";
    let answer = |r: Result<emu_proto::guest_time::Status, emu_vmm::clock::ClockError>| match r {
        Ok(status) => format!("{}\r\nOK", status.to_line()),
        Err(e) => format!("KO: {e}"),
    };
    match words {
        [] => sub_help(ABOUT, SUBCOMMANDS, "KO: missing sub-command"),
        ["status"] => format!("{}\r\nOK", clock.status().to_line()),
        ["vtimer"] => vtimer(clock.vtimer(), sim_hostclock::mach_timebase()),
        ["freeze"] => answer(clock.freeze()),
        ["resume"] => answer(clock.resume()),
        ["rate"] => "KO: missing <rate> argument: clock rate <x>, from 0.001 to 1000 (1: real time)".into(),
        ["rate", rate] => match Rate::parse(rate) {
            Ok(rate) => answer(clock.set_rate(rate)),
            Err(why) => format!("KO: {why}"),
        },
        ["step"] => "KO: missing <duration> argument: clock step <duration>, as 1h, 90s, 250ms or 1h30m".into(),
        ["step", duration] => match parse_duration(duration) {
            Ok(ns) => match step(info, ns) {
                Ok((r, naps)) => {
                    let slept = naps.map(|s| format!(" naps={}", s.naps)).unwrap_or_default();
                    let note = match naps {
                        Some(s) if s.left_ns == 0 => String::new(),
                        Some(s) => format!(
                            "\r\nnote: the guest stayed awake for the last {} s of it, so uptime moved too; \
                             `dumpsys power` lists the wake locks that keep it awake",
                            s.left_ns / 1_000_000_000
                        ),
                        None if ns >= LONG_STEP_NS => "\r\nnote: uptime moved too, and a long step can restart Android; \
                             a device started with emu -allow-suspend sleeps through it"
                            .to_string(),
                        None => String::new(),
                    };
                    format!("step substeps={} deadlines={}{slept}\r\n{}{note}\r\nOK", r.substeps, r.deadlines, r.status.to_line())
                }
                Err(e) => format!("KO: {e}"),
            },
            Err(why) => format!("KO: {why}"),
        },
        _ => sub_help(ABOUT, SUBCOMMANDS, "KO:  bad sub-command"),
    }
}

/// From here on a `clock step` is long: Android's watchdog restarts the framework when a jump of its uptime makes a thread look
/// blocked for a minute.
const LONG_STEP_NS: u64 = 5 * 60 * 1_000_000_000;

/// `clock step`: a long one passes while the guest sleeps, if it may, so its uptime stays where it is, as on a phone left alone
/// (#5037); with the times it slept then. A guest that was awake is put to sleep and woken for it. What it doesn't sleep through, and
/// a short step, passes with the guest awake.
fn step(info: &ConsoleInfo, ns: u64) -> Result<(emu_vmm::clock::StepReport, Option<emu_vmm::clock::Slept>), emu_vmm::clock::ClockError> {
    use emu_vmm::devices::goldfish_battery::Status;
    /// Linux's `KEY_SLEEP`, which only ever turns the screen off, and `KEY_POWER`, which turns one that is off on: API 36's key layout
    /// for this keyboard has no `KEY_WAKEUP`.
    const SLEEP: u16 = 142;
    const POWER: u16 = 116;
    const PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);
    /// What Android takes to turn the screen off.
    const SCREEN_OFF: std::time::Duration = std::time::Duration::from_secs(1);
    /// What passes with the guest awake before it is given another chance to sleep, and how often. After a boot, jobs hold
    /// wake locks for nothing until Android ends them after 10 minutes.
    const AWAKE_NS: u64 = 4 * 60 * 1_000_000_000;
    const CHANCES: usize = 6;
    let clock = &info.clock;
    if ns < LONG_STEP_NS || !clock.may_sleep() || !clock.is_bound() || clock.is_frozen() {
        return Ok((clock.step(ns)?, None));
    }
    // One at a time: each puts back the charger and the screen it found.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let was_awake = !clock.is_asleep();
    let key = |code| {
        if was_awake && let Some(inputs) = info.inputs.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            inputs.keyboard.tap_key(code);
        }
    };
    // Off the charger: on it, Android starts its nightly work (it compiles every app) and stays awake for that.
    let power = info.battery.state();
    info.battery.update(|b| (b.ac_online, b.status) = (false, Status::Discharging));
    key(SLEEP);
    let (mut substeps, mut deadlines) = (0, 0);
    let slept = (|| {
        let mut pass = |ns| -> Result<(), emu_vmm::clock::ClockError> {
            let awake = clock.step(ns)?;
            (substeps, deadlines) = (substeps + awake.substeps, deadlines + awake.deadlines);
            Ok(())
        };
        let mut slept = clock.step_asleep(ns, PATIENCE)?;
        for _ in 0..CHANCES {
            if slept.left_ns == 0 {
                return Ok(slept);
            }
            let awake = slept.left_ns.min(AWAKE_NS);
            pass(awake)?;
            let on = clock.step_asleep(slept.left_ns - awake, PATIENCE / 3)?;
            slept = emu_vmm::clock::Slept { naps: slept.naps + on.naps, left_ns: on.left_ns };
        }
        if slept.left_ns > 0 {
            pass(slept.left_ns)?;
        }
        Ok(slept)
    })();
    info.battery.update(|b| {
        // Unless a `power` command changed it meanwhile.
        if (b.ac_online, b.status) == (false, Status::Discharging) {
            (b.ac_online, b.status) = (power.ac_online, power.status);
        }
    });
    // Last: Android drops a key that is older than 10 s by its uptime. The power key turns a screen off that something turned on during
    // the step, so that goes off first.
    key(SLEEP);
    if was_awake {
        std::thread::sleep(SCREEN_OFF);
    }
    key(POWER);
    let slept = slept?;
    let report = emu_vmm::clock::StepReport { substeps: substeps + slept.naps, deadlines, status: clock.status() };
    Ok((report, Some(slept)))
}

/// simee extension (#186): `profile start [<rate Hz>] [<seconds>]` samples every vCPU from the
/// hypervisor (default 1000 Hz for 10 s) and writes the raw stacks to `<avd>/simee/` when it
/// ends (`sim_trace::profile::raw`); `profile status` says `none`, `running <path>`, `done <path>
/// <numbers>` or `failed <why>`; `profile stop` ends it early and answers as `status` would once
/// done. Symbolizing is the client's (`profile_vm`): it reads the guest's kallsyms over adb.
fn profile(info: &ConsoleInfo, words: &[&str]) -> String {
    use emu_vmm::profile::{hub, sampler::DEFAULT_RATE_HZ};
    const SUBCOMMANDS: &[(&str, &str)] = &[
        ("start", "sample every vCPU's stack: profile start [<rate Hz>] [<seconds>] (default 1000 10)"),
        ("status", "none, running <path>, done <path> <numbers> or failed <why>"),
        ("stop", "end the running profile early and write it"),
    ];
    const ABOUT: &str = "samples the guest's vCPUs from the hypervisor: kernel and user stacks, nothing in the guest (simee)";
    const DEFAULT_SECONDS: u64 = 10;
    static SESSIONS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    match words {
        [] => sub_help(ABOUT, SUBCOMMANDS, "KO: missing sub-command"),
        ["status"] => format!("{}\r\nOK", info.profiler.status()),
        ["stop"] => match info.profiler.stop() {
            Ok(f) => format!("done {}\r\nOK", hub::line(&f)),
            Err(e) => format!("KO: {e}"),
        },
        ["start", args @ ..] if args.len() <= 2 => {
            let Ok(rate) = args.first().map_or(Ok(DEFAULT_RATE_HZ), |r| r.parse::<u32>()) else {
                return format!("KO: '{}' is not a rate in Hz", args[0]);
            };
            let Ok(seconds) = args.get(1).map_or(Ok(DEFAULT_SECONDS), |s| s.parse::<u64>()) else {
                return format!("KO: '{}' is not a whole number of seconds", args[1]);
            };
            let Some(dir) = &info.profile_dir else { return "KO: no state directory to write the profile to".into() };
            let n = SESSIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let stem = format!("profile-{}-{n}", std::process::id());
            let path = dir.join(format!("{stem}.samples"));
            match info.profiler.start(rate, seconds, path.clone()) {
                Ok(()) => {
                    // Keep the newest sessions, this one among them (#2141): a farm's profiles
                    // would otherwise grow by up to hundreds of MB a call.
                    let keep = sim_trace::profile::files::KEEP_SESSIONS - 1;
                    if let Err(e) = sim_trace::profile::files::prune(dir, keep, Some(&stem)) {
                        eprintln!("emu: pruning old profiles in {}: {e}", dir.display());
                    }
                    format!("running {}\r\nOK", path.display())
                }
                Err(e) => format!("KO: {e}"),
            }
        }
        _ => sub_help(ABOUT, SUBCOMMANDS, "KO:  bad sub-command"),
    }
}

/// `clock vtimer` (#1043): the counter offset Hypervisor.framework runs the vCPUs with
/// (`host_ticks = CNTVCT + offset_ticks`), the counter's frequency and the host's
/// `mach_timebase_info`, as [`sim_core::clock::Vtimer::to_line`] prints them. Asked when needed
/// rather than written to the running-instance file, because a `clock` change moves the offset.
/// Where nothing programs an offset (KVM, software mode) the answer is a `KO` that says so: a
/// recorder there relies on its adb pair alone.
fn vtimer(bound: Option<(u64, u64)>, (numer, denom): (u32, u32)) -> String {
    match bound {
        Some((offset_ticks, cntfrq_hz)) => {
            let v = sim_core::clock::Vtimer { offset_ticks, cntfrq_hz, timebase: sim_core::clock::Timebase { numer, denom } };
            format!("{}\r\nOK", v.to_line())
        }
        None => "KO: no hypervisor counter offset: nothing programs the guest's counter here (KVM or software mode)".into(),
    }
}

/// The renderer stock names in its snapshot errors.
const SNAPSHOT_RENDERER: &str = "gfxstream";

/// simee extension (stock has no console command for the vehicle HAL; its car controls live
/// in the UI and gRPC): `car set <property> [<area>] <value>`, `car get <property> [<area>]`,
/// `car list` (every property's current value, from the guest) and `car names`. Properties
/// are VHAL names (`GEAR_SELECTION`, or short `gear`, `speed`, `ignition`, `night`,
/// `parking-brake`) or numeric ids; values are typed by the property (`drive`, `10.5`, `true`).
/// Value lines read `property=<name> id=<hex> area=<n> status=<s> value=<text>`.
fn car(info: &ConsoleInfo, words: &[&str]) -> String {
    use emu_proto::vhal;
    let Some(car) = &info.car else { return "KO: not an Automotive image: there is no vehicle HAL".into() };
    let lines = |values: &[vhal::PropValue]| values.iter().map(|v| vhal::describe(v) + "\r\n").collect::<String>() + "OK";
    let result = match words {
        ["set", rest @ ..] => vhal::parse_set(rest).and_then(|v| car.set(v)).map(|()| "OK".to_string()),
        ["get", rest @ ..] => vhal::parse_get(rest).and_then(|(prop, area)| car.get(prop, area)).map(|v| lines(&[v])),
        ["list"] => car.all().map(|values| lines(&values)),
        ["names"] => Ok(vhal::PROPERTIES.iter().map(|(n, id)| format!("{n} {:#010x}\r\n", *id as u32)).collect::<String>() + "OK"),
        _ => Err("usage: car set <property> [<area>] <value> | car get <property> [<area>] | car list | car names".into()),
    };
    result.unwrap_or_else(|e| format!("KO: {e}"))
}

/// Turns gravity a quarter, as a device turned clockwise has it.
pub fn rotate(sensors: &emu_vmm::pipe::sensors::Sensors) -> String {
    let Some(&[x, y, z]) = sensors.get("acceleration").as_deref() else { return "KO: no accelerometer".into() };
    for name in ["acceleration", "acceleration-uncalibrated"] {
        sensors.set(name, vec![-y + 0.0, x + 0.0, z]);
    }
    "OK".into()
}

/// `sensor set <name> <v[:v...]>` / `sensor get <name>` (stock syntax).
pub fn sensor(sensors: &emu_vmm::pipe::sensors::Sensors, fold: Option<&crate::fold::Foldable>, words: &[&str]) -> String {
    match words {
        ["get", name] => match sensors.get(name) {
            Some(v) => format!("{name} = {}\r\nOK", v.iter().map(|x| format!("{x}")).collect::<Vec<_>>().join(":")),
            None => format!("KO: unknown sensor '{name}'"),
        },
        ["set", name, values] => {
            let parsed: Result<Vec<f32>, _> = values.split(':').map(str::parse).collect();
            match parsed {
                // A foldable's hinge moves its posture and screen too, as stock's does.
                Ok(v) if *name == "hinge-angle0" && v.len() == 1 && fold.is_some() => match fold.map(|f| f.set_angle(v[0])) {
                    Some(Err(e)) => format!("KO: {e}"),
                    _ => "OK".into(),
                },
                Ok(v) => {
                    if sensors.set(name, v) {
                        "OK".into()
                    } else {
                        format!("KO: bad sensor '{name}' or value count")
                    }
                }
                Err(_) => format!("KO: bad values '{values}'"),
            }
        }
        ["status"] => {
            let names: Vec<&str> = emu_vmm::pipe::sensors::NAMES.iter().copied().filter(|n| sensors.advertised(n)).collect();
            format!("{}\r\nOK", names.iter().map(|n| format!("{n}: enabled.")).collect::<Vec<_>>().join("\r\n"))
        }
        _ => "KO: usage: sensor set <name> <v:v:v> | sensor get <name> | sensor status".into(),
    }
}

/// A point on the screen as screenshots show it (the guest's layout, turned as the guest rotated
/// its display; a folded foldable's outer screen) as the scanout pixel under it, which the touch
/// screen reports.
fn to_scanout(info: &ConsoleInfo, x: i32, y: i32) -> (i32, i32) {
    info.display.as_ref().map_or((x, y), |d| d.to_scanout(f64::from(x), f64::from(y)))
}

/// The screen's size as screenshots show it: the display's upright frames, or the panel before
/// the first frame.
fn shown_size(info: &ConsoleInfo, panel: (u32, u32)) -> (u32, u32) {
    match info.display.as_ref().map(|d| d.upright_geometry()) {
        Some((w, h, n)) if n > 0 && w > 0 && h > 0 => (w, h),
        _ => panel,
    }
}

/// `event send <type>:<code>:<value> ...` (stock syntax, e.g. `EV_KEY:KEY_POWER:1`,
/// `EV_REL:REL_WHEEL:-1`) and `event text <string>`.
fn event(info: &ConsoleInfo, words: &[&str]) -> String {
    use emu_vmm::virtio::input::{EV_ABS, EV_KEY, EV_REL, EV_SYN, InputEvent};
    use sim_core::goldfish::keycode;
    use sim_core::hid::{keystroke, linux_keycode};
    let guard = info.inputs.lock().unwrap_or_else(|e| e.into_inner());
    let Some(inputs) = guard.as_ref() else { return "KO: no input devices".into() };
    match words.first().copied() {
        Some("send") => {
            let mut batches: Vec<(u16, InputEvent)> = Vec::new();
            for spec in &words[1..] {
                let parts: Vec<&str> = spec.split(':').collect();
                let [t, c, v] = parts.as_slice() else { return format!("KO: bad event '{spec}'") };
                let typ = match *t {
                    "EV_SYN" => EV_SYN,
                    "EV_KEY" => EV_KEY,
                    "EV_REL" => EV_REL,
                    "EV_ABS" => EV_ABS,
                    other => match other.parse() {
                        Ok(n) => n,
                        Err(_) => return format!("KO: bad event type '{other}'"),
                    },
                };
                let code = match (typ, *c) {
                    (EV_REL, "REL_WHEEL") => emu_vmm::virtio::input::REL_WHEEL,
                    (EV_KEY, name) => match keycode(name) {
                        Some(k) => k,
                        None => return format!("KO: unknown key '{name}'"),
                    },
                    (_, n) => match n.parse() {
                        Ok(k) => k,
                        Err(_) => return format!("KO: bad code '{n}'"),
                    },
                };
                let Ok(value) = v.parse::<i32>() else { return format!("KO: bad value '{v}'") };
                batches.push((typ, InputEvent::new(typ, code, value)));
            }
            if inputs.touch.is_none() && batches.iter().any(|(typ, _)| *typ == EV_ABS) {
                return NO_TOUCH.into();
            }
            for (typ, ev) in batches {
                let dev = match (typ, &inputs.touch) {
                    (EV_REL, _) => &inputs.rotary,
                    (EV_ABS, Some(touch)) => touch,
                    _ => &inputs.keyboard,
                };
                dev.send(vec![ev, InputEvent::syn()]);
            }
            "OK".into()
        }
        // US layout, through the same key map iOS typing uses, so capitals and symbols type too.
        Some("text") => {
            const SHIFT: u16 = 42;
            for ch in words[1..].join(" ").chars() {
                let Some((stroke, code)) = keystroke(ch).and_then(|k| Some((k, linux_keycode(k.usage)?))) else { continue };
                if stroke.shift {
                    inputs.keyboard.send(vec![InputEvent::new(EV_KEY, SHIFT, 1), InputEvent::syn()]);
                }
                inputs.keyboard.tap_key(code);
                if stroke.shift {
                    inputs.keyboard.send(vec![InputEvent::new(EV_KEY, SHIFT, 0), InputEvent::syn()]);
                }
            }
            "OK".into()
        }
        _ => "KO: usage: event send <type>:<code>:<value> ... | event text <string>".into(),
    }
}

/// `screenshot [path [<format> <size> <quality>]]`: the latest scanout frame as PNG, turned
/// upright as the guest rotated its display (as `adb screencap` is; stock's gRPC `getScreenshot` follows the accelerometer instead,
/// which shows the content sideways when the guest doesn't follow it). Encoded straight from the
/// capture the display stream shares, so a screenshot of a frame already streamed reads nothing
/// back.
///
/// With the last three words ([`Shape::from_words`]) the picture is resized and encoded as they say,
/// so a small JPEG costs no copy of the screen to another process (#5152), and the reply names the
/// picture's own size after the frame: `(1080x2400, frame 7, image 540x1200)`. Format `hash` writes
/// 16 digits that change when the pixels do, and no picture.
fn screenshot(info: &ConsoleInfo, words: &[&str]) -> String {
    let (path, shape) = match words {
        [] => (None, None),
        [path] => (Some(*path), None),
        [path, format, size, quality] => match Shape::from_words([format, size, quality]) {
            Ok(shape) => (Some(*path), Some(shape)),
            Err(e) => return format!("KO: {e}"),
        },
        _ => return "KO: usage: screenshot [<path> [png|jpeg|hash full|scale=<factor>|max=<pixels> <quality>]]".into(),
    };
    let Some(display) = &info.display else { return "KO: no display (no renderer installed?)".into() };
    if display.frames() == 0 {
        return "KO: no frame presented yet".into();
    }
    let encode = |c: &emu_vmm::display::Capture| match shape {
        None => encode_rgba(c.width, c.height, &c.rgba).map(|png| (png, String::new())),
        Some(shape) => shape.render_rgba(c.width, c.height, &c.rgba).map(|(w, h, bytes)| (bytes, format!(", image {w}x{h}"))),
    };
    let Some(shot) = display.latest_upright(|c| (c.width, c.height, c.frame, encode(c))) else {
        return "KO: the scanout frame couldn't be read".into();
    };
    let (width, height, frame, picture) = shot;
    let path = path.map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join(format!("simee-{}.png", std::process::id())));
    match picture.and_then(|(bytes, image)| std::fs::write(&path, bytes).map(|()| image).map_err(|e| e.to_string())) {
        Ok(image) => format!("{} ({width}x{height}, frame {frame}{image})\r\nOK", path.display()),
        Err(e) => format!("KO: {e}"),
    }
}

/// `geo fix <longitude> <latitude> [<altitude> [<satellites> [<velocity>]]]` (stock syntax;
/// velocity in knots), or `geo clear`, simee's own: the receiver has no fix again.
fn geo(info: &ConsoleInfo, words: &[&str]) -> String {
    if words == ["clear"] {
        info.gps.clear_fix();
        return "OK".into();
    }
    match geo_fix(words) {
        Ok(fix) => {
            info.gps.set_fix(fix);
            "OK".into()
        }
        Err(why) => format!("KO: {why}"),
    }
}

/// The place `geo fix ...` names.
pub fn geo_fix(words: &[&str]) -> Result<emu_vmm::pipe::gps::Fix, &'static str> {
    let ["fix", rest @ ..] = words else {
        return Err("usage: geo fix <longitude> <latitude> [<altitude> [<satellites> [<velocity>]]]");
    };
    let nums: Result<Vec<f64>, _> = rest.iter().map(|w| w.parse::<f64>()).collect();
    match nums.as_deref() {
        Ok([lon, lat, more @ ..]) if more.len() <= 3 && (-180.0..=180.0).contains(lon) && (-90.0..=90.0).contains(lat) => {
            Ok(emu_vmm::pipe::gps::Fix {
                longitude: *lon,
                latitude: *lat,
                altitude: more.first().copied().unwrap_or(0.0),
                satellites: more.get(1).map_or(8, |s| s.clamp(1.0, 12.0) as u32),
                speed_knots: more.get(2).copied().unwrap_or(0.0),
                course: 0.0,
            })
        }
        _ => Err("bad geo fix arguments (longitude -180..180, latitude -90..90)"),
    }
}

/// `power display|ac on|off|status <s>|present true|false|health <h>|capacity <n>` (stock).
fn power(info: &ConsoleInfo, words: &[&str]) -> String {
    use emu_vmm::devices::goldfish_battery::{Health, Status};
    let b = &info.battery;
    match words {
        ["display"] => {
            let s = b.state();
            let status = match s.status {
                Status::Unknown => "Unknown",
                Status::Charging => "Charging",
                Status::Discharging => "Discharging",
                Status::NotCharging => "Not charging",
                Status::Full => "Full",
            };
            let health = match s.health {
                Health::Unknown => "Unknown",
                Health::Good => "Good",
                Health::Overheat => "Overheat",
                Health::Dead => "Dead",
                Health::Overvoltage => "Overvoltage",
                Health::Failure => "Unspecified failure",
                Health::Cold => "Cold",
            };
            format!(
                "AC: {}\r\nstatus: {status}\r\nhealth: {health}\r\npresent: {}\r\ncapacity: {}\r\nOK",
                if s.ac_online { "online" } else { "offline" },
                s.present,
                s.capacity
            )
        }
        ["ac", v @ ("on" | "off")] => {
            b.update(|s| s.ac_online = *v == "on");
            "OK".into()
        }
        ["status", v] => {
            let st = match *v {
                "unknown" => Status::Unknown,
                "charging" => Status::Charging,
                "discharging" => Status::Discharging,
                "not-charging" => Status::NotCharging,
                "full" => Status::Full,
                _ => return "KO: Usage: \"status unknown|charging|discharging|not-charging|full\"".into(),
            };
            b.update(|s| s.status = st);
            "OK".into()
        }
        ["present", v @ ("true" | "false")] => {
            b.update(|s| s.present = *v == "true");
            "OK".into()
        }
        ["health", v] => {
            let h = match *v {
                "unknown" => Health::Unknown,
                "good" => Health::Good,
                "overheat" => Health::Overheat,
                "dead" => Health::Dead,
                "overvoltage" => Health::Overvoltage,
                "failure" => Health::Failure,
                "cold" => Health::Cold,
                _ => return "KO: Usage: \"health unknown|good|overheat|dead|overvoltage|failure|cold\"".into(),
            };
            b.update(|s| s.health = h);
            "OK".into()
        }
        ["capacity", v] => match v.parse::<u32>() {
            Ok(n) if n <= 100 => {
                b.update(|s| s.capacity = n);
                "OK".into()
            }
            _ => "KO: Usage: \"capacity <percentage>\"".into(),
        },
        _ => "KO: Usage: power display|ac on|off|status <state>|present true|false|health <state>|capacity <n>".into(),
    }
}

/// `sms send <phonenumber> <message>` delivers an SMS to the guest (stock syntax); `sms list`
/// (simee) shows what the guest sent.
pub fn sms(t: &emu_vmm::telephony::Telephony, words: &[&str]) -> String {
    match words {
        ["send", from, text @ ..] if !text.is_empty() => match t.sms_deliver(from, &text.join(" ")) {
            Ok(()) => "OK".into(),
            Err(e) => format!("KO: {e}"),
        },
        ["list"] => {
            let mut s: String = t.sent_sms().iter().map(|(to, text)| format!("to {to}: {text}\r\n")).collect();
            s.push_str("OK");
            s
        }
        _ => "KO: Usage: sms send <phonenumber> <message>".into(),
    }
}

/// `gsm voice|data <state>`.
pub fn gsm_state(t: &emu_vmm::telephony::Telephony, which: &str, state: &str) -> String {
    match emu_vmm::modem::RegState::from_name(state) {
        Some(st) => {
            if which == "voice" {
                t.set_voice(st)
            } else {
                t.set_data(st)
            }
            "OK".into()
        }
        None => "KO: bad state, use unregistered|home|roaming|searching|denied|off|on".into(),
    }
}

/// `gsm call|accept|busy|cancel|hold <number>`, `gsm list`, `gsm voice|data <state>`,
/// `gsm status`, `gsm signal <rssi> [<ber>]` (stock syntax).
pub fn gsm(t: &emu_vmm::telephony::Telephony, words: &[&str]) -> String {
    use emu_vmm::telephony::CallOp;
    let op = |op: CallOp, n: &str| match t.call(op, n) {
        Ok(()) => "OK".to_string(),
        Err(e) => format!("KO: {e}"),
    };
    match words {
        ["call", n] => op(CallOp::Incoming, n),
        ["accept", n] => op(CallOp::Accept, n),
        ["busy", n] => op(CallOp::Busy, n),
        ["cancel", n] => op(CallOp::Cancel, n),
        ["hold", n] => op(CallOp::Hold, n),
        ["list"] => {
            let mut s: String = t.list_calls().iter().map(|l| format!("{l}\r\n")).collect();
            s.push_str("OK");
            s
        }
        [which @ ("voice" | "data"), state] => gsm_state(t, which, state),
        ["status"] => {
            let (v, d) = t.states();
            format!("gsm voice state: {}\r\ngsm data state:  {}\r\nOK", v.name(), d.name())
        }
        ["signal", rssi, rest @ ..] if rest.len() <= 1 => {
            let ber = rest.first().map_or(Ok(99), |b| b.parse::<u8>());
            match (rssi.parse::<u8>(), ber) {
                (Ok(r), Ok(b)) if (r <= 31 || r == 99) && (b <= 7 || b == 99) => {
                    t.set_signal(r, b);
                    "OK".into()
                }
                _ => "KO: rssi 0..31 (or 99), ber 0..7 (or 99)".into(),
            }
        }
        _ => "KO: Usage: gsm call|accept|busy|cancel|hold <number> | list | voice|data <state> | status | signal <rssi> [<ber>]".into(),
    }
}

/// How long `xr pointer ... click` holds the button. The XR compositor reads the dual-mode mouse
/// once a frame: a release that follows the press within microseconds (one console command) was
/// lost and the click selected nothing, while a press and a release sent as separate commands
/// opened the app under the pointer (google-xr API 34, #1137).
const XR_CLICK_HOLD: std::time::Duration = std::time::Duration::from_millis(100);

/// `xr ...` (simee extension, Android XR images): what the stock emulator's XR controls send the
/// guest over `qemud:xr_service` (stock reaches them only through gRPC), the dual-mode mouse as a
/// pointer at device pixels, and `xr status`. Syntax: [`sim_core::xr::USAGE`].
fn xr(info: &ConsoleInfo, words: &[&str]) -> String {
    use sim_core::xr::{XrCommand, XrPointer, XrResponse, pointer_abs};
    let Some(xr) = &info.xr else { return "KO: not an Android XR device".into() };
    if words == ["status"] {
        let reply = match xr.last_reply() {
            None => "none".to_owned(),
            Some(r) => XrResponse::decode(&r).map_or_else(|| format!("{} undecodable bytes", r.len()), |r| r.to_string()),
        };
        let guest = if xr.connected() { "connected" } else { "not connected" };
        return format!("xr_service: {guest}\r\nlast reply: {reply}\r\nOK");
    }
    let command = match XrCommand::parse(words) {
        Ok(c) => c,
        Err(e) => return format!("KO: {e}"),
    };
    if let XrCommand::Pointer { x, y, phase } = command {
        let _pointer = info.pointer.lock().unwrap_or_else(|e| e.into_inner());
        let (mouse, (width, height)) = {
            let guard = info.inputs.lock().unwrap_or_else(|e| e.into_inner());
            let Some(inputs) = guard.as_ref() else { return "KO: no input devices".into() };
            let Some(mouse) = &inputs.mouse else { return "KO: no dual-mode mouse".into() };
            (mouse.clone(), inputs.screen)
        };
        let (ax, ay) = (pointer_abs(x, width), pointer_abs(y, height));
        match phase {
            XrPointer::Move => mouse.pointer(ax, ay, None),
            XrPointer::Down => mouse.pointer(ax, ay, Some(true)),
            XrPointer::Up => mouse.pointer(ax, ay, Some(false)),
            XrPointer::Click => {
                mouse.pointer(ax, ay, Some(true));
                std::thread::sleep(XR_CLICK_HOLD);
                mouse.pointer(ax, ay, Some(false));
            }
        }
        return "OK".into();
    }
    match command.request() {
        Some(request) if !xr.send(&request) => "KO: the guest's XR service isn't connected (still booting?)".into(),
        _ => "OK".into(),
    }
}

/// `audio capture start <path|unix:socket> [wav|raw]`, `audio capture stop`, `audio capture status`
/// (simee): copies what the guest plays, as the guest wrote it, to a file (a WAV by default) or a
/// Unix socket (raw by default). Works under `-no-audio`. The format is in the WAV header, and in
/// every status reply once the guest has played something.
///
/// `audio tee start <holder>`, `audio tee stop <holder>`, `audio tee status` (simee, #1058): while
/// any holder holds it, what the guest plays goes to a ring file in `<avd>/simee/` with the host
/// time each buffer plays (`sim_core::audio_tee`), for a recorder to read. The reply says where.
///
/// `audio mic <off|silence|tone|file> [key=value...]`, `audio mic status` (simee, #2520): what the
/// guest's microphone hears (`sim_core::mic`), in place of the card's own input. The reply says the
/// source, whether an app is recording it and how much of it apps have heard.
pub fn audio(
    tap: &emu_vmm::audio::tap::Tap,
    tee: Option<&emu_vmm::audio::tee::Tee>,
    mic: &emu_vmm::audio::mic::Mic,
    words: &[&str],
) -> String {
    use emu_vmm::audio::tap::{Container, Sink, Status};
    const USAGE: &str = "KO: usage: audio capture start <path|unix:socket> [wav|raw] | audio capture stop | audio capture status \
                         | audio tee start <holder> | audio tee stop <holder> | audio tee status \
                         | audio mic off|silence|tone|file [hz=] [gain=] [path=] [loop=] [delay_ms=] [duration_ms=] | audio mic status";
    fn report(s: &Status) -> String {
        let format = s.format.map_or_else(|| "unknown (the guest hasn't played yet)".to_string(), |f| f.to_string());
        let mut out = format!(
            "capture: {}\r\nformat: {format}\r\nframes captured: {}\r\nframes dropped: {}\r\n",
            if s.capturing { "running" } else { "stopped" },
            s.captured_frames,
            s.dropped_frames
        );
        if let Some(e) = &s.error {
            out.push_str(&format!("error: {e}\r\n"));
        }
        out.push_str("OK");
        out
    }
    match words {
        ["capture", "start", target, rest @ ..] if rest.len() <= 1 => {
            if !tap.status().card {
                return "KO: this device has no sound card to capture".into();
            }
            let (socket, path) = match target.strip_prefix("unix:") {
                Some(p) => (true, p),
                None => (false, *target),
            };
            let container = match (rest.first().copied(), socket) {
                (Some("wav"), _) | (None, false) => Container::Wav,
                (Some("raw"), _) | (None, true) => Container::Raw,
                _ => return USAGE.into(),
            };
            // Opened only once the tap knows no capture is running: a refused start leaves the
            // running capture's file alone.
            let open = || {
                let sink = if socket {
                    sim_core::net::UnixStream::connect(path).map(|s| {
                        // A reader that stops reading drops frames (counted); `stop` waits for it at most a couple of seconds.
                        let _ = s.set_write_timeout(Some(std::time::Duration::from_secs(2)));
                        Sink::Stream(Box::new(s))
                    })
                } else {
                    // Owner-only, and never an existing file: a capture must not truncate a disk image.
                    use sim_core::hostfs::OpenOptionsExt as _;
                    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).map(|f| Sink::Seekable(Box::new(f)))
                };
                sink.map_err(|e| format!("cannot open {path}: {e}"))
            };
            match tap.start_with(open, container) {
                Ok(()) => "OK".into(),
                Err(e) => format!("KO: {e}"),
            }
        }
        ["capture", "stop"] => match tap.stop() {
            Some(s) => report(&s),
            None => "KO: no capture is running".into(),
        },
        ["capture", "status"] => report(&tap.status()),
        ["tee", rest @ ..] => {
            let Some(tee) = tee else { return "KO: the audio tee has no state directory to write in".into() };
            match rest {
                ["start", holder] => tee.hold(holder).map_or_else(|e| format!("KO: {e}"), |_| tee_report(&tee.status())),
                ["stop", holder] => tee.release(holder).map_or_else(|e| format!("KO: {e}"), |s| tee_report(&s)),
                ["status"] => tee_report(&tee.status()),
                _ => USAGE.into(),
            }
        }
        ["mic", words @ ..] if !words.is_empty() => {
            if *words != ["status"] {
                if !tap.status().card {
                    return "KO: this device has no sound card to feed".into();
                }
                if let Err(e) = sim_core::mic::parse_console(words).and_then(|(source, play)| mic.set(source, play)) {
                    return format!("KO: {e}");
                }
            }
            mic.status().lines().map_or_else(|e| format!("KO: {e}"), |l| format!("{}\r\nOK", l.join("\r\n")))
        }
        _ => USAGE.into(),
    }
}

/// `audio tee`'s reply: its state, the ring's path, holders and counts, then `OK`.
fn tee_report(s: &emu_vmm::audio::tee::TeeStatus) -> String {
    let holders = if s.holders.is_empty() { "none".to_owned() } else { s.holders.join(",") };
    let mut out = format!(
        "tee: {}\r\npath: {}\r\nholders: {holders}\r\nrecords: {}\r\nframes: {}\r\nframes dropped: {}\r\n",
        if s.running { "running" } else { "stopped" },
        s.path.display(),
        s.records,
        s.frames,
        s.dropped_frames
    );
    if let Some(e) = &s.error {
        out.push_str(&format!("error: {e}\r\n"));
    }
    out.push_str("OK");
    out
}

/// The tee of `tap` into this process's ring in `<avd>/simee/` (made private here, as everything
/// that writes in it does); `None` when the directory can't be made.
pub fn audio_tee(avd_dir: &std::path::Path, tap: &Arc<emu_vmm::audio::tap::Tap>) -> Option<Arc<emu_vmm::audio::tee::Tee>> {
    match emu_avd::private::private_state_dir(avd_dir) {
        Ok(dir) => Some(Arc::new(emu_vmm::audio::tee::Tee::new(tap.clone(), dir.join(sim_core::audio_tee::file_name(std::process::id()))))),
        Err(e) => {
            eprintln!("emu: audio tee: {e}");
            None
        }
    }
}

/// Removes this process's audio tee ring from `<avd>/simee/` (an orderly exit: the tee's thread
/// and its `Tee` are never dropped, as the exit is `_exit`). Others' rings are the next boot's
/// stale-ring sweep to judge.
pub fn remove_audio_tee_ring(avd_dir: &std::path::Path) {
    let _ = std::fs::remove_file(avd_dir.join("simee").join(sim_core::audio_tee::file_name(std::process::id())));
}

const NO_STYLUS: &str = "KO: this device has no stylus device, which the pen's eraser and barrel button need (set hw.stylus=yes in the AVD's config.ini and reboot; the x86_64 Linux soft board has no stylus device)";
const NO_TOUCH: &str = "KO: this device has no touch screen (hw.screen=no-touch)";

/// Commands this console implements (stock names first, then simee extensions).
const HELP: &[(&str, &str)] = &[
    ("help|h|?", "print a list of commands"),
    ("help-verbose", "print a list of commands with descriptions"),
    ("kill", "kill the emulator instance"),
    ("quit|exit", "quit control session"),
    ("event", "simulate hardware events"),
    ("avd", "control virtual device execution"),
    ("finger", "manage emulator fingerprint"),
    ("geo", "Geo-location commands"),
    ("power", "power related commands"),
    ("rotate", "rotate the screen clockwise by 90 degrees"),
    ("fold", "fold the device"),
    ("unfold", "unfold the device"),
    ("posture", "change posture of foldable device"),
    ("sms", "SMS related commands"),
    ("gsm", "GSM related commands"),
    ("network", "manage network settings"),
    ("redir", "manage port redirections"),
    ("proxy", "manage network proxy server settings"),
    (
        "audio",
        "capture what the guest plays: capture start|stop|status, tee start|stop|status; feed its microphone: mic off|silence|tone|file|status (simee)",
    ),
    ("ble", "a simulated BLE peripheral in the guest's radio range: start|set|status|stop (simee)"),
    ("ping", "check if the emulator is alive"),
    ("sensor", "manage emulator sensors"),
    ("screenshot", "take a screenshot of the display"),
    ("rotation", "degrees the guest rotated its display, which screenshots and touches follow (simee)"),
    ("touch", "touch the screen at x y (simee)"),
    ("touchpad", "touch the touchpad at x y, display glasses (simee)"),
    ("pen", "a stylus on the screen at x y: hover, down, move, up, leave (simee)"),
    ("clipboard", "get or set the guest clipboard (simee)"),
    ("frames", "number of frames presented; frames stats [window_s]: rate, intervals, long frames (simee)"),
    ("xr", "Android XR head pose, room, input mode and pointer (simee)"),
    ("car", "get or set vehicle HAL properties on Automotive images (simee)"),
    ("camera", "list or relink the back and front cameras' sources (simee)"),
    ("memory", "host RSS, guest free memory, balloon size; memory target <MiB> sizes the balloon (simee)"),
    ("clock", "freeze, resume, step or change the rate of guest time; clock status (simee)"),
    ("disk", "disk status: the disks whose writes wait for space on the host (simee)"),
    ("profile", "sample every vCPU's stack from the hypervisor: profile start|status|stop (simee)"),
];

/// How long `memory` waits for the guest to answer a request for fresh statistics. Linux's
/// driver answers from a workqueue at once; a guest that doesn't leaves the last set standing.
const FRESH_STATS_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// simee extension: `memory` reports the emu process's resident memory, how much of that is guest RAM (measured over
/// emu's own mapping of it, for callers that count guest RAM once) and, with `-balloon`, the
/// balloon's size and target and the guest's latest statistics (asked for fresh first), as one
/// `key=value` line (`emu_proto::memory::Report::to_line`). `memory target <MiB>` asks the
/// balloon to hold that much of the guest's memory (0 lets it all go), then reports.
/// A target is bounded by `ram_bytes`, the guest's RAM as booted, and once the guest reports it,
/// by its `MemTotal` (`emu_proto::memory::target_refusal`). `software` names why there's no
/// balloon when there isn't one.
fn memory(
    balloon: Option<&emu_vmm::virtio::balloon::Control>,
    ram_bytes: u64,
    software: bool,
    args: &[&str],
    host_rss: Option<u64>,
    guest_resident: Option<u64>,
) -> String {
    use emu_proto::memory::{Balloon, PAGE_BYTES, Report, target_pages, target_refusal};
    use emu_vmm::virtio::balloon::stat;
    const USAGE: &str = "KO: usage: memory | memory resident | memory target <MiB>";
    // The guest RAM figure alone: one `mincore` pass, without waiting for the balloon's statistics
    // (what `devices_usage` reads for every device it lists).
    if let ["resident"] = args {
        return format!("{}\r\nOK", emu_proto::memory::resident_line(guest_resident));
    }
    let Some(b) = balloon else {
        return match args {
            [] => format!("{}\r\nOK", Report { guest_ram_resident_bytes: guest_resident, ..Report::without_balloon(host_rss) }.to_line()),
            ["target", ..] if software => {
                "KO: no balloon: an x86_64 guest has no balloon device; -balloon works only for arm64 guests".into()
            }
            ["target", ..] => "KO: no balloon: start emu with -balloon to size the guest's memory".into(),
            _ => USAGE.into(),
        };
    };
    match args {
        [] => {}
        ["target", mib] => {
            let Ok(mib) = mib.parse::<u64>() else { return USAGE.into() };
            let pages = match target_pages(mib) {
                Ok(p) => p,
                Err(e) => return format!("KO: {e}"),
            };
            if let Some(why) = target_refusal(mib, ram_bytes, b.snapshot().stat(stat::MEMTOT)) {
                return format!("KO: {why}");
            }
            b.set_target(pages);
        }
        _ => return USAGE.into(),
    }
    let before = b.snapshot().stats_updates;
    if b.request_stats() {
        let deadline = std::time::Instant::now() + FRESH_STATS_WAIT;
        while b.snapshot().stats_updates == before && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    let snap = b.snapshot();
    let report = Report {
        host_rss_bytes: host_rss,
        guest_ram_resident_bytes: guest_resident,
        balloon: if snap.active { Balloon::Active } else { Balloon::Waiting },
        reporting: snap.reporting,
        balloon_bytes: u64::from(snap.actual_pages) * PAGE_BYTES,
        target_bytes: u64::from(snap.target_pages) * PAGE_BYTES,
        reported_bytes: snap.reported_bytes,
        released_bytes: snap.released_bytes,
        guest_total_bytes: snap.stat(stat::MEMTOT),
        guest_free_bytes: snap.stat(stat::MEMFREE),
        guest_available_bytes: snap.stat(stat::AVAIL),
        guest_caches_bytes: snap.stat(stat::CACHES),
    };
    format!("{}\r\nOK", report.to_line())
}

/// This process's resident memory: `/proc/self/status` on Linux, `ps` elsewhere (macOS has no
/// safe call for it; `ps` reads the same `proc_pidinfo` the kernel keeps). `None` if neither
/// answers (Windows).
fn host_rss() -> Option<u64> {
    if cfg!(target_os = "linux") {
        return std::fs::read_to_string("/proc/self/status").ok().and_then(|s| emu_proto::memory::rss_from_proc_status(&s));
    }
    if !cfg!(unix) {
        return None;
    }
    let out = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().ok()?;
    out.status.success().then(|| emu_proto::memory::rss_from_ps(&String::from_utf8_lossy(&out.stdout))).flatten()
}

/// `camera list` (each camera's source) and `camera link <back|front> <source>`: a relink takes
/// effect on the guest's next frame, at the size its camera is open at.
fn camera(args: &[&str]) -> String {
    use emu_vmm::pipe::camera::{Cameras, Facing, parse_link};
    let cameras = Cameras::global();
    match args {
        ["list"] => {
            let lines: Vec<String> = Facing::ALL
                .iter()
                .map(|&f| format!("{}: {}", f.dir(), cameras.linked(f).map_or("none".to_string(), |s| s.to_string())))
                .collect();
            format!("{}\r\nOK", lines.join("\r\n"))
        }
        ["link", facing, source @ ..] if !source.is_empty() => {
            let Some(facing) = Facing::parse(facing) else { return "KO: no such camera (back or front)".into() };
            match parse_link(&source.join(" ")) {
                Ok(link) => {
                    cameras.link(facing, link);
                    "OK".into()
                }
                Err(e) => format!("KO: {e}"),
            }
        }
        _ => "KO: usage: camera list | camera link back|front <source id>|emulated|none".into(),
    }
}

fn token_path() -> Option<PathBuf> {
    // `HOME` on unix, `USERPROFILE` on Windows, as the stock emulator has it.
    std::env::home_dir().map(|h| h.join(".emulator_console_auth_token"))
}

/// The auth token in the file at `path`, creating one like the stock emulator does when the file
/// is missing. An empty file disables authentication.
fn token_at(path: &std::path::Path) -> Option<String> {
    token_state(path).ok().flatten()
}

/// [`token_at`] that tells "no token" (`Ok(None)`: an empty file) from a file that could not be
/// read (`Err`). Only a missing file is made; any other error (after the retries of
/// `read_to_string_rewritten`) must not replace a token another process is using, and a caller
/// that gates access on the token must fail closed on it.
fn token_state(path: &std::path::Path) -> std::io::Result<Option<String>> {
    match sim_core::hostfs::read_to_string_rewritten(path) {
        Ok(t) => Ok(Some(t.trim().to_string()).filter(|t| !t.is_empty())),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        Err(_) => {
            let token = sim_core::entropy::hex(12)?[..16].to_string();
            write_atomically(path, &token)?;
            Ok(Some(token))
        }
    }
}

/// Writes `contents` to `path` through a temporary file in the same directory and a rename, so a
/// concurrent reader sees the old file or the whole new one, never an empty one (which would turn
/// authentication off). The file is the owner's alone (0600 on unix; on Windows the per-user
/// directory's access list): it holds a token (the console's, or the running-instance file's
/// `grpc.token`).
fn write_atomically(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    use sim_core::hostfs::OpenOptionsExt;
    use std::io::Write;
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.{}.{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(contents.as_bytes()))
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// What a console serves: the device behind the commands.
pub trait Served: Send + Sync + 'static {
    /// The answer to one authenticated command line, split into words ([`command`]).
    fn command(&self, words: &[&str]) -> String;
    /// `kill`: stops the device.
    fn kill(&self);
}

impl Served for ConsoleInfo {
    fn command(&self, words: &[&str]) -> String {
        command(self, words)
    }

    fn kill(&self) {
        // While the guest still runs: a folded foldable's forced size goes with emu.
        if let Some(fold) = &self.fold {
            fold.release();
        }
        #[cfg(boots)]
        emu_vmm::request_stop(&self.stop);
        #[cfg(not(boots))]
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

pub fn serve(port: u16, info: impl Served) -> Result<()> {
    serve_with(port, info, token_path()).map(|_| ())
}

/// [`serve`] with the token file at `token_file`; returns the port it listens on (`port` 0 picks
/// one). The token file exists before the port is bound, as stock makes it at startup: a client
/// that connects the moment the port opens reads the token first, and a file made by its own
/// connection would leave it unauthenticated (every command then answers `KO: unknown command`).
fn serve_with(port: u16, info: impl Served, token_file: Option<PathBuf>) -> Result<u16> {
    if let Some(path) = &token_file {
        let _ = token_at(path);
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).with_context(|| format!("binding console port {port}"))?;
    let bound = listener.local_addr()?.port();
    serve_on(listener, info, token_file, Limits::default())?;
    Ok(bound)
}

/// How many sessions the console serves at once, each one a thread (#1586). Stock serves every
/// client from one event loop with no limit; here a session is a thread, so the count is bounded.
#[derive(Clone, Copy, Debug)]
struct Limits {
    /// Sessions not yet authenticated. Each reads at most [`PRE_AUTH_MAX_LINE`] bytes of a line,
    /// so a client without the token makes emu hold at most this many threads and 4 KiB lines.
    unauthed: usize,
    /// Sessions in all, authenticated or not: what bounds threads when authentication is off.
    sessions: usize,
    /// How long a new session is safe from eviction while it authenticates (`adb emu` and simee
    /// send `auth` with their first line, within milliseconds).
    grace: Duration,
}

impl Default for Limits {
    /// 16 clients waiting to authenticate is far more than anything that holds the token opens
    /// at once (`adb emu` and simee open one session per command); 64 in all leaves room for
    /// parallel automation over one device.
    fn default() -> Self {
        Limits { unauthed: 16, sessions: 64, grace: Duration::from_millis(500) }
    }
}

/// One session the console holds a slot for.
struct Held {
    id: u64,
    /// When it was accepted.
    since: Instant,
    /// To shut the session down when a newer one takes its slot.
    sock: TcpStream,
    /// Set once it authenticates.
    authed: Arc<AtomicBool>,
}

/// The sessions being served, oldest first.
#[derive(Default)]
struct Slots {
    held: Mutex<Vec<Held>>,
    next: AtomicU64,
}

impl Slots {
    fn held(&self) -> std::sync::MutexGuard<'_, Vec<Held>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A slot for `sock` accepted at `now`. With `limits.sessions` held, or `limits.unauthed` of
    /// them unauthenticated, the oldest unauthenticated session older than `limits.grace` is shut
    /// down to make room; None when there is none. So a client without the token can't hold
    /// every slot against one that has it, nor evict one that is still authenticating. (`now` is
    /// a parameter so the policy is tested without waiting.)
    fn take(self: &Arc<Self>, sock: &TcpStream, limits: Limits, now: Instant) -> Option<Slot> {
        let mut held = self.held();
        let unauthed = held.iter().filter(|h| !h.authed.load(Ordering::Acquire)).count();
        if held.len() >= limits.sessions || unauthed >= limits.unauthed {
            let at =
                held.iter().position(|h| !h.authed.load(Ordering::Acquire) && now.saturating_duration_since(h.since) >= limits.grace)?;
            // Its thread ends on the closed socket; its own release then finds nothing to remove.
            emu_vmm::end_connection(&held.remove(at).sock);
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let authed = Arc::new(AtomicBool::new(false));
        held.push(Held { id, since: now, sock: sock.try_clone().ok()?, authed: authed.clone() });
        Some(Slot { slots: self.clone(), id, authed })
    }
}

/// A session's slot: given back when the session's thread ends (or never starts).
struct Slot {
    slots: Arc<Slots>,
    id: u64,
    authed: Arc<AtomicBool>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.slots.held().retain(|h| h.id != self.id);
    }
}

/// What a client over [`Limits`] reads before the console closes its connection.
const TOO_MANY: &str = "KO: too many console connections\r\n";

/// Serves on a listener already bound, authenticating with the token file at `token_file`, which
/// the caller has created before binding (see [`serve_with`]).
fn serve_on(listener: TcpListener, info: impl Served, token_file: Option<PathBuf>, limits: Limits) -> Result<()> {
    let info = Arc::new(info);
    let slots = Arc::new(Slots::default());
    std::thread::Builder::new().name("console".into()).spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let Some(slot) = slots.take(&stream, limits, Instant::now()) else {
                // Told why, then closed before it costs a thread. A fresh socket's send buffer
                // takes the line; the timeout only guards the accept loop.
                let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
                let _ = stream.write_all(TOO_MANY.as_bytes());
                continue;
            };
            let info = info.clone();
            let token_file = token_file.clone();
            let _ = std::thread::Builder::new().name("console-session".into()).spawn(move || {
                let _ = session(stream, &*info, token_file.as_deref(), &slot);
            });
        }
    })?;
    Ok(())
}

/// The longest command line a session reads once authenticated, terminator excluded: a
/// `clipboard set-hex` of the largest clipboard the guest can hold, so simee can always put a
/// saved clipboard back (and the largest `type` paste fits well within it). A longer line is
/// refused and ends the session instead of growing a buffer for as long as a client keeps
/// sending (#1420).
const MAX_LINE: usize = "clipboard set-hex ".len() + 2 * emu_vmm::pipe::clipboard::MAX;

/// The longest line a session reads before it authenticates (#1586): stock's console line buffer
/// (`char buff[4096]` in android-emu's `console.cpp`), ample for `auth <16 hex digits>`. A longer
/// one is refused with `KO: line over 4096 bytes` and ends the session, as [`MAX_LINE`] does
/// after authentication (stock instead wraps its buffer and runs the line's tail).
const PRE_AUTH_MAX_LINE: usize = 4096;

/// A line longer than the cap [`read_line`] was given.
#[derive(Debug, PartialEq, Eq)]
struct TooLong;

/// The next line, without its `\n` or `\r\n`, read no further than `cap` bytes into it; `None` at
/// the end of the stream. A line that isn't UTF-8 is an error, as `BufRead::lines` has it.
fn read_line(reader: &mut impl BufRead, cap: usize) -> std::io::Result<Option<Result<String, TooLong>>> {
    let mut buf = Vec::new();
    // Room for a full line's `\r\n`: past that, the line is over the cap whatever follows.
    if std::io::Read::take(&mut *reader, cap as u64 + 2).read_until(b'\n', &mut buf)? == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    if buf.len() > cap {
        return Ok(Some(Err(TooLong)));
    }
    String::from_utf8(buf).map(|s| Some(Ok(s))).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// How long a refused client has to read why ([`end_refused`]).
const REFUSED_WAIT: Duration = Duration::from_secs(1);

/// The most [`end_refused`] reads of what a refused client had already sent.
const REFUSED_DISCARD: usize = 1 << 20;

/// Ends a session whose client may still be sending, after its last answer: a FIN, then up to
/// [`REFUSED_WAIT`] for the client to read it and close. Closing at once, with input unread, sends
/// a reset, and Windows then drops the answer the client hasn't read yet. Reads no more than
/// [`REFUSED_DISCARD`], so a client that keeps sending isn't read for long; one that sends more
/// than that before it reads anything still gets the reset. The caller holds the session's slot.
/// A session that hasn't authenticated can lose the slot to a newer one, and its thread is then
/// gone within [`REFUSED_WAIT`].
fn end_refused(sock: &mut TcpStream) {
    use std::io::Read;
    let until = Instant::now() + REFUSED_WAIT;
    let _ = sock.shutdown(std::net::Shutdown::Write);
    let mut sink = [0u8; 4096];
    let mut discarded = 0;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        if discarded >= REFUSED_DISCARD {
            return std::thread::sleep(left);
        }
        if sock.set_read_timeout(Some(left)).is_err() {
            return;
        }
        match sock.read(&mut sink) {
            Ok(0) | Err(_) => return,
            Ok(n) => discarded += n,
        }
    }
}

fn session(stream: TcpStream, info: &impl Served, token_file: Option<&std::path::Path>, slot: &Slot) -> std::io::Result<()> {
    // Replies are small and the client waits for each: no Nagle delay behind a delayed ACK.
    stream.set_nodelay(true)?;
    let mut out = stream.try_clone()?;
    // An unreadable token file refuses the session: it never means "no authentication".
    let token = match token_file.map(token_state).transpose() {
        Ok(token) => token.flatten(),
        Err(e) => {
            let _ = out.write_all(b"KO: cannot read the console auth token\r\n");
            end_refused(&mut out);
            return Err(e);
        }
    };
    let mut authed = token.is_none();
    slot.authed.store(authed, Ordering::Release);
    if authed {
        out.write_all(b"Android Console: type 'help' for a list of commands\r\nOK\r\n")?;
    } else {
        let path = token_file.map(|p| p.display().to_string()).unwrap_or_default();
        out.write_all(
            format!(
                "Android Console: Authentication required\r\nAndroid Console: type 'auth <auth_token>' to authenticate\r\n\
                 Android Console: you can find your <auth_token> in \r\n'{path}'\r\nOK\r\n"
            )
            .as_bytes(),
        )?;
    }
    let mut reader = BufReader::new(stream);
    loop {
        let cap = if authed { MAX_LINE } else { PRE_AUTH_MAX_LINE };
        let Some(line) = read_line(&mut reader, cap)? else { break };
        let Ok(line) = line else {
            out.write_all(format!("KO: line over {cap} bytes\r\n").as_bytes())?;
            end_refused(reader.get_mut());
            return Ok(());
        };
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some(&cmd) = words.first() else { continue };
        let reply = match (cmd, authed) {
            ("auth", _) => {
                if words.get(1).copied() == token.as_deref() || token.is_none() {
                    authed = true;
                    slot.authed.store(true, Ordering::Release);
                    "Android Console: type 'help' for a list of commands\r\nOK".to_string()
                } else {
                    "KO: authentication token does not match ~/.emulator_console_auth_token".to_string()
                }
            }
            // Stock closes without a reply; `adb emu <cmd>` sends `quit` after the command and
            // prints everything it reads, so an extra OK leaks into answers like `avd name`.
            ("quit" | "exit", _) => return Ok(()),
            (_, false) => "KO: unknown command, try 'help'".to_string(),
            (kill, true) if kill == sim_core::console::KILL => {
                out.write_all(b"OK: killing emulator, bye bye\r\n")?;
                info.kill();
                return Ok(());
            }
            (_, true) => info.command(&words),
        };
        let mut reply = reply;
        reply.push_str("\r\n");
        out.write_all(reply.as_bytes())?;
    }
    Ok(())
}

/// One authenticated command line (split into words), answered as stock does: the reply's lines
/// ending in `OK`, or `KO: <reason>`. `auth`, `quit` and `kill` belong to the session.
fn command(info: &ConsoleInfo, words: &[&str]) -> String {
    let Some(&cmd) = words.first() else { return String::new() };
    match cmd {
        // Lists what simee implements, in stock's format (tools probe it, e.g. for "finger").
        "help" | "h" | "?" | "help-verbose" => {
            if let Some(help) = words.get(1).and_then(|name| crate::stock_console::help(name)) {
                return help;
            }
            let mut s = String::from("Android console commands:\r\n\r\n");
            for (name, what) in HELP {
                s.push_str(&format!("    {name:<16} {what}\r\n"));
            }
            s.push_str("\r\ntry 'help <command>' for command-specific help\r\nOK");
            s
        }
        "ping" => "I am alive!\r\nOK".to_string(),
        "screenshot" => screenshot(info, &words[1..]),
        "event" => event(info, &words[1..]),
        "sensor" => sensor(&info.sensors, info.fold.as_deref(), &words[1..]),
        "geo" => geo(info, &words[1..]),
        "power" => power(info, &words[1..]),
        "sms" => sms(&info.telephony, &words[1..]),
        "gsm" => gsm(&info.telephony, &words[1..]),
        "xr" => xr(info, &words[1..]),
        "car" => car(info, &words[1..]),
        "clock" => clock(info, &words[1..]),
        "disk" => disk(info, &words[1..]),
        "profile" => profile(info, &words[1..]),
        "audio" => audio(&info.audio, info.audio_tee.as_deref(), &info.mic, &words[1..]),
        // simee, #2524: the words and the answer are `sim_core::ble_console`'s.
        "ble" => match sim_core::ble_console::Command::parse(&words[1..]).and_then(|c| info.ble.run(c)) {
            Ok(status) => format!("{}\r\nOK", status.line()),
            Err(e) => format!("KO: {e}"),
        },
        "memory" => memory(
            info.balloon.as_deref(),
            info.guest_ram_bytes,
            info.software_mode,
            &words[1..],
            host_rss(),
            emu_vmm::guest_ram::resident_bytes(),
        ),
        "fold" if words.get(1) == Some(&"status") => crate::fold::status(info.fold.as_deref()),
        "fold" | "unfold" | "posture" => crate::fold::console(info.fold.as_deref(), words),
        // Stock: rotate the device 90° clockwise. Gravity in device coordinates turns the
        // other way, and the guest's auto-rotation follows the accelerometer if it will; the
        // frames turn when the guest reports that it rotated (`crate::instance`'s logcat watch).
        "rotate" => rotate(&info.sensors),
        // Stock says OK whether or not the guest listens.
        "finger" => finger(&info.fingerprint, &words[1..]).map_or_else(|usage| format!("KO: {usage}"), |_| "OK".into()),
        // simee extension: `camera list` / `camera link back|front <source id>|emulated|none`.
        "camera" => camera(&words[1..]),
        // simee extension: `clipboard get` / `clipboard set <text>` (words joined by single
        // spaces), and the byte-exact `clipboard get-hex` / `clipboard set-hex <hex>`, and `clipboard status` (`pending` while
        // the guest hasn't taken the queued text, `delivered`, or `no-guest`).
        "clipboard" => match words.get(1).copied() {
            Some("status") => format!("{}\r\nOK", info.clipboard.delivery().word()),
            Some("get-hex") => format!("{}\r\nOK", sim_core::paste::hex_encode(&info.clipboard.get())),
            Some("set-hex") => match sim_core::paste::hex_decode(words.get(2).copied().unwrap_or("")) {
                Some(bytes) if words.len() <= 3 && std::str::from_utf8(&bytes).is_ok() => {
                    info.clipboard.set(&bytes);
                    "OK".into()
                }
                _ => "KO: usage: clipboard set-hex <hex of UTF-8 text>".into(),
            },
            Some("get") => format!("{}\r\nOK", String::from_utf8_lossy(&info.clipboard.get())),
            Some("set") => {
                info.clipboard.set(words[2..].join(" ").as_bytes());
                "OK".into()
            }
            _ => "KO: usage: clipboard get|set <text>|get-hex|set-hex <hex>|status".into(),
        },
        // simee extension: how far the frames are turned clockwise to show the guest's display
        // upright, in degrees (the guest's own rotation): what `touch`, `pen` and screenshots
        // are turned by.
        // `unknown` where emu doesn't read the guest's rotation (API 29 and 30): frames and
        // touches stay in panel space there, whichever way the guest turned.
        "rotation" => match &info.display {
            _ if info.rotation_unknown => "rotation: unknown\r\nOK".into(),
            Some(d) => format!("rotation: {}\r\nOK", d.rotation().degrees()),
            None => "rotation: 0\r\nOK".into(),
        },
        "touch" => {
            // simee extension: `touch <x> <y> [down|up|tap]` in pixels of the screen as
            // screenshots show it.
            let g = info.inputs.lock().unwrap_or_else(|e| e.into_inner());
            match (g.as_ref(), words.get(1).and_then(|v| v.parse().ok()), words.get(2).and_then(|v| v.parse().ok())) {
                (Some(Inputs { touch: None, .. }), _, _) => NO_TOUCH.to_string(),
                (Some(Inputs { touch: Some(touch), .. }), Some(x), Some(y)) => {
                    let (x, y) = to_scanout(info, x, y);
                    match words.get(3).copied().unwrap_or("tap") {
                        "down" => touch.touch(x, y, true),
                        "up" => touch.touch(x, y, false),
                        _ => {
                            touch.touch(x, y, true);
                            touch.touch(x, y, false);
                        }
                    }
                    "OK".to_string()
                }
                _ => "KO: usage: touch <x> <y> [down|up|tap]".to_string(),
            }
        }
        // simee extension: `touchpad <x> <y> [down|up|tap]` in touchpad units (display glasses).
        "touchpad" => {
            let g = info.inputs.lock().unwrap_or_else(|e| e.into_inner());
            match (g.as_ref(), words.get(1).and_then(|v| v.parse().ok()), words.get(2).and_then(|v| v.parse().ok())) {
                (Some(Inputs { touchpad: None, .. }), _, _) => "KO: this device has no touchpad (hw.touchpad0)".to_string(),
                (Some(Inputs { touchpad: Some(pad), .. }), Some(x), Some(y)) => match words.get(3).copied().unwrap_or("tap") {
                    "down" | "move" => {
                        pad.touch(x, y, true);
                        "OK".to_string()
                    }
                    "up" => {
                        pad.touch(x, y, false);
                        "OK".to_string()
                    }
                    "tap" => {
                        pad.touch(x, y, true);
                        pad.touch(x, y, false);
                        "OK".to_string()
                    }
                    other => format!("KO: bad phase '{other}' (down, move, up, tap)"),
                },
                _ => "KO: usage: touchpad <x> <y> [down|move|up|tap]".to_string(),
            }
        }
        // simee extension: a stylus on the touch screen at pixels of the screen as screenshots
        // show it, what stock's gRPC `PenEvent` sends (`sim_core::stylus::USAGE`).
        "pen" => {
            let g = info.inputs.lock().unwrap_or_else(|e| e.into_inner());
            let Some(inputs) = g.as_ref() else { return "KO: no input devices".into() };
            let Some(touch) = &inputs.touch else { return NO_TOUCH.into() };
            let (w, h) = shown_size(info, inputs.screen);
            // With a stylus device the pen is its own; without one it rides on the touch screen,
            // which has no stylus keys (they'd make Gboard treat finger taps as pen taps, #4182).
            let pen = inputs.stylus.as_ref().unwrap_or(touch);
            match sim_core::stylus::PenSample::parse(&words[1..]) {
                Ok(s) if inputs.stylus.is_none() && (s.eraser || s.button) => NO_STYLUS.into(),
                Ok(s) if s.x as u32 >= w || s.y as u32 >= h => format!("KO: ({}, {}) is off the {w}x{h} screen", s.x, s.y),
                Ok(s) => {
                    let (x, y) = to_scanout(info, s.x, s.y);
                    pen.pen(sim_core::stylus::PenSample { x, y, ..s });
                    "OK".into()
                }
                Err(e) => format!("KO: {e}"),
            }
        }
        // `frames`: the frame count; `frames stats [window_s]`: the frame monitor's rollup (#665),
        // one `key=value` line (`sim_trace::frames::Rollup::to_line`). A window over `MAX_WINDOW_S` is
        // clamped to it (the ring holds 10 s); the answer's `window_s` says what it covered.
        "frames" => match (&info.display, &words[1..]) {
            (None, _) => "KO: no display".to_string(),
            (Some(d), []) => format!("{}\r\nOK", d.frames()),
            (Some(d), ["stats", rest @ ..]) if rest.len() <= 1 => {
                match rest.first().map_or(Ok(sim_trace::frames::DEFAULT_WINDOW_S), |w| w.parse::<f64>()) {
                    Ok(w) if w > 0.0 && w.is_finite() => format!("{}\r\nOK", d.frame_rollup(w).to_line()),
                    _ => format!(
                        "KO: usage: frames stats [window_s], window_s > 0, windows over {} s are clamped to {} s (the ring holds that much)",
                        sim_trace::frames::MAX_WINDOW_S,
                        sim_trace::frames::MAX_WINDOW_S
                    ),
                }
            }
            _ => "KO: usage: frames | frames stats [window_s]".to_string(),
        },
        "avd" => match words.get(1).copied() {
            Some("name") => format!("{}\r\nOK", info.avd_name),
            Some("status") => "virtual device is running\r\nOK".to_string(),
            Some("id") => format!("{}\r\nOK", info.instance_id.as_ref().unwrap_or(&info.avd_name)),
            Some("snapshot") => avd_snapshot(&words[2..]),
            _ => "KO: unsupported 'avd' subcommand in simee".to_string(),
        },
        other => {
            let net = NetState { network: &info.network, nat_flows: &info.nat_flows, redirects: &info.redirects };
            net_command(&net, words).or_else(|| crate::stock_console::answer(words)).unwrap_or_else(|| not_dispatched(other))
        }
    }
}

/// `finger touch <id>` and `finger remove`, without the first word: whether the guest's reader noticed.
pub fn finger(reader: &emu_vmm::pipe::fingerprint::Fingerprint, words: &[&str]) -> Result<bool, &'static str> {
    let noticed = match words {
        ["touch", id, ..] => id.parse().ok().filter(|id| *id > 0).map(|id| reader.touch(id)),
        ["remove", ..] => Some(reader.remove()),
        _ => None,
    };
    noticed.ok_or("usage: finger touch <fingerid> | finger remove")
}

/// The stock console's commands (the emulator console documentation's list), which a name that
/// isn't dispatched here may still be.
const STOCK_COMMANDS: &[&str] = &[
    "automation",
    "avd",
    "cdma",
    "crash",
    "crash-on-exit",
    "debug",
    "event",
    "finger",
    "geo",
    "gsm",
    "kill",
    "network",
    "power",
    "quit",
    "redir",
    "rotate",
    "screenrecord",
    "sensor",
    "sms",
    "snapshot",
    "vm",
    "window",
];

/// The answer to a command no arm dispatches (#4205): a stock command simee hasn't built yet says
/// so; a name that is no command at all gets the stock console's own `unknown command` answer.
/// Whether `name` is a command of a machine's console, simee's own ones included.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn is_command(name: &str) -> bool {
    STOCK_COMMANDS.contains(&name) || HELP.iter().any(|(names, _)| names.split('|').any(|n| n == name))
}

fn not_dispatched(name: &str) -> String {
    if STOCK_COMMANDS.contains(&name) {
        format!("KO: '{name}' is not implemented in simee yet")
    } else {
        "KO: unknown command, try 'help'".to_string()
    }
}

/// `<discovery dir>/avd/running/pid_<pid>.ini`, which tools read to find running instances.
///
/// The directory is the one the stock emulator and the SDK tools use
/// (`~/Library/Caches/TemporaryItems/avd/running` on macOS), so it can't move; but something can
/// empty it while emu runs (#832: macOS's temporary-items purge, a cache cleaner), and then
/// discovery says the device isn't running. A stock emulator run with `-grpc` empties it too, at
/// its start and at its exit (#984, stock 37.2.13): it keeps only entries whose process's
/// executable path names an emulator (`emulator` anywhere in it, as in the SDK overlay's
/// `emulator/emulator`, or stock's qemu binary name; never `emu`), whatever the file's contents or
/// mode, so matching stock's format or its `-rw------T` doesn't help. While the advertisement lives, a thread watches the
/// directory (`emu_hvf::host::DirWatch`: kqueue on macOS, inotify on Linux) and writes it back when it is gone, so an idle
/// device costs no wakeups for it (#2722). Where there is no watch (Windows, or a directory that can't be watched), the
/// thread checks every [`ADVERTISEMENT_REFRESH`] instead.
///
/// On Linux other tools look somewhere else (`emu_avd::linux_discovery_dir`), so there the same
/// file is in both places.
pub struct Advertisement {
    path: PathBuf,
    keeper: Option<Keeper>,
    /// The same advertisement where Linux's tools look; it goes when this one does.
    _for_tools: Option<Box<Advertisement>>,
}

/// The refresh thread and what stops it: dropping the sender ends a polling wait, dropping the
/// watch's stop handle ends a watching one.
struct Keeper {
    stop: (std::sync::mpsc::Sender<()>, Option<emu_hvf::host::DirWatchStop>),
    handle: std::thread::JoinHandle<()>,
}

/// How often a running emu checks that its advertisement is still there when it can't watch the
/// directory: one `stat`. It bounds how long a stock emulator's start or exit (#984) hides the
/// device from tools that list running emulators; at 2 s (#930) that gap was 0.4 to 1.7 s on a
/// device.
const ADVERTISEMENT_REFRESH: std::time::Duration = std::time::Duration::from_millis(200);

/// The ports and instance id an advertisement shows.
#[derive(Clone, Copy)]
pub(crate) struct Ports<'a> {
    pub console: u16,
    pub adb: u16,
    pub id: Option<&'a str>,
}

impl Advertisement {
    /// `adb_port`: where adb listens (`-ports`); `id`: `-id`, else the AVD name is the instance id.
    /// `extra`: more `key=value` lines (the gRPC service's `grpc.port` and `grpc.token`).
    pub fn write(
        avd_name: &str,
        avd_dir: &std::path::Path,
        console_port: u16,
        adb_port: u16,
        id: Option<&str>,
        extra: &str,
    ) -> Option<Advertisement> {
        let who = Ports { console: console_port, adb: adb_port, id };
        let write = |dir: &std::path::Path| Self::write_with(dir, avd_name, avd_dir, who, extra, ADVERTISEMENT_REFRESH);
        #[cfg_attr(not(target_os = "linux"), expect(unused_mut, reason = "one place is enough there"))]
        let mut ours = write(&emu_avd::running_dir()?)?;
        #[cfg(target_os = "linux")]
        {
            let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
            let dir = emu_avd::linux_discovery_dir(&var, &emu_avd::run_user_dir());
            ours._for_tools = dir.and_then(|dir| write(&dir)).map(Box::new);
        }
        Some(ours)
    }

    /// [`Advertisement::write`] into `dir` with adb at the console port + 1 and no `-id`, restored
    /// every `every` while it lives.
    #[cfg(test)]
    pub(crate) fn write_in(
        dir: &std::path::Path,
        avd_name: &str,
        avd_dir: &std::path::Path,
        console_port: u16,
        extra: &str,
        every: std::time::Duration,
    ) -> Option<Advertisement> {
        let who = Ports { console: console_port, adb: console_port + 1, id: None };
        Self::write_with(dir, avd_name, avd_dir, who, extra, every)
    }

    pub(crate) fn write_with(
        dir: &std::path::Path,
        avd_name: &str,
        avd_dir: &std::path::Path,
        who: Ports<'_>,
        extra: &str,
        every: std::time::Duration,
    ) -> Option<Advertisement> {
        std::fs::create_dir_all(dir).ok()?;
        prune_stale(dir);
        let path = dir.join(format!("pid_{}.ini", std::process::id()));
        let cmdline: Vec<String> = std::env::args().collect();
        let process = i32::try_from(std::process::id()).ok().and_then(emu_avd::process_identity);
        let process = process.map(|p| format!("{}={p}\n", emu_avd::PROCESS_KEY)).unwrap_or_default();
        let body = format!(
            "port.serial={}\nport.adb={}\navd.name={avd_name}\navd.id={}\navd.dir={}\ncmdline=\"{}\"\nemulator=simee\n{process}{}={}\n{extra}",
            who.console,
            who.adb,
            who.id.unwrap_or(avd_name),
            avd_dir.display(),
            cmdline.join("\" \""),
            sim_core::stream::ADVERTISED_INPUT_KEY,
            sim_core::stream::INPUT_VERSION
        );
        write_atomically(&path, &body).ok()?;
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let (watch, watch_stop) = match emu_hvf::host::DirWatch::new(dir) {
            Ok((w, s)) => (Some(w), Some(s)),
            Err(_) => (None, None),
        };
        let keeper = {
            let path = path.clone();
            std::thread::Builder::new()
                .name("advertisement".into())
                .spawn(move || keep(&path, &body, watch, &rx, every))
                .ok()
                .map(|handle| Keeper { stop: (tx, watch_stop), handle })
        };
        Some(Advertisement { path, keeper, _for_tools: None })
    }
}

/// The refresh thread: restores the advertisement whenever its directory changes, and polls every
/// `every` once there is no watch (none on this host, or its directory couldn't be watched again).
/// Until the sender or the watch's stop handle drops: `Drop` stops this before it removes the file.
fn keep(
    path: &std::path::Path,
    body: &str,
    mut watch: Option<emu_hvf::host::DirWatch>,
    rx: &std::sync::mpsc::Receiver<()>,
    every: std::time::Duration,
) {
    use emu_hvf::host::DirEvent;
    while let Some(w) = &mut watch {
        match w.wait() {
            Ok(DirEvent::Changed) => {
                restore(path, body);
            }
            Ok(DirEvent::Stopped) => return,
            Err(_) => {
                // The directory couldn't be watched again (`restore` couldn't make it): poll.
                watch = None;
                restore(path, body);
            }
        }
    }
    while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(every) {
        restore(path, body);
    }
}

/// Writes the advertisement `body` back to `path` (and its directory) when something removed it;
/// whether it did. One in place is left as it is.
fn restore(path: &std::path::Path, body: &str) -> bool {
    if path.symlink_metadata().is_ok() {
        return false;
    }
    path.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok()) && write_atomically(path, body).is_ok()
}

/// Removes simee advertisements whose process is gone (a teardown that hit the hard-exit
/// timer skips the Drop below). Stale entries claim ports and confuse discovery tools.
/// Stock emulator files are left alone.
fn prune_stale(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let Some(name) = e.file_name().to_str().map(str::to_owned) else { continue };
        // A `Running::writing_out` mark that an emu which was killed left.
        let marks = name.strip_prefix("pid_").and_then(|n| n.strip_suffix(".writing")).and_then(|pid| pid.parse().ok());
        if marks.is_some_and(|pid| !emu_avd::pid_alive(pid)) {
            let _ = std::fs::remove_file(e.path());
            continue;
        }
        let Some((running, live)) = std::fs::read_to_string(e.path()).ok().and_then(|t| emu_avd::Running::parse_live(&name, &t)) else {
            continue;
        };
        if running.simee && !live {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Every way `run` ends (power-off, console `kill`, a signal, an error) drops this; a forced
/// `process::exit` skips it, and the next start's [`prune_stale`] removes the file. Dropping the
/// sender and the watch's stop handle wakes the refresh thread out of its wait at once, so the
/// join is bounded by one `stat` (or one rewrite), never by [`ADVERTISEMENT_REFRESH`]; the file
/// goes only after the thread has stopped, so it can't be written back.
impl Drop for Advertisement {
    fn drop(&mut self) {
        if let Some(Keeper { stop, handle }) = self.keeper.take() {
            drop(stop);
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use emu_proto::vhal::{GEAR_SELECTION, Message, MsgType, PropValue};
    use emu_vmm::pipe::car::CarService;
    use emu_vmm::pipe::xr::XrService;
    use emu_vmm::pipe::{HostMsg, PipeCtx, PipeService, WorkerEvent};
    use emu_vmm::virtio::input::{EV_KEY, EV_REL, Input, InputEvent, Kind, REL_WHEEL};
    use sim_core::form_factor::FormFactor;

    use super::*;

    /// A console as a device of `form_factor` gets it: its sensors, and the XR link or the
    /// vehicle HAL when the image has one.
    fn console(form_factor: FormFactor) -> ConsoleInfo {
        let mask = sim_core::goldfish::sensor_mask(|_| None, form_factor, Some(34));
        let sensors = Arc::new(emu_vmm::pipe::sensors::Sensors::new(mask));
        let fold = (form_factor == FormFactor::Foldable)
            .then(|| Arc::new(crate::fold::Foldable::new(sim_core::fold::pixel_fold().hinge, (2208, 1840), sensors.clone(), true)));
        ConsoleInfo {
            avd_name: "Test_AVD".into(),
            instance_id: None,
            stop: Arc::default(),
            display: None,
            inputs: Arc::default(),
            pointer: Default::default(),
            sensors,
            clipboard: Arc::default(),
            fingerprint: Arc::default(),
            gps: Arc::default(),
            battery: Arc::default(),
            telephony: Arc::default(),
            xr: (form_factor == FormFactor::Vision).then(Arc::default),
            car: (form_factor == FormFactor::Auto).then(Arc::default),
            network: Arc::default(),
            nat_flows: Arc::default(),
            redirects: Arc::default(),
            audio: Arc::default(),
            audio_tee: None,
            mic: Arc::new(emu_vmm::audio::mic::Mic::new(Arc::default())),
            ble: Arc::default(),
            fold,
            balloon: None,
            guest_ram_bytes: 2 << 30,
            software_mode: false,
            rotation_unknown: false,
            clock: Default::default(),
            profiler: Arc::default(),
            disk_waits: Arc::default(),
            profile_dir: Some(std::env::temp_dir()),
        }
    }

    struct Devices {
        touch: Option<Input>,
        keyboard: Input,
        rotary: Input,
        mouse: Option<Input>,
    }

    /// Attaches input devices (a 720x1280 touch screen unless `no_touch`; the dual-mode mouse
    /// on request) that no guest driver has taken, so the events a command sends stay queued.
    fn attach_inputs(info: &ConsoleInfo, with_mouse: bool) -> Devices {
        attach(info, with_mouse, true)
    }

    fn attach(info: &ConsoleInfo, with_mouse: bool, touch_screen: bool) -> Devices {
        let (touch, th) = if touch_screen {
            let (t, h) = Input::new(Kind::Touch { width: 720, height: 1280, screen: true }, "touch");
            (Some(t), Some(h))
        } else {
            (None, None)
        };
        let (keyboard, kh) = Input::new(Kind::Keyboard, "keyboard");
        let (rotary, rh) = Input::new(Kind::Rotary, "rotary");
        let (mouse, mh) = if with_mouse {
            let (m, h) = Input::new(Kind::DualModeMouse, "mouse");
            (Some(m), Some(h))
        } else {
            (None, None)
        };
        *info.inputs.lock().expect("inputs") =
            Some(Inputs { screen: (720, 1280), touch: th, keyboard: kh, rotary: rh, mouse: mh, touchpad: None, stylus: None });
        Devices { touch, keyboard, rotary, mouse }
    }

    fn run(info: &ConsoleInfo, line: &str) -> String {
        command(info, &line.split_whitespace().collect::<Vec<_>>())
    }

    /// The golden build stops its child through the console like `adb emu kill` does: greeting,
    /// `auth`, `kill`, and the instance's stop flag is set.
    #[test]
    fn the_golden_builds_console_stop_authenticates_and_kills() {
        use std::sync::atomic::Ordering;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let dir = std::env::temp_dir().join(format!("emu-console-stop-{}-{port}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let token_file = dir.join(".emulator_console_auth_token");
        let info = console(FormFactor::Phone);
        let stop = info.stop.clone();
        serve_on(listener, info, Some(token_file.clone()), Limits::default()).expect("serve");
        let token = token_at(&token_file).expect("token");
        assert!(crate::golden::console_kill_with(port, Some("wrong")).is_err(), "a wrong token is refused");
        assert!(!stop.load(Ordering::SeqCst));
        crate::golden::console_kill_with(port, Some(&token)).expect("kill");
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while !stop.load(Ordering::SeqCst) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(stop.load(Ordering::SeqCst), "the console's kill requested a stop");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A client that connects as soon as `serve` returns finds the token file, and is asked to
    /// authenticate rather than let in unauthenticated.
    #[test]
    fn a_client_connecting_right_after_serve_finds_the_token_file() {
        use std::io::Read;
        let dir = std::env::temp_dir().join(format!("emu-console-first-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let token_file = dir.join(".emulator_console_auth_token");
        let port = serve_with(0, console(FormFactor::Phone), Some(token_file.clone())).expect("serve");
        let token = std::fs::read_to_string(&token_file).expect("token file exists once serve returns");
        assert_eq!(token.trim().len(), 16, "{token}");
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
        s.write_all(format!("auth {}\r\nquit\r\n", token.trim()).as_bytes()).expect("write");
        let mut out = String::new();
        s.read_to_string(&mut out).expect("read");
        assert!(out.starts_with("Android Console: Authentication required\r\n"), "{out}");
        assert!(out.contains("type 'help' for a list of commands\r\nOK\r\n"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A console with a token, served with `limits`: its port, token and directory (removed by
    /// the caller).
    fn served(name: &str, limits: Limits) -> (u16, String, PathBuf) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let dir = std::env::temp_dir().join(format!("emu-console-{name}-{}-{port}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let token_file = dir.join(".emulator_console_auth_token");
        let token = token_at(&token_file).expect("token");
        serve_on(listener, console(FormFactor::Phone), Some(token_file), limits).expect("serve");
        (port, token, dir)
    }

    /// A connection to `port` whose greeting (up to its first `OK`) has been read: the server
    /// holds a slot for it.
    fn greeted(port: u16) -> (TcpStream, String) {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
        let out = read_until(&mut s, &["OK\r\n", TOO_MANY]);
        (s, out)
    }

    /// What `s` sends up to and including the first of `ends`, or to its end.
    fn read_until(s: &mut TcpStream, ends: &[&str]) -> String {
        use std::io::Read;
        let mut out = Vec::new();
        let mut byte = [0u8; 1];
        while !ends.iter().any(|e| out.ends_with(e.as_bytes())) && matches!(s.read(&mut byte), Ok(1)) {
            out.push(byte[0]);
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Sends `bytes` of `a` (no newline) in 64 KiB chunks until done or the server closes,
    /// on its own thread: the server may close mid-write, and that write's error is the point.
    fn flood(s: &TcpStream, bytes: usize) -> std::thread::JoinHandle<usize> {
        let mut w = s.try_clone().expect("clone");
        std::thread::spawn(move || {
            let chunk = vec![b'a'; 64 << 10];
            let mut sent = 0;
            while sent < bytes && w.write_all(&chunk).is_ok() {
                sent += chunk.len();
            }
            sent
        })
    }

    /// Before authentication a line over [`PRE_AUTH_MAX_LINE`] is refused and the session ends
    /// (#1586): a client without the token gets 4 KiB of line, not [`MAX_LINE`]'s 33 MB.
    #[test]
    fn a_line_over_the_pre_auth_cap_is_refused_and_ends_the_session() {
        use std::io::Read;
        let (port, _, dir) = served("pre-auth-line", Limits::default());
        let (mut s, greeting) = greeted(port);
        assert!(greeting.starts_with("Android Console: Authentication required\r\n"), "{greeting}");
        let writer = flood(&s, 64 << 20);
        let mut out = Vec::new();
        let read = s.read_to_end(&mut out);
        let out = String::from_utf8_lossy(&out);
        assert!(read.is_ok() || out.contains("KO:"), "the session neither answered nor closed: {read:?}");
        assert_eq!(out, format!("KO: line over {PRE_AUTH_MAX_LINE} bytes\r\n"));
        // The server stopped reading at the cap: the flood met a closed socket well before 64 MiB.
        assert!(writer.join().expect("writer") < 64 << 20, "the server kept reading");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The refusal reaches a client that is slow to read it, with input the server never took: the
    /// session ends with a FIN, not a reset (after which Windows drops what wasn't read).
    #[test]
    fn a_refused_client_that_reads_late_still_gets_the_answer() {
        use std::io::Read;
        let (port, _, dir) = served("late-reader", Limits::default());
        let (mut s, _) = greeted(port);
        s.write_all(&vec![b'a'; 64 << 10]).expect("an over-long line");
        std::thread::sleep(Duration::from_millis(200));
        let mut out = String::new();
        s.read_to_string(&mut out).expect("a FIN after the answer, not a reset");
        assert_eq!(out, format!("KO: line over {PRE_AUTH_MAX_LINE} bytes\r\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Once authenticated a session takes lines past the pre-auth cap, up to [`MAX_LINE`]; a
    /// longer one is refused and ends the session (#1420).
    #[test]
    fn an_authenticated_session_takes_long_lines_up_to_the_cap() {
        use std::io::Read;
        let (port, token, dir) = served("authed-line", Limits::default());
        let (mut s, _) = greeted(port);
        s.write_all(format!("auth {token}\r\n").as_bytes()).expect("auth");
        assert!(read_until(&mut s, &["OK\r\n", "KO"]).ends_with("commands\r\nOK\r\n"));
        let text = "x".repeat(PRE_AUTH_MAX_LINE);
        let line = format!("clipboard set-hex {}\r\n", sim_core::paste::hex_encode(text.as_bytes()));
        assert!(line.len() > 2 * PRE_AUTH_MAX_LINE);
        s.write_all(line.as_bytes()).expect("long line");
        assert_eq!(read_until(&mut s, &["OK\r\n", "\r\n"]), "OK\r\n");
        s.write_all(b"avd name\r\n").expect("command");
        assert_eq!(read_until(&mut s, &["OK\r\n", "KO"]), "Test_AVD\r\nOK\r\n");
        let writer = flood(&s, MAX_LINE + (1 << 20));
        let mut out = Vec::new();
        let read = s.read_to_end(&mut out);
        let out = String::from_utf8_lossy(&out);
        assert!(read.is_ok() || out.contains("KO:"), "the session neither answered nor closed: {read:?}");
        assert_eq!(out, format!("KO: line over {MAX_LINE} bytes\r\n"));
        writer.join().expect("writer");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reading a line never takes more than the cap (plus `\r\n` and the reader's buffer) from an
    /// endless stream: an over-long line is refused without being buffered whole.
    #[test]
    fn read_line_stops_reading_an_endless_line_at_the_cap() {
        struct Counted(u64);
        impl std::io::Read for Counted {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                buf.fill(b'a');
                self.0 += buf.len() as u64;
                Ok(buf.len())
            }
        }
        let mut reader = BufReader::with_capacity(512, Counted(0));
        assert_eq!(read_line(&mut reader, PRE_AUTH_MAX_LINE).expect("read").expect("line"), Err(TooLong));
        let consumed = reader.get_ref().0 as usize;
        assert!(consumed <= PRE_AUTH_MAX_LINE + 2 + 512, "read {consumed} bytes");
    }

    /// At most `unauthed` sessions wait to authenticate: the next connection is told
    /// [`TOO_MANY`] and closed, an authenticated session no longer counts, and a client leaving
    /// frees its slot (#1586).
    #[test]
    fn unauthenticated_sessions_are_bounded_and_free_their_slots() {
        // A grace no test outlasts: nothing is evicted here.
        let limits = Limits { unauthed: 2, sessions: 3, grace: Duration::from_secs(3600) };
        let (port, token, dir) = served("bound", limits);
        let (mut a, greeting) = greeted(port);
        assert!(greeting.starts_with("Android Console: Authentication required"), "{greeting}");
        let (b, _) = greeted(port);
        let (mut refused, out) = greeted(port);
        assert_eq!(out, TOO_MANY);
        assert_eq!(read_until(&mut refused, &[]), "", "closed after the message");
        // `a` authenticates: its slot no longer counts against `unauthed`, and it still works.
        a.write_all(format!("auth {token}\r\nping\r\n").as_bytes()).expect("auth");
        assert!(read_until(&mut a, &["alive!\r\nOK\r\n", "KO"]).ends_with("I am alive!\r\nOK\r\n"));
        let (c, out) = greeted(port);
        assert!(out.starts_with("Android Console: Authentication required"), "{out}");
        // Three sessions in all: the fourth is refused though only two are unauthenticated.
        assert_eq!(greeted(port).1, TOO_MANY);
        drop(b);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let (_d, out) = greeted(port);
            if out.starts_with("Android Console") {
                break;
            }
            assert_eq!(out, TOO_MANY);
            assert!(Instant::now() < deadline, "the slot never freed");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// At the bound a newcomer takes the place of the oldest unauthenticated session past its
    /// grace; never an authenticated one or one still within its grace.
    #[test]
    fn a_newcomer_evicts_only_an_unauthenticated_session_past_its_grace() {
        use std::io::Read;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let pair = || {
            let c = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
            let (s, _) = listener.accept().expect("accept");
            (c, s)
        };
        let (mut c1, s1) = pair();
        let (_c2, s2) = pair();
        let (_c3, s3) = pair();
        let (_c4, s4) = pair();
        let limits = Limits { unauthed: 2, sessions: 64, grace: Duration::from_millis(500) };
        let slots = Arc::new(Slots::default());
        let t0 = Instant::now();
        let a = slots.take(&s1, limits, t0).expect("free");
        let b = slots.take(&s2, limits, t0 + Duration::from_millis(100)).expect("free");
        assert!(slots.take(&s3, limits, t0 + Duration::from_millis(499)).is_none(), "both within their grace");
        let c = slots.take(&s3, limits, t0 + Duration::from_millis(500)).expect("evicts the oldest");
        assert!(slots.held().iter().all(|h| h.id != a.id), "the oldest went");
        let mut buf = [0u8; 1];
        assert_eq!(c1.read(&mut buf).expect("read"), 0, "the evicted session's socket is shut down");
        b.authed.store(true, Ordering::Release);
        c.authed.store(true, Ordering::Release);
        let d = slots.take(&s4, limits, t0 + Duration::from_secs(3600)).expect("authenticated sessions don't count");
        drop((a, b, c));
        assert_eq!(slots.held().len(), 1, "dropped slots are given back");
        drop(d);
        assert!(slots.held().is_empty());
    }

    /// An evicted session's thread ends though its client stays connected and says nothing (#5045).
    #[test]
    fn an_evicted_sessions_thread_ends_while_its_silent_client_stays() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let dir = std::env::temp_dir().join(format!("emu-console-evicted-{}-{port}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let token_file = dir.join(".emulator_console_auth_token");
        token_at(&token_file).expect("token");
        let limits = Limits { unauthed: 1, sessions: 64, grace: Duration::ZERO };
        let slots = Arc::new(Slots::default());
        let connected = std::thread::spawn(move || greeted(port));
        let (served, _) = listener.accept().expect("accept");
        let slot = slots.take(&served, limits, Instant::now()).expect("free");
        let thread = std::thread::spawn(move || drop(session(served, &console(FormFactor::Phone), Some(&token_file), &slot)));
        let (_silent, greeting) = connected.join().expect("client");
        assert!(greeting.starts_with("Android Console: Authentication required"), "{greeting}");
        // Greeted: let its thread get to the read.
        std::thread::sleep(Duration::from_millis(200));
        assert!(!thread.is_finished(), "the session waits for its client");
        let _second = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
        let (newer, _) = listener.accept().expect("accept");
        let evicted = Instant::now();
        let _slot = slots.take(&newer, limits, evicted).expect("evicts the silent one");
        while !thread.is_finished() {
            assert!(evicted.elapsed() < Duration::from_secs(5), "the evicted session still holds its thread");
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The cap fits the longest lines simee sends: the largest `type` paste, and a restore of the
    /// largest clipboard the guest can hold.
    #[test]
    fn the_line_cap_fits_the_largest_paste_and_clipboard_restore() {
        let paste = "clipboard set-hex ".len() + 2 * 4 * sim_core::paste::MAX_TYPE_CHARS;
        assert!(paste <= MAX_LINE, "{paste}");
        let restore = "clipboard set-hex ".len() + 2 * emu_vmm::pipe::clipboard::MAX;
        assert!(restore <= MAX_LINE, "{restore}");
        let info = console(FormFactor::Phone);
        let text = "\u{1f600}".repeat(sim_core::paste::MAX_TYPE_CHARS);
        let mut reader = std::io::Cursor::new(format!("clipboard set-hex {}\r\nnext\n", sim_core::paste::hex_encode(text.as_bytes())));
        let line = read_line(&mut reader, MAX_LINE).expect("read").expect("a line").expect("fits");
        assert_eq!(run(&info, &line), "OK");
        assert_eq!(info.clipboard.get(), text.as_bytes());
        assert_eq!(read_line(&mut reader, MAX_LINE).expect("read").expect("next").expect("fits"), "next", "the terminator went");
        assert!(read_line(&mut reader, MAX_LINE).expect("read").is_none(), "end of stream");
    }

    /// A line exactly at the cap is read, one byte more isn't, and the last line needs no newline.
    #[test]
    fn read_line_holds_lines_to_the_cap() {
        let mut r = std::io::Cursor::new(b"abcd\r\nabcde\n".to_vec());
        assert_eq!(read_line(&mut r, 4).expect("read").expect("line").expect("fits"), "abcd");
        assert_eq!(read_line(&mut r, 4).expect("read").expect("line"), Err(TooLong));
        let mut r = std::io::Cursor::new(b"tail".to_vec());
        assert_eq!(read_line(&mut r, 4).expect("read").expect("line").expect("fits"), "tail");
        let mut r = std::io::Cursor::new(vec![0xff, b'\n']);
        assert!(read_line(&mut r, 4).is_err(), "not UTF-8 ends the session, as before");
    }

    /// The token exists, as stock's does, before a client reads it: a missing file gets one (16 hex
    /// digits), an existing one is kept, and an empty one turns authentication off.
    #[test]
    fn the_auth_token_is_made_once_and_kept() {
        let dir = std::env::temp_dir().join(format!("emu-console-token-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join(".emulator_console_auth_token");
        let _ = std::fs::remove_file(&path);
        let made = token_at(&path).expect("made");
        assert!(made.len() == 16 && made.bytes().all(|b| b.is_ascii_hexdigit()), "{made}");
        assert_eq!(std::fs::read_to_string(&path).expect("written"), made);
        assert_eq!(token_at(&path).as_deref(), Some(made.as_str()), "kept");
        std::fs::write(&path, "").expect("empty");
        assert_eq!(token_at(&path), None, "an empty file turns authentication off");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A token file that cannot be read (here a directory standing in for it) never opens the
    /// console: the session is refused before any command, and the file is left alone.
    #[test]
    fn an_unreadable_token_file_refuses_the_session() {
        let dir = std::env::temp_dir().join(format!("emu-console-unreadable-{}", std::process::id()));
        let token_file = dir.join(".emulator_console_auth_token");
        std::fs::create_dir_all(&token_file).expect("a directory where the file should be");
        assert!(token_state(&token_file).is_err(), "a read error is an error, not no token");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        serve_on(listener, console(FormFactor::Phone), Some(token_file.clone()), Limits::default()).expect("serve");
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
        s.write_all(b"ping\r\n").expect("write");
        let mut out = String::new();
        let _ = std::io::Read::read_to_string(&mut s, &mut out);
        assert!(out.contains("KO"), "refused: {out:?}");
        assert!(!out.contains("I am alive") && !out.contains("OK"), "no open console: {out:?}");
        assert!(token_file.is_dir(), "not replaced by a new token");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A token written while another thread reads the file is never seen empty, and no temporary
    /// file is left behind.
    #[test]
    fn the_token_file_is_written_atomically() {
        let dir = std::env::temp_dir().join(format!("emu-console-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join(".emulator_console_auth_token");
        write_atomically(&path, "0123456789abcdef").expect("first");
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader = {
            let (path, stop) = (path.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    assert_eq!(sim_core::hostfs::read_to_string_rewritten(&path).expect("read").len(), 16, "never empty or partial");
                }
            })
        };
        for i in 0..500 {
            write_atomically(&path, &format!("{i:016x}")).expect("rewrite");
        }
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        reader.join().expect("reader");
        assert_eq!(std::fs::read_dir(&dir).expect("dir").count(), 1, "no temporary file left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Round trips through the real console server, as `adb emu` and simee make them: one TCP
    /// session per call, pipelined commands, then `quit`.
    ///     cargo test --release -p simee-emu console_latency -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark"]
    fn console_latency() {
        use std::io::Read;
        use std::time::Instant;
        let port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("probe").local_addr().expect("addr").port();
        serve(port, console(FormFactor::Phone)).expect("serve");
        let auth = token_path().and_then(|p| token_at(&p)).map(|t| format!("auth {t}\r\n")).unwrap_or_default();
        for commands in [1usize, 10] {
            let script = format!("{auth}{}quit\r\n", "ping\r\n".repeat(commands));
            let n = 50;
            let start = Instant::now();
            for _ in 0..n {
                let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
                s.write_all(script.as_bytes()).expect("write");
                let mut out = String::new();
                s.read_to_string(&mut out).expect("read");
                assert_eq!(out.matches("I am alive!").count(), commands);
            }
            println!(
                "console: {commands:>2} command(s) per session: {:.2} ms per session",
                start.elapsed().as_secs_f64() * 1000.0 / f64::from(n)
            );
        }
    }

    #[test]
    fn ble_answers_its_status_and_says_what_a_start_needs() {
        use sim_core::ble_peripheral::{Peripheral, Service};
        let info = console(FormFactor::Phone);
        let off = run(&info, "ble status");
        assert!(off.starts_with(r#"{"state":"off","#) && off.ends_with("}\r\nOK"), "{off}");
        assert!(run(&info, "ble").starts_with("KO: usage: ble start"));
        // The built-in controller: no radio a peripheral could be in.
        let services = vec![Service { uuid: "180F".into(), characteristics: vec![] }];
        let start = sim_core::ble_console::Command::Start(Peripheral { name: "a b".into(), services, ..Default::default() });
        let refused = run(&info, &format!("ble {}", start.words().expect("words")));
        assert!(refused.starts_with("KO: ") && refused.contains("-bt-netsim"), "{refused}");
        assert_eq!(run(&info, "ble stop"), off);
    }

    #[test]
    fn audio_mic_sets_and_reports_a_source() {
        let info = console(FormFactor::Phone);
        assert_eq!(run(&info, "audio mic status"), "mic: off\r\nheard_ms: 0\r\nsource: off\r\nOK");
        assert_eq!(run(&info, "audio mic silence"), "KO: this device has no sound card to feed");
        info.audio.set_card(true);
        let tone = "mic: waiting\r\nheard_ms: 0\r\nsource: tone hz=660 gain=0.5 loop=1 delay_ms=0\r\nOK";
        assert_eq!(run(&info, "audio mic tone hz=660"), tone);
        assert_eq!(run(&info, "audio mic noise"), "KO: source must be off, silence, tone or file, not `noise`");
        assert_eq!(run(&info, "audio mic status"), tone, "a refused source changes nothing");
        assert!(run(&info, "audio mic off").starts_with("mic: off\r\n"));
        assert!(run(&info, "audio mic").starts_with("KO: usage"));
    }

    #[cfg(unix)]
    #[test]
    fn audio_capture_starts_stops_and_reports_the_format() {
        let info = console(FormFactor::Phone);
        let usage = "KO: usage: audio capture start <path|unix:socket> [wav|raw] | audio capture stop | audio capture status \
                     | audio tee start <holder> | audio tee stop <holder> | audio tee status \
                     | audio mic off|silence|tone|file [hz=] [gain=] [path=] [loop=] [delay_ms=] [duration_ms=] | audio mic status";
        let path = std::env::temp_dir().join(format!("emu-audio-capture-{}.wav", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let start = format!("audio capture start {}", path.display());
        assert_eq!(run(&info, &start), "KO: this device has no sound card to capture");
        info.audio.set_card(true);
        assert_eq!(run(&info, "audio capture stop"), "KO: no capture is running");
        assert!(run(&info, "audio capture status").starts_with("capture: stopped\r\nformat: unknown"));
        for round in 0..2 {
            let _ = std::fs::remove_file(&path);
            assert_eq!(run(&info, &start), "OK", "round {round}");
            assert!(run(&info, &start).starts_with("KO: already capturing"));
            assert!(run(&info, "audio capture status").starts_with("capture: running\r\n"));
            let pcm = emu_vmm::audio::tap::PcmFormat { rate: 44_100, channels: 1, format: emu_vmm::audio::Format::S16 };
            info.audio.offer(pcm, &[1, 0, 2, 0]);
            let stopped = run(&info, "audio capture stop");
            assert_eq!(
                stopped, "capture: stopped\r\nformat: 44100 Hz 1 ch s16\r\nframes captured: 2\r\nframes dropped: 0\r\nOK",
                "round {round}"
            );
            let wav = std::fs::read(&path).expect("capture file");
            assert_eq!(wav, [emu_vmm::audio::tap::wav_header(pcm, 4), vec![1, 0, 2, 0]].concat());
        }
        let _ = std::fs::remove_file(&path);
        // A refused second start leaves the running capture's file alone.
        {
            assert_eq!(run(&info, &start), "OK");
            info.audio
                .offer(emu_vmm::audio::tap::PcmFormat { rate: 8_000, channels: 1, format: emu_vmm::audio::Format::S16 }, &[1, 0, 2, 0]);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while info.audio.status().captured_frames < 2 {
                assert!(std::time::Instant::now() < deadline, "the capture never took the frames");
                std::thread::yield_now();
            }
            assert_eq!(run(&info, &start), "KO: already capturing; stop it first");
            run(&info, "audio capture stop");
            let wav = std::fs::read(&path).expect("capture file");
            assert_eq!(wav.len(), 44 + 4, "the first capture's samples survived the refused start");
            let _ = std::fs::remove_file(&path);
        }
        // Owner-only, and an existing file is refused rather than truncated.
        assert_eq!(run(&info, &start), "OK");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&path).expect("file").permissions().mode() & 0o777, 0o600);
        }
        run(&info, "audio capture stop");
        assert!(run(&info, &start).starts_with("KO: cannot open "), "an existing file is refused");
        assert!(path.exists());
        let _ = std::fs::remove_file(&path);
        assert!(run(&info, "audio capture start /nonexistent-dir/x.wav").starts_with("KO: cannot open /nonexistent-dir/x.wav: "));
        assert_eq!(run(&info, "audio capture start x.wav mp3"), usage);
        assert_eq!(run(&info, "audio"), usage);
    }

    /// #1058: `audio tee` holds a ring of what the guest plays with its stamps, per holder.
    #[cfg(unix)]
    #[test]
    fn audio_tee_starts_per_holder_and_says_where_its_ring_is() {
        let mut info = console(FormFactor::Phone);
        assert_eq!(run(&info, "audio tee status"), "KO: the audio tee has no state directory to write in");
        let avd = std::env::temp_dir().join(format!("emu-audio-tee-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&avd);
        std::fs::create_dir_all(&avd).expect("avd dir");
        info.audio_tee = audio_tee(&avd, &info.audio);
        let ring = avd.join("simee").join(format!("audio-{}-tee.ring", std::process::id()));
        assert_eq!(info.audio_tee.as_ref().map(|t| t.path().to_path_buf()), Some(ring.clone()));
        assert_eq!(run(&info, "audio tee start rec-1"), "KO: this device has no sound card to tee");
        info.audio.set_card(true);
        let started = run(&info, "audio tee start rec-1");
        assert_eq!(
            started,
            format!("tee: running\r\npath: {}\r\nholders: rec-1\r\nrecords: 0\r\nframes: 0\r\nframes dropped: 0\r\nOK", ring.display())
        );
        assert!(run(&info, "audio tee start rec-2").contains("holders: rec-1,rec-2\r\n"));
        let mut reader = sim_core::audio_tee::Reader::open(std::fs::File::open(&ring).expect("ring")).expect("reader");
        let pcm = emu_vmm::audio::tap::PcmFormat { rate: 48_000, channels: 2, format: emu_vmm::audio::Format::S16 };
        info.audio.offer_at(pcm, &[1, 0, 2, 0], 5_000_000);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let record = loop {
            if let Some(r) = reader.read_next().expect("read") {
                break r;
            }
            assert!(std::time::Instant::now() < deadline, "the tee never wrote the buffer");
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        assert_eq!((record.t_mono_ns, record.rate, record.pcm), (5_000_000, 48_000, vec![1, 2]));
        assert!(run(&info, "audio tee stop rec-1").starts_with("tee: running\r\n"));
        assert_eq!(run(&info, "audio tee stop rec-1"), "KO: rec-1 doesn't hold the tee");
        let last = run(&info, "audio tee stop rec-2");
        assert!(last.starts_with("tee: stopped\r\n") && last.contains("records: 1\r\nframes: 1\r\n"), "{last}");
        assert!(!ring.exists());
        assert!(run(&info, "audio tee status").contains("holders: none\r\n"));
        assert!(run(&info, "audio tee start").starts_with("KO: usage: "));
        for bad in ["a,b", "a:b"] {
            assert!(run(&info, &format!("audio tee start {bad}")).starts_with("KO: a holder is 1 to "), "{bad}");
        }
        assert!(run(&info, "audio tee status").contains("holders: none\r\n"), "a refused name holds nothing");
        let _ = std::fs::remove_dir_all(&avd);
    }

    /// An orderly exit is `_exit`: the tee's ring, held by a recorder, is removed by name; another
    /// process's is left for the stale-ring sweep.
    #[test]
    fn an_orderly_exit_removes_its_own_tee_ring_only() {
        let avd = std::env::temp_dir().join(format!("emu-audio-tee-exit-{}", std::process::id()));
        let dir = avd.join("simee");
        std::fs::create_dir_all(&dir).expect("dir");
        let own = dir.join(sim_core::audio_tee::file_name(std::process::id()));
        let other = dir.join(sim_core::audio_tee::file_name(std::process::id() + 1));
        for f in [&own, &other] {
            std::fs::write(f, b"ring").expect("write");
        }
        remove_audio_tee_ring(&avd);
        assert!(!own.exists() && other.exists());
        remove_audio_tee_ring(&avd); // already gone: fine
        let _ = std::fs::remove_dir_all(&avd);
    }

    #[test]
    fn help_lists_every_command_dispatched() {
        let info = console(FormFactor::Phone);
        let help = run(&info, "help");
        assert!(help.starts_with("Android console commands:\r\n") && help.ends_with("OK"), "{help}");
        for (names, _) in HELP {
            let name = names.split('|').next().expect("name");
            assert!(help.contains(names), "{name} missing from help");
            if !["kill", "quit"].contains(&name) {
                assert!(!run(&info, name).contains("is not implemented"), "{name} is listed but not dispatched");
            }
        }
        assert_eq!(run(&info, "help-verbose"), help);
        assert_eq!(run(&info, "help proxy").lines().next(), Some("manage network proxy server settings"));
        assert_eq!(run(&info, "help ping"), help, "simee has no help of its own for one command");
        assert_eq!(run(&info, "proxy set"), "KO: Argument missing");
        assert_eq!(run(&info, "ping"), "I am alive!\r\nOK");
        assert_eq!(run(&info, "avd name"), "Test_AVD\r\nOK");
        assert_eq!(run(&info, "avd id"), "Test_AVD\r\nOK", "no -id");
        let named = ConsoleInfo { instance_id: Some("farm-7".into()), ..console(FormFactor::Phone) };
        assert_eq!((run(&named, "avd id"), run(&named, "avd name")), ("farm-7\r\nOK".into(), "Test_AVD\r\nOK".into()));
        assert_eq!(run(&info, "cdma ssource nv"), "KO: 'cdma' is not implemented in simee yet");
        // A name that is no console command at all is the stock console's "unknown command" (#4205).
        assert_eq!(run(&info, "frobnicate"), "KO: unknown command, try 'help'");
    }

    /// The sockets that hold a probed port: its TCP one and, when asked for, its UDP one.
    type Held = (TcpListener, Option<std::net::UdpSocket>);

    /// A loopback port nobody holds now, with the sockets that held it: one TCP and one UDP, the
    /// UDP only when `udp` (the OS gave the TCP port, so the UDP port of that number may be taken:
    /// then the error, and the TCP socket to hold on to).
    fn probe_port(udp: bool) -> Result<(u16, Held), (String, TcpListener)> {
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = tcp.local_addr().expect("addr").port();
        if !udp {
            return Ok((port, (tcp, None)));
        }
        match std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, port)) {
            Ok(udp) => Ok((port, (tcp, Some(udp)))),
            Err(e) => Err((format!("udp:{port} probe: {e}"), tcp)),
        }
    }

    /// A loopback port nobody holds now.
    fn free_port() -> u16 {
        probe_port(false).expect("a TCP probe").0
    }

    /// Adds each `(protocol, guest port)` redirection on one fresh host port and returns it. The
    /// port is the OS's (bound on port 0, so an excluded range is never chosen) and free for every
    /// protocol in `adds`. It can still be taken before the add binds it (Windows hands a
    /// just-released port out again quickly), so on the bind KO the adds so far are undone and
    /// another port is tried. A refused port stays held until the end, so the OS can't hand the
    /// same one out again and the tries are all different ports. Windows refuses UDP (10013) on
    /// blocks of neighboring ports and hands out neighboring ports, so the tries are many enough
    /// to walk out of such a block, as in emu-vmm's `free_port`.
    fn redir_on_free_port(info: &ConsoleInfo, adds: &[(&str, u16)]) -> u16 {
        const TRIES: usize = 1024;
        let cant = "KO: can't setup redirection, port probably used by another program on host";
        let udp = adds.iter().any(|(proto, _)| *proto == "udp");
        let mut refused = Vec::new();
        // Why each port was passed over, for the panic: a flake on a host this can't be run on
        // says what the OS answered.
        let mut why = Vec::new();
        'ports: for _ in 0..TRIES {
            let (port, held) = match probe_port(udp) {
                Ok(probed) => probed,
                Err((e, tcp)) => {
                    why.push(e);
                    refused.push(tcp);
                    continue;
                }
            };
            drop(held);
            for (i, (proto, guest)) in adds.iter().enumerate() {
                let reply = run(info, &format!("redir add {proto}:{port}:{guest}"));
                if reply == "OK" {
                    continue;
                }
                assert_eq!(reply, cant);
                for (proto, _) in &adds[..i] {
                    assert_eq!(run(info, &format!("redir del {proto}:{port}")), "OK");
                }
                // Bind the number ourselves: the OS's answer says why the add was refused, and a
                // held socket keeps the next probe from being the same port.
                match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                    Ok(l) => {
                        why.push(format!("{proto}:{port} refused, yet tcp:{port} binds here"));
                        refused.push(l);
                    }
                    Err(e) => why.push(format!("{proto}:{port} refused, tcp:{port} bind: {e}")),
                }
                continue 'ports;
            }
            return port;
        }
        why.truncate(50);
        panic!("no host port could be redirected in {TRIES} tries, the first of them:\n{}", why.join("\n"));
    }

    /// A NAT serving the console's `redir` table, as eth0's does (its engine running, as the
    /// virtio-net device starts it); keep it for the test.
    fn nat_for(info: &ConsoleInfo) -> emu_vmm::net::Nat {
        use emu_vmm::virtio::net::{Backend, RxReady};
        let mut nat =
            emu_vmm::net::Nat::new(emu_vmm::net::Config { redirects: Some(info.redirects.clone()), ..Default::default() }).expect("nat");
        nat.attach(RxReady::new(std::sync::Arc::new(emu_vmm::virtio::Doorbell::default())));
        nat
    }

    /// With no NAT (a guest with no eth0) `redir add` is a KO that says so, and adds nothing.
    #[test]
    fn redir_add_without_a_nat_is_refused() {
        let info = console(FormFactor::Phone);
        info.redirects.no_nat();
        let port = free_port();
        assert_eq!(run(&info, &format!("redir add tcp:{port}:5000")), sim_core::redir::NO_NAT);
        assert!(run(&info, &format!("redir add tcp:{port}:5000")).starts_with("KO"));
        assert_eq!(run(&info, "redir list"), "no active redirections\r\nOK");
        assert!(std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err(), "no port was opened");
    }

    /// `redir add|list|del`, with stock's replies: the list in the order added, one redirection
    /// per protocol and host port, and a del of one that doesn't exist refused.
    #[test]
    fn redir_adds_lists_and_deletes_with_stocks_replies() {
        let info = console(FormFactor::Phone);
        let _nat = nat_for(&info);
        assert_eq!(run(&info, "redir list"), "no active redirections\r\nOK");
        let a = redir_on_free_port(&info, &[("tcp", 5000)]);
        let b = redir_on_free_port(&info, &[("tcp", 80)]);
        assert_eq!(run(&info, "redir list"), format!("ipv4 tcp:{a:<5} => 5000 \r\nipv4 tcp:{b:<5} => 80   \r\nOK"));
        assert_eq!(run(&info, &format!("redir add tcp:{a}:6000")), "KO: host port already active, use 'redir del' to remove first");
        assert!(std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, a)).is_ok(), "the host port is open");
        assert_eq!(run(&info, &format!("redir del tcp:{a}")), "OK");
        assert_eq!(run(&info, &format!("redir del tcp:{a}")), format!("KO: can't remove unknown redirection (tcp:{a})"));
        assert_eq!(run(&info, "redir list"), format!("ipv4 tcp:{b:<5} => 80   \r\nOK"));
        assert_eq!(run(&info, &format!("redir del tcp:{b}")), "OK");
        assert_eq!(run(&info, "redir list"), "no active redirections\r\nOK");
        // UDP, on a port number TCP has too: a separate redirection.
        let c = redir_on_free_port(&info, &[("udp", 53), ("tcp", 53)]);
        assert_eq!(run(&info, "redir list"), format!("ipv4 udp:{c:<5} => 53   \r\nipv4 tcp:{c:<5} => 53   \r\nOK"));
        assert_eq!(run(&info, &format!("redir del udp:{c}")), "OK");
        assert_eq!(run(&info, &format!("redir del tcp:{c}")), "OK");
        assert_eq!(run(&info, "redir add-ipv6 tcp:1:2"), "KO: IPv6 redirection is not implemented in simee yet (its NAT has no IPv6)");
    }

    /// A client that pipelines `redir del` and `redir add` of one port in a single write gets
    /// `OK` twice (#3333): `del` returns once the NAT has closed the listener, as stock's does.
    #[test]
    fn redir_del_then_add_of_one_port_in_one_write_answers_ok_twice() {
        let info = console(FormFactor::Phone);
        let _nat = nat_for(&info);
        let port = redir_on_free_port(&info, &[("tcp", 5000)]);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let console_port = listener.local_addr().expect("addr").port();
        serve_on(listener, info, None, Limits::default()).expect("serve");
        let (mut s, greeting) = greeted(console_port);
        assert!(greeting.ends_with("OK\r\n"), "{greeting}");
        for round in 0..200 {
            let lines = format!("redir del tcp:{port}\r\nredir add tcp:{port}:{}\r\n", 5001 + round);
            s.write_all(lines.as_bytes()).expect("write");
            assert_eq!(read_until(&mut s, &["OK\r\nOK\r\n", "KO"]), "OK\r\nOK\r\n", "round {round}");
        }
        s.write_all(format!("redir del tcp:{port}\r\n").as_bytes()).expect("write");
        assert_eq!(read_until(&mut s, &["OK\r\n", "KO"]), "OK\r\n");
    }

    /// Malformed arguments, a host port in use and a port no socket can have: stock's KOs.
    #[test]
    fn redir_refuses_what_stock_refuses() {
        let info = console(FormFactor::Phone);
        let _nat = nat_for(&info);
        for bad in ["redir add", "redir add tcp:5000", "redir add tcp:x:5000", "redir add sctp:1:2", "redir add tcp:1:2x"] {
            assert_eq!(run(&info, bad), "KO: bad redirection format, try (tcp|udp):hostport:guestport", "{bad}");
        }
        for bad in ["redir del", "redir del tcp:", "redir del tcp:1:2", "redir del foo"] {
            assert_eq!(run(&info, bad), "KO: bad redirection format, try (tcp|udp):hostport", "{bad}");
        }
        let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let busy = held.local_addr().expect("addr").port();
        let cant = "KO: can't setup redirection, port probably used by another program on host";
        assert_eq!(run(&info, &format!("redir add tcp:{busy}:5000")), cant);
        assert_eq!(run(&info, "redir add tcp:70000:5000"), cant);
        assert_eq!(run(&info, "redir list"), "no active redirections\r\nOK", "a refused add leaves nothing");
        // Byte for byte what stock's console sent (emulator 37.2.13, 2026-12-10).
        let about = "allows you to add, list and remove UDP and/or PORT redirection from the host to the device\r\nas an example, 'redir add tcp:5000:6000' will route any ipv4 packet sent to the host's TCP port 5000\r\nto TCP port 6000 of the emulated device\r\n\r\navailable sub-commands:\r\n    list             list current redirections\r\n    add              add new ipv4 redirection\r\n    del              remove existing ipv4 redirection\r\n    add-ipv6         add new ipv6 redirection\r\n    del-ipv6         remove existing ipv6 redirection\r\n\r\n";
        assert_eq!(run(&info, "redir"), format!("{about}KO: missing sub-command"));
        assert_eq!(run(&info, "redir bogus"), format!("{about}KO:  bad sub-command"));
    }

    #[test]
    fn clock_answers_through_the_model_and_says_when_nothing_applies_it() {
        use emu_proto::guest_time::{Mode, Rate, Status};
        let info = console(FormFactor::Phone);
        let status = run(&info, "clock status");
        let line = status.strip_suffix("\r\nOK").expect("a status line");
        let s = Status::parse(line).expect("a status line");
        assert_eq!((s.mode, s.applied), (Mode::Running(Rate::REAL), false));
        // Unbound (no hypervisor drives this clock): each change is a KO saying so, with the
        // model's answer.
        let frozen = run(&info, "clock freeze");
        assert!(frozen.starts_with("KO: nothing was applied"), "{frozen}");
        assert!(frozen.contains("state=frozen"), "{frozen}");
        let stepped = run(&info, "clock step 1h");
        let lead = |reply: &str| Status::parse(reply.split("says ").nth(1).expect("a status line")).expect("a status line").lead_ns;
        assert!(lead(&stepped) > 3_599_000_000_000, "{stepped}");
        assert!(run(&info, "clock rate 10").contains("rate=10"));
        assert!(run(&info, "clock resume").contains("state=running"));
        for (bad, says) in [
            ("clock rate fast", "KO: 'fast' is not a rate"),
            ("clock rate 0", "KO: rate must be from 0.001 to 1000"),
            ("clock step soon", "KO: 'soon' is not a duration"),
            ("clock step", "KO: missing <duration>"),
            ("clock rate", "KO: missing <rate>"),
        ] {
            assert!(run(&info, bad).starts_with(says), "{bad}: {}", run(&info, bad));
        }
        assert!(run(&info, "clock").ends_with("KO: missing sub-command"));
        assert!(run(&info, "clock rewind").ends_with("KO:  bad sub-command"));
    }

    #[test]
    fn profile_starts_runs_and_stops_on_bound_vcpus_and_says_why_it_cant_otherwise() {
        // Its own directory: a start prunes old profile sessions there.
        let dir = std::env::temp_dir().join(format!("emu-console-profile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let old: Vec<_> = (0..sim_trace::profile::files::KEEP_SESSIONS).map(|i| dir.join(format!("profile-1-{i}.samples"))).collect();
        for f in &old {
            std::fs::write(f, "old").expect("old session");
        }
        std::fs::write(dir.join("console.log"), "kept").expect("other file");
        let info = ConsoleInfo { profile_dir: Some(dir.clone()), ..console(FormFactor::Phone) };
        // No hypervisor here: nothing to sample.
        let unbound = run(&info, "profile start");
        assert!(unbound.starts_with("KO: no vCPU sampler here"), "{unbound}");
        assert_eq!(run(&info, "profile status"), "none\r\nOK");
        assert!(run(&info, "profile stop").starts_with("KO: no profile has run"));
        for (bad, says) in [
            ("profile start fast", "KO: 'fast' is not a rate in Hz"),
            ("profile start 1000 soon", "KO: 'soon' is not a whole number of seconds"),
        ] {
            assert_eq!(run(&info, bad), says, "{bad}");
        }
        assert!(run(&info, "profile").ends_with("KO: missing sub-command"));
        assert!(run(&info, "profile start 1 2 3").ends_with("KO:  bad sub-command"));
        // One vCPU, always idle (never says it runs): every round samples it idle.
        let _bound = info.profiler.bind(1, Box::new(|_| {}));
        let started = run(&info, "profile start 100 1");
        let path = started.strip_prefix("running ").and_then(|r| r.strip_suffix("\r\nOK")).expect("a path").to_string();
        assert!(path.contains(&format!("profile-{}-", std::process::id())), "{path}");
        assert!(run(&info, "profile start").starts_with("KO: a profile is already running"));
        let stopped = run(&info, "profile stop");
        assert!(stopped.starts_with(&format!("done {path} samples=")), "{stopped}");
        let (stats, samples) = sim_trace::profile::raw::parse(&std::fs::read_to_string(&path).expect("written")).expect("a profile");
        assert_eq!((stats.requested_hz, samples.len() as u64), (100, stats.rounds));
        assert!(run(&info, "profile status").starts_with(&format!("done {path}")));
        // The start kept the newest old sessions beside its own, and no other file went.
        let left = old.iter().filter(|f| f.exists()).count();
        assert_eq!(left, sim_trace::profile::files::KEEP_SESSIONS - 1);
        assert!(dir.join("console.log").exists());
        let _ = std::fs::remove_dir_all(&dir);
        let nowhere = ConsoleInfo { profile_dir: None, ..console(FormFactor::Phone) };
        assert_eq!(run(&nowhere, "profile start"), "KO: no state directory to write the profile to");
    }

    /// A bound clock, whose guest here never sleeps by itself: the test says it does.
    #[test]
    fn a_long_clock_step_passes_as_sleep_only_where_the_guest_may_sleep() {
        struct Host(std::time::Instant);
        impl emu_vmm::clock::ClockBackend for Host {
            fn host_ticks(&self) -> u64 {
                self.0.elapsed().as_nanos() as u64
            }
            fn freq_hz(&self) -> u64 {
                1_000_000_000
            }
            fn kick_all(&self) {}
            fn apply_offset(&self, _offset: u64) -> Result<(), String> {
                Ok(())
            }
        }
        let unbound = console(FormFactor::Phone);
        unbound.clock.allow_sleep();
        let refused = run(&unbound, "clock step 1h");
        assert!(refused.starts_with("KO: nothing was applied"), "{refused}");
        let info = console(FormFactor::Phone);
        let _gate = info.clock.bind(std::sync::Arc::new(Host(std::time::Instant::now())), 1);
        let long = run(&info, "clock step 1h");
        assert!(
            long.starts_with("step substeps=") && long.contains("\r\nnote: uptime moved too") && long.contains("-allow-suspend"),
            "{long}"
        );
        assert!(!run(&info, "clock step 60s").contains("note:"));
        info.clock.allow_sleep();
        info.clock.fell_asleep();
        let power = info.battery.state();
        let slept = run(&info, "clock step 24h");
        assert!(slept.starts_with("step substeps=1 deadlines=0 naps=1\r\nstate=running"), "{slept}");
        assert_eq!(info.battery.state(), power, "back on its charger");
        assert!(!run(&info, "clock step 60s").contains("naps="), "a short one is as before");
    }

    #[test]
    fn clock_vtimer_publishes_the_offset_when_bound_and_says_why_not_otherwise() {
        use sim_core::clock::{Timebase, Vtimer};
        // Unbound (KVM, software mode, this test's console): no offset to publish.
        let info = console(FormFactor::Phone);
        let unbound = run(&info, sim_core::clock::VTIMER_COMMAND);
        assert!(unbound.starts_with("KO: no hypervisor counter offset"), "{unbound}");
        assert_eq!(Vtimer::parse_line(&unbound), None);
        assert!(run(&info, "clock").contains("vtimer"), "listed in the sub-command help");
        // Bound: the line a recorder reads back.
        let reply = super::vtimer(Some((123_456_789, 24_000_000)), (125, 3));
        assert_eq!(reply, "offset_ticks=123456789 cntfrq_hz=24000000 timebase=125/3\r\nOK");
        assert_eq!(
            Vtimer::parse_line(&reply),
            Some(Vtimer { offset_ticks: 123_456_789, cntfrq_hz: 24_000_000, timebase: Timebase { numer: 125, denom: 3 } })
        );
    }

    #[test]
    fn memory_reports_the_host_and_sizes_the_balloon() {
        use emu_proto::memory::{Balloon, Report};
        let parse = |reply: &str| Report::parse_line(reply.strip_suffix("\r\nOK").expect("OK")).expect("report");
        // Without -balloon: the host's side only, and no target to set.
        const RAM: u64 = 2 << 30;
        let measured = parse(&memory(None, RAM, false, &[], None, Some(1 << 30)));
        assert_eq!(measured.guest_ram_resident_bytes, Some(1 << 30), "the full report carries it");
        assert_eq!(memory(None, RAM, false, &["resident"], None, Some(1 << 30)), "guest_ram_resident=1073741824\r\nOK");
        assert_eq!(memory(None, RAM, true, &["resident"], None, None), "guest_ram_resident=-\r\nOK", "software mode: unknown");
        let plain = parse(&memory(None, RAM, false, &[], Some(300 << 20), None));
        assert_eq!(plain, Report::without_balloon(Some(300 << 20)));
        assert!(memory(None, RAM, false, &["target", "256"], None, None).contains("start emu with -balloon"));
        // An x86_64 guest takes -balloon but has no device: say so, not "start emu with -balloon".
        let soft = memory(None, RAM, true, &["target", "256"], None, None);
        assert!(soft.starts_with("KO: ") && soft.contains("an x86_64 guest has no balloon device"), "{soft}");
        assert_eq!(parse(&memory(None, RAM, true, &[], None, None)).balloon, Balloon::None);
        // A balloon no driver has taken yet: the target is kept for when one does.
        let b = emu_vmm::virtio::balloon::Control::default();
        let r = parse(&memory(Some(&b), RAM, false, &[], None, None));
        assert_eq!((r.balloon, r.target_bytes, r.guest_free_bytes, r.host_rss_bytes), (Balloon::Waiting, 0, None, None));
        let r = parse(&memory(Some(&b), RAM, false, &["target", "256"], Some(1 << 30), None));
        assert_eq!((r.target_bytes, r.balloon_bytes, r.host_rss_bytes), (256 << 20, 0, Some(1 << 30)));
        assert_eq!(b.snapshot().target_pages, 65_536, "4 KiB pages");
        assert_eq!(parse(&memory(Some(&b), RAM, false, &["target", "0"], None, None)).target_bytes, 0, "0 lets it all go");
        for bad in [&["target"][..], &["target", "-1"], &["target", "lots"], &["size"], &["target", "1", "2"]] {
            assert_eq!(
                memory(Some(&b), RAM, false, bad, None, None),
                "KO: usage: memory | memory resident | memory target <MiB>",
                "{bad:?}"
            );
        }
        assert!(memory(Some(&b), RAM, false, &["target", "99999999999"], None, None).contains("past the 16 TiB"));
        // Still waiting, so MemTotal is unknown: the booted RAM bounds the target, with headroom,
        // and a refused target leaves the one before it standing.
        memory(Some(&b), RAM, false, &["target", "512"], None, None);
        for over in ["999999", "2048", "1793"] {
            let r = memory(Some(&b), RAM, false, &["target", over], None, None);
            assert!(r.starts_with("KO: ") && r.contains("give at most 1792 MiB"), "{over}: {r}");
        }
        assert_eq!((b.snapshot().active, b.snapshot().target_pages), (false, 512 * 256), "the refused targets weren't stored");
        assert_eq!(parse(&memory(Some(&b), RAM, false, &["target", "1792"], None, None)).target_bytes, 1792 << 20, "RAM less 256 MiB fits");
        // The console's own command reads this process's memory.
        let info = console(FormFactor::Phone);
        let r = parse(&run(&info, "memory"));
        assert_eq!(r.balloon, Balloon::None);
        if cfg!(target_os = "linux") {
            assert!(r.host_rss_bytes.is_some_and(|b| b > 0), "{r:?}");
        }
    }

    /// AutoMobile's `setDeviceState --networkCondition`: a profile's delay and speed, the
    /// `network status` readback, then the reset to `none`/`full`.
    #[test]
    fn network_speed_and_delay_answer_as_stock_and_show_in_status() {
        let info = console(FormFactor::Phone);
        let unshaped = "Current network status:\r\n  download speed:          0 bits/s (0.0 KB/s)\r\n  upload speed:            0 bits/s (0.0 KB/s)\r\n  minimum latency:  0 ms\r\n  maximum latency:  0 ms\r\nOK";
        assert_eq!(run(&info, "network status"), unshaped);
        assert_eq!(run(&info, "network delay umts"), "OK");
        assert_eq!(run(&info, "network speed umts"), "OK");
        assert_eq!(
            run(&info, "network status"),
            "Current network status:\r\n  download speed:     384000 bits/s (46.9 KB/s)\r\n  upload speed:       384000 bits/s (46.9 KB/s)\r\n  minimum latency:  35 ms\r\n  maximum latency:  200 ms\r\nOK"
        );
        assert_eq!(run(&info, "network speed 14.4:80"), "OK");
        assert!(
            run(&info, "network status").contains("  download speed:      80000 bits/s (9.8 KB/s)\r\n  upload speed:        14400 bits/s")
        );
        assert_eq!(run(&info, "network speed warp"), "KO: invalid <speed> argument, see 'help network speed' for valid values");
        assert_eq!(run(&info, "network delay slow"), "KO: invalid <delay> argument, see 'help network delay' for valid values");
        assert!(run(&info, "network status").contains("minimum latency:  35 ms"), "a rejected argument changes nothing");
        assert_eq!(run(&info, "network speed"), "KO: missing <speed> argument, see 'help network speed'");
        assert_eq!(run(&info, "network delay"), "KO: missing <delay> argument, see 'help network delay'");
        assert_eq!(run(&info, "network delay none"), "OK");
        assert_eq!(run(&info, "network speed full"), "OK");
        assert_eq!(run(&info, "network status"), unshaped);
        assert!(!info.network.lock().expect("network").is_shaped());

        let missing = run(&info, "network");
        assert!(missing.starts_with("allows you to manage the settings related to the network data connection of the\r\n"), "{missing}");
        assert!(missing.contains("\r\navailable sub-commands:\r\n    status           dump network status\r\n"), "{missing}");
        assert!(missing.ends_with("\r\n\r\nKO: missing sub-command"), "{missing}");
        assert!(run(&info, "network warp").ends_with("\r\nKO:  bad sub-command"));
    }

    #[test]
    fn proxy_sets_and_clears_the_nats_proxy() {
        let info = console(FormFactor::Phone);
        let at = || info.nat_flows.lock().expect("flows").proxy.as_ref().map(|p| p.addr.to_string());
        assert_eq!(run(&info, "proxy set http://127.0.0.1:8888"), "OK");
        assert_eq!(at().as_deref(), Some("127.0.0.1:8888"));
        assert_eq!(run(&info, "proxy set nonsense"), "KO: Failed to set proxy");
        assert_eq!(at().as_deref(), Some("127.0.0.1:8888"), "a refused one changes nothing");
        assert_eq!(run(&info, "proxy set"), "KO: Argument missing");
        assert_eq!(run(&info, "proxy clear"), "OK");
        assert_eq!(at(), None);
        assert!(run(&info, "proxy").ends_with("KO: missing sub-command"));
    }

    #[test]
    fn network_capture_starts_and_stops_a_pcap_file() {
        let info = console(FormFactor::Phone);
        let dir = std::env::temp_dir().join(format!("simee-console-pcap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("a file.pcap");
        assert_eq!(run(&info, &format!("network capture start {}", path.display())), "OK");
        info.nat_flows.lock().expect("flows").capture.frame(b"frame");
        assert_eq!(run(&info, "network capture stop"), "OK");
        assert_eq!(run(&info, "network capture stop"), "OK", "none runs: OK, as on stock");
        assert_eq!(std::fs::read(&path).expect("file").len(), 24 + 16 + 5);
        std::fs::write(&path, b"notes").expect("write");
        let refused = run(&info, &format!("network capture start {}", path.display()));
        assert!(refused.starts_with("KO: could not start capture: ") && refused.contains("not a capture"), "{refused}");
        std::fs::remove_dir_all(&dir).expect("clean");
        assert!(run(&info, "network capture start").starts_with("KO: missing <file> argument"));
        assert!(run(&info, "network capture").ends_with("\r\n\r\nKO: missing sub-command"));
        assert!(run(&info, "network capture warp").ends_with("\r\nKO:  bad sub-command"));
    }

    /// simee's `network flows`: the NAT's TCP connection starts, a line each, then OK; none is OK.
    #[test]
    fn network_flows_lists_the_nats_connection_starts() {
        let info = console(FormFactor::Phone);
        assert_eq!(run(&info, "network flows"), "OK");
        let end = |s: &str| s.parse().expect("an address");
        info.nat_flows.lock().expect("flows").opened_tcp(end("10.0.2.15:40000"), end("93.184.215.14:443"), 1_796_000_000_000);
        let reply = run(&info, "network flows");
        assert_eq!(reply, "tcp 10.0.2.15:40000 93.184.215.14:443 1796000000000\r\nOK");
        assert_eq!(sim_core::network::NatFlows::parse(&reply)[0].opened_ms, 1_796_000_000_000);
    }

    /// simee's `network dns`: the NAT's DNS lookups, a line each, then OK; none is OK.
    #[test]
    fn network_dns_lists_the_nats_lookups() {
        let info = console(FormFactor::Phone);
        assert_eq!(run(&info, "network dns"), "OK");
        let guest = "10.0.2.15:40000".parse().expect("guest");
        let query = b"\x00\x07\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x01a\x04test\x00\x00\x01\x00\x01";
        let mut answer = query.to_vec();
        answer[2] = 0x81;
        answer[7] = 1;
        answer.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 30, 0, 4, 10, 1, 2, 3]);
        let flows = info.nat_flows.lock().expect("flows");
        flows.dns.record(1_000, guest, false, query);
        flows.dns.record(1_005, guest, true, &answer);
        drop(flows);
        let reply = run(&info, "network dns");
        assert_eq!(reply, "dns 7 1000 1005 A NOERROR a.test A=10.1.2.3/30\r\nOK");
        assert_eq!(sim_core::dns::Lookup::parse_report(&reply).len(), 1);
    }

    /// simee's `network fail` (#4769): set, reported with its hits, and ended.
    #[test]
    fn network_fail_sets_what_the_nat_fails() {
        let info = console(FormFactor::Phone);
        assert_eq!(run(&info, "network fail"), "OK");
        assert_eq!(run(&info, "network fail refused a.test 2 60"), "OK");
        assert_eq!(run(&info, "network fail"), "refused a.test 2 60 0 active\r\nOK");
        assert!(run(&info, "network fail reset * 0 0").starts_with("KO: invalid <fail> argument: `reset`"));
        assert!(run(&info, "network fail").starts_with("refused"), "a refused argument changes nothing");
        assert_eq!(run(&info, "network fail none"), "OK");
        assert_eq!(run(&info, "network fail"), "OK");
    }

    /// simee's `network loss <percent>|<up>:<down>|none`: shown in `network status` while set,
    /// its errors say what is wrong and what it takes, and a refused argument changes nothing.
    #[test]
    fn network_loss_sets_each_direction_and_shows_in_status() {
        let info = console(FormFactor::Phone);
        assert_eq!(run(&info, "network loss 10:25"), "OK");
        let status = run(&info, "network status");
        assert!(status.ends_with("  maximum latency:  0 ms\r\n  download loss:    25 %\r\n  upload loss:      10 %\r\nOK"), "{status}");
        let c = *info.network.lock().expect("network");
        assert_eq!((c.upload_loss_pct, c.download_loss_pct), (10.0, 25.0));
        assert_eq!(run(&info, "network loss 5"), "OK");
        assert!(run(&info, "network status").contains("download loss:    5 %\r\n  upload loss:      5 %"));
        assert_eq!(
            run(&info, "network loss"),
            "KO: missing <loss> argument: network loss <percent> or <up>:<down>, each 0 to 100 (none: no loss)"
        );
        assert_eq!(
            run(&info, "network loss 120"),
            "KO: invalid <loss> argument: `120` is out of range, each loss is 0 to 100 percent; use <percent> or <up>:<down>"
        );
        assert_eq!(run(&info, "network loss half"), "KO: invalid <loss> argument: `half` isn't a percentage; use <percent> or <up>:<down>");
        assert!(run(&info, "network status").contains("upload loss:      5 %"), "a rejected argument changes nothing");
        // Speed and delay leave it alone; `none` clears it, and the report is stock's again.
        assert_eq!(run(&info, "network speed full"), "OK");
        assert_eq!(run(&info, "network delay none"), "OK");
        assert!(info.network.lock().expect("network").is_shaped());
        assert_eq!(run(&info, "network loss none"), "OK");
        assert!(!run(&info, "network status").contains("loss"));
        assert!(!info.network.lock().expect("network").is_shaped());
        assert!(run(&info, "network").contains("\r\n    loss             change network packet loss (simee)\r\n"));
    }

    /// Stock's replies when it can't snapshot: every `save`/`load` is a KO a tool can fall
    /// back on, nothing is listed, and deleting succeeds with nothing to delete.
    #[test]
    fn avd_snapshot_answers_as_stock_does_without_snapshot_support() {
        let info = console(FormFactor::Phone);
        assert_eq!(
            run(&info, "avd snapshot save am_capture"),
            "KO: Unable to save snapshot: This feature is not currently supported with your selected graphics settings. (gfxstream)"
        );
        assert_eq!(
            run(&info, "avd snapshot load am_capture"),
            "KO: Unable to load snapshot: Snapshots are not supported with the current graphics settings. (gfxstream)"
        );
        // Every name the MCP server asks about before a delete is one this console deletes by.
        for name in sim_core::console::SNAPSHOT_DELETE {
            assert_eq!(run(&info, &format!("avd snapshot {name} am_capture")), "OK", "{name}");
        }
        assert_eq!(run(&info, "avd snapshot del am_capture"), "OK");
        assert_eq!(run(&info, "avd snapshot delete am_capture"), "OK");
        assert_eq!(run(&info, "avd snapshot list"), "There is no snapshot available.\nOK");
        assert_eq!(run(&info, "avd snapshot save"), "KO: Argument missing, try 'avd snapshot save <name>'");
        assert_eq!(run(&info, "avd snapshot load"), "KO: Argument missing, try 'avd snapshot load <name>'");
        assert_eq!(run(&info, "avd snapshot del"), "KO: Argument missing, try 'avd snapshot list <name>'");
        let missing = run(&info, "avd snapshot");
        assert!(missing.starts_with("allows you to save and restore the virtual device state in snapshots\r\n"), "{missing}");
        assert!(missing.ends_with("KO: missing sub-command"), "{missing}");
        assert!(run(&info, "avd snapshot remap 0").ends_with("KO:  bad sub-command"));
        assert_eq!(run(&info, "avd pause"), "KO: unsupported 'avd' subcommand in simee", "other avd subcommands are unchanged");
    }

    #[test]
    fn rotate_turns_gravity_clockwise_and_back_after_four() {
        let info = console(FormFactor::Phone);
        assert_eq!(run(&info, "rotate"), "OK");
        assert_eq!(run(&info, "sensor get acceleration"), "acceleration = -9.80665:0:0\r\nOK");
        for _ in 0..3 {
            assert_eq!(run(&info, "rotate"), "OK");
        }
        assert_eq!(run(&info, "sensor get acceleration"), "acceleration = 0:9.80665:0\r\nOK");
    }

    /// The accelerometer alone never turns frames or touches: the guest decides whether its
    /// display follows it (auto-rotate off, a portrait-locked app and a phone's 180° leave it as
    /// it is), and the display turns only when the guest reports a rotation (the logcat watch in
    /// `crate::instance`). A device lying flat, with noise, stays as it is.
    #[test]
    fn rotate_and_gravity_alone_dont_turn_the_display() {
        use sim_core::rotation::Rotation;
        for form_factor in FormFactor::ALL {
            let mut info = console(form_factor);
            let store = Arc::new(emu_vmm::display::FrameStore::default());
            info.display = Some(store.clone());
            for _ in 0..4 {
                assert_eq!(run(&info, "rotate"), "OK");
                assert_eq!(store.rotation(), Rotation::Deg0, "{form_factor:?}");
            }
            if info.sensors.get("acceleration").is_some() {
                for gravity in ["0.3:0.1:9.8", "-0.4:0.2:-9.8", "-9.81:0:0"] {
                    assert_eq!(run(&info, &format!("sensor set acceleration {gravity}")), "OK");
                    assert_eq!(store.rotation(), Rotation::Deg0, "{form_factor:?} {gravity}");
                }
            }
        }
    }

    /// The guest kept its display upright (auto-rotate off) while `rotate` turned the
    /// accelerometer: a touch and a pen at uiautomator's bounds press that panel pixel, unturned.
    #[test]
    fn touches_follow_the_guests_rotation_not_the_accelerometer() {
        use emu_vmm::display::DisplaySink;
        use emu_vmm::virtio::input::{ABS_MT_POSITION_X, ABS_MT_POSITION_Y, EV_ABS};
        let mut info = console(FormFactor::Phone);
        let store = Arc::new(emu_vmm::display::FrameStore::default());
        info.display = Some(store.clone());
        let devices = attach_inputs(&info, false);
        store.present(720, 1280, 720 * 4, sim_core::pixels::PixelFormat::RGBA_VIRTIO, &vec![0u8; 720 * 1280 * 4]);
        assert_eq!(run(&info, "rotate"), "OK");
        assert_eq!(run(&info, "touch 540 1200 down"), "OK");
        assert_eq!(run(&info, "pen 540 1200 down"), "OK");
        let at = |batch: &[InputEvent]| {
            let v = |code| batch.iter().find(|e| e.typ == EV_ABS && e.code == code).map(|e| e.value);
            (v(ABS_MT_POSITION_X), v(ABS_MT_POSITION_Y))
        };
        let batches = devices.touch.expect("touch").take_queued();
        assert_eq!(batches.len(), 2);
        // (540, 1200) of the 720x1280 panel on the touch screen's 0..32768 axes.
        for b in &batches {
            assert_eq!(at(b), (Some(540 * 32768 / 720), Some(1200 * 32768 / 1280)), "{b:?}");
        }
    }

    /// The guest rotated its display a quarter (its layout 1280x720): screenshots, touches and
    /// pens are in that layout's pixels.
    #[test]
    fn a_turned_devices_screenshots_touches_and_pens_are_upright() {
        use emu_vmm::display::DisplaySink;
        use emu_vmm::virtio::input::{ABS_MT_POSITION_X, ABS_MT_POSITION_Y, EV_ABS};
        let mut info = console(FormFactor::Tablet);
        let store = Arc::new(emu_vmm::display::FrameStore::default());
        info.display = Some(store.clone());
        let devices = attach_inputs(&info, false);
        // The 720x1280 panel, its top-left pixel red.
        let mut px = vec![0u8; 720 * 1280 * 4];
        px[..4].copy_from_slice(&[255, 0, 0, 255]);
        store.present(720, 1280, 720 * 4, sim_core::pixels::PixelFormat::RGBA_VIRTIO, &px);
        assert_eq!(run(&info, "rotation"), "rotation: 0\r\nOK");
        store.set_rotation(sim_core::rotation::Rotation::Deg90);
        assert_eq!(run(&info, "rotation"), "rotation: 90\r\nOK");
        // An image whose rotation emu doesn't read says so rather than a turn it never saw.
        let unread = ConsoleInfo { rotation_unknown: true, ..console(FormFactor::Tablet) };
        assert_eq!(run(&unread, "rotation"), "rotation: unknown\r\nOK");
        let path = std::env::temp_dir().join(format!("emu-console-turned-{}.png", std::process::id()));
        let reply = run(&info, &format!("screenshot {}", path.display()));
        let png = std::fs::read(&path).expect("written");
        let _ = std::fs::remove_file(&path);
        assert_eq!(reply, format!("{} (1280x720, frame 2)\r\nOK", path.display()));
        assert_eq!(sim_core::frame::png_size(&png), Some((1280, 720)));
        let corner = store.latest_upright(|c| c.rgba[1279 * 4..1280 * 4].to_vec());
        assert_eq!(corner.as_deref(), Some(&[255, 0, 0, 255][..]), "the panel's corner at the screen's top right");
        // A touch and a pen at the screen's top right press the panel's top left.
        let axes = |batch: &[InputEvent]| {
            let at = |code| batch.iter().find(|e| e.typ == EV_ABS && e.code == code).map(|e| e.value);
            (at(ABS_MT_POSITION_X), at(ABS_MT_POSITION_Y))
        };
        assert_eq!(run(&info, "touch 1279 0 down"), "OK");
        assert_eq!(run(&info, "pen 1279 0 down"), "OK");
        assert_eq!(run(&info, "pen 1279 720 down"), "KO: (1279, 720) is off the 1280x720 screen");
        let batches = devices.touch.expect("touch").take_queued();
        assert_eq!(batches.len(), 2);
        for b in &batches {
            assert_eq!(axes(b), (Some(0), Some(0)), "{b:?}");
        }
    }

    #[test]
    fn foldables_advertise_and_take_the_hinge_angle() {
        let fold = console(FormFactor::Foldable);
        assert!(run(&fold, "sensor status").contains("hinge-angle0: enabled."));
        assert_eq!(run(&fold, "sensor set hinge-angle0 90"), "OK");
        assert_eq!(run(&fold, "sensor get hinge-angle0"), "hinge-angle0 = 90\r\nOK");
        assert_eq!(run(&fold, "sensor set hinge-angle0 90:1"), "KO: bad sensor 'hinge-angle0' or value count");
        assert!(!run(&console(FormFactor::Phone), "sensor status").contains("hinge"), "phones have no hinge");
        assert_eq!(run(&fold, "sensor set hinge-angle0 270"), "KO: hinge angle 270 is outside 0-180");
    }

    #[test]
    fn foldables_fold_unfold_and_change_posture_as_stock_does() {
        let fold = console(FormFactor::Foldable);
        assert_eq!(run(&fold, "fold"), "OK");
        assert_eq!(run(&fold, "sensor get hinge-angle0"), "hinge-angle0 = 0\r\nOK");
        assert!(run(&fold, "fold status").contains("folded: true\r\nvisible: 949x1840+629+0"));
        assert_eq!(run(&fold, "posture 2"), "OK");
        assert_eq!(run(&fold, "sensor get hinge-angle0"), "hinge-angle0 = 90\r\nOK");
        assert_eq!(run(&fold, "sensor set hinge-angle0 10"), "OK");
        assert!(run(&fold, "fold status").contains("posture: closed (1)\r\nfolded: true"), "the sensor folds it too");
        assert_eq!(run(&fold, "unfold"), "OK");
        assert!(run(&fold, "fold status").contains("folded: false"));
        let phone = console(FormFactor::Phone);
        for cmd in ["fold", "unfold", "posture 1", "fold status"] {
            assert_eq!(run(&phone, cmd), "KO: Device is not foldable", "{cmd}");
        }
        assert!(run(&phone, "help").contains("posture"));
    }

    #[test]
    fn watches_get_the_heart_rate_and_rotary_wheel_events() {
        let info = console(FormFactor::Watch);
        assert!(run(&info, "sensor status").contains("heart-rate: enabled."));
        let devices = attach_inputs(&info, false);
        assert_eq!(run(&info, "event send EV_REL:REL_WHEEL:-1"), "OK");
        assert_eq!(devices.rotary.take_queued(), vec![vec![InputEvent::new(EV_REL, REL_WHEEL, -1), InputEvent::syn()]]);
        assert_eq!(run(&info, "event send EV_KEY:KEY_POWER:1 EV_KEY:KEY_POWER:0"), "OK");
        let power = sim_core::goldfish::keycode("KEY_POWER").expect("power");
        assert_eq!(
            devices.keyboard.take_queued(),
            vec![vec![InputEvent::new(EV_KEY, power, 1), InputEvent::syn()], vec![InputEvent::new(EV_KEY, power, 0), InputEvent::syn()]]
        );
        assert!(devices.touch.expect("touch").take_queued().is_empty());
        assert_eq!(run(&info, "event send EV_KEY:KEY_NOPE:1"), "KO: unknown key 'KEY_NOPE'");
        assert_eq!(run(&info, "event send EV_SYN"), "KO: bad event 'EV_SYN'");
    }

    #[test]
    fn event_text_types_capitals_with_shift() {
        let info = console(FormFactor::Tv);
        let devices = attach_inputs(&info, false);
        assert_eq!(run(&info, "event text Hi"), "OK");
        let keys: Vec<(u16, i32)> =
            devices.keyboard.take_queued().concat().into_iter().filter(|e| e.typ == EV_KEY).map(|e| (e.code, e.value)).collect();
        // Shift down, H, shift up, I (Linux keycodes 42, 35, 23).
        assert_eq!(keys, [(42, 1), (35, 1), (35, 0), (42, 0), (23, 1), (23, 0)]);
    }

    #[test]
    fn with_a_stylus_device_the_pen_is_its_own_and_takes_the_eraser_and_button() {
        use emu_vmm::virtio::input::{BTN_STYLUS, BTN_TOOL_RUBBER, EV_KEY, STYLUS_NAME};
        let info = console(FormFactor::Tablet);
        let devices = attach_inputs(&info, false);
        let (pen, ph) = Input::new(Kind::Stylus { width: 720, height: 1280 }, STYLUS_NAME);
        info.inputs.lock().expect("inputs").as_mut().expect("inputs").stylus = Some(ph);
        for line in ["pen 100 200 down button", "pen 100 200 hover eraser", "pen 100 200 leave"] {
            assert_eq!(run(&info, line), "OK", "{line}");
        }
        let keys: Vec<(u16, i32)> = pen.take_queued().concat().into_iter().filter(|e| e.typ == EV_KEY).map(|e| (e.code, e.value)).collect();
        assert!(keys.contains(&(BTN_STYLUS, 1)) && keys.contains(&(BTN_TOOL_RUBBER, 1)), "{keys:?}");
        assert!(devices.touch.expect("touch").take_queued().is_empty(), "nothing on the finger screen");
    }

    #[test]
    fn pens_hover_touch_and_leave_on_the_screen() {
        use emu_vmm::virtio::input::{
            ABS_MT_POSITION_X, ABS_MT_PRESSURE, ABS_MT_SLOT, ABS_MT_TOOL_TYPE, BTN_TOUCH, EV_ABS, EV_KEY, PEN_SLOT,
        };
        let info = console(FormFactor::Tablet);
        let devices = attach_inputs(&info, false);
        for line in ["pen 100 200", "pen 100 200 down pressure 200", "pen 120 200 move", "pen 120 200 up", "pen 120 200 leave"] {
            assert_eq!(run(&info, line), "OK", "{line}");
        }
        let batches = devices.touch.expect("touch").take_queued();
        assert_eq!(batches.len(), 5);
        assert!(batches.iter().all(|b| b[0] == InputEvent::new(EV_ABS, ABS_MT_SLOT, PEN_SLOT)), "the pen's own slot");
        assert!(batches[0].contains(&InputEvent::new(EV_ABS, ABS_MT_TOOL_TYPE, 1)));
        // Pixels and the console's pressure (of 255) on stock's axes (0..=32767, 0..=1024).
        assert!(batches[0].contains(&InputEvent::new(EV_ABS, ABS_MT_POSITION_X, 4552)), "100 of 720: {:?}", batches[0]);
        assert!(batches[1].contains(&InputEvent::new(EV_ABS, ABS_MT_PRESSURE, 803)));
        assert!(batches[3].contains(&InputEvent::new(EV_ABS, ABS_MT_PRESSURE, 0)), "up lifts to hovering");
        assert!(batches.iter().flatten().all(|e| e.typ != EV_KEY || e.code != BTN_TOUCH), "contact is pressure alone");
        // The eraser and the barrel button need the stylus device: refused, not dropped.
        for line in ["pen 1 2 down button", "pen 1 2 hover eraser"] {
            assert_eq!(run(&info, line), NO_STYLUS, "{line}");
        }
        assert!(NO_STYLUS.contains("hw.stylus=yes"));
        assert_eq!(run(&info, "pen 720 10"), "KO: (720, 10) is off the 720x1280 screen");
        assert_eq!(run(&info, "pen 1 2 press"), format!("KO: unknown word 'press' ({})", sim_core::stylus::USAGE));
    }

    #[test]
    fn glasses_touchpads_take_touches_in_their_own_units() {
        let info = console(FormFactor::Vision);
        let _devices = attach_inputs(&info, true);
        assert_eq!(run(&info, "touchpad 10 10"), "KO: this device has no touchpad (hw.touchpad0)");
        let (pad, handle) = Input::new(Kind::Touch { width: 1542, height: 297, screen: false }, emu_vmm::virtio::input::TOUCHPAD_NAME);
        info.inputs.lock().expect("inputs").as_mut().expect("inputs").touchpad = Some(handle);
        for line in ["touchpad 100 150 down", "touchpad 900 150 move", "touchpad 900 150 up"] {
            assert_eq!(run(&info, line), "OK");
        }
        let batches = pad.take_queued();
        let x = |b: &Vec<InputEvent>| b.iter().find(|e| e.code == emu_vmm::virtio::input::ABS_MT_POSITION_X).map(|e| e.value);
        assert_eq!(batches.iter().map(x).collect::<Vec<_>>(), [Some(100), Some(900), None], "a swipe forward");
        assert_eq!(run(&info, "touchpad 1 2 hold"), "KO: bad phase 'hold' (down, move, up, tap)");
    }

    #[test]
    fn no_touch_screens_refuse_touches_but_take_keys() {
        let info = console(FormFactor::Tv);
        let devices = attach(&info, false, false);
        assert_eq!(run(&info, "touch 10 20"), NO_TOUCH);
        assert_eq!(run(&info, "event send EV_ABS:0:5 EV_KEY:KEY_CENTER:1"), NO_TOUCH, "nothing half-sent");
        assert!(devices.keyboard.take_queued().is_empty());
        assert_eq!(run(&info, "event send EV_KEY:KEY_CENTER:1"), "OK");
        assert_eq!(devices.keyboard.take_queued().len(), 1);
    }

    #[test]
    fn touch_lands_on_the_touch_screen() {
        let info = console(FormFactor::Tablet);
        assert_eq!(run(&info, "touch 10 20"), "KO: usage: touch <x> <y> [down|up|tap]", "no inputs before boot");
        let devices = attach_inputs(&info, false);
        assert_eq!(run(&info, "touch 10 20"), "OK");
        let batches = devices.touch.expect("touch").take_queued();
        assert_eq!(batches.len(), 2, "down then up");
        use emu_vmm::virtio::input::{ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_TRACKING_ID, EV_ABS};
        // Device pixels on stock's 0..=32767 axes: 10 of 720 and 20 of 1280.
        assert!(batches[0].contains(&InputEvent::new(EV_ABS, ABS_MT_POSITION_X, 456)), "{:?}", batches[0]);
        assert!(batches[0].contains(&InputEvent::new(EV_ABS, ABS_MT_POSITION_Y, 512)), "{:?}", batches[0]);
        assert!(batches[1].contains(&InputEvent::new(EV_ABS, ABS_MT_TRACKING_ID, -1)));
    }

    /// Opens the guest end of a qemud pipe the way the guest's service does.
    fn open_pipe(service: &dyn PipeService, name: &str) -> (Box<dyn emu_vmm::pipe::PipeHandler>, Receiver<WorkerEvent>) {
        let (events, host) = channel();
        (service.open(name, PipeCtx { conn: 7, events }).expect("open"), host)
    }

    fn next_frame(host: &Receiver<WorkerEvent>) -> Vec<u8> {
        match host.recv_timeout(Duration::from_secs(5)) {
            Ok(WorkerEvent::Host { conn: 7, msg: HostMsg::Data(d) }) => d,
            _ => panic!("expected data for the pipe"),
        }
    }

    #[test]
    fn xr_requests_reach_the_guest_service() {
        assert_eq!(run(&console(FormFactor::Phone), "xr recenter"), "KO: not an Android XR device");
        let info = console(FormFactor::Vision);
        assert_eq!(run(&info, "xr status"), "xr_service: not connected\r\nlast reply: none\r\nOK");
        assert_eq!(run(&info, "xr recenter"), "KO: the guest's XR service isn't connected (still booting?)");
        let xr = info.xr.clone().expect("xr");
        let (_pipe, host) = open_pipe(&XrService { xr }, "qemud:xr_service");
        assert_eq!(run(&info, "xr recenter"), "OK");
        let frame = next_frame(&host);
        let request = sim_core::xr::XrCommand::Recenter.request().expect("request");
        assert_eq!(&frame[4..], &request[..], "qemud-framed EmulatorRequest");
        assert_eq!(&frame[..4], format!("{:04x}", request.len()).as_bytes());
        assert!(run(&info, "xr status").starts_with("xr_service: connected\r\n"));
        assert!(run(&info, "xr fly").starts_with("KO: "));
    }

    #[test]
    fn xr_pointer_drives_the_dual_mode_mouse() {
        let info = console(FormFactor::Vision);
        let _no_mouse = attach_inputs(&info, false);
        assert_eq!(run(&info, "xr pointer 10 10"), "KO: no dual-mode mouse");
        let devices = attach_inputs(&info, true);
        let started = std::time::Instant::now();
        assert_eq!(run(&info, "xr pointer 360 640 click"), "OK");
        assert!(started.elapsed() >= XR_CLICK_HOLD, "the release waits a frame or more after the press (#1137)");
        let (x, y) = (sim_core::xr::pointer_abs(360, 720), sim_core::xr::pointer_abs(640, 1280));
        let mouse = devices.mouse.expect("mouse").take_queued();
        let left = |down| InputEvent::new(EV_KEY, emu_vmm::virtio::input::BTN_LEFT, down);
        assert_eq!(mouse.len(), 2);
        assert!(mouse[0].contains(&left(1)) && mouse[1].contains(&left(0)));
        assert!(mouse[0].contains(&InputEvent::new(emu_vmm::virtio::input::EV_ABS, emu_vmm::virtio::input::ABS_X, x)));
        assert!(mouse[0].contains(&InputEvent::new(emu_vmm::virtio::input::EV_ABS, emu_vmm::virtio::input::ABS_Y, y)));
    }

    #[test]
    fn xr_pointer_click_is_not_split_by_a_concurrent_move() {
        let info = Arc::new(console(FormFactor::Vision));
        let devices = attach_inputs(&info, true);
        let click = {
            let info = info.clone();
            std::thread::spawn(move || run(&info, "xr pointer 100 100 click"))
        };
        // The move is sent once the press is in the mouse's queue: the click holds the pointer
        // lock from before the press to after the release, so the move waits for it however
        // long a loaded host takes to schedule either thread.
        let mouse_device = devices.mouse.expect("mouse");
        let mut mouse = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while mouse.is_empty() {
            assert!(std::time::Instant::now() < deadline, "the click never pressed");
            mouse.extend(mouse_device.take_queued());
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(run(&info, "xr pointer 500 500 move"), "OK");
        assert_eq!(click.join().expect("click"), "OK");
        let left = |down| InputEvent::new(EV_KEY, emu_vmm::virtio::input::BTN_LEFT, down);
        mouse.extend(mouse_device.take_queued());
        assert_eq!(mouse.len(), 3, "press, release, move");
        assert!(mouse[0].contains(&left(1)) && mouse[1].contains(&left(0)));
        assert!(!mouse[2].iter().any(|e| e.typ == EV_KEY), "the move comes last");
    }

    /// Answers the next vehicle HAL command the console sends, as the guest's VHAL does.
    fn answer_vhal(pipe: &Mutex<Box<dyn emu_vmm::pipe::PipeHandler>>, host: &Receiver<WorkerEvent>, reply: impl Fn(&Message) -> Message) {
        let frame = next_frame(host);
        let sent = Message::decode(&frame[4..]).expect("decode");
        let payload = reply(&sent).encode();
        let mut guest = format!("{:04x}", payload.len()).into_bytes();
        guest.extend_from_slice(&payload);
        assert!(pipe.lock().expect("pipe").guest_data(&guest, &mut Vec::new()));
    }

    #[test]
    fn car_sets_and_reads_vehicle_properties_through_the_guest_vhal() {
        assert_eq!(run(&console(FormFactor::Phone), "car get gear"), "KO: not an Automotive image: there is no vehicle HAL");
        let info = Arc::new(console(FormFactor::Auto));
        assert!(run(&info, "car set gear drive").starts_with("KO: "), "no VHAL connected yet");
        let car = info.car.clone().expect("car");
        let (pipe, host) = open_pipe(&CarService { car }, "qemud:car");
        let pipe = Mutex::new(pipe);

        let console = info.clone();
        let set = std::thread::spawn(move || run(&console, "car set gear drive"));
        answer_vhal(&pipe, &host, |sent| {
            assert!(sent.is(MsgType::SetPropertyCmd));
            assert_eq!((sent.values[0].prop, &sent.values[0].int32_values[..]), (GEAR_SELECTION, &[8][..]));
            Message { msg_type: MsgType::SetPropertyResp as i32, status: Some(0), ..Default::default() }
        });
        assert_eq!(set.join().expect("set"), "OK");

        let console = info.clone();
        let get = std::thread::spawn(move || run(&console, "car get gear"));
        answer_vhal(&pipe, &host, |sent| {
            assert!(sent.is(MsgType::GetPropertyCmd));
            let value = PropValue { prop: GEAR_SELECTION, area_id: Some(0), int32_values: vec![8], ..Default::default() };
            Message { msg_type: MsgType::GetPropertyResp as i32, status: Some(0), values: vec![value], ..Default::default() }
        });
        let reply = get.join().expect("get");
        let reading = emu_proto::vhal::Reading::parse(reply.lines().next().expect("line")).expect("reading");
        assert_eq!((reading.id, reading.area_id, reading.status.as_str()), (GEAR_SELECTION, 0, "available"));
        assert!(reply.ends_with("\r\nOK"), "{reply}");
        assert!(run(&info, "car names").contains("GEAR_SELECTION 0x11400400\r\n"));
        assert!(run(&info, "car set").starts_with("KO: "));
    }

    #[test]
    fn phone_services_answer_in_stock_format() {
        let info = console(FormFactor::Phone);
        assert_eq!(run(&info, "geo fix -122.08 37.42 10"), "OK");
        assert!(info.gps.fix().is_some());
        assert_eq!((run(&info, "geo clear"), info.gps.fix()), ("OK".to_owned(), None));
        assert_eq!(run(&info, "geo fix 200 0"), "KO: bad geo fix arguments (longitude -180..180, latitude -90..90)");
        assert_eq!(run(&info, "power capacity 42"), "OK");
        assert_eq!(run(&info, "power ac off"), "OK");
        let display = run(&info, "power display");
        assert!(display.contains("AC: offline\r\n") && display.contains("capacity: 42\r\n"), "{display}");
        assert_eq!(run(&info, "gsm voice roaming"), "OK");
        assert!(run(&info, "gsm status").starts_with("gsm voice state: roaming\r\n"));
        // `gsm data` shuts the cellular NAT's data gate unless home or roaming, as stock's
        // `android_net_disable`: the guest's data stops even where the HAL ignores `+CGREG`.
        let gate = info.telephony.data_gate();
        assert_eq!(run(&info, "gsm data off"), "OK");
        assert!(gate.load(std::sync::atomic::Ordering::Relaxed), "data off shuts the gate");
        assert!(run(&info, "gsm status").ends_with("gsm data state:  unregistered\r\nOK"));
        assert_eq!(run(&info, "gsm data roaming"), "OK");
        assert!(!gate.load(std::sync::atomic::Ordering::Relaxed), "roaming carries data");
        assert_eq!(run(&info, "finger touch 0"), "KO: usage: finger touch <fingerid> | finger remove");
        assert_eq!(run(&info, "clipboard set hello there"), "OK");
        assert_eq!(run(&info, "clipboard get"), "hello there\r\nOK");
        // Exact bytes: runs of spaces, newlines and non-ASCII survive; an empty clipboard too.
        let exact = " a  b\n\u{e9}\u{1f600} ";
        assert_eq!(run(&info, &format!("clipboard set-hex {}", sim_core::paste::hex_encode(exact.as_bytes()))), "OK");
        let reply = run(&info, "clipboard get-hex");
        assert_eq!(sim_core::paste::hex_decode(reply.strip_suffix("\r\nOK").expect("OK")), Some(exact.as_bytes().to_vec()));
        assert_eq!(run(&info, "clipboard status"), "no-guest\r\nOK", "the test console has no guest agent");
        assert_eq!(run(&info, "clipboard set-hex"), "OK", "no argument clears");
        assert_eq!(run(&info, "clipboard get-hex"), "\r\nOK");
        assert_eq!(run(&info, "clipboard set-hex zz"), "KO: usage: clipboard set-hex <hex of UTF-8 text>");
        assert_eq!(run(&info, "clipboard set-hex ff"), "KO: usage: clipboard set-hex <hex of UTF-8 text>", "not UTF-8");
        // `clipboard_set` (#162): its command is one this console takes, and its cap is the pipe's.
        assert_eq!(run(&info, &sim_core::clipboard::android_set(exact)), "OK");
        assert_eq!(
            sim_core::clipboard::android_decode(&[run(&info, sim_core::clipboard::ANDROID_GET).replace("\r\nOK", "")]),
            Ok(exact.into())
        );
        assert_eq!(sim_core::clipboard::MAX_BYTES, emu_vmm::pipe::clipboard::MAX);
        assert_eq!(run(&info, "screenshot"), "KO: no display (no renderer installed?)");
    }

    /// sim-android's typed controls (#160) against this console: every command it formats is one
    /// this console takes, and every reply it reads back parses.
    #[test]
    fn the_api_s_hardware_controls_run_here_and_read_back() {
        use sim_android::controls::*;
        let info = console(FormFactor::Phone);
        // Each command's reply lines, without the `OK`; a `KO` fails the test.
        let all = |commands: &[String]| -> Vec<String> {
            let mut out = Vec::new();
            for c in commands {
                let reply = run(&info, c);
                assert!(!reply.starts_with("KO"), "{c}: {reply}");
                out.extend(reply.split("\r\n").filter(|l| *l != "OK").map(str::to_owned));
            }
            out
        };
        let change =
            BatteryChange { level: Some(17), health: Some(BatteryHealth::Overheat), present: Some(true), ..BatteryChange::charging(true) };
        let mut commands = change.commands().expect("battery");
        commands.push("power display".into());
        let b = Battery::parse(&all(&commands)).expect("power display parses");
        assert_eq!((b.level, b.ac, b.status, b.health, b.present), (17, true, BatteryStatus::Charging, BatteryHealth::Overheat, true));
        for status in BatteryStatus::ALL {
            let b = Battery::parse(&all(&[format!("power status {}", status.name()), "power display".into()])).expect("parses");
            assert_eq!(b.status, status);
        }
        for health in BatteryHealth::ALL {
            let b = Battery::parse(&all(&[format!("power health {}", health.name()), "power display".into()])).expect("parses");
            assert_eq!(b.health, health);
        }

        let change = CellularChange { rssi: Some(7), voice: Some(Registration::Roaming), data: Some(Registration::Searching) };
        let mut commands = change.commands().expect("cellular");
        commands.push("gsm status".into());
        let c = Cellular::parse(&all(&commands)).expect("gsm status parses");
        assert_eq!((c.voice, c.data), (Some(Registration::Roaming), Some(Registration::Searching)));
        assert_eq!(info.telephony.signal().0, 7);
        for r in Registration::ALL {
            let c = Cellular::parse(&all(&[format!("gsm data {}", r.name()), "gsm status".into()])).expect("parses");
            assert_eq!(c.data, Some(r));
        }

        // The guest's radio HAL turns the radio on at boot; a call to a radio that's off is refused.
        info.telephony.guest_input(b"AT+CFUN=1\r");
        let calls = all(&[CallAction::Incoming.command("+15551234567").expect("call"), "gsm list".into()]);
        assert_eq!(
            Call::parse_list(&calls).expect("gsm list parses"),
            [Call { direction: "inbound".into(), number: "+15551234567".into(), state: "incoming".into() }]
        );
        let calls = all(&[CallAction::Cancel.command("+15551234567").expect("cancel"), "gsm list".into()]);
        assert_eq!(Call::parse_list(&calls).expect("parses"), []);

        all(&[sms_command("MyBank", "Your code is 1234").expect("sms")]);
        all(&[sms_command("+15551234567", "hi").expect("sms")]);

        let set = sensor_set_command("acceleration", &[1.5, 9.0, -2.0]).expect("set");
        let read = all(&[set, "sensor get acceleration".into()]);
        assert_eq!(parse_sensor("acceleration", &read).expect("sensor get parses"), [1.5, 9.0, -2.0]);
        for name in emu_vmm::pipe::sensors::NAMES.iter().filter(|n| !n.starts_with("hinge")) {
            let width = sensor_values(name).expect(name);
            all(&[sensor_set_command(name, &vec![2.0; width]).expect(name)]);
            assert_eq!(parse_sensor(name, &all(&[format!("sensor get {name}")])).expect(name), vec![2.0; width], "{name}");
        }
        assert!(parse_sensor_status(&all(&["sensor status".into()])).contains(&"acceleration".to_owned()));
    }

    #[test]
    fn screenshots_come_from_the_latest_frame() {
        use emu_vmm::display::DisplaySink;
        let mut info = console(FormFactor::Phone);
        let store = Arc::new(emu_vmm::display::FrameStore::default());
        info.display = Some(store.clone());
        assert_eq!(run(&info, "screenshot"), "KO: no frame presented yet");
        // A 2x1 BGRA scanout (virtio-gpu format 1).
        store.present(2, 1, 8, 1, &[0, 0, 255, 255, 255, 0, 0, 255]);
        let path = std::env::temp_dir().join(format!("emu-console-shot-{}.png", std::process::id()));
        let reply = run(&info, &format!("screenshot {}", path.display()));
        let png = std::fs::read(&path).expect("written");
        let _ = std::fs::remove_file(&path);
        assert_eq!(reply, format!("{} (2x1, frame 1)\r\nOK", path.display()));
        assert_eq!(sim_core::frame::png_size(&png), Some((2, 1)));
        // Resized and encoded as asked (#5152), as the caller would have done it.
        let shape = Shape::new(Some(0.5), None, Some("jpeg"), None).expect("shape");
        let reply = run(&info, &format!("screenshot {} {}", path.display(), shape.to_words().expect("words")));
        let jpeg = std::fs::read(&path).expect("written");
        let _ = std::fs::remove_file(&path);
        assert_eq!(reply, format!("{} (2x1, frame 1, image 1x1)\r\nOK", path.display()));
        let frame = store.latest_upright(|c| sim_core::frame::Frame { width: c.width, height: c.height, rgba: c.rgba.clone() });
        assert_eq!(shape.render(&frame.expect("frame")), Ok((1, 1, jpeg)));
        // A hash is written in place of a picture, the same one for the same frame.
        let hash = || {
            let reply = run(&info, &format!("screenshot {} hash full 80", path.display()));
            assert!(reply.ends_with(", image 2x1)\r\nOK"), "{reply}");
            let text = std::fs::read_to_string(&path).expect("written");
            let _ = std::fs::remove_file(&path);
            text
        };
        let first = hash();
        assert_eq!((first.len(), hash()), (16, first.clone()));
        for bad in ["jpeg", "gif full 80", "raw full 80", "jpeg scale=2 80", "jpeg full 80 more"] {
            assert!(run(&info, &format!("screenshot {} {bad}", path.display())).starts_with("KO: "), "{bad}");
            assert!(!path.exists(), "{bad}: nothing written");
        }
        assert_eq!(run(&info, "frames"), "1\r\nOK");
        // The frame monitor's rollup, as `sim-android` parses it.
        let stats = run(&info, "frames stats 2");
        let line = stats.strip_suffix("\r\nOK").expect("one line and OK");
        let r = sim_trace::frames::Rollup::parse_line(line).expect("parses");
        assert_eq!((r.total, r.frames), (1, 1));
        assert!(run(&info, "frames stats").ends_with("\r\nOK"));
        for bad in ["frames stats 0", "frames stats x", "frames stats 1 2", "frames nope"] {
            assert!(run(&info, bad).starts_with("KO: usage"), "{bad}");
        }
        // A posted frame is read back through the renderer, once for the stream and the shot.
        let posted = Arc::new(emu_vmm::display::FrameStore::default());
        info.display = Some(posted.clone());
        posted.posted(1, 1);
        assert_eq!(run(&info, &format!("screenshot {}", path.display())), "KO: the scanout frame couldn't be read");
        posted.set_readback(Box::new(|_, _, buf| {
            buf.fill(7);
            true
        }));
        let reply = run(&info, &format!("screenshot {}", path.display()));
        let png = std::fs::read(&path).expect("written");
        let _ = std::fs::remove_file(&path);
        assert_eq!(reply, format!("{} (1x1, frame 1)\r\nOK", path.display()));
        assert_eq!(sim_core::frame::png_size(&png), Some((1, 1)));
    }

    /// A fresh `avd/running` directory under the temp dir, named for `what`.
    fn running_dir(what: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("emu-advert-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("avd/running")
    }

    /// Something empties the discovery directory while emu runs (#832): the advertisement comes
    /// back, with the same contents, and an advertisement still in place is left alone.
    #[test]
    fn a_removed_advertisement_is_restored() {
        let dir = running_dir("restore");
        let path = dir.join("pid_42.ini");
        let body = "port.serial=5700\navd.name=x\n";
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(&path, body).expect("ad");
        assert!(!restore(&path, body), "in place: not rewritten");
        std::fs::remove_file(&path).expect("rm ad");
        assert!(restore(&path, body), "file removed: rewritten");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), body);
        let root = dir.parent().and_then(std::path::Path::parent).expect("root").to_path_buf();
        std::fs::remove_dir_all(&root).expect("rm whole tree");
        assert!(restore(&path, body), "whole tree removed: rewritten");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), body);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A running emu keeps its advertisement: removed, it is back within a few refresh periods;
    /// dropped (emu stopping), it is gone and stays gone. Readers see it as a live simee instance.
    #[test]
    fn the_advertisement_holding_the_grpc_token_is_the_owners_alone() {
        let dir = running_dir("private");
        let lines = "grpc.port=8554\ngrpc.token=0123abcd\n";
        let ad =
            Advertisement::write_in(&dir, "Tok_AVD", std::path::Path::new("/avds/Tok_AVD.avd"), 5710, lines, Duration::from_secs(3600))
                .expect("ad");
        let path = dir.join(format!("pid_{}.ini", std::process::id()));
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.ends_with(lines), "{text}");
        // Clients read the display socket's input version here before sending `touches` (#1176).
        let version = emu_avd::parse_ini(&text).get(sim_core::stream::ADVERTISED_INPUT_KEY).cloned();
        assert_eq!(sim_core::stream::advertised_input_version(version.as_deref()), sim_core::stream::INPUT_VERSION);
        #[cfg(unix)]
        {
            use sim_core::hostfs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{mode:o}");
        }
        drop(ad);
        let _ = std::fs::remove_dir_all(dir.parent().and_then(std::path::Path::parent).expect("root"));
    }

    /// Where the directory can be watched (macOS, Linux), the period never runs: an hour-long
    /// one still restores the advertisement at once (#2722, no wakeups on an idle device).
    #[test]
    fn the_advertisement_shows_ports_and_id() {
        let dir = std::env::temp_dir().join(format!("emu-advert-ports-{}", std::process::id())).join("running");
        let who = Ports { console: 5600, adb: 5700, id: Some("farm-7") };
        let ad =
            Advertisement::write_with(&dir, "Ports_AVD", std::path::Path::new("/avds/Ports_AVD.avd"), who, "", Duration::from_secs(3600))
                .expect("ad");
        let text = std::fs::read_to_string(dir.join(format!("pid_{}.ini", std::process::id()))).expect("ini");
        for line in ["port.serial=5600", "port.adb=5700", "avd.name=Ports_AVD", "avd.id=farm-7"] {
            assert!(text.lines().any(|l| l == line), "{line} in {text}");
        }
        drop(ad);
        let _ = std::fs::remove_dir_all(dir.parent().expect("root"));
    }

    #[test]
    fn the_advertisement_is_kept_while_emu_runs() {
        let dir = running_dir("keep");
        let every = if cfg!(unix) { Duration::from_secs(3600) } else { Duration::from_millis(20) };
        let ad = Advertisement::write_in(&dir, "Kept_AVD", std::path::Path::new("/avds/Kept_AVD.avd"), 5702, "", every).expect("ad");
        let path = dir.join(format!("pid_{}.ini", std::process::id()));
        let found = emu_avd::running_instances_in(&dir);
        assert!(found.iter().any(|r| r.avd_name == "Kept_AVD" && r.console_port == 5702 && r.simee), "{found:?}");
        let root = dir.parent().and_then(std::path::Path::parent).expect("root").to_path_buf();
        // The tree goes in one step: a rename, not `remove_dir_all`, whose walk races the refresh
        // thread writing the advertisement back every 20 ms (a rewrite landing between its unlink
        // and rmdir failed it with "Directory not empty", #2328). The renamed tree is removed once
        // the thread has stopped, when nothing can write into it.
        let gone = root.with_file_name(format!("{}.gone", root.file_name().expect("name").to_string_lossy()));
        let _ = std::fs::remove_dir_all(&gone);
        std::fs::rename(&root, &gone).expect("remove the tree");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !path.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let found = emu_avd::running_instances_in(&dir);
        assert!(found.iter().any(|r| r.avd_name == "Kept_AVD" && r.console_port == 5702), "restored: {found:?}");
        // Removed again from the directory now in place: the watch follows the path.
        std::fs::remove_file(&path).expect("rm ad");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !path.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(path.exists(), "restored again");
        drop(ad);
        std::fs::remove_dir_all(&gone).expect("clean the removed tree");
        assert!(!path.exists(), "dropped: removed");
        std::thread::sleep(Duration::from_millis(100));
        assert!(!path.exists(), "dropped: not restored");
        assert_eq!(std::fs::read_dir(&dir).expect("dir").count(), 0, "no temporary file left");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A stock emulator's start or exit with `-grpc` removes the advertisement (#984): at the
    /// production period it is back within a few hundred milliseconds, not seconds.
    #[test]
    fn the_production_period_restores_the_advertisement_quickly() {
        assert!(ADVERTISEMENT_REFRESH <= Duration::from_millis(250), "{ADVERTISEMENT_REFRESH:?}");
        let dir = running_dir("period");
        let ad = Advertisement::write_in(&dir, "Period_AVD", std::path::Path::new("/avds/Period_AVD.avd"), 5706, "", ADVERTISEMENT_REFRESH)
            .expect("ad");
        let path = dir.join(format!("pid_{}.ini", std::process::id()));
        // Past the thread's first wait, as a stock start would be.
        std::thread::sleep(ADVERTISEMENT_REFRESH / 2);
        std::fs::remove_file(&path).expect("rm ad");
        let removed = std::time::Instant::now();
        // How long this thread was held up while it waited: a stalled runner (#5956) holds the keeper up as well, and
        // only that time is allowed on top. A keeper or a file that is slow by itself still fails.
        let mut stalled = Duration::ZERO;
        while !path.exists() && removed.elapsed() < Duration::from_secs(30) {
            let pause = std::time::Instant::now();
            std::thread::sleep(Duration::from_millis(5));
            let over = pause.elapsed();
            if over > Duration::from_millis(100) {
                stalled += over;
            }
        }
        let gap = removed.elapsed();
        assert!(path.exists(), "not restored after {gap:?}, {stalled:?} of it stalled");
        assert!(gap < Duration::from_secs(1) + stalled, "restored after {gap:?}, {stalled:?} of it stalled");
        drop(ad);
        let _ = std::fs::remove_dir_all(dir.parent().and_then(std::path::Path::parent).expect("root"));
    }

    /// The refresh period of the two tests below, and the longest a stop may take: the time is only there to tell a
    /// stop from a period waited out, so no machine is too slow for it (100 ms was too short for a hosted one, #5831).
    const HOUR: Duration = Duration::from_secs(3600);
    const STOPPED_AT_ONCE: Duration = Duration::from_secs(36);

    /// Stopping emu never waits out a refresh period (#930's `boot (tcg)` stop): dropped while its
    /// thread is mid-wait on an hour-long period, the advertisement stops the thread, joins it and
    /// removes the file at once.
    #[test]
    fn dropping_the_advertisement_mid_wait_returns_at_once() {
        let dir = running_dir("drop");
        let ad = Advertisement::write_in(&dir, "Drop_AVD", std::path::Path::new("/avds/Drop_AVD.avd"), 5704, "", HOUR).expect("ad");
        let path = dir.join(format!("pid_{}.ini", std::process::id()));
        assert!(ad.keeper.is_some(), "the refresh thread runs");
        // Long enough for the thread to be parked in its wait.
        std::thread::sleep(Duration::from_millis(20));
        let started = std::time::Instant::now();
        drop(ad);
        let took = started.elapsed();
        assert!(took < STOPPED_AT_ONCE, "drop took {took:?}");
        assert!(!path.exists(), "dropped: removed");
        let _ = std::fs::remove_dir_all(dir.parent().and_then(std::path::Path::parent).expect("root"));
    }

    /// The same for a refresh thread that polls, as on a host whose directory can't be watched: the test above only
    /// reaches the watch where there is one.
    #[test]
    fn a_polling_refresh_thread_stops_mid_wait() {
        let dir = running_dir("poll-stop");
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("pid_1.ini");
        let (stop, rx) = channel::<()>();
        let keeper = std::thread::spawn(move || keep(&path, "", None, &rx, HOUR));
        std::thread::sleep(Duration::from_millis(20));
        let started = std::time::Instant::now();
        drop(stop);
        keeper.join().expect("the refresh thread");
        let took = started.elapsed();
        assert!(took < STOPPED_AT_ONCE, "the stop took {took:?}");
        let _ = std::fs::remove_dir_all(dir.parent().and_then(std::path::Path::parent).expect("root"));
    }
}
