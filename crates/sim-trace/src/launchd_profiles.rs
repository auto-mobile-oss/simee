//! The launchd jobs a farm device runs without, as data (#199).
//!
//! A profile is a table: each [`Job`] names one launchd label in the device's `system` domain,
//! what it does and why a test device runs without it, what turning it off was measured to save,
//! and what stops working without it (the "safe" note). [`KEPT`] is the other side: jobs that
//! something simee or AutoMobile uses needs, which no profile may turn off. [`check`] rejects a
//! table entry that isn't an Apple launchd label, one listed twice, one on the keep list, and one
//! with no rationale or no safety note; it runs at compile time on [`SLIM`] and [`AUTOMOBILE`], so a
//! bad entry never builds. [`AUTOMOBILE`] is AutoMobile's own default set, copied rather than
//! measured here (docs/research/automobile-ios-defaults.md).
//!
//! An entry is added with evidence only: a number from `scripts/bench/ios-slim.sh`, which boots a
//! clone with one candidate job off at a time against a stock baseline (settle time, CPU after
//! settling, footprint), and a check that the app flows a test needs still work. Candidates that
//! haven't been measured yet are that script's list, not this table. docs/ios.md describes the
//! method; docs/farm.md has the profile's measured effect as a whole.

/// The iOS backend's profile names (`sim-api`'s `ios::PROFILES`, which a test keeps equal), so the
/// Android backend can say a name it doesn't have is iOS-only.
pub const IOS_PROFILES: &[&str] = &["slim", "slim-wallpaper", "automobile"];

/// The jobs the profile `name` turns off; none for a name that is no profile's.
pub fn jobs(name: &str) -> &'static [Job] {
    match name {
        "slim" => SLIM,
        "slim-wallpaper" => SLIM_WALLPAPER,
        "automobile" => AUTOMOBILE,
        _ => &[],
    }
}

/// One launchd job a profile turns off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Job {
    /// The launchd label (`com.apple.<name>`), in the device's `system` domain.
    pub label: &'static str,
    /// What the job does, and why a test device runs without it.
    pub why: &'static str,
    /// What turning it off was measured to save, with where; empty when it hasn't been measured
    /// on its own (the profile's effect as a whole is docs/farm.md's).
    pub saves: &'static str,
    /// What stops working without it: the "safe" note.
    pub breaks: &'static str,
}

/// A job no profile turns off, and what needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kept {
    pub label: &'static str,
    /// The simee methods, AutoMobile tools or app flows that need it.
    pub needed_by: &'static str,
}

/// Why [`check`] refused a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejected {
    /// Not a launchd label simee knows: `com.apple.` and a name of letters, digits, `.`, `_`, `-`.
    Label(&'static str),
    /// Listed twice.
    Twice(&'static str),
    /// A profile entry that is on the keep list.
    Kept(&'static str),
    /// An entry with no rationale or no safety note (a kept job with no reason).
    Undocumented(&'static str),
}

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Label(l) => write!(f, "{l:?} isn't a launchd label simee knows (com.apple.<name>: letters, digits, `.`, `_`, `-`)"),
            Self::Twice(l) => write!(f, "{l} is listed twice"),
            Self::Kept(l) => write!(f, "{l} is on the keep list: something simee or AutoMobile uses needs it"),
            Self::Undocumented(l) => write!(f, "{l} doesn't say why it is listed or what breaks without it"),
        }
    }
}

const PREFIX: &[u8] = b"com.apple.";

const fn is_label(label: &str) -> bool {
    let b = label.as_bytes();
    if b.len() <= PREFIX.len() {
        return false;
    }
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if i < PREFIX.len() {
            if c != PREFIX[i] {
                return false;
            }
        } else if !(c.is_ascii_alphanumeric() || c == b'.' || c == b'_' || c == b'-') {
            return false;
        }
        i += 1;
    }
    true
}

const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether `jobs` is a table a profile may use against the keep list `kept`: each label an Apple
/// launchd label, none twice, none kept, each with a rationale and a safety note; and `kept` well
/// formed itself. The first problem found is the error.
pub const fn check(jobs: &[Job], kept: &[Kept]) -> Result<(), Rejected> {
    let mut i = 0;
    while i < kept.len() {
        let k = kept[i];
        if !is_label(k.label) {
            return Err(Rejected::Label(k.label));
        }
        if k.needed_by.is_empty() {
            return Err(Rejected::Undocumented(k.label));
        }
        let mut j = 0;
        while j < i {
            if same(kept[j].label, k.label) {
                return Err(Rejected::Twice(k.label));
            }
            j += 1;
        }
        i += 1;
    }
    let mut i = 0;
    while i < jobs.len() {
        let job = jobs[i];
        if !is_label(job.label) {
            return Err(Rejected::Label(job.label));
        }
        if job.why.is_empty() || job.breaks.is_empty() {
            return Err(Rejected::Undocumented(job.label));
        }
        let mut j = 0;
        while j < i {
            if same(jobs[j].label, job.label) {
                return Err(Rejected::Twice(job.label));
            }
            j += 1;
        }
        let mut j = 0;
        while j < kept.len() {
            if same(kept[j].label, job.label) {
                return Err(Rejected::Kept(job.label));
            }
            j += 1;
        }
        i += 1;
    }
    Ok(())
}

/// Whether the executable at `path` is a wallpaper's poster extension (`EmojiPosterExtension`,
/// `UnityPoster`, `PhotosPosterProvider`, ...), one of those PosterBoard starts to draw its gallery
/// and leaves running (15 or 16 on an iPhone with iOS 27.2). PosterBoard itself, `postersyncd` and
/// an installed app's own extension aren't.
pub fn is_poster_extension(path: &str) -> bool {
    let mut parts = path.rsplit('/');
    let (Some(program), Some(bundle)) = (parts.next(), parts.next()) else { return false };
    program.contains("Poster") && bundle.ends_with(".appex") && path.contains("/RuntimeRoot/")
}

