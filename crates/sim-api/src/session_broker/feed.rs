//! `session_watch` (#5461): the sessions' lifecycle as a feed, a long poll by cursor over the store
//! (`sim_core::broker::session_feed`), beside `failures_watch` and `perf_watch`. [`super::Store::update`]
//! notes an event with the change that is one, so the two are never apart and a restart loses none.
//! While somebody watches, the devices of open sessions are looked at every 2 s: nothing else would find
//! that one exited before the session's next call ([`super::after_failed`]).

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::broker::receipt::DEFAULT_RETENTION_DAYS;
use sim_core::broker::session_feed::{Cursor, Noted};

use super::{DAY_MS, Methods, Record, State, Store, fail, gone, host, list_for, no_session, unix_now_ms};
use crate::params::{opt_whole, str_param};

/// The longest one call waits, as for the other feeds.
const MAX_WAIT: Duration = crate::ios_logs::WATCH_MAX_WAIT;
/// How often a waiting call looks whether the store changed.
const POLL: Duration = Duration::from_millis(250);
/// How often the open sessions' devices are looked at.
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// The most events one answer holds; a full answer says `more`.
const MAX_EVENTS: usize = 500;

/// When this process last looked at the devices.
static LOOKED: Mutex<Option<Instant>> = Mutex::new(None);

pub(super) fn call(t: &mut dyn Methods, store: &Store, p: &Value) -> Result<Value, String> {
    watch(t, store, p, &mut || {
        let mut looked = LOOKED.lock().unwrap_or_else(|e| e.into_inner());
        let due = looked.is_none_or(|at| at.elapsed() >= LOOK_EVERY);
        if due {
            *looked = Some(Instant::now());
        }
        due
    })
}

/// [`call`], which looks at the devices when `due` says so.
pub(super) fn watch(t: &mut dyn Methods, store: &Store, p: &Value, due: &mut dyn FnMut() -> bool) -> Result<Value, String> {
    let cursor = str_param(p, "cursor").map(Cursor::parse).transpose()?;
    let session = str_param(p, "session");
    let deadline = Instant::now() + Duration::from_millis(opt_whole(p, "wait_ms")?.unwrap_or(0)).min(MAX_WAIT);
    let keep_ms = u64::from(DEFAULT_RETENTION_DAYS) * DAY_MS;
    let mut read = None;
    loop {
        if due() {
            look(t, store);
        }
        // Before the store: what changes while it is read is read again.
        let stamp = store.stamp();
        let at = Instant::now();
        let last = at >= deadline || crate::progress::call_canceled();
        if read != Some(stamp) || last {
            read = Some(stamp);
            let records = store.read()?;
            if let Some(session) = session.filter(|s| !records.iter().any(|r| r.session == *s)) {
                return Err(no_session(session));
            }
            let newest = records.iter().flat_map(|r| &r.log).map(|e| e.seq).max().unwrap_or(0);
            let now = unix_now_ms();
            let Some(from) = cursor else {
                // Where the feed stands: `sessions` has the past.
                return Ok(json!({"cursor": Cursor::at(newest, now).encode(), "events": []}));
            };
            let missed = from.missed(newest, now, keep_ms);
            // One from before the clock was set back would wait for it.
            let from = if missed && from.0 > now { Cursor(0) } else { from };
            let asked = records.iter().filter(|r| session.is_none_or(|s| r.session == s));
            let page = from.page(asked.flat_map(|r| r.log.iter().map(move |e| (*e, r))), MAX_EVENTS, newest, now);
            if missed || last || !page.events.is_empty() {
                let mut out = json!({
                    "cursor": page.cursor.encode(),
                    "events": page.events.iter().map(|(e, r)| event_json(e, r)).collect::<Vec<_>>(),
                });
                if page.more {
                    out["more"] = json!(true);
                }
                if missed {
                    out["missed_possible"] = json!(true);
                }
                return Ok(out);
            }
        }
        std::thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
    }
}

fn event_json(e: &Noted, r: &Record) -> Value {
    use sim_core::broker::session_feed::Kind;
    let mut out = json!({
        "event": e.event, "at_ms": e.seq, "session": r.session, "device": r.device, "platform": r.platform,
        "owner": r.receipt.owner.as_ref().unwrap_or(&r.owner),
    });
    if let Some(label) = &r.receipt.label {
        out["label"] = json!(label);
    }
    if !matches!(e.event, Kind::Opened | Kind::Recovered) {
        out["reason"] = json!(r.close_reason);
        for key in ["clean", "reset_reason"] {
            if let Some(value) = r.end.as_ref().and_then(|end| end.get(key)) {
                out[key] = value.clone();
            }
        }
    }
    out
}

/// Fails the open sessions whose device is gone. What is due for release is the scans' to release: a
/// reset would hold this call for minutes.
pub(super) fn look(t: &mut dyn Methods, store: &Store) {
    let Ok(records) = store.read() else { return };
    let open: Vec<&Record> = records.iter().filter(|r| r.state == State::Open && r.remote.is_none()).collect();
    if open.is_empty() {
        return;
    }
    let Ok(listed) = list_for(t, &open) else { return };
    for r in open.into_iter().filter(|r| gone(store, r, &listed)) {
        if let Err(e) = fail(t, store, &mut host::Configured::load(&store.state), &r.session, unix_now_ms()) {
            sim_core::serve_log::warn("sim_api", &format!("simee: ending session {}, whose device is gone: {e}", r.session));
        }
    }
}
