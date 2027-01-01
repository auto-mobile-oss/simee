//! `type` on iOS for text the US key map lacks (#1121): accents, other scripts and emoji are put on
//! the device's pasteboard (in process, else `simctl pbcopy`), read back to confirm, and pasted with Cmd+V through
//! the HID keyboard. Which characters are typed and which pasted is `sim_core::paste`'s (shared
//! with Android, #1120), widened to whole words for UIKit's smart insert. Every Cmd+V, the last
//! included, is followed by a settle wait, so a later key or pasteboard change can't overtake it.
//! The pasteboard keeps the pasted text: the old text is put back only with `restore_clipboard`.
//! Nothing on the host says whether a paste landed (no focused field, a field that refuses paste):
//! `type` reports success once the keys are sent, as on Android.

use std::time::Duration;

use sim_core::clipboard::check_readback;
use sim_core::hid::{Direction, KEY_LEFT_GUI, KeyEvent, key_events};
use sim_core::paste::{Run, split_runs_by_word, split_runs_pasted};
pub(super) use sim_core::pasteboard::{Held, Restore};

/// The wait after a Cmd+V before the next key or pasteboard change (the next paste, or putting
/// the old contents back): the app reads the pasteboard and inserts the text a moment after the
/// key report reaches it, so keys sent sooner land before the paste (seen on iOS 27.2 in Safari).
pub(super) const PASTE_SETTLE: Duration = Duration::from_millis(500);

/// The wait between selecting the field's text and the keys that take its place (iOS 27.2, #4851):
/// sent at once, a Cmd+V was dropped in 10 of 24 tries in Settings' search field (none of 16 after
/// 100 or 200 ms), and in a page's text area in Safari a Backspace or paste landed before the
/// selection did, so the old text stayed.
pub(super) const SELECT_SETTLE: Duration = Duration::from_millis(250);

/// How often a text is set on the pasteboard before a pasteboard that doesn't hold it is an error:
/// one just written read back empty about once in 30 on iOS 27.2.
const SET_TRIES: usize = 3;
const SET_RETRY: Duration = Duration::from_millis(100);

/// HID usage of the V key.
const KEY_V: u32 = 0x19;

/// Cmd+V: left Command held around V.
const PASTE_KEYS: [KeyEvent; 4] = [
    KeyEvent { usage: KEY_LEFT_GUI, direction: Direction::Down },
    KeyEvent { usage: KEY_V, direction: Direction::Down },
    KeyEvent { usage: KEY_V, direction: Direction::Up },
    KeyEvent { usage: KEY_LEFT_GUI, direction: Direction::Up },
];

/// A device's general pasteboard, as plain text.
pub(super) trait Pasteboard {
    fn get(&self) -> Result<String, String>;
    fn set(&self, text: &str) -> Result<(), String>;
    /// The types the pasteboard holds that restoring its text would lose (`sim_core::pasteboard`).
    fn lost(&self) -> Result<Vec<String>, String>;
    /// All `clipboard_get` answers. Types that can't be listed don't cost the text: they are left out.
    fn held(&self) -> Result<Held, String> {
        Ok(Held { text: self.get()?, url: None, types: self.lost().unwrap_or_default() })
    }
}

/// The pasteboard in process, through CoreSimulator (#2535).
pub(super) struct Native<'a>(pub sim_coresim::Pasteboard<'a>);

impl Pasteboard for Native<'_> {
    fn get(&self) -> Result<String, String> {
        self.0.read().map(|c| c.text).map_err(|e| e.to_string())
    }

    fn set(&self, text: &str) -> Result<(), String> {
        self.0.write_text(text).map_err(|e| e.to_string())
    }

    fn lost(&self) -> Result<Vec<String>, String> {
        Ok(besides_text(self.0.read().map_err(|e| e.to_string())?.items))
    }

    fn held(&self) -> Result<Held, String> {
        let held = self.0.read().map_err(|e| e.to_string())?;
        Ok(Held { text: held.text, url: held.url, types: besides_text(held.items) })
    }
}

