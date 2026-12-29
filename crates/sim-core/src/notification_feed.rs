//! The cursor of `notifications_watch` and of `notification`'s `wait` (#5630): which notifications
//! a device listed when the caller last looked, and when each was last posted, so that the next
//! look says what came, what was posted again and what went, with no state on the host. Times are
//! the device's own (`mUpdateTimeMs`) and only compared with each other for one key, so a clock set
//! back hides nothing. One posted and gone between two looks is in neither, and isn't told.

use std::collections::BTreeMap;

use serde_json::Value;

/// A cursor's text: this, then a JSON object of each key's time.
const PREFIX: &str = "n1|";

/// How a listed notification differs from what the cursor saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrival {
    /// It wasn't there.
    New,
    /// It was, and has been posted again since: a conversation's next message, a progress bar's step.
    Again,
}

/// Where a caller's reading of the list stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    /// Each notification's key and when it was last posted, 0 where the device didn't say.
    seen: BTreeMap<String, i64>,
}

impl Cursor {
    /// The cursor of a list, as `notifications` answers it.
    pub fn of(list: &[Value]) -> Cursor {
        Cursor { seen: list.iter().filter_map(|n| Some((n["key"].as_str()?.to_owned(), posted(n)))).collect() }
    }

    pub fn parse(text: &str) -> Result<Cursor, String> {
        let seen = text.strip_prefix(PREFIX).and_then(|rest| serde_json::from_str(rest).ok());
        let seen = seen.ok_or_else(|| {
            format!("`cursor` {text:?} isn't one `notifications_watch` answered; call it without a cursor for where the list stands now")
        })?;
        Ok(Cursor { seen })
    }

    pub fn encode(&self) -> String {
        format!("{PREFIX}{}", serde_json::to_string(&self.seen).unwrap_or_default())
    }

    /// Whether `n`, listed now, came after this cursor.
    pub fn arrival(&self, n: &Value) -> Option<Arrival> {
        match self.seen.get(n["key"].as_str()?) {
            None => Some(Arrival::New),
            Some(at) => (posted(n) != *at).then_some(Arrival::Again),
        }
    }

    /// Whether the notification with this key was there.
    pub fn has(&self, key: &str) -> bool {
        self.seen.contains_key(key)
    }

    /// The keys this cursor has and `now` doesn't.
    pub fn gone<'a>(&'a self, now: &'a Cursor) -> impl Iterator<Item = &'a str> {
        self.seen.keys().filter(|k| !now.seen.contains_key(*k)).map(String::as_str)
    }
}

fn posted(n: &Value) -> i64 {
    n["updated_ms"].as_i64().unwrap_or(0)
}

/// The app in a key: `user|package|id|tag|uid`, or `ios|bundle id|identifier`.
pub fn package_of(key: &str) -> Option<&str> {
    key.split('|').nth(1).filter(|p| !p.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn note(key: &str, at: i64) -> Value {
        json!({"key": key, "updated_ms": at})
    }

    #[test]
    fn what_came_was_posted_again_and_went() {
        let then = Cursor::of(&[note("0|a.chat|1|null|10", 5), note("0|a.mail|2|x|11", 5)]);
        let list = [note("0|a.chat|1|null|10", 9), note("0|a.chat|3|null|10", 9)];
        let came: Vec<_> = list.iter().map(|n| then.arrival(n)).collect();
        assert_eq!(came, [Some(Arrival::Again), Some(Arrival::New)]);
        let now = Cursor::of(&list);
        assert_eq!(then.gone(&now).collect::<Vec<_>>(), ["0|a.mail|2|x|11"]);
        assert!(list.iter().all(|n| now.arrival(n).is_none()) && now.gone(&now).next().is_none());
        // The device's clock was set back: still another post.
        assert_eq!(now.arrival(&note("0|a.chat|3|null|10", 2)), Some(Arrival::Again));
        // A device that prints no times tells only new ones.
        let plain = Cursor::of(&[json!({"key": "k"})]);
        assert_eq!((plain.arrival(&json!({"key": "k"})), plain.arrival(&json!({"key": "l"}))), (None, Some(Arrival::New)));
    }

    #[test]
    fn a_cursor_reads_back_whole_and_another_feeds_is_refused() {
        // A tag is any text.
        let c = Cursor::of(&[note("0|a.b|1|a \"tag\", {odd}|10", 1_798_464_414_813)]);
        assert_eq!(Cursor::parse(&c.encode()), Ok(c));
        assert_eq!(Cursor::parse(&Cursor::default().encode()), Ok(Cursor::default()));
        for bad in ["", "n1|", "n1|[]", "n1|{\"k\":\"x\"}", "f3|b|t|", "{}"] {
            assert!(Cursor::parse(bad).expect_err(bad).contains("notifications_watch"), "{bad}");
        }
        assert_eq!((package_of("0|a.b|1|null|10"), package_of("k")), (Some("a.b"), None));
    }
}
