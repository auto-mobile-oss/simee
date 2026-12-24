//! `keyboard_layout` (#1244, #1830): which layout an iOS device's hardware keyboard uses, so the
//! keys the desktop (or `key`) sends type what a non-US user expects, the host's own layout by
//! default.
//!
//! An iOS keyboard is an `AppleKeyboards` entry in the device's global defaults,
//! `<locale>@sw=<software layout>;hw=<hardware layout>`, and the hardware keyboard types through
//! the `hw=` layout of the keyboard in use. [`apply`] puts an entry for the wanted layout's language
//! first (keeping the device's own entry for that language and changing only its `hw=`), makes it
//! the keyboard last used, and keeps what the device had so `restore` can put it back. Every change
//! goes through the device's own `defaults`, as `locale` does ([`crate::locale::Run`]).
//!
//! Writing the defaults isn't enough to change what keys type (#1782, #1830): the keyboard in use
//! lives in each app's input-mode controller, which only a switch moves. So the caller then posts
//! [`CHANGED`] (the device's CoreSimulatorBridge rereads the keyboards, ours first) and switches
//! the keyboard to [`Outcome::switch_to`] through `-[SimDevice setKeyboardLanguage:error:]`, the
//! call Simulator's "Use the Same Keyboard Language as macOS" makes: the bridge picks the first
//! enabled keyboard for that language (ours, with its `hw=`), saves the input modes and makes it
//! the last used, and apps follow within a few seconds ([`SETTLE`]). No app or daemon is
//! relaunched. Measured on iOS 27.2 and 26.5 (docs/ios-versions.md).
//!
//! The host's layout is the Mac's current keyboard input source
//! (`com.apple.HIToolbox AppleCurrentKeyboardLayoutInputSourceID`, e.g.
//! `com.apple.keylayout.German`), mapped through [`LAYOUTS`]. A source the table doesn't name is
//! refused with the list, never guessed.
//!
//! The table's hardware layout names follow one rule (see [`LAYOUTS`]); docs/ios-versions.md says
//! which ones a device has typed through.

use crate::locale::{APPLE_LANGUAGES, APPLE_LOCALE, GLOBAL, Run, Saved, key_absent, parse_defaults};

/// One hardware keyboard layout: its name, its name on the device (`hw=`), the Mac input source
/// that follows it, and the keyboard the device gets when it has none for that language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// The layout's name in calls and answers: the Mac layout's internal name.
    pub name: &'static str,
    /// The device's hardware layout name, the `hw=` of an `AppleKeyboards` entry: a key of the
    /// runtime's `USBKeyboardLayouts.plist`, usually `name`, but `Swiss German` for `SwissGerman`.
    pub hw: &'static str,
    /// The Mac keyboard input sources that map to it (the first is the canonical one).
    pub input_sources: &'static [&'static str],
    /// The keyboard's locale, the part of an entry before `@`.
    pub locale: &'static str,
    /// The software layout a new entry gets (`sw=`).
    pub software: &'static str,
}

const fn l(name: &'static str, input_sources: &'static [&'static str], locale: &'static str, software: &'static str) -> Layout {
    Layout { name, hw: name, input_sources, locale, software }
}

/// A row whose device name differs from its Mac name.
const fn renamed(
    name: &'static str,
    hw: &'static str,
    input_sources: &'static [&'static str],
    locale: &'static str,
    software: &'static str,
) -> Layout {
    Layout { name, hw, input_sources, locale, software }
}

