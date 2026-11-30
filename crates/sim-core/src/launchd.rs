//! A simulator's launchd disabled-jobs database, as a file.
//!
//! An iOS simulator's `launchd_sim` keeps `launchctl disable`/`enable` overrides in
//! `/private/var/tmp/com.apple.CoreSimulator.SimDevice.<UDID>/disabled.plist` on the host: an XML
//! property list of label → bool (`true` disabled, `false` enabled), one file for every domain of
//! the device. It reads the file when it starts, so overrides written there before a boot apply
//! to that boot: a job disabled there is never loaded. The file lives outside the device's data
//! directory and is keyed by UDID, which is why a clone (a new UDID) starts with none.
//!
//! CoreSimulator's own boot option for this, `disabled_jobs` (`simctl boot --disabledJob=`),
//! writes the same kind of file under `/private/tmp` instead ([`boot_plist_path`]) and deletes it
//! on a boot without the option. Runtimes differ in which of the two their launchd_sim reads:
//! iOS 18.6 to 27.2 read `/private/var/tmp`, iOS 18.0 reads `/private/tmp` (measured, CoreSimulator
//! 1174.21). launchd_sim writes its `launchd.log` beside the file it uses ([`data_dir_in_use`]).

/// The overrides file of the simulator `udid`.
pub fn disabled_plist_path(udid: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("/private/var/tmp/com.apple.CoreSimulator.SimDevice.{udid}/disabled.plist"))
}

/// The overrides file CoreSimulator writes for a boot of `udid` with `disabled_jobs`.
pub fn boot_plist_path(udid: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("/private/tmp/com.apple.CoreSimulator.SimDevice.{udid}/disabled.plist"))
}

/// Which of the two overrides directories a booted launchd_sim used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataDir {
    /// `/private/var/tmp/…` ([`disabled_plist_path`]).
    VarTmp,
    /// `/private/tmp/…` ([`boot_plist_path`]).
    Tmp,
}

/// The directory whose `launchd.log` was written since `boot_started` (each log's modification
/// time, `None` when it doesn't exist): the one this boot's launchd_sim used. `None` when neither
/// or both were, so a caller trusts neither file.
pub fn data_dir_in_use(
    var_tmp_log: Option<std::time::SystemTime>,
    tmp_log: Option<std::time::SystemTime>,
    boot_started: std::time::SystemTime,
) -> Option<DataDir> {
    let fresh = |t: Option<std::time::SystemTime>| t.is_some_and(|t| t >= boot_started);
    match (fresh(var_tmp_log), fresh(tmp_log)) {
        (true, false) => Some(DataDir::VarTmp),
        (false, true) => Some(DataDir::Tmp),
        _ => None,
    }
}

/// Whether `entries` holds every one of `labels` disabled (`true`).
pub fn all_disabled(entries: &[(String, bool)], labels: &[&str]) -> bool {
    let off: std::collections::HashSet<&str> = disabled(entries).collect();
    labels.iter().all(|l| off.contains(l))
}

/// `entries` with each of `labels` set to `disabled` (added at the end when new).
pub fn with(entries: &[(String, bool)], labels: &[&str], disabled: bool) -> Vec<(String, bool)> {
    let mut all: Vec<(String, bool)> = entries.to_vec();
    for label in labels {
        match all.iter_mut().find(|(l, _)| l == label) {
            Some(e) => e.1 = disabled,
            None => all.push(((*label).to_owned(), disabled)),
        }
    }
    all
}

/// The overrides in `text` (label, disabled), in file order; `None` when it isn't an XML
/// property list holding one dictionary of booleans (a binary plist, or anything else), so a
/// caller never rewrites a file it couldn't read.
pub fn parse(text: &str) -> Option<Vec<(String, bool)>> {
    let body = text.split_once("<plist")?.1.split_once('>')?.1;
    let body = body.rsplit_once("</plist>")?.0.trim();
    if body == "<dict/>" {
        return Some(Vec::new());
    }
    let mut rest = body.strip_prefix("<dict>")?.strip_suffix("</dict>")?.trim_start();
    let mut out = Vec::new();
    while !rest.is_empty() {
        let (key, after) = rest.strip_prefix("<key>")?.split_once("</key>")?;
        let after = after.trim_start();
        let (value, after) = if let Some(a) = after.strip_prefix("<true/>") { (true, a) } else { (false, after.strip_prefix("<false/>")?) };
        out.push((unescape(key)?, value));
        rest = after.trim_start();
    }
    Some(out)
}

