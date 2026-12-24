//! What `device_resources` switches (#2519, #3482): the background work of a device in named groups, as
//! data. On iOS a group is launchd jobs, on Android optional system apps, a setting or the backup manager.
//! The groups are AutoMobile's (`iosDeviceResourceCatalog.ts`, `androidDeviceResourceCatalog.ts`): narrow
//! and disjoint, with shared app infrastructure left out. Here too: the call's reading, and each group's
//! state from what `launchctl`, `pm` and `dumpsys` print. Pure.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::foreground::launchd_jobs;
use crate::platform::Platform;
use crate::settings_provider::Namespace;

/// What a resource is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parts {
    /// launchd labels in the device's `system` domain.
    Jobs(&'static [&'static str]),
    /// System packages, those an image has.
    Packages(&'static [&'static str]),
    /// Settings that are 0 when it is off.
    Settings(Namespace, &'static [&'static str]),
    /// The backup manager (`bmgr enable`).
    Backup,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Resource {
    pub name: &'static str,
    /// What it does, or what goes with it.
    pub about: &'static str,
    pub parts: Parts,
}

const fn jobs(name: &'static str, labels: &'static [&'static str], about: &'static str) -> Resource {
    Resource { name, about, parts: Parts::Jobs(labels) }
}

const fn apps(name: &'static str, packages: &'static [&'static str], about: &'static str) -> Resource {
    Resource { name, about, parts: Parts::Packages(packages) }
}

pub const IOS: &[Resource] = &[
    jobs("wallpaper_rendering", &["com.apple.PosterBoard"], "Home and Lock Screen wallpaper"),
    jobs("widgets", &["com.apple.chronod"], "widget refresh, app widgets included"),
    jobs("live_activities", &["com.apple.liveactivitiesd"], "Live Activities and the Dynamic Island"),
    jobs(
        "health_services",
        &[
            "com.apple.healthd",
            "com.apple.healthappd",
            "com.apple.healthcontentd",
            "com.apple.healtheventsd",
            "com.apple.healthrecordsd",
        ],
        "HealthKit data; Health integrations stop working without it",
    ),
    jobs("home_services", &["com.apple.homed", "com.apple.homeeventsd"], "HomeKit accessories and automations"),
    jobs(
        "fitness_services",
        &[
            "com.apple.fitcore",
            "com.apple.fitcore.session",
            "com.apple.fitnesscoachingd",
            "com.apple.fitnessintelligenced",
            "com.apple.activityawardsd",
            "com.apple.activitysharingd",
        ],
        "Fitness, awards and activity sharing",
    ),
    jobs(
        "family_services",
        &[
            "com.apple.familycircled",
            "com.apple.FamilyControlsAgent",
            "com.apple.familynotification",
            "com.apple.askpermissiond",
            "com.apple.asktod",
        ],
        "Family Sharing and parental controls",
    ),
    jobs(
        "screen_time",
        &["com.apple.ScreenTimeAgent", "com.apple.ScreenTimeSettingsAgent", "com.apple.UsageTrackingAgent"],
        "Screen Time limits and usage tracking",
    ),
    jobs("news_services", &["com.apple.newsd"], "Apple News content"),
    jobs("weather_services", &["com.apple.weatherd"], "Weather forecasts"),
    jobs("tips_services", &["com.apple.tipsd"], "Tips content"),
    jobs("game_services", &["com.apple.gamed", "com.apple.gamesaved"], "Game Center and saved games, not controllers"),
    jobs(
        "maps_sync",
        &["com.apple.Maps.mapssyncd", "com.apple.Maps.mapspushd", "com.apple.Maps.geocorrectiond", "com.apple.maps.destinationd"],
        "Maps favorites, history and suggestions, not MapKit or location",
    ),
    jobs("advertising", &["com.apple.ap.promotedcontentd"], "Apple's promoted content"),
    jobs(
        "diagnostic_reporting",
        &["com.apple.diagnosticextensionsd", "com.apple.feedbackd", "com.apple.rtcreportingd", "com.apple.geoanalyticsd"],
        "diagnostic collectors, feedback and call-quality reports",
    ),
    jobs(
        "siri_and_app_intents",
        &[
            "com.apple.assistantd",
            "com.apple.assistant_service",
            "com.apple.assistant_cdmd",
            "com.apple.siriactionsd",
            "com.apple.linkd",
        ],
        "Siri requests, Shortcuts and App Intents",
    ),
    jobs(
        "speech_services",
        &["com.apple.corespeechd", "com.apple.speechmaintenanced", "com.apple.sirittsd"],
        "speech recognition, dictation and Siri's voice",
    ),
    jobs(
        "media_transcoding",
        &["com.apple.photos.ImageConversionService", "com.apple.photos.VideoConversionService"],
        "Photos conversions; imports and the photo picker may fail without it",
    ),
    jobs("photo_analysis", &["com.apple.photoanalysisd"], "Photos search and recognition, not the library"),
    jobs(
        "assistant_suggestions",
        &[
            "com.apple.siriinferenced",
            "com.apple.siriknowledged",
            "com.apple.parsecd",
            "com.apple.parsec-fbf",
            "com.apple.proactiveeventtrackerd",
        ],
        "Siri's knowledge and suggestions",
    ),
    jobs(
        "apple_intelligence",
        &[
            "com.apple.intelligenceplatformd",
            "com.apple.intelligencecontextd",
            "com.apple.intelligencetasksd",
            "com.apple.generativeexperiencesd",
        ],
        "Apple Intelligence and the system writing tools",
    ),
    jobs(
        "search_indexing",
        &[
            "com.apple.searchd",
            "com.apple.searchtoold",
            "com.apple.spotlightknowledged",
            "com.apple.spotlightknowledged.updater",
            "com.apple.corespotlightservice",
        ],
        "Spotlight and Settings search, with the indexes apps give it",
    ),
    jobs(
        "app_store_services",
        &["com.apple.appstored", "com.apple.appstorecomponentsd"],
        "App Store installs and updates, not push or StoreKit payments",
    ),
    jobs(
        "apple_media_sync",
        &["com.apple.itunescloudd", "com.apple.musicd", "com.apple.videosubscriptionsd", "com.apple.assetsubscriptiond"],
        "Apple Music and purchased media, not playback in apps",
    ),
    jobs("mail_services", &["com.apple.email.maild"], "Mail in the background"),
    jobs("calendar_services", &["com.apple.calaccessd"], "the calendar database EventKit reads"),
    jobs("reminder_services", &["com.apple.remindd"], "the Reminders database"),
    jobs(
        "personal_data_sync",
        &["com.apple.exchangesyncd", "com.apple.dataaccess.dataaccessd"],
        "Exchange, CalDAV and CardDAV sync, not local contacts",
    ),
    jobs("safari_sync", &["com.apple.SafariBookmarksSyncAgent", "com.apple.Safari.History"], "Safari's bookmark and history sync, not WebKit"),
    jobs(
        "icloud_settings_sync",
        &["com.apple.cloudsettingssyncagent", "com.apple.syncdefaultsd", "com.apple.icloudsubscriptionoptimizerd"],
        "iCloud's settings sync, not accounts, CloudKit or Drive",
    ),
    jobs(
        "messaging_maintenance",
        &["com.apple.imautomatichistorydeletionagent", "com.apple.imcore.imtransferagent", "com.apple.facetimemessagestored"],
        "Messages cleanup and attachment transfer",
    ),
    jobs("watch_connectivity", &["com.apple.wcd", "com.apple.companiond"], "talking to a paired watch"),
    jobs("car_play", &["com.apple.carkitd"], "CarPlay connections"),
    jobs("tv_remote", &["com.apple.tvremoted"], "Apple TV discovery and remote control"),
    jobs("find_my", &["com.apple.findmy.findmylocated"], "Find My, not location in apps"),
    jobs("continuity", &["com.apple.rapportd"], "nearby-device discovery, not share sheets"),
    jobs(
        "wallet_services",
        &["com.apple.passd", "com.apple.financed", "com.apple.merchantd", "com.apple.coreidvd"],
        "Wallet and Apple Pay; payment sheets, StoreKit's among them, may fail without it",
    ),
    jobs("business_services", &["com.apple.businessservicesd"], "Apple's business messaging"),
];

pub const ANDROID: &[Resource] = &[
    Resource {
        name: "animations",
        about: "the three system animation scales (0 when off, 1 when on)",
        parts: Parts::Settings(Namespace::Global, &["window_animation_scale", "transition_animation_scale", "animator_duration_scale"]),
    },
    Resource { name: "screensavers", about: "screensavers", parts: Parts::Settings(Namespace::Secure, &["screensaver_enabled"]) },
    Resource { name: "backup", about: "the backup manager's schedule; backup and restore tests need it", parts: Parts::Backup },
    apps("mail_app", &["com.google.android.gm", "com.android.email"], "the mail app and its mail links"),
    apps("calendar_app", &["com.google.android.calendar", "com.android.calendar"], "the calendar app, not the calendar provider"),
    apps("contacts_app", &["com.google.android.contacts", "com.android.contacts"], "the contacts app, not the contacts provider"),
    apps("maps_app", &["com.google.android.apps.maps"], "Google Maps and its navigation links"),
    apps("video_app", &["com.google.android.youtube"], "YouTube and its links"),
    apps("music_app", &["com.google.android.apps.youtube.music"], "YouTube Music"),
    apps("photos_app", &["com.google.android.apps.photos"], "Google Photos, not the media store or the document picker"),
    apps("assistant_app", &["com.google.android.googlequicksearchbox"], "Google Search and the Assistant"),
    apps("digital_wellbeing", &["com.google.android.apps.wellbeing"], "usage tracking, focus and app limits"),
    apps("printing", &["com.android.printspooler", "com.google.android.printservice.recommendation"], "printing"),
    apps(
        "accessibility_apps",
        &["com.google.android.marvin.talkback", "com.google.android.accessibility.accessibilitymenu"],
        "TalkBack and the accessibility menu",
    ),
    apps("text_to_speech", &["com.google.android.tts"], "Google's speech synthesis"),
    apps("store_app", &["com.android.vending"], "the Play Store; billing and licensing may fail without it"),
    apps(
        "health_connect",
        &["com.google.android.healthconnect.controller", "com.google.android.health.connect.backuprestore"],
        "Health Connect",
    ),
    apps("ad_services", &["com.google.android.adservices.api"], "the advertising and privacy APIs"),
    apps("on_device_personalization", &["com.google.android.ondevicepersonalization.services"], "on-device personalization"),
    apps(
        "wallpaper_apps",
        &[
            "com.google.android.apps.wallpaper",
            "com.google.android.apps.wallpaper.nexus",
            "com.android.wallpaper.livepicker",
            "com.android.wallpaper",
        ],
        "the wallpaper picker and live wallpapers, not the wallpaper shown",
    ),
    apps("dialer_app", &["com.google.android.dialer"], "Google's dialer"),
    apps("messages_app", &["com.google.android.apps.messaging"], "Google Messages"),
    apps("google_play_services", &["com.google.android.gms"], "Google Play services; push, sign-in and location in many apps need it"),
    apps("google_services_framework", &["com.google.android.gsf"], "Google's accounts and push"),
];

pub fn all(platform: Platform) -> &'static [Resource] {
    match platform {
        Platform::Ios => IOS,
        Platform::Android => ANDROID,
    }
}

/// `name` as the table spells it: AutoMobile's `liveActivities` is `live_activities`.
fn snake(name: &str) -> String {
    name.chars().fold(String::new(), |mut out, c| {
        if c.is_ascii_uppercase() {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
        out
    })
}

/// One `device_resources` call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    /// What to turn on (true) or off, in the table's order.
    pub set: Vec<(&'static Resource, bool)>,
    /// Put back what simee turned off.
    pub restore: bool,
}

impl Request {
    pub fn parse(platform: Platform, p: &Value) -> Result<Request, String> {
        let restore = match p.get("restore") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(other) => return Err(format!("`restore` is true or false, not {other}")),
        };
        let mut wanted = BTreeMap::new();
        match p.get("resources") {
            None | Some(Value::Null) => {}
            Some(Value::Object(o)) => {
                for (name, value) in o {
                    let on = match value {
                        Value::Bool(b) => *b,
                        Value::String(s) if s == "enabled" => true,
                        Value::String(s) if s == "disabled" => false,
                        other => return Err(format!("`resources.{name}` is true (on) or false (off), not {other}")),
                    };
                    let name = snake(name);
                    if !all(platform).iter().any(|r| r.name == name) {
                        let known: Vec<&str> = all(platform).iter().map(|r| r.name).collect();
                        return Err(format!("`resources` has no `{name}` on {} ({})", platform.as_str(), known.join(", ")));
                    }
                    wanted.insert(name, on);
                }
            }
            Some(other) => return Err(format!("`resources` is an object of name to true or false, not {other}")),
        }
        if restore && !wanted.is_empty() {
            return Err("give `resources` or `restore`, not both".to_owned());
        }
        let set = all(platform).iter().filter_map(|r| Some((r, *wanted.get(r.name)?))).collect();
        Ok(Request { set, restore })
    }

    /// The resources the answer covers: those set, or every one.
    pub fn shown(&self, platform: Platform) -> Vec<&'static Resource> {
        if self.set.is_empty() { all(platform).iter().collect() } else { self.set.iter().map(|(r, _)| *r).collect() }
    }
}