/// The labels of `jobs`, in order: the list a profile disables. `N` is `jobs.len()`.
pub const fn labels<const N: usize>(jobs: &[Job]) -> [&'static str; N] {
    assert!(jobs.len() == N, "N is the table's length");
    let mut out = [""; N];
    let mut i = 0;
    while i < N {
        out[i] = jobs[i].label;
        i += 1;
    }
    out
}

const _: () = assert!(
    check(SLIM, KEPT).is_ok() && check(SLIM, SLIM_KEPT).is_ok(),
    "the slim table fails its check: cargo test -p simee-core launchd_profiles says why"
);
const _: () = assert!(same(SLIM[0].label, "com.apple.PosterBoard"), "SLIM_WALLPAPER is SLIM without its first job, PosterBoard");
const _: () =
    assert!(check(AUTOMOBILE, KEPT).is_ok(), "the automobile table fails its check: cargo test -p simee-core launchd_profiles says why");

const fn job(label: &'static str, why: &'static str, breaks: &'static str) -> Job {
    Job { label, why, saves: "", breaks }
}

const fn measured(label: &'static str, why: &'static str, saves: &'static str, breaks: &'static str) -> Job {
    Job { label, why, saves, breaks }
}

// Rationales and safety notes a group of jobs shares (docs/farm.md, "The `slim` profile").
const SIRI: &str = "Siri, dictation and suggestions: nothing a test drives";
const NO_SIRI: &str = "Siri, dictation, Siri Suggestions and Spotlight's suggestions";
const ANALYSIS: &str = "photo and media analysis (faces, memories, search indexing)";
const NO_ANALYSIS: &str = "Photos' people, memories and search; the photo library and the photos picker still work (assetsd is kept)";
const HEALTH: &str = "Health, Home and fitness: no accessories or workouts on a test device";
const STORE: &str = "Store, iCloud sync, mail, news, weather, wallet, games, finance: no Apple Account on a test device";
const NO_ACCOUNT: &str = "the Store's and Apple Music's account features, which need an Apple Account the test device doesn't have";
const SOCIAL: &str = "location history, maps analytics, people and social suggestions";
const NO_SOCIAL: &str = "significant locations, Maps analytics and people suggestions; `location` still works (locationd is kept)";
const SCREEN_TIME: &str = "Screen Time";
const NO_SCREEN_TIME: &str = "Screen Time reports and limits, and the FamilyControls API";
const WATCH: &str = "paired-watch and Find My companions: no watch is paired with a simulator";
const NANO: &str = "nanoregistrylaunchd enables the 17 paired-watch daemons each time it runs, one to three minutes after a boot, \
                    which started these on every boot (docs/farm.md)";
const NO_WATCH: &str = "paired-watch features, which a simulator has no watch for";
const PLATFORM: &str = "experiments, ML hosting and asset prefetch that Apple's servers drive";
const NO_PLATFORM: &str = "server-driven experiments and model downloads; an app's own Core ML models still load";
const FITNESS: &str = "Fitness: activity sharing, awards, Fitness+ (healthd is off already)";
const LATE12: &str = "with the 11 others added with it: a clone settled in 20.1 s against 33.2 s, 82 against 112 CPU-s to settle \
                      (iOS 27.2, foreground; docs/farm.md)";
// #2735's smoke run (iOS 27.2, iPhone 17 Pro, loaded host; docs/farm.md): a settled slim clone 747 MB and 92 processes
// against 666-677 MB and 81-83 with the four below off. Each job's own footprint, with what stopped with it, is its entry's.
// The three after them are #2735's cut column (docs/farm.md), measured off together on the same kind of device.
const CUT3: &str = "with the other two: a settled slim clone 632.7 MB and 81 processes against 664.8 MB and 85 (median of 3 against 3, \
                    30 s after settling); mediaremoted 9.1, mobiletimerd 8.8 and biomed 7.7 MB, and AppIntentsLiveEntityService (5.8) \
                    no longer starts (smoke numbers, iOS 27.2, loaded host, #2735)";
/// What the three at the table's end saved together (docs/farm.md).
const ACCOUNT6: &str = "with the other two: a slim iPhone 17 Pro 705 MB and 69 processes against 746 MB and 73 on iOS 26.5, 561 MB and 75 \
                        against 587 MB and 79 on 27.2 (median of 3 against 3, 30 s after settling; smoke numbers, loaded host, #2735)";
/// What the three account daemons at the table's end saved together (docs/farm.md).
const ACCOUNT3: &str = "with the other two: a slim iPhone 17 Pro 747 MB and 73 processes against 785 MB and 77 on iOS 26.5, 581 MB and 78 \
                        against 591 MB and 80 on 27.2 (median of 3 against 3, 30 s after settling; smoke numbers, loaded host, #2735)";