/// `entries` with each of `labels` set to `disabled` (added at the end when new), as the XML
/// property list launchd writes.
pub fn render(entries: &[(String, bool)], labels: &[&str], disabled: bool) -> String {
    let all = with(entries, labels, disabled);
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n",
    );
    for (label, value) in &all {
        s.push_str(&format!("\t<key>{}</key>\n\t<{}/>\n", escape(label), value));
    }
    s.push_str("</dict>\n</plist>\n");
    s
}

/// The labels `launchctl print-disabled <domain>` lists, with their override (`=> disabled` or
/// `=> true` disabled, `=> enabled` or `=> false` enabled), in its order.
pub fn parse_print_disabled(text: &str) -> Vec<(String, bool)> {
    text.lines()
        .filter_map(|l| {
            let (label, state) = l.split_once("=>")?;
            let disabled = match state.trim() {
                "disabled" | "true" => true,
                "enabled" | "false" => false,
                _ => return None,
            };
            Some((label.trim().trim_matches('"').to_owned(), disabled))
        })
        .collect()
}

/// `entries` with each label of `restore` put back: `Some(disabled)` sets its override, `None`
/// removes it (the label had none). Other entries keep their order.
pub fn restore(entries: &[(String, bool)], restore: &[(String, Option<bool>)]) -> Vec<(String, bool)> {
    let mut all: Vec<(String, bool)> = entries.to_vec();
    for (label, value) in restore {
        match (all.iter().position(|(l, _)| l == label), value) {
            (Some(i), Some(v)) => all[i].1 = *v,
            (Some(i), None) => {
                all.remove(i);
            }
            (None, Some(v)) => all.push((label.clone(), *v)),
            (None, None) => {}
        }
    }
    all
}

/// The record simee keeps beside a device's overrides file of the profiles applied to it
/// ([`ledger_path`]): their names, and each of their labels' override from before the first of
/// them disabled it, so undoing one profile puts back what was there and leaves alone what another
/// applied profile still holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ledger {
    /// Applied profiles, in the order they were first applied.
    pub applied: Vec<String>,
    /// Each label a profile disabled and its override before.
    pub prior: Vec<(String, Prior)>,
}

/// A label's override from before the first profile that disabled it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prior {
    /// Read: `Some(disabled)`, or `None` when it had none.
    Was(Option<bool>),
    /// Not read (launchctl's listing failed): undo leaves the label as it is.
    Unknown,
}

/// What undoing a profile changes: `restore` (label, override before) for the labels no applied
/// profile still holds, `kept` the labels that stay disabled (another profile holds them, or
/// they were disabled before).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Undo {
    pub restore: Vec<(String, Option<bool>)>,
    pub kept: Vec<String>,
}

impl Undo {
    /// The labels to enable again: those restored to anything but disabled.
    pub fn enable(&self) -> impl Iterator<Item = &str> {
        self.restore.iter().filter(|(_, v)| *v != Some(true)).map(|(l, _)| l.as_str())
    }
}

impl Ledger {
    /// The ledger in `text` ([`Ledger::render`]'s lines; others are skipped).
    pub fn parse(text: &str) -> Ledger {
        let mut l = Ledger::default();
        for line in text.lines() {
            let mut f = line.split_whitespace();
            match (f.next(), f.next(), f.next(), f.next()) {
                (Some("applied"), Some(name), None, None) => l.applied.push(name.to_owned()),
                (Some("prior"), Some(label), Some(value), None) => {
                    let value = match value {
                        "true" => Some(true),
                        "false" => Some(false),
                        "-" => None,
                        "?" => {
                            l.prior.push((label.to_owned(), Prior::Unknown));
                            continue;
                        }
                        _ => continue,
                    };
                    l.prior.push((label.to_owned(), Prior::Was(value)));
                }
                _ => {}
            }
        }
        l
    }

