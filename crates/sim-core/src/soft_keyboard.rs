//! `keyboard` and `ime_action` (#2436): the software keyboard's state as Android's `dumpsys
//! input_method` gives it (the stock path; the native path reads an observe frame's `keyboard`,
//! `sim_a11y::keyboard`), the served field's editor action as a return-key kind in the frame's
//! vocabulary, and whether a keyboard can perform the `ime_action` asked for. Pure: callers run
//! the commands and read the frames.

use std::time::Duration;

use serde_json::{Value, json};

/// The stock read: whether the input method is shown (`mInputShown`, the service's own view) and
/// the served field's `EditorInfo` (`curEditorInfo` from API 34, `mCurrentTextBoxAttribute`
/// before), each with the line after it, where the editor's `inputType` and `imeOptions` are.
/// The whole dump runs to hundreds of KB (the IME's own state), so the guest filters it; `true`
/// keeps a dump grep finds nothing in from failing the shell, and [`parse_input_method`] says so.
pub const DUMP_COMMAND: &str = "dumpsys input_method | grep -E -A1 'mInputShown=|curEditorInfo:|mCurrentTextBoxAttribute:'; true";

/// The stock hide: Back, which the input method takes first while it is shown (as AutoMobile's
/// `Keyboard.close` sends it), so it hides the keyboard and leaves the screen.
pub const HIDE_COMMAND: &str = "input keyevent KEYCODE_BACK";

/// The stock `ime_action`: Enter, which a single-line `TextView` turns into its editor action.
/// An `OnEditorActionListener` sees it as `IME_NULL` with the key event rather than the action's
/// id, which the native path (a press of the keyboard's own key) passes.
pub const ENTER_COMMAND: &str = "input keyevent KEYCODE_ENTER";

/// How long `keyboard {hide: true}` waits for the keyboard to go once its key is sent: the IME's
/// hide animation runs 200 to 400 ms (AutoMobile's `Keyboard` waits 2 s too).
pub const HIDE_WITHIN: Duration = Duration::from_secs(2);

/// How often the hide's wait reads the state again.
pub const POLL: Duration = Duration::from_millis(100);

/// iOS's Return key (HID usage, keyboard page).
pub const HID_RETURN: u16 = 40;

/// `IME_FLAG_NO_ENTER_ACTION`: the field shows Enter (a new line) whatever its action.
const NO_ENTER_ACTION: u64 = 0x4000_0000;
/// `IME_MASK_ACTION`.
const ACTION_MASK: u64 = 0xff;

/// What `dumpsys input_method` says of the keyboard and the served field.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Editor {
    pub shown: bool,
    /// The served field's `inputType`; 0 with no field (or a view that isn't a text editor).
    pub input_type: u64,
    pub ime_options: u64,
}

impl Editor {
    /// The return key's kind, as an observe frame's `keyboard.return_key` names it; `None` with no
    /// keyboard shown or no text field served.
    pub fn return_key(&self) -> Option<&'static str> {
        (self.shown && self.input_type != 0).then(|| editor_return_key(self.ime_options))
    }

    /// The input type, `None` with no keyboard shown or no text field served (`type`'s source).
    pub fn shown_input_type(&self) -> Option<u64> {
        (self.shown && self.input_type != 0).then_some(self.input_type)
    }
}

/// [`DUMP_COMMAND`]'s answer read: an answer with no `mInputShown` is an error (dumpsys failed or
/// the service is gone), naming what it printed.
pub fn parse_input_method(dump: &str) -> Result<Editor, String> {
    let shown = dump.lines().find_map(|l| l.split_whitespace().find_map(|w| w.strip_prefix("mInputShown="))).ok_or_else(|| {
        let first = dump.lines().map(str::trim).find(|l| !l.is_empty() && *l != "--").unwrap_or("nothing");
        format!("`dumpsys input_method` gave no mInputShown (it printed: {first})")
    })? == "true";
    let mut lines = dump.lines();
    let mut editor = None;
    while let Some(line) = lines.next() {
        let Some((_, rest)) = line.split_once("curEditorInfo:").or_else(|| line.split_once("mCurrentTextBoxAttribute:")) else {
            continue;
        };
        // `mCurrentTextBoxAttribute: null` has no field; otherwise the attributes are on the next line.
        editor = Some(if rest.trim().is_empty() { lines.next().unwrap_or_default() } else { rest });
        break;
    }
    let hex = |name: &str| {
        editor
            .and_then(|e| e.split_whitespace().find_map(|w| w.strip_prefix(name)))
            .and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok())
            .unwrap_or(0)
    };
    Ok(Editor { shown, input_type: hex("inputType="), ime_options: hex("imeOptions=") })
}