/// The `slim` profile: daemons that burn CPU or memory on an idle booted device and that no
/// AutoMobile tool or simee method needs (measured on iOS 27.2 and 18.6, iPhone 17; docs/farm.md).
pub const SLIM: &[Job] = &[
    job(
        "com.apple.PosterBoard",
        "lock and home screen wallpapers: PosterBoard and the ~15 poster extensions it keeps alive (~30-45 MB footprint each)",
        "wallpaper and lock-screen editing; the home screen still draws",
    ),
    job("com.apple.chronod", "widgets' timelines", "home and lock screen widgets don't refresh"),
    job("com.apple.assistant_cdmd", SIRI, NO_SIRI),
    job("com.apple.siriactionsd", SIRI, NO_SIRI),
    job("com.apple.siriinferenced", SIRI, NO_SIRI),
    job("com.apple.siriknowledged", SIRI, NO_SIRI),
    job("com.apple.sirittsd", SIRI, NO_SIRI),
    job("com.apple.siri.context.service", SIRI, NO_SIRI),
    job("com.apple.corespeechd", SIRI, NO_SIRI),
    job("com.apple.voicebankingd", SIRI, "Personal Voice"),
    job("com.apple.suggestd", SIRI, NO_SIRI),
    job("com.apple.textunderstandingd", SIRI, NO_SIRI),
    job("com.apple.generativeexperiencesd", SIRI, "Apple Intelligence features"),
    job("com.apple.spotlightknowledged.updater", SIRI, NO_SIRI),
    job("com.apple.parsecd", SIRI, NO_SIRI),
    job("com.apple.photoanalysisd", ANALYSIS, NO_ANALYSIS),
    job("com.apple.mediaanalysisd", ANALYSIS, NO_ANALYSIS),
    // Not sleepd: see KEPT.
    job("com.apple.healthd", HEALTH, "HealthKit: an app's HealthKit queries get no data"),
    job("com.apple.homed", HEALTH, "HomeKit"),
    job("com.apple.homeeventsd", HEALTH, "HomeKit"),
    job("com.apple.fitnesscoachingd", HEALTH, "Fitness coaching"),
    job("com.apple.fitnessintelligenced", HEALTH, "Fitness coaching"),
    job("com.apple.appstored", STORE, "App Store downloads and updates; `install` uses installd, which is kept"),
    job("com.apple.itunesstored", STORE, NO_ACCOUNT),
    job("com.apple.itunescloudd", STORE, NO_ACCOUNT),
    job("com.apple.amsengagementd", STORE, NO_ACCOUNT),
    job("com.apple.ap.adprivacyd", STORE, "App Store ads attribution"),
    job("com.apple.ap.promotedcontentd", STORE, "App Store ads"),
    job("com.apple.cloudd", STORE, "CloudKit sync"),
    job("com.apple.email.maild", STORE, "the Mail app's accounts"),
    job("com.apple.icloudmailagent", STORE, "iCloud Mail"),
    job("com.apple.newsd", STORE, "News"),
    job("com.apple.weatherd", STORE, "Weather and WeatherKit"),
    job("com.apple.passd", STORE, "Wallet and PassKit"),
    job("com.apple.financed", STORE, "FinanceKit"),
    job("com.apple.gamed", STORE, "Game Center"),
    job("com.apple.SafariBookmarksSyncAgent", STORE, "Safari bookmarks sync; Safari and `open_url` work (webbookmarksd is kept)"),
    job("com.apple.followupd", STORE, "Settings' account follow-ups"),
    job("com.apple.remindd", STORE, "Reminders sync"),
    job("com.apple.routined", SOCIAL, NO_SOCIAL),
    job("com.apple.geoanalyticsd", SOCIAL, NO_SOCIAL),
    job("com.apple.navd", SOCIAL, NO_SOCIAL),
    job("com.apple.peopled", SOCIAL, NO_SOCIAL),
    job("com.apple.sociallayerd", SOCIAL, "Shared with You"),
    job("com.apple.ScreenTimeAgent", SCREEN_TIME, NO_SCREEN_TIME),
    job("com.apple.UsageTrackingAgent", SCREEN_TIME, NO_SCREEN_TIME),
    job("com.apple.FamilyControlsAgent", SCREEN_TIME, NO_SCREEN_TIME),
    job("com.apple.nanoregistrylaunchd", NANO, NO_WATCH),
    job("com.apple.addressbooksyncd", NANO, NO_WATCH),
    job("com.apple.bulletindistributord", NANO, NO_WATCH),
    job("com.apple.pairedsyncd", NANO, NO_WATCH),
    job("com.apple.NPKCompanionAgent", WATCH, NO_WATCH),
    job("com.apple.companionappd", WATCH, NO_WATCH),
    job("com.apple.wcd", WATCH, "WatchConnectivity (an app's WCSession never activates)"),
    job("com.apple.brook.brookcompaniond", WATCH, NO_WATCH),
    job("com.apple.findmy.findmylocated", WATCH, "Find My location sharing"),
    job("com.apple.triald", PLATFORM, NO_PLATFORM),
    job("com.apple.mlhostd", PLATFORM, NO_PLATFORM),
    job("com.apple.jetpackassetd", PLATFORM, NO_PLATFORM),
    job("com.apple.replicatord", PLATFORM, NO_PLATFORM),
    job("com.apple.diagnosticextensionsd", PLATFORM, "diagnostic extensions for feedback reports; `logs` reads diagnosticd, which is kept"),
    measured(
        "com.apple.linkd",
        "App Intents: it runs donotdisturbd's Focus-filter first-launch task, which starts the Calendar, Safari and Messages intents \
         extensions and Calendar itself 13-38 s after the boot",
        "~8 CPU-s, the burst that held the settle window open (iOS 27.2, docs/farm.md)",
        "App Intents and App Shortcuts, Focus filters",
    ),
    measured(
        "com.apple.nanotimekitcompaniond",
        "watch faces, with no watch paired",
        "5.0 CPU-s in a slim clone's first 120 s on iOS 27.2, 1.6 on 18.6 (docs/farm.md)",
        NO_WATCH,
    ),
    job("com.apple.nanoprefsyncd.2", "watch settings sync, with no watch paired", NO_WATCH),
    measured(
        "com.apple.dataaccess.dataaccessd",
        "Exchange, CalDAV and CardDAV account sync, with no such accounts",
        "4.7 CPU-s in a slim clone's first 120 s on iOS 27.2, 0.4 on 18.6 (docs/farm.md)",
        "Exchange, CalDAV and CardDAV accounts",
    ),
    measured(
        "com.apple.Safari.passwordbreachd",
        "Safari's breached-password lookups",
        "1.42 CPU-s in a stock boot's burst 5-7 minutes after settling (iOS 27.2, #199)",
        "Safari's compromised-password warnings",
    ),
    job("com.apple.activitysharingd", FITNESS, "Fitness activity sharing"),
    job("com.apple.activityawardsd", FITNESS, "Fitness awards"),
    job("com.apple.fitcore", FITNESS, "Fitness+"),
    measured(
        "com.apple.StatusKitAgent",
        "Focus status sharing",
        "2.8 CPU-s in a slim clone's first 120 s on iOS 18.6, most of it after 20 s (docs/farm.md)",
        "Focus status sharing; Focus itself stays (donotdisturbd is kept)",
    ),
    measured("com.apple.avatarsd", "Memoji", LATE12, "Memoji"),
    measured("com.apple.modelcatalogd", "Apple Intelligence's model catalog", LATE12, "Apple Intelligence model downloads"),
    measured("com.apple.familynotification", "Family Sharing alerts", LATE12, "Family Sharing alerts"),
    measured(
        "com.apple.remotemanagementd",
        "MDM and declarative device management, with no MDM server on a test device; it starts ~14 subscriber services",
        "~3.5 CPU-s from its subscribers (AccountSubscriber, ExtensibleSSO, ASConfiguration, NetworkExtension) in a slim clone's first 3 minutes, \
         6.7 CPU-s in a stock boot's burst 5-7 minutes after settling (iOS 27.2, N=1, #199)",
        "MDM enrollment and managed profiles",
    ),
    measured(
        "com.apple.AppSSODaemon",
        "Extensible SSO, with no identity provider configured on a test device",
        "0.3 CPU-s in a slim clone's first 13 minutes, 0.48 CPU-s with GSSCred in a stock boot's burst (iOS 27.2, N=1, #199)",
        "Extensible SSO sign-in",
    ),
    measured(
        "com.apple.GSSCred",
        "Kerberos credential cache, with no Kerberos realm on a test device",
        "0.2 CPU-s in a slim clone's first 13 minutes (iOS 27.2, N=1, #199)",
        "Kerberos sign-in",
    ),
    measured(
        "com.apple.finhealthd",
        "FinanceKit's health data, the daemon financed (off already) feeds",
        "0.3 CPU-s in a slim clone's first 13 minutes (iOS 27.2, N=1, #199)",
        "FinanceKit health data",
    ),
    measured(
        "com.apple.healthcontentd",
        "Health content downloads, with healthd (off already) and no Apple Account",
        "0.63 CPU-s with finhealthd in a stock boot's burst 5-7 minutes after settling (iOS 27.2, #199)",
        "Health content downloads",
    ),
    measured(
        "com.apple.ScreenTimeSettingsAgent",
        "Screen Time's settings pane, beside the Screen Time agents `slim` turns off already",
        "1.8 CPU-s in a slim clone's first 13 minutes (iOS 27.2, N=1, #199)",
        "the Screen Time settings pane",
    ),
    measured(
        "com.apple.searchd",
        "Spotlight's CoreSpotlight index, which nothing a test drives searches",
        "10.5 MB; with the four of #2735 off, fileproviderd (6.3) and filecoordinationd (3.7) no longer start either (phys_footprint of a settled slim clone, median of 3 against 3; smoke numbers, iOS 27.2, loaded host, #2735)",
        "Spotlight search results and apps' CoreSpotlight indexing; the Spotlight pill still opens",
    ),
    measured(
        "com.apple.fileindexerd",
        "Spotlight's file indexer, beside searchd",
        "6.3 MB (phys_footprint of a settled slim clone, median of 3 against 3; smoke numbers, iOS 27.2, loaded host, #2735)",
        "Spotlight search of files",
    ),
    measured(
        "com.apple.accessibility.axassetsd",
        "accessibility asset downloads, and with it the three speech-synthesis units (MacinTalk, Siri and Maui AUSP) \
         that start at boot",
        "10.4 MB, and 22.4 MB for the three speech units (phys_footprint of a settled slim clone, median of 3 against 3; smoke numbers, iOS 27.2, loaded host, #2735)",
        "VoiceOver and Spoken Content voice downloads and speech; the accessibility tree AutoMobile reads stays \
         (AccessibilityUIServer is kept)",
    ),
    measured(
        "com.apple.amsaccountsd",
        "Apple Media Services accounts, with no Apple Account on a test device (amsengagementd is off already)",
        "9.2 MB, and SetStoreUpdateService (5.2) no longer starts (phys_footprint of a settled slim clone, median of 3 against 3; smoke numbers, iOS 27.2, loaded host, #2735)",
        NO_ACCOUNT,
    ),
    measured(
        "com.apple.mediaremoted",
        "Now Playing and remote commands: the lock screen and Control Center media controls, system UI a test doesn't drive",
        CUT3,
        "Now Playing info and remote-command (headphone, lock screen) controls; an app's playback goes through the audio daemons, \
         which are kept",
    ),
    measured(
        "com.apple.mobiletimerd",
        "alarms and timers, with no Clock app in the simulator; it is the other sleepd client that spins when sleepd is off",
        CUT3,
        "AlarmKit alarms and timers; AutoMobile's time zone change writes `com.apple.mobiletimerd`'s defaults through cfprefsd, \
         which is kept",
    ),
    measured(
        "com.apple.biomed",
        "Biome's on-device event streams, which feed Siri and suggestions (off already)",
        CUT3,
        "Biome streams, which no app API reads; Siri and suggestions are off already",
    ),
    measured(
        "com.apple.intelligencetasksd",
        "Apple Intelligence's background maintenance tasks (sets, stream pruning, Spotlight verification): on iOS 27.2 every \
         task it is handed traps at launch in `XPCPeerRequirement.hasEntitlement`, and launchd respawns it 10 s apart while the \
         task stays due, slim or not (#3195)",
        "its crash loop: 3-6 crashes a minute for the first 2-3 minutes after a boot on a device whose daily tasks are due, then \
         one every few minutes, each a respawn and a host crash report (iOS 27.2, #3195, docs/farm.md)",
        "Apple Intelligence's maintenance tasks, which crash on iOS 27.2 without it; AutoMobile's catalog-cpu profile cuts it too",
    ),
    measured(
        "com.apple.askpermissiond",
        "Ask to Buy requests, with no Family Sharing group on a test device",
        ACCOUNT3,
        "Ask to Buy requests",
    ),
    measured("com.apple.ind", "iCloud's sign-in and storage notices, with no Apple Account on a test device", ACCOUNT3, "iCloud notices"),
    measured(
        "com.apple.cdpd",
        "iCloud's data protection (the iCloud Keychain circle), with no Apple Account on a test device",
        ACCOUNT3,
        "iCloud Keychain and end-to-end encrypted iCloud data; the device's own keychain stays (securityd is kept)",
    ),
    measured(
        "com.apple.appleaccountd",
        "the Apple Account's services (sign-in state, recovery contacts, inheritance), with no Apple Account on a test device",
        ACCOUNT6,
        "signing in to an Apple Account in Settings; iCloud sync is off already (cloudd)",
    ),
    measured(
        "com.apple.featureaccessd",
        "iCloud subscription features, with no Apple Account on a test device",
        ACCOUNT6,
        "iCloud+ features",
    ),
    measured(
        "com.apple.ManagedSettingsAgent",
        "Screen Time's and parental controls' restrictions, beside the Screen Time agents `slim` turns off already",
        ACCOUNT6,
        "the ManagedSettings framework: an app's shields and restrictions don't apply",
    ),
];