/// The layouts `keyboard_layout` knows, by device name.
///
/// One rule for every row: the name is the internal name of the Mac layout the row follows, its
/// input source without `com.apple.keylayout.` (`Italian-Pro` for Italian, not the QZERTY
/// `Italian`; `Swedish-Pro`, not Swedish – Legacy). The device name (`hw=`) is the same layout's
/// key in the runtime's `System/Library/KeyboardLayouts/USBKeyboardLayouts.bundle`, which spells
/// eight of them differently (`Swiss German`, `Italian - Pro`; the same on iOS 26.5 and 27.2): a
/// name the device doesn't know types the software layout's keys instead (#1830). A row follows
/// only Mac sources that type the same characters (US, ABC and ABC – Extended); a distinct Mac
/// layout (Polish – QWERTZ, Czech – QWERTY, Turkish F, Russian – Phonetic, the Legacy and PC
/// variants) has no row and is refused, never mapped onto a neighbor. docs/ios-versions.md says
/// which rows a device has typed through.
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
    renamed("SwissGerman", "Swiss German", &["com.apple.keylayout.SwissGerman"], "de_CH", "QWERTZ-German"),
    l("French", &["com.apple.keylayout.French"], "fr_FR", "AZERTY-French"),
    l("French-PC", &["com.apple.keylayout.French-PC"], "fr_FR", "AZERTY-French"),
    l("Belgian", &["com.apple.keylayout.Belgian"], "fr_BE", "AZERTY-French"),
    renamed("SwissFrench", "Swiss French", &["com.apple.keylayout.SwissFrench"], "fr_CH", "QWERTZ-French"),
    renamed("Canadian-CSA", "Canadian - CSA", &["com.apple.keylayout.Canadian-CSA"], "fr_CA", "QWERTY-French"),
    renamed("Spanish-ISO", "Spanish - ISO", &["com.apple.keylayout.Spanish-ISO"], "es_ES", "QWERTY-Spanish"),
    renamed("LatinAmerican", "Latin American", &["com.apple.keylayout.LatinAmerican"], "es_MX", "QWERTY-Spanish"),
    renamed("Italian-Pro", "Italian - Pro", &["com.apple.keylayout.Italian-Pro"], "it_IT", "QWERTY"),
    l("Portuguese", &["com.apple.keylayout.Portuguese"], "pt_PT", "QWERTY"),
    l("Brazilian-ABNT2", &["com.apple.keylayout.Brazilian-ABNT2"], "pt_BR", "QWERTY"),
    l("Dutch", &["com.apple.keylayout.Dutch"], "nl_NL", "QWERTY"),
    l("Danish", &["com.apple.keylayout.Danish"], "da_DK", "QWERTY-Danish"),
    l("Finnish", &["com.apple.keylayout.Finnish"], "fi_FI", "QWERTY-Finnish"),
    l("Norwegian", &["com.apple.keylayout.Norwegian"], "nb_NO", "QWERTY-Norwegian"),
    renamed("Swedish-Pro", "Swedish - Pro", &["com.apple.keylayout.Swedish-Pro"], "sv_SE", "QWERTY-Swedish"),
    renamed("PolishPro", "Polish Pro", &["com.apple.keylayout.PolishPro"], "pl_PL", "QWERTY"),
    l("Czech", &["com.apple.keylayout.Czech"], "cs_CZ", "QWERTZ"),
    l("Turkish-QWERTY-PC", &["com.apple.keylayout.Turkish-QWERTY-PC"], "tr_TR", "QWERTY"),
    l("Russian", &["com.apple.keylayout.Russian"], "ru_RU", "Russian"),
];

/// The Darwin notification the device's keyboard rereads its preferences on.
pub const CHANGED: &str = "AppleKeyboardsPreferencesChangedNotification";

/// How long apps take to follow the bridge's switch: on iOS 27.2 SpringBoard rebuilt its hardware
/// layout half a second after it, the foreground app 0.5 s after when idle and 2.3 s after when it
/// had typed just before (its keyboard applies the change once its text session settles); keys sent
/// before that still type the old layout (#1830). The call waits this long.
pub const SETTLE: std::time::Duration = std::time::Duration::from_secs(3);

/// How long the bridge takes to reread the keyboards after [`CHANGED`]: switched at once, it
/// switched from its old list and saved that over ours (iOS 27.2, #1830). The call waits this long
/// before switching, longer on its one retry.
pub const REREAD: std::time::Duration = std::time::Duration::from_millis(300);

/// The keyboard a restore switches to when the device had none listed and names no language
/// either (no `AppleLocale`, no `AppleLanguages`): the simulator's own.
pub const DEFAULT_LOCALE: &str = "en_US";

/// The language a restore switches to when the device had no keyboards listed: its own region
/// format (`AppleLocale`, `fr_FR`), else its first language (`AppleLanguages`, `fr-FR` as
/// `fr_FR`), else [`DEFAULT_LOCALE`]. The bridge then saves its default keyboards for it.
pub fn device_language(locale: Option<&[String]>, languages: Option<&[String]>) -> String {
    let first = |v: Option<&[String]>| v.and_then(<[String]>::first).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    // A region format can carry `@` keywords (`en_US@calendar=gregorian`); the bridge wants the locale.
    first(locale)
        .map(|l| l.split('@').next().unwrap_or_default().to_owned())
        .filter(|l| !l.is_empty())
        .or_else(|| first(languages).map(|l| l.replace('-', "_")))
        .unwrap_or_else(|| DEFAULT_LOCALE.to_owned())
}

/// The layout's name for a device name (`SwissGerman` for `Swiss German`), or the device name
/// itself when no row has it (`Automatic`).
pub fn name_of(hw: &str) -> String {
    LAYOUTS.iter().find(|l| l.hw == hw).map_or_else(|| hw.to_owned(), |l| l.name.to_owned())
}

/// What a set answers beside the keyboards: the keys simee sends now type the layout, and `type`
/// enters the text it is given under any.
pub const NOTE: &str = "the keys simee sends (desktop, `key`) now type this layout, checked on iOS 27.2 and 26.5 for German (#1830); `type` enters its text as given: it pastes what this layout's keys would change";

/// What a restore answers: a device that had no keyboards listed gets the bridge's default list
/// for its own language, which the switch back saves.
pub const RESTORE_NOTE: &str = "the device's keyboards and last-used keyboard are back and its keyboard switched back; a device that had no keyboards listed now lists the default ones for its own language (`AppleLocale`, else `AppleLanguages`), which the switch saves";