/// The native read's request to simee's guest agent (#4260): the lines [`DUMP_COMMAND`] keeps of
/// the input_method service's dump, read and filtered on the device.
pub fn agent_request() -> Value {
    json!({"op": "ime", "action": "editor"})
}

/// The agent's answer to [`agent_request`], read as the stock dump is.
pub fn agent_editor(reply: &Value) -> Result<Editor, String> {
    parse_input_method(reply.get("output").and_then(Value::as_str).ok_or("the guest agent's `editor` answer has no output")?)
}

/// The return key a field's `imeOptions` give it: its action (`IME_ACTION_GO` is `go`, through
/// `IME_ACTION_PREVIOUS`), or `return` for none, an unspecified one or `IME_FLAG_NO_ENTER_ACTION`
/// (a multi-line field), where the keyboard shows Enter.
pub fn editor_return_key(ime_options: u64) -> &'static str {
    if ime_options & NO_ENTER_ACTION != 0 {
        return "return";
    }
    match ime_options & ACTION_MASK {
        2 => "go",
        3 => "search",
        4 => "send",
        5 => "next",
        6 => "done",
        7 => "previous",
        _ => "return",
    }
}

/// An `ime_action`: the focused field's own action, asked for by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImeAction {
    Go,
    Search,
    Send,
    Done,
    Next,
}

impl ImeAction {
    pub const CHOICES: &'static str = "go|search|send|done|next";
    const ALL: [ImeAction; 5] = [ImeAction::Go, ImeAction::Search, ImeAction::Send, ImeAction::Done, ImeAction::Next];

    pub fn parse(s: Option<&str>) -> Result<ImeAction, String> {
        let s = s.ok_or_else(|| format!("`action` is required: one of {}", Self::CHOICES))?;
        Self::ALL
            .into_iter()
            .find(|a| a.as_str().eq_ignore_ascii_case(s.trim()))
            .ok_or_else(|| format!("`action` must be one of {}, not `{s}`", Self::CHOICES))
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ImeAction::Go => "go",
            ImeAction::Search => "search",
            ImeAction::Send => "send",
            ImeAction::Done => "done",
            ImeAction::Next => "next",
        }
    }
}

