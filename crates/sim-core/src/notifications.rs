//! `notifications` and `notification_post` on Android (#2471): the active notifications read from
//! `dumpsys notification --noredact`'s `Notification List:` (`NotificationRecord` lines, each with
//! its `extras={…}` and `actions={…}`), the arguments `cmd notification post` takes, and the
//! channel and action buttons only simee's guest agent can post with ([`Look`]). One
//! [`Notification`] type. iOS has no such list: its rows are `notification_tray`'s.

use serde_json::{Value, json};

/// The longest tag, title and text a post accepts, in characters.
pub const MAX_TAG: usize = 64;
pub const MAX_TITLE: usize = 200;
pub const MAX_TEXT: usize = 2000;

/// The tag a post uses when the caller gives none.
pub const DEFAULT_TAG: &str = "simee";

/// One active notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// `user|package|id|tag|uid`, the key the notification service files it under.
    pub key: String,
    pub package: String,
    pub id: i64,
    pub tag: Option<String>,
    pub channel: Option<String>,
    pub importance: Option<i32>,
    /// A messaging notification's is its last sender, after the conversation's title if it has one.
    pub title: Option<String>,
    pub text: Option<String>,
    pub sub_text: Option<String>,
    /// The title a messaging notification gives its conversation, which is all of `title` the shade shows.
    pub conversation: Option<String>,
    pub ongoing: bool,
    /// Whether a person can clear it (`StatusBarNotification.isClearable`).
    pub clearable: bool,
    /// The header the system or the app made for a group: a row of its own only while alone.
    pub group_summary: bool,
    /// Whether it carries a big picture.
    pub picture: bool,
    /// The labels of its action buttons, in order.
    pub actions: Vec<String>,
}

impl Notification {
    pub fn to_json(&self) -> Value {
        json!({"key": self.key, "bundle_id": self.package, "id": self.id, "tag": self.tag, "channel": self.channel,
            "importance": self.importance, "title": self.title, "text": self.text, "sub_text": self.sub_text,
            "conversation": self.conversation, "ongoing": self.ongoing, "clearable": self.clearable, "group_summary": self.group_summary, "picture": self.picture,
            "actions": self.actions})
    }

    /// Takes in a record's `flags`: `0x62`, or their names on newer Android (`ONGOING_EVENT|NO_CLEAR`).
    fn flag(&mut self, flags: &str) {
        let bits = flags.strip_prefix("0x").and_then(|f| i64::from_str_radix(f, 16).ok()).unwrap_or(0);
        let on = |bit: i64, name: &str| bits & bit != 0 || flags.split('|').any(|f| f == name);
        self.ongoing |= on(0x2, "ONGOING_EVENT");
        self.clearable &= !(on(0x2, "ONGOING_EVENT") || on(0x20, "NO_CLEAR"));
        self.group_summary |= on(0x200, "GROUP_SUMMARY");
    }
}

/// The largest picture a post takes, AutoMobile's cap.
pub const MAX_PICTURE: u64 = 16 << 20;

/// The file extension of a picture Android decodes, by its first bytes.
pub fn picture_ext(head: &[u8]) -> Result<&'static str, String> {
    match head {
        [0x89, b'P', b'N', b'G', ..] => Ok("png"),
        [0xff, 0xd8, 0xff, ..] => Ok("jpg"),
        [b'G', b'I', b'F', b'8', ..] => Ok("gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Ok("webp"),
        _ => Err("`picture` is a PNG, JPEG, GIF or WebP file".into()),
    }
}