/// A resource's state, or one of its parts'.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    On,
    Off,
    /// Some parts on, some off; or a job that runs until the next boot, or starts with it.
    Mixed,
    /// This runtime or image has none of it.
    Missing,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::On => "on",
            State::Off => "off",
            State::Mixed => "mixed",
            State::Missing => "missing",
        }
    }

    /// The state of a whole whose parts are `parts`; missing ones don't count.
    pub fn of(parts: impl IntoIterator<Item = State>) -> State {
        parts.into_iter().filter(|s| *s != State::Missing).reduce(|a, b| if a == b { a } else { State::Mixed }).unwrap_or(State::Missing)
    }
}

// ---- iOS ----------------------------------------------------------------------------------------

/// Whether turning `r` off on a running device goes wrong, and how (AutoMobile's
/// `iosDeviceResourceHazards.ts`).
pub fn hazard(r: &Resource) -> Option<&'static str> {
    (r.name == "calendar_services").then_some(
        "stopping com.apple.calaccessd on a running simulator makes Calendar retry its lost connection in a loop that keeps a core \
         busy until the next boot (measured by AutoMobile on iOS 27.0)",
    )
}

/// The label a job's property list `file` in the runtime defines, when it is one of the table's: the
/// file's name, but for the few whose file is named otherwise.
pub fn label_of(file: &str) -> Option<&'static str> {
    let stem = file.strip_suffix(".plist")?;
    let label = match stem {
        "com.apple.Maps.pushdaemon" => "com.apple.Maps.mapspushd",
        "com.apple.imtransferagent" => "com.apple.imcore.imtransferagent",
        "com.apple.familynotificationd" => "com.apple.familynotification",
        "com.apple.CloudSettingsSyncAgent" => "com.apple.cloudsettingssyncagent",
        other => other,
    };
    let labels = |r: &'static Resource| if let Parts::Jobs(labels) = r.parts { labels } else { &[] };
    IOS.iter().flat_map(labels).find(|l| **l == label).copied()
}

