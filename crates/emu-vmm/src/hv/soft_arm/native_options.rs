//! What the environment asks of native user code (#6234). Opt-in until it is measured.
use std::ffi::OsString;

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

/// `0`: a vCPU stops a stub's thread to serve the invalidations others broadcast; by default it serves them
/// while the thread runs, and stops it only for what can't be made under it (`Native::settle`). For measuring.
pub const LIVE_VAR: &str = "EMU_ARM_NATIVE_LIVE";

/// `0`: every address space gets a stub made by `fork` and `exec` of the emulator itself; by default the first
/// is a seed with no mappings that later ones are forked from, which costs a small process's fork, not the
/// emulator's. For measuring.
pub const SEED_VAR: &str = "EMU_ARM_NATIVE_SEED";

/// Loads of a word before sleeping.
const SPIN: u64 = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub spin: u64,
    /// Microseconds, see [`HYBRID_VAR`].
    pub hybrid: u64,
    /// Pages, see [`AROUND_VAR`].
    pub around: u64,
    /// See [`LIVE_VAR`].
    pub live: bool,
    /// See [`SEED_VAR`].
    pub seed: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options { spin: SPIN, hybrid: HYBRID, around: AROUND, live: true, seed: true }
    }
}

/// What the variables say, each as `get` has it: `None` for interpreting all of the guest.
pub(super) fn options(get: impl Fn(&str) -> Option<OsString>) -> Result<Option<Options>, String> {
    let text = |name: &str| get(name).map(|v| v.to_string_lossy().trim().to_owned()).filter(|v| !v.is_empty());
    match text(NATIVE_VAR).as_deref() {
        None | Some("0") => return Ok(None),
        Some("1") => {}
        Some(other) => return Err(format!("{NATIVE_VAR}={other}: use 1 or 0")),
    }
    let spin = match text(SPIN_VAR).as_deref() {
        None => SPIN,
        Some("max") => u64::MAX,
        Some(said) => said.parse().map_err(|_| format!("{SPIN_VAR}={said}: use a number or max"))?,
    };
    let hybrid = match text(HYBRID_VAR).as_deref() {
        None => HYBRID,
        Some(said) => said.parse().map_err(|_| format!("{HYBRID_VAR}={said}: use a number of microseconds"))?,
    };
    let around = match text(AROUND_VAR).as_deref() {
        None => AROUND,
        Some(said) => {
            said.parse().ok().filter(|n: &u64| (1..=512).contains(n)).ok_or(format!("{AROUND_VAR}={said}: use 1 to 512 pages"))?
        }
    };
    let live = match text(LIVE_VAR).as_deref() {
        None | Some("1") => true,
        Some("0") => false,
        Some(other) => return Err(format!("{LIVE_VAR}={other}: use 1 or 0")),
    };
    let seed = match text(SEED_VAR).as_deref() {
        None | Some("1") => true,
        Some("0") => false,
        Some(other) => return Err(format!("{SEED_VAR}={other}: use 1 or 0")),
    };
    Ok(Some(Options { spin, hybrid, around, live, seed }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(set: &[(&str, &str)]) -> Result<Option<Options>, String> {
        options(|name| set.iter().find(|(n, _)| *n == name).map(|(_, v)| OsString::from(v)))
    }

    #[test]
    fn user_code_runs_natively_only_when_asked() {
        assert_eq!(ask(&[(SPIN_VAR, "max")]), Ok(None));
        assert_eq!(ask(&[(NATIVE_VAR, "0")]), Ok(None));
        assert_eq!(ask(&[(NATIVE_VAR, "1")]), Ok(Some(Options { spin: SPIN, hybrid: HYBRID, around: AROUND, live: true, seed: true })));
        assert!(ask(&[(NATIVE_VAR, "yes")]).is_err());
    }

    #[test]
    fn each_variable_sets_its_own_option() {
        let with = |name, value| ask(&[(NATIVE_VAR, "1"), (name, value)]);
        let of = |name, value| with(name, value).map(|o| o.expect("native"));
        assert_eq!(of(SPIN_VAR, "max").map(|o| o.spin), Ok(u64::MAX));
        assert_eq!(of(SPIN_VAR, "0").map(|o| o.spin), Ok(0));
        assert!(with(SPIN_VAR, "-1").is_err());
        assert_eq!(of(HYBRID_VAR, "0").map(|o| o.hybrid), Ok(0));
        assert_eq!(of(HYBRID_VAR, "80").map(|o| o.hybrid), Ok(80));
        assert!(with(HYBRID_VAR, "soon").is_err());
        assert_eq!(of(AROUND_VAR, "64").map(|o| o.around), Ok(64));
        assert!(["0", "513", "many"].iter().all(|v| with(AROUND_VAR, v).is_err()));
        assert_eq!(of(LIVE_VAR, "0").map(|o| o.live), Ok(false));
        assert_eq!(of(LIVE_VAR, "1").map(|o| o.live), Ok(true));
        assert!(with(LIVE_VAR, "maybe").is_err());
        assert_eq!(of(SEED_VAR, "0").map(|o| o.seed), Ok(false));
        assert_eq!(of(SEED_VAR, "1").map(|o| o.seed), Ok(true));
        assert!(with(SEED_VAR, "2").is_err());
    }
}
