//! Profiles: named sets of packages turned off on a running device, over adb, the counterpart of
//! the iOS backend's sets of launchd jobs. Each package is disabled for user 0
//! (`pm disable-user --user 0`): its processes stop, none of its components starts again, and the
//! package manager keeps the state in `/data/system/users/0/package-restrictions.xml`, so it stays
//! off across reboots, and in a clone or an export of the device. Undo enables them
//! (`pm enable --user 0`), at once.
//!
//! The package manager writes that file about ten seconds after a change (a debounce), so a device
//! stopped sooner loses the change (#551). A profile therefore returns only once the guest has
//! written the file: see [`flush_line`]. `flushPackageRestrictionsAsUser` writes it at once, so
//! simee's guest agent is asked for that first ([`flush_request`], #4440); where the agent can't run
//! or refuses, the wait is the debounce's.
//!
//! A package the image doesn't have is reported, not failed: images differ (`google_apis` has no
//! Play Store, `google_apis_playstore` has more Google apps).

use crate::apps::Adb;

/// A named set of packages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: &'static str,
    /// Packages disabled for user 0.
    pub disabled: &'static [&'static str],
}

/// The profiles `profile` applies.
pub const PROFILES: &[Profile] = &[Profile { name: "slim", disabled: SLIM }];

/// The `slim` profile: Google packages that run their own scheduled work on a booted phone, with
/// no account signed in, and that nothing an app under test, AutoMobile or simee's own methods
/// call reaches. On an API 36 `google_apis` clone (#2720, docs/android.md "Performance notes",
/// smoke numbers) none of them shortens the post-boot tail, which System Server, Play services and
/// Messaging set (a golden keeps Messaging off instead, `emu_avd::golden::MESSAGES`, and `sms` turns
/// it back on); they save CPU and memory pressure in it: the first four below about 0.9 CPU-s a
/// boot (API 36 has no `apps.turbo`). An entry that saves nothing measurable comes out.
///
/// - Device Health Services (`apps.turbo`): adaptive battery and brightness models, retrained in
///   background jobs.
/// - Digital Wellbeing (`apps.wellbeing`): app-usage tracking and its dashboard.
/// - Data Restore Tool (`apps.restore`): restoring a backup after setup, which a fresh device
///   never has.
/// - Google Partner Setup (`partnersetup`): first-boot partner customization.
///
/// Kept on purpose: the launcher, System UI, the keyboards (`com.android.inputmethod.latin`,
/// `com.google.android.inputmethod.latin`), Google Play services and its framework, the WebView,
/// the Play Store (billing, review and integrity APIs apps call), Settings, the package installer
/// and permission controller (`install`, privacy dialogs), the phone and messaging apps (the
/// console's `gsm call` and `sms send`), text-to-speech (TalkBack), Android System Intelligence
/// (text selection), the Google app (`googlequicksearchbox`: the assistant, the launcher's search
/// bar, and the web and voice search intents an app may fire; disabling it saved about 1.9 CPU-s
/// a boot with three smaller packages, #2720), Settings' search (`settings.intelligence`, 0.5 CPU-s a boot, which a test of
/// Settings may use) and the shell.
const SLIM: &[&str] = &[
    "com.google.android.apps.turbo",
    "com.google.android.apps.wellbeing",
    "com.google.android.apps.restore",
    "com.google.android.partnersetup",
];

/// The profile named `name`.
pub fn profile(name: &str) -> Result<&'static Profile, String> {
    PROFILES.iter().find(|p| p.name == name).ok_or_else(|| {
        let names: Vec<&str> = PROFILES.iter().map(|p| p.name).collect();
        let names = names.join(", ");
        if sim_trace::launchd_profiles::IOS_PROFILES.contains(&name) {
            format!("unknown profile `{name}` ({names}): `{name}` is an iOS profile; Android has only {names}")
        } else {
            format!("unknown profile `{name}` ({names})")
        }
    })
}

/// What applying (or undoing) a profile did, in the iOS backend's terms: the packages now in the
/// wanted state, those that aren't (the package manager refused), those the image doesn't have,
/// and those that were off already (counted in `changed` too).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub changed: usize,
    pub failed: Vec<String>,
    pub not_loaded: Vec<String>,
    pub already: usize,
    /// Whether the package manager's state was durable in the guest when the call returned.
    pub flush: Flush,
}