/// The types of `items` (each item's) that aren't plain text.
fn besides_text(items: Vec<Vec<String>>) -> Vec<String> {
    let items: Vec<_> =
        items.into_iter().enumerate().map(|(i, types)| sim_core::pasteboard::Item { number: (i + 1).to_string(), types }).collect();
    sim_core::pasteboard::lost_types(&items)
}

/// The pasteboard through `simctl pbcopy` / `pbpaste`, in the device's own set.
pub(super) struct Simctl<'a> {
    pub set: Option<&'a str>,
    pub udid: &'a str,
}

impl Simctl<'_> {
    fn command(&self, verb: &str) -> std::process::Command {
        let mut cmd = sim_apple_tooling::xcode_host::xcrun();
        cmd.arg("simctl");
        if let Some(set) = self.set {
            cmd.arg("--set").arg(set);
        }
        cmd.args([verb, self.udid]);
        // pbcopy decodes stdin in the locale's encoding: with none set (a server started by
        // launchd), "é" lands as MacRoman "Ã©" (seen on iOS 27.2, Xcode 27.2).
        cmd.env("LC_ALL", "en_US.UTF-8");
        cmd
    }
}

impl Pasteboard for Simctl<'_> {
    fn get(&self) -> Result<String, String> {
        let out = self.command("pbpaste").output().map_err(|e| format!("xcrun simctl pbpaste: {e}"))?;
        if !out.status.success() {
            return Err(format!("simctl pbpaste: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        String::from_utf8(out.stdout).map_err(|_| "simctl pbpaste: the pasteboard isn't UTF-8 text".into())
    }

    fn set(&self, text: &str) -> Result<(), String> {
        use std::io::Write as _;
        use std::process::Stdio;
        let mut child = self
            .command("pbcopy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("xcrun simctl pbcopy: {e}"))?;
        let wrote = child.stdin.take().ok_or("simctl pbcopy: no stdin")?.write_all(text.as_bytes());
        let out = child.wait_with_output().map_err(|e| format!("simctl pbcopy: {e}"))?;
        wrote.map_err(|e| format!("simctl pbcopy: {e}"))?;
        if out.status.success() { Ok(()) } else { Err(format!("simctl pbcopy: {}", String::from_utf8_lossy(&out.stderr).trim())) }
    }

    fn lost(&self) -> Result<Vec<String>, String> {
        let out = self.command("pbinfo").output().map_err(|e| format!("xcrun simctl pbinfo: {e}"))?;
        if !out.status.success() {
            return Err(format!("simctl pbinfo: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        sim_core::pasteboard::lost_types_in(&String::from_utf8_lossy(&out.stdout))
    }
}

/// How `text` is entered on a device with `keyboards` (#4851): as keys and pastes by word where the
/// US key map's keys type what they do on a US keyboard, else pasted whole but its control keys.
pub(super) fn runs(keyboards: &[String], text: &str) -> Vec<Run> {
    if sim_guest::keyboard_layout::types_as_given(keyboards, text) { split_runs_by_word(text) } else { split_runs_pasted(text) }
}

/// Types `runs`: what the US key map types goes as key reports through `keys`, the rest is set on
/// `board`, read back, and pasted with Cmd+V, and `settle` waits after each Cmd+V. With `restore`,
/// the pasteboard's text from before is saved first and put back after the last paste's settle.
/// Returns `None` when it didn't try to restore, else what it did: only text is restored, so the
/// other types the pasteboard held (an image, alone or beside text in one item) are lost and named.
/// With `restore`, old text that can't be read (`pbpaste` fails, or it isn't UTF-8) stops the call
/// before the first key, with the error: pasting would lose the user's clipboard. Only `pbinfo`
/// failing (which types would be lost) doesn't stop the typing: the answer carries the reason.
pub(super) fn type_text(
    runs: &[Run],
    restore: bool,
    settle: &mut dyn FnMut(),
    board: &dyn Pasteboard,
    keys: &mut dyn FnMut(&[KeyEvent]) -> Result<(), String>,
) -> Result<Option<Restore>, String> {
    if !runs.iter().any(|r| matches!(r, Run::Pasted(_))) {
        paste_runs(runs, settle, board, keys).map_err(|e| format!("{e}; nothing was typed"))?;
        return Ok(None);
    }
    // The old text must be readable before the first key: with no copy to put back, the paste would
    // destroy the user's clipboard. `pbinfo` failing only costs the list of lost types.
    let saved = match restore {
        true => {
            Some((board.get().map_err(|e| format!("the old pasteboard text couldn't be read, so nothing was typed: {e}"))?, board.lost()))
        }
        false => None,
    };
    let typed = paste_runs(runs, settle, board, keys);
    let Some((saved, lost)) = saved else { return typed.map(|()| None) };
    let mut outcome = Restore::default();
    match lost {
        Ok(lost) => outcome.lost = lost,
        Err(e) => outcome.reason = Some(e),
    }
    // Put the old text back even when typing failed part way (the last paste has had its settle).
    let failed = board.set(&saved).err().map(|e| format!("the pasteboard wasn't restored: {e}"));
    match (typed, failed) {
        (Ok(()), None) => Ok(Some(outcome)),
        (Err(e), None) | (Ok(()), Some(e)) => Err(e),
        (Err(typing), Some(restore)) => Err(format!("{typing}; also, {restore}")),
    }
}

/// Sets `text` on `board` and reads it back.
fn put(board: &dyn Pasteboard, text: &str) -> Result<(), String> {
    let mut held = Ok(());
    for attempt in 0..SET_TRIES {
        if attempt > 0 {
            std::thread::sleep(SET_RETRY);
        }
        board.set(text)?;
        held = check_readback(text, &board.get()?);
        if held.is_ok() {
            break;
        }
    }
    held.map_err(|e| format!("{e}; the text wasn't pasted"))
}

fn paste_runs(
    runs: &[Run],
    settle: &mut dyn FnMut(),
    board: &dyn Pasteboard,
    keys: &mut dyn FnMut(&[KeyEvent]) -> Result<(), String>,
) -> Result<(), String> {
    // The app reads the pasteboard and inserts the text a moment after Cmd+V reaches it: keys sent
    // sooner land first, and a new pasteboard would be pasted instead. So every Cmd+V, the last
    // too (a `key` or `type` call can follow this one), is followed by `settle`, even when a later
    // step fails.
    let mut pending = false;
    // Characters in the runs before this one, so an error names a position in the whole text.
    let mut before = 0;
    let mut run_one = |run: &Run| -> Result<(), String> {
        if std::mem::take(&mut pending) {
            settle();
        }
        match run {
            Run::Typed(s) => {
                let events = key_events(s).map_err(|i| sim_core::hid::no_key_message(before + i))?;
                before += s.chars().count();
                keys(&events)
            }
            Run::Pasted(s) => {
                before += s.chars().count();
                put(board, s)?;
                // Count the paste as sent before the keys go: a failed report may still have landed.
                pending = true;
                keys(&PASTE_KEYS)
            }
        }
    };
    let result = runs.iter().try_for_each(&mut run_one);
    drop(run_one);
    if pending {
        settle();
    }
    result
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::cell::RefCell;

    use super::*;

    const US: &[String] = &[];

    /// A pasteboard that logs what is done to it, in the order of the key reports.
    struct Fake<'a> {
        text: RefCell<String>,
        log: &'a RefCell<Vec<String>>,
        /// Set refuses with this.
        refuse: Option<&'static str>,
        /// What `pbinfo` says would be lost, or why it fails.
        lost: Result<Vec<String>, String>,
        /// Reading the text fails with this.
        unreadable: Option<&'static str>,
    }

    impl Pasteboard for Fake<'_> {
        fn get(&self) -> Result<String, String> {
            self.log.borrow_mut().push("get".into());
            match self.unreadable {
                Some(why) if self.log.borrow().len() == 1 => Err(why.into()),
                _ => Ok(self.text.borrow().clone()),
            }
        }
        fn lost(&self) -> Result<Vec<String>, String> {
            self.lost.clone()
        }
        fn set(&self, text: &str) -> Result<(), String> {
            if let Some(why) = self.refuse {
                return Err(why.into());
            }
            self.log.borrow_mut().push(format!("set {text}"));
            *self.text.borrow_mut() = text.into();
            Ok(())
        }
    }

    type Typed = Result<Option<Restore>, String>;

    fn run(text: &str, restore: bool, refuse: Option<&'static str>) -> (Typed, Vec<String>, String) {
        let log = RefCell::new(Vec::new());
        let board = Fake { text: RefCell::new("old".into()), log: &log, refuse, lost: Ok(vec![]), unreadable: None };
        let mut keys = |k: &[KeyEvent]| {
            let s = if k == PASTE_KEYS { "cmd-v".to_string() } else { format!("keys {}", k.len()) };
            log.borrow_mut().push(s);
            Ok(())
        };
        let r = type_text(&runs(US, text), restore, &mut || log.borrow_mut().push("settle".into()), &board, &mut keys);
        let left = board.text.borrow().clone();
        (r, log.into_inner(), left)
    }

    #[test]
    fn ascii_is_typed_without_touching_the_pasteboard() {
        let (r, log, left) = run("Hi!\n", true, None);
        assert_eq!(r, Ok(None));
        assert_eq!(log, ["keys 12"], "shift around H and !");
        assert_eq!(left, "old");
    }

    #[test]
    fn text_another_keyboard_would_change_is_pasted_whole_but_its_control_keys() {
        let german = ["en_US@sw=QWERTY;hw=Automatic", "emoji@sw=Emoji", "de_DE@sw=QWERTZ-German;hw=Automatic"].map(String::from);
        let typed = |s: &str| Run::Typed(s.into());
        let pasted = |s: &str| Run::Pasted(s.into());
        assert_eq!(runs(&german, "hello 42\n"), [typed("hello 42\n")], "the same keys on both");
        assert_eq!(runs(&german, "az q yz 1;m\n"), [pasted("az q yz 1;m"), typed("\n")], "one paste, not one a word");
        assert_eq!(runs(US, "az q yz 1;m\n"), [typed("az q yz 1;m\n")]);
    }

    #[test]
    fn other_text_is_pasted_and_stays_on_the_pasteboard() {
        let (r, log, left) = run("café \u{1f600}", false, None);
        assert_eq!(r, Ok(None));
        assert_eq!(log, ["set café \u{1f600}", "get", "cmd-v", "settle"], "the whole word is pasted, then settles");
        assert_eq!(left, "café \u{1f600}", "the default leaves the pasted text");
    }

    /// A pasteboard that drops the first `drops` texts set on it.
    struct Forgetful {
        text: RefCell<String>,
        drops: std::cell::Cell<usize>,
    }

    impl Pasteboard for Forgetful {
        fn get(&self) -> Result<String, String> {
            Ok(self.text.borrow().clone())
        }
        fn lost(&self) -> Result<Vec<String>, String> {
            Ok(vec![])
        }
        fn set(&self, text: &str) -> Result<(), String> {
            let left = self.drops.get();
            *self.text.borrow_mut() = if left > 0 { String::new() } else { text.into() };
            self.drops.set(left.saturating_sub(1));
            Ok(())
        }
    }

    #[test]
    fn a_text_the_pasteboard_dropped_is_set_again_before_it_is_pasted() {
        for (drops, pasted) in [(1, true), (SET_TRIES, false)] {
            let board = Forgetful { text: RefCell::default(), drops: drops.into() };
            let mut sent = 0;
            let r = type_text(&runs(US, "é"), false, &mut || (), &board, &mut |_| {
                sent += 1;
                Ok(())
            });
            assert_eq!((r.is_ok(), sent), (pasted, usize::from(pasted)), "{drops} dropped: {r:?}");
        }
    }

    #[test]
    fn control_keys_stay_keys_between_pastes() {
        // Backspace between two pastes is a key, so it deletes instead of pasting U+0008.
        let (r, log, _) = run("\u{65e5}\u{8}\u{672c}", false, None);
        assert_eq!(r, Ok(None));
        assert_eq!(log, ["set \u{65e5}", "get", "cmd-v", "settle", "keys 2", "set \u{672c}", "get", "cmd-v", "settle"]);
    }

    #[test]
    fn restore_puts_the_old_text_back_after_the_last_paste() {
        let (r, log, left) = run("\u{e9}", true, None);
        assert_eq!(r, Ok(Some(Restore::default())));
        assert_eq!(log, ["get", "set \u{e9}", "get", "cmd-v", "settle", "set old"], "one settle before the restore");
        assert_eq!(left, "old");
    }

    #[test]
    fn the_last_paste_settles_before_type_returns() {
        // A `key` (Return) sent right after `type` must not overtake the paste.
        let (r, log, _) = run("ok ni\u{f1}o", false, None);
        assert_eq!(r, Ok(None));
        assert_eq!(log, ["keys 6", "set ni\u{f1}o", "get", "cmd-v", "settle"]);
        // A typed run after the paste waits for it, and nothing is left to wait for at the end.
        let (_, log, _) = run("\u{e9} ok", false, None);
        assert_eq!(log, ["set \u{e9}", "get", "cmd-v", "settle", "keys 6"]);
    }

    #[test]
    fn a_typed_run_with_no_key_names_its_position_not_its_character() {
        // A made-up password: the error must carry neither the character with no key nor any
        // other text of the run, and counts from the start of the whole text.
        let log = RefCell::new(Vec::new());
        let board = Fake { text: RefCell::new("old".into()), log: &log, refuse: None, lost: Ok(vec![]), unreadable: None };
        let runs = [Run::Typed("hunter2".into()), Run::Pasted("\u{e9}".into()), Run::Typed("pw\u{fc}secret".into())];
        let err = paste_runs(&runs, &mut || {}, &board, &mut |_| Ok(())).expect_err("no key");
        assert_eq!(err, "character 11 has no key on the US layout");
        for leak in ["\u{fc}", "fc", "secret", "pw", "hunter"] {
            assert!(!err.contains(leak), "the error repeats typed text");
        }
    }

    #[test]
    fn a_paste_that_fails_after_cmd_v_still_settles() {
        let log = RefCell::new(Vec::new());
        let board = Fake { text: RefCell::new("old".into()), log: &log, refuse: None, lost: Ok(vec![]), unreadable: None };
        let mut keys = |k: &[KeyEvent]| if k == PASTE_KEYS { Err("hid gone".to_string()) } else { Ok(()) };
        let r = type_text(&runs(US, "\u{e9}"), true, &mut || log.borrow_mut().push("settle".into()), &board, &mut keys);
        assert_eq!(r, Err("hid gone".into()));
        assert_eq!(log.into_inner(), ["get", "set \u{e9}", "get", "settle", "set old"]);
    }

    /// Types "é" with restore against a fake pasteboard; returns the answer, the log, and the text left.
    fn restore_run(lost: Result<Vec<String>, String>, unreadable: Option<&'static str>) -> (Typed, Vec<String>, String) {
        let log = RefCell::new(Vec::new());
        let board = Fake { text: RefCell::new("old".into()), log: &log, refuse: None, lost, unreadable };
        let mut keys = |k: &[KeyEvent]| {
            if k == PASTE_KEYS {
                log.borrow_mut().push("cmd-v".to_string());
            }
            Ok(())
        };
        let r = type_text(&runs(US, "\u{e9}"), true, &mut || {}, &board, &mut keys);
        let left = board.text.borrow().clone();
        (r, log.into_inner(), left)
    }

    #[test]
    fn restore_says_which_types_it_lost() {
        // An image item, or a mixed item's image: both come back as the types that are gone.
        let (r, _, left) = restore_run(Ok(vec!["public.png".into()]), None);
        assert_eq!(r, Ok(Some(Restore { lost: vec!["public.png".into()], reason: None })));
        assert_eq!(left, "old", "the text still comes back");
    }

    #[test]
    fn a_failed_pbinfo_still_types_and_restores_the_text_with_the_reason() {
        let (r, log, left) = restore_run(Err("simctl pbinfo: boom".into()), None);
        let restore = r.unwrap().unwrap();
        assert!(restore.lost.is_empty());
        assert_eq!(restore.reason.as_deref(), Some("simctl pbinfo: boom"));
        assert!(log.iter().any(|l| l == "cmd-v"), "the text was pasted: {log:?}");
        assert_eq!(left, "old");
    }

    #[test]
    fn an_unreadable_pasteboard_aborts_before_the_first_key() {
        let (r, log, left) = restore_run(Ok(vec![]), Some("simctl pbpaste: boom"));
        assert!(r.unwrap_err().contains("simctl pbpaste: boom"));
        assert!(!log.iter().any(|l| l == "cmd-v" || l.starts_with("set")), "nothing sent: {log:?}");
        assert_eq!(left, "old");
    }

    #[test]
    fn a_failed_restore_set_is_an_error() {
        struct Stubborn(RefCell<u32>);
        impl Pasteboard for Stubborn {
            fn get(&self) -> Result<String, String> {
                Ok("\u{e9}".into())
            }
            fn set(&self, _: &str) -> Result<(), String> {
                *self.0.borrow_mut() += 1;
                if *self.0.borrow() > 1 { Err("gone".into()) } else { Ok(()) }
            }
            fn lost(&self) -> Result<Vec<String>, String> {
                Ok(vec![])
            }
        }
        let r = type_text(&runs(US, "\u{e9}"), true, &mut || {}, &Stubborn(RefCell::new(0)), &mut |_| Ok(()));
        assert_eq!(r, Err("the pasteboard wasn't restored: gone".into()));
    }

    #[test]
    fn a_refused_pasteboard_sends_no_paste() {
        let (r, log, _) = run("\u{e9}", false, Some("no device"));
        assert_eq!(r, Err("no device".into()));
        assert!(log.is_empty(), "{log:?}");
    }

    #[test]
    fn a_pasteboard_that_does_not_take_the_text_sends_no_paste() {
        struct Stuck;
        impl Pasteboard for Stuck {
            fn get(&self) -> Result<String, String> {
                Ok("other".into())
            }
            fn set(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn lost(&self) -> Result<Vec<String>, String> {
                Ok(Vec::new())
            }
        }
        let mut sent = 0;
        let r = type_text(&runs(US, "p\u{e4}ss"), false, &mut || {}, &Stuck, &mut |_| {
            sent += 1;
            Ok(())
        });
        let err = r.unwrap_err();
        assert!(err.contains("wasn't pasted") && err.contains("4 characters (5 bytes)") && err.contains("character 0"), "{err}");
        // Neither side's text: a typed password would otherwise reach the audit log (#1755).
        assert!(!err.contains("p\u{e4}ss") && !err.contains("other"), "{err}");
        assert_eq!(sent, 0);
    }

    #[test]
    fn simctl_runs_in_the_devices_set_with_a_utf8_locale() {
        let cmd = Simctl { set: Some("/sets/a"), udid: "U" }.command("pbcopy");
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args, ["simctl", "--set", "/sets/a", "pbcopy", "U"]);
        assert!(cmd.get_envs().any(|(k, v)| k == "LC_ALL" && v.is_some_and(|v| v == "en_US.UTF-8")));
    }

    #[test]
    fn cmd_v_holds_command_around_v() {
        assert_eq!(PASTE_KEYS[0], KeyEvent { usage: 0xe3, direction: Direction::Down });
        assert_eq!(PASTE_KEYS[3], KeyEvent { usage: 0xe3, direction: Direction::Up });
        assert_eq!(sim_core::hid::keystroke('v').unwrap().usage, KEY_V);
    }
}