/// A post's tag, title and text, checked before anything reaches the device. `tag` defaults to
/// [`DEFAULT_TAG`]; it is the handle the post is read back by, so it is restricted to a name.
pub fn post_args(tag: Option<&str>, title: Option<&str>, text: &str) -> Result<(String, Option<String>, String), String> {
    let tag = tag.unwrap_or(DEFAULT_TAG);
    if !is_name(tag) {
        return Err(name_rule("tag", tag));
    }
    let plain = |what: &str, v: &str, max: usize| match v.chars().any(|c| c == '\0') || v.chars().count() > max {
        true => Err(format!("`{what}` is at most {max} characters with no NUL")),
        false => Ok(()),
    };
    if text.trim().is_empty() {
        return Err("`text` is empty: give the notification's text".into());
    }
    plain("text", text, MAX_TEXT)?;
    if let Some(t) = title {
        plain("title", t, MAX_TITLE)?;
    }
    Ok((tag.to_owned(), title.filter(|t| !t.is_empty()).map(str::to_owned), text.to_owned()))
}

/// The channel `cmd notification post` files its posts in.
pub const SHELL_CHANNEL: &str = "shell_cmd";

/// The most action buttons Android shows on a notification.
pub const MAX_ACTIONS: usize = 3;
pub const MAX_LABEL: usize = 100;

/// What a post carries that `cmd notification post` has no option for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    pub channel: String,
    /// `NotificationManager.IMPORTANCE_*`; `None` leaves a channel that exists as it is.
    pub importance: Option<i32>,
    pub actions: Vec<Action>,
}

/// An action button: its label, and the intent it sends as the guest agent reads one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub label: String,
    pub intent: Value,
}

impl Look {
    /// `channel`, `importance` and `actions` of a post's parameters; `None` when it gives none.
    pub fn parse(p: &Value) -> Result<Option<Look>, String> {
        let given = |key: &str| p.get(key).filter(|v| !v.is_null());
        let (channel, importance, actions) = (given("channel"), given("importance"), given("actions"));
        if channel.is_none() && importance.is_none() && actions.is_none() {
            return Ok(None);
        }
        if importance.is_some() && channel.is_none() {
            return Err("`importance` is a channel's: give `channel` too".into());
        }
        let channel = channel.map_or(Ok(SHELL_CHANNEL), |c| c.as_str().filter(|c| is_name(c)).ok_or_else(|| name_rule("channel", c)))?;
        let importance = importance
            .map(|v| match v.as_str() {
                Some("min") => Ok(1),
                Some("low") => Ok(2),
                Some("default") => Ok(3),
                Some("high") => Ok(4),
                _ => Err(format!("`importance` is min, low, default or high, not {v}")),
            })
            .transpose()?;
        let actions = match actions {
            None => Vec::new(),
            Some(Value::Array(list)) if list.len() <= MAX_ACTIONS => list.iter().map(Action::parse).collect::<Result<_, _>>()?,
            Some(_) => return Err(format!("`actions` is a list of at most {MAX_ACTIONS} buttons, what Android shows")),
        };
        Ok(Some(Look { channel: channel.to_owned(), importance, actions }))
    }

    /// Whether `n`, read back, is in this channel with these buttons.
    pub fn is_on(&self, n: &Notification) -> bool {
        n.channel.as_deref() == Some(&self.channel) && n.actions.iter().eq(self.actions.iter().map(|a| &a.label))
    }
}

impl Action {
    fn parse(v: &Value) -> Result<Action, String> {
        let label = v.get("label").and_then(Value::as_str).map(str::trim).filter(|l| !l.is_empty());
        let label = label.ok_or("each of `actions` is {label, intent}: a `label` is missing")?;
        if label.chars().count() > MAX_LABEL || label.chars().any(char::is_control) {
            return Err(format!("an action's `label` is one line of at most {MAX_LABEL} characters"));
        }
        let intent = v.get("intent").filter(|i| i.is_object());
        let intent = intent.ok_or_else(|| format!("action `{label}` has no `intent` (an object with `intent`'s fields)"))?;
        let intent = crate::intent::Intent::parse(intent).map_err(|e| format!("action `{label}`: {e}"))?;
        if intent.wait || intent.dry_run || intent.user.is_some() {
            return Err(format!("action `{label}`: `wait`, `dry_run` and `user` don't go with a button's intent"));
        }
        Ok(Action { label: label.to_owned(), intent: intent.agent_request() })
    }
}

