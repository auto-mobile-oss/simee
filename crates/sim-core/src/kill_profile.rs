//! Background-kill profiles (#2514): what phone makers' battery managers do to an app, reproduced on
//! a stock Android device as a list of steps. The recipes and their evidence are AutoMobile's
//! (`features/utility/KillProfiles.ts`), whose ids they keep, plus simee's own `doze-restricted`.
//! A profile reproduces what the app sees, not the firmware or the trigger behind it. No I/O:
//! `sim-api`'s `android_fault.rs` and `kill_profile.rs` run the steps.

use crate::fault::{Argv, Kind};

/// Where the shell user can't tell which app is in front: a step's Settings screen.
pub const SETTINGS: &str = "android.settings.SETTINGS";

/// One step of a profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// One of `fault`'s kinds on the app, with its value (a standby bucket's name).
    Fault(Kind, Option<&'static str>),
    /// The device on battery.
    Unplug,
    /// An app op's mode, on the app's uid or its package.
    AppOp { op: &'static str, mode: &'static str, uid: bool },
    /// Every runtime permission the app holds, or `POST_NOTIFICATIONS` alone.
    Revoke { notifications_only: bool },
    /// Another app (Settings) in front.
    OtherApp,
    /// The screen off, and this many seconds waited.
    ScreenOff { seconds: u64 },
    /// Whether the app would hear a boot; nothing is sent.
    BootReceivers,
    /// Home pressed: the app in the background.
    Home,
    /// `am force-stop`.
    ForceStop,
}

impl Act {
    pub fn name(self) -> &'static str {
        match self {
            Act::Fault(kind, _) => kind.name(),
            Act::Unplug => "battery_unplug",
            Act::AppOp { .. } => "app_op",
            Act::Revoke { notifications_only: true } => "notifications_revoke",
            Act::Revoke { notifications_only: false } => "permissions_revoke",
            Act::OtherApp => "other_app",
            Act::ScreenOff { .. } => "screen_off",
            Act::BootReceivers => "boot_receivers",
            Act::Home => "home",
            Act::ForceStop => "force_stop",
        }
    }

    /// Whether there is something to put back.
    pub fn lasting(self) -> bool {
        match self {
            Act::Fault(kind, _) => kind.lasting(),
            Act::Unplug | Act::AppOp { .. } | Act::Revoke { .. } | Act::ScreenOff { .. } => true,
            Act::OtherApp | Act::BootReceivers | Act::Home | Act::ForceStop => false,
        }
    }

    /// Whether the app's processes end: `pm revoke` ends them too.
    fn ends_app(self) -> bool {
        matches!(self, Act::Fault(Kind::Kill | Kind::Hibernate, _) | Act::Revoke { .. } | Act::ForceStop)
    }
}

/// How well a recipe is grounded, strongest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evidence {
    /// The vendor, or Android's own documentation, says so.
    Vendor,
    /// Android's compatibility definition.
    Cdd,
    /// From community reports.
    Inferred,
}

