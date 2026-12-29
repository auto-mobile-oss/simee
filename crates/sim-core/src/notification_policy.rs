//! `notification_policy` (#2472): who may listen to, and silence, an Android device's
//! notifications, and whether an app may post. Listeners are read from the secure setting that
//! holds them, do-not-disturb access from `dumpsys notification`'s condition providers (see
//! [`policy_access`]), and both are changed with `cmd notification`; an app's posting is the
//! `POST_NOTIFICATIONS` runtime permission from API 33 (`pm grant|revoke`, which the permission
//! controller mirrors into the `POST_NOTIFICATION` app op) and the bare app op below it. `cmd`
//! exits 0 on failure, so output is what says whether a command worked. Values reaching the
//! guest's shell are validated and single quoted.

use serde_json::{Value, json};

use crate::intent::quote;

/// The secure setting holding the enabled listeners' components, colon separated.
pub const LISTENERS_SETTING: &str = "enabled_notification_listeners";
/// The secure setting that held the packages with do-not-disturb access, colon separated, through
/// API 30; an API 36 image no longer writes it (#2932), so it is read only where
/// [`policy_access`] finds no section to read.
pub const POLICY_ACCESS_SETTING: &str = "enabled_notification_policy_access_packages";

/// The runtime permission that gates an app's posting from API 33.
pub const POST_PERMISSION: &str = "android.permission.POST_NOTIFICATIONS";
/// The first API level with [`POST_PERMISSION`]: from it, `pm grant|revoke` changes an app's
/// posting (setting only the app op there is undone when the permission controller resyncs it).
pub const POST_PERMISSION_API: u32 = 33;

/// `pm grant|revoke <package> android.permission.POST_NOTIFICATIONS`.
pub fn permission_command(package: &str, grant: bool) -> String {
    format!("pm {} {} {}", if grant { "grant" } else { "revoke" }, quote(package), quote(POST_PERMISSION))
}

/// The shell command that reads an app's permissions (`dumpsys package`).
pub fn package_command(package: &str) -> String {
    format!("dumpsys package {}", quote(package))
}

/// Whether an app may post: the `POST_NOTIFICATION` op's effective mode allows it, where
/// `dumpsys package` lists [`POST_PERMISSION`] it is granted, and the app's importance in
/// `dumpsys notification` (see [`app_importance`]) isn't `NONE` (blocked).
pub fn posting_enabled(op_mode: &str, granted: Option<bool>, importance: Option<&str>) -> bool {
    !matches!(op_mode, "ignore" | "deny" | "errored") && granted != Some(false) && importance != Some("NONE")
}

/// The shell command that reads secure setting `key`.
pub fn read_setting_command(key: &str) -> String {
    format!("settings get secure {}", quote(key))
}

/// A colon separated setting value as a list; `null` and empty are no entries.
pub fn parse_list(out: &str) -> Vec<String> {
    let v = out.trim();
    if v == "null" { Vec::new() } else { v.split(':').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect() }
}

/// `component` if it is `package/class` (the class may start with `.` and hold `$`).
pub fn component(c: &str) -> Result<&str, String> {
    let ok = c.split_once('/').is_some_and(|(pkg, class)| {
        crate::wear::package_name(pkg).is_ok()
            && !class.is_empty()
            && class.len() <= 256
            && class.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '$'))
    });
    if ok { Ok(c) } else { Err(format!("`{c}` isn't a component (like com.example.app/.NotificationService)")) }
}

/// The listener's component as the setting stores it (`pkg/pkg.Class`), so a short class name
/// compares equal to what was read back.
pub fn expand_component(c: &str) -> String {
    match c.split_once('/') {
        Some((pkg, class)) if class.starts_with('.') => format!("{pkg}/{pkg}{class}"),
        _ => c.to_owned(),
    }
}

