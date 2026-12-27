//! What an app used that an Android device only stands in for or lacks (`stand_ins`, #5473), read
//! from the lines the device's log already holds: Google Play services or a Play Store the image
//! doesn't have, a system service it doesn't run, a camera with no lens behind it.
//!
//! Each signal is one log line whose text is in the source of what prints it:
//!
//! - `GooglePlayServicesUtil: <package> requires the Google Play Store, but it is missing.`,
//!   `<package> requires Google Play services, but they are missing.` (or `they're missing when
//!   getting application info.`): the string constants of play-services-basement 18.0.0 to 18.4.0,
//!   the library inside the app. 16.0.1 prints `Google Play services is missing.` and `Google Play
//!   Store is missing.`, which name no app, as 18.x still does in one place.
//! - `SystemServiceRegistry: No service published for: <name>`: AOSP's `onServiceNotFound` (read at
//!   Android 9, 12, 14 and 16) logs it at `W` in an app's process (uid 10000 and up) and as a
//!   `wtf` with a stack in the system's own. Only the `W` is an app's: every boot of an API 36
//!   image has the others (`face`, `jobscheduler`, `ethernet`).
//! - `CameraService: CameraService::connect call (PID <pid> "<package>", camera ID <id>)`: AOSP's
//!   `CameraService.cpp` at the same four versions.
//!
//! A line that names no app is its process's, by the `ActivityManager: Start proc` line before it.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::logcat::parse_line;

/// The tags [`find`] reads: all a log read needs to keep, at `I` and up.
pub const TAGS: [&str; 4] = [STARTS, PLAY, SERVICES, CAMERA];

const STARTS: &str = "ActivityManager";
const PLAY: &str = "GooglePlayServicesUtil";
const SERVICES: &str = "SystemServiceRegistry";
const CAMERA: &str = "CameraService";

/// Why `stand_ins` isn't on iOS.
pub const IOS_UNSUPPORTED_WHY: &str = "an iOS simulator leaves a feature out through what a framework answers inside the app's own process \
     (AVFoundation lists no camera, for one), CoreSimulator has no I/O port that reports the call, and simee knows of no line in the \
     device's log that names the app and what it asked for";

/// The first use of a feature by an app since the log begins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandIn {
    /// The app's package.
    pub app: String,
    pub feature: String,
    /// What the device does instead.
    pub instead: &'static str,
    /// The log line that shows it.
    pub evidence: String,
    /// When, in the guest's zone: `MM-DD HH:MM:SS.mmm` as logcat prints it, with the year in front
    /// once [`date`] was given the guest's day.
    pub at: String,
}

impl StandIn {
    pub fn to_json(&self) -> Value {
        json!({"app": self.app, "feature": self.feature, "instead": self.instead, "evidence": self.evidence, "at": self.at})
    }

    /// The header a crash report of the app repeats it as: `Stand-in: <feature>: <instead> (<at>)`.
    pub fn header(&self) -> String {
        format!("Stand-in: {}: {} ({})", self.feature, self.instead, self.at)
    }

    /// Whether it was used no later than `time` (`YYYY-MM-DD HH:MM:SS[.mmm]`, a DropBox entry's), to
    /// the second. One with no year ([`date`]) is never known to be.
    pub fn is_before(&self, time: &str) -> bool {
        const SECOND: usize = "YYYY-MM-DD HH:MM:SS".len();
        match (self.at.get(..SECOND), time.get(..SECOND)) {
            (Some(at), Some(time)) => at.as_bytes()[4] == b'-' && at <= time,
            _ => false,
        }
    }
}

/// What a line says: the feature, what the device does instead, and the app when it names one.
struct Signal<'a> {
    app: Option<&'a str>,
    feature: String,
    instead: &'static str,
}

const PLAY_SERVICES: &str = "Google Play services";
const NO_SERVICES: &str = "the image has no Google Play services, so the app's library reports them as missing";
const NO_STORE: &str = "the image has no Google Play Store, so the app's library reports Google Play services as unusable";
const NO_SERVICE: &str = "the device doesn't run this system service, so getSystemService answers null";
const NO_LENS: &str =
    "the device has no lens: its frames are a picture made on the host (a drawn scene, a test pattern or a linked source)";

