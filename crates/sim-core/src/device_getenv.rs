//! Reading a simulator launchd's environment without a spawn (#141): what the answer of
//! `-[SimDevice getenv:error:]` means and when the in-device `launchctl getenv` is still needed.
//!
//! The service answers a set name with its value and an unset one with nil and an
//! `NSPOSIXErrorDomain` error 2 (ENOENT), so "unset" is an error to map, never an empty string.

/// `NSPOSIXErrorDomain`, the domain the service reports ENOENT in.
pub const POSIX_DOMAIN: &str = "NSPOSIXErrorDomain";

/// `ENOENT`.
pub const ENOENT: isize = 2;

/// The longest value the service answers whole, in bytes (measured on Xcode 27.2).
pub const SERVICE_CUT: usize = 127;

/// What one `getenv:error:` call came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Read {
    /// The name is set, to this value.
    Value(String),
    /// The name isn't set in the device's launchd.
    Unset,
    /// The service failed for another reason (the message).
    Failed(String),
}

/// A call's outcome: the value, or the error's domain, code and description when it had none.
pub fn interpret(value: Option<String>, error: Option<(&str, isize, &str)>) -> Read {
    match (value, error) {
        (Some(v), _) => Read::Value(v),
        (None, Some((POSIX_DOMAIN, ENOENT, _))) => Read::Unset,
        (None, Some((domain, code, message))) => Read::Failed(format!("{message} ({domain} {code})")),
        (None, None) => Read::Failed("the service answered neither a value nor an error".into()),
    }
}

/// True when `DYLD_INSERT_LIBRARIES`' value (or `launchctl getenv`'s output) holds the network
/// shaper: what `network_state`'s `injected` reports.
pub fn shaper_inserted(value: &str) -> bool {
    value.contains("netshape")
}

/// `network_state`'s `injected`: from `direct` (the service's read, `None` when the host's
/// service lacks the call) and only then from `spawn` (the in-device `launchctl getenv`). A direct
/// read that failed is not retried by spawning: it would answer the same device slower, and a
/// failure reads as not injected, as a failed spawn does. The service cuts a long value short, so
/// one that may be cut before the shaper's entry is settled by `profile`: the variable that names
/// the shaper's profile, set and unset with the entry.
pub fn injected(direct: impl FnOnce() -> Option<Read>, profile: impl FnOnce() -> Option<Read>, spawn: impl FnOnce() -> bool) -> bool {
    match direct() {
        Some(Read::Value(v)) if v.len() >= SERVICE_CUT && !shaper_inserted(&v) => matches!(profile(), Some(Read::Value(_))),
        Some(Read::Value(v)) => shaper_inserted(&v),
        Some(Read::Unset | Read::Failed(_)) => false,
        None => spawn(),
    }
}

/// What `network_shape` and `network_clear` say about the shaper's injection once they ran, from
/// the device as it is: launchd's environment and the SpringBoard's (#4192).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Injection {
    /// The shaper is in launchd's `DYLD_INSERT_LIBRARIES` (what `network_state` reports).
    pub injected: bool,
    /// The device was booted with the shaper (a `boot` injection).
    pub boot_injected: bool,
    /// The call asked for the injection gone, a boot injection stays until the device reboots.
    pub reboot_required: bool,
}

/// The injection as read, given whether the call asked for it removed (`inject: false`, or a
/// clear): a boot injection can't be removed live, so it asks for a reboot.
pub fn injection(launchd_injected: bool, boot_injected: bool, removal_asked: bool) -> Injection {
    Injection { injected: launchd_injected, boot_injected, reboot_required: removal_asked && boot_injected }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_injection_is_what_the_device_has_and_a_boot_one_needs_a_reboot_to_go() {
        let none = injection(false, false, true);
        assert_eq!((none.injected, none.boot_injected, none.reboot_required), (false, false, false));
        // inject:false after a boot injection: `injected` is launchd's, as `network_state` says it
        // (a boot injection puts the shaper there too); `boot_injected` and the reboot say the rest.
        let kept = injection(false, true, true);
        assert_eq!((kept.injected, kept.boot_injected, kept.reboot_required), (false, true, true));
        assert_eq!(injection(true, true, false).injected, injection(true, false, false).injected);
        // A launchd injection was asked for and is there; a boot one asked for stays no reboot.
        assert!(!injection(true, false, true).reboot_required);
        assert!(!injection(true, true, false).reboot_required);
    }

    #[test]
    fn a_value_wins() {
        assert_eq!(interpret(Some("abc".into()), None), Read::Value("abc".into()));
        assert_eq!(interpret(Some(String::new()), None), Read::Value(String::new()));
    }

    #[test]
    fn enoent_is_unset() {
        assert_eq!(interpret(None, Some((POSIX_DOMAIN, 2, "No such file"))), Read::Unset);
    }

    #[test]
    fn other_errors_fail() {
        assert!(matches!(interpret(None, Some((POSIX_DOMAIN, 13, "denied"))), Read::Failed(m) if m.contains("denied")));
        assert!(matches!(interpret(None, Some(("SimError", 2, "x"))), Read::Failed(_)));
        assert!(matches!(interpret(None, None), Read::Failed(_)));
    }

    #[test]
    fn shaper_is_found_by_name() {
        assert!(shaper_inserted("/a/libsimee_netshape-1.dylib:/b/cam.dylib"));
        assert!(!shaper_inserted("/b/cam.dylib"));
        assert!(!shaper_inserted(""));
    }

    #[test]
    fn direct_answers_skip_the_spawn() {
        let never = || -> bool { panic!("spawned") };
        assert!(injected(|| Some(Read::Value("x/netshape.dylib".into())), || None, never));
        assert!(!injected(|| Some(Read::Value("cam.dylib".into())), || None, never));
        assert!(!injected(|| Some(Read::Unset), || None, never));
        // A value the service cut before the shaper's entry: its profile's variable says.
        let cut = || Some(Read::Value("x".repeat(SERVICE_CUT)));
        assert!(injected(cut, || Some(Read::Value("p.conf".into())), never));
        assert!(!injected(cut, || Some(Read::Unset), never));
        assert!(!injected(|| Some(Read::Failed("e".into())), || None, never));
    }

    #[test]
    fn missing_selector_falls_back_to_the_spawn() {
        assert!(injected(|| None, || None, || true));
        assert!(!injected(|| None, || None, || false));
    }
}
