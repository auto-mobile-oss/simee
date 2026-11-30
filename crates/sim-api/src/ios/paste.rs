//! `type` on iOS for text the US key map lacks (#1121): accents, other scripts and emoji are put on
//! the device's pasteboard (`simctl pbcopy`), read back to confirm, and pasted with Cmd+V through
//! the HID keyboard. Which characters are typed and which pasted is `sim_core::paste`'s (shared
//! with Android, #1120), widened to whole words for UIKit's smart insert. The pasteboard keeps the pasted text: the old contents are put back only
//! with `restore_clipboard`.

use std::thread::sleep;
use std::time::Duration;

use sim_core::hid::{Direction, KEY_LEFT_GUI, KeyEvent, key_events};
use sim_core::paste::{Run, split_runs_by_word};

/// The wait after a Cmd+V before the next key or pasteboard change (the next paste, or putting
/// the old contents back): the app reads the pasteboard and inserts the text a moment after the
/// key report reaches it, so keys sent sooner land before the paste (seen on iOS 27.2 in Safari).
pub(super) const PASTE_SETTLE: Duration = Duration::from_millis(500);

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
}

/// The pasteboard through `simctl pbcopy` / `pbpaste`, in the device's own set.
pub(super) struct Simctl<'a> {
    pub set: Option<&'a str>,
    pub udid: &'a str,
}

impl Simctl<'_> {
    fn command(&self, verb: &str) -> std::process::Command {
        let mut cmd = sim_core::xcode_host::xcrun();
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
}

/// Types `text`: what the US key map types goes as key reports through `keys`, the rest is set on
/// `board`, read back, and pasted with Cmd+V. With `restore`, the pasteboard's text from before is
/// saved first and put back `settle` after the last paste. Returns whether it restored the
/// pasteboard. Nothing is sent when a pasteboard step fails before the first key.
pub(super) fn type_text(
    text: &str,
    restore: bool,
    settle: Duration,
    board: &dyn Pasteboard,
    keys: &mut dyn FnMut(&[KeyEvent]) -> Result<(), String>,
) -> Result<bool, String> {
    let runs = split_runs_by_word(text);
    if !runs.iter().any(|r| matches!(r, Run::Pasted(_))) {
        let events = key_events(text).map_err(|c| format!("no key for {c:?} on the US layout; nothing was typed"))?;
        keys(&events)?;
        return Ok(false);
    }
    let saved = if restore { Some(board.get()?) } else { None };
    let typed = paste_runs(&runs, settle, board, keys);
    let Some(saved) = saved else { return typed.map(|()| false) };
    // Put the old text back even when typing failed part way, once the last paste had its time.
    sleep(settle);
    let restored = board.set(&saved).map_err(|e| format!("the pasteboard wasn't restored: {e}"));
    match (typed, restored) {
        (Ok(()), Ok(())) => Ok(true),
        (Err(e), Ok(())) | (Ok(()), Err(e)) => Err(e),
        (Err(typing), Err(restore)) => Err(format!("{typing}; also, {restore}")),
    }
}

fn paste_runs(
    runs: &[Run],
    settle: Duration,
    board: &dyn Pasteboard,
    keys: &mut dyn FnMut(&[KeyEvent]) -> Result<(), String>,
) -> Result<(), String> {
    let mut pasted = false;
    for run in runs {
        if pasted {
            // The app reads the pasteboard and inserts the text a moment after Cmd+V reaches it:
            // keys sent sooner land first, and a new pasteboard would be pasted instead.
            sleep(settle);
            pasted = false;
        }
        match run {
            Run::Typed(s) => keys(&key_events(s).map_err(|c| format!("no key for {c:?} on the US layout"))?)?,
            Run::Pasted(s) => {
                board.set(s)?;
                let now = board.get()?;
                if now != *s {
                    return Err(format!("the pasteboard holds {now:?} after setting it to {s:?}; {s:?} wasn't pasted"));
                }
                keys(&PASTE_KEYS)?;
                pasted = true;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::cell::RefCell;

    use super::*;

    /// A pasteboard that logs what is done to it, in the order of the key reports.
    struct Fake<'a> {
        text: RefCell<String>,
        log: &'a RefCell<Vec<String>>,
        /// Set refuses with this.
        refuse: Option<&'static str>,
    }

    impl Pasteboard for Fake<'_> {
        fn get(&self) -> Result<String, String> {
            self.log.borrow_mut().push("get".into());
            Ok(self.text.borrow().clone())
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

    fn run(text: &str, restore: bool, refuse: Option<&'static str>) -> (Result<bool, String>, Vec<String>, String) {
        let log = RefCell::new(Vec::new());
        let board = Fake { text: RefCell::new("old".into()), log: &log, refuse };
        let mut keys = |k: &[KeyEvent]| {
            let s = if k == PASTE_KEYS { "cmd-v".to_string() } else { format!("keys {}", k.len()) };
            log.borrow_mut().push(s);
            Ok(())
        };
        let r = type_text(text, restore, Duration::ZERO, &board, &mut keys);
        let left = board.text.borrow().clone();
        (r, log.into_inner(), left)
    }

    #[test]
    fn ascii_is_typed_without_touching_the_pasteboard() {
        let (r, log, left) = run("Hi!\n", true, None);
        assert_eq!(r, Ok(false));
        assert_eq!(log, ["keys 12"], "shift around H and !");
        assert_eq!(left, "old");
    }

    #[test]
    fn other_text_is_pasted_and_stays_on_the_pasteboard() {
        let (r, log, left) = run("café \u{1f600}", false, None);
        assert_eq!(r, Ok(false));
        assert_eq!(log, ["set café \u{1f600}", "get", "cmd-v"], "the whole word is pasted");
        assert_eq!(left, "café \u{1f600}", "the default leaves the pasted text");
    }

    #[test]
    fn control_keys_stay_keys_between_pastes() {
        // Backspace between two pastes is a key, so it deletes instead of pasting U+0008.
        let (r, log, _) = run("\u{65e5}\u{8}\u{672c}", false, None);
        assert_eq!(r, Ok(false));
        assert_eq!(log, ["set \u{65e5}", "get", "cmd-v", "keys 2", "set \u{672c}", "get", "cmd-v"]);
    }

    #[test]
    fn restore_puts_the_old_text_back_after_the_last_paste() {
        let (r, log, left) = run("\u{e9}", true, None);
        assert_eq!(r, Ok(true));
        assert_eq!(log, ["get", "set \u{e9}", "get", "cmd-v", "set old"]);
        assert_eq!(left, "old");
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
        }
        let mut sent = 0;
        let r = type_text("\u{e9}", false, Duration::ZERO, &Stuck, &mut |_| {
            sent += 1;
            Ok(())
        });
        assert!(r.unwrap_err().contains("wasn't pasted"));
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
