//! The Events pane's live source (#3442): a device's SDK events from `sdk_events`, beside the
//! recording's rows.
//!
//! - **Rows** come from `sim_core::sdk_channel::view`: a feed of the answers' events in cursor
//!   order, a gap row where the log dropped some, and the kind, bundle and text filters. A thread
//!   long-polls `sdk_events` from the feed's cursor while the pane shows; the window only reads
//!   what it left ([`LiveSource::poll`]).
//! - **Follow.** The list sticks to its newest row, until the wheel scrolls it by hand.
//! - **Disconnected.** `connected: false` is said in words, not shown as an empty list.
//! - **Export.** The shown events, as JSON lines, go to the clipboard.

use std::borrow::Cow;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rune::tok::{self, Theme, radius, type_};
use rune::{El, GrowthSpec, ScrollSpec, TextEdit, Tx, Waker, col, row, text};
use serde_json::{Value, json};
use sim_api::Session;
use sim_core::sdk_channel::feed::KINDS;
use sim_core::sdk_channel::view::{Entry, Feed, Filter, Row, export};
use sim_recording::timeline::lanes::Tone;

use super::{ROW_H, memo_hash};
use crate::State;
use crate::timeline::tone_color;

/// How long one `sdk_events` call waits for an event.
const WAIT_MS: u64 = 1000;

/// What the pane shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Recording,
    Live,
}

/// The finished answers of the poll thread, by device.
type Loads = Arc<Mutex<Vec<(String, Result<Value, String>)>>>;

/// A device's SDK events as the pane holds them.
#[derive(Default)]
pub struct LiveSource {
    pub feed: Feed,
    pub filter: Filter,
    pub search: TextEdit,
    /// The device the feed is of.
    pub device: Option<String>,
    /// The source picked by hand while a recording plays.
    pub choice: Option<Source>,
    /// Why the last call failed, or what the last export did.
    pub status: Option<String>,
    /// The shown entries, as indexes into the feed's.
    pub view: Vec<usize>,
    /// Bumped when the shown entries change: the rows' memo key.
    pub generation: u64,
    /// Whether the list follows its newest row.
    pub follow: bool,
    /// Whether a call is running.
    polling: bool,
    /// Whether the window calls the API at all (a headless scene's rows are fixed).
    pub auto: bool,
    loads: Loads,
}

impl LiveSource {
    /// A feed already read (a headless scene's, a test's): nothing is called.
    pub fn fixed(device: &str, feed: Feed) -> LiveSource {
        let mut l = LiveSource { device: Some(device.to_owned()), feed, follow: true, ..LiveSource::default() };
        l.refresh();
        l
    }

    /// A source that calls the API for `device`'s events (the window's).
    pub fn calling(device: &str) -> LiveSource {
        LiveSource { auto: true, device: Some(device.to_owned()), follow: true, ..LiveSource::default() }
    }

