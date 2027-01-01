//! The iOS backend on hosts without the simulator service: no iOS devices exist, so every device
//! method reports that clearly instead of failing to build.

use serde_json::Value;

use crate::params::str_param;

/// Why iOS devices are missing on this host.
pub const REASON: &str = "iOS simulator devices need a macOS host with Xcode";

#[derive(Default)]
pub struct Session;

impl Session {
    /// No device set is opened on this host.
    pub(crate) fn use_set(&mut self, _: Result<Option<String>, String>) {}

    /// The default set: there is no other here.
    pub(crate) fn set(&self) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// No simulator to name here.
    pub(crate) fn udid(&mut self, _: &Value) -> Result<String, String> {
        Err(REASON.to_owned())
    }
}

/// No simulator to ask here.
pub(crate) fn screen_scale(_: &mut Session, _: &Value) -> Option<f64> {
    None
}

/// No simulator here to hand camera surfaces into: a feed's readers get bytes.
#[cfg(unix)]
pub(crate) fn camera_surfaces(_udid: &str, _data_dir: &std::path::Path) -> Option<std::sync::Arc<dyn sim_camera::feed::SurfaceLink>> {
    None
}

/// No simulator to move here (#5613).
pub(crate) mod relocate {
    use serde_json::Value;

    pub(crate) fn unfinished(_: &str, _: &str) -> Result<Option<()>, String> {
        Ok(None)
    }

    pub(crate) fn call(_: &mut crate::methods::Session, _: &Value) -> Result<Value, String> {
        Err(super::REASON.to_owned())
    }
}

/// No HID input is sent on this host.
pub fn track_input() {}

/// Nothing is ever pending.
pub fn flush_input(_timeout: std::time::Duration) -> bool {
    true
}

/// No simulator to trace here.
pub(crate) fn trace_device(_: &mut Session, _: &Value) -> Result<(String, bool), String> {
    Err(REASON.to_owned())
}

/// No simulator to trace here.
pub(crate) fn trace_subject(_: &mut Session, _: &Value, _: bool) -> Result<crate::trace::Subject, String> {
    Err(REASON.to_owned())
}

/// No simulators to watch frames on.
pub(crate) fn record_frames(_: &mut Session, _: u64, _: f64, _: Option<&[String]>, _: &dyn sim_trace::frames::SeriesSink) -> usize {
    0
}

/// No simulators to select from.
pub fn selection_infos(_: &mut Session) -> Result<Vec<sim_core::device::DeviceInfo>, String> {
    Ok(Vec::new())
}

/// No simulator to read a text size of.
pub(crate) fn text_size(_: &mut Session, _: &Value) -> Option<i64> {
    None
}

/// No iOS devices to boot.
pub(crate) fn boot_many_hooked(s: &mut Session, p: &Value, _: &dyn crate::progress::BootHook) -> Result<Value, String> {
    call(s, "boot_many", p)
}

/// No goldens here, so no planned clones: [`clones_for_boot`] never makes one.
pub(crate) struct ClonePlan;

impl ClonePlan {
    pub(crate) fn names(&self) -> Vec<String> {
        Vec::new()
    }

    pub(crate) fn form_factor(&self) -> Option<sim_core::form_factor::FormFactor> {
        None
    }

    pub(crate) fn warning(&self) -> Option<&str> {
        None
    }

    pub(crate) fn cloned(&self) -> Vec<Value> {
        Vec::new()
    }

    pub(crate) fn udid_of(&self, _: &str) -> Option<String> {
        None
    }
}

/// No goldens here: `clone_from` is refused, and without it there is nothing to clone.
pub(crate) fn clones_for_boot(_: &mut Session, p: &Value) -> Result<Option<std::sync::Arc<ClonePlan>>, String> {
    match str_param(p, "clone_from") {
        Some(_) => Err(format!("cannot clone an iOS golden: {REASON}")),
        None => Ok(None),
    }
}

/// Never reached: no clones are planned here.
pub(crate) fn boot_many_cloning(s: &mut Session, p: &Value, _: &dyn crate::progress::BootHook, _: &ClonePlan) -> Result<Value, String> {
    call(s, "boot_many", p)
}

/// Never reached: no clones are made here.
pub(crate) fn discard_clones(_: &mut Session, _: &ClonePlan, _: &[String]) -> Option<String> {
    None
}

/// No goldens on this host.
pub(crate) fn golden_registry() -> sim_apple_tooling::ios_golden::Registry {
    sim_apple_tooling::ios_golden::Registry::default()
}

/// No simulator is ever parked here: nothing to continue before a method.
pub(crate) fn ensure_unparked(
    _: &mut Session,
    _: &str,
    _: &str,
    _: bool,
    _: &dyn Fn() -> Result<(), String>,
) -> Result<crate::park::Prior, String> {
    Ok(crate::park::Prior::Untouched)
}