/// Whether `s` reads back whole from the dump and is no option of `cmd notification post`.
fn is_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.len() <= MAX_TAG
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn name_rule(what: &str, given: impl std::fmt::Display) -> String {
    format!("`{what}` is 1 to {MAX_TAG} letters, digits, `.`, `_` or `-`, and doesn't start with `-`: `{given}`")
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// `value` of `key=value` in `s`, up to the next space.
fn field<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let at = s.find(key)?;
    if at > 0 && !s[..at].ends_with([' ', '(']) {
        return None;
    }
    s[at + key.len()..].split([' ', ':']).next()
}

/// An extra's text: `String (Hello)` as API 33+ prints it, or the bare text older dumps print;
/// `null` is no value.
fn extra(v: &str) -> Option<String> {
    let v = v.trim();
    let inner = v.split_once(" (").and_then(|(ty, rest)| rest.strip_suffix(')').filter(|_| ty.chars().all(|c| c.is_ascii_alphabetic())));
    let text = inner.unwrap_or(v);
    (text != "null").then(|| text.to_owned())
}

/// The active notifications in `dump` (`dumpsys notification --noredact`), in the order it lists
/// them. Only the `Notification List:` section is read: the archive and the enqueued ones print
/// as other records.
pub fn parse(dump: &str) -> Vec<Notification> {
    let mut out: Vec<Notification> = Vec::new();
    let mut lines = dump.lines().skip_while(|l| l.trim() != "Notification List:");
    let Some(head) = lines.next() else { return out };
    let base = indent(head);
    let mut block = "";
    for line in lines {
        if !line.trim().is_empty() && indent(line) <= base {
            break;
        }
        let text = line.trim();
        if let Some(rest) = text.strip_prefix("NotificationRecord(") {
            block = "";
            let Some(pkg) = field(rest, "pkg=") else { continue };
            let key = rest.split_once("key=").map(|(_, k)| k.split(": ").next().unwrap_or(k).to_owned()).unwrap_or_default();
            let mut n = Notification {
                key,
                package: pkg.to_owned(),
                id: field(rest, "id=").and_then(|i| i.parse().ok()).unwrap_or(0),
                tag: field(rest, "tag=").filter(|t| *t != "null").map(str::to_owned),
                channel: field(rest, "channel=").map(|c| c.trim_end_matches(')').to_owned()),
                importance: field(rest, "importance=").and_then(|i| i.parse().ok()),
                title: None,
                text: None,
                sub_text: None,
                conversation: None,
                ongoing: false,
                clearable: true,
                group_summary: false,
                picture: false,
                actions: Vec::new(),
            };
            // `flags=0x62 color=…))`: the notification's own, after the record's key.
            n.flag(rest.split_once(" flags=").map_or("", |(_, f)| f.split([' ', ')']).next().unwrap_or("")));
            out.push(n);
            continue;
        }
        let Some(n) = out.last_mut() else { continue };
        if text.starts_with("extras={") {
            block = "extras";
        } else if text.starts_with("actions={") {
            block = "actions";
        } else if text == "}" {
            block = "";
        } else if let (true, Some(flags)) = (block.is_empty(), text.strip_prefix("flags=")) {
            n.flag(flags);
        } else if block == "extras" {
            match text.split_once('=') {
                Some(("android.title", v)) => n.title = extra(v),
                Some(("android.text", v)) => n.text = extra(v),
                Some(("android.subText", v)) => n.sub_text = extra(v),
                Some(("android.conversationTitle", v)) => n.conversation = extra(v),
                Some(("android.picture" | "android.pictureIcon", v)) => n.picture |= v != "null",
                _ => {}
            }
        } else if block == "actions" && text.starts_with('[') {
            n.actions.extend(text.split_once('"').and_then(|(_, r)| r.rsplit_once('"')).map(|(l, _)| l.to_owned()));
        }
    }
    out
}

