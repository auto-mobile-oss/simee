//! CarPlay on an iPhone simulator: the car display's configuration and which runtimes show it.
//!
//! CarPlay isn't a device type. The iPhone simulator's external (TVOut) screen becomes the car
//! display when the device's `extended_display.plist` asks for it ("StarkConfig") and the screen's
//! mode is set with CarPlay properties; touches then go to a CarPlay HID service.

/// The car display Simulator.app attaches by default: 800×480 at scale 2, touch only.
pub const WIDTH: u32 = 800;
pub const HEIGHT: u32 = 480;
pub const SCALE: f64 = 2.0;

/// The StarkConfig file, relative to the device's data directory. It can outlive a reboot (seen on
/// iOS 26.5, #831), so detaching writes `{stark: 0}`; the guest re-reads it whenever the TVOut
/// screen's mode changes.
pub const CONFIG_PATH: &str = "Library/Application Support/Simulator/extended_display.plist";

/// The StarkConfig plist (XML) that turns the car display on at `size` (width, height), or off.
pub fn config_plist(size: Option<(u32, u32)>) -> String {
    let body = if let Some((width, height)) = size {
        format!(
            "\t<key>hasBackButton</key>\n\t<false/>\n\t<key>hasHomeButton</key>\n\t<false/>\n\t<key>hasTouchScreen</key>\n\t<true/>\n\
             \t<key>hasTouchScreenLofi</key>\n\t<false/>\n\t<key>hasWheel</key>\n\t<false/>\n\t<key>hasWheelBump</key>\n\t<false/>\n\
             \t<key>height</key>\n\t<integer>{height}</integer>\n\t<key>protocols</key>\n\t<array/>\n\t<key>scale</key>\n\t<real>{SCALE:.1}</real>\n\
             \t<key>stark</key>\n\t<true/>\n\t<key>width</key>\n\t<integer>{width}</integer>\n"
        )
    } else {
        "\t<key>stark</key>\n\t<integer>0</integer>\n".to_owned()
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n{body}</dict>\n</plist>\n"
    )
}

/// The car display an iOS 27 runtime gets: TVOut's one fixed mode. iOS 27's TVOut refuses 800×480
/// (`Unsupported Mode: 800x480@60hz`, #831).
pub const IOS27_WIDTH: u32 = 720;

/// The launchd job of the app that draws the car display (CarPlay.app).
pub const CARPLAY_APP_JOB: &str = "com.apple.CarPlayApp";

/// What `launchctl print system/com.apple.CarPlayApp` says about the job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppJob {
    /// The job has a running process (`state = running`).
    pub running: bool,
    /// That process's pid (`pid = N`), if any.
    pub pid: Option<u32>,
}

/// Reads the job's state from `launchctl print` output. A job launchd doesn't know prints nothing
/// useful and reads as not running.
pub fn app_job(print: &str) -> AppJob {
    let field = |key: &str| print.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix(" = ")).map(str::trim);
    AppJob { running: field("state") == Some("running"), pid: field("pid").and_then(|p| p.parse().ok()) }
}

impl AppJob {
    /// Whether the process that was `before` (a running job's pid) has been stopped: the job isn't
    /// running, or launchd already started another process in its place (CarPlayApp is kept alive
    /// while CarPlay is enabled, so a kill is followed by a new pid, not a stopped job).
    pub fn replaced(&self, before: Option<u32>) -> bool {
        !self.running || (before.is_some() && self.pid != before)
    }
}

/// The file name of the CarPlayApp shim's dylib as simee inserts it.
pub const SHIM_NAME: &str = "libsimee-carplay.dylib";

/// How simee attaches CarPlay on one runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The TVOut mode's size in pixels, which is also the StarkConfig's.
    pub width: u32,
    pub height: u32,
    /// Whether CarPlayApp needs the shim that adds `-[CARSession appearancePreference]`: iOS 27's
    /// CarPlayApp calls it, its CarKit lacks it, and it crashes on every connect (an Apple bug,
    /// #831). The shim adds the method only where the class lacks it.
    pub shim: bool,
}