    /// Works out the shown entries again.
    pub fn refresh(&mut self) {
        self.view = self
            .feed
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| matches!(e, Entry::Gap(_)) || matches!(e, Entry::Event(r) if self.filter.matches(r)))
            .map(|(i, _)| i)
            .collect();
        // Gaps with no event beside them say nothing.
        if !self.view.iter().any(|&i| matches!(self.feed.entries.get(i), Some(Entry::Event(_)))) {
            self.view.clear();
        }
        self.generation += 1;
    }

    /// The shown entries.
    pub fn shown(&self) -> Vec<&Entry> {
        self.view.iter().filter_map(|&i| self.feed.entries.get(i)).collect()
    }

    /// The shown events as JSON lines.
    pub fn export(&self) -> String {
        export(&self.shown())
    }

    fn start(&mut self, call: crate::admission::Call, waker: Option<Waker>) {
        let Some(device) = self.device.clone() else { return };
        self.polling = true;
        let (loads, cursor) = (self.loads.clone(), self.feed.cursor.clone());
        let spawned = std::thread::Builder::new().name("simee-sdk-events".into()).spawn(move || {
            let mut session = Session::default();
            let mut p = json!({"device": device, "wait_ms": WAIT_MS});
            if let Some(c) = cursor {
                p["cursor"] = c.into();
            }
            let out = call(&mut session, "sdk_events", &p);
            if out.is_err() {
                // Don't ask again at once: the same refusal would come straight back.
                std::thread::sleep(Duration::from_secs(2));
            }
            loads.lock().unwrap_or_else(PoisonError::into_inner).push((device, out));
            if let Some(w) = waker {
                w();
            }
        });
        if spawned.is_err() {
            self.polling = false;
            self.status = Some("Can't read SDK events: no thread to read on".into());
        }
    }

    /// Takes the finished call, and starts the next while `reading`. Whether anything changed.
    pub fn poll(&mut self, selected: Option<&str>, reading: bool, call: crate::admission::Call, waker: Option<Waker>) -> bool {
        let mut changed = false;
        if self.device.as_deref() != selected && self.auto {
            // Another device: its own events, from its own start.
            self.feed = Feed::default();
            self.device = selected.map(str::to_owned);
            self.status = None;
            self.refresh();
            changed = true;
        }
        let query = self.search.text.trim().to_owned();
        if query != self.filter.query.trim() {
            self.filter.query = query;
            self.refresh();
            changed = true;
        }
        let done: Vec<_> = std::mem::take(&mut *self.loads.lock().unwrap_or_else(PoisonError::into_inner));
        for (device, out) in done {
            self.polling = false;
            if self.device.as_deref() != Some(device.as_str()) {
                continue;
            }
            changed = true;
            match out.and_then(|v| self.feed.absorb(&v)) {
                Ok(()) => self.status = None,
                Err(e) => {
                    // A cursor of an older log: start again from what the new log holds.
                    if e.contains("cursor") {
                        self.feed = Feed::default();
                    }
                    self.status = Some(format!("Can't read SDK events: {}", e.lines().next().unwrap_or(&e)));
                }
            }
            self.refresh();
        }
        if self.auto && reading && !self.polling && self.device.is_some() {
            self.start(call, waker);
        }
        changed
    }
}

fn live(s: &mut State) -> &mut LiveSource {
    &mut s.debug.recordings.finds.live
}

/// What the Events pane shows: the playing recording unless picked otherwise, and with none, the
/// selected device's SDK events.
pub fn source(s: &State) -> Source {
    let l = &s.debug.recordings.finds.live;
    if s.player.shown().is_some() {
        l.choice.unwrap_or(Source::Recording)
    } else if s.selected.is_some() || !l.feed.entries.is_empty() {
        Source::Live
    } else {
        Source::Recording
    }
}

/// The time of day an event happened, in UTC.
pub fn clock(ms: i64) -> String {
    let day = ms.div_euclid(1000).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}.{:03}", day / 3600, day / 60 % 60, day % 60, ms.rem_euclid(1000))
}

fn row_tone(r: &Row) -> Tone {
    match r.kind.as_str() {
        "crash" => Tone::Crash,
        "anr" | "handled_exception" => Tone::Failed,
        _ => Tone::Plain,
    }
}

pub fn row_key(i: usize) -> String {
    format!("sdk-row-{i}")
}

fn gap_label(n: u64) -> String {
    format!("{n} event{} dropped here: the log let them go before they were read", if n == 1 { "" } else { "s" })
}

fn entry_el(e: &Entry, key: String, t: Theme) -> El {
    let line = row().key(key).w_full().h(ROW_H).px(6.0).gap(8.0).center_y().radius(radius::SM);
    match e {
        Entry::Gap(n) => line
            .role("note")
            .label(gap_label(*n))
            .fill(t.hover)
            .child(text(gap_label(*n)).font(type_::MONO_CAPTION).color(tok::accent(2, true)).truncate().grow(1.0).min_w(0.0)),
        Entry::Event(r) => {
            let color = if row_tone(r) == Tone::Plain { t.text_secondary } else { tone_color(row_tone(r)) };
            line.role("listitem")
                .label(format!("{} {}", r.kind, r.summary()))
                .child(text(r.timestamp().map(clock).unwrap_or_default()).font(type_::MONO_CAPTION).color(t.text_secondary).min_w(88.0))
                .child(text(r.kind.clone()).font(type_::MONO_CAPTION).color(color).min_w(112.0))
                .child(text(r.summary()).font(type_::MONO_CAPTION).color(t.text).truncate().grow(1.0).min_w(0.0))
                .child(text(r.bundle_id.clone()).font(type_::MONO_CAPTION).color(t.text_secondary))
        }
    }
}