/// What launchd says about its jobs: the labels it has loaded and the overrides it keeps.
#[derive(Clone, Debug, Default)]
pub struct Launchd {
    loaded: BTreeSet<String>,
    disabled: BTreeSet<String>,
}

impl Launchd {
    /// From `launchctl list` and `launchctl print-disabled system`.
    pub fn read(list: &str, print_disabled: &str) -> Launchd {
        let disabled = crate::launchd::parse_print_disabled(print_disabled);
        Launchd {
            loaded: launchd_jobs(list).into_iter().map(|(label, _)| label).collect(),
            disabled: disabled.into_iter().filter(|(_, off)| *off).map(|(label, _)| label).collect(),
        }
    }

    pub fn loaded(&self, label: &str) -> bool {
        self.loaded.contains(label)
    }

    pub fn disabled(&self, label: &str) -> bool {
        self.disabled.contains(label)
    }

    /// `label`'s state; `installed`: the runtime has its property list.
    pub fn state(&self, label: &str, installed: bool) -> State {
        match (self.loaded(label), self.disabled(label)) {
            (false, _) if !installed => State::Missing,
            (true, false) => State::On,
            (false, true) => State::Off,
            _ => State::Mixed,
        }
    }
}

// ---- Android ------------------------------------------------------------------------------------