/// How far a profile's change got into the guest's storage before the call returned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Flush {
    /// Nothing was changed, so nothing was waited for.
    #[default]
    Idle,
    /// The guest wrote `package-restrictions.xml` after the change, then synced.
    Flushed,
    /// The guest has no root shell to read the file's time: it waited out the package manager's
    /// debounce, then synced. Probably durable, not verified.
    Blind,
    /// The file wasn't rewritten within the wait: the change may be lost if the device stops now.
    Deadline,
}

impl Flush {
    /// The name `profile` reports for a flush that isn't verified, `None` for one that is.
    pub fn unverified(self) -> Option<&'static str> {
        match self {
            Flush::Idle | Flush::Flushed => None,
            Flush::Blind => Some("blind"),
            Flush::Deadline => Some("deadline"),
        }
    }
}

/// The start of the wait's shell line, and the file it watches.
pub const FLUSH: &str = "f=/data/system/users/0/package-restrictions.xml; ";

/// The changing call's last command: the file's modification time (with its nanoseconds) once the
/// packages are changed. Nothing after the mark without a root shell.
const WRITTEN: &str = "echo \"@written $(su 0 stat -c %y /data/system/users/0/package-restrictions.xml 2>/dev/null)\"";

/// The agent's request that writes user 0's package state now: [`Adb::agent_request`]'s.
pub fn flush_request() -> serde_json::Value {
    serde_json::json!({"op": "flush_packages", "user": 0})
}

/// What the guest runs last. As root, polls the file's modification time until it is no longer
/// `before` (every 0.1 s, 25 s at most), then `sync`, so the write is on the disk, and prints what
/// happened (`@flushed`, or `@timeout` when the file never changed). With no root shell, it waits
/// out the package manager's debounce (12 s) and syncs: `@blind`.
fn flush_line(before: &str) -> String {
    format!(
        "{FLUSH}if su 0 true 2>/dev/null; then n=0; while [ $n -lt 250 ]; do m=$(su 0 stat -c %y $f 2>/dev/null); if [ -n \"$m\" ] && [ \"$m\" != '{before}' ]; then sync; echo @flushed; exit 0; fi; sleep 0.1; n=$((n+1)); done; sync; echo @timeout; else sleep 12; sync; echo @blind; fi"
    )
}

/// The time [`WRITTEN`] printed: only what a time is made of, since it goes back into a shell line.
fn written_at(out: &str) -> String {
    let at = out.lines().find_map(|l| l.trim().strip_prefix("@written")).unwrap_or("").trim();
    at.chars().filter(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | ':' | '.' | ' ')).collect()
}

/// The longest the wait may take: [`flush_line`]'s 25 s and room for a slow guest.
const FLUSH_LIMIT: std::time::Duration = std::time::Duration::from_secs(40);

/// The line between `pm list packages`'s output and `pm list packages -d`'s in one adb call.
const DISABLED_MARK: &str = "@disabled";

