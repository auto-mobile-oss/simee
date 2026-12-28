//! Calls whose directory options name a drive that isn't mounted (#5615): refused before they write,
//! so nothing lands on the system disk under an empty mount point.

use sim_core::mounts::{OWN, PLACES, refuse};

/// Calls that say what is wrong, or stop things: they run whatever is missing.
const ALWAYS: &[&str] = &["help", "identity", "doctor", "devices", "info", "shutdown"];

/// Calls that make or start devices, or install what they need.
const MAKES: &[&str] = &[
    "boot",
    "boot_many",
    "clone",
    "create",
    "golden_ensure",
    "import",
    "pool_run",
    "pool_set",
    "relocate",
    "rename",
    "session_open",
    "tooling_apply",
    "tooling_install",
    "tooling_setup",
    "tooling_stage",
];

/// The `volume_missing` error for `method`: for simee's own directories on any call, and for those of
/// devices, images and tools on one that writes there. Devices elsewhere go on without them.
pub fn check(method: &str) -> Result<(), String> {
    if ALWAYS.contains(&method) {
        return Ok(());
    }
    refuse(OWN)?;
    if MAKES.contains(&method) { refuse(PLACES) } else { Ok(()) }
}

/// `error`, or, when it says there is no such device, the missing drive that explains it.
pub fn explain(error: String) -> String {
    if sim_core::error_detail::classify(&error).code != "device_not_found" {
        return error;
    }
    refuse(PLACES).err().unwrap_or(error)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_calls_named_are_methods() {
        let names: Vec<&str> = crate::METHODS.iter().map(|m| m.0).collect();
        for m in super::ALWAYS.iter().chain(super::MAKES) {
            assert!(names.contains(m), "{m}");
        }
    }

    #[test]
    fn an_error_about_something_else_stays() {
        assert_eq!(super::explain("the app crashed".into()), "the app crashed");
    }
}