/// The names `pm list packages` prints.
pub fn packages(out: &str) -> BTreeSet<String> {
    out.lines().filter_map(|l| l.trim().strip_prefix("package:")).map(str::to_owned).collect()
}

/// `package:`'s enabled setting for `user` in `cmd package dump <package>` (0 default, 1 enabled, 2 to 4
/// disabled), when it is installed for that user.
pub fn enabled_setting(dump: &str, user: u32) -> Option<u8> {
    let head = format!("User {user}: ");
    let line = dump.lines().map(str::trim).find(|l| l.starts_with(&head) && l.contains(" installed=true"))?;
    let word = line.split_whitespace().find_map(|w| w.strip_prefix("enabled="))?;
    word.parse().ok().filter(|n| *n <= 4)
}

/// `pm`'s verb that writes the enabled setting `n`.
pub fn enabled_verb(n: u8) -> &'static str {
    match n {
        0 => "default-state",
        1 => "enable",
        2 => "disable",
        3 => "disable-user",
        _ => "disable-until-used",
    }
}

/// What `bmgr enabled` answers.
pub fn backup_enabled(out: &str) -> Option<bool> {
    let word = out.trim().strip_prefix("Backup Manager currently ")?;
    match word {
        "enabled" => Some(true),
        "disabled" => Some(false),
        _ => None,
    }
}

