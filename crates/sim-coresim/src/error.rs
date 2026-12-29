//! Error type for simulator service calls.

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// What went wrong talking to the simulator service.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A private class, method or symbol is missing: this Xcode or CoreSimulator is a version simee
    /// doesn't know. The message names both and the tested Xcodes installed to pin
    /// ([`sim_apple_tooling::xcode::api_hint`]), never `xcode-select`.
    #[error("simulator service API unavailable: {0}. {hint}", hint = api_hint())]
    Unavailable(String),
    /// The service answered but gave nothing usable (an empty runtime root, a screen size of zero,
    /// a property that came back nil): not a missing API, so no Xcode advice.
    #[error("{0}")]
    Unusable(String),
    /// The host isn't set up for simulators: no Xcode, a `DEVELOPER_DIR` without SimulatorKit, or
    /// CoreSimulator missing. The message says the cause and the fix.
    #[error("{0}")]
    Setup(String),
    /// Refused or unsupported on purpose: a runtime simee hasn't verified a message layout on, or a
    /// host without a codec. Nothing to do with Xcode's selection.
    #[error("{0}")]
    Unsupported(String),
    /// The service reported an error for an operation.
    #[error("{op} failed: {message}")]
    Service { op: &'static str, message: String },
    /// The connection an operation runs over dropped: the device may be up, so a new one can serve
    /// the next call.
    #[error("control_connection_lost: {op} failed: {message}")]
    Disconnected { op: &'static str, message: String },
    /// No device matched.
    #[error("no device matches `{0}`")]
    NotFound(String),
    /// Several devices matched.
    /// (`sim_core::device::ambiguous`'s text, which lists them).
    #[error("{0}")]
    Ambiguous(String),
    /// The device has no usable display (usually: not booted).
    #[error("device has no display: {0}")]
    NoDisplay(String),
    /// An argument was rejected before reaching the service.
    #[error("invalid argument: {0}")]
    Invalid(String),
    /// A blocking service call didn't return within its deadline; it was abandoned on its own
    /// thread (see [`crate::Device::boot_within`]).
    #[error("{op} didn't return within {after:?}: the simulator service may be wedged")]
    TimedOut { op: &'static str, after: std::time::Duration },
    /// Not started: calls abandoned earlier at their deadline are still blocked in the service
    /// (named in `pending`), so another would only leak one more thread.
    #[error("{op} not started: the previous attempt is still stuck in the simulator service ({})", pending.join(", "))]
    Stuck { op: &'static str, pending: Vec<String> },
}

/// [`Error::Unavailable`]'s advice, worked out per error from the Xcode in use now: the selection
/// can change under a long-running server (`simee tooling xcode`), and errors are rare.
fn api_hint() -> String {
    sim_apple_tooling::xcode::api_hint(&sim_apple_tooling::xcode_host::api_host())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_variant_gives_advice_for_its_cause() {
        let api = Error::Unavailable("method simeeNoSuchSelector".into()).to_string();
        assert!(api.starts_with("simulator service API unavailable: method simeeNoSuchSelector. This Xcode ("), "{api}");
        assert!(api.contains("CoreSimulator ") && api.contains("simee is tested with Xcode 26 to 27.2"), "{api}");
        assert!(!api.contains("xcode-select"), "{api}");
        println!("{api}");
        let setup = Error::Setup(sim_apple_tooling::xcode::framework_missing("/x/CoreSimulator", None)).to_string();
        assert!(setup.starts_with("cannot load /x/CoreSimulator:") && setup.contains("-runFirstLaunch"), "{setup}");
        let unusable = Error::Unusable("runtime root is empty".into()).to_string();
        assert_eq!(unusable, "runtime root is empty");
        let refused = Error::Unsupported("visionOS gaze needs a verified runtime".into()).to_string();
        assert_eq!(refused, "visionOS gaze needs a verified runtime");
    }
}