/// Whether `action` may be performed: a keyboard must be shown (a field is being edited), and the
/// field's return key, when the keyboard says what it is, must be `action`: pressing it performs
/// the field's own action, so asking for another one is refused before anything is sent.
pub fn check(action: ImeAction, shown: bool, return_key: Option<&str>) -> Result<(), String> {
    if !shown {
        return Err("no software keyboard is shown, so no text field is being edited: focus one (tap it) first".into());
    }
    match return_key {
        Some(key) if key != action.as_str() => Err(format!(
            "the focused field's return key is `{key}`, not `{}`: ime_action performs the field's own action, so it can't be `{}` here",
            action.as_str(),
            action.as_str()
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// API 36's filtered dump with Messaging's recipient field served and the keyboard up.
    const API36_SHOWN: &str = "      curEditorInfo:\n        inputType=0xa001 imeOptions=0x2000006 privateImeOptions=null\n--\n      mInputShown=true\n      mLastImeTargetWindow=android.os.BinderProxy@5121cc0\n";
    /// The launcher in front: no field, the keyboard down.
    const API36_IDLE: &str = "      curEditorInfo:\n        inputType=0x0 imeOptions=0x0 privateImeOptions=null\n--\n      mInputShown=false\n      mLastImeTargetWindow=x\n";
    /// API 33's (`mCurrentTextBoxAttribute`, and `mInputShown` among other flags on one line).
    const API33: &str = "  mShowRequested=true mShowExplicitlyRequested=false mShowForced=false mInputShown=true\n  mInFullscreenMode=false\n--\n  mCurrentTextBoxAttribute:\n    inputType=0x10001 imeOptions=0xc000005 privateImeOptions=null\n";

    #[test]
    fn the_dump_gives_shown_and_the_served_fields_editor() {
        let e = parse_input_method(API36_SHOWN).expect("parsed");
        assert_eq!(e, Editor { shown: true, input_type: 0xa001, ime_options: 0x0200_0006 });
        assert_eq!((e.return_key(), e.shown_input_type()), (Some("done"), Some(0xa001)));
        let idle = parse_input_method(API36_IDLE).expect("idle");
        assert_eq!((idle.shown, idle.return_key(), idle.shown_input_type()), (false, None, None));
        let old = parse_input_method(API33).expect("API 33");
        assert_eq!((old.shown, old.input_type, old.return_key()), (true, 0x10001, Some("next")));
    }

    /// #4260: the agent's answer is the dump's own lines, so both paths name the same return key,
    /// for each action and for a field with its own action label (which leaves `imeOptions` alone).
    #[test]
    fn the_agents_answer_reads_as_the_stock_dump_does() {
        assert_eq!(agent_request(), json!({"op": "ime", "action": "editor"}));
        for (options, kind) in [(2, "go"), (3, "search"), (4, "send"), (5, "next"), (6, "done"), (0, "return")] {
            let dump = API36_SHOWN.replace("0x2000006", &format!("{options:#x}"));
            let e = agent_editor(&json!({"ok": true, "output": dump})).expect("read");
            assert_eq!(e, parse_input_method(&dump).expect("stock"));
            assert_eq!(e.return_key(), Some(kind));
        }
        assert!(agent_editor(&json!({"ok": true})).expect_err("no output").contains("no output"));
        assert!(agent_editor(&json!({"ok": true, "output": ""})).expect_err("nothing kept").contains("mInputShown"));
    }

    #[test]
    fn a_keyboard_with_no_field_has_no_return_key_and_a_dump_without_the_flag_is_an_error() {
        let no_field = parse_input_method("  mInputShown=true\n  mCurrentTextBoxAttribute: null\n").expect("parsed");
        assert_eq!((no_field.shown, no_field.return_key(), no_field.shown_input_type()), (true, None, None));
        let e = parse_input_method("--\nCan't find service: input_method\n").expect_err("no flag");
        assert!(e.contains("mInputShown") && e.contains("Can't find service"), "{e}");
        assert!(parse_input_method("").expect_err("empty").contains("nothing"));
    }

    #[test]
    fn ime_options_map_to_the_frames_return_key_kinds() {
        let cases = [(0, "return"), (1, "return"), (2, "go"), (3, "search"), (4, "send"), (5, "next"), (6, "done"), (7, "previous")];
        for (options, kind) in cases {
            assert_eq!(editor_return_key(options), kind, "{options}");
        }
        // Flags around the action don't change it; no-enter-action makes it Enter.
        assert_eq!(editor_return_key(0x1200_0003), "search");
        assert_eq!(editor_return_key(0x4000_0006), "return", "multi-line: Enter");
    }

    #[test]
    fn actions_parse_by_name_and_refuse_anything_else() {
        assert_eq!(ImeAction::parse(Some("Search")), Ok(ImeAction::Search));
        for a in ImeAction::ALL {
            assert_eq!(ImeAction::parse(Some(a.as_str())), Ok(a));
        }
        assert!(ImeAction::parse(Some("previous")).expect_err("not one").contains(ImeAction::CHOICES));
        assert!(ImeAction::parse(None).expect_err("required").contains("required"));
    }

    #[test]
    fn an_action_needs_a_shown_keyboard_whose_return_key_is_that_action() {
        assert_eq!(check(ImeAction::Done, true, Some("done")), Ok(()));
        assert_eq!(check(ImeAction::Search, true, None), Ok(()), "a keyboard that doesn't say is let through");
        assert!(check(ImeAction::Done, false, Some("done")).expect_err("hidden").contains("no software keyboard"));
        let wrong = check(ImeAction::Done, true, Some("search")).expect_err("wrong action");
        assert!(wrong.contains("`search`, not `done`"), "{wrong}");
        assert!(check(ImeAction::Done, true, Some("return")).is_err(), "a multi-line field's Enter is a new line, not done");
    }
}
