//! The SDK emulator's flags `emu` knows but doesn't act on: which of them is harmless, which
//! changes what a script gets, and which changes what boots (the table is in docs/android.md "SDK
//! emulator flags", and a test in `apps/emu` keeps the two in step). Flags emu implements are
//! matched in its `args::parse` and never reach here; a name in neither is refused the way stock
//! refuses it ([`unknown_option`]).

/// What stock prints on stderr for a flag it doesn't know, `arg` as given (dashes included), before
/// it exits with status 1 (SDK emulator 37.2.13: `emulator -avd <name> -bogus-flag`). Only the first
/// unknown flag is named.
pub fn unknown_option(arg: &str) -> String {
    format!("unknown option: {arg}\nplease use -help for a list of valid options")
}

/// The `unknown option: <flag>` line of an emu's output (its stderr or log), if it has one. emu
/// prints it before its `please use -help` line, so a caller that reports only the last line
/// loses the flag; this finds the line that names it.
pub fn unknown_option_line(output: &str) -> Option<&str> {
    output.lines().map(str::trim).find(|l| l.strip_prefix("unknown option:").is_some_and(|f| !f.trim().is_empty()))
}

/// The flag that turns the refusal of boot-changing flags into a warning.
pub const LENIENT_FLAG: &str = "-simee-lenient-flags";

/// What starts the line [`boot_refusal`] returns, so a caller reading emu's output finds it.
const REFUSAL_PREFIX: &str = "refusing stock flags that change what boots";

/// The error for the `Opts::ignored` entries (`-name` or `-name value`) that stock would boot
/// something else with (`Class::Boot`), or None when there are none. emu refuses them by default:
/// ignoring `-sdcard` or `-datadir` boots a different device than the script asked for.
/// [`LENIENT_FLAG`] ignores them with a warning instead.
pub fn boot_refusal(ignored: &[String]) -> Option<String> {
    let flags: Vec<&str> = ignored.iter().map(String::as_str).filter(|e| class_of_entry(e) == Class::Boot).collect();
    (!flags.is_empty()).then(|| {
        format!(
            "{REFUSAL_PREFIX}, which emu doesn't implement: {} (pass {LENIENT_FLAG} to ignore them with a warning; docs/android.md, SDK emulator flags)",
            flags.join(" ")
        )
    })
}

/// The line of an emu's output (its stderr or log) that says why it refused its command line: an
/// unknown option ([`unknown_option_line`]) or boot-changing flags ([`boot_refusal`]).
pub fn flag_error_line(output: &str) -> Option<&str> {
    unknown_option_line(output).or_else(|| output.lines().map(str::trim).find(|l| l.contains(REFUSAL_PREFIX)))
}

/// What ignoring a flag costs the script that passed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// The flag affects the host's window, metrics or caches; nothing the guest sees changes.
    Harmless,
    /// The guest or a client sees different behavior (snapshots, DNS, proxy, ...).
    Unsupported,
    /// Stock would boot other images or disks: ignoring it boots a different device, so the
    /// warning says so.
    Boot,
}

/// A flag stock accepts that emu doesn't implement: its class, and whether it takes a value.
pub struct Stock {
    pub class: Class,
    pub takes_value: bool,
}

pub const HARMLESS_VALUE: &[&str] = &[
    // Stock applies it only to a read-only boot from a snapshot (its `-help-wifi-mac-address`),
    // which emu has none of.
    "wifi-mac-address",
    "skin",
    "skindir",
    "keyset",
    "scale",
    "dpi-device",
    "metrics-to-file",
    "metrics-collection",
    "idle-grpc-timeout",
    "grpc-tls-key",
    "grpc-tls-cert",
    "grpc-tls-ca",
    "grpc-allowlist",
    "engine",
    "debug",
    "charmap",
    "studio-params",
    "audio-in",
    "audio-out",
    "cpu-delay",
    "onion",
    "onion-alpha",
    "onion-rotation",
    "trace",
    "code-profile",
    "shared-net-id",
    "nand-limits",
    "gps",
    "waterfall",
    "stdouterr-file",
    "sim-access-rules-file",
    "rootcanal-default-commands-file",
    "rootcanal-controller-properties-file",
    "icc-profile",
    "help-keyset-file",
    "accel",
    "window-size",
    "lcd-scaling-factor",
    "display-modality",
    "crash-report-mode",
    "perf-stat",
    "google-maps-key",
    "adb-path",
    "monitor-adb",
    "vulkan-validation-exclude-filter",
    "vulkan-validation-include-filter",
];