fn chip(key: String, label: &str, on: bool, t: Theme, press: impl Fn(&mut State) + 'static) -> El {
    row()
        .key(key)
        .role("button")
        .label(label.to_owned())
        .checked(on)
        .h(22.0)
        .px(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { tok::accent(0, true) } else { t.control_off })
        .hover(t.hover)
        .on_press(press)
        .child(text(label.to_owned()).font(type_::MONO_CAPTION).color(t.text))
}

/// The source switch of a pane that has a recording playing too, and the name of the source.
pub fn source_bar(s: &State, t: Theme) -> El {
    let now = source(s);
    let name = if now == Source::Live { "Live SDK events" } else { "Recording" };
    let mut bar = row()
        .key("events-source-bar")
        .w_full()
        .gap(6.0)
        .center_y()
        .child(text(name.to_owned()).key("events-source").font(type_::LABEL).color(t.text_secondary).grow(1.0));
    if s.player.shown().is_some() {
        for (src, label) in [(Source::Recording, "Recording"), (Source::Live, "Live")] {
            bar = bar.child(chip(format!("events-source-{}", label.to_lowercase()), label, now == src, t, move |s: &mut State| {
                live(s).choice = Some(src);
            }));
        }
    }
    bar
}

/// The live list: search, filters, count and export, then the rows or why there are none.
pub fn list_el(s: &State, t: Theme) -> El {
    let l = &s.debug.recordings.finds.live;
    let mut c = col().key("sdk-pane").w_full().h_full().gap(6.0);
    let field = rune::text_input(&l.search, type_::MONO_CAPTION)
        .key("sdk-search")
        .label("Search the SDK events")
        .placeholder("Search kind, bundle and event", t.text_secondary)
        .single_line()
        .color(t.text)
        .w_full()
        .h(24.0)
        .px(4.0)
        .radius(radius::SM)
        .fill(t.control_off)
        .on_edit(|s: &mut State| &mut s.debug.recordings.finds.live.search);
    c = c.child(field);
    let mut kinds = row().key("sdk-kinds").w_full().gap(4.0).wrap();
    for kind in KINDS {
        kinds = kinds.child(chip(format!("sdk-kind-{kind}"), kind, l.filter.kinds.contains(kind), t, move |s: &mut State| {
            let l = live(s);
            l.filter.toggle_kind(kind);
            l.refresh();
        }));
    }
    c = c.child(kinds);
    let bundles = l.feed.bundles();
    if bundles.len() > 1 {
        let mut b = row().key("sdk-bundles").w_full().gap(4.0).wrap().child(chip(
            "sdk-bundle-all".into(),
            "All apps",
            l.filter.bundle.is_none(),
            t,
            |s: &mut State| {
                let l = live(s);
                l.filter.bundle = None;
                l.refresh();
            },
        ));
        for id in bundles {
            let owned = id.to_owned();
            b = b.child(chip(format!("sdk-bundle-{id}"), id, l.filter.bundle.as_deref() == Some(id), t, move |s: &mut State| {
                let l = live(s);
                l.filter.bundle = Some(owned.clone());
                l.refresh();
            }));
        }
        c = c.child(b);
    }
    let events = l.feed.entries.iter().filter(|e| matches!(e, Entry::Event(_))).count();
    let shown = l.view.iter().filter(|&&i| matches!(l.feed.entries.get(i), Some(Entry::Event(_)))).count();
    let mut head = row().w_full().gap(8.0).center_y().child(
        text(if shown == events {
            format!("{events} SDK event{}", if events == 1 { "" } else { "s" })
        } else {
            format!("{shown} of {events} SDK events")
        })
        .key("sdk-count")
        .font(type_::LABEL)
        .color(t.text_secondary)
        .grow(1.0),
    );
    if !l.follow {
        head = head.child(
            text("Follow".to_owned())
                .key("sdk-follow")
                .role("button")
                .help("Stick to the newest event again")
                .font(type_::LABEL)
                .color(tok::accent(0, true))
                .px(6.0)
                .py(2.0)
                .radius(radius::SM)
                .fill(t.hover)
                .on_press(|s: &mut State| live(s).follow = true),
        );
    }
    head = head.child(
        text("Export".to_owned())
            .key("sdk-export")
            .role("button")
            .help("Copy the shown events as JSON lines")
            .font(type_::LABEL)
            .color(tok::accent(0, true))
            .px(6.0)
            .py(2.0)
            .radius(radius::SM)
            .fill(t.hover)
            .on_press(|s: &mut State, tx: &mut Tx| {
                let l = live(s);
                let lines = l.export();
                let n = lines.lines().count();
                tx.copy(lines);
                l.status = Some(format!("Copied {n} event{} as JSON lines", if n == 1 { "" } else { "s" }));
            }),
    );
    c = c.child(head);
    if let Some(status) = &l.status {
        c = c.child(text(status.clone()).key("sdk-status").font(type_::LABEL).color(t.text_secondary).wrap());
    }
    if l.feed.connected == Some(false) {
        let said = if events == 0 {
            "No SDK channel is connected on this device: install an app with the SDK, or launch it. Events show here as they come."
        } else {
            "The SDK channel disconnected: these are the events that came before. New ones show when it reconnects."
        };
        c = c.child(text(said.to_owned()).key("sdk-disconnected").font(type_::BODY).color(t.text_secondary).wrap());
    }
    if l.view.is_empty() {
        if l.feed.connected == Some(true) {
            let none = if l.filter.is_empty() { "The app hasn't sent an event yet" } else { "No SDK event matches the filters" };
            c = c.child(text(none.to_owned()).key("sdk-none").font(type_::BODY).color(t.text_secondary).wrap());
        } else if l.feed.connected.is_none() && l.device.is_some() {
            c = c.child(text("Reading the device's SDK events…".to_owned()).key("sdk-reading").font(type_::BODY).color(t.text_secondary));
        }
        return c;
    }
    let version = (l.generation, s.dark);
    let rows = col()
        .key("sdk-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            l.view.len(),
            ROW_H,
            |_: &State, i| Cow::Owned(row_key(i)),
            |s: &State, i| {
                let t = tok::theme(s.dark);
                let l = &s.debug.recordings.finds.live;
                let Some(e) = l.view.get(i).and_then(|&n| l.feed.entries.get(n)) else { return col() };
                entry_el(e, row_key(i), t)
            },
        )
        .virtual_rows_version(memo_hash(&version));
    c.child(col().key("sdk-scroll").w_full().grow(1.0).min_h(0.0).child(rows).scroll(ScrollSpec { stick_bottom: l.follow }).on_wheel(
        |s: &mut State, _: rune::WheelEvent, tx: &mut Tx| {
            // A scroll by hand: the list stops sticking to the newest row until Follow.
            live(s).follow = false;
            tx.request_poll();
            false
        },
    ))
}

