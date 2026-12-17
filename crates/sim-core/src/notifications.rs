//! `notifications` and `notification_post` on Android (#2471): the active notifications read from
//! `dumpsys notification --noredact`'s `Notification List:` (`NotificationRecord` lines, each with
//! its `extras={…}` and `actions={…}`), and the arguments `cmd notification post` takes. One
//! [`Notification`] type: the iOS reading will fill the same fields.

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
    pub title: Option<String>,
    pub text: Option<String>,
    pub sub_text: Option<String>,
    pub ongoing: bool,
    /// The labels of its action buttons, in order.
    pub actions: Vec<String>,
}

impl Notification {
    pub fn to_json(&self) -> Value {
        json!({"key": self.key, "bundle_id": self.package, "id": self.id, "tag": self.tag, "channel": self.channel,
            "importance": self.importance, "title": self.title, "text": self.text, "sub_text": self.sub_text,
            "ongoing": self.ongoing, "actions": self.actions})
    }
}

/// A post's tag, title and text, checked before anything reaches the device. `tag` defaults to
/// [`DEFAULT_TAG`]; it is the handle the post is read back by, so it is restricted to a name.
pub fn post_args(tag: Option<&str>, title: Option<&str>, text: &str) -> Result<(String, Option<String>, String), String> {
    let tag = tag.unwrap_or(DEFAULT_TAG);
    // A leading `-` would be read as one of `cmd notification post`'s options.
    let name = !tag.is_empty()
        && !tag.starts_with('-')
        && tag.len() <= MAX_TAG
        && tag.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !name {
        return Err(format!("`tag` is 1 to {MAX_TAG} letters, digits, `.`, `_` or `-`, and doesn't start with `-`: `{tag}`"));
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
            let flags = rest.split_once("flags=0x").and_then(|(_, f)| i64::from_str_radix(f.split(' ').next().unwrap_or(""), 16).ok());
            out.push(Notification {
                key,
                package: pkg.to_owned(),
                id: field(rest, "id=").and_then(|i| i.parse().ok()).unwrap_or(0),
                tag: field(rest, "tag=").filter(|t| *t != "null").map(str::to_owned),
                channel: field(rest, "channel=").map(|c| c.trim_end_matches(')').to_owned()),
                importance: field(rest, "importance=").and_then(|i| i.parse().ok()),
                title: None,
                text: None,
                sub_text: None,
                // FLAG_ONGOING_EVENT
                ongoing: flags.is_some_and(|f| f & 0x2 != 0),
                actions: Vec::new(),
            });
            continue;
        }
        let Some(n) = out.last_mut() else { continue };
        if text.starts_with("extras={") {
            block = "extras";
        } else if text.starts_with("actions={") {
            block = "actions";
        } else if text == "}" {
            block = "";
        } else if block == "extras" {
            match text.split_once('=') {
                Some(("android.title", v)) => n.title = extra(v),
                Some(("android.text", v)) => n.text = extra(v),
                Some(("android.subText", v)) => n.sub_text = extra(v),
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