pub const HARMLESS_SWITCH: &[&str] = &[
    "qt-hide-window",
    "grpc-use-token",
    "grpc-use-jwt",
    "no-skin",
    "noskin",
    "no-jni",
    "nojni",
    "use-system-libs",
    "no-hidpi-scaling",
    "no-mouse-reposition",
    "no-location-ui",
    "no-metrics",
    "metrics-to-console",
    "restart-when-stalled",
    "ranchu",
    "no-cache",
    "nocache",
    "no-snapshot",
    "no-snapshot-load",
    "no-snapshot-save",
    "no-snapshot-update-time",
    "skip-adb-auth",
    "is-restart",
    "dynamic_skin",
    "enable-kvm",
    "raw-keys",
    "useaudio",
    "fixed-scale",
    "no-nested-warnings",
    "detect-image-hang",
    "no-accel",
    "log-detailed",
    "log-nofilter",
    "grpc-ui",
    "hands-in-space",
    "no-display-layout",
    "no-snapstorage",
    "use-keycode-forwarding",
    "vulkan-validation",
];

pub const UNSUPPORTED_VALUE: &[&str] = &[
    "packet-streamer-endpoint",
    // Its features outside `guest_flags::FEATURES`.
    "feature",
    "virtualscene-poster",
    "snapshot",
    "snapstorage",
    "radio",
    "cache-size",
    "gsm-modem",
    "wifi-client-port",
    "wifi-server-port",
    "wifi-tap",
    "wifi-tap-script-up",
    "wifi-tap-script-down",
    "wifi-user-mode-options",
    "acpi-config",
    "screen",
    "check-snapshot-loadable",
    "camera-delay-adjust",
    "netsim-args",
    "record-session",
    "save-path",
    "ui-only",
    "systemui-renderer",
    "vsync-rate",
    "gnss-file-path",
    "gnss-grpc-port",
    "multidisplay",
    "avd-arch",
    "modem-simulator-port",
    "net-socket",
    "net-tap",
    "net-tap-script-up",
    "net-tap-script-down",
    "network-user-mode-options",
    "vmnet-bridged",
    "vmnet-end-address",
    "vmnet-start-address",
    "vmnet-subnet-mask",
    "virtio-console",
    "usb-passthrough",
    "unix-pipe",
    "wifi-socket",
    "qemu-top-dir",
];

pub const UNSUPPORTED_SWITCH: &[&str] = &[
    "snapshot-list",
    "no-passive-gps",
    "webcam-list",
    "force-snapshot-load",
    "netsim",
    "no-netsim",
    "wait-for-debugger",
    "xts",
    "google",
    "fishtank",
    "hotplug-multi-display",
    "no-direct-adb",
    "camera-hq-edge",
    "legacy-fake-camera",
    "vmnet-isolated",
    "vmnet-shared",
    "qcow2-for-userdata",
    "share-vid",
];

pub const BOOT_VALUE: &[&str] = &["initdata", "sdcard", "partition-size", "cache", "datadir", "encryption-key", "init-data"];

pub const BOOT_SWITCH: &[&str] = &["fuchsia"];

/// `flag` (without its dashes) as stock's `emulator -help-all` lists it, or None for a name stock
/// doesn't have: a typo, or a newer flag than this table.
pub fn lookup(flag: &str) -> Option<Stock> {
    let of = |class, takes_value| Some(Stock { class, takes_value });
    let tables: [(&[&str], Class, bool); 6] = [
        (BOOT_VALUE, Class::Boot, true),
        (BOOT_SWITCH, Class::Boot, false),
        (UNSUPPORTED_VALUE, Class::Unsupported, true),
        (UNSUPPORTED_SWITCH, Class::Unsupported, false),
        (HARMLESS_VALUE, Class::Harmless, true),
        (HARMLESS_SWITCH, Class::Harmless, false),
    ];
    for (names, class, takes_value) in tables {
        if names.contains(&flag) {
            return of(class, takes_value);
        }
    }
    // `-debug-<tag>`, `-debug-no-<tag>` (log tags) and `-help-<option>` (usage text).
    if flag.starts_with("debug-") || flag.starts_with("debug-no-") || flag.starts_with("help-") {
        return of(Class::Harmless, false);
    }
    None
}

/// The class of one `Opts::ignored` entry (`-name` or `-name value`); `-qemu ...` swallows the
/// rest of the line, so it is unsupported.
pub fn class_of_entry(entry: &str) -> Class {
    let name = entry.trim_start_matches('-').split(' ').next().unwrap_or_default();
    if name == "qemu" {
        return Class::Unsupported;
    }
    lookup(name).map_or(Class::Unsupported, |s| s.class)
}

