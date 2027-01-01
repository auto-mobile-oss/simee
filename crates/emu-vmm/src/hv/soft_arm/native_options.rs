//! What the environment asks of native user code (#6234). Opt-in until it is measured.
use std::ffi::OsStr;

/// `1`: run the guest's user code natively.
pub const NATIVE_VAR: &str = "EMU_ARM_NATIVE";
/// How often a side looks at a word for the other before it sleeps: a number, or `max` never to
/// sleep. For measuring.
pub const SPIN_VAR: &str = "EMU_ARM_NATIVE_SPIN";

/// A native stint shorter than this many microseconds that ends in a trap counts as the thread
/// trapping at once: it goes to the translator for a while (`native_hybrid.rs`). `0` never, the default.
/// For measuring.
pub const HYBRID_VAR: &str = "EMU_ARM_NATIVE_HYBRID";

/// The default of [`HYBRID_VAR`]: off, until a threshold is measured that is not worse (docs/research/arm64-speed/native-stub.md).
const HYBRID: u64 = 0;

/// Pages of a stub looked up around each fault and mapped with it (`mirror.rs`): a power of two.
/// For measuring.
/// Unless told otherwise, pages looked up around a fault.
pub(super) const AROUND: u64 = 16;
pub const AROUND_VAR: &str = "EMU_ARM_NATIVE_AROUND";

/// Loads of a word before sleeping.
const SPIN: u64 = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub spin: u64,
    /// Microseconds, see [`HYBRID_VAR`].
    pub hybrid: u64,
    /// Pages, see [`AROUND_VAR`].
    pub around: u64,
}

impl Default for Options {
    fn default() -> Options {
        Options { spin: SPIN, hybrid: HYBRID, around: AROUND }
    }
}

/// What the variables say: `None` for interpreting all of the guest.
pub(super) fn options(
    native: Option<&OsStr>,
    spin: Option<&OsStr>,
    hybrid: Option<&OsStr>,
    around: Option<&OsStr>,
) -> Result<Option<Options>, String> {
    let text = |v: Option<&OsStr>| v.map(|v| v.to_string_lossy().trim().to_owned()).filter(|v| !v.is_empty());
    match text(native).as_deref() {
        None | Some("0") => return Ok(None),
        Some("1") => {}
        Some(other) => return Err(format!("{NATIVE_VAR}={other}: use 1 or 0")),
    }
    let spin = match text(spin).as_deref() {
        None => SPIN,
        Some("max") => u64::MAX,
        Some(said) => said.parse().map_err(|_| format!("{SPIN_VAR}={said}: use a number or max"))?,
    };
    let hybrid = match text(hybrid).as_deref() {
        None => HYBRID,
        Some(said) => said.parse().map_err(|_| format!("{HYBRID_VAR}={said}: use a number of microseconds"))?,
    };
    let around = match text(around).as_deref() {
        None => AROUND,
        Some(said) => {
            said.parse().ok().filter(|n: &u64| (1..=512).contains(n)).ok_or(format!("{AROUND_VAR}={said}: use 1 to 512 pages"))?
        }
    };
    Ok(Some(Options { spin, hybrid, around }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_code_runs_natively_only_when_asked() {
        let ask = |native: Option<&str>, spin: Option<&str>| options(native.map(OsStr::new), spin.map(OsStr::new), None, None);
        assert_eq!(ask(None, Some("max")), Ok(None));
        assert_eq!(ask(Some("0"), None), Ok(None));
        assert_eq!(ask(Some("1"), None), Ok(Some(Options { spin: SPIN, hybrid: HYBRID, around: AROUND })));
        assert_eq!(ask(Some("1"), Some("max")), Ok(Some(Options { spin: u64::MAX, hybrid: HYBRID, around: AROUND })));
        assert_eq!(ask(Some("1"), Some("0")), Ok(Some(Options { spin: 0, hybrid: HYBRID, around: AROUND })));
        assert!(ask(Some("yes"), None).is_err());
        assert!(ask(Some("1"), Some("-1")).is_err());
        let hybrid = |v: &str| options(Some(OsStr::new("1")), None, Some(OsStr::new(v)), None);
        assert_eq!(hybrid("0"), Ok(Some(Options { spin: SPIN, hybrid: 0, around: AROUND })));
        assert_eq!(hybrid("80"), Ok(Some(Options { spin: SPIN, hybrid: 80, around: AROUND })));
        assert!(hybrid("soon").is_err());
        let around = |v: &str| options(Some(OsStr::new("1")), None, None, Some(OsStr::new(v)));
        assert_eq!(around("64").map(|o| o.map(|o| o.around)), Ok(Some(64)));
        assert!(around("0").is_err() && around("513").is_err() && around("many").is_err());
    }
}
