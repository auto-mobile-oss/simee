//! What the environment asks of native user code (#6234). Opt-in until it is measured.
use std::ffi::OsString;

/// `1`: run the guest's user code natively.
pub const NATIVE_VAR: &str = "EMU_ARM_NATIVE";
/// How often a side looks at a word for the other before it sleeps: a number, or `max` never to
/// sleep. By default it depends on the host's CPUs ([`default_spin`]).
pub const SPIN_VAR: &str = "EMU_ARM_NATIVE_SPIN";
/// `0`: a vCPU stops a stub's thread to serve the invalidations others broadcast; by default it serves them
/// while the thread runs, and stops it only for what can't be made under it (`Native::settle`). For measuring.
pub const LIVE_VAR: &str = "EMU_ARM_NATIVE_LIVE";
/// `0`: every address space gets a stub made by `fork` and `exec` of the emulator itself. By default the first
/// is a seed with no mappings that later ones are forked from, which costs a small process's fork, not the
/// emulator's.
pub const SEED_VAR: &str = "EMU_ARM_NATIVE_SEED";

/// Loads of a word before sleeping, when the host has CPUs to spare for them, and when it has not. Each stub thread and
/// each vCPU's supervisor spins while it waits for the other, so with as many vCPUs as CPUs the spinning takes what the
/// vCPUs need: 200 was faster than 0, 2,000 and 20,000 over an app run with 4 vCPUs on 4 CPUs, and 20,000 faster than 0
/// with 2 (docs/research/arm64-speed/native-stub.md).
#[cfg(any(all(target_os = "linux", target_arch = "aarch64"), test))]
const SPIN: u64 = 20_000;
#[cfg(any(all(target_os = "linux", target_arch = "aarch64"), test))]
const SPIN_CROWDED: u64 = 200;

/// The loads to spin before sleeping when nothing says, for `vcpus` guest vCPUs on a host of `cpus`. Only the arm64 Linux
/// host's `native_el0` calls it; the tests run everywhere.
#[cfg(any(all(target_os = "linux", target_arch = "aarch64"), test))]
pub(super) fn default_spin(vcpus: usize, cpus: usize) -> u64 {
    if vcpus >= cpus { SPIN_CROWDED } else { SPIN }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// `None`: [`default_spin`].
    pub spin: Option<u64>,
    /// See [`LIVE_VAR`].
    pub live: bool,
    /// See [`SEED_VAR`].
    pub seed: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options { spin: None, live: true, seed: true }
    }
}

/// What the variables say, each as `get` has it: `None` for interpreting all of the guest.
pub(super) fn options(get: impl Fn(&str) -> Option<OsString>) -> Result<Option<Options>, String> {
    let text = |name: &str| get(name).map(|v| v.to_string_lossy().trim().to_owned()).filter(|v| !v.is_empty());
    let switch = |name: &str| match text(name).as_deref() {
        None | Some("1") => Ok(true),
        Some("0") => Ok(false),
        Some(other) => Err(format!("{name}={other}: use 1 or 0")),
    };
    match text(NATIVE_VAR).as_deref() {
        None | Some("0") => return Ok(None),
        Some("1") => {}
        Some(other) => return Err(format!("{NATIVE_VAR}={other}: use 1 or 0")),
    }
    let spin = match text(SPIN_VAR).as_deref() {
        None => None,
        Some("max") => Some(u64::MAX),
        Some(said) => Some(said.parse().map_err(|_| format!("{SPIN_VAR}={said}: use a number or max"))?),
    };
    Ok(Some(Options { spin, live: switch(LIVE_VAR)?, seed: switch(SEED_VAR)? }))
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
        assert_eq!(ask(&[(NATIVE_VAR, "1")]), Ok(Some(Options::default())));
        assert!(ask(&[(NATIVE_VAR, "yes")]).is_err());
    }

    #[test]
    fn a_host_with_no_cpu_to_spare_spins_briefly() {
        assert_eq!(default_spin(4, 4), SPIN_CROWDED);
        assert_eq!(default_spin(8, 4), SPIN_CROWDED);
        assert_eq!(default_spin(2, 4), SPIN);
        assert_eq!(default_spin(1, 1), SPIN_CROWDED);
        assert_eq!(default_spin(1, 2), SPIN);
    }

    #[test]
    fn each_variable_sets_its_own_option() {
        let with = |name, value| ask(&[(NATIVE_VAR, "1"), (name, value)]);
        let of = |name, value| with(name, value).map(|o| o.expect("native"));
        assert_eq!(of(SPIN_VAR, "max").map(|o| o.spin), Ok(Some(u64::MAX)));
        assert_eq!(of(SPIN_VAR, "0").map(|o| o.spin), Ok(Some(0)));
        assert!(with(SPIN_VAR, "-1").is_err());
        assert_eq!(of(LIVE_VAR, "0").map(|o| o.live), Ok(false));
        assert_eq!(of(LIVE_VAR, "1").map(|o| o.live), Ok(true));
        assert!(with(LIVE_VAR, "maybe").is_err());
        assert_eq!(of(SEED_VAR, "0").map(|o| o.seed), Ok(false));
        assert_eq!(of(SEED_VAR, "1").map(|o| o.seed), Ok(true));
        assert!(with(SEED_VAR, "2").is_err());
    }
}
