//! The SDK emulator's flags emu doesn't act on: which of them is harmless, which changes what a
//! script gets, and which changes what boots (the table is in docs/android.md "SDK emulator
//! flags"). Flags emu implements are matched in `args::parse` and never reach here.

/// What ignoring a flag costs the script that passed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// The flag affects the host's window, metrics or caches; nothing the guest sees changes.
    Harmless,
    /// The guest or a client sees different behavior (snapshots, DNS, proxy, time zone, ...).
    Unsupported,
    /// Stock would boot other images or disks: ignoring it boots the wrong device, so emu refuses
    /// it unless `-allow-ignored-flags`.
    Refused,
}

/// A flag stock accepts that emu doesn't implement: its class, and whether it takes a value.
pub struct Stock {
    pub class: Class,
    pub takes_value: bool,
}

const HARMLESS_VALUE: &[&str] = &[
    "skin",
    "skindir",
    "keyset",
    "scale",
    "window-size",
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
    "accel",
    "waterfall",
];

const HARMLESS_SWITCH: &[&str] = &[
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
    "no-accel",
    "noaudio",
    "crash-report",
];

const UNSUPPORTED_VALUE: &[&str] = &[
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
    "wifi-user-mode-options",
    "tcpdump",
    "report-console",
    "icc-profile",
    "acpi-config",
    "bootchart",
    "screen",
    "check-snapshot-loadable",
    "quit-after-boot",
    "camera-delay-adjust",
];

const UNSUPPORTED_SWITCH: &[&str] = &["shell", "snapshot-list", "no-passive-gps", "no-sim", "webcam-list", "delay-adb"];

const REFUSED_VALUE: &[&str] =
    &["kernel", "ramdisk", "system", "vendor", "data", "initdata", "sdcard", "partition-size", "cache", "encryption-key", "datadir"];

const REFUSED_SWITCH: &[&str] = &["writable-system"];

/// `flag` (without its dashes) as stock's `emulator -help-all` lists it, or None for a name stock
/// doesn't have: a typo, or a newer flag than this table.
pub fn lookup(flag: &str) -> Option<Stock> {
    let of = |class, takes_value| Some(Stock { class, takes_value });
    let tables: [(&[&str], Class, bool); 6] = [
        (REFUSED_VALUE, Class::Refused, true),
        (REFUSED_SWITCH, Class::Refused, false),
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
    // `-debug-<tag>`, `-no-debug-<tag>` (log tags) and `-help-<option>` (usage text).
    if flag.starts_with("debug-") || flag.starts_with("no-debug-") || flag.starts_with("help-") {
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
        let all = [HARMLESS_VALUE, HARMLESS_SWITCH, UNSUPPORTED_VALUE, UNSUPPORTED_SWITCH, REFUSED_VALUE, REFUSED_SWITCH].concat();
        let mut seen = std::collections::HashSet::new();
        for f in all {
            assert!(seen.insert(f), "-{f} is listed twice");
        }
    }

    #[test]
    fn lookup_classifies_each_kind() {
        let s = lookup("kernel").expect("kernel");
        assert_eq!((s.class, s.takes_value), (Class::Refused, true));
        let s = lookup("writable-system").expect("writable-system");
        assert_eq!((s.class, s.takes_value), (Class::Refused, false));
        let s = lookup("dns-server").expect("dns-server");
        assert_eq!((s.class, s.takes_value), (Class::Unsupported, true));
        let s = lookup("no-snapshot").expect("no-snapshot");
        assert_eq!((s.class, s.takes_value), (Class::Harmless, false));
        assert_eq!(lookup("debug-metrics").map(|s| s.class), Some(Class::Harmless));
        assert!(lookup("frobnicate").is_none());
    }

    #[test]
    fn entries_are_classified_by_their_flag() {
        assert_eq!(class_of_entry("-timezone Europe/Paris"), Class::Unsupported);
        assert_eq!(class_of_entry("-no-skin"), Class::Harmless);
        assert_eq!(class_of_entry("-kernel /k"), Class::Refused);
        assert_eq!(class_of_entry("-qemu -m 2048"), Class::Unsupported);
    }
}
