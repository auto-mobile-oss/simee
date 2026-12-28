//! The answer of a call whose work was already done (#4205): `{already: true}`, success on both
//! platforms. A `terminate` of an app that isn't running, an `uninstall` of one that isn't
//! installed and a `shutdown` of a device that is off all leave the device as the caller wanted.

use serde_json::{Value, json};

/// The answer: `{already: true}`.
pub fn answer() -> Value {
    json!({"already": true})
}

/// Whether `answer` is [`answer`]: the journal records nothing for a call that changed nothing.
pub fn is_already(answer: &Value) -> bool {
    answer["already"] == true
}

/// `done`, except that an error `nothing_to_do` recognizes (the work was already done) answers
/// [`answer`].
pub fn settle(done: Result<Value, String>, nothing_to_do: fn(&str) -> bool) -> Result<Value, String> {
    match done {
        Err(e) if nothing_to_do(&e) => Ok(answer()),
        other => other,
    }
}

/// Whether an iOS `terminate` error says the app wasn't running (the service's "found nothing to
/// terminate", or its `No such process` POSIX error).
pub fn terminate_found_nothing(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    error.contains("found nothing to terminate") || error.contains("no such process")
}

/// Whether an iOS `shutdown` error says the device was already shut down (the service's
/// "Unable to shutdown device in current state: Shutdown").
pub fn already_shut_down(error: &str) -> bool {
    error.to_ascii_lowercase().contains("current state: shutdown")
}

/// Whether an Android `shutdown` error says no emulator runs the device (`<name> isn't running;
/// boot it first`).
pub fn not_running(error: &str) -> bool {
    error.contains("isn't running")
}

/// Whether a failed `pm uninstall`'s text is the one a package that isn't installed gives
/// (`DELETE_FAILED_INTERNAL_ERROR`, which a system package gives too: the caller checks the
/// package is gone).
pub fn pm_uninstall_found_nothing(error: &str) -> bool {
    error.contains("DELETE_FAILED_INTERNAL_ERROR")
}

/// What goes with an iOS device that has stopped (#4446).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoppedCleanup {
    /// The hinge's state (a foldable's posture).
    Hinge,
    /// The camera feed linked to the device.
    Camera,
    /// `vision`'s remembered head and pinch.
    Vision,
}

/// The cleanups that follow a device's stop, in order. A `shutdown` that stopped the device ended
/// its hinge before the stop, so only the rest remain; a `shutdown` of a device that was off
/// already (`was_off`) never ended it and runs all of them, so a device that stopped some other
/// way doesn't keep any.
pub fn stopped_cleanups(was_off: bool) -> &'static [StoppedCleanup] {
    use StoppedCleanup::{Camera, Hinge, Vision};
    if was_off { &[Hinge, Camera, Vision] } else { &[Camera, Vision] }
}

/// Whether a failed `pm uninstall --user N`'s text says the package isn't installed for that user:
/// AOSP's `runUninstall` prints `Failure [not installed for N]` there, not
/// `DELETE_FAILED_INTERNAL_ERROR`. A user that doesn't exist says so on Android 15 (`User N doesn't
/// exist`), which doesn't match; Android 11 prints this same text for both, so a nonexistent user
/// reads as "already uninstalled" there.
pub fn pm_uninstall_not_installed_for_user(error: &str, user: u32) -> bool {
    error.contains(&format!("not installed for {user}]"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_the_user_doesnt_have_is_told_apart_from_other_pm_failures() {
        assert!(pm_uninstall_not_installed_for_user("adb failed: Failure [not installed for 10]", 10));
        // The id asked for, closing bracket included: 1 is not 10, and 10 is not 1.
        assert!(!pm_uninstall_not_installed_for_user("adb failed: Failure [not installed for 10]", 1));
        assert!(!pm_uninstall_not_installed_for_user("adb failed: Failure [not installed for 1]", 10));
        assert!(pm_uninstall_not_installed_for_user("adb failed: Failure [not installed for 1]", 1));
        for other in ["Failure [DELETE_FAILED_INTERNAL_ERROR]", "Failure [not installed for all users]", "Error: User 10 doesn't exist", ""]
        {
            assert!(!pm_uninstall_not_installed_for_user(other, 10), "{other}");
        }
    }

    #[test]
    fn a_device_that_was_off_runs_every_cleanup_and_one_just_stopped_all_but_the_hinge() {
        use StoppedCleanup::{Camera, Hinge, Vision};
        assert_eq!(stopped_cleanups(true), [Hinge, Camera, Vision]);
        assert_eq!(stopped_cleanups(false), [Camera, Vision]);
    }

    #[test]
    fn the_answer_is_already_true_and_only_that_is_already() {
        assert_eq!(answer(), json!({"already": true}));
        assert!(is_already(&answer()));
        for other in [Value::Null, json!({}), json!({"already": false}), json!({"pid": 1})] {
            assert!(!is_already(&other), "{other}");
        }
    }

    #[test]
    fn settle_answers_already_only_for_the_errors_that_say_so() {
        let found_nothing = "terminate failed: found nothing to terminate";
        assert_eq!(settle(Err(found_nothing.into()), terminate_found_nothing), Ok(answer()));
        assert_eq!(settle(Ok(Value::Null), terminate_found_nothing), Ok(Value::Null));
        assert_eq!(settle(Err("device is not booted".into()), terminate_found_nothing), Err("device is not booted".into()));
    }

    #[test]
    fn the_service_and_adb_texts_of_nothing_to_do_are_recognized() {
        assert!(terminate_found_nothing(
            "terminate failed: Simulator device failed to terminate com.apple.Maps. (found nothing to terminate)"
        ));
        assert!(terminate_found_nothing("POSIX: No such process"));
        assert!(!terminate_found_nothing("terminate failed: the device is not booted"));
        assert!(already_shut_down("shutdown failed: Unable to shutdown device in current state: Shutdown"));
        assert!(!already_shut_down("Unable to shutdown device in current state: Creating"));
        assert!(not_running("phone isn't running; boot it first"));
        assert!(!not_running("phone is still running after `kill`"));
        assert!(pm_uninstall_found_nothing("adb failed: Failure [DELETE_FAILED_INTERNAL_ERROR]"));
        assert!(!pm_uninstall_found_nothing("adb failed: Failure [DELETE_FAILED_DEVICE_POLICY_MANAGER]"));
    }
}