/// How an iPhone on this runtime (`com.apple.CoreSimulator.SimRuntime.iOS-26-5`) shows CarPlay:
/// iOS 26 and earlier at 800×480 as Simulator.app did; iOS 27 and later at TVOut's 720×480 with
/// the CarPlayApp shim.
pub fn plan(runtime_id: &str) -> Result<Plan, String> {
    let name = runtime_id.rsplit('.').next().unwrap_or(runtime_id);
    let version = name.strip_prefix("iOS-").ok_or_else(|| format!("CarPlay needs an iOS runtime; `{runtime_id}` isn't one"))?;
    let major: u32 =
        version.split('-').next().and_then(|m| m.parse().ok()).ok_or_else(|| format!("can't read the iOS version of `{runtime_id}`"))?;
    Ok(if major >= 27 {
        Plan { width: IOS27_WIDTH, height: HEIGHT, shim: true }
    } else {
        Plan { width: WIDTH, height: HEIGHT, shim: false }
    })
}

/// How simee attaches CarPlay to `device`: an iPhone's (or an iPhone Duo's) [`plan`]. Any other
/// form factor is refused first, before anything about its runtime: an iPad on iOS 27 hears that
/// CarPlay needs an iPhone, not about the shim its runtime would need.
pub fn device_plan(device: &crate::device::DeviceInfo) -> Result<Plan, String> {
    use crate::form_factor::FormFactor;
    if !matches!(device.form_factor, Some(FormFactor::Phone | FormFactor::Foldable)) {
        return Err(format!("CarPlay attaches to an iPhone; {} is {}", device.name, device.label()));
    }
    plan(&device.runtime_id)
}

/// Whether an iPhone on this runtime can show CarPlay: any iOS runtime ([`plan`]).
pub fn runtime_supports(runtime_id: &str) -> Result<(), String> {
    plan(runtime_id).map(|_| ())
}

/// What CoreSimulatorBridge (the device's side of `-[SimDevice enableCarPlay:error:]`) answered
/// a refused switch with. The bridge keeps a bare session count: each `enableCarPlay:YES` adds one
/// and each `NO` takes one away, kept even when it goes below zero; at 1 it starts the CarPlay
/// session, at 0 it ends it, and below 0 it refuses with "CarPlay invalid session count: N after
/// requested state: …". Nothing reads the count, so an `off` with CarPlay already off used to
/// leave it at -1 and every later `on` refused (it only climbs back one step per call).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionRefusal {
    /// The count is now this, below zero.
    Negative(i64),
    /// The count reached 0 with no session to end ("controller already inactive").
    AlreadyInactive,
    /// Anything else: a real failure.
    Other,
}

/// Reads the bridge's refusal out of an error message (the service's description with the
/// bridge's reason in it).
pub fn session_refusal(message: &str) -> SessionRefusal {
    const COUNT: &str = "invalid session count: ";
    if let Some(rest) = message.find(COUNT).map(|i| &message[i + COUNT.len()..]) {
        let digits: String =
            rest.chars().enumerate().take_while(|&(i, c)| c.is_ascii_digit() || (i == 0 && c == '-')).map(|(_, c)| c).collect();
        if let Ok(n) = digits.parse::<i64>()
            && n < 0
        {
            return SessionRefusal::Negative(n);
        }
    }
    if message.contains("already inactive") {
        return SessionRefusal::AlreadyInactive;
    }
    SessionRefusal::Other
}

/// The most switches [`set_session`] sends in one call: far more than repeated `on`s or a broken
/// count leave behind.
pub const SESSION_MAX_STEPS: usize = 256;

