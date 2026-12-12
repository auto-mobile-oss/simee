//! What a front end shows of the `sdk_events` feed (#3442): the answers' events kept in cursor
//! order with a gap row where the log dropped some, filtered by kind, bundle and text, and exported
//! as JSON lines that parse back to the same events.
//!
//! Pure: [`Feed::absorb`] takes one `sdk_events` result (`events`, `cursor`, `dropped`,
//! `connected`) as the API answers it, so a view model needs no device.

use std::collections::BTreeSet;

use serde_json::{Value, json};

/// The entries a feed keeps; the oldest go first, and the feed says so ([`Feed::trimmed`]).
pub const MAX_ENTRIES: usize = 50_000;

/// One event of the feed.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub bundle_id: String,
    pub kind: String,
    /// The event's cursor in its bundle's log.
    pub seq: u64,
    pub event: Value,
}

impl Row {
    /// The event's own clock, in epoch milliseconds.
    pub fn timestamp(&self) -> Option<i64> {
        self.event.get("timestamp").and_then(Value::as_i64)
    }

    /// One line saying what happened.
    pub fn summary(&self) -> String {
        let s = |key: &str| self.event.get(key).and_then(Value::as_str).filter(|v| !v.is_empty());
        let class = || match (s("exceptionClass"), s("exceptionMessage")) {
            (Some(c), Some(m)) => format!("{c}: {m}"),
            (Some(c), None) => c.to_owned(),
            _ => self.kind.clone(),
        };
        match self.kind.as_str() {
            "navigation" => s("destination").unwrap_or("navigation").to_owned(),
            "handled_exception" | "crash" => class(),
            "anr" => s("reason").or(s("processName")).unwrap_or("not responding").to_owned(),
            "notification_action" => {
                format!("{} on {}", s("actionLabel").or(s("actionId")).unwrap_or("action"), s("notificationId").unwrap_or("a notification"))
            }
            _ => {
                let own = s("type").unwrap_or(&self.kind);
                match s("message").or(s("name")) {
                    Some(m) => format!("{own}: {m}"),
                    None => own.to_owned(),
                }
            }
        }
    }

    /// The row as the API serves it and [`export`] writes it.
    pub fn to_json(&self) -> Value {
        json!({"bundle_id": self.bundle_id, "kind": self.kind, "seq": self.seq, "event": self.event})
    }

    /// A row from one of `sdk_events`' `events` items.
    pub fn from_json(v: &Value) -> Result<Row, String> {
        let text = |key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| format!("an event has no `{key}`"));
        Ok(Row {
            bundle_id: text("bundle_id")?,
            kind: text("kind")?,
            seq: v.get("seq").and_then(Value::as_u64).ok_or("an event has no `seq`")?,
            event: v.get("event").cloned().ok_or("an event has no `event`")?,
        })
    }
}

/// A row of the list: an event, or the events the log dropped before the next one.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Event(Row),
    Gap(u64),
}

/// What narrows the list. A gap row always stays: the loss is in the stream whatever is shown.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    /// The kinds shown; empty is every kind.
    pub kinds: BTreeSet<String>,
    pub bundle: Option<String>,
    /// Matched without case in the bundle, kind, summary and the event's JSON.
    pub query: String,
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty() && self.bundle.is_none() && self.query.trim().is_empty()
    }

    pub fn matches(&self, row: &Row) -> bool {
        if !self.kinds.is_empty() && !self.kinds.contains(&row.kind) {
            return false;
        }
        if self.bundle.as_deref().is_some_and(|b| b != row.bundle_id) {
            return false;
        }
        let q = self.query.trim().to_lowercase();
        q.is_empty()
            || [row.bundle_id.as_str(), row.kind.as_str(), row.summary().as_str(), row.event.to_string().as_str()]
                .iter()
                .any(|h| h.to_lowercase().contains(&q))
    }

    /// Adds `kind` to the shown kinds, or takes it off.
    pub fn toggle_kind(&mut self, kind: &str) {
        if !self.kinds.remove(kind) {
            self.kinds.insert(kind.to_owned());
        }
    }
}

/// One device's feed as a front end holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct Feed {
    pub entries: Vec<Entry>,
    /// The cursor to ask for the next page with.
    pub cursor: Option<String>,
    /// Whether the last answer found a channel; `None` before any.
    pub connected: Option<bool>,
    /// Whether the oldest entries were let go at the cap.
    pub trimmed: bool,
    /// The entries kept; [`MAX_ENTRIES`] unless [`Feed::with_cap`] says otherwise.
    cap: usize,
}

impl Default for Feed {
    fn default() -> Self {
        Self::with_cap(MAX_ENTRIES)
    }
}

impl Feed {
    /// An empty feed that keeps at most `cap` entries.
    pub fn with_cap(cap: usize) -> Self {
        Self { entries: Vec::new(), cursor: None, connected: None, trimmed: false, cap }
    }

    /// Appends one `sdk_events` result: a gap row for its `dropped`, then its events in the order
    /// served (the cursor's).
    pub fn absorb(&mut self, page: &Value) -> Result<(), String> {
        let events = page.get("events").and_then(Value::as_array).ok_or("the answer has no `events`")?;
        let rows = events.iter().map(Row::from_json).collect::<Result<Vec<_>, _>>()?;
        self.connected = Some(page.get("connected").and_then(Value::as_bool).ok_or("the answer has no `connected`")?);
        if let Some(c) = page.get("cursor").and_then(Value::as_str) {
            self.cursor = Some(c.to_owned());
        }
        let dropped = page.get("dropped").and_then(Value::as_u64).unwrap_or(0);
        if dropped > 0 {
            self.entries.push(Entry::Gap(dropped));
        }
        self.entries.extend(rows.into_iter().map(Entry::Event));
        if self.entries.len() > self.cap {
            self.entries.drain(..self.entries.len() - self.cap);
            self.trimmed = true;
        }
        Ok(())
    }

    /// The entries `filter` shows.
    pub fn shown(&self, filter: &Filter) -> Vec<&Entry> {
        self.entries.iter().filter(|e| matches!(e, Entry::Gap(_)) || matches!(e, Entry::Event(r) if filter.matches(r))).collect()
    }

    /// Every bundle seen, for the bundle filter.
    pub fn bundles(&self) -> BTreeSet<&str> {
        self.entries.iter().filter_map(|e| if let Entry::Event(r) = e { Some(r.bundle_id.as_str()) } else { None }).collect()
    }

    /// Events dropped in all.
    pub fn dropped(&self) -> u64 {
        self.entries.iter().map(|e| if let Entry::Gap(n) = e { *n } else { 0 }).sum()
    }
}

/// The events among `entries` as JSON lines, one `sdk_events` item per line.
pub fn export(entries: &[&Entry]) -> String {
    entries.iter().filter_map(|e| if let Entry::Event(r) = e { Some(r.to_json().to_string() + "\n") } else { None }).collect()
}

/// Events from [`export`]'s lines.
pub fn parse_export(text: &str) -> Result<Vec<Row>, String> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(n, l)| {
            let v: Value = serde_json::from_str(l).map_err(|e| format!("line {}: {e}", n + 1))?;
            Row::from_json(&v).map_err(|e| format!("line {}: {e}", n + 1))
        })
        .collect()
}

#[cfg(test)]
mod tests;
