//! `keyboard_layout` (#1244): which layout an iOS device's hardware keyboard uses, so the keys
//! the desktop (or `key`) sends type what a non-US user expects, the host's own layout by default.
//!
//! An iOS keyboard is an `AppleKeyboards` entry in the device's global defaults,
//! `<locale>@sw=<software layout>;hw=<hardware layout>`, and the hardware keyboard types through
//! the `hw=` layout of the keyboard in use. [`apply`] puts an entry for the wanted layout's language
//! first (keeping the device's own entry for that language and changing only its `hw=`), makes it
//! the keyboard last used, and keeps what the device had so `restore` can put it back; the caller
//! then posts [`CHANGED`] so the device's keyboard reads the new defaults. Every change goes through
//! the device's own `defaults`, as `locale` does ([`crate::locale::Run`]).
//!
//! The host's layout is the Mac's current keyboard input source
//! (`com.apple.HIToolbox AppleCurrentKeyboardLayoutInputSourceID`, e.g.
//! `com.apple.keylayout.German`), mapped through [`LAYOUTS`]. A source the table doesn't name is
//! refused with the list, never guessed.
//!
//! The table's hardware layout names follow one rule (see [`LAYOUTS`]) and are unverified on a
//! device until a runtime checks them (docs/ios-versions.md marks them so).

use crate::locale::{GLOBAL, Run, Saved, key_absent, parse_defaults};

/// One hardware keyboard layout: its name on the device (`hw=`), the Mac input source that
/// follows it, and the keyboard the device gets when it has none for that language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// The device's hardware layout name, the `hw=` of an `AppleKeyboards` entry.
    pub name: &'static str,
    /// The Mac keyboard input sources that map to it (the first is the canonical one).
    pub input_sources: &'static [&'static str],
    /// The keyboard's locale, the part of an entry before `@`.
    pub locale: &'static str,
    /// The software layout a new entry gets (`sw=`).
    pub software: &'static str,
}