impl Adb {
    /// Turns `profile`'s packages off (or with `undo`, on), then reads back what the package
    /// manager says: three adb calls, one when nothing needs changing. `write_now` asks the guest to
    /// write the package manager's state ([`flush_request`]); its failure costs only the wait. The
    /// last call returns when the guest has written it (up to 25 s; see [`flush_line`]), and `flush`
    /// says whether it did.
    pub fn apply_profile(
        &self,
        profile: &Profile,
        undo: bool,
        write_now: impl FnOnce(&Adb) -> Result<(), String>,
    ) -> Result<Applied, String> {
        let before = self.shell(&format!("pm list packages; echo {DISABLED_MARK}; pm list packages -d"), self.deadlines.query)?;
        let (installed, disabled) = split_lists(&before);
        let todo = to_change(profile.disabled, &installed, &disabled, undo);
        let mut flush = Flush::Idle;
        let after = if todo.is_empty() {
            disabled.clone()
        } else {
            // Each is a package name from the table (checked by a test), so safe in a shell line.
            let verb = if undo { "pm enable --user 0" } else { "pm disable-user --user 0" };
            let mut line: Vec<String> = todo.iter().map(|p| format!("{verb} {p}")).collect();
            line.push(format!("echo {DISABLED_MARK}"));
            line.push("pm list packages -d".to_owned());
            line.push(WRITTEN.to_owned());
            // A package the manager refuses prints an error and the line goes on; the state read
            // back is what counts.
            let (_, out) = self.run(&["shell", &line.join("; ")], FLUSH_LIMIT)?;
            let Some((_, listed)) = out.split_once(DISABLED_MARK) else {
                return Err(crate::apps::failure("pm", &out));
            };
            // An agent that can't do it leaves the package manager to write at the end of its debounce.
            let _ = write_now(self);
            // A shell that fails here says nothing about the write: no token is the deadline.
            flush = self.run(&["shell", &flush_line(&written_at(listed))], FLUSH_LIMIT).map_or(Flush::Deadline, |(_, out)| flush_of(&out));
            crate::apps::parse_packages(listed)
        };
        let mut applied = outcome(profile.disabled, &installed, &disabled, &after, undo);
        applied.flush = flush;
        Ok(applied)
    }
}

/// What [`flush_line`] printed. No token (the shell was cut
/// short) counts as the deadline: nothing says the state is on disk.
fn flush_of(out: &str) -> Flush {
    let has = |t: &str| out.lines().any(|l| l.trim() == t);
    if has("@flushed") {
        Flush::Flushed
    } else if has("@blind") {
        Flush::Blind
    } else {
        Flush::Deadline
    }
}

/// `pm list packages; echo @disabled; pm list packages -d`'s output: the installed packages and
/// the disabled ones.
fn split_lists(out: &str) -> (Vec<String>, Vec<String>) {
    let (all, disabled) = out.split_once(DISABLED_MARK).unwrap_or((out, ""));
    (crate::apps::parse_packages(all), crate::apps::parse_packages(disabled))
}

/// The packages of `wanted` that need a call: installed ones that are on (or with `undo`, off).
fn to_change<'a>(wanted: &[&'a str], installed: &[String], disabled: &[String], undo: bool) -> Vec<&'a str> {
    let has = |list: &[String], p: &str| list.iter().any(|x| x == p);
    wanted.iter().copied().filter(|p| has(installed, p) && has(disabled, p) == undo).collect()
}