/// The signal `message` of `tag` at `priority` is. `emulated`: the device is an emulator, whose
/// camera is a stand-in; a phone's is not.
fn signal<'a>(priority: char, tag: &str, message: &'a str, emulated: bool) -> Option<Signal<'a>> {
    match tag {
        PLAY => {
            let (app, rest) = message.split_once(" requires ").map_or((None, message), |(app, rest)| (Some(app), rest));
            let instead = if rest.starts_with("the Google Play Store, but it is missing") || rest == "Google Play Store is missing." {
                NO_STORE
            } else if rest.starts_with("Google Play services, but they are missing")
                || rest.starts_with("Google Play services, but they're missing")
                || rest == "Google Play services is missing."
            {
                NO_SERVICES
            } else {
                return None;
            };
            Some(Signal { app, feature: PLAY_SERVICES.to_owned(), instead })
        }
        SERVICES if priority == 'W' => {
            let name = message.strip_prefix("No service published for: ")?.trim();
            (!name.is_empty()).then(|| Signal { app: None, feature: format!("system service `{name}`"), instead: NO_SERVICE })
        }
        CAMERA if emulated => {
            let app = message.strip_prefix("CameraService::connect call (PID ")?.split('"').nth(1)?;
            Some(Signal { app: Some(app), feature: "camera".to_owned(), instead: NO_LENS })
        }
        _ => None,
    }
}

/// Whether `name` reads as a package: the service names some callers by other text.
fn is_package(name: &str) -> bool {
    name.contains('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_'))
}

/// The pid and package of a `Start proc <pid>:<process>/<uid> for <what> {<package>/<class>}`
/// message: the component's package when it names one (`android.process.media` is no package), else
/// the process name up to its `:`.
fn started(message: &str) -> Option<(u32, &str)> {
    let (pid, rest) = message.strip_prefix("Start proc ")?.split_once(':')?;
    let component = rest.split_once('{').and_then(|(_, c)| c.split_once('/')).map(|(package, _)| package);
    let process = || rest.split(['/', ':']).next().unwrap_or_default();
    let package = component.filter(|p| is_package(p)).unwrap_or_else(process);
    is_package(package).then_some((pid.parse().ok()?, package))
}

/// A `threadtime` line's `<date> <time>` and pid.
fn stamp(line: &str) -> Option<(String, u32)> {
    let mut words = line.split_whitespace();
    let (date, time, pid) = (words.next()?, words.next()?, words.next()?);
    Some((format!("{date} {time}"), pid.parse().ok()?))
}

/// The stand-ins `lines` (`logcat -v threadtime`, oldest first) show: one per app and feature, the
/// first line that shows it. `running` names the app of a process whose start the log no longer
/// holds; it is asked only for such a pid. A line whose app neither can name is left out.
pub fn find<'a>(lines: impl IntoIterator<Item = &'a str>, emulated: bool, mut running: impl FnMut(u32) -> Option<String>) -> Vec<StandIn> {
    let mut apps: HashMap<u32, String> = HashMap::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut out = Vec::new();
    for line in lines {
        let Some((priority, tag, message)) = parse_line(line) else { continue };
        if tag == STARTS {
            if let Some((pid, package)) = started(message) {
                apps.insert(pid, package.to_owned());
            }
            continue;
        }
        let Some(signal) = signal(priority, tag, message, emulated) else { continue };
        let Some((at, pid)) = stamp(line) else { continue };
        let app = match signal.app {
            Some(app) => Some(app.to_owned()).filter(|a| is_package(a)),
            None => apps.get(&pid).cloned().or_else(|| running(pid)),
        };
        let Some(app) = app else { continue };
        if seen.insert((app.clone(), signal.feature.clone())) {
            out.push(StandIn { app, feature: signal.feature, instead: signal.instead, evidence: line.trim_end().to_owned(), at });
        }
    }
    out
}

