//! The Windows Hypervisor Platform's state on a host (#3671), pure over what `emu-whpx`'s probe
//! read, so every case is tested on any host. `doctor` reports it and Android setup plans from it.
//!
//! The platform's library (`winhvplatform.dll`) is on disk as soon as the optional feature is
//! enabled, before the restart that starts the hypervisor, so its presence says little. What
//! counts is the platform's own answer: `WHvGetCapability(HypervisorPresent)` and a partition
//! created and deleted, both of which work without elevation. Firmware virtualization
//! (`PF_VIRT_FIRMWARE_ENABLED`) reads false whenever a hypervisor already runs (Hyper-V, or
//! virtualization-based security), so it is believed only when none does. A pending restart is
//! Component Based Servicing's `RebootPending` key, which a user can read.

use serde::Serialize;

/// What the probe read. `None`: it couldn't tell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// `winhvplatform.dll` and `winhvemulation.dll` loaded with every entry point simee calls.
    pub platform_loads: bool,
    /// A hypervisor runs: the platform's `HypervisorPresent`, or CPUID's hypervisor bit when the
    /// platform doesn't load.
    pub hypervisor_present: Option<bool>,
    /// A one-processor partition was created and set up (and deleted): `Err` is why not; `None`
    /// when it wasn't tried (the platform doesn't load or no hypervisor runs).
    pub partition: Option<Result<(), String>>,
    /// `IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED)`.
    pub firmware_virtualization: Option<bool>,
    /// Windows has servicing work waiting for a restart (enabling a feature leaves this set).
    pub restart_pending: bool,
}

/// The platform's state: one of four, each with its own fix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// A partition can be created: emu can run a guest.
    Enabled,
    /// The feature is on, and the hypervisor starts at the next restart.
    RestartPending,
    /// The feature is off: one elevated command turns it on, then a restart.
    FeatureOff,
    /// Virtualization is off in the firmware: nothing in Windows can turn it on.
    FirmwareOff,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Enabled => "enabled",
            State::RestartPending => "restart_pending",
            State::FeatureOff => "feature_off",
            State::FirmwareOff => "firmware_off",
        }
    }
}

/// The state and a sentence saying why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    pub state: State,
    pub reason: String,
}

/// The elevated command that turns the feature on without restarting.
pub const ENABLE_COMMAND: &str = "Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All -NoRestart";

/// What to do about firmware virtualization, for any vendor.
pub const FIRMWARE_FIX: &str = "restart into the firmware settings (UEFI or BIOS) and turn on CPU virtualization (Intel VT-x, often \
     \"Intel Virtualization Technology\"; AMD-V, often \"SVM Mode\"); in a VM, enable nested virtualization on its host";