impl Evidence {
    pub fn as_str(self) -> &'static str {
        match self {
            Evidence::Vendor => "vendor_documented",
            Evidence::Cdd => "cdd_derived",
            Evidence::Inferred => "inferred",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Profile {
    pub id: &'static str,
    pub description: &'static str,
    /// What the recipe leaves out of the vendor's behavior.
    pub gaps: &'static str,
    pub evidence: Evidence,
    pub source: Option<&'static str>,
    pub steps: &'static [Act],
}

const RESTRICTED: Act = Act::Fault(Kind::StandbyBucket, Some("restricted"));
const RARE: Act = Act::Fault(Kind::StandbyBucket, Some("rare"));
const HIBERNATE: Act = Act::Fault(Kind::Hibernate, None);
const DOZE: Act = Act::Fault(Kind::Doze, None);
const KILL: Act = Act::Fault(Kind::Kill, None);
const NO_BACKGROUND: Act = Act::AppOp { op: "RUN_ANY_IN_BACKGROUND", mode: "ignore", uid: false };
const NO_WAKE_LOCK: Act = Act::AppOp { op: "WAKE_LOCK", mode: "ignore", uid: false };
const NO_EXACT_ALARM: Act = Act::AppOp { op: "SCHEDULE_EXACT_ALARM", mode: "deny", uid: true };

const SAMSUNG: Option<&str> = Some("https://developer.samsung.com/mobile/app-management.html");
const TEST_POWER: Option<&str> = Some("https://developer.android.com/topic/performance/power/test-power");
const DONT_KILL: Option<&str> = Some("https://dontkillmyapp.com/");
const STOP_GAPS: &str = "a force-stop and no background work until it is undone; the vendor's trigger and its exemptions are left out";

pub const PROFILES: &[Profile] = &[
    Profile {
        id: "samsung-sleeping",
        description: "Samsung 'Sleeping apps': on battery, the app in the restricted standby bucket",
        gaps: "the restricted bucket needs API 30+",
        evidence: Evidence::Vendor,
        source: SAMSUNG,
        steps: &[Act::Unplug, RESTRICTED],
    },
    Profile {
        id: "samsung-deep-sleeping",
        description: "Samsung 'Deep sleeping apps': stopped, and never run in the background",
        gaps: STOP_GAPS,
        evidence: Evidence::Inferred,
        source: SAMSUNG,
        steps: &[Act::ForceStop, NO_BACKGROUND, NO_WAKE_LOCK],
    },
    Profile {
        id: "samsung-auto-disable",
        description: "Samsung auto-disable of unused apps: permissions revoked and the app hibernated",
        gaps: "the days without use are left out; hibernation needs API 31+",
        evidence: Evidence::Inferred,
        source: SAMSUNG,
        steps: &[Act::Revoke { notifications_only: false }, HIBERNATE],
    },
    Profile {
        id: "samsung-foreground-kill",
        description: "Samsung Game Booster and Good Guardians: stopped once another app is in front",
        gaps: "Settings stands in for the other app; the vendor's trigger and its exemptions are left out",
        evidence: Evidence::Inferred,
        source: Some("https://dontkillmyapp.com/samsung"),
        steps: &[Act::OtherApp, Act::ForceStop],
    },
    Profile {
        id: "screen-off-stop",
        description: "Screen-off cleanup (Asus, Meizu, realme, Tecno): stopped after a minute with the screen off",
        gaps: "takes over a minute; the vendors' own delays differ",
        evidence: Evidence::Inferred,
        source: DONT_KILL,
        steps: &[Act::ScreenOff { seconds: 60 }, Act::ForceStop],
    },
    Profile {
        id: "xiaomi-autostart-off",
        description: "Xiaomi Autostart off: stopped, and not started again in the background",
        gaps: "a force-stop and no background work until it is undone; Xiaomi's own app ops are left out, and a boot is predicted, not sent",
        evidence: Evidence::Inferred,
        source: DONT_KILL,
        steps: &[Act::ForceStop, NO_BACKGROUND, Act::BootReceivers],
    },
    Profile {
        id: "oneplus-deep-optimization",
        description: "OnePlus deep optimization: stopped, and kept from background work",
        gaps: STOP_GAPS,
        evidence: Evidence::Inferred,
        source: DONT_KILL,
        steps: &[Act::ForceStop, NO_BACKGROUND],
    },
    Profile {
        id: "recents-swipe-kill",
        description: "A swipe in recents: the app sent home, then its background processes ended",
        gaps: "its alarms and jobs stay, as on stock Android; there is nothing to put back",
        evidence: Evidence::Inferred,
        source: DONT_KILL,
        steps: &[Act::Home, KILL],
    },
    Profile {
        id: "recents-swipe-force-stop",
        description: "A swipe in recents on phones that force-stop: its alarms and jobs go too",
        gaps: "opening the app again is what ends it; there is nothing to put back",
        evidence: Evidence::Inferred,
        source: DONT_KILL,
        steps: &[Act::Home, Act::ForceStop],
    },
    Profile {
        id: "oneplus-sleep-standby",
        description: "OnePlus sleep standby optimization: on battery, in deep Doze",
        gaps: "the hours it learns are left out",
        evidence: Evidence::Inferred,
        source: TEST_POWER,
        steps: &[Act::Unplug, DOZE],
    },
    Profile {
        id: "motorola-adaptive",
        description: "Motorola adaptive battery: the app in the rare standby bucket",
        gaps: "the use it learns from is left out",
        evidence: Evidence::Inferred,
        source: TEST_POWER,
        steps: &[RARE],
    },
    Profile {
        id: "user-restricted",
        description: "The user's Restricted battery setting: no background work",
        gaps: "none known: Android's `isBackgroundRestricted()` answers true",
        evidence: Evidence::Cdd,
        source: Some("https://source.android.com/docs/compatibility/16/android-16-cdd"),
        steps: &[NO_BACKGROUND],
    },
    Profile {
        id: "exact-alarm-denied",
        description: "'Alarms & reminders' off: exact alarms denied",
        gaps: "API 31+; an app with USE_EXACT_ALARM keeps them, and one that declares neither permission has nothing to lose",
        evidence: Evidence::Vendor,
        source: Some("https://developer.android.com/develop/background-work/services/alarms/schedule"),
        steps: &[NO_EXACT_ALARM],
    },
    Profile {
        id: "notifications-off",
        description: "Notifications off: POST_NOTIFICATIONS revoked",
        gaps: "API 33+; revoking ends the app's processes",
        evidence: Evidence::Inferred,
        source: None,
        steps: &[Act::Revoke { notifications_only: true }],
    },
    Profile {
        id: "huawei-powergenie",
        description: "Huawei App launch managed by hand with everything off: restricted, no background work, no wake locks",
        gaps: "PowerGenie's own app list and its kills are left out, and a boot is predicted, not sent",
        evidence: Evidence::Inferred,
        source: Some("https://dontkillmyapp.com/huawei"),
        steps: &[RESTRICTED, NO_BACKGROUND, NO_WAKE_LOCK, Act::BootReceivers],
    },
    Profile {
        id: "vivo-autostart",
        description: "Vivo's background power restriction: no background work, restricted",
        gaps: "Vivo's Autostart permission is left out, and a boot is predicted, not sent",
        evidence: Evidence::Inferred,
        source: Some("https://dontkillmyapp.com/vivo"),
        steps: &[NO_BACKGROUND, RESTRICTED, Act::BootReceivers],
    },
    Profile {
        id: "realme-power-saver",
        description: "realme power saving with the app set to Optimize: on battery, restricted, no background work",
        gaps: "Super power saving's six apps and its schedules are left out; `screen-off-stop` is its screen-off cleanup",
        evidence: Evidence::Inferred,
        source: Some("https://dontkillmyapp.com/realme"),
        steps: &[Act::Unplug, RESTRICTED, NO_BACKGROUND],
    },
    Profile {
        id: "meizu-flyme-background",
        description: "Meizu with background processes not allowed: no background work, no wake locks",
        gaps: "the protected apps list is left out; `screen-off-stop` is its screen-off cleanup",
        evidence: Evidence::Inferred,
        source: Some("https://dontkillmyapp.com/meizu"),
        steps: &[NO_BACKGROUND, NO_WAKE_LOCK],
    },
    Profile {
        id: "asus-power-master",
        description: "Asus Power Master's auto-start denial: restricted, no background work",
        gaps: "Power Master's whitelist is left out; `screen-off-stop` is its 'Clean up in suspend'",
        evidence: Evidence::Inferred,
        source: Some("https://dontkillmyapp.com/asus"),
        steps: &[RESTRICTED, NO_BACKGROUND],
    },
    Profile {
        id: "sony-stamina",
        description: "Sony STAMINA mode: on battery, no background work, exact alarms denied",
        gaps: "its time limits after the screen goes off are left out; an app with USE_EXACT_ALARM keeps exact alarms",
        evidence: Evidence::Inferred,
        source: Some("https://dontkillmyapp.com/sony"),
        steps: &[Act::Unplug, NO_BACKGROUND, NO_EXACT_ALARM],
    },
    Profile {
        id: "tecno-app-halt",
        description: "Tecno power saving management: no background work, no wake locks",
        gaps: "its freeze of timers and services and its night mode are left out; `screen-off-stop` is its screen-off cleanup",
        evidence: Evidence::Inferred,
        source: Some("https://dontkillmyapp.com/tecno"),
        steps: &[NO_BACKGROUND, NO_WAKE_LOCK],
    },
    Profile {
        id: "doze-restricted",
        description: "Deep Doze with the app in the restricted standby bucket",
        gaps: "simee's own, not a vendor's; the restricted bucket needs API 30+",
        evidence: Evidence::Inferred,
        source: TEST_POWER,
        steps: &[DOZE, RESTRICTED],
    },
];

/// What no profile can do on a stock device.
pub const NOT_REPRODUCED: &[&str] = &[
    "a vendor's own trigger, such as three days without use, that puts an app on its sleeping list",
    "battery exemptions that a firmware update resets",
    "Xiaomi's own app ops 10008 and 10021 (autostart, background start)",
];

/// A profile by id.
pub fn profile(id: &str) -> Result<&'static Profile, String> {
    PROFILES.iter().find(|p| p.id == id).ok_or_else(|| {
        let ids: Vec<&str> = PROFILES.iter().map(|p| p.id).collect();
        format!("unknown kill profile `{id}` ({})", ids.join(", "))
    })
}

impl Profile {
    /// The steps to run: in order to apply it, reversed and without the ones that leave nothing to put
    /// back to take it off.
    pub fn steps_for(&self, on: bool) -> Vec<Act> {
        match on {
            true => self.steps.to_vec(),
            false => self.steps.iter().rev().copied().filter(|s| s.lasting()).collect(),
        }
    }