const fn l(name: &'static str, input_sources: &'static [&'static str], locale: &'static str, software: &'static str) -> Layout {
    Layout { name, input_sources, locale, software }
}

/// The layouts `keyboard_layout` knows, by device name.
///
/// One rule for every row: the device name (`hw=`) is the internal name of the Mac layout the row
/// follows, its input source without `com.apple.keylayout.` (`Italian-Pro` for Italian, not the
/// QZERTY `Italian`; `Swedish-Pro`, not Swedish – Legacy). A row follows only Mac sources that
/// type the same characters (US, ABC and ABC – Extended); a distinct Mac layout (Polish – QWERTZ,
/// Czech – QWERTY, Turkish F, Russian – Phonetic, the Legacy and PC variants) has no row and is
/// refused, never mapped onto a neighbor. Every row is unverified on a device until
/// docs/ios-versions.md says otherwise.
pub const LAYOUTS: &[Layout] = &[
    l("US", &["com.apple.keylayout.US", "com.apple.keylayout.ABC", "com.apple.keylayout.USExtended"], "en_US", "QWERTY"),
    l("British", &["com.apple.keylayout.British"], "en_GB", "QWERTY"),
    l("Australian", &["com.apple.keylayout.Australian"], "en_AU", "QWERTY"),
    l("Canadian", &["com.apple.keylayout.Canadian"], "en_CA", "QWERTY"),
    l("Irish", &["com.apple.keylayout.Irish"], "en_IE", "QWERTY"),
    l("Dvorak", &["com.apple.keylayout.Dvorak"], "en_US", "QWERTY"),
    l("Colemak", &["com.apple.keylayout.Colemak"], "en_US", "QWERTY"),
    l("German", &["com.apple.keylayout.German"], "de_DE", "QWERTZ-German"),
    l("Austrian", &["com.apple.keylayout.Austrian"], "de_AT", "QWERTZ-German"),
    l("SwissGerman", &["com.apple.keylayout.SwissGerman"], "de_CH", "QWERTZ-German"),
    l("French", &["com.apple.keylayout.French"], "fr_FR", "AZERTY-French"),
    l("French-PC", &["com.apple.keylayout.French-PC"], "fr_FR", "AZERTY-French"),
    l("Belgian", &["com.apple.keylayout.Belgian"], "fr_BE", "AZERTY-French"),
    l("SwissFrench", &["com.apple.keylayout.SwissFrench"], "fr_CH", "QWERTZ-French"),
    l("Canadian-CSA", &["com.apple.keylayout.Canadian-CSA"], "fr_CA", "QWERTY-French"),
    l("Spanish-ISO", &["com.apple.keylayout.Spanish-ISO"], "es_ES", "QWERTY-Spanish"),
    l("LatinAmerican", &["com.apple.keylayout.LatinAmerican"], "es_MX", "QWERTY-Spanish"),
    l("Italian-Pro", &["com.apple.keylayout.Italian-Pro"], "it_IT", "QWERTY"),
    l("Portuguese", &["com.apple.keylayout.Portuguese"], "pt_PT", "QWERTY"),
    l("Brazilian-ABNT2", &["com.apple.keylayout.Brazilian-ABNT2"], "pt_BR", "QWERTY"),
    l("Dutch", &["com.apple.keylayout.Dutch"], "nl_NL", "QWERTY"),
    l("Danish", &["com.apple.keylayout.Danish"], "da_DK", "QWERTY-Danish"),
    l("Finnish", &["com.apple.keylayout.Finnish"], "fi_FI", "QWERTY-Finnish"),
    l("Norwegian", &["com.apple.keylayout.Norwegian"], "nb_NO", "QWERTY-Norwegian"),
    l("Swedish-Pro", &["com.apple.keylayout.Swedish-Pro"], "sv_SE", "QWERTY-Swedish"),
    l("PolishPro", &["com.apple.keylayout.PolishPro"], "pl_PL", "QWERTY"),
    l("Czech", &["com.apple.keylayout.Czech"], "cs_CZ", "QWERTZ"),
    l("Turkish-QWERTY-PC", &["com.apple.keylayout.Turkish-QWERTY-PC"], "tr_TR", "QWERTY"),
    l("Russian", &["com.apple.keylayout.Russian"], "ru_RU", "Russian"),
];

/// The Darwin notification the device's keyboard rereads its preferences on.
pub const CHANGED: &str = "AppleKeyboardsPreferencesChangedNotification";

/// What a set answers beside the keyboards: the defaults change, but on iOS 27.2 the keys simee
/// sends still type the US layout (#1782: German set, US `y z` typed `yz`, also after relaunching
/// the app and `repair-input`); no other runtime has been checked.
pub const NOTE: &str = "the device's keyboards changed, but on iOS 27.2 the keys simee sends (desktop, `key`) still type the US layout (#1782); other runtimes are unverified: check in a text field";

/// The `note` a call answers: [`NOTE`] on a set only; a read or a restore has none.
pub fn note(wanted: Wanted) -> Option<&'static str> {
    matches!(wanted, Wanted::Set { .. }).then_some(NOTE)
}

/// The global key listing the device's keyboards.
pub const APPLE_KEYBOARDS: &str = "AppleKeyboards";
/// The domain of the keyboard last used, which the device's keyboard starts on.
pub const PREFERENCES: &str = "com.apple.Preferences";
pub const LAST_USED: &str = "KeyboardLastUsed";
pub const CURRENT_AND_NEXT: &str = "KeyboardsCurrentAndNext";

/// The keys a set changes and a restore puts back: (domain, key, an array rather than a string).
const KEYS: [(&str, &str, bool); 3] =
    [(GLOBAL, APPLE_KEYBOARDS, true), (PREFERENCES, LAST_USED, false), (PREFERENCES, CURRENT_AND_NEXT, true)];