/// The state `f` shows.
pub fn classify(f: &Facts) -> Report {
    let report = |state, reason: String| Report { state, reason };
    let running = f.hypervisor_present == Some(true);
    if f.platform_loads && running {
        match &f.partition {
            Some(Ok(())) | None => {
                return report(State::Enabled, "the Windows Hypervisor Platform is on: a partition was created and deleted".into());
            }
            Some(Err(e)) if !f.restart_pending => {
                return report(
                    State::FeatureOff,
                    format!(
                        "the hypervisor runs, but the Windows Hypervisor Platform couldn't create a partition ({e}): turn the feature on again (`{ENABLE_COMMAND}` as an administrator), then restart"
                    ),
                );
            }
            Some(Err(_)) => {}
        }
    }
    // The firmware flag reads false under any running hypervisor; without one it is the truth,
    // and a restart won't help.
    if !running && f.firmware_virtualization == Some(false) {
        return report(State::FirmwareOff, format!("CPU virtualization is off in the firmware: {FIRMWARE_FIX}"));
    }
    if f.platform_loads && f.restart_pending {
        return report(
            State::RestartPending,
            "the Windows Hypervisor Platform is on, and Windows is waiting for a restart to start it: restart, then run `simee tooling setup --platform android` again".into(),
        );
    }
    if f.platform_loads {
        return report(
            State::FeatureOff,
            format!(
                "the Windows Hypervisor Platform's library is installed but the hypervisor isn't running and no restart is pending: run `{ENABLE_COMMAND}` as an administrator and restart; if it is still off, check that `bcdedit /enum` doesn't set `hypervisorlaunchtype off`"
            ),
        );
    }
    report(State::FeatureOff, format!("the Windows Hypervisor Platform is off: run `{ENABLE_COMMAND}` as an administrator, then restart"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(
        platform_loads: bool,
        present: Option<bool>,
        partition: Option<Result<(), String>>,
        firmware: Option<bool>,
        pending: bool,
    ) -> Facts {
        Facts { platform_loads, hypervisor_present: present, partition, firmware_virtualization: firmware, restart_pending: pending }
    }

    #[test]
    fn a_partition_on_a_running_hypervisor_is_enabled() {
        // The firmware flag reads false under the hypervisor: it must not matter.
        let r = classify(&facts(true, Some(true), Some(Ok(())), Some(false), false));
        assert_eq!(r.state, State::Enabled);
        // A pending restart for something else doesn't either.
        assert_eq!(classify(&facts(true, Some(true), Some(Ok(())), None, true)).state, State::Enabled);
    }

    #[test]
    fn the_library_with_a_restart_pending_and_no_hypervisor_waits_for_the_restart() {
        let r = classify(&facts(true, Some(false), None, Some(true), true));
        assert_eq!(r.state, State::RestartPending);
        assert!(r.reason.contains("restart"), "{}", r.reason);
        // The firmware can't be told: still the restart.
        assert_eq!(classify(&facts(true, Some(false), None, None, true)).state, State::RestartPending);
    }

    #[test]
    fn no_library_is_the_feature_off_with_the_elevated_command() {
        let r = classify(&facts(false, Some(false), None, Some(true), false));
        assert_eq!(r.state, State::FeatureOff);
        assert!(r.reason.contains(ENABLE_COMMAND), "{}", r.reason);
        // A restart pending for an update doesn't make the feature on.
        assert_eq!(classify(&facts(false, Some(false), None, Some(true), true)).state, State::FeatureOff);
        // Hyper-V or VBS runs, but this feature is off: the firmware is fine, the feature isn't.
        assert_eq!(classify(&facts(false, Some(true), None, Some(false), false)).state, State::FeatureOff);
    }

    #[test]
    fn firmware_virtualization_off_is_reported_only_without_a_hypervisor() {
        let r = classify(&facts(false, Some(false), None, Some(false), false));
        assert_eq!(r.state, State::FirmwareOff);
        assert!(r.reason.contains("firmware") && r.reason.contains("VT-x") && r.reason.contains("AMD-V"), "{}", r.reason);
        // The feature just enabled on a host whose firmware has it off: the restart won't help.
        assert_eq!(classify(&facts(true, Some(false), None, Some(false), true)).state, State::FirmwareOff);
        // Unknown firmware isn't off.
        assert_eq!(classify(&facts(false, None, None, None, false)).state, State::FeatureOff);
    }

    #[test]
    fn a_library_with_no_hypervisor_and_nothing_pending_names_the_launch_type() {
        let r = classify(&facts(true, Some(false), None, Some(true), false));
        assert_eq!(r.state, State::FeatureOff);
        assert!(r.reason.contains("hypervisorlaunchtype"), "{}", r.reason);
    }

    #[test]
    fn a_partition_that_fails_under_a_running_hypervisor_is_not_enabled() {
        let r = classify(&facts(true, Some(true), Some(Err("WHvSetupPartition: 0x80070005".into())), None, false));
        assert_eq!(r.state, State::FeatureOff);
        assert!(r.reason.contains("0x80070005"), "{}", r.reason);
        assert_eq!(classify(&facts(true, Some(true), Some(Err("x".into())), None, true)).state, State::RestartPending);
    }

    #[test]
    fn states_have_stable_names() {
        let names: Vec<_> =
            [State::Enabled, State::RestartPending, State::FeatureOff, State::FirmwareOff].iter().map(|s| s.as_str()).collect();
        assert_eq!(names, ["enabled", "restart_pending", "feature_off", "firmware_off"]);
        assert_eq!(serde_json::to_value(State::RestartPending).expect("json"), "restart_pending");
    }
}