    pub fn render(&self) -> String {
        let mut s = String::from("# simee's launchd profiles: those applied, and each label's override before them\n");
        for name in &self.applied {
            s.push_str(&format!("applied {name}\n"));
        }
        for (label, value) in &self.prior {
            let text = match value {
                Prior::Unknown => "?",
                Prior::Was(None) => "-",
                Prior::Was(Some(true)) => "true",
                Prior::Was(Some(false)) => "false",
            };
            s.push_str(&format!("prior {label} {text}\n"));
        }
        s
    }

    /// Records `profile` (disabling `labels`) as applied over the overrides `before` it: a label
    /// recorded already keeps its first override. Whether anything was new.
    pub fn apply(&mut self, profile: &str, labels: &[&str], before: &[(String, bool)]) -> bool {
        let mut changed = false;
        if !self.applied.iter().any(|a| a == profile) {
            self.applied.push(profile.to_owned());
            changed = true;
        }
        for label in labels {
            if !self.prior.iter().any(|(l, _)| l == label) {
                let was = before.iter().find(|(l, _)| l == label).map(|(_, v)| *v);
                self.prior.push(((*label).to_owned(), Prior::Was(was)));
                changed = true;
            }
        }
        changed
    }

    /// [`Ledger::apply`] when the overrides from before couldn't be read: a label not recorded
    /// yet gets an unknown prior, which undo leaves alone rather than guess.
    pub fn apply_unread(&mut self, profile: &str, labels: &[&str]) -> bool {
        let mut changed = false;
        if !self.applied.iter().any(|a| a == profile) {
            self.applied.push(profile.to_owned());
            changed = true;
        }
        for label in labels {
            if !self.prior.iter().any(|(l, _)| l == label) {
                self.prior.push(((*label).to_owned(), Prior::Unknown));
                changed = true;
            }
        }
        changed
    }

    /// Takes `profile` (whose labels are `labels`) off: each label another applied profile of
    /// `profiles` (name, labels) still holds is kept; the others get their override from before
    /// back and leave the record. A label never recorded had none.
    pub fn undo(&mut self, profile: &str, labels: &[&str], profiles: &[(&str, &[&str])]) -> Undo {
        self.applied.retain(|a| a != profile);
        let held = |label: &str| self.applied.iter().any(|a| profiles.iter().any(|(name, ls)| name == a && ls.contains(&label)));
        let mut out = Undo::default();
        let mut freed = Vec::new();
        for label in labels {
            if held(label) {
                out.kept.push((*label).to_owned());
            } else {
                freed.push(*label);
            }
        }
        for label in freed {
            let was = match self.prior.iter().position(|(l, _)| l == label).map(|i| self.prior.remove(i).1) {
                Some(Prior::Unknown) => {
                    // Never read: neither enabled nor put back, and said so.
                    out.kept.push(label.to_owned());
                    continue;
                }
                Some(Prior::Was(v)) => v,
                None => None,
            };
            if was == Some(true) {
                out.kept.push(label.to_owned());
            }
            out.restore.push((label.to_owned(), was));
        }
        out
    }
}

/// simee's [`Ledger`] for the simulator `udid`, beside its overrides file (deleted with it).
pub fn ledger_path(udid: &str) -> std::path::PathBuf {
    disabled_plist_path(udid).with_file_name(LEDGER_FILE)
}

/// The ledger's file name, in the overrides file's directory.
pub const LEDGER_FILE: &str = "simee-profiles";

/// Whether a runtime's launchd_sim reads the overrides file written before a boot
/// ([`disabled_plist_path`]), the file `simee create {profile}` and AutoMobile preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetRead {
    /// It does (iOS 18.6 to 27.2, measured).
    Read,
    /// It doesn't, and why (iOS 18.0, which reads the file CoreSimulator writes at boot).
    Ignored(&'static str),
    /// Not measured.
    Unknown,
}

