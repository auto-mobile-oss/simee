//! What the environment asks of native user code (#6234). Opt-in until it is measured.
use std::ffi::OsStr;

/// `1`: run the guest's user code natively.
pub const NATIVE_VAR: &str = "EMU_ARM_NATIVE";
/// How often a side looks at a word for the other before it sleeps: a number, or `max` never to
/// sleep. For measuring.
pub const SPIN_VAR: &str = "EMU_ARM_NATIVE_SPIN";

/// `0`: every address space gets a stub made by `fork` and `exec` of the emulator itself. By default the first
/// is a seed with no mappings that later ones are forked from, which costs a small process's fork, not the
/// emulator's.
pub const SEED_VAR: &str = "EMU_ARM_NATIVE_SEED";

/// Loads of a word before sleeping.
const SPIN: u64 = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub spin: u64,
    /// See [`SEED_VAR`].
    pub seed: bool,
}

/// What the two variables say: `None` for interpreting all of the guest.
pub(super) fn options(native: Option<&OsStr>, spin: Option<&OsStr>, seed: Option<&OsStr>) -> Result<Option<Options>, String> {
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
    let seed = match text(seed).as_deref() {
        None | Some("1") => true,
        Some("0") => false,
        Some(other) => return Err(format!("{SEED_VAR}={other}: use 1 or 0")),
    };
    Ok(Some(Options { spin, seed }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_code_runs_natively_only_when_asked() {
        let ask = |native: Option<&str>, spin: Option<&str>| options(native.map(OsStr::new), spin.map(OsStr::new), None);
        assert_eq!(ask(None, Some("max")), Ok(None));
        assert_eq!(ask(Some("0"), None), Ok(None));
        assert_eq!(ask(Some("1"), None), Ok(Some(Options { spin: SPIN, seed: true })));
        assert_eq!(ask(Some("1"), Some("max")), Ok(Some(Options { spin: u64::MAX, seed: true })));
        assert_eq!(ask(Some("1"), Some("0")), Ok(Some(Options { spin: 0, seed: true })));
        assert!(ask(Some("yes"), None).is_err());
        assert!(ask(Some("1"), Some("-1")).is_err());
        let seed = |v: &str| options(Some(OsStr::new("1")), None, Some(OsStr::new(v))).map(|o| o.map(|o| o.seed));
        assert_eq!(seed("0"), Ok(Some(false)));
        assert_eq!(seed("1"), Ok(Some(true)));
        assert!(seed("2").is_err());
    }
}