/// The shell's notification `cmd notification post` made with `tag`, `title` and `text`, in
/// `active`. The service files a post a moment after `cmd` returns, so a dump read at once can
/// list the post before it with the same tag (which it replaces): matching the text and title as
/// well tells the new one from that (#4183).
/// `title` and `text` are compared as the dump shows them: its first line, trimmed, and on API
/// 30-32 (no `String (..)` wrapper) as the parser reads a value shaped like `Done (3)`.
pub fn posted<'a>(active: &'a [Notification], tag: &str, title: Option<&str>, text: &str) -> Option<&'a Notification> {
    active.iter().find(|n| {
        n.package == "com.android.shell"
            && n.tag.as_deref() == Some(tag)
            && listed_as(n.text.as_deref(), Some(text))
            && listed_as(n.title.as_deref(), title)
    })
}

/// Whether a value read from the dump (`shown`) is the one posted (`sent`), as the dump prints it.
fn listed_as(shown: Option<&str>, sent: Option<&str>) -> bool {
    let Some(sent) = sent else { return shown.is_none() };
    let line = sent.lines().next().unwrap_or("").trim();
    let printed = (!line.is_empty() && line != "null").then(|| line.to_owned());
    [printed, extra(line)].iter().any(|c| c.as_deref() == shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = "\
Current Notification Manager state:
  Notification List:
    NotificationRecord(0x0aa1: pkg=com.android.shell user=UserHandle{0} id=2000 tag=hello importance=3 key=0|com.android.shell|2000|hello|2000: Notification(channel=shell_cmd shortcut=null contentView=null defaults=0x0 flags=0x0 color=0x00000000 vis=PRIVATE))
      uid=2000 userId=0
      extras={
        android.title=String (Build done)
        android.text=String (All 12 tests passed)
        android.showWhen=Boolean (true)
      }
    NotificationRecord(0x0bb2: pkg=com.example.app user=UserHandle{0} id=7 tag=null importance=2 key=0|com.example.app|7|null|10164: Notification(channel=alerts shortcut=null defaults=0x0 flags=0x62 color=0x00000000))
      extras={
        android.title=Sync
        android.subText=null
      }
      actions={
        [0] \"Reply\" -> PendingIntent{1}
        [1] \"Mark as read\" -> PendingIntent{2}
      }
  Archived notifications:
    NotificationRecord(0x0cc3: pkg=com.old.app user=UserHandle{0} id=1 tag=null importance=3 key=k: Notification())
";

    #[test]
    fn reads_the_active_list_only() {
        let all = parse(DUMP);
        assert_eq!(all.len(), 2);
        let n = &all[0];
        assert_eq!((n.package.as_str(), n.id, n.tag.as_deref()), ("com.android.shell", 2000, Some("hello")));
        assert_eq!((n.title.as_deref(), n.text.as_deref()), (Some("Build done"), Some("All 12 tests passed")));
        assert_eq!((n.channel.as_deref(), n.importance, n.ongoing), (Some("shell_cmd"), Some(3), false));
        assert_eq!(n.key, "0|com.android.shell|2000|hello|2000");
        let m = &all[1];
        assert_eq!((m.tag.as_deref(), m.title.as_deref(), m.sub_text.as_deref()), (None, Some("Sync"), None));
        assert!(m.ongoing);
        assert_eq!(m.actions, ["Reply", "Mark as read"]);
        assert_eq!(m.to_json()["bundle_id"], "com.example.app");
    }

    /// Which can be cleared, by either way the dump prints flags, on either line.
    #[test]
    fn flags_say_what_can_be_cleared() {
        let read = |record: &str, body: &str| {
            let dump = format!(
                "  Notification List:\n    NotificationRecord(0x1: pkg=a.b id=1 tag=null importance=3 key=0|a.b|1|null|1: Notification(channel=c {record} color=0x0))\n      {body}\n"
            );
            let n = parse(&dump).remove(0);
            (n.ongoing, n.clearable, n.group_summary)
        };
        assert_eq!(read("flags=0x10", ""), (false, true, false));
        assert_eq!(read("flags=0x62", ""), (true, false, false));
        assert_eq!(read("flags=0x0", "flags=0x220"), (false, false, true));
        assert_eq!(read("flags=AUTO_CANCEL|GROUP_SUMMARY", ""), (false, true, true));
        assert_eq!(read("flags=ONGOING_EVENT|FOREGROUND_SERVICE", ""), (true, false, false));
    }

    #[test]
    fn a_picture_is_told_by_its_bytes() {
        for (head, ext) in
            [(&b"\x89PNG\r\n"[..], "png"), (b"\xff\xd8\xff\xe0", "jpg"), (b"GIF89a", "gif"), (b"RIFF\0\0\0\0WEBPVP8", "webp")]
        {
            assert_eq!(picture_ext(head), Ok(ext));
        }
        assert!(picture_ext(b"%PDF").is_err() && picture_ext(b"").is_err());
        let dump = DUMP.replace("android.showWhen=Boolean (true)", "android.picture=Bitmap (640x480)");
        assert!(parse(&dump)[0].picture && !parse(DUMP)[0].picture);
        assert!(!parse(&dump.replace("Bitmap (640x480)", "null"))[0].picture);
    }

    /// `MessagingStyle` as `NotificationRecord` prints it. Made up from AOSP's `Notification.java` (`fixTitleAndTextExtras`)
    /// and the dump's format, not captured: a one-to-one chat of two messages, and a group's.
    #[test]
    fn a_messaging_notification_reads_as_its_last_message() {
        let dump = r#"  Notification List:
    NotificationRecord(0x0d1: pkg=a.chat user=UserHandle{0} id=1 tag=null importance=3 key=0|a.chat|1|null|10200: Notification(channel=messages shortcut=ada contentView=null vibrate=null sound=null defaults=0x0 flags=0x10 color=0x00000000 category=msg actions=1 vis=PRIVATE))
      extras={
        android.title=String (Ada)
        android.messagingUser=Person (android.app.Person@1f)
        android.messages=Parcelable[] (2)
          [0] Bundle[{sender=Ada, text=android.title=not this, time=1}]
          [1] Bundle[{sender=Ada, text=Lunch at noon?, time=2}]
        android.text=String (Lunch at noon?)
        android.selfDisplayName=String (You)
        android.isGroupConversation=Boolean (false)
      }
      actions={
        [0] "Reply" -> PendingIntent{3b: PendingIntentRecord{9 a.chat broadcastIntent}}
      }
    NotificationRecord(0x0d2: pkg=a.chat user=UserHandle{0} id=2 tag=null importance=3 key=0|a.chat|2|null|10200: Notification(channel=messages shortcut=club flags=0x10 color=0x00000000))
      extras={
        android.title=String (Lunch club: Bob)
        android.conversationTitle=String (Lunch club)
        android.text=SpannableString (Booked)
        android.isGroupConversation=Boolean (true)
      }
"#;
        let all = parse(dump);
        let read: Vec<_> = all.iter().map(|n| (n.title.as_deref(), n.text.as_deref(), n.conversation.as_deref())).collect();
        assert_eq!(read, [(Some("Ada"), Some("Lunch at noon?"), None), (Some("Lunch club: Bob"), Some("Booked"), Some("Lunch club"))]);
        assert_eq!(all[0].actions, ["Reply"]);
        assert_eq!(all[1].to_json()["conversation"], "Lunch club");
    }

    #[test]
    fn a_dump_without_a_list_has_none() {
        assert!(parse("Current Notification Manager state:\n  Zen Mode:\n").is_empty());
        assert!(parse("").is_empty());
    }

    #[test]
    fn post_arguments_are_checked() {
        assert_eq!(post_args(None, None, "hi"), Ok(("simee".into(), None, "hi".into())));
        assert_eq!(post_args(Some("a-b"), None, "-x").expect("text may start with -").2, "-x");
        assert_eq!(post_args(Some("a.b-c_1"), Some("T"), "x"), Ok(("a.b-c_1".into(), Some("T".into()), "x".into())));
        assert_eq!(post_args(Some("a"), Some(""), "x").expect("ok").1, None);
        for bad in [Some("has space"), Some(""), Some("semi;colon"), Some("-t"), Some("--help")] {
            assert!(post_args(bad, None, "x").expect_err("refused").contains("`tag`"));
        }
        assert!(post_args(None, None, "  ").expect_err("refused").contains("`text`"));
        assert!(post_args(None, Some(&"t".repeat(201)), "x").expect_err("refused").contains("`title`"));
        assert!(post_args(None, None, "a\0b").is_err());
    }

    #[test]
    fn a_posts_channel_and_buttons_are_checked_and_read_back() {
        let look = |p: Value| Look::parse(&p);
        assert_eq!(look(json!({"text": "x", "channel": null})), Ok(None));
        let open = json!({"label": " Open ", "intent": {"data": "https://example.com"}});
        let got = look(json!({"channel": "alerts", "importance": "high", "actions": [open]})).expect("ok").expect("a look");
        assert_eq!((got.channel.as_str(), got.importance), ("alerts", Some(4)));
        assert_eq!((got.actions[0].label.as_str(), &got.actions[0].intent["kind"]), ("Open", &json!("start")));
        let buttons = look(json!({"actions": [open]})).expect("ok").expect("a look");
        assert_eq!((buttons.channel.as_str(), buttons.importance), (SHELL_CHANNEL, None), "buttons alone post where the shell does");
        for (bad, why) in [
            (json!({"importance": "high"}), "give `channel`"),
            (json!({"channel": "a b"}), "`channel` is 1 to"),
            (json!({"channel": "a", "importance": "none"}), "min, low, default or high"),
            (json!({"actions": [open, open, open, open]}), "at most 3"),
            (json!({"actions": [{"intent": {"data": "a:b"}}]}), "`label` is missing"),
            (json!({"actions": [{"label": "a\nb", "intent": {"data": "a:b"}}]}), "one line"),
            (json!({"actions": [{"label": "Go"}]}), "has no `intent`"),
            (json!({"actions": [{"label": "Go", "intent": {}}]}), "action `Go`: give `action`"),
            (json!({"actions": [{"label": "Go", "intent": {"action": "a.B", "wait": true}}]}), "don't go with"),
        ] {
            let e = look(bad.clone()).expect_err(&bad.to_string());
            assert!(e.contains(why), "{bad}: {e}");
        }
        let n = Notification { channel: Some("alerts".into()), actions: vec!["Open".into()], ..parse(DUMP).remove(0) };
        assert!(got.is_on(&n) && !buttons.is_on(&n), "another channel");
        assert!(!got.is_on(&Notification { actions: Vec::new(), ..n }), "no button");
    }

    /// A post is found by its tag, title and text: the one it replaced, under the same tag, is not
    /// it (#4183).
    #[test]
    fn a_post_is_told_from_the_one_it_replaces() {
        let active = parse(DUMP);
        assert_eq!(posted(&active, "hello", Some("Build done"), "All 12 tests passed").map(|n| n.id), Some(2000));
        assert_eq!(posted(&active, "hello", Some("Build done"), "All 13 tests passed"), None, "the last post's text");
        assert_eq!(posted(&active, "hello", None, "All 12 tests passed"), None, "no title asked for, one shown");
        assert_eq!(posted(&active, "other", Some("Build done"), "All 12 tests passed"), None);
        // As the dump prints them (#4183): the first line of a multi-line text, trimmed edges, and
        // on API 30-32 a `Done (3)`-shaped value read as `3`.
        assert_eq!(posted(&active, "hello", Some("Build done"), "All 12 tests passed\nsecond line").map(|n| n.id), Some(2000));
        assert_eq!(posted(&active, "hello", Some(" Build done "), "  All 12 tests passed ").map(|n| n.id), Some(2000));
        let old_api = vec![Notification { text: Some("3".into()), title: None, ..active[0].clone() }];
        assert_eq!(posted(&old_api, "hello", None, "Done (3)").map(|n| n.id), Some(2000));
        assert_eq!(posted(&old_api, "hello", None, "Done (4)"), None, "still the post's own text");
    }
}