/// The `note` a call answers: [`NOTE`] on a set, [`RESTORE_NOTE`] on a restore; a read has none.
pub fn note(wanted: Wanted) -> Option<&'static str> {
    match wanted {
        Wanted::Set { .. } => Some(NOTE),
        Wanted::Restore => Some(RESTORE_NOTE),
        Wanted::Read => None,
    }
}

/// An `AppleKeyboards` entry's locale, the part before `@` (`de_DE` of
/// `de_DE@sw=QWERTZ-German;hw=German`).
pub fn locale_of(entry: &str) -> &str {
    split(entry).0
}

/// The global key listing the device's keyboards.
pub const APPLE_KEYBOARDS: &str = "AppleKeyboards";
/// The domain of the keyboard last used, which the device's keyboard starts on.
pub const PREFERENCES: &str = "com.apple.Preferences";
pub const LAST_USED: &str = "KeyboardLastUsed";
pub const CURRENT_AND_NEXT: &str = "KeyboardsCurrentAndNext";

/// The keys a set keeps and a restore puts back: (domain, key, an array rather than a string). A
/// set writes the keyboards and the last used and deletes `KeyboardsCurrentAndNext`: with either
/// a stale last used or any `KeyboardsCurrentAndNext`, the foreground app kept its old layout for
/// about 3 seconds after the switch, while SpringBoard took half a second (iOS 27.2, #1830). The
/// bridge's switch writes neither.
const KEYS: [(&str, &str, bool); 3] =
    [(GLOBAL, APPLE_KEYBOARDS, true), (PREFERENCES, LAST_USED, false), (PREFERENCES, CURRENT_AND_NEXT, true)];

/// Every layout's device name, as an error lists them.
pub fn names() -> String {
    LAYOUTS.iter().map(|l| format!("`{}`", l.name)).collect::<Vec<_>>().join(", ")
}

/// The layout named `query`: a name (`SwissGerman`), a device name (`Swiss German`) or a Mac input
/// source (`com.apple.keylayout.SwissGerman`), ignoring case.
pub fn find(query: &str) -> Option<&'static Layout> {
    let q = query.trim();
    LAYOUTS.iter().find(|l| {
        l.name.eq_ignore_ascii_case(q) || l.hw.eq_ignore_ascii_case(q) || l.input_sources.iter().any(|s| s.eq_ignore_ascii_case(q))
    })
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

/// What the keys of a US keyboard type through one of the device's keyboards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keys {
    /// What they type on a US keyboard.
    Us,
    /// The same Latin letters (but these), digits where `digits`, and space.
    Letters { but: &'static str, digits: bool },
    /// Nothing to rely on: another script, an input method, letters moved around.
    Other,
}

fn keys_of(entry: &str) -> Keys {
    const QWERTY: Keys = Keys::Letters { but: "", digits: true };
    const QWERTZ: Keys = Keys::Letters { but: "yz", digits: true };
    const AZERTY: Keys = Keys::Letters { but: "aqwzm", digits: false };
    // `Automatic` is the hardware layout of the entry's own language.
    let named = hardware_of(entry).filter(|hw| !hw.eq_ignore_ascii_case("Automatic"));
    let locale = match named {
        Some(hw) => match LAYOUTS.iter().find(|l| l.hw == hw) {
            Some(Layout { name: "Dvorak" | "Colemak", .. }) | None => return Keys::Other,
            // The Mac's Canadian CSA is a QWERTY, unlike France's.
            Some(l) => l.locale,
        },
        None => locale_of(entry),
    };
    let language = locale.split(['_', '-']).next().unwrap_or_default();
    match (locale, language) {
        ("en_US" | "en_AU" | "en_CA", _) => Keys::Us,
        ("fr_CH", _) => QWERTZ,
        ("fr_CA", _) => QWERTY,
        (_, "en" | "es" | "it" | "pt" | "nl" | "da" | "fi" | "nb" | "sv" | "pl") => QWERTY,
        (_, "de") => QWERTZ,
        (_, "fr") => AZERTY,
        _ => Keys::Other,
    }
}

/// Whether the keys of a US keyboard type `text` through every one of `keyboards` (#4851): the
/// device doesn't say which of them is in use, so one that would change a character counts. Keys
/// that type no character (Return, Tab, Escape, Backspace) are the same on all; an emoji keyboard
/// takes no hardware keys. With no keyboards listed the device's own language decides, so pass
/// [`device_language`].
pub fn types_as_given(keyboards: &[String], text: &str) -> bool {
    keyboards.iter().filter(|k| locale_of(k) != "emoji").all(|k| match keys_of(k) {
        Keys::Us => true,
        Keys::Letters { but, digits } => text.chars().all(|c| {
            c.is_control()
                || c == ' '
                || (digits && c.is_ascii_digit())
                || (c.is_ascii_alphabetic() && !but.contains(c.to_ascii_lowercase()))
        }),
        Keys::Other => text.chars().all(char::is_control),
    })
}

