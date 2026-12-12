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

/// What ignoring a flag costs the script that passed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// The flag affects the host's window, metrics or caches; nothing the guest sees changes.
    Harmless,
    /// The guest or a client sees different behavior (snapshots, DNS, proxy, time zone, ...).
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
    "ports",
    "packet-streamer-endpoint",
    "feature",
    "virtualscene-poster",
    "dns-server",
    "http-proxy",
    "timezone",
    "shell-serial",
    "snapshot",
    "snapstorage",
    "id",
    "selinux",
    "radio",
    "cache-size",
    "gsm-modem",
    "phone-number",
    "change-language",
    "change-country",
    "change-locale",
    "wifi-client-port",
    "wifi-server-port",
    "wifi-tap",
    "wifi-tap-script-up",
    "wifi-tap-script-down",
    "wifi-user-mode-options",
    "tcpdump",
    "report-console",
    "acpi-config",
    "bootchart",
    "screen",
    "check-snapshot-loadable",
    "quit-after-boot",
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
    "android-serialno",
    "append-userspace-opt",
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
    "wifi-mac-address",
    "wifi-socket",
    "qemu-top-dir",
];

pub const UNSUPPORTED_SWITCH: &[&str] = &[
    "shell",
    "snapshot-list",
    "no-passive-gps",
    "no-sim",
    "webcam-list",
    "delay-adb",
    "force-snapshot-load",
    "netsim",
    "no-netsim",
    "lowram",
    "wait-for-debugger",
    "xts",
    "google",
    "fishtank",
    "hotplug-multi-display",
    "no-direct-adb",
    "camera-hq-edge",
    "dalvik-vm-checkjni",
    "legacy-fake-camera",
    "no-ethernet",
    "vmnet-isolated",
    "vmnet-shared",
    "qcow2-for-userdata",
    "share-vid",
];

pub const BOOT_VALUE: &[&str] = &[
    "kernel",
    "ramdisk",
    "system",
    "vendor",
    "data",
    "initdata",
    "sdcard",
    "partition-size",
    "cache",
    "datadir",
    "encryption-key",
    "image",
    "init-data",
];

pub const BOOT_SWITCH: &[&str] = &["writable-system", "fuchsia"];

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

#[cfg(test)]
mod tests {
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
        let s = lookup("kernel").expect("kernel");
        assert_eq!((s.class, s.takes_value), (Class::Boot, true));
        let s = lookup("writable-system").expect("writable-system");
        assert_eq!((s.class, s.takes_value), (Class::Boot, false));
        let s = lookup("dns-server").expect("dns-server");
        assert_eq!((s.class, s.takes_value), (Class::Unsupported, true));
        let s = lookup("no-snapshot").expect("no-snapshot");
        assert_eq!((s.class, s.takes_value), (Class::Harmless, false));
        assert_eq!(lookup("debug-metrics").map(|s| s.class), Some(Class::Harmless));
        assert!(lookup("frobnicate").is_none());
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
        assert_eq!(class_of_entry("-timezone Europe/Paris"), Class::Unsupported);
        assert_eq!(class_of_entry("-no-skin"), Class::Harmless);
        assert_eq!(class_of_entry("-kernel /k"), Class::Boot);
        assert_eq!(class_of_entry("-qemu -m 2048"), Class::Unsupported);
    }
}
