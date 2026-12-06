//! `clipboard_get` and `clipboard_set` (#162): a device's clipboard as plain text, on both
//! platforms, the way `type` already reaches it for the text it pastes ([`crate::paste`]).
//!
//! Android goes through emu's clipboard pipe on its console, so it needs no adb and works on every
//! API level whose guest runs the clipboard agent: `clipboard set-hex` queues the exact UTF-8
//! (hex, since the console's `clipboard set` joins words with single spaces), `clipboard status`
//! says whether the guest has taken it, and `clipboard get-hex` reads the latest text the guest
//! sent. The stock emulator has none of these, so a device it runs is refused with the fix. iOS
//! goes through `simctl pbcopy` / `pbpaste`, reading the text back after a set as `type` does.

/// The most bytes of UTF-8 `clipboard_set` takes: emu's clipboard pipe's cap
/// (`emu_vmm::pipe::clipboard::MAX`, which a test in `apps/emu` pins to this), the same on iOS so a
/// call means the same on both platforms.
pub const MAX_BYTES: usize = 16 << 20;

/// Refuses text over [`MAX_BYTES`], naming the cap. Empty text is allowed: it clears the clipboard.
pub fn check_text(text: &str) -> Result<(), String> {
    if text.len() > MAX_BYTES {
        return Err(format!("`text` is {} bytes of UTF-8, over the clipboard's {MAX_BYTES}", text.len()));
    }
    Ok(())
}

/// The most bytes of UTF-8 an Android app can read off the guest clipboard: the app's paste
/// fetches the whole clip in one binder reply (`IClipboard.getPrimaryClip`), which must fit the
/// process's binder buffer (1 MiB less two pages, 1,040,384 bytes) with the reply's header and
/// whatever else is in flight. Above it the guest holds the clip, but every app that reads it
/// (the app pasting, and on API 30 and 35 Gboard as soon as it looks) dies with a failed binder
/// transaction. Measured on API 30, 35 and 36 (#1420): 1,040,000 bytes pasted; 1,048,576 killed
/// the app. 1,000,000 leaves room for the header and other transactions.
pub const ANDROID_APP_READ_MAX: usize = 1_000_000;

/// The warning for an Android `clipboard_set` of `len` bytes, when apps can't read that much
/// ([`ANDROID_APP_READ_MAX`]); `None` when they can. The text is set either way.
pub fn android_size_warning(len: usize) -> Option<String> {
    (len > ANDROID_APP_READ_MAX).then(|| {
        format!(
            "the clipboard holds all {len} bytes, but an Android app reads a clip in one binder transaction, so pasting more than about {ANDROID_APP_READ_MAX} bytes kills the app that reads it (and on some images the keyboard); set less to paste it"
        )
    })
}

/// The console command that reads the guest clipboard byte-exact.
pub const ANDROID_GET: &str = "clipboard get-hex";

/// The console command that says whether the guest has taken the queued text.
pub const ANDROID_STATUS: &str = "clipboard status";

/// The console command that puts `text` on the guest clipboard, exact.
pub fn android_set(text: &str) -> String {
    let hex = crate::paste::hex_encode(text.as_bytes());
    if hex.is_empty() { "clipboard set-hex".into() } else { format!("clipboard set-hex {hex}") }
}

/// The text of a `clipboard get-hex` reply (its lines before `OK`). No line is an empty clipboard.
pub fn android_decode(lines: &[String]) -> Result<String, String> {
    let hex = lines.first().map_or("", |l| l.trim());
    let bytes = crate::paste::hex_decode(hex).ok_or_else(|| format!("emu's `clipboard get-hex` answered {hex:?}, not hex"))?;
    String::from_utf8(bytes).map_err(|_| "the guest clipboard isn't UTF-8 text".into())
}