/// `-ports <console>,<adb>` (#3594): the two ports, independent of each other. Stock takes two
/// distinct ports from 5554 up to 65535; the console one is the `emulator-<port>` serial.
pub fn parse_ports(v: &str) -> Result<(u16, u16), String> {
    let bad = || format!("-ports takes <console>,<adb> (two different ports, {PORT_MIN} to 65535): {v:?}");
    let (c, a) = v.split_once(',').ok_or_else(bad)?;
    let port = |t: &str| t.trim().parse::<u16>().ok().filter(|p| *p >= PORT_MIN);
    match (port(c), port(a)) {
        (Some(c), Some(a)) if c != a => Ok((c, a)),
        _ => Err(bad()),
    }
}

/// The lowest port stock's `-port` and `-ports` accept.
pub const PORT_MIN: u16 = 5554;

/// `-android-serialno <serial>` (#3594): the guest's `ro.serialno`. Android serials are printable
/// ASCII with no spaces, at most 64 bytes; a quote would end the bootconfig value.
pub fn parse_serialno(v: &str) -> Result<String, String> {
    if v.is_empty() || v.len() > 64 || !v.bytes().all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\') {
        return Err(format!("-android-serialno takes 1 to 64 printable characters, no spaces or quotes: {v:?}"));
    }
    Ok(v.to_owned())
}

/// `-shell-serial <device>` (#3594): whether it asks for the console on this terminal. Only
/// `stdio` (stock: "identical to `-shell`") is supported; stock's other character devices
/// (`tcp::4444,server,nowait`, `fdpair:3:6`, ...) are refused, naming what is.
pub fn parse_shell_serial(v: &str) -> Result<bool, String> {
    match v {
        "stdio" => Ok(true),
        _ => Err(format!("-shell-serial {v}: emu supports only stdio (the same as -shell), not stock's other character devices")),
    }
}

/// The most servers `-dns-server` takes, as stock.
const DNS_SERVERS: usize = 4;

/// `-dns-server <servers>` (#3596): one to four names or addresses, comma-separated, and what to
/// say about any past the fourth, which stock drops too.
pub fn parse_dns_servers(v: &str) -> Result<(Vec<String>, Option<String>), String> {
    let mut servers: Vec<String> = v.split(',').map(|s| s.trim().to_owned()).collect();
    if servers.iter().any(|s| s.is_empty() || s.contains(char::is_whitespace)) {
        return Err(format!("-dns-server takes up to {DNS_SERVERS} names or addresses, comma-separated: {v:?}"));
    }
    let dropped = servers.split_off(servers.len().min(DNS_SERVERS));
    let note = (!dropped.is_empty()).then(|| format!("-dns-server takes {DNS_SERVERS} servers: ignoring {}", dropped.join(",")));
    Ok((servers, note))
}

/// `-id <name>` (#3594): the instance id discovery files show. Same alphabet as an AVD name, since
/// it lands in an `.ini` line.
pub fn parse_instance_id(v: &str) -> Result<String, String> {
    if v.is_empty() || v.len() > 64 || !v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) {
        return Err(format!("-id takes 1 to 64 letters, digits, '_', '-' or '.': {v:?}"));
    }
    Ok(v.to_owned())
}

#[cfg(test)]
mod tests {
    #[test]
    fn shell_serial_takes_stdio_only() {
        assert_eq!(parse_shell_serial("stdio"), Ok(true));
        for v in ["tcp::4444,server,nowait", "fdpair:3:6", "", "STDIO"] {
            assert!(parse_shell_serial(v).is_err_and(|e| e.contains("only stdio")), "{v}");
        }
    }