/// What a profile did to `wanted`, from the package manager's lists before (`installed`,
/// `disabled`) and after (`after`, the disabled ones).
pub fn outcome(wanted: &[&str], installed: &[String], disabled: &[String], after: &[String], undo: bool) -> Applied {
    let has = |list: &[String], p: &str| list.iter().any(|x| x == p);
    let mut out = Applied::default();
    for p in wanted.iter().copied() {
        if !has(installed, p) {
            out.not_loaded.push(p.to_owned());
        } else if has(after, p) != undo {
            out.changed += 1;
            out.already += usize::from(!undo && has(disabled, p));
        } else {
            out.failed.push(p.to_owned());
        }
    }
    if undo {
        // Undo reports what it turned on, as iOS's does: no counts of what was off already.
        out.already = 0;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_agent(_: &Adb) -> Result<(), String> {
        Err("no agent".into())
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn profiles_are_found_by_name_and_hold_only_package_names() {
        let slim = profile("slim").expect("slim");
        assert_eq!(profile("tiny").expect_err("unknown"), "unknown profile `tiny` (slim)");
        assert_eq!(
            profile("automobile").expect_err("iOS only"),
            "unknown profile `automobile` (slim): `automobile` is an iOS profile; Android has only slim"
        );
        for p in slim.disabled {
            crate::apps::package_name(p).expect("a package name: safe in the shell line");
        }
        let unique: std::collections::HashSet<_> = slim.disabled.iter().collect();
        assert_eq!(unique.len(), slim.disabled.len(), "no package twice");
    }

    #[test]
    fn the_slim_profile_keeps_what_automobile_and_simee_need() {
        let slim = profile("slim").expect("slim");
        for kept in [
            "android",
            "com.android.systemui",
            "com.android.launcher3",
            "com.google.android.apps.nexuslauncher",
            "com.android.inputmethod.latin",
            "com.google.android.inputmethod.latin",
            "com.google.android.gms",
            "com.google.android.gsf",
            "com.google.android.webview",
            "com.android.webview",
            "com.android.vending",
            "com.android.settings",
            "com.android.shell",
            "com.android.packageinstaller",
            "com.google.android.packageinstaller",
            "com.android.permissioncontroller",
            "com.google.android.permissioncontroller",
            "com.android.phone",
            "com.google.android.dialer",
            "com.google.android.apps.messaging",
            "com.google.android.tts",
            "com.google.android.marvin.talkback",
            "com.google.android.as",
            "com.android.providers.settings",
            "com.android.providers.media.module",
            "com.google.android.settings.intelligence",
            "com.google.android.googlequicksearchbox",
        ] {
            assert!(!slim.disabled.contains(&kept), "{kept} is needed");
        }
    }

    #[test]
    fn an_apply_counts_what_is_off_now_and_names_what_isnt() {
        let wanted = ["a.one", "a.two", "a.three", "a.four"];
        let installed = names(&["a.one", "a.two", "a.three", "android"]);
        // a.one was off already, a.two goes off, a.three is refused, a.four isn't on this image.
        let disabled = names(&["a.one"]);
        assert_eq!(to_change(&wanted, &installed, &disabled, false), ["a.two", "a.three"]);
        let after = names(&["a.one", "a.two"]);
        assert_eq!(
            outcome(&wanted, &installed, &disabled, &after, false),
            Applied { changed: 2, failed: names(&["a.three"]), not_loaded: names(&["a.four"]), already: 1, flush: Flush::Idle }
        );
    }

    #[test]
    fn an_undo_counts_what_is_on_now() {
        let wanted = ["a.one", "a.two", "a.four"];
        let installed = names(&["a.one", "a.two"]);
        let disabled = names(&["a.one", "a.two"]);
        assert_eq!(to_change(&wanted, &installed, &disabled, true), ["a.one", "a.two"]);
        // a.two stays off (the manager refused).
        let after = names(&["a.two"]);
        assert_eq!(
            outcome(&wanted, &installed, &disabled, &after, true),
            Applied { changed: 1, failed: names(&["a.two"]), not_loaded: names(&["a.four"]), already: 0, flush: Flush::Idle }
        );
    }

    #[test]
    fn nothing_to_change_needs_no_second_call() {
        let wanted = ["a.one"];
        let on = names(&["a.one"]);
        assert!(to_change(&wanted, &on, &on, false).is_empty(), "off already");
        assert!(to_change(&wanted, &on, &[], true).is_empty(), "on already");
        assert!(to_change(&wanted, &[], &[], false).is_empty(), "not installed");
    }

    /// An adb to a fake guest (the `slim` packages: turbo and wellbeing can go off, partnersetup is
    /// refused, restore is absent) and the fake's call log.
    #[cfg(unix)]
    fn guest(tag: &str) -> (std::path::PathBuf, Adb, crate::testing::FakeAdb, crate::testing::FakeEmulator) {
        let root = std::path::PathBuf::from("/tmp").join(format!("sa-profile-{tag}-{}", std::process::id()));
        let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = crate::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let calls = crate::testing::fake_adb(&android);
        let emulator = crate::testing::fake_emulator(&android, "phone");
        let adb = android.device("phone").expect("device").adb(&android).expect("adb");
        (root, adb, calls, emulator)
    }

    #[cfg(unix)]
    #[test]
    fn a_change_waits_for_the_guest_to_write_its_state_then_syncs() {
        let (root, adb, calls, _emulator) = guest("flush");
        let applied = adb.apply_profile(profile("slim").expect("slim"), false, no_agent).expect("applied");
        assert_eq!(applied.flush, Flush::Flushed);
        let log = calls.calls();
        assert_eq!(log.len(), 3, "the read, the changing call and the wait: {log:?}");
        // The changes come first, then the read-back and the file's time; the wait compares with it.
        let line = &log[1];
        let disable = line.rfind("pm disable-user").expect("disables");
        let read = line.find("pm list packages -d").expect("read back");
        let written = line.find(WRITTEN).expect("the file's time");
        assert!(disable < read && read < written, "{line}");
        assert_eq!(log[2], format!("shell {}", flush_line("2026-12-30 06:28:46.160000010 -0600")));
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn an_undo_flushes_too_and_a_call_that_changes_nothing_waits_for_nothing() {
        let (root, adb, calls, _emulator) = guest("undo");
        let slim = profile("slim").expect("slim");
        assert_eq!(adb.apply_profile(slim, false, no_agent).expect("applied").flush, Flush::Flushed);
        // Undo turns the two that are off back on, and waits for the guest to write that too.
        let undone = adb.apply_profile(slim, true, no_agent).expect("undone");
        assert_eq!((undone.changed, undone.flush), (3, Flush::Flushed), "all three are on now");
        assert!(calls.calls().last().expect("call").contains(FLUSH));
        // Nothing is off, and undo has nothing to turn on: one read, no changing call, no wait.
        let before = calls.calls().len();
        let idle = adb.apply_profile(slim, true, no_agent).expect("idle");
        assert_eq!((idle.changed, idle.flush), (3, Flush::Idle));
        assert_eq!(calls.calls().len(), before + 1);
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_guest_that_never_writes_is_reported_at_the_deadline() {
        let (root, adb, calls, _emulator) = guest("stuck");
        calls.flush_stuck();
        let stuck = adb.apply_profile(profile("slim").expect("slim"), false, no_agent).expect("applied");
        assert_eq!((stuck.changed, stuck.flush), (2, Flush::Deadline));
        assert_eq!(stuck.flush.unverified(), Some("deadline"));
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_guest_without_root_waits_out_the_debounce_and_says_so() {
        let (root, adb, calls, _emulator) = guest("blind");
        calls.image("noroot");
        let blind = adb.apply_profile(profile("slim").expect("slim"), false, no_agent).expect("applied");
        assert_eq!(blind.flush, Flush::Blind);
        assert_eq!(blind.flush.unverified(), Some("blind"));
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn the_guest_is_asked_to_write_between_the_change_and_the_wait() {
        let (root, adb, calls, _emulator) = guest("now");
        let slim = profile("slim").expect("slim");
        let seen = std::cell::Cell::new(0);
        let write_now = |_: &Adb| {
            seen.set(calls.calls().len());
            Ok(())
        };
        assert_eq!(adb.apply_profile(slim, false, write_now).expect("applied").flush, Flush::Flushed);
        assert_eq!((seen.get(), calls.calls().len()), (2, 3));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn only_a_time_goes_back_into_the_shell() {
        let at = "2026-12-30 06:28:46.160000010 -0600";
        assert_eq!(written_at(&format!("package:a\n@written {at}\n")), at);
        assert_eq!(written_at("@written \n"), "", "no root shell");
        assert_eq!(written_at("package:a\n"), "");
        assert_eq!(written_at("@written 1'; reboot; '\n"), "1  ", "no quote or letter gets through");
        assert!(flush_line(at).contains(&format!("!= '{at}' ]")));
    }

    #[test]
    fn the_flush_line_reads_the_guests_answer() {
        let list = "package:a\n";
        assert_eq!(flush_of(&format!("{list}@flushed\n")), Flush::Flushed);
        assert_eq!(flush_of(&format!("{list}@blind\n")), Flush::Blind);
        assert_eq!(flush_of(&format!("{list}@timeout\n")), Flush::Deadline);
        assert_eq!(flush_of(list), Flush::Deadline, "no answer is not durable");
        assert_eq!((Flush::Flushed.unverified(), Flush::Idle.unverified()), (None, None));
        assert_eq!((Flush::Blind.unverified(), Flush::Deadline.unverified()), (Some("blind"), Some("deadline")));
    }

    #[test]
    fn the_two_lists_split_at_the_mark() {
        let (all, off) = split_lists("package:b\npackage:a\n@disabled\npackage:a\n");
        assert_eq!((all, off), (names(&["a", "b"]), names(&["a"])));
    }
}