/// Puts the year in front of each time, given the guest's own day `today` (`YYYY-MM-DD`): logcat
/// prints none, and a day later in the year than today was last year's. Anything else in `today`
/// changes nothing.
pub fn date(found: &mut [StandIn], today: &str) {
    let today = today.trim();
    let Some((year, day)) = today.split_once('-').filter(|(y, d)| y.len() == 4 && d.len() == 5 && d.as_bytes()[2] == b'-') else { return };
    let Ok(year) = year.parse::<u32>() else { return };
    for s in found {
        let last = s.at.get(..day.len()).is_some_and(|d| d > day);
        s.at = format!("{:04}-{}", if last { year.saturating_sub(1) } else { year }, s.at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// API 36's own lines for a boot and an app's start, from an emulator's log.
    const BOOT: &str = "\
--------- beginning of main
12-26 21:50:00.274   640   729 E SystemServiceRegistry: No service published for: jobscheduler
12-26 21:50:00.274   640   729 E SystemServiceRegistry: android.os.ServiceManager$ServiceNotFoundException: No service published for: jobscheduler
12-26 21:50:00.274   640   729 E SystemServiceRegistry: \tat android.os.ServiceManager.getServiceOrThrow(ServiceManager.java:203)
12-26 21:50:00.281   640   729 E SystemServiceRegistry: Manager wrapper not available: jobscheduler
12-26 21:50:03.482   640   640 E SystemServiceRegistry: No service published for: face
12-26 21:50:04.042   640   671 I ActivityManager: Start proc 1112:com.android.networkstack.process/1073 for service {com.android.networkstack/com.android.server.NetworkStackService}
12-26 21:50:04.313  1112  1112 E SystemServiceRegistry: No service published for: ethernet
12-26 21:49:56.902   578   578 I CameraService: CameraService started (pid=578)
12-26 21:49:56.939   578   578 I CameraService: onDeviceStatusChanged: Status changed for cameraId=10, newStatus=1
12-26 21:50:47.865   640   671 I ActivityManager: Start proc 2414:com.example.app/u0a150 for next-top-activity {com.example.app/com.example.app.MainActivity}
12-26 21:50:48.100  2414  2414 I ExampleApp: onCreate";

    fn none(pid: u32) -> Option<String> {
        panic!("asked for pid {pid}")
    }

    fn with(more: &str) -> Vec<StandIn> {
        find(BOOT.lines().chain(more.lines()), true, none)
    }

    #[test]
    fn a_boot_and_an_ordinary_app_get_nothing() {
        assert_eq!(with(""), []);
    }

    #[test]
    fn an_app_that_asks_for_play_services_gets_one_entry_however_often_it_asks() {
        let got = with(
            "12-26 21:50:49.000  2414  2440 W GooglePlayServicesUtil: com.example.app requires the Google Play Store, but it is missing.\n\
             12-26 21:50:50.000  2414  2440 W GooglePlayServicesUtil: com.example.app requires the Google Play Store, but it is missing.\n\
             12-26 21:50:51.000  2414  2414 W GooglePlayServicesUtil: com.example.app requires Google Play services, but they are missing.",
        );
        assert_eq!(
            got,
            [StandIn {
                app: "com.example.app".into(),
                feature: "Google Play services".into(),
                instead: NO_STORE,
                evidence: "12-26 21:50:49.000  2414  2440 W GooglePlayServicesUtil: com.example.app requires the Google Play Store, but it is missing.".into(),
                at: "12-26 21:50:49.000".into(),
            }]
        );
        for says in [
            "com.example.app requires Google Play services, but they are missing.",
            "com.example.app requires Google Play services, but they're missing when getting application info.",
            "Google Play services is missing.",
        ] {
            let got = with(&format!("12-26 21:50:49.000  2414  2440 W GooglePlayServicesUtil: {says}"));
            assert_eq!((got.len(), got[0].app.as_str(), got[0].instead), (1, "com.example.app", NO_SERVICES), "{says}");
        }
        // The library's other complaints are about the app's own setup or an old version.
        for says in [
            "Google Play services out of date.  Requires 12451000 but found 11",
            "com.example.app requires Google Play services, but their signature is invalid.",
        ] {
            assert_eq!(with(&format!("12-26 21:50:49.000  2414  2440 W GooglePlayServicesUtil: {says}")), [], "{says}");
        }
    }

    #[test]
    fn a_missing_system_service_is_the_apps_own() {
        let got = with(
            "12-26 21:50:49.000  2414  2414 W SystemServiceRegistry: No service published for: face\n\
             12-26 21:50:49.100  2414  2414 W SystemServiceRegistry: No service published for: face\n\
             12-26 21:50:49.200  2414  2414 W SystemServiceRegistry: No service published for: ethernet\n\
             12-26 21:50:49.300   640   671 I ActivityManager: Start proc 2500:com.example.other:sync/u0a151 for added application com.example.other\n\
             12-26 21:50:49.400  2500  2500 W SystemServiceRegistry: No service published for: face",
        );
        let got: Vec<(&str, &str)> = got.iter().map(|s| (s.app.as_str(), s.feature.as_str())).collect();
        assert_eq!(
            got,
            [
                ("com.example.app", "system service `face`"),
                ("com.example.app", "system service `ethernet`"),
                ("com.example.other", "system service `face`"),
            ]
        );
    }

    #[test]
    fn a_process_whose_start_is_gone_is_named_by_the_running_ones_or_left_out() {
        let line = "12-26 21:50:49.000  2414  2414 W SystemServiceRegistry: No service published for: face\n\
                    12-26 21:50:49.000  2415  2415 W SystemServiceRegistry: No service published for: face";
        let got = find(line.lines(), true, |pid| (pid == 2414).then(|| "com.example.app".to_owned()));
        assert_eq!(got.iter().map(|s| s.app.as_str()).collect::<Vec<_>>(), ["com.example.app"]);
    }

    #[test]
    fn a_pid_used_again_is_the_newer_process() {
        let got = with(
            "12-26 21:51:00.000   640   671 I ActivityManager: Start proc 2414:android.process.media/u0a63 for content provider {com.example.provider/com.example.provider.Media}\n\
             12-26 21:51:01.000  2414  2414 W SystemServiceRegistry: No service published for: face",
        );
        assert_eq!(got.iter().map(|s| s.app.as_str()).collect::<Vec<_>>(), ["com.example.provider"]);
    }

    #[test]
    fn an_emulators_camera_is_a_stand_in_and_a_phones_is_not() {
        let line = "12-26 21:51:00.000   578  1600 I CameraService: CameraService::connect call (PID 2414 \"com.example.app\", camera ID 10) and Camera API version 2";
        // Android 9's wording.
        let old = "12-26 21:51:02.000   578  1600 I CameraService: CameraService::connect call (PID 2414 \"com.example.app\", camera ID 0) for HAL version default and Camera API version 2";
        let got = find([line, old], true, none);
        assert_eq!((got.len(), got[0].app.as_str(), got[0].feature.as_str(), got[0].instead), (1, "com.example.app", "camera", NO_LENS));
        assert_eq!(find([old], true, none).len(), 1);
        assert_eq!(find([line], false, none), []);
        assert_eq!(find([&*line.replace("com.example.app", "client PID 7")], true, none), []);
    }

    #[test]
    fn a_time_gets_the_guests_year_and_compares_with_the_time_of_a_crash() {
        let line = |at: &str| {
            format!("{at}  2414  2414 W GooglePlayServicesUtil: com.example.app requires Google Play services, but they are missing.")
        };
        let at = |at: &str, today: &str| {
            let mut got = find([&*line(at)], true, none);
            date(&mut got, today);
            got.remove(0)
        };
        let s = at("12-26 21:50:49.000", "2026-12-26\n");
        assert_eq!(s.at, "2026-12-26 21:50:49.000");
        assert_eq!(s.header(), format!("Stand-in: Google Play services: {NO_SERVICES} (2026-12-26 21:50:49.000)"));
        assert!(s.is_before("2026-12-26 21:50:49") && s.is_before("2026-12-27 00:00:00.123") && !s.is_before("2026-12-26 21:50:48"));
        // Read in January: December was last year.
        assert_eq!(at("12-31 23:59:00.000", "2027-01-01").at, "2026-12-31 23:59:00.000");
        for odd in ["", "1000000", "Sat Dec 26", "2026-12-2", "1234567-89"] {
            let s = at("12-26 21:50:49.000", odd);
            assert_eq!(s.at, "12-26 21:50:49.000", "{odd}");
            assert!(!s.is_before("2026-12-26 21:50:49"), "{odd}");
        }
    }
}