/// The device's keyboards with `layout` in use: the device's entry for the layout's locale (or a
/// new one) first, with its `hw=` the layout's; the others after it, unchanged.
pub fn arrange(keyboards: &[String], layout: &Layout) -> Vec<String> {
    let own = keyboards.iter().position(|k| split(k).0 == layout.locale);
    let first = match own {
        Some(i) => with_hardware(&keyboards[i], layout.hw),
        None => format!("{}@sw={};hw={}", layout.locale, layout.software, layout.hw),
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
    /// The hardware layout in use afterwards by its name in [`LAYOUTS`] (`SwissGerman`), the first
    /// keyboard's `hw=` as is when no row has it (`Automatic`); `None` when it names none.
    pub layout: Option<String>,
    /// The first keyboard's `hw=` as the device spells it (`Swiss German`).
    pub hw: Option<String>,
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
    /// The language the caller switches the keyboard in use to (`setKeyboardLanguage:`) after
    /// posting [`CHANGED`]: a set's layout's locale, a restore's first keyboard's (or the device's
    /// own language, [`device_language`], when it had none); a read switches nothing.
    pub switch_to: Option<String>,
    /// The keyboard a set wrote first, which must still be first after the switch.
    pub wrote: Option<String>,
    /// On a read, the keys a set changes as the device has them now (what a `restore` given them
    /// as `restore_to` puts back exactly, [`restore_to`]); empty on a set or a restore.
    pub state: Saved,
}

impl Outcome {
    /// Whether the switch kept what the call wrote: a set's keyboard still first (the bridge saves
    /// its own list, so a switch made before it reread ours puts its old list back).
    pub fn took(&self) -> bool {
        self.wrote.as_ref().is_none_or(|w| self.keyboards.first() == Some(w))
    }
}

/// Applies `wanted` through the device's `defaults` (`run`), keeping in `saved` what the device
/// held before the first set (a restore writes it back and forgets it), then reads the keyboards
/// back and checks a set took. The caller posts [`CHANGED`] when [`Outcome::changed`].
pub fn apply(run: &mut Run<'_>, wanted: Wanted, saved: &mut Saved) -> Result<Outcome, String> {
    let previous = read(run, GLOBAL, APPLE_KEYBOARDS)?.unwrap_or_default();
    let mut commands = Vec::new();
    let mut input_source = None;
    let mut first = None;
    let mut switch_to = None;
    let mut state = Saved::new();
    match wanted {
        Wanted::Read => {
            for (domain, name, _) in KEYS {
                let now = if name == APPLE_KEYBOARDS { (!previous.is_empty()).then(|| previous.clone()) } else { read(run, domain, name)? };
                state.insert(saved_key(domain, name), now);
            }
        }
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
            write(run, KEYS[0], Some(&keyboards), &mut commands)?;
            write(run, KEYS[1], Some(&keyboards[..1]), &mut commands)?;
            write(run, KEYS[2], None, &mut commands)?;
            switch_to = Some(locale_of(&keyboards[0]).to_owned());
            first = Some(keyboards[0].clone());
        }
        Wanted::Restore => {
            if saved.is_empty() {
                return Err("nothing to restore: `keyboard_layout` hasn't changed this device's keyboards".into());
            }
            let restored = saved.get(&saved_key(GLOBAL, APPLE_KEYBOARDS)).cloned().flatten();
            for key @ (domain, name, _) in KEYS {
                if let Some(was) = saved.remove(&saved_key(domain, name)) {
                    write(run, key, was.as_deref(), &mut commands)?;
                }
            }
            let back = match restored.as_deref().and_then(<[String]>::first) {
                Some(k) => locale_of(k).to_owned(),
                None => device_language(read(run, GLOBAL, APPLE_LOCALE)?.as_deref(), read(run, GLOBAL, APPLE_LANGUAGES)?.as_deref()),
            };
            switch_to = Some(back);
        }
    }
    let keyboards = read(run, GLOBAL, APPLE_KEYBOARDS)?.unwrap_or_default();
    if let Some(first) = &first
        && keyboards.first() != Some(first)
    {
        return Err(format!(
            "the device's keyboards didn't change: `{GLOBAL} {APPLE_KEYBOARDS}` reads {keyboards:?} after writing `{first}` first"
        ));
    }
    let hw = keyboards.first().and_then(|k| hardware_of(k)).map(str::to_owned);
    let layout = hw.as_deref().map(name_of);
    Ok(Outcome { layout, hw, input_source, keyboards, previous, changed: !commands.is_empty(), commands, switch_to, wrote: first, state })
}

/// A `restore_to` parameter: the `restore_to` a read answered, every key a set changes with its
/// value then (null when the device didn't have it). A restore given it writes exactly that back
/// instead of what the device's saved state holds, which it leaves alone.
pub fn restore_to(value: &serde_json::Value) -> Result<Saved, String> {
    let keys: std::collections::BTreeSet<String> = KEYS.iter().map(|(d, k, _)| saved_key(d, k)).collect();
    let bad = || {
        let names = keys.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", ");
        format!("`restore_to` is the `restore_to` a read answered: an object with {names}, each null or an array of strings")
    };
    let state: Saved = serde_json::from_value(value.clone()).map_err(|_| bad())?;
    if !state.keys().eq(keys.iter()) {
        return Err(bad());
    }
    Ok(state)
}