    /// Whether applying it ends the app's processes.
    pub fn ends_app(&self) -> bool {
        self.steps.iter().any(|s| s.ends_app())
    }
}

/// `appops set` of one op. `uid` sets it for the app's uid.
pub fn app_op(package: &str, op: &str, mode: &str, uid: bool) -> Argv {
    let mut argv = vec!["appops", "set"];
    argv.extend(uid.then_some("--uid"));
    argv.extend([package, op, mode]);
    argv.into_iter().map(str::to_owned).collect()
}

/// Whether an app would hear a boot, as `dumpsys package` and `dumpsys alarm` tell it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Boot {
    /// The app's receivers of `BOOT_COMPLETED`.
    pub receivers: Vec<String>,
    /// `RECEIVE_BOOT_COMPLETED` granted.
    pub permission: bool,
    /// Force-stopped: a stopped app hears no broadcast until it is opened.
    pub stopped: bool,
    /// What the three say together. Predicted: adb may not send this broadcast.
    pub would_run: bool,
    /// The app's alarms waiting.
    pub alarms: usize,
}

pub fn boot(package_dump: &str, alarm_dump: &str, package: &str) -> Result<Boot, String> {
    let state = crate::android_settings::parse_package(package_dump, package)?;
    let stopped = package_dump
        .lines()
        .find(|l| l.trim_start().starts_with("User 0:") && l.contains("stopped="))
        .map(|l| l.split_whitespace().any(|w| w == "stopped=true"))
        .ok_or_else(|| format!("`dumpsys package {package}` doesn't say whether it is stopped"))?;
    if !alarm_dump.contains("Current Alarm Manager state:") {
        return Err("`dumpsys alarm` printed no alarm state".into());
    }
    let mut receivers: Vec<String> = Vec::new();
    let mut component: Option<&str> = None;
    let table = package_dump.lines().skip_while(|l| !l.starts_with("Receiver Resolver Table:")).skip(1);
    for line in table.take_while(|l| l.is_empty() || l.starts_with(char::is_whitespace)) {
        let words: Vec<&str> = line.split_whitespace().collect();
        if let [_, name, "filter", ..] = words[..] {
            component = name.contains('/').then_some(name);
        } else if line.trim() == "Action: \"android.intent.action.BOOT_COMPLETED\""
            && let Some(c) = component.filter(|c| c.split('/').next() == Some(package))
            && !receivers.iter().any(|r| r == c)
        {
            receivers.push(c.to_owned());
        }
    }
    let permission = state.granted.get("android.permission.RECEIVE_BOOT_COMPLETED") == Some(&true);
    // `ELAPSED #1: Alarm{398c866 type 3 … com.example.app}`
    let alarms = alarm_dump
        .lines()
        .filter(|l| {
            let l = l.trim();
            l.split_once(": Alarm{").is_some_and(|(head, _)| head.contains(" #"))
                && l.strip_suffix('}').and_then(|l| l.rsplit(' ').next()) == Some(package)
        })
        .count();
    Ok(Boot { would_run: !receivers.is_empty() && permission && !stopped, receivers, permission, stopped, alarms })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn every_profile_is_whole_and_ids_are_automobiles() {
        const AUTOMOBILE: [&str; 21] = [
            "samsung-sleeping",
            "samsung-deep-sleeping",
            "samsung-auto-disable",
            "samsung-foreground-kill",
            "screen-off-stop",
            "xiaomi-autostart-off",
            "oneplus-deep-optimization",
            "recents-swipe-kill",
            "recents-swipe-force-stop",
            "oneplus-sleep-standby",
            "motorola-adaptive",
            "user-restricted",
            "exact-alarm-denied",
            "notifications-off",
            "huawei-powergenie",
            "vivo-autostart",
            "realme-power-saver",
            "meizu-flyme-background",
            "asus-power-master",
            "sony-stamina",
            "tecno-app-halt",
        ];
        let ids: Vec<&str> = PROFILES.iter().map(|p| p.id).filter(|id| *id != "doze-restricted").collect();
        assert_eq!(ids, AUTOMOBILE);
        for p in PROFILES {
            assert!(!p.steps.is_empty() && !p.description.is_empty() && !p.gaps.is_empty(), "{}", p.id);
            assert_eq!(profile(p.id), Ok(p));
            for s in p.steps {
                if let Act::Fault(kind, value) = s {
                    assert!(matches!(kind, Kind::Doze | Kind::StandbyBucket | Kind::Hibernate | Kind::Kill), "{}", p.id);
                    assert_eq!(value.is_some_and(|b| crate::fault::bucket(b).is_ok()), *kind == Kind::StandbyBucket, "{}", p.id);
                }
            }
        }
        assert!(profile("oem-x").unwrap_err().starts_with("unknown kill profile `oem-x` (samsung-sleeping,"));
    }

    #[test]
    fn off_runs_what_can_be_put_back_in_reverse() {
        let names = |id: &str, on| profile(id).unwrap().steps_for(on).iter().map(|s| s.name()).collect::<Vec<_>>();
        assert_eq!(names("doze-restricted", true), ["doze", "standby_bucket"]);
        assert_eq!(names("doze-restricted", false), ["standby_bucket", "doze"]);
        assert_eq!(names("huawei-powergenie", false), ["app_op", "app_op", "standby_bucket"]);
        assert!(names("recents-swipe-kill", false).is_empty());
        assert!(profile("samsung-auto-disable").unwrap().ends_app() && !profile("samsung-sleeping").unwrap().ends_app());
    }

    const PACKAGE: &str = "\
Receiver Resolver Table:
  Non-Data Actions:
      android.intent.action.BOOT_COMPLETED:
        430dd17 com.example.app/.Boot filter 2f55504
          Action: \"android.intent.action.BOOT_COMPLETED\"
      other:
        430dd17 com.example.app/.Boot filter 2f55505
          Action: \"android.intent.action.BOOT_COMPLETED\"
        51 com.other/.Boot filter 3
          Action: \"android.intent.action.BOOT_COMPLETED\"

Packages:
  Package [com.example.app] (1):
    install permissions:
      android.permission.RECEIVE_BOOT_COMPLETED: granted=true
    User 0: installed=true stopped=false enabled=0
";
    const ALARMS: &str = "\
Current Alarm Manager state:
    ELAPSED #1: Alarm{398c866 type 3 origWhen 1 whenElapsed 1 com.example.app}
    ELAPSED #2: Alarm{f02bffd type 3 origWhen 1 whenElapsed 1 com.example.app.more}
";

    #[test]
    fn a_boot_is_predicted_from_the_dumps() {
        let b = boot(PACKAGE, ALARMS, "com.example.app").unwrap();
        let want = Boot { receivers: vec!["com.example.app/.Boot".into()], permission: true, stopped: false, would_run: true, alarms: 1 };
        assert_eq!(b, want);
        let stopped = boot(&PACKAGE.replace("stopped=false", "stopped=true"), ALARMS, "com.example.app").unwrap();
        assert!(stopped.stopped && !stopped.would_run);
        assert!(boot("", ALARMS, "com.example.app").is_err() && boot(PACKAGE, "", "com.example.app").is_err());
    }

    #[test]
    fn an_op_is_set_on_the_uid_or_the_package() {
        assert_eq!(app_op("a.b", "WAKE_LOCK", "ignore", false).join(" "), "appops set a.b WAKE_LOCK ignore");
        assert_eq!(app_op("a.b", "SCHEDULE_EXACT_ALARM", "deny", true).join(" "), "appops set --uid a.b SCHEDULE_EXACT_ALARM deny");
    }
}