/// Whether the guest has taken what the host queued for it (`clipboard status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// No guest clipboard agent has the pipe open (a device still booting, or an image without one).
    NoGuest,
    /// The guest hasn't taken the queued text yet.
    Pending,
    /// The guest has taken everything queued.
    Delivered,
}

impl Delivery {
    /// The delivery a `clipboard status` reply says.
    pub fn parse(lines: &[String]) -> Result<Delivery, String> {
        match lines.first().map_or("", |l| l.trim()) {
            "no-guest" => Ok(Delivery::NoGuest),
            "pending" => Ok(Delivery::Pending),
            "delivered" => Ok(Delivery::Delivered),
            other => Err(format!("emu's `clipboard status` answered {other:?}")),
        }
    }
}

/// Why the guest clipboard can't be read or set while no agent is connected: emu's copy is only
/// what the host last set or the guest last sent, so it may not be what the device holds.
pub fn no_guest(device: &str) -> String {
    format!("{device}'s clipboard agent isn't connected (is the device still booting?), so its clipboard can't be reached")
}

/// The error when the guest hasn't taken a set within `wait_ms`.
pub fn not_delivered(device: &str, wait_ms: u128, status: Delivery) -> String {
    match status {
        Delivery::NoGuest => no_guest(device),
        _ => format!("the guest hasn't taken the clipboard text within {wait_ms} ms; {device}'s clipboard may still hold the old text"),
    }
}

/// A console error as the caller should read it: an emu from before `clipboard get-hex` answers
/// with the old usage line, and one without a `clipboard` command (the stock emulator's console)
/// with `unknown command`.
pub fn android_console_error(e: &str, device: &str) -> String {
    if e.contains("usage: clipboard") && !e.contains("set-hex") {
        format!("{device}'s emu predates exact clipboard text (`clipboard set-hex`): boot it with this build's emu")
    } else if e.contains("unknown command") {
        format!("{device}'s console has no `clipboard` command (the stock emulator's): boot it with simee's emu")
    } else {
        e.to_owned()
    }
}

/// The refusal for a device the stock emulator runs: only simee's emu serves the clipboard on its
/// console.
pub fn stock_refusal(device: &str, udid: &str) -> String {
    format!(
        "{device} is running under the stock emulator; the clipboard needs simee's emu. Shut it down and boot it with `simee boot {udid}`"
    )
}

