//! What the environment asks of native user code (#6234). Opt-in until it is measured.
use std::ffi::OsStr;

/// `1`: run the guest's user code natively.
pub const NATIVE_VAR: &str = "EMU_ARM_NATIVE";
/// How often a side looks at a word for the other before it sleeps: a number, or `max` never to
/// sleep. For measuring.
pub const SPIN_VAR: &str = "EMU_ARM_NATIVE_SPIN";

/// A native stint shorter than this many microseconds that ends in a trap counts as the thread
/// trapping at once: it goes to the translator for a while (`native_hybrid.rs`). `0` never.
/// For measuring.
pub const HYBRID_VAR: &str = "EMU_ARM_NATIVE_HYBRID";

/// The default of [`HYBRID_VAR`]: about four trapped system calls' cost.
const HYBRID: u64 = 150;

/// Loads of a word before sleeping.
const SPIN: u64 = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub spin: u64,
    /// Microseconds, see [`HYBRID_VAR`].
    pub hybrid: u64,
}

/// What the two variables say: `None` for interpreting all of the guest.
pub(super) fn options(native: Option<&OsStr>, spin: Option<&OsStr>, hybrid: Option<&OsStr>) -> Result<Option<Options>, String> {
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
    Ok(Some(Options { spin, hybrid }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_code_runs_natively_only_when_asked() {
        let ask = |native: Option<&str>, spin: Option<&str>| options(native.map(OsStr::new), spin.map(OsStr::new), None);
        assert_eq!(ask(None, Some("max")), Ok(None));
        assert_eq!(ask(Some("0"), None), Ok(None));
        assert_eq!(ask(Some("1"), None), Ok(Some(Options { spin: SPIN, hybrid: HYBRID })));
        assert_eq!(ask(Some("1"), Some("max")), Ok(Some(Options { spin: u64::MAX, hybrid: HYBRID })));
        assert_eq!(ask(Some("1"), Some("0")), Ok(Some(Options { spin: 0, hybrid: HYBRID })));
        assert!(ask(Some("yes"), None).is_err());
        assert!(ask(Some("1"), Some("-1")).is_err());
        let hybrid = |v: &str| options(Some(OsStr::new("1")), None, Some(OsStr::new(v)));
        assert_eq!(hybrid("0"), Ok(Some(Options { spin: SPIN, hybrid: 0 })));
        assert_eq!(hybrid("80"), Ok(Some(Options { spin: SPIN, hybrid: 80 })));
        assert!(hybrid("soon").is_err());
    }
}