/// A feed of the golden events of `crates/sim-core/testdata/sdk`, a gap among them (the scenes').
pub fn fixture_feed() -> Feed {
    let lines = [
        ("handled_exception", include_str!("../../../crates/sim-core/testdata/sdk/event-handled-exception.json")),
        ("notification_action", include_str!("../../../crates/sim-core/testdata/sdk/event-notification-action.json")),
        ("crash", include_str!("../../../crates/sim-core/testdata/sdk/event-crash.json")),
        ("anr", include_str!("../../../crates/sim-core/testdata/sdk/event-anr.json")),
        ("navigation", include_str!("../../../crates/sim-core/testdata/sdk/event-navigation.json")),
    ];
    let page = |from: usize, to: usize, dropped: u64| {
        let events: Vec<Value> = (from..to)
            .map(|i| {
                let (kind, line) = lines[i];
                json!({"bundle_id": "com.example.app", "kind": kind, "seq": i + 1, "event": serde_json::from_str::<Value>(line).unwrap_or(Value::Null)})
            })
            .collect();
        json!({"events": events, "cursor": format!("c{to}"), "dropped": dropped, "connected": true})
    };
    let mut feed = Feed::default();
    for p in [page(0, 3, 0), page(3, 5, 7)] {
        feed.absorb(&p).expect("a golden page");
    }
    feed
}