/// The `automobile` profile: what AutoMobile turns off by default in every iOS simulator it creates,
/// before the first boot (its `minimal` pre-boot lean profile, the default of
/// `AUTOMOBILE_IOS_PREBOOT_LEAN_PROFILE`; kaeawc/auto-mobile `SimulatorPrebootProfile.ts` and
/// `iosDeviceResourceCatalog.ts`). Three jobs, the same labels in the same groups: a device simee
/// provisions this way starts as one AutoMobile provisioned would. The savings are AutoMobile's
/// measurements (iOS 27.0, iPhone 18 Pro, CPU-seconds over a first boot's 600 s; its devlog
/// `2026-10-24-simulator-load-reduction-measurements.md`); docs/research/automobile-ios-defaults.md
/// compares it with [`SLIM`], which holds two of the three.
pub const AUTOMOBILE: &[Job] = &[
    measured(
        "com.apple.PosterBoard",
        "Home and Lock Screen wallpaper rendering: PosterBoard and its poster extensions (AutoMobile's `wallpaperRendering`)",
        "first boot 591 against 775 CPU-s, -25 % on its own (AutoMobile, iOS 27.0)",
        "the wallpaper doesn't render (home and lock screen draw without it) and can't be edited; widgets and Live Activities are separate",
    ),
    measured(
        "com.apple.chronod",
        "widget timelines (AutoMobile's `widgets`)",
        "-23 % of first-boot CPU-s on its own (AutoMobile, iOS 27.0)",
        "home and lock screen widgets, app widgets included, don't refresh",
    ),
    measured(
        "com.apple.liveactivitiesd",
        "Live Activities and Dynamic Island updates (AutoMobile's `liveActivities`)",
        "with the two above: first boot 442 against 775 CPU-s, -43 %, quiet 100 s sooner (AutoMobile, iOS 27.0)",
        "Live Activities and the Dynamic Island don't update: leave this profile off to test them",
    ),
];