/// Every layout's device name, as an error lists them.
pub fn names() -> String {
    LAYOUTS.iter().map(|l| format!("`{}`", l.name)).collect::<Vec<_>>().join(", ")
}

/// The layout named `query`: a device name (`German`) or a Mac input source
/// (`com.apple.keylayout.German`), ignoring case.
pub fn find(query: &str) -> Option<&'static Layout> {
    let q = query.trim();
    LAYOUTS.iter().find(|l| l.name.eq_ignore_ascii_case(q) || l.input_sources.iter().any(|s| s.eq_ignore_ascii_case(q)))
}

/// What a `keyboard_layout` call asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wanted {
    /// Report the device's keyboards and the known layouts; change nothing.
    Read,
    /// Use this layout; `host` is the Mac input source it came from when it followed the host.
    Set { layout: &'static Layout, host: Option<&'static str> },
    /// Put back what the device had before the first set.
    Restore,
}

/// Reads `layout`: absent reads, `restore` restores, `host` asks `host_source` for the Mac's
/// current input source, anything else names a layout. An unknown name or host source is refused
/// with the list.
pub fn wanted(layout: Option<&str>, host_source: impl FnOnce() -> Result<String, String>) -> Result<Wanted, String> {
    let Some(layout) = layout.map(str::trim) else { return Ok(Wanted::Read) };
    if layout.eq_ignore_ascii_case("restore") {
        return Ok(Wanted::Restore);
    }
    if layout.eq_ignore_ascii_case("host") {
        let source = host_source()?;
        return match find(&source) {
            Some(found) => {
                let host = found.input_sources.iter().find(|s| s.eq_ignore_ascii_case(source.trim())).copied();
                Ok(Wanted::Set { layout: found, host: host.or(found.input_sources.first().copied()) })
            }
            None => Err(format!(
                "the host's keyboard input source `{}` has no iOS hardware layout simee knows; name one: {}",
                source.trim(),
                names()
            )),
        };
    }
    match find(layout) {
        Some(found) => Ok(Wanted::Set { layout: found, host: None }),
        None => Err(format!("unknown keyboard layout `{layout}`: use `host`, `restore`, a Mac input source or one of {}", names())),
    }
}

/// The Mac's current keyboard input source from `defaults read com.apple.HIToolbox
/// AppleCurrentKeyboardLayoutInputSourceID`'s output, or why there is none.
pub fn host_source(out: &str) -> Result<String, String> {
    let v = parse_defaults(out);
    match v.as_slice() {
        [one] if !one.trim().is_empty() => Ok(one.trim().to_owned()),
        _ => Err("the host's keyboard input source isn't set (com.apple.HIToolbox AppleCurrentKeyboardLayoutInputSourceID)".into()),
    }
}

/// An `AppleKeyboards` entry's parts: the locale before `@` and its `;`-separated `k=v` fields.
fn split(entry: &str) -> (&str, Vec<(&str, &str)>) {
    let (locale, rest) = entry.split_once('@').unwrap_or((entry, ""));
    let fields = rest.split(';').filter(|f| !f.is_empty()).map(|f| f.split_once('=').unwrap_or((f, ""))).collect();
    (locale, fields)
}

/// The hardware layout an entry names (`hw=`), if any.
pub fn hardware_of(entry: &str) -> Option<&str> {
    split(entry).1.into_iter().find(|(k, _)| *k == "hw").map(|(_, v)| v)
}

/// `entry` with its `hw=` set to `hw`, its other fields kept in order.
fn with_hardware(entry: &str, hw: &str) -> String {
    let (locale, fields) = split(entry);
    let mut out: Vec<String> = fields.iter().filter(|(k, _)| *k != "hw").map(|(k, v)| format!("{k}={v}")).collect();
    out.push(format!("hw={hw}"));
    format!("{locale}@{}", out.join(";"))
}