/// `cmd notification allow_listener|disallow_listener <component>`.
pub fn listener_command(component: &str, allow: bool) -> String {
    format!("cmd notification {} {}", if allow { "allow_listener" } else { "disallow_listener" }, quote(component))
}

/// `cmd notification allow_dnd|disallow_dnd <package>`.
pub fn dnd_command(package: &str, allow: bool) -> String {
    format!("cmd notification {} {}", if allow { "allow_dnd" } else { "disallow_dnd" }, quote(package))
}

/// The packages user 0 granted do-not-disturb access, from `dumpsys notification`'s `Allowed
/// condition providers:` list (ManagedServices' approvals for the condition providers, which is
/// where `cmd notification allow_dnd` and `NotificationManager.setNotificationPolicyAccessGranted`
/// record the grant on every API level; an API 36 image no longer mirrors it into
/// [`POLICY_ACCESS_SETTING`], #2932). Only the `isPrimary: true` entries count: the secondary ones
/// are listeners' and assistants' packages, which hold access through those roles and which the
/// setting never listed. `None` when the dump has no such list.
pub fn policy_access(dump: &str) -> Option<Vec<String>> {
    let mut lines = dump.lines().skip_while(|l| l.trim() != "Allowed condition providers:");
    let header = lines.next()?;
    let depth = header.len() - header.trim_start().len();
    let mut out = Vec::new();
    for line in lines.take_while(|l| l.trim().is_empty() || l.len() - l.trim_start().len() > depth) {
        // `com.a:com.b (user: 0 isPrimary: true)`
        let Some((list, tags)) = line.trim().rsplit_once(" (") else { continue };
        let tags: Vec<&str> = tags.trim_end_matches(')').split_whitespace().collect();
        let tag = |k: &str| tags.windows(2).find(|w| w[0] == k).map(|w| w[1]);
        if tag("user:") == Some("0") && tag("isPrimary:") == Some("true") {
            out.extend(parse_list(list));
        }
    }
    Some(out)
}

/// Why `cmd notification` refused, if its output says so (it exits 0 either way).
pub fn refusal(out: &str) -> Option<String> {
    out.lines()
        .map(str::trim)
        .find(|l| {
            l.starts_with("Error")
                || l.starts_with("Unknown")
                || l.contains("Exception")
                || l.starts_with("Usage")
                || l.starts_with("usage")
                || l.contains("not found")
        })
        .map(str::to_owned)
}

/// One channel of an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    pub id: String,
    pub name: Option<String>,
    pub importance: Option<i32>,
}

impl Channel {
    pub fn to_json(&self) -> Value {
        json!({"id": self.id, "name": self.name, "importance": self.importance})
    }
}

/// Whether `text` (a line, its indent trimmed) starts `package`'s record in `dumpsys
/// notification`: `AppSettings: com.example.app (10153) importance=NONE userSet=false` as
/// PreferencesHelper prints it (API 36), or the bare `com.example.app (10153) …` of older dumps.
fn is_record(text: &str, package: &str) -> bool {
    text.strip_prefix("AppSettings: ").unwrap_or(text).strip_prefix(package).is_some_and(|rest| rest.starts_with(" ("))
}

/// `package`'s importance on its record line in `dumpsys notification` (`NONE` when its
/// notifications are blocked, `DEFAULT`, …), if the line has one: PreferencesHelper prints it only
/// when it isn't unspecified.
pub fn app_importance(dump: &str, package: &str) -> Option<String> {
    let line = dump.lines().map(str::trim_start).find(|t| is_record(t, package))?;
    line.split_whitespace().find_map(|w| w.strip_prefix("importance=")).map(str::to_owned)
}

/// Whether `dump` is a whole `dumpsys notification` as far as its apps go: an empty one, or one cut
/// before the end of the `Ranking Config` that lists them, says nothing of an app by not having it.
pub fn whole(dump: &str) -> Result<(), String> {
    let ranking = dump.split_once("Current Notification Manager state:").and_then(|(_, rest)| rest.split_once("Ranking Config:"));
    match ranking.is_some_and(|(_, rest)| rest.contains("Notification listeners:")) {
        true => Ok(()),
        false => Err("`dumpsys notification` printed no whole notification state".to_owned()),
    }
}