/// Jobs `slim` leaves on though no simee method needs them, for app flows a test may drive; a
/// profile that copies another tool's defaults may turn them off ([`AUTOMOBILE`] turns
/// liveactivitiesd off, as AutoMobile does).
pub const SLIM_KEPT: &[Kept] = &[Kept { label: "com.apple.liveactivitiesd", needed_by: "Live Activities (left on by `slim`)" }];

/// Jobs no profile turns off: what simee's methods reach in the device (pinned per method in
/// `sim-api`'s tests), what AutoMobile reads the screen through, and what common app flows need
/// though a slim clone still spends CPU on them (docs/farm.md).
pub const KEPT: &[Kept] = &[
    Kept {
        label: "com.apple.SpringBoard",
        needed_by: "the home screen: `launch`, `push`, `open_url`, `status_bar`, `appearance`, `carplay`",
    },
    Kept { label: "com.apple.backboardd", needed_by: "input and the display: `type`, `hardware_keyboard`, `appearance`" },
    Kept { label: "com.apple.InputUI", needed_by: "the keyboard: `type`, `hardware_keyboard`, `keyboard_language`, `keyboard_layout`" },
    Kept { label: "com.apple.TextInput.kbd", needed_by: "the keyboard: `type`, `keyboard_language`, `keyboard_layout`" },
    Kept { label: "com.apple.pasteboard.pasted", needed_by: "the pasteboard: `type` pastes text the US key map lacks" },
    Kept { label: "com.apple.AccessibilityUIServer", needed_by: "AutoMobile reads the screen through accessibility" },
    Kept { label: "com.apple.mobile.installd", needed_by: "`install`, `apps`" },
    Kept { label: "com.apple.lsd", needed_by: "`install`, `apps`, `open_url`" },
    Kept { label: "com.apple.runningboardd", needed_by: "`launch`" },
    Kept { label: "com.apple.tccd", needed_by: "`privacy`" },
    Kept { label: "com.apple.usernotificationsd", needed_by: "`push`" },
    Kept { label: "com.apple.apsd", needed_by: "`push`" },
    Kept { label: "com.apple.locationd", needed_by: "`location`" },
    Kept { label: "com.apple.sharingd", needed_by: "kept on purpose with the app-flow daemons (docs/farm.md)" },
    Kept { label: "com.apple.WebBookmarks.webbookmarksd", needed_by: "Safari: `open_url`" },
    Kept { label: "com.apple.swcd", needed_by: "universal links: `app_links` and `open_url {route: \"app\"}` on iOS" },
    Kept { label: "com.apple.assetsd", needed_by: "the photo library and the photos picker" },
    Kept {
        label: "com.apple.assistantd",
        needed_by: "settling a golden on iOS 26.5: without it the first boot never stores the Offline Dictation Status \
                    preference and Spotlight loops on dictation availability (~90 % of a core) in the golden and every \
                    clone (#2736, docs/farm.md); it runs on demand and idles once that is written",
    },
    Kept { label: "com.apple.syslogd", needed_by: "`logs`" },
    Kept { label: "com.apple.logd", needed_by: "`logs`" },
    Kept { label: "com.apple.diagnosticd", needed_by: "the log stream `logs` reads" },
    Kept { label: "com.apple.configd_sim", needed_by: "networking: `network_shape`" },
    Kept { label: "com.apple.nsurlsessiond", needed_by: "networking: `network_shape`" },
    Kept { label: "com.apple.carkitd", needed_by: "`carplay`" },
    Kept { label: "com.apple.CarPlayApp", needed_by: "`carplay`" },
    Kept { label: "com.apple.CoreAuthentication.daemon", needed_by: "`biometric`" },
    Kept { label: "com.apple.systemstatusd", needed_by: "`status_bar`, `clear_status_bar`" },
    Kept { label: "com.apple.notifyd", needed_by: "`notify`, `memory_warning`, `biometric`, `keyboard_layout`" },
    Kept { label: "com.apple.securityd", needed_by: "`reset_keychain`" },
    Kept {
        label: "com.apple.cfprefsd.xpc.daemon",
        needed_by: "`defaults_read`, `defaults_write`, `keyboard_language`, `appearance`, `content_size`",
    },
    Kept { label: "com.apple.audio.systemsoundserver-simd", needed_by: "`audio_volume`" },
    Kept {
        label: "com.apple.sleepd",
        needed_by: "settling: without it SpringBoard and mobiletimerd retry its mach service in a tight loop on every later boot \
                    (~350 % of a core) and the device never settles (iOS 27.2, docs/farm.md)",
    },
    Kept {
        label: "com.apple.dmd",
        needed_by: "the boot: without it datamigrator often never ends on iOS 26.5, and the boot never finishes (docs/farm.md, #2735)",
    },
    Kept { label: "com.apple.donotdisturbd", needed_by: "notification delivery and Focus" },
    Kept {
        label: "com.apple.AuthenticationServicesCore.AuthenticationServicesAgent",
        needed_by: "password AutoFill and passkeys (#223's keep-list idea would let a farm drop it)",
    },
    Kept { label: "com.apple.telephonyutilities.callservicesd", needed_by: "CallKit" },
    Kept { label: "com.apple.calaccessd", needed_by: "EventKit" },
    Kept { label: "com.apple.mobileassetd", needed_by: "keyboard and font assets" },
    Kept { label: "com.apple.identityservicesd", needed_by: "kept on purpose with the app-flow daemons (docs/farm.md)" },
];