/// Reads the device's keyboards again after the switch into `out` (the bridge saves the input
/// modes it switched with, so a device that had none listed now lists its defaults).
pub fn reread(run: &mut Run<'_>, out: &mut Outcome) -> Result<(), String> {
    out.keyboards = read(run, GLOBAL, APPLE_KEYBOARDS)?.unwrap_or_default();
    out.hw = out.keyboards.first().and_then(|k| hardware_of(k)).map(str::to_owned);
    out.layout = out.hw.as_deref().map(name_of);
    Ok(())
}

/// The `layout` a window asks for when it starts driving a device: the host's input source.
pub const FOLLOW_HOST: &str = "host";
/// The `layout` it asks for when the last window lets the device go.
pub const RESTORE: &str = "restore";

/// The desktop following the host's layout on the iOS devices its windows drive (#1244): the
/// first window to drive a device reads its keyboards (`restore_to`, the state `S`) and asks
/// `keyboard_layout {layout: "host"}`, and the last one to let it go asks `restore` with that
/// state, so the device gets back exactly what it had when the desktop took it, never an older
/// original. A restore is owed whenever the set may have written something: it worked, or it failed
/// and the device no longer reads as it did. A restore that fails stays owed (the next let-go or
/// the quit tries it again), and a device driven again while owed keeps the state it first had.
/// Two windows on one device (the main window handing it to a pop-out) follow once and restore
/// once. The caller runs the calls in the order these return them.
#[derive(Debug)]
pub struct HostFollow<S> {
    /// How many windows drive each device.
    held: std::collections::BTreeMap<String, usize>,
    /// The devices a restore is owed, with the state it puts back.
    owed: std::collections::BTreeMap<String, S>,
}

impl<S> Default for HostFollow<S> {
    fn default() -> Self {
        Self { held: std::collections::BTreeMap::new(), owed: std::collections::BTreeMap::new() }
    }
}