/// The device's keyboards with `layout` in use: the device's entry for the layout's locale (or a
/// new one) first, with its `hw=` the layout's; the others after it, unchanged.
pub fn arrange(keyboards: &[String], layout: &Layout) -> Vec<String> {
    let own = keyboards.iter().position(|k| split(k).0 == layout.locale);
    let first = match own {
        Some(i) => with_hardware(&keyboards[i], layout.name),
        None => format!("{}@sw={};hw={}", layout.locale, layout.software, layout.name),
    };
    let rest = keyboards.iter().enumerate().filter(|(i, _)| Some(*i) != own).map(|(_, k)| k.clone());
    std::iter::once(first).chain(rest).collect()
}

fn argv(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| (*s).to_owned()).collect()
}

/// Runs the device's `defaults` with `args`, recording the line; any stderr is a failure except a
/// delete's "isn't there" ([`key_absent`]).
fn defaults(run: &mut Run<'_>, args: Vec<String>, ran: &mut Vec<String>) -> Result<(), String> {
    let line = format!("defaults {}", args.join(" "));
    let (_, err) = run("defaults", &args)?;
    ran.push(line.clone());
    if err.trim().is_empty() || (args[0] == "delete" && key_absent(&err)) {
        Ok(())
    } else {
        Err(format!("`{line}` failed: {}", err.trim()))
    }
}

fn read(run: &mut Run<'_>, domain: &str, key: &str) -> Result<Option<Vec<String>>, String> {
    let (out, err) = run("defaults", &argv(&["read", domain, key]))?;
    if out.trim().is_empty() {
        return if err.trim().is_empty() || key_absent(&err) {
            Ok(None)
        } else {
            Err(format!("`defaults read {domain} {key}` failed: {}", err.trim()))
        };
    }
    Ok(Some(parse_defaults(&out)))
}

fn write(
    run: &mut Run<'_>,
    (domain, key, array): (&str, &str, bool),
    value: Option<&[String]>,
    ran: &mut Vec<String>,
) -> Result<(), String> {
    match value {
        None => defaults(run, argv(&["delete", domain, key]), ran),
        Some(v) if array => {
            let mut a = argv(&["write", domain, key, "-array"]);
            a.extend(v.iter().cloned());
            defaults(run, a, ran)
        }
        Some(v) => defaults(run, argv(&["write", domain, key, "-string", v.first().map_or("", String::as_str)]), ran),
    }
}

fn saved_key(domain: &str, key: &str) -> String {
    format!("{domain} {key}")
}

/// What a call did, as `keyboard_layout` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The hardware layout in use afterwards: the first keyboard's `hw=` (`None` when it names none).
    pub layout: Option<String>,
    /// The Mac input source followed, for `host`.
    pub input_source: Option<&'static str>,
    /// The device's keyboards afterwards.
    pub keyboards: Vec<String>,
    /// The keyboards before the call.
    pub previous: Vec<String>,
    /// The device's commands run, in order.
    pub commands: Vec<String>,
    /// Whether the device's keyboard must be told (a set or restore changed something).
    pub changed: bool,
}