    #[test]
    fn ports_are_two_distinct_ports() {
        assert_eq!(parse_ports("5600,5601"), Ok((5600, 5601)));
        assert_eq!(parse_ports("5600,5700"), Ok((5600, 5700)));
        for bad in ["5600", "5600,5600", "5600,", ",5601", "5553,5601", "5600,70000", "a,b", "5600,5601,5602"] {
            assert!(parse_ports(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn dns_servers_are_one_to_four_names_or_addresses() {
        let names = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_dns_servers("1.1.1.1"), Ok((names(&["1.1.1.1"]), None)));
        assert_eq!(parse_dns_servers("1.1.1.1, dns.test"), Ok((names(&["1.1.1.1", "dns.test"]), None)));
        let (kept, note) = parse_dns_servers("a,b,c,d,e,f").expect("four of six");
        assert_eq!(kept, names(&["a", "b", "c", "d"]));
        assert!(note.is_some_and(|n| n.ends_with("ignoring e,f")));
        for bad in ["", ",", "1.1.1.1,", "a b"] {
            assert!(parse_dns_servers(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn serial_and_id_values_are_checked() {
        assert_eq!(parse_serialno("FARM-0042"), Ok("FARM-0042".into()));
        for bad in ["", "a b", "a\"b", &"x".repeat(65)] {
            assert!(parse_serialno(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_instance_id("ci_1.a-b"), Ok("ci_1.a-b".into()));
        for bad in ["", "a b", "a=b", "a\nb"] {
            assert!(parse_instance_id(bad).is_err(), "{bad}");
        }
    }

    use super::*;

    #[test]
    fn a_flag_is_in_one_table_only() {
        let all = [HARMLESS_VALUE, HARMLESS_SWITCH, UNSUPPORTED_VALUE, UNSUPPORTED_SWITCH, BOOT_VALUE, BOOT_SWITCH].concat();
        let mut seen = std::collections::HashSet::new();
        for f in all {
            assert!(seen.insert(f), "-{f} is listed twice");
        }
    }

    #[test]
    fn lookup_classifies_each_kind() {
        let s = lookup("sdcard").expect("sdcard");
        assert_eq!((s.class, s.takes_value), (Class::Boot, true));
        let s = lookup("fuchsia").expect("fuchsia");
        assert_eq!((s.class, s.takes_value), (Class::Boot, false));
        assert!(lookup("writable-system").is_none(), "emu implements -writable-system (#3593)");
        let s = lookup("cache-size").expect("cache-size");
        assert_eq!((s.class, s.takes_value), (Class::Unsupported, true));
        let s = lookup("no-snapshot").expect("no-snapshot");
        assert_eq!((s.class, s.takes_value), (Class::Harmless, false));
        assert_eq!(lookup("debug-metrics").map(|s| s.class), Some(Class::Harmless));
        assert!(lookup("frobnicate").is_none());
    }

    #[test]
    fn boot_flags_are_refused_by_name_and_the_others_are_not() {
        let e = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(boot_refusal(&e(&["-no-skin", "-cache-size 66", "-qemu -m 2"])), None);
        let m = boot_refusal(&e(&["-sdcard /k", "-no-skin", "-fuchsia"])).expect("refused");
        assert!(m.contains("-sdcard /k -fuchsia") && !m.contains("-no-skin"), "{m}");
        assert!(m.contains(LENIENT_FLAG), "{m}");
        for f in BOOT_VALUE.iter().chain(BOOT_SWITCH) {
            assert!(boot_refusal(&e(&[&format!("-{f}")])).is_some(), "-{f}");
        }
    }

    #[test]
    fn the_flag_error_line_finds_either_refusal() {
        let m = boot_refusal(&["-sdcard s".to_string()]).expect("refused");
        let out = format!("warning\nemu: error: {m}\n");
        assert!(flag_error_line(&out).is_some_and(|l| l.contains("-sdcard s")));
        assert_eq!(flag_error_line("unknown option: -x\nplease use -help"), Some("unknown option: -x"));
        assert_eq!(flag_error_line("booting"), None);
    }

    #[test]
    fn the_unknown_option_line_is_found_in_stocks_two_line_output() {
        let out = unknown_option("-bogus-flag");
        assert_eq!(unknown_option_line(&out), Some("unknown option: -bogus-flag"));
        assert_eq!(unknown_option_line("warning\n  unknown option: -x \nplease use -help"), Some("unknown option: -x"));
        assert_eq!(unknown_option_line("please use -help for a list of valid options"), None);
        assert_eq!(unknown_option_line("unknown option:\n"), None);
    }

    #[test]
    fn an_unknown_option_reads_as_stocks() {
        assert_eq!(unknown_option("-bogus-flag"), "unknown option: -bogus-flag\nplease use -help for a list of valid options");
        assert_eq!(unknown_option("--bogus-flag").lines().next(), Some("unknown option: --bogus-flag"));
    }

    #[test]
    fn entries_are_classified_by_their_flag() {
        assert_eq!(class_of_entry("-cache-size 66"), Class::Unsupported);
        assert_eq!(class_of_entry("-no-skin"), Class::Harmless);
        assert_eq!(class_of_entry("-sdcard /k"), Class::Boot);
        assert_eq!(class_of_entry("-qemu -m 2048"), Class::Unsupported);
    }
}