/// The roles whose holder is left alone: the device uses it.
pub const ROLES: [&str; 5] = ["HOME", "BROWSER", "DIALER", "SMS", "ASSISTANT"];

/// Whether `package` is the app in front in `dumpsys activity activities`.
pub fn in_front(activities: &str, package: &str) -> bool {
    let component = format!(" {package}/");
    activities.lines().any(|l| (l.contains("mResumedActivity") || l.contains("topResumedActivity")) && l.contains(&component))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    #[test]
    fn the_groups_are_disjoint_and_named_once() {
        for table in [IOS, ANDROID] {
            let mut names: Vec<&str> = table.iter().map(|r| r.name).collect();
            let mut parts: Vec<&str> = table
                .iter()
                .flat_map(|r| match r.parts {
                    Parts::Jobs(l) | Parts::Packages(l) | Parts::Settings(_, l) => l.to_vec(),
                    Parts::Backup => vec!["backup"],
                })
                .collect();
            for list in [&mut names, &mut parts] {
                let n = list.len();
                list.sort_unstable();
                list.dedup();
                assert_eq!(list.len(), n);
            }
            assert!(table.iter().all(|r| snake(r.name) == r.name && !r.about.is_empty()));
        }
    }

    #[test]
    fn a_call_names_resources_of_its_platform() {
        let ios = |p| Request::parse(Platform::Ios, &p);
        let r = ios(json!({"resources": {"liveActivities": "disabled", "widgets": true}})).unwrap();
        assert_eq!(r.set.iter().map(|(r, on)| (r.name, *on)).collect::<Vec<_>>(), [("widgets", true), ("live_activities", false)]);
        assert_eq!(r.shown(Platform::Ios).len(), 2);
        assert_eq!(ios(json!({})).unwrap().shown(Platform::Ios).len(), IOS.len());
        assert!(ios(json!({"resources": {"mail_app": false}})).unwrap_err().contains("no `mail_app` on ios (wallpaper_rendering"));
        assert!(ios(json!({"resources": {"widgets": 0}})).unwrap_err().contains("resources.widgets"));
        assert!(ios(json!({"resources": {"widgets": false}, "restore": true})).unwrap_err().contains("not both"));
        assert!(Request::parse(Platform::Android, &json!({"restore": true})).unwrap().restore);
    }

    #[test]
    fn a_job_is_on_when_loaded_and_off_when_disabled_and_unloaded() {
        let path = format!("{}/testdata/foreground/launchctl-list-ios27.2.txt", env!("CARGO_MANIFEST_DIR"));
        let list = std::fs::read_to_string(path).unwrap();
        let l = Launchd::read(&list, "disabled services = {\n\t\"com.apple.chronod\" => disabled\n\t\"com.apple.newsd\" => true\n}\n");
        assert_eq!(l.state("com.apple.liveactivitiesd", true), State::On);
        assert_eq!(l.state("com.apple.chronod", true), State::Mixed, "still running");
        let quiet = Launchd::read("PID\tStatus\tLabel\n", "\"com.apple.newsd\" => true");
        assert_eq!(quiet.state("com.apple.newsd", true), State::Off);
        assert_eq!(quiet.state("com.apple.tipsd", true), State::Mixed, "allowed, and not loaded");
        assert_eq!(quiet.state("com.apple.tipsd", false), State::Missing);
    }

    #[test]
    fn a_whole_is_what_its_parts_agree_on() {
        assert_eq!(State::of([State::On, State::Missing]), State::On);
        assert_eq!(State::of([State::On, State::Off]), State::Mixed);
        assert_eq!(State::of([State::Missing]), State::Missing);
    }

    #[test]
    fn a_job_s_file_names_its_label() {
        assert_eq!(label_of("com.apple.chronod.plist"), Some("com.apple.chronod"));
        assert_eq!(label_of("com.apple.Maps.pushdaemon.plist"), Some("com.apple.Maps.mapspushd"));
        assert_eq!(label_of("com.apple.backboardd.plist"), None);
    }

    #[test]
    fn a_package_s_setting_is_read_for_the_user_it_is_installed_for() {
        let dump = "Preferred Activities User 0:\n    User 0: ceDataInode=1 installed=true hidden=false enabled=3 instant=false\n    User 10: installed=false enabled=1\n";
        assert_eq!((enabled_setting(dump, 0), enabled_setting(dump, 10)), (Some(3), None));
        assert_eq!((enabled_verb(0), enabled_verb(3)), ("default-state", "disable-user"));
        assert_eq!(packages("package:a.b\npackage:c\n\n").len(), 2);
        assert_eq!(backup_enabled("Backup Manager currently disabled\n"), Some(false));
        assert!(in_front("  topResumedActivity=ActivityRecord{1 u0 com.a.b/.Main t2}", "com.a.b"));
        assert!(!in_front("  topResumedActivity=ActivityRecord{1 u0 com.a.bc/.Main t2}", "com.a.b"));
    }
}