impl<S> HostFollow<S> {
    /// A window started driving `udid`: the `layout` to ask for, on the first one only.
    pub fn attach(&mut self, udid: &str) -> Option<&'static str> {
        let n = self.held.entry(udid.to_owned()).or_default();
        *n += 1;
        (*n == 1).then_some(FOLLOW_HOST)
    }

    /// The state a restore of `udid` already owes, which a new follow keeps rather than reading
    /// the device (still on the host's layout) again.
    pub fn owed(&self, udid: &str) -> Option<&S> {
        self.owed.get(udid)
    }

    /// What the [`FOLLOW_HOST`] call on `udid` left: `Some(state)` when it may have changed the
    /// device, which is then owed a restore to `state` (kept if one was owed already).
    pub fn followed(&mut self, udid: &str, restore_to: Option<S>) {
        if let Some(state) = restore_to
            && self.held.contains_key(udid)
        {
            self.owed.entry(udid.to_owned()).or_insert(state);
        }
    }

    /// A window let `udid` go: the state to restore when it was the last one and one is owed.
    pub fn detach(&mut self, udid: &str) -> Option<S> {
        let n = self.held.get_mut(udid)?;
        *n -= 1;
        if *n > 0 {
            return None;
        }
        self.held.remove(udid);
        self.owed.remove(udid)
    }

    /// The device is about to stop while windows still drive it: the state to restore now, when
    /// one is owed. Nothing is owed after it, so the windows' later let-go and the quit ask
    /// nothing more; they stay counted, so a window still holding the device doesn't follow again.
    pub fn release(&mut self, udid: &str) -> Option<S> {
        self.owed.remove(udid)
    }

    /// The restore [`detach`](Self::detach) answered failed: still owed, tried again on the
    /// next let-go or the quit.
    pub fn unrestored(&mut self, udid: &str, state: S) {
        self.owed.entry(udid.to_owned()).or_insert(state);
    }

    /// The app is quitting: every device still owed a restore, which it asks before it exits.
    pub fn quit(&mut self) -> Vec<(String, S)> {
        self.held.clear();
        std::mem::take(&mut self.owed).into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn us_keys_type_the_text_given_only_where_every_listed_keyboard_agrees() {
        let of = |entries: &[&str]| entries.iter().map(|&s| s.to_owned()).collect::<Vec<_>>();
        let us = of(&["en_US@sw=QWERTY;hw=Automatic", "emoji@sw=Emoji"]);
        assert!(types_as_given(&us, "az q yz 1;m\n") && types_as_given(&[], "yz"));
        let german = of(&["en_US@sw=QWERTY;hw=Automatic", "emoji@sw=Emoji", "de_DE@sw=QWERTZ-German;hw=Automatic"]);
        assert!(types_as_given(&german, "Hello 42\n"));
        for changed in ["yes", "Zoo", "a-b", "a@b"] {
            assert!(!types_as_given(&german, changed), "{changed}");
        }
        let french = of(&["fr_FR@sw=AZERTY-French;hw=Automatic"]);
        assert!(types_as_given(&french, "hello\t") && !types_as_given(&french, "a") && !types_as_given(&french, "1"));
        // The layout named beats the entry's language.
        assert!(!types_as_given(&of(&["en_US@sw=QWERTY;hw=German"]), "y"));
        assert!(types_as_given(&of(&["de_DE@sw=QWERTZ-German;hw=US"]), "y;"));
        // A device that lists none is its own language; keys no one keyboard promises are control keys only.
        assert!(!types_as_given(&of(&["fr_FR"]), "a") && types_as_given(&of(&["en_GB"]), "yes") && !types_as_given(&of(&["en_GB"]), "@"));
        for other in ["ru_RU@sw=Russian;hw=Automatic", "en_US@sw=QWERTY;hw=Dvorak", "en_US@sw=QWERTY;hw=Unheard Of"] {
            assert!(!types_as_given(&of(&[other]), "e") && types_as_given(&of(&[other]), "\n"), "{other}");
        }
    }

    #[test]
    fn the_first_window_follows_the_host_and_the_last_restores() {
        let mut f = HostFollow::default();
        assert_eq!(f.attach("A"), Some(FOLLOW_HOST));
        f.followed("A", Some("as attached"));
        // A pop-out takes the device before the main window lets it go.
        assert_eq!(f.attach("A"), None);
        assert_eq!(f.detach("A"), None);
        assert_eq!(f.detach("A"), Some("as attached"));
        // Let go of twice (a stray drop) asks nothing more.
        assert_eq!(f.detach("A"), None);
        // Driven again later, it follows again.
        assert_eq!(f.attach("A"), Some(FOLLOW_HOST));
        assert_eq!(f.owed("A"), None, "a fresh follow reads the device again");
    }

    #[test]
    fn a_released_device_is_restored_once_while_windows_still_hold_it() {
        let mut f = HostFollow::default();
        assert_eq!(f.attach("A"), Some(FOLLOW_HOST));
        f.followed("A", Some("own"));
        assert_eq!(f.attach("A"), None);
        assert_eq!(f.release("A"), Some("own"));
        assert_eq!(f.release("A"), None, "once");
        assert_eq!(f.detach("A"), None);
        assert_eq!(f.attach("A"), None, "a window still holds it: no second follow");
        assert_eq!(f.detach("A"), None);
        assert_eq!(f.detach("A"), None, "nothing owed at the last let-go");
        assert!(f.quit().is_empty());
    }

    #[test]
    fn a_set_that_changed_nothing_is_never_restored() {
        let mut f = HostFollow::<&str>::default();
        assert_eq!(f.attach("A"), Some(FOLLOW_HOST));
        f.followed("A", None);
        assert_eq!(f.detach("A"), None);
        assert!(f.quit().is_empty());
    }

    #[test]
    fn an_answer_after_the_window_let_go_owes_nothing() {
        let mut f = HostFollow::default();
        f.attach("A");
        f.detach("A");
        f.followed("A", Some("x"));
        assert!(f.quit().is_empty());
    }

    #[test]
    fn a_failed_restore_stays_owed_and_a_new_follow_keeps_the_first_state() {
        let mut f = HostFollow::default();
        f.attach("A");
        f.followed("A", Some("French"));
        let state = f.detach("A").expect("owed");
        f.unrestored("A", state);
        // Driven again: the device still types the host's layout, so its first state is kept.
        assert_eq!(f.attach("A"), Some(FOLLOW_HOST));
        assert_eq!(f.owed("A"), Some(&"French"));
        f.followed("A", Some("host's"));
        assert_eq!(f.detach("A"), Some("French"));
        // Failed again and never driven again: the quit still owes it.
        f.unrestored("A", "French");
        assert_eq!(f.quit(), [("A".to_owned(), "French")]);
    }

    #[test]
    fn quitting_restores_every_device_still_followed() {
        let mut f = HostFollow::default();
        for d in ["B", "A", "C"] {
            f.attach(d);
        }
        f.followed("A", Some(1));
        f.followed("B", Some(2));
        f.followed("C", None);
        assert_eq!(f.quit(), [("A".to_owned(), 1), ("B".to_owned(), 2)]);
        assert!(f.quit().is_empty());
        assert_eq!(f.detach("A"), None);
    }

    #[test]
    fn a_read_answers_the_state_a_restore_to_puts_back_exactly() {
        let mut dev = Device::default();
        let french = vec!["fr_FR@sw=AZERTY-French;hw=French".to_owned()];
        dev.defaults.insert((GLOBAL.into(), APPLE_KEYBOARDS.into()), french.clone());
        dev.defaults.insert((PREFERENCES.into(), LAST_USED.into()), french.clone());
        let read = go(&mut dev, &mut Saved::new(), Wanted::Read).expect("read");
        let json = serde_json::to_value(&read.state).expect("json");
        let mut state = restore_to(&json).expect("a read's state is a restore_to");
        // The follow's set keeps what it saves apart from the device's saved state (`save: false`).
        let mut own = Saved::new();
        go(&mut dev, &mut own, Wanted::Set { layout: find("German").expect("row"), host: None }).expect("set");
        let o = go(&mut dev, &mut state, Wanted::Restore).expect("restore_to");
        assert_eq!(o.keyboards, french, "what it had at attach, not the older original");
        assert_eq!(dev.get(PREFERENCES, LAST_USED), Some(&french));
        assert_eq!(dev.get(PREFERENCES, CURRENT_AND_NEXT), None);
        assert_eq!(o.switch_to.as_deref(), Some("fr_FR"));
        assert!(own.len() == 3 && state.is_empty(), "the set kept its own copy; the restore used up the state it was given");

        for bad in [serde_json::json!({}), serde_json::json!([1]), serde_json::json!({"NSGlobalDomain AppleKeyboards": "x"})] {
            assert!(restore_to(&bad).expect_err("bad").starts_with("`restore_to` is"), "{bad}");
        }
    }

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
            assert!(!l.hw.contains([';', '@', '=', ',']), "{} can't be an hw= value", l.hw);
            // One rule: the device name is the followed Mac layout's own internal name.
            assert_eq!(l.input_sources[0].strip_prefix("com.apple.keylayout."), Some(l.name), "{}", l.name);
        }
    }

    #[test]
    fn device_names_are_the_runtimes_usb_keyboard_layout_keys() {
        // USBKeyboardLayouts.plist on iOS 26.5 and 27.2 spells these eight with spaces (#1830);
        // `hw=SwissGerman` typed German's keys on 27.2, `hw=Swiss German` is the device's.
        let renamed: Vec<(&str, &str)> = LAYOUTS.iter().filter(|l| l.name != l.hw).map(|l| (l.name, l.hw)).collect();
        assert_eq!(
            renamed,
            [
                ("SwissGerman", "Swiss German"),
                ("SwissFrench", "Swiss French"),
                ("Canadian-CSA", "Canadian - CSA"),
                ("Spanish-ISO", "Spanish - ISO"),
                ("LatinAmerican", "Latin American"),
                ("Italian-Pro", "Italian - Pro"),
                ("Swedish-Pro", "Swedish - Pro"),
                ("PolishPro", "Polish Pro"),
            ]
        );
        assert_eq!(find("swiss german").map(|l| l.name), Some("SwissGerman"));
        let kbs = arrange(&[], find("SwissGerman").expect("row"));
        assert_eq!(kbs, ["de_CH@sw=QWERTZ-German;hw=Swiss German"]);
        assert_eq!(hardware_of(&kbs[0]), Some("Swiss German"));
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
        assert_eq!(read.switch_to, None, "a read switches nothing");
        assert!(saved.is_empty());

        let host = Wanted::Set { layout: find("German").expect("row"), host: Some("com.apple.keylayout.German") };
        let o = go(&mut dev, &mut saved, host).expect("set");
        assert_eq!(o.layout.as_deref(), Some("German"));
        assert_eq!(o.input_source, Some("com.apple.keylayout.German"));
        assert_eq!(o.previous, us);
        assert_eq!(o.keyboards[0], "de_DE@sw=QWERTZ-German;hw=German");
        assert!(o.changed);
        // Writing isn't enough (#1830): the keyboard in use switches to the layout's language,
        // whose first enabled keyboard is the one just written.
        assert_eq!(o.switch_to.as_deref(), Some("de_DE"));
        assert_eq!(
            o.commands,
            [
                "defaults write NSGlobalDomain AppleKeyboards -array de_DE@sw=QWERTZ-German;hw=German en_US@sw=QWERTY;hw=Automatic emoji@sw=Emoji",
                "defaults write com.apple.Preferences KeyboardLastUsed -string de_DE@sw=QWERTZ-German;hw=German",
                "defaults delete com.apple.Preferences KeyboardsCurrentAndNext",
            ]
        );
        // A stale last used or any KeyboardsCurrentAndNext held the foreground app on the old
        // layout after the switch (#1830): the one is the new keyboard, the other gone.
        assert_eq!(dev.get(PREFERENCES, LAST_USED).map(|v| v[0].as_str()), Some("de_DE@sw=QWERTZ-German;hw=German"));
        assert_eq!(dev.get(PREFERENCES, CURRENT_AND_NEXT), None);
        assert_eq!(saved.get("com.apple.Preferences KeyboardsCurrentAndNext"), Some(&None));

        // A second set keeps the first original.
        let o = go(&mut dev, &mut saved, Wanted::Set { layout: find("French").expect("row"), host: None }).expect("again");
        assert_eq!(o.keyboards[..2], ["fr_FR@sw=AZERTY-French;hw=French", "de_DE@sw=QWERTZ-German;hw=German"]);
        assert_eq!(saved.get("NSGlobalDomain AppleKeyboards"), Some(&Some(us.clone())));
        assert_eq!(saved.get("com.apple.Preferences KeyboardLastUsed"), Some(&None));

        let o = go(&mut dev, &mut saved, Wanted::Restore).expect("restore");
        assert_eq!(o.keyboards, us);
        assert_eq!(o.layout.as_deref(), Some("Automatic"));
        assert_eq!(o.switch_to.as_deref(), Some("en_US"), "back to the device's own first keyboard");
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

        // Every key was absent before, so a restore deletes each one again and switches to the
        // simulator's own keyboard.
        let mut o = go(&mut dev, &mut saved, Wanted::Restore).expect("restore");
        assert_eq!((o.layout.as_deref(), o.keyboards.len()), (None, 0));
        assert_eq!(o.switch_to.as_deref(), Some(DEFAULT_LOCALE), "no AppleLocale or AppleLanguages either");
        assert!(dev.defaults.is_empty());
        // The switch saves the bridge's input modes; a reread answers them.
        dev.defaults.insert((GLOBAL.into(), APPLE_KEYBOARDS.into()), vec!["en_US@sw=QWERTY;hw=Automatic".into()]);
        reread(&mut |p: &str, a: &[String]| dev.run(p, a), &mut o).expect("reread");
        assert_eq!((o.layout.as_deref(), o.keyboards.len()), (Some("Automatic"), 1));
        assert!(o.took(), "a restore wrote no keyboard that must stay first");
        // Deleting a key that is already gone is fine too.
        let mut ran = Vec::new();
        defaults(&mut |p: &str, a: &[String]| dev.run(p, a), argv(&["delete", PREFERENCES, LAST_USED]), &mut ran).expect("delete absent");
    }

    #[test]
    fn a_layout_whose_language_the_device_already_has_switches_to_that_locale() {
        // A Swiss German set on a device listing German keeps German's entry and switches to
        // de_CH, whose new entry is first.
        let mut dev = Device::default();
        dev.defaults.insert((GLOBAL.into(), APPLE_KEYBOARDS.into()), vec!["de_DE@sw=QWERTZ-German;hw=Automatic".into()]);
        let mut saved = Saved::new();
        let o = go(&mut dev, &mut saved, Wanted::Set { layout: find("SwissGerman").expect("row"), host: None }).expect("set");
        assert_eq!(o.keyboards, ["de_CH@sw=QWERTZ-German;hw=Swiss German", "de_DE@sw=QWERTZ-German;hw=Automatic"]);
        assert_eq!(o.switch_to.as_deref(), Some("de_CH"));
        assert!(o.took());
        // A switch from the bridge's old list saves that list over ours: not taken, so the
        // caller writes again and retries.
        let mut late = o.clone();
        late.keyboards = vec!["de_DE@sw=QWERTZ-German;hw=Automatic".into(), "de_CH@sw=QWERTZ-German;hw=Automatic".into()];
        assert!(!late.took());
        assert_eq!(locale_of("emoji@sw=Emoji"), "emoji");
        assert_eq!(locale_of("en_US"), "en_US");
    }

    #[test]
    fn a_restore_of_a_device_with_no_keyboards_switches_to_its_own_language() {
        let mut dev = Device { ios27: true, ..Device::default() };
        dev.defaults.insert((GLOBAL.into(), APPLE_LANGUAGES.into()), vec!["fr-FR".into(), "en".into()]);
        let mut saved = Saved::new();
        go(&mut dev, &mut saved, Wanted::Set { layout: find("German").expect("row"), host: None }).expect("set");
        let o = go(&mut dev, &mut saved, Wanted::Restore).expect("restore");
        assert_eq!(o.switch_to.as_deref(), Some("fr_FR"), "the first language, as a locale");
        // The region format wins over the languages, without its keywords.
        assert_eq!(device_language(Some(&["de_CH@calendar=gregorian".into()]), Some(&["fr-FR".into()])), "de_CH");
        assert_eq!(device_language(None, Some(&["ja".into()])), "ja");
        assert_eq!(device_language(Some(&[]), None), DEFAULT_LOCALE);
    }

    #[test]
    fn the_answer_names_the_layout_as_known_lists_it_and_the_device_name_beside_it() {
        let mut dev = Device::default();
        let mut saved = Saved::new();
        let o = go(&mut dev, &mut saved, Wanted::Set { layout: find("SwissGerman").expect("row"), host: None }).expect("set");
        assert_eq!((o.layout.as_deref(), o.hw.as_deref()), (Some("SwissGerman"), Some("Swiss German")));
        assert!(LAYOUTS.iter().any(|l| Some(l.name) == o.layout.as_deref()), "`layout` is one of `known`");
        assert_eq!(name_of("Automatic"), "Automatic");
        assert_eq!(name_of("German"), "German");
    }

    #[test]
    fn a_set_and_a_restore_carry_notes() {
        assert_eq!(note(Wanted::Set { layout: find("German").expect("row"), host: None }), Some(NOTE));
        assert_eq!(note(Wanted::Restore), Some(RESTORE_NOTE), "the bridge's default list on a device that had none");
        assert_eq!(note(Wanted::Read), None);
    }
}