/// The `slim-wallpaper` profile: [`SLIM`] with PosterBoard left on, so the home and lock screens
/// have their wallpaper (#2736). `sim-api` stops the poster extensions once the device settles
/// ([`is_poster_extension`]); docs/farm.md has what that costs.
pub const SLIM_WALLPAPER: &[Job] = match SLIM.split_first() {
    Some((_, rest)) => rest,
    None => SLIM,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn job(label: &'static str) -> Job {
        Job { label, why: "why", saves: "", breaks: "nothing a test uses" }
    }

    #[test]
    fn the_slim_table_passes_its_own_check() {
        assert_eq!(check(SLIM, KEPT), Ok(()));
        assert_eq!(SLIM.len(), 93);
        // Every entry says what it does and what goes without it; a measured saving is optional
        // (scripts/bench/ios-slim.sh measures one job at a time).
        assert!(SLIM.iter().all(|j| !j.why.is_empty() && !j.breaks.is_empty()));
        assert!(KEPT.iter().all(|k| !k.needed_by.is_empty()));
    }

    #[test]
    fn the_six_jobs_added_for_the_settle_research_are_the_tables_tail() {
        // #199's 2026-12-04 research: none is a foreground job, so settle time doesn't move; each
        // is off a slim clone's background CPU and none is reached by a simee method or AutoMobile.
        let tail = [
            "com.apple.remotemanagementd",
            "com.apple.AppSSODaemon",
            "com.apple.GSSCred",
            "com.apple.finhealthd",
            "com.apple.healthcontentd",
            "com.apple.ScreenTimeSettingsAgent",
        ];
        let labels: [&str; SLIM.len()] = labels(SLIM);
        assert_eq!(labels[73..79], tail);
        assert!(SLIM[73..79].iter().all(|j| !j.saves.is_empty()));
        assert!(tail.iter().all(|t| KEPT.iter().chain(SLIM_KEPT).all(|k| k.label != *t)));
    }

    #[test]
    fn the_four_jobs_ranked_by_footprint_are_the_tables_tail() {
        // #2735: a settled slim clone's remaining daemons ranked by phys_footprint (iOS 27.2); these
        // four booted, settled and kept the accessibility tree and taps working without them. The
        // other five tried with them (rapportd, familycircled, syncdefaultsd, clipserviced,
        // nanoregistryd) left CoreSimulator's boot status unfinished, so they stay on.
        let tail = ["com.apple.searchd", "com.apple.fileindexerd", "com.apple.accessibility.axassetsd", "com.apple.amsaccountsd"];
        let labels: [&str; SLIM.len()] = labels(SLIM);
        assert_eq!(labels[79..83], tail);
        assert!(SLIM[79..83].iter().all(|j| !j.saves.is_empty()));
        assert!(tail.iter().all(|t| KEPT.iter().chain(SLIM_KEPT).all(|k| k.label != *t)));
        for kept in [
            "com.apple.rapportd",
            "com.apple.familycircled",
            "com.apple.syncdefaultsd",
            "com.apple.ClipServices.clipserviced",
            "com.apple.nanoregistryd",
        ] {
            assert!(SLIM.iter().all(|j| j.label != kept), "{kept}");
        }
    }

    #[test]
    fn the_three_jobs_the_cut_column_chose_are_the_tables_tail() {
        // #2735's cut/keep/replace column (docs/farm.md): of the top 30 by footprint, the three
        // largest that no simee method, AutoMobile tool or common app flow reaches. Off on a slim
        // clone, it booted, settled, passed the AutoMobile harness and read Settings and Maps.
        let tail = ["com.apple.mediaremoted", "com.apple.mobiletimerd", "com.apple.biomed"];
        let labels: [&str; SLIM.len()] = labels(SLIM);
        assert_eq!(labels[83..86], tail);
        assert!(SLIM[83..86].iter().all(|j| !j.saves.is_empty() && !j.breaks.is_empty()));
        assert!(tail.iter().all(|t| KEPT.iter().chain(SLIM_KEPT).all(|k| k.label != *t)));
        // The column's keeps among the untried: app flows (MapKit, background tasks,
        // ManagedConfiguration) and the home screen's icons stay on.
        for kept in [
            "com.apple.geod",
            "com.apple.dasd",
            "com.apple.managedconfiguration.profiled",
            "com.apple.iconservices.iconservicesagent",
            "com.apple.identityservicesd",
        ] {
            assert!(SLIM.iter().all(|j| j.label != kept), "{kept}");
        }
    }

    #[test]
    fn the_three_account_jobs_are_off_and_dmd_which_the_boot_needs_is_not() {
        // #2735 on iOS 26.5: each of the four was off alone for 3 boots. With dmd off 2 never finished
        // (datamigrator stayed up); with any of the others off all did.
        let labels: [&str; SLIM.len()] = labels(SLIM);
        assert_eq!(labels[87..90], ["com.apple.askpermissiond", "com.apple.ind", "com.apple.cdpd"]);
        assert!(KEPT.iter().any(|k| k.label == "com.apple.dmd"));
    }

    #[test]
    fn the_account_and_restriction_jobs_are_the_tables_tail() {
        // #2735 on iOS 26.5: each off alone, 3 of 3 boots finished. appprotectiond's and managedassetsd's
        // did too, and they stay on: app launches may ask the first, and what needs the second isn't known.
        let labels: [&str; SLIM.len()] = labels(SLIM);
        assert_eq!(labels[90..], ["com.apple.appleaccountd", "com.apple.featureaccessd", "com.apple.ManagedSettingsAgent"]);
        for kept in ["com.apple.appprotectiond", "com.apple.managedassetsd"] {
            assert!(SLIM.iter().all(|j| j.label != kept), "{kept}");
        }
    }

    #[test]
    fn intelligencetasksd_is_off_so_its_ios_27_2_crash_loop_never_starts() {
        // #3195: on iOS 27.2 intelligencetasksd traps (`XPCPeerRequirement.hasEntitlement`) on
        // every background task it is handed, on a default clone as on a slim one, and launchd
        // respawns it 10 s apart while the task stays due.
        let job = &SLIM[86];
        assert_eq!(job.label, "com.apple.intelligencetasksd");
        assert!(!job.saves.is_empty() && !job.breaks.is_empty());
        assert!(KEPT.iter().chain(SLIM_KEPT).all(|k| k.label != job.label));
        // The scheduler that hands it the task stays on (background tasks are an app flow), and
        // so do the Apple Intelligence jobs `slim` already cut, beside it.
        assert!(SLIM.iter().all(|j| j.label != "com.apple.dasd"));
        for off in ["com.apple.generativeexperiencesd", "com.apple.modelcatalogd", "com.apple.biomed"] {
            assert!(SLIM.iter().any(|j| j.label == off), "{off}");
        }
        // AutoMobile's minimal profile doesn't carry it.
        assert!(AUTOMOBILE.iter().all(|j| j.label != job.label));
    }

    #[test]
    fn the_labels_are_the_tables_in_order() {
        let labels: [&str; SLIM.len()] = labels(SLIM);
        assert!(labels.iter().zip(SLIM).all(|(l, j)| *l == j.label));
        assert_eq!((labels[0], labels[78]), ("com.apple.PosterBoard", "com.apple.ScreenTimeSettingsAgent"));
    }

    #[test]
    fn slim_wallpaper_is_slim_with_posterboard_on() {
        let with: [&str; SLIM.len()] = labels(SLIM);
        let without: [&str; SLIM_WALLPAPER.len()] = labels(SLIM_WALLPAPER);
        assert_eq!(with[1..], without);
        assert!(!without.contains(&"com.apple.PosterBoard"));
        assert_eq!(check(SLIM_WALLPAPER, KEPT), Ok(()));
    }

    #[test]
    fn only_the_runtimes_poster_extensions_are_poster_extensions() {
        // Paths as iOS 27.2 ran them.
        let root = "/Library/Developer/CoreSimulator/Profiles/Runtimes/iOS 27.2.simruntime/Contents/Resources/RuntimeRoot";
        for yes in [
            "/Applications/EmojiPoster.app/Extensions/EmojiPosterExtension.appex/EmojiPosterExtension",
            "/Applications/UnityPosterApp.app/Extensions/Unity2025Poster.appex/Unity2025Poster",
            "/System/Library/ExtensionKit/Extensions/PhotosPosterProvider.appex/PhotosPosterProvider",
            "/System/Library/PrivateFrameworks/AmbientUI.framework/PlugIns/InfographPoster.appex/InfographPoster",
        ] {
            assert!(is_poster_extension(&format!("{root}{yes}")), "{yes}");
        }
        for no in [
            "/Applications/PosterBoard.app/PosterBoard",
            "/System/Library/Frameworks/Contacts.framework/Support/postersyncd",
            "/System/Library/CoreServices/SpringBoard.app/SpringBoard",
        ] {
            assert!(!is_poster_extension(&format!("{root}{no}")), "{no}");
        }
        assert!(!is_poster_extension("/data/Containers/Bundle/Application/1/My.app/PlugIns/MyPoster.appex/MyPoster"), "an app's own");
        assert!(!is_poster_extension("Poster") && !is_poster_extension(""));
    }

    #[test]
    fn an_unknown_or_unsafe_entry_is_rejected() {
        let kept = [Kept { label: "com.apple.sleepd", needed_by: "settling" }];
        assert_eq!(check(&[job("com.apple.a"), job("com.apple.b")], &kept), Ok(()));
        // Not an Apple launchd label: a typo, another vendor's, a bare prefix, a space or a quote.
        for bad in ["com.aple.a", "org.example.a", "com.apple.", "com.apple.a b", "com.apple.a\"", "", "a"] {
            assert_eq!(check(&[job(bad)], &kept), Err(Rejected::Label(bad)), "{bad:?}");
        }
        assert_eq!(check(&[job("com.apple.a"), job("com.apple.a")], &kept), Err(Rejected::Twice("com.apple.a")));
        assert_eq!(check(&[job("com.apple.sleepd")], &kept), Err(Rejected::Kept("com.apple.sleepd")));
        let silent = Job { why: "", ..job("com.apple.a") };
        assert_eq!(check(&[silent], &kept), Err(Rejected::Undocumented("com.apple.a")));
        let unsafe_note = Job { breaks: "", ..job("com.apple.a") };
        assert_eq!(check(&[unsafe_note], &kept), Err(Rejected::Undocumented("com.apple.a")));
        // The keep list is checked too.
        let kept_twice = [kept[0], kept[0]];
        assert_eq!(check(&[], &kept_twice), Err(Rejected::Twice("com.apple.sleepd")));
        assert_eq!(check(&[], &[Kept { label: "sleepd", needed_by: "x" }]), Err(Rejected::Label("sleepd")));
        assert_eq!(check(&[], &[Kept { label: "com.apple.sleepd", needed_by: "" }]), Err(Rejected::Undocumented("com.apple.sleepd")));
        assert_eq!(
            Rejected::Kept("com.apple.sleepd").to_string(),
            "com.apple.sleepd is on the keep list: something simee or AutoMobile uses needs it"
        );
    }

    #[test]
    fn the_automobile_table_is_automobiles_minimal_profile() {
        assert_eq!(check(AUTOMOBILE, KEPT), Ok(()));
        // AutoMobile's `minimal`: wallpaperRendering, widgets, liveActivities, one label each.
        let labels: [&str; AUTOMOBILE.len()] = labels(AUTOMOBILE);
        assert_eq!(labels, ["com.apple.PosterBoard", "com.apple.chronod", "com.apple.liveactivitiesd"]);
        // Every entry is measured (by AutoMobile) and says what goes without it.
        assert!(AUTOMOBILE.iter().all(|j| !j.why.is_empty() && !j.saves.is_empty() && !j.breaks.is_empty()));
        // slim already holds the first two, and leaves Live Activities on.
        assert!(labels[..2].iter().all(|l| SLIM.iter().any(|j| j.label == *l)));
        assert_eq!(check(SLIM, SLIM_KEPT), Ok(()));
        assert_eq!(check(AUTOMOBILE, SLIM_KEPT), Err(Rejected::Kept("com.apple.liveactivitiesd")));
        // A job is kept by one list or the other, never both.
        assert!(SLIM_KEPT.iter().all(|s| KEPT.iter().all(|k| k.label != s.label)));
    }

    #[test]
    fn assistantd_stays_on_so_a_slim_golden_settles_on_ios_26_5() {
        // #2736: on iOS 26.5 a golden first booted without assistantd never stores the Offline
        // Dictation Status preference, and Spotlight's search header loops on dictation
        // availability (~90 % of a core, with diagnosticd as busy logging it) in the golden and
        // in every clone until assistantd runs and writes it.
        assert!(KEPT.iter().any(|k| k.label == "com.apple.assistantd"));
        assert!(SLIM.iter().all(|j| j.label != "com.apple.assistantd"));
        // The rest of Siri stays off.
        for off in ["com.apple.assistant_cdmd", "com.apple.corespeechd", "com.apple.siriactionsd"] {
            assert!(SLIM.iter().any(|j| j.label == off), "{off}");
        }
    }

    #[test]
    fn the_jobs_this_issue_keeps_stay_kept() {
        // Heavy, but app flows reach them (docs/farm.md); sleepd's absence spins SpringBoard.
        for label in [
            "com.apple.sleepd",
            "com.apple.AuthenticationServicesCore.AuthenticationServicesAgent",
            "com.apple.diagnosticd",
            "com.apple.donotdisturbd",
            "com.apple.carkitd",
        ] {
            assert!(KEPT.iter().any(|k| k.label == label), "{label}");
            assert!(SLIM.iter().all(|j| j.label != label), "{label}");
        }
    }
}