/// Checks that the clipboard reads `sent` back after a set (iOS's `pbcopy` decodes in the
/// locale's encoding, so a wrong locale changes the text). The one read-back check for both
/// `clipboard_set` and `type`'s pastes (#1757). The error says both lengths and the character
/// where the texts first differ, never either text: clipboard text is often a secret (a password
/// typed into a field), and errors land in logs such as the MCP audit row (#1755).
pub fn check_readback(sent: &str, now: &str) -> Result<(), String> {
    if now == sent {
        return Ok(());
    }
    let at = sent.chars().zip(now.chars()).take_while(|(a, b)| a == b).count();
    Err(format!(
        "the pasteboard holds {} characters ({} bytes) after setting it to {} characters ({} bytes); they first differ at character {at}",
        now.chars().count(),
        now.len(),
        sent.chars().count(),
        sent.len(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &[&str]) -> Vec<String> {
        s.iter().map(|l| (*l).to_owned()).collect()
    }

    #[test]
    fn unicode_round_trips_through_the_console_commands() {
        for text in ["hello", "\u{e9}t\u{e9} \u{65e5}\u{672c}\u{8a9e} \u{1f44b}\u{1f3fd}", "two\nlines  and\ttabs", ""] {
            let cmd = android_set(text);
            let hex = cmd.strip_prefix("clipboard set-hex").expect("prefix").trim();
            assert_eq!(android_decode(&lines(&[hex])), Ok(text.to_owned()), "{text:?}");
        }
        assert_eq!(android_set("hi"), "clipboard set-hex 6869");
        assert_eq!(android_set(""), "clipboard set-hex", "no argument clears");
    }

    #[test]
    fn a_get_reply_that_is_empty_or_not_text_is_read_as_such() {
        assert_eq!(android_decode(&[]), Ok(String::new()));
        assert_eq!(android_decode(&lines(&[""])), Ok(String::new()));
        assert_eq!(android_decode(&lines(&["C3A9"])), Ok("\u{e9}".into()), "either case");
        assert!(android_decode(&lines(&["zz"])).expect_err("hex").contains("not hex"));
        assert!(android_decode(&lines(&["ff"])).expect_err("utf-8").contains("isn't UTF-8"));
    }

    #[test]
    fn status_words_parse_and_name_what_is_wrong() {
        assert_eq!(Delivery::parse(&lines(&["delivered"])), Ok(Delivery::Delivered));
        assert_eq!(Delivery::parse(&lines(&[" pending "])), Ok(Delivery::Pending));
        assert_eq!(Delivery::parse(&lines(&["no-guest"])), Ok(Delivery::NoGuest));
        assert!(Delivery::parse(&[]).is_err());
        assert!(not_delivered("phone", 2000, Delivery::NoGuest).contains("isn't connected"));
        assert!(not_delivered("phone", 2000, Delivery::Pending).contains("within 2000 ms"));
    }

    #[test]
    fn console_errors_say_which_emu_to_boot() {
        let old = android_console_error("KO: usage: clipboard get|set <text>", "phone");
        assert!(old.contains("predates exact clipboard text"), "{old}");
        let stock = android_console_error("KO: unknown command, try 'help'", "phone");
        assert!(stock.contains("simee's emu"), "{stock}");
        assert_eq!(android_console_error("connection refused", "phone"), "connection refused");
        let current = "KO: usage: clipboard get|set <text>|get-hex|set-hex <hex>|status";
        assert_eq!(android_console_error(current, "phone"), current, "a current emu's usage line is passed on");
        assert!(stock_refusal("phone", "phone").contains("simee boot phone"));
    }

    #[test]
    fn text_over_the_cap_is_refused_and_empty_text_clears() {
        assert_eq!(check_text(""), Ok(()));
        assert_eq!(check_text(&"a".repeat(MAX_BYTES)), Ok(()));
        let err = check_text(&"a".repeat(MAX_BYTES + 1)).expect_err("over");
        assert!(err.contains(&MAX_BYTES.to_string()), "{err}");
    }

    #[test]
    fn a_clip_too_big_for_an_app_to_read_is_set_with_a_warning() {
        assert_eq!(android_size_warning(0), None);
        assert_eq!(android_size_warning(ANDROID_APP_READ_MAX), None);
        let w = android_size_warning(1 << 20).expect("1 MiB");
        assert!(w.contains("1048576 bytes") && w.contains(&ANDROID_APP_READ_MAX.to_string()), "{w}");
    }

    #[test]
    fn a_readback_that_differs_says_lengths_and_where_never_the_text() {
        assert_eq!(check_readback("\u{e9}", "\u{e9}"), Ok(()));
        let err = check_readback("\u{e9}", "\u{c3}\u{a9}").expect_err("mojibake");
        assert_eq!(
            err,
            "the pasteboard holds 2 characters (4 bytes) after setting it to 1 characters (2 bytes); they first differ at character 0"
        );
        let err = check_readback("hunter2", "hunter").expect_err("cut");
        assert!(err.contains("differ at character 6") && !err.contains("hunter"), "{err}");
        let err = check_readback("s3cr\u{e9}t", "s3crXt").expect_err("changed");
        assert!(err.contains("6 characters (7 bytes)") && err.contains("character 4") && !err.contains("s3cr"), "{err}");
        let long = check_readback(&"x".repeat(1000), "").expect_err("long");
        assert!(long.contains("0 characters") && long.contains("1000 characters") && !long.contains('x'), "{long}");
    }
}