/// [`PresetRead`] for the runtime `runtime_id` (`com.apple.CoreSimulator.SimRuntime.iOS-18-0`).
pub fn preset_read(runtime_id: &str) -> PresetRead {
    let tail = runtime_id.rsplit('.').next().unwrap_or(runtime_id);
    if !tail.starts_with("iOS-") {
        return PresetRead::Unknown;
    }
    match crate::xctrace::runtime_version(tail) {
        Some((18, 0)) => PresetRead::Ignored(
            "iOS 18.0's launchd reads the overrides CoreSimulator writes at boot (/private/tmp), not the file written \
             before it (/private/var/tmp)",
        ),
        Some(v) if v >= (18, 6) => PresetRead::Read,
        _ => PresetRead::Unknown,
    }
}

/// `entries` as the XML property list launchd writes.
pub fn render_entries(entries: &[(String, bool)]) -> String {
    render(entries, &[], true)
}

/// The labels `entries` holds disabled.
pub fn disabled(entries: &[(String, bool)]) -> impl Iterator<Item = &str> {
    entries.iter().filter(|e| e.1).map(|e| e.0.as_str())
}

pub(crate) fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub(crate) fn unescape(s: &str) -> Option<String> {
    if s.contains('<') {
        return None;
    }
    Some(s.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the iOS 27.2 runtime's launchd_sim wrote it after `launchctl disable` of two jobs and
    /// nanoregistrylaunchd's `enable` of one.
    const WRITTEN: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>com.apple.weatherd</key>
	<true/>
	<key>com.apple.companionappd</key>
	<false/>
	<key>com.apple.newsd</key>
	<true/>
</dict>
</plist>
"#;

    #[test]
    fn launchds_file_is_read_as_label_and_disabled() {
        let e = parse(WRITTEN).expect("parsed");
        assert_eq!(
            e,
            [("com.apple.weatherd".to_owned(), true), ("com.apple.companionappd".to_owned(), false), ("com.apple.newsd".to_owned(), true)]
        );
        assert_eq!(disabled(&e).collect::<Vec<_>>(), ["com.apple.weatherd", "com.apple.newsd"]);
    }

    #[test]
    fn disabling_keeps_other_overrides_and_flips_an_enabled_one() {
        let e = parse(WRITTEN).expect("parsed");
        let out = render(&e, &["com.apple.companionappd", "com.apple.PosterBoard"], true);
        let back = parse(&out).expect("round trip");
        assert_eq!(
            back,
            [
                ("com.apple.weatherd".to_owned(), true),
                ("com.apple.companionappd".to_owned(), true),
                ("com.apple.newsd".to_owned(), true),
                ("com.apple.PosterBoard".to_owned(), true)
            ]
        );
        let undone = parse(&render(&back, &["com.apple.newsd"], false)).expect("round trip");
        assert_eq!(undone[2], ("com.apple.newsd".to_owned(), false));
    }

    #[test]
    fn an_empty_file_and_a_new_one_are_written_whole() {
        assert_eq!(parse(&render(&[], &[], true)), Some(vec![]));
        assert_eq!(parse("<?xml?><plist version=\"1.0\"><dict/></plist>"), Some(vec![]));
        assert_eq!(parse(&render(&[], &["a&b"], true)), Some(vec![("a&b".to_owned(), true)]));
    }

    #[test]
    fn a_file_that_isnt_a_dict_of_booleans_is_not_read() {
        assert_eq!(parse("bplist00\u{1}\u{2}"), None, "binary");
        assert_eq!(parse("<plist><dict><key>a</key><string>x</string></dict></plist>"), None);
        assert_eq!(parse("<plist><array/></plist>"), None);
        assert_eq!(parse("<plist><dict><key>a</key></dict></plist>"), None, "a key without a value");
    }

    #[test]
    fn the_file_is_keyed_by_udid_outside_the_data_dir() {
        assert_eq!(disabled_plist_path("ABC").to_str(), Some("/private/var/tmp/com.apple.CoreSimulator.SimDevice.ABC/disabled.plist"));
        assert_eq!(boot_plist_path("ABC").to_str(), Some("/private/tmp/com.apple.CoreSimulator.SimDevice.ABC/disabled.plist"));
    }

    #[test]
    fn the_directory_in_use_is_the_one_whose_log_this_boot_wrote() {
        let boot = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000);
        let before = Some(boot - std::time::Duration::from_secs(5));
        let after = Some(boot + std::time::Duration::from_millis(300));
        assert_eq!(data_dir_in_use(after, None, boot), Some(DataDir::VarTmp), "iOS 18.6-27.2");
        assert_eq!(data_dir_in_use(before, after, boot), Some(DataDir::Tmp), "iOS 18.0, an earlier boot's log in the other");
        assert_eq!(data_dir_in_use(None, None, boot), None, "a runtime that logs in neither");
        assert_eq!(data_dir_in_use(before, before, boot), None, "only an earlier boot's logs");
        assert_eq!(data_dir_in_use(after, after, boot), None, "both: can't tell");
    }

    #[test]
    fn every_label_must_be_disabled_for_the_file_to_hold_them() {
        let e = parse(WRITTEN).expect("parsed");
        assert!(all_disabled(&e, &["com.apple.weatherd", "com.apple.newsd"]));
        assert!(all_disabled(&e, &[]));
        assert!(!all_disabled(&e, &["com.apple.weatherd", "com.apple.companionappd"]), "enabled (nanoregistrylaunchd's `false`)");
        assert!(!all_disabled(&e, &["com.apple.weatherd", "com.apple.PosterBoard"]), "missing");
        assert!(!all_disabled(&[], &["com.apple.weatherd"]));
    }

    #[test]
    fn labels_set_over_entries_keep_the_others_in_order() {
        let e = parse(WRITTEN).expect("parsed");
        assert_eq!(
            with(&e, &["com.apple.companionappd", "com.apple.PosterBoard"], true),
            [
                ("com.apple.weatherd".to_owned(), true),
                ("com.apple.companionappd".to_owned(), true),
                ("com.apple.newsd".to_owned(), true),
                ("com.apple.PosterBoard".to_owned(), true)
            ]
        );
    }
    #[test]
    fn launchctls_print_disabled_is_read_as_overrides() {
        let text = "disabled services = {\n\t\"com.apple.a\" => disabled\n\t\"com.apple.b\" => enabled\n\t\"com.apple.c\" => true\n}\n";
        assert_eq!(
            parse_print_disabled(text),
            [("com.apple.a".to_owned(), true), ("com.apple.b".to_owned(), false), ("com.apple.c".to_owned(), true)]
        );
        assert_eq!(parse_print_disabled(""), []);
    }

    const POSTER: &str = "com.apple.PosterBoard";
    const CHRONO: &str = "com.apple.chronod";
    const LIVE: &str = "com.apple.liveactivitiesd";
    const WEATHER: &str = "com.apple.weatherd";
    const SLIM: &[&str] = &[POSTER, CHRONO, WEATHER];
    const AUTO: &[&str] = &[POSTER, CHRONO, LIVE];
    const TABLE: &[(&str, &[&str])] = &[("slim", SLIM), ("automobile", AUTO)];

    fn freed(u: &Undo) -> Vec<&str> {
        u.enable().collect()
    }

    #[test]
    fn undoing_one_profile_keeps_the_labels_another_still_holds() {
        // slim, then automobile: undo automobile keeps PosterBoard and chronod (slim's).
        let mut l = Ledger::default();
        assert!(l.apply("slim", SLIM, &[]));
        assert!(l.apply("automobile", AUTO, &[(POSTER.into(), true), (CHRONO.into(), true)]));
        let u = l.undo("automobile", AUTO, TABLE);
        assert_eq!(freed(&u), [LIVE]);
        assert_eq!(u.kept, [POSTER, CHRONO]);
        assert_eq!(l.applied, ["slim"]);
        // Then slim: everything back as it was before either.
        let u = l.undo("slim", SLIM, TABLE);
        assert_eq!(freed(&u), [POSTER, CHRONO, WEATHER]);
        assert!(u.kept.is_empty());
        assert_eq!(l, Ledger::default(), "nothing left recorded");

        // The other order: automobile first, undo it while slim is applied.
        let mut l = Ledger::default();
        l.apply("automobile", AUTO, &[]);
        l.apply("slim", SLIM, &[]);
        let u = l.undo("automobile", AUTO, TABLE);
        assert_eq!(freed(&u), [LIVE]);
        assert_eq!(u.kept, [POSTER, CHRONO]);
    }

    #[test]
    fn undo_restores_each_labels_override_from_before_the_first_profile() {
        // The owner had disabled weatherd and enabled chronod before any profile.
        let before = [(WEATHER.to_owned(), true), (CHRONO.to_owned(), false)];
        let mut l = Ledger::default();
        l.apply("slim", SLIM, &before);
        assert!(!l.apply("slim", SLIM, &[(WEATHER.into(), true)]), "applied again on a later boot: nothing new");
        let u = l.undo("slim", SLIM, TABLE);
        assert_eq!(u.restore, [(POSTER.to_owned(), None), (CHRONO.to_owned(), Some(false)), (WEATHER.to_owned(), Some(true))]);
        assert_eq!(freed(&u), [POSTER, CHRONO], "weatherd was off before: it stays off");
        assert_eq!(u.kept, [WEATHER]);
        // As a file: PosterBoard's override goes, chronod's comes back enabled, the rest stay.
        let file = [(POSTER.to_owned(), true), (CHRONO.to_owned(), true), (WEATHER.to_owned(), true), ("com.apple.x".to_owned(), false)];
        assert_eq!(restore(&file, &u.restore), [(CHRONO.to_owned(), false), (WEATHER.to_owned(), true), ("com.apple.x".to_owned(), false)]);
    }

    #[test]
    fn an_unread_prior_round_trips_and_undo_leaves_the_label() {
        let mut l = Ledger::default();
        assert!(l.apply_unread("slim", SLIM));
        assert_eq!(Ledger::parse(&l.render()), l);
        let u = l.undo("slim", SLIM, &[("slim", SLIM)]);
        assert!(u.restore.is_empty(), "{u:?}");
        assert_eq!(u.kept.len(), SLIM.len());
    }

    #[test]
    fn undo_of_a_profile_simee_never_recorded_enables_its_labels() {
        // Applied by an older simee or by AutoMobile: no record, so the labels go back to enabled
        // unless a recorded profile holds them.
        let mut l = Ledger::default();
        let u = l.undo("automobile", AUTO, TABLE);
        assert_eq!(freed(&u), AUTO);
        l.apply("slim", SLIM, &[]);
        let u = l.undo("automobile", AUTO, TABLE);
        assert_eq!(freed(&u), [LIVE]);
        assert_eq!(l.applied, ["slim"]);
    }

    #[test]
    fn the_ledger_round_trips_and_ignores_lines_it_doesnt_know() {
        let mut l = Ledger::default();
        l.apply("slim", SLIM, &[(CHRONO.into(), false), (WEATHER.into(), true)]);
        l.apply("automobile", AUTO, &[]);
        let text = l.render();
        assert_eq!(Ledger::parse(&text), l);
        assert_eq!(Ledger::parse(&format!("{text}future thing\nprior\n")), l);
        assert_eq!(Ledger::parse(""), Ledger::default());
        // Compared as paths, not strings: Windows joins with `\\` (the path is only used on macOS).
        assert_eq!(ledger_path("ABC"), std::path::Path::new("/private/var/tmp/com.apple.CoreSimulator.SimDevice.ABC/simee-profiles"));
    }

    #[test]
    fn ios_18_0s_launchd_ignores_a_preset_and_18_6_on_read_it() {
        assert!(matches!(preset_read("com.apple.CoreSimulator.SimRuntime.iOS-18-0"), PresetRead::Ignored(why) if why.contains("iOS 18.0")));
        for read in [
            "com.apple.CoreSimulator.SimRuntime.iOS-18-6",
            "com.apple.CoreSimulator.SimRuntime.iOS-26-2",
            "com.apple.CoreSimulator.SimRuntime.iOS-27-2",
        ] {
            assert_eq!(preset_read(read), PresetRead::Read, "{read}");
        }
        // Not measured: a create writes the preset as before.
        for unknown in [
            "com.apple.CoreSimulator.SimRuntime.iOS-17-5",
            "com.apple.CoreSimulator.SimRuntime.iOS-18-2",
            "com.apple.CoreSimulator.SimRuntime.tvOS-18-0",
            "",
        ] {
            assert_eq!(preset_read(unknown), PresetRead::Unknown, "{unknown}");
        }
    }
}