/// Nothing to sweep: no simulator runs here.
pub(crate) fn sweep_parked(_: &crate::park::Store, _: &str) -> Result<(), String> {
    Ok(())
}

/// No simulator runs here, so none is parked.
pub(crate) fn parked_states(_: &[String]) -> std::collections::HashMap<String, (bool, Option<u64>)> {
    std::collections::HashMap::new()
}

/// Listings are empty; every other method names a device that can't exist here.
pub fn call(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "devices" | "runtimes" | "device_types" | "golden_list" => Ok(Value::Array(Vec::new())),
        "golden_ensure" => Err(format!("cannot build an iOS golden: {REASON}")),
        "create" => Err(format!("cannot create an iOS device: {REASON}")),
        "boot_many" => Err(format!("cannot boot iOS devices: {REASON}")),
        "import" => Err(format!("cannot import an iOS device: {REASON}")),
        // `simctl pbcopy` / `pbpaste` need a Mac with Xcode (#162).
        "clipboard_get" | "clipboard_set" => Err(format!("the iOS pasteboard is unsupported here: {REASON}")),
        // The device's own `defaults` and `launchctl` need a Mac with Xcode (#164).
        "locale" => Err(format!("iOS language, locale, time zone and right-to-left are unsupported here: {REASON}")),
        // `simctl addmedia` needs a Mac with Xcode (#163).
        "add_media" => Err(format!("adding photos and videos to an iOS device is unsupported here: {REASON}")),
        "add_files" => Err(format!("adding documents to an iOS device is unsupported here: {REASON}")),
        // Read like the iOS backend does: its captures are a counter's ids, and none exist here.
        "audio_capture_stop" => Err(format!("no capture `{}`", crate::params::need_str(p, "capture_id")?)),
        _ => {
            let q = str_param(p, "device").unwrap_or("booted");
            Err(format!("no device matches `{q}` ({REASON})"))
        }
    }
}

/// No iOS log streams run on this host.
pub(crate) fn stop_log_streams() {}

/// No phone has screens here.
pub(crate) fn displays_of(_: &mut Session, _: &sim_core::device::DeviceInfo) -> Option<Value> {
    None
}

/// `act`'s text edits need the simulator's HID input and accessibility helper (#2434).
pub(crate) fn act_text(_: &mut Session, _: &mut dyn crate::observe::Reader, _: &str, _: &Value) -> Result<Value, String> {
    Err(crate::observe::coded(crate::observe::code::UNSUPPORTED, REASON))
}

/// `act`'s node actions need the simulator's accessibility helper and HID input (#2429).
pub(crate) fn act_node(_: &mut Session, _: &mut dyn crate::observe::Reader, _: &str, _: &Value) -> Result<Value, String> {
    Err(crate::observe::coded(crate::observe::code::UNSUPPORTED, REASON))
}

/// `global_action` presses the simulator's Home button (#2429).
pub(crate) fn global_action(_: &mut Session, _: &str, _: &Value) -> Result<Value, String> {
    Err(crate::observe::coded(crate::observe::code::UNSUPPORTED, REASON))
}

/// `focus_navigate` asks whether the simulator is an Apple TV (#2522).
pub(crate) fn form_factor(_: &mut Session, p: &Value) -> Result<Option<sim_core::form_factor::FormFactor>, String> {
    Err(format!("no device matches `{}` ({REASON})", str_param(p, "device").unwrap_or("booted")))
}

/// `screen_reader_nav` asks the simulator whether VoiceOver runs (#673).
pub(crate) fn voiceover_runs(_: &mut Session, _: &Value) -> Result<bool, String> {
    Err(REASON.into())
}

/// `screen_reader_nav` asks whether that VoiceOver takes simee's touches (#673).
pub(crate) fn voiceover_ignores_touches(_: &mut Session, _: &Value) -> Result<Option<String>, String> {
    Err(REASON.into())
}

/// `screen_reader_nav`'s activate runs an accessibility action in the simulator (#673).
pub(crate) fn action_refusal(_: &mut Session, _: &Value) -> Result<Option<String>, String> {
    Err(REASON.into())
}

/// `rotate`'s prior is read in the simulator (#2462).
pub(crate) fn turn_now(_: &mut Session, _: &Value) -> Result<&'static str, String> {
    Err(REASON.into())
}

/// `appearance`'s prior is read in the simulator (#2463).
pub(crate) fn appearance_now(_: &mut Session, p: &Value) -> Result<&'static str, String> {
    Err(format!("no device matches `{}` ({REASON})", str_param(p, "device").unwrap_or("booted")))
}

/// A simulator's settings rows are read in the simulator (#2462).
pub(crate) fn row_now(_: &mut Session, _: &Value, _: &str, _: &str) -> Result<Option<String>, String> {
    Err(REASON.into())
}

/// A simulator's settings rows are written in the simulator (#2462).
pub(crate) fn put_row(_: &mut Session, _: &Value, _: &str, _: &str, _: Option<&str>) -> Result<(), String> {
    Err(REASON.into())
}