/// `package`'s channels in `dumpsys notification`, but for those the app deleted: the `NotificationChannel{mId='…', mName=…,
/// mImportance=N …}` lines under the app's own record (see `is_record`), up to the next line
/// indented no deeper than that record.
pub fn parse_channels(dump: &str, package: &str) -> Vec<Channel> {
    let mut out = Vec::new();
    let mut depth = None;
    for line in dump.lines() {
        let indent = line.len() - line.trim_start().len();
        let text = line.trim_start();
        match depth {
            None if is_record(text, package) => depth = Some(indent),
            Some(d) if !text.is_empty() && indent <= d => depth = is_record(text, package).then_some(indent),
            Some(_) => {
                if let Some(start) = text.find("NotificationChannel{") {
                    let body = &text[start..];
                    // Android keeps a deleted channel, with what the user chose for it, for when the app makes it again.
                    if body.contains("mDeleted=true") {
                        continue;
                    }
                    if let Some(id) = between(body, "mId='", "'") {
                        let name = body.split_once("mName=").map(|(_, r)| r.split(", m").next().unwrap_or(r).trim().to_owned());
                        let importance = body
                            .split_once("mImportance=")
                            .and_then(|(_, r)| r.split(|c: char| !c.is_ascii_digit() && c != '-').next())
                            .and_then(|n| n.parse().ok());
                        out.push(Channel { id: id.to_owned(), name, importance });
                    }
                }
            }
            None => {}
        }
    }
    out
}

fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let (_, rest) = s.split_once(open)?;
    rest.split_once(close).map(|(v, _)| v)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// API 36 and 37.0 keep a channel the app deleted, blocked as it was (2026-12-29; the line cut to what is read).
    #[test]
    fn a_deleted_channel_is_not_one_of_the_apps() {
        let dump = |deleted: bool| {
            format!(
                "    AppSettings: com.android.shell (2000) importance=DEFAULT userSet=false\n        NotificationChannel{{mId='simee_gone', mName=sim..., mDescription=, mImportance=0, mShowBadge=true, mDeleted={deleted}, mGroup='null'}}\n"
            )
        };
        assert_eq!(parse_channels(&dump(false), "com.android.shell").len(), 1);
        assert!(parse_channels(&dump(true), "com.android.shell").is_empty());
    }

    #[test]
    fn an_empty_or_cut_dump_is_not_whole() {
        let dump = "Current Notification Manager state:\n  Notification List:\n  Ranking Config:\n    AppSettings: a.b (10001)\n  Notification listeners:\n    x\n";
        assert_eq!(whole(dump), Ok(()));
        for cut in ["", "Current Notification Manager state:\n", &dump[..dump.find("AppSettings").expect("there")]] {
            assert!(whole(cut).is_err(), "{cut:?}");
        }
    }

    #[test]
    fn posting_is_the_permission_and_the_op() {
        assert_eq!(permission_command("com.example.app", false), "pm revoke 'com.example.app' 'android.permission.POST_NOTIFICATIONS'");
        assert_eq!(permission_command("com.example.app", true), "pm grant 'com.example.app' 'android.permission.POST_NOTIFICATIONS'");
        assert_eq!(package_command("com.example.app"), "dumpsys package 'com.example.app'");
        assert!(posting_enabled("default", None, None));
        assert!(posting_enabled("allow", Some(true), Some("DEFAULT")));
        assert!(!posting_enabled("ignore", Some(true), None));
        assert!(!posting_enabled("allow", Some(false), None));
        // Blocked in the notification settings: not enabled whatever the op and permission say.
        assert!(!posting_enabled("allow", Some(true), Some("NONE")));
    }

    #[test]
    fn lists_split_on_colons_and_null_is_empty() {
        assert_eq!(parse_list("com.a/.L:com.b/com.b.M\n"), ["com.a/.L", "com.b/com.b.M"]);
        assert!(parse_list("null\n").is_empty());
        assert!(parse_list("\n").is_empty());
    }

    #[test]
    fn components_are_checked_and_expanded() {
        assert!(component("com.example.app/.Svc$Inner").is_ok());
        for bad in [
            "com.example.app",
            "x/.Svc",
            "com.example.app/",
            "com.example.app/.A;reboot",
            "com.example.app/$(reboot)",
            "com.example.app/.A'B",
        ] {
            assert!(component(bad).is_err(), "{bad}");
        }
        assert_eq!(expand_component("com.example.app/.Svc"), "com.example.app/com.example.app.Svc");
        assert_eq!(expand_component("com.example.app/com.x.Svc"), "com.example.app/com.x.Svc");
    }

    #[test]
    fn commands_are_single_quoted() {
        assert_eq!(listener_command("com.a.b/.S$I", true), "cmd notification allow_listener 'com.a.b/.S$I'");
        assert_eq!(dnd_command("com.a.b", false), "cmd notification disallow_dnd 'com.a.b'");
        assert_eq!(read_setting_command(LISTENERS_SETTING), "settings get secure 'enabled_notification_listeners'");
    }

    #[test]
    fn refusals_come_from_the_text() {
        assert!(refusal("Error: Unknown command: nope\n").is_some());
        assert!(refusal("java.lang.IllegalArgumentException: no such component\n").is_some());
        assert_eq!(refusal("Listener allowed\n"), None);
        assert_eq!(refusal(""), None);
    }

    /// `dumpsys notification --noredact`'s listener, assistant and condition provider approvals,
    /// with com.android.chrome given do-not-disturb access and then without it, on each API level
    /// (testdata/dnd-access/README.md).
    #[test]
    fn dnd_access_is_the_primary_condition_provider_approvals() {
        let fixtures = [
            (
                "api36",
                include_str!("../testdata/dnd-access/api36-chrome-allowed.txt"),
                include_str!("../testdata/dnd-access/api36-chrome-disallowed.txt"),
            ),
            (
                "api30",
                include_str!("../testdata/dnd-access/api30-chrome-allowed.txt"),
                include_str!("../testdata/dnd-access/api30-chrome-disallowed.txt"),
            ),
        ];
        for (api, allowed, disallowed) in fixtures {
            let read = |dump: &str| policy_access(dump).unwrap_or_else(|| panic!("{api}: no condition providers"));
            let (on, off) = (read(allowed), read(disallowed));
            assert!(on.iter().any(|p| p == "com.android.chrome"), "{api}: {on:?}");
            assert!(!off.iter().any(|p| p == "com.android.chrome"), "{api}: {off:?}");
            assert_eq!(on.len(), off.len() + 1, "{api}: only chrome changed");
            // Listeners and assistants (theirs and the secondary approvals) aren't counted.
            assert!(on.iter().all(|p| !p.contains('/')), "{api}: {on:?}");
        }
        // API 36's secondary approvals: packages of listeners and the assistant.
        let dump = include_str!("../testdata/dnd-access/api36-chrome-allowed.txt");
        assert!(dump.contains("com.google.android.apps.nexuslauncher (user: 0 isPrimary: false)"));
        assert!(!policy_access(dump).expect("read").iter().any(|p| p == "com.google.android.apps.nexuslauncher"));
    }

    #[test]
    fn dnd_access_reads_user_0_and_an_empty_list() {
        let dump = "  Condition providers:\n    Allowed condition providers:\n      com.a:com.b (user: 0 isPrimary: true)\n      com.c (user: 10 isPrimary: true)\n      com.d (user: 0 isPrimary: false)\n    Has user set:\n      com.e (user: 0 isPrimary: true)\n";
        assert_eq!(policy_access(dump).expect("read"), ["com.a", "com.b"]);
        // No approvals: the list is there and empty.
        assert_eq!(policy_access("    Allowed condition providers:\n    Has user set:\n"), Some(Vec::new()));
        // A dump without the list (a failed or foreign dump) says so.
        assert_eq!(policy_access("Current Notification Manager state:\n"), None);
    }

    // `dumpsys notification --noredact` from an API 36 AVD, trimmed (README.md beside them):
    // com.android.chrome's record in each state.
    const DUMPS: [&str; 4] = [
        include_str!("../testdata/app-ops-api36/dumpsys-notification-1-initial.txt"),
        include_str!("../testdata/app-ops-api36/dumpsys-notification-2-after-revoke.txt"),
        include_str!("../testdata/app-ops-api36/dumpsys-notification-3-after-deny.txt"),
        include_str!("../testdata/app-ops-api36/dumpsys-notification-4-after-grant.txt"),
    ];

    #[test]
    fn the_apps_record_is_its_appsettings_line() {
        for (i, (dump, importance)) in DUMPS.iter().zip(["NONE", "NONE", "NONE", "DEFAULT"]).enumerate() {
            assert_eq!(app_importance(dump, "com.android.chrome").as_deref(), Some(importance), "dump {}", i + 1);
            assert_eq!(app_importance(dump, "com.android.bips").as_deref(), Some("DEFAULT"), "dump {}", i + 1);
            // A record with no importance printed, and an app with no record.
            assert_eq!(app_importance(dump, "com.android.providers.contactkeys"), None, "dump {}", i + 1);
            assert_eq!(app_importance(dump, "com.android.chr"), None, "dump {}", i + 1);
            // The trimmed captures keep no channel lines.
            assert!(parse_channels(dump, "com.android.chrome").is_empty(), "dump {}", i + 1);
        }
    }

    #[test]
    fn channels_are_the_apps_own() {
        // The API 36 capture with channel lines put under two records, indented as
        // PreferencesHelper indents them and in NotificationChannel's toString form.
        let alerts = "        NotificationChannel{mId='alerts', mName=Alerts, mDescription=null, mImportance=4, mBypassDnd=false}\n        NotificationChannel{mId='misc', mName=Misc stuff, mImportance=2, mBypassDnd=false}\n";
        let other = "        NotificationChannel{mId='other', mName=Other, mImportance=3}\n";
        let dump = DUMPS[3]
            .replace(
                "com.android.chrome (10153) importance=DEFAULT userSet=false\n",
                &format!("com.android.chrome (10153) importance=DEFAULT userSet=false\n{alerts}"),
            )
            .replace(
                "com.android.bips (10107) importance=DEFAULT userSet=false fixedImportance=true\n",
                &format!("com.android.bips (10107) importance=DEFAULT userSet=false fixedImportance=true\n{other}"),
            );
        assert_eq!(dump.matches("NotificationChannel{").count(), 3, "{dump}");
        assert_eq!(
            parse_channels(&dump, "com.android.chrome"),
            [
                Channel { id: "alerts".into(), name: Some("Alerts".into()), importance: Some(4) },
                Channel { id: "misc".into(), name: Some("Misc stuff".into()), importance: Some(2) },
            ]
        );
        assert_eq!(parse_channels(&dump, "com.android.bips").len(), 1);
        assert!(parse_channels(&dump, "com.android.providers.contactkeys").is_empty());
        assert!(parse_channels(&dump, "com.missing.app").is_empty());
        // An older dump's record without the `AppSettings: ` prefix reads the same.
        let bare = dump.replace("AppSettings: ", "");
        assert_eq!(parse_channels(&bare, "com.android.chrome").len(), 2);
        assert_eq!(app_importance(&bare, "com.android.chrome").as_deref(), Some("DEFAULT"));
    }
}