/// Applies `wanted` through the device's `defaults` (`run`), keeping in `saved` what the device
/// held before the first set (a restore writes it back and forgets it), then reads the keyboards
/// back and checks a set took. The caller posts [`CHANGED`] when [`Outcome::changed`].
pub fn apply(run: &mut Run<'_>, wanted: Wanted, saved: &mut Saved) -> Result<Outcome, String> {
    let previous = read(run, GLOBAL, APPLE_KEYBOARDS)?.unwrap_or_default();
    let mut commands = Vec::new();
    let mut input_source = None;
    let mut first = None;
    match wanted {
        Wanted::Read => {}
        Wanted::Set { layout, host } => {
            input_source = host;
            for (domain, name, _) in KEYS {
                if let std::collections::btree_map::Entry::Vacant(slot) = saved.entry(saved_key(domain, name)) {
                    let was =
                        if name == APPLE_KEYBOARDS { (!previous.is_empty()).then(|| previous.clone()) } else { read(run, domain, name)? };
                    slot.insert(was);
                }
            }
            let keyboards = arrange(&previous, layout);
            let next = keyboards.get(1).cloned().unwrap_or_else(|| keyboards[0].clone());
            write(run, KEYS[0], Some(&keyboards), &mut commands)?;
            write(run, KEYS[1], Some(&keyboards[..1]), &mut commands)?;
            write(run, KEYS[2], Some(&[keyboards[0].clone(), next]), &mut commands)?;
            first = Some(keyboards[0].clone());
        }
        Wanted::Restore => {
            if saved.is_empty() {
                return Err("nothing to restore: `keyboard_layout` hasn't changed this device's keyboards".into());
            }
            for key @ (domain, name, _) in KEYS {
                if let Some(was) = saved.remove(&saved_key(domain, name)) {
                    write(run, key, was.as_deref(), &mut commands)?;
                }
            }
        }
    }
    let keyboards = read(run, GLOBAL, APPLE_KEYBOARDS)?.unwrap_or_default();
    if let Some(first) = first
        && keyboards.first() != Some(&first)
    {
        return Err(format!(
            "the device's keyboards didn't change: `{GLOBAL} {APPLE_KEYBOARDS}` reads {keyboards:?} after writing `{first}` first"
        ));
    }
    let layout = keyboards.first().and_then(|k| hardware_of(k)).map(str::to_owned);
    Ok(Outcome { layout, input_source, keyboards, previous, changed: !commands.is_empty(), commands })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn layouts_are_found_by_device_name_or_mac_input_source_ignoring_case() {
        assert_eq!(find("German").map(|l| l.locale), Some("de_DE"));
        assert_eq!(find("german").map(|l| l.name), Some("German"));
        assert_eq!(find("com.apple.keylayout.German").map(|l| l.name), Some("German"));
        assert_eq!(find("com.apple.keylayout.ABC").map(|l| l.name), Some("US"));
        assert_eq!(find("com.apple.keylayout.Spanish-ISO").map(|l| l.name), Some("Spanish-ISO"));
        assert_eq!(find(" swissfrench ").map(|l| l.locale), Some("fr_CH"));
        assert_eq!(find("Klingon"), None);
    }

    #[test]
    fn the_table_has_one_row_per_name_and_input_source() {
        let mut names = std::collections::BTreeSet::new();
        let mut sources = std::collections::BTreeSet::new();
        for l in LAYOUTS {
            assert!(names.insert(l.name.to_ascii_lowercase()), "{} twice", l.name);
            assert!(!l.input_sources.is_empty(), "{} follows no input source", l.name);
            for s in l.input_sources {
                assert!(s.starts_with("com.apple.keylayout."), "{s}");
                assert!(sources.insert(s.to_ascii_lowercase()), "{s} twice");
            }
            assert!(l.locale.contains('_') && !l.software.is_empty(), "{}", l.name);
            assert!(!l.name.contains([';', '@', '=', ',']), "{} can't be an hw= value", l.name);
            // One rule: the device name is the followed Mac layout's own internal name.
            assert_eq!(l.input_sources[0].strip_prefix("com.apple.keylayout."), Some(l.name), "{}", l.name);
        }
    }

    #[test]
    fn distinct_mac_layouts_are_refused_never_mapped_onto_a_neighbor() {
        // Each types differently from every row (Polish – QWERTZ's Z is Y on Polish – Pro), so
        // `host` on such a Mac is refused rather than typing the wrong characters.
        for source in [
            "com.apple.keylayout.Polish",
            "com.apple.keylayout.Czech-QWERTY",
            "com.apple.keylayout.Turkish",
            "com.apple.keylayout.Turkish-QWERTY",
            "com.apple.keylayout.Russian-Phonetic",
            "com.apple.keylayout.RussianWin",
            "com.apple.keylayout.Italian",
            "com.apple.keylayout.Swedish",
            "com.apple.keylayout.Brazilian",
            "com.apple.keylayout.Brazilian-Pro",
            "com.apple.keylayout.Spanish",
            "com.apple.keylayout.British-PC",
            "com.apple.keylayout.French-numerical",
            "com.apple.keylayout.German-DIN-2137",
        ] {
            assert_eq!(find(source), None, "{source}");
            let e = wanted(Some("host"), || Ok(source.into())).expect_err(source);
            assert!(e.contains(&format!("`{source}` has no iOS hardware layout simee knows")), "{e}");
            let e = wanted(Some(source), || unreachable!()).expect_err(source);
            assert!(e.starts_with("unknown keyboard layout"), "{e}");
        }
    }

    #[test]
    fn wanted_reads_host_restore_and_names() {
        let never = || -> Result<String, String> { panic!("the host isn't asked") };
        assert_eq!(wanted(None, never), Ok(Wanted::Read));
        assert_eq!(wanted(Some("Restore"), never), Ok(Wanted::Restore));
        assert_eq!(wanted(Some("French"), never), Ok(Wanted::Set { layout: find("French").expect("row"), host: None }));
        let host = wanted(Some("host"), || Ok("com.apple.keylayout.german\n".into())).expect("host");
        assert_eq!(host, Wanted::Set { layout: find("German").expect("row"), host: Some("com.apple.keylayout.German") });
    }

    #[test]
    fn unknown_layouts_and_host_sources_are_refused_with_the_list() {
        let e = wanted(Some("Klingon"), || unreachable!()).expect_err("unknown");
        assert!(e.starts_with("unknown keyboard layout `Klingon`: use `host`, `restore`"), "{e}");
        assert!(e.contains("`German`") && e.contains("`US`"), "{e}");
        let e = wanted(Some("host"), || Ok("com.apple.inputmethod.Kotoeri.RomajiTyping".into())).expect_err("unmapped");
        assert!(e.contains("`com.apple.inputmethod.Kotoeri.RomajiTyping` has no iOS hardware layout"), "{e}");
        assert!(e.contains("`Swedish-Pro`"), "{e}");
        let e = wanted(Some("host"), || Err("no host here".into())).expect_err("no host");
        assert_eq!(e, "no host here");
    }

    #[test]
    fn the_host_source_is_read_from_defaults_output() {
        assert_eq!(host_source("com.apple.keylayout.German\n"), Ok("com.apple.keylayout.German".into()));
        assert!(host_source("").is_err());
        assert!(host_source("(\n)\n").is_err());
    }

    #[test]
    fn arranging_keeps_the_devices_own_keyboard_for_the_language_and_changes_only_hw() {
        let german = find("German").expect("row");
        let kbs =
            vec!["en_US@sw=QWERTY;hw=Automatic".to_owned(), "de_DE@sw=QWERTZ-German;hw=Automatic".to_owned(), "emoji@sw=Emoji".to_owned()];
        assert_eq!(arrange(&kbs, german), ["de_DE@sw=QWERTZ-German;hw=German", "en_US@sw=QWERTY;hw=Automatic", "emoji@sw=Emoji"]);
        // No keyboard for the language: a new one goes first.
        assert_eq!(arrange(&kbs[..1], find("French").expect("row")), ["fr_FR@sw=AZERTY-French;hw=French", "en_US@sw=QWERTY;hw=Automatic"]);
        // An entry with no fields gets hw= alone; an empty device gets the one entry.
        assert_eq!(arrange(&["en_US".to_owned()], find("Dvorak").expect("row")), ["en_US@hw=Dvorak"]);
        assert_eq!(arrange(&[], find("US").expect("row")), ["en_US@sw=QWERTY;hw=US"]);
        assert_eq!(hardware_of("de_DE@sw=QWERTZ-German;hw=Spanish-ISO"), Some("Spanish-ISO"));
        assert_eq!(hardware_of("emoji@sw=Emoji"), None);
    }

    /// A device's `defaults` in memory.
    #[derive(Default)]
    struct Device {
        defaults: BTreeMap<(String, String), Vec<String>>,
        /// Writes change nothing (a domain the device ignores).
        inert: bool,
        /// A missing key answers as iOS 27's `defaults` does (#1782), not as macOS's.
        ios27: bool,
    }

    impl Device {
        fn run(&mut self, program: &str, args: &[String]) -> Result<(String, String), String> {
            assert_eq!(program, "defaults");
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            let key = |d: &str, k: &str| (d.to_owned(), k.to_owned());
            Ok(match a.as_slice() {
                ["read", d, k] => match self.defaults.get(&key(d, k)) {
                    Some(v) if *k == LAST_USED => (format!("{}\n", v[0]), String::new()),
                    Some(v) => {
                        let items: Vec<String> = v.iter().map(|t| format!("    \"{t}\"")).collect();
                        (format!("(\n{}\n)\n", items.join(",\n")), String::new())
                    }
                    None if self.ios27 => (String::new(), format!("Error: Could not find key '{k}' in domain '{d}'.\n")),
                    None => (String::new(), format!("The domain/default pair of ({d}, {k}) does not exist\n")),
                },
                ["write", d, k, _, rest @ ..] => {
                    if !self.inert {
                        self.defaults.insert(key(d, k), rest.iter().map(|s| (*s).to_owned()).collect());
                    }
                    (String::new(), String::new())
                }
                ["delete", d, k] => match self.defaults.remove(&key(d, k)) {
                    Some(_) => (String::new(), String::new()),
                    None if self.ios27 => {
                        (String::new(), format!("Error: Could not find key '{k}' in domain '{d}'.\nDefaults have not been changed.\n"))
                    }
                    None => (String::new(), "... does not exist".into()),
                },
                _ => (String::new(), format!("fake device: {}", args.join(" "))),
            })
        }

        fn get(&self, d: &str, k: &str) -> Option<&Vec<String>> {
            self.defaults.get(&(d.to_owned(), k.to_owned()))
        }
    }

    fn go(dev: &mut Device, saved: &mut Saved, w: Wanted) -> Result<Outcome, String> {
        apply(&mut |p: &str, a: &[String]| dev.run(p, a), w, saved)
    }

    #[test]
    fn a_set_puts_the_layout_first_keeps_the_original_and_a_restore_puts_it_back() {
        let mut dev = Device::default();
        let us = vec!["en_US@sw=QWERTY;hw=Automatic".to_owned(), "emoji@sw=Emoji".to_owned()];
        dev.defaults.insert((GLOBAL.into(), APPLE_KEYBOARDS.into()), us.clone());
        let mut saved = Saved::new();

        let read = go(&mut dev, &mut saved, Wanted::Read).expect("read");
        assert_eq!((read.layout.as_deref(), read.changed, read.commands.len()), (Some("Automatic"), false, 0));
        assert!(saved.is_empty());

        let host = Wanted::Set { layout: find("German").expect("row"), host: Some("com.apple.keylayout.German") };
        let o = go(&mut dev, &mut saved, host).expect("set");
        assert_eq!(o.layout.as_deref(), Some("German"));
        assert_eq!(o.input_source, Some("com.apple.keylayout.German"));
        assert_eq!(o.previous, us);
        assert_eq!(o.keyboards[0], "de_DE@sw=QWERTZ-German;hw=German");
        assert!(o.changed);
        assert_eq!(
            o.commands,
            [
                "defaults write NSGlobalDomain AppleKeyboards -array de_DE@sw=QWERTZ-German;hw=German en_US@sw=QWERTY;hw=Automatic emoji@sw=Emoji",
                "defaults write com.apple.Preferences KeyboardLastUsed -string de_DE@sw=QWERTZ-German;hw=German",
                "defaults write com.apple.Preferences KeyboardsCurrentAndNext -array de_DE@sw=QWERTZ-German;hw=German en_US@sw=QWERTY;hw=Automatic",
            ]
        );
        assert_eq!(dev.get(PREFERENCES, LAST_USED).map(|v| v[0].as_str()), Some("de_DE@sw=QWERTZ-German;hw=German"));

        // A second set keeps the first original.
        let o = go(&mut dev, &mut saved, Wanted::Set { layout: find("French").expect("row"), host: None }).expect("again");
        assert_eq!(o.keyboards[..2], ["fr_FR@sw=AZERTY-French;hw=French", "de_DE@sw=QWERTZ-German;hw=German"]);
        assert_eq!(saved.get("NSGlobalDomain AppleKeyboards"), Some(&Some(us.clone())));
        assert_eq!(saved.get("com.apple.Preferences KeyboardLastUsed"), Some(&None));

        let o = go(&mut dev, &mut saved, Wanted::Restore).expect("restore");
        assert_eq!(o.keyboards, us);
        assert_eq!(o.layout.as_deref(), Some("Automatic"));
        assert!(saved.is_empty());
        assert_eq!(dev.get(PREFERENCES, LAST_USED), None, "a key the device didn't have is deleted again");
        assert_eq!(dev.get(PREFERENCES, CURRENT_AND_NEXT), None);

        let e = go(&mut dev, &mut saved, Wanted::Restore).expect_err("nothing saved");
        assert!(e.starts_with("nothing to restore"), "{e}");
    }

    #[test]
    fn a_set_the_device_ignores_is_an_error() {
        let mut dev = Device { inert: true, ..Device::default() };
        let mut saved = Saved::new();
        let e = go(&mut dev, &mut saved, Wanted::Set { layout: find("German").expect("row"), host: None }).expect_err("inert");
        assert!(e.starts_with("the device's keyboards didn't change"), "{e}");
        // What the device had (nothing) is kept, so a restore can still clean up.
        assert_eq!(saved.get("NSGlobalDomain AppleKeyboards"), Some(&None));
    }

    #[test]
    fn a_fresh_ios_27_device_with_no_keyboard_keys_reads_sets_and_restores() {
        // iOS 27's `defaults` says "Could not find key" for a key that isn't set (#1782).
        let mut dev = Device { ios27: true, ..Device::default() };
        let mut saved = Saved::new();
        let read = go(&mut dev, &mut saved, Wanted::Read).expect("read with no AppleKeyboards");
        assert_eq!((read.layout, read.keyboards.len()), (None, 0));

        let o = go(&mut dev, &mut saved, Wanted::Set { layout: find("German").expect("row"), host: None }).expect("set");
        assert_eq!(o.layout.as_deref(), Some("German"));
        assert_eq!(saved.get("com.apple.Preferences KeyboardLastUsed"), Some(&None));

        // Every key was absent before, so a restore deletes each one again.
        let o = go(&mut dev, &mut saved, Wanted::Restore).expect("restore");
        assert_eq!((o.layout, o.keyboards.len()), (None, 0));
        assert!(dev.defaults.is_empty());
        // Deleting a key that is already gone is fine too.
        let mut ran = Vec::new();
        defaults(&mut |p: &str, a: &[String]| dev.run(p, a), argv(&["delete", PREFERENCES, LAST_USED]), &mut ran).expect("delete absent");
    }

    #[test]
    fn only_a_set_carries_the_note() {
        assert_eq!(note(Wanted::Set { layout: find("German").expect("row"), host: None }), Some(NOTE));
        assert_eq!(note(Wanted::Restore), None, "a restore puts the device's own keyboards back");
        assert_eq!(note(Wanted::Read), None);
    }
}