/// Turns the bridge's CarPlay session on or off through `switch` (one `enableCarPlay:` call, its
/// error as a message), whatever the count was ([`SessionRefusal`]):
///
/// - `on` switches on until the bridge accepts, climbing back from a count below zero (each
///   refused step still adds one). Over a session already on it is accepted at once and starts
///   nothing new.
/// - `off` switches off until the bridge says the count went below zero, then puts it back at 0,
///   so CarPlay ends however many `on`s came before, and an `off` with CarPlay already off is a
///   no-op that succeeds.
pub fn set_session(on: bool, mut switch: impl FnMut(bool) -> Result<(), String>) -> Result<(), String> {
    let mut steps = 0;
    let mut step = |to: bool| {
        steps += 1;
        if steps > SESSION_MAX_STEPS {
            return Err(format!("the CarPlay session count didn't settle in {SESSION_MAX_STEPS} switches"));
        }
        Ok(switch(to).err())
    };
    if on {
        loop {
            match step(true)? {
                None => return Ok(()),
                Some(m) => match session_refusal(&m) {
                    SessionRefusal::Negative(_) | SessionRefusal::AlreadyInactive => continue,
                    SessionRefusal::Other => return Err(m),
                },
            }
        }
    }
    let below = loop {
        match step(false)? {
            None => continue,
            Some(m) => match session_refusal(&m) {
                SessionRefusal::Negative(n) => break n,
                SessionRefusal::AlreadyInactive => return Ok(()),
                SessionRefusal::Other => return Err(m),
            },
        }
    };
    // Back up to 0: each step adds one, refused until it gets there.
    for _ in below..0 {
        if let Some(m) = step(true)?
            && session_refusal(&m) == SessionRefusal::Other
        {
            return Err(m);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bridge's session switch as CoreSimulatorBridge implements it (iOS 26.5 and 27.2).
    struct Bridge {
        count: i64,
        session: bool,
        calls: usize,
    }

    impl Bridge {
        fn new(count: i64) -> Self {
            Bridge { count, session: count >= 1, calls: 0 }
        }

        fn switch(&mut self, on: bool) -> Result<(), String> {
            self.calls += 1;
            self.count += if on { 1 } else { -1 };
            let state = if on { "active" } else { "inactive" };
            if self.count >= 1 {
                self.session = true;
                Ok(())
            } else if self.count < 0 {
                Err(format!(
                    "Simulator device failed to {} CarPlay. (CarPlay invalid session count: {} after requested state: {state})",
                    if on { "enable" } else { "disable" },
                    self.count
                ))
            } else if self.session {
                self.session = false;
                Ok(())
            } else {
                Err("Simulator device failed. (CarPlayServices controller already inactive when inactive state requested.)".into())
            }
        }
    }

    #[test]
    fn refusals_are_read_from_the_bridge_messages() {
        let m = "Simulator device failed to enable CarPlay. (CarPlay invalid session count: -2 after requested state: active)";
        assert_eq!(session_refusal(m), SessionRefusal::Negative(-2));
        assert_eq!(
            session_refusal("CarPlayServices controller already inactive when inactive state requested."),
            SessionRefusal::AlreadyInactive
        );
        assert_eq!(session_refusal("CarPlay invalid session count: 3 after requested state: active"), SessionRefusal::Other);
        assert_eq!(session_refusal("Unable to lookup in current state: Shutdown"), SessionRefusal::Other);
    }

    #[test]
    fn off_when_off_succeeds_and_leaves_the_count_at_zero() {
        let mut b = Bridge::new(0);
        for _ in 0..3 {
            assert_eq!(set_session(false, |on| b.switch(on)), Ok(()));
            assert_eq!((b.count, b.session), (0, false));
        }
        assert_eq!(set_session(true, |on| b.switch(on)), Ok(()));
        assert_eq!((b.count, b.session), (1, true));
    }

    #[test]
    fn on_then_off_ends_the_session_however_many_ons_came_first() {
        let mut b = Bridge::new(0);
        for _ in 0..3 {
            assert_eq!(set_session(true, |on| b.switch(on)), Ok(()));
            assert!(b.session);
        }
        assert_eq!(set_session(false, |on| b.switch(on)), Ok(()));
        assert_eq!((b.count, b.session), (0, false));
    }

    #[test]
    fn a_count_left_below_zero_recovers() {
        // What two `off`s before this fix left behind, and the `on` that then failed for good.
        let mut b = Bridge::new(-2);
        assert_eq!(set_session(true, |on| b.switch(on)), Ok(()));
        assert_eq!((b.count, b.session), (1, true));
        let mut b = Bridge::new(-5);
        assert_eq!(set_session(false, |on| b.switch(on)), Ok(()));
        assert_eq!((b.count, b.session), (0, false));
    }

    #[test]
    fn other_failures_are_returned_and_a_runaway_count_stops() {
        assert_eq!(
            set_session(true, |_| Err("Unable to lookup in current state: Shutdown".into())),
            Err("Unable to lookup in current state: Shutdown".into())
        );
        assert_eq!(set_session(false, |_| Err("boom".into())), Err("boom".into()));
        let mut calls = 0;
        let stuck = set_session(false, |_| {
            calls += 1;
            Ok(())
        });
        assert!(stuck.is_err_and(|e| e.contains("didn't settle")));
        assert_eq!(calls, SESSION_MAX_STEPS);
    }

    #[test]
    fn config_turns_the_car_display_on_and_off() {
        let on = config_plist(Some((WIDTH, HEIGHT)));
        assert!(on.starts_with("<?xml"));
        assert!(on.contains("<key>stark</key>\n\t<true/>"));
        assert!(on.contains("<key>width</key>\n\t<integer>800</integer>"));
        assert!(on.contains("<key>height</key>\n\t<integer>480</integer>"));
        assert!(on.contains("<key>scale</key>\n\t<real>2.0</real>"));
        assert!(on.contains("<key>hasTouchScreen</key>\n\t<true/>"));
        assert!(on.contains("<key>protocols</key>\n\t<array/>"));
        let off = config_plist(None);
        assert!(config_plist(Some((720, 480))).contains("<key>width</key>\n\t<integer>720</integer>"));
        assert!(off.contains("<key>stark</key>\n\t<integer>0</integer>") && !off.contains("width"));
        // Keys of a plist dict are written sorted, as PropertyListSerialization does.
        let keys: Vec<&str> = on.lines().filter_map(|l| l.trim().strip_prefix("<key>")?.strip_suffix("</key>")).collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        assert_eq!(keys, sorted);
    }

    #[test]
    fn the_job_state_and_pid_are_read_from_launchctl_print() {
        let running = "system/com.apple.CarPlayApp = {\n\tstate = running\n\tpid = 92428\n\tjob state = running\n}\n";
        assert_eq!(app_job(running), AppJob { running: true, pid: Some(92428) });
        let stopped = "system/com.apple.CarPlayApp = {\n\tstate = not running\n\tjob state = exited\n}\n";
        assert_eq!(app_job(stopped), AppJob { running: false, pid: None });
        assert_eq!(app_job(""), AppJob { running: false, pid: None });
        // `job state = running` alone isn't the process's state.
        assert!(!app_job("\tjob state = running\n").running);
        assert!(app_job(running).replaced(Some(1)) && !app_job(running).replaced(Some(92428)));
        assert!(!app_job(running).replaced(None));
        assert!(app_job(stopped).replaced(Some(1)) && app_job(stopped).replaced(None));
    }

    #[test]
    fn ios_27_gets_tvouts_mode_and_the_shim() {
        let rt = "com.apple.CoreSimulator.SimRuntime.";
        let plain = Plan { width: 800, height: 480, shim: false };
        assert_eq!(plan(&format!("{rt}iOS-26-5")), Ok(plain));
        assert_eq!(plan(&format!("{rt}iOS-18-6")), Ok(plain));
        let shimmed = Plan { width: 720, height: 480, shim: true };
        assert_eq!(plan(&format!("{rt}iOS-27-0")), Ok(shimmed));
        assert_eq!(plan(&format!("{rt}iOS-27-2-iPhone19-4")), Ok(shimmed));
        assert_eq!(runtime_supports(&format!("{rt}iOS-27-2")), Ok(()));
        assert!(plan(&format!("{rt}watchOS-26-0")).expect_err("watch").contains("needs an iOS runtime"));
        assert!(plan(&format!("{rt}iOS-x")).is_err());
    }

    #[test]
    fn only_an_iphone_gets_a_plan_whatever_its_runtime() {
        use crate::device::{DeviceInfo, DeviceState};
        use crate::form_factor::FormFactor;
        use crate::platform::{AppleOs, Platform, SubPlatform};
        let device = |name: &str, form_factor, sub_platform| DeviceInfo {
            udid: "U".into(),
            name: name.into(),
            state: DeviceState::Booted,
            runtime_id: "com.apple.CoreSimulator.SimRuntime.iOS-27-2".into(),
            device_type_id: String::new(),
            available: true,
            platform: Platform::Ios,
            form_factor,
            sub_platform,
            runner: None,
            physical: false,
        };
        let ipad = device("iPad mini", Some(FormFactor::Tablet), Some(SubPlatform::Apple(AppleOs::IpadOs)));
        let e = device_plan(&ipad).expect_err("an iPad");
        assert!(e.starts_with("CarPlay attaches to an iPhone; iPad mini is "), "{e}");
        assert!(device_plan(&device("?", None, None)).expect_err("unknown").contains("attaches to an iPhone"));
        let iphone = device("iPhone 17 Pro", Some(FormFactor::Phone), Some(SubPlatform::Apple(AppleOs::Ios)));
        assert_eq!(device_plan(&iphone), Ok(Plan { width: 720, height: 480, shim: true }));
        let duo = device("iPhone Duo", Some(FormFactor::Foldable), Some(SubPlatform::Apple(AppleOs::Ios)));
        assert!(device_plan(&duo).is_ok());
    }
}
