//! `media_session` on Android (#2520): the media sessions apps have open, a wait for one to report a
//! playback state, and a transport key sent as a headset sends it. The dump's reading and what a key
//! did are `sim_core::media_session`'s, ported from AutoMobile. Two backends (#2428) run the same
//! commands: native over simee's own adb client, stock through the `adb` binary. The streams'
//! volumes are `audio_volume`'s.

use std::time::Duration;

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::media_session::{self as media, DispatchKey, Dump, Identity, PlaybackState};
use sim_core::platform::Platform;

use crate::android_fault::Shell;
use crate::params::str_param;

const POLL_MS: u64 = 200;
/// How long the session a key went to gets to report a new state (AutoMobile's).
const SETTLE_MS: u64 = 2000;
const WAIT_MS: u64 = 10_000;
const MAX_WAIT_MS: u64 = 600_000;

#[derive(Debug, PartialEq)]
pub(crate) enum Request<'a> {
    Get { package: Option<&'a str>, wait: Option<(PlaybackState, u64)> },
    Send { package: Option<&'a str>, key: DispatchKey },
}

pub(crate) fn parse(p: &Value) -> Result<Request<'_>, String> {
    let package = str_param(p, "bundle_id").map(sim_core::background_work::package_arg).transpose()?;
    let state = str_param(p, "state").map(state_named).transpose()?;
    let timeout = match p.get("timeout_ms").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(
            v.as_u64()
                .filter(|n| (1..=MAX_WAIT_MS).contains(n))
                .ok_or_else(|| format!("`timeout_ms` is 1 to {MAX_WAIT_MS} milliseconds, not {v}"))?,
        ),
    };
    let action = str_param(p, "action").unwrap_or("get");
    if action == "get" {
        if timeout.is_some() && state.is_none() {
            return Err("`timeout_ms` goes with `state`: how long to wait for it".into());
        }
        return Ok(Request::Get { package, wait: state.map(|s| (s, timeout.unwrap_or(WAIT_MS))) });
    }
    let key = DispatchKey::ALL.into_iter().find(|k| k.name() == action).ok_or_else(|| {
        let keys: Vec<&str> = DispatchKey::ALL.iter().map(|k| k.name()).collect();
        format!("`action` is get, or a key to send ({}), not `{action}`", keys.join(", "))
    })?;
    if state.is_some() || timeout.is_some() {
        return Err("`state` and `timeout_ms` go with action get: a key's answer says the state it led to".into());
    }
    Ok(Request::Send { package, key })
}

fn state_named(name: &str) -> Result<PlaybackState, String> {
    media::PlaybackState::named(name).ok_or_else(|| {
        let names: Vec<String> = PlaybackState::known().map(|s| text(&json!(s))).collect();
        format!("`state` is one of {}, not `{name}`", names.join(", "))
    })
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let req = parse(p)?;
    let run = |sh: &dyn Shell| {
        let started = std::time::Instant::now();
        let mut clock =
            (|| u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX), |ms| std::thread::sleep(Duration::from_millis(ms)));
        answer(sh, &req, &mut clock.0, &mut clock.1)
    };
    crate::backend::run(
        "media_session",
        Platform::Android,
        p,
        &mut (),
        |_| d.api_level(android),
        (|_: &mut ()| d.adb_native(), |_: &mut (), adb| run(&adb)),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb| run(&adb)),
    )
}

fn answer(sh: &dyn Shell, req: &Request<'_>, now: &mut dyn FnMut() -> u64, sleep: &mut dyn FnMut(u64)) -> Result<Value, String> {
    match *req {
        Request::Get { package, wait: None } => Ok(shown(&dump(sh)?, package)),
        Request::Get { package, wait: Some((state, limit)) } => loop {
            let read = dump(sh)?;
            let mut out = shown(&read, package);
            let matched = read.sessions.iter().any(|s| s.state == state && package.is_none_or(|p| s.identity.package == p));
            let waited = now();
            if matched || waited >= limit {
                out["matched"] = json!(matched);
                out["waited_ms"] = json!(waited);
                return Ok(out);
            }
            sleep(POLL_MS.min(limit - waited));
        },
        Request::Send { package, key } => {
            let first = dump(sh)?;
            let target = first.media_button_session.clone();
            if let Some(package) = package.filter(|p| target.as_ref().is_none_or(|t| t.package != *p)) {
                let goes_to = target.as_ref().map_or_else(|| "no session".to_owned(), |t| format!("{}'s `{}`", t.package, t.tag));
                return Err(format!(
                    "media keys go to {goes_to} now, not to {package}: start playback in {package}, or leave out `bundle_id`. Nothing was sent"
                ));
            }
            let previous = target.as_ref().and_then(|t| first.find(t)).map(|s| s.state);
            send(sh, key)?;
            let end = now() + SETTLE_MS;
            let (after, handled_by) = loop {
                let read = dump(sh)?;
                let by: Option<Identity> = target.clone().or_else(|| read.media_button_session.clone());
                let state = by.as_ref().and_then(|t| read.find(t)).map(|s| s.state);
                if state.is_some() && state != previous || now() >= end {
                    break (read, by);
                }
                sleep(POLL_MS);
            };
            let mut out = shown(&after, None);
            if let (Value::Object(out), Value::Object(did)) =
                (&mut out, json!(media::dispatch_outcome(key, handled_by.as_ref(), previous, &after)))
            {
                out.extend(did);
            }
            Ok(out)
        }
    }
}

fn shown(d: &Dump, package: Option<&str>) -> Value {
    let sessions: Vec<_> = d.sessions.iter().filter(|s| package.is_none_or(|p| s.identity.package == p)).collect();
    json!({"sessions": sessions, "media_button_session": d.media_button_session})
}

fn dump(sh: &dyn Shell) -> Result<Dump, String> {
    let (out, code) = sh.run(&argv("dumpsys media_session"))?;
    if code != Some(0) || !out.contains("MEDIA SESSION SERVICE") {
        return Err(format!("`dumpsys media_session` didn't answer: {}", out.trim().chars().take(200).collect::<String>()));
    }
    Ok(media::parse(&out))
}

/// `cmd media_session` from Android 11, the `media` tool before it.
fn send(sh: &dyn Shell, key: DispatchKey) -> Result<(), String> {
    for tool in ["cmd media_session", "media"] {
        let line = format!("{tool} dispatch {}", key.name());
        let (out, code) = sh.run(&argv(&line))?;
        if media::command_unavailable(&out) || code == Some(127) {
            continue;
        }
        if code == Some(0) && !out.contains("Error:") {
            return Ok(());
        }
        return Err(format!("`{line}` failed: {}", out.trim()));
    }
    Err("this device has neither `cmd media_session` nor the `media` tool, so no media key can be sent".into())
}

fn argv(line: &str) -> Vec<String> {
    line.split(' ').map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    const PLAYING: &str = include_str!("../../sim-core/testdata/media_session/dumpsys-media-session-playing-phone-api34.txt");
    const PAUSED: &str = include_str!("../../sim-core/testdata/media_session/dumpsys-media-session-paused-phone-api34.txt");
    const IDLE: &str = include_str!("../../sim-core/testdata/media_session/dumpsys-media-session-idle-phone-api34.txt");

    /// A player that pauses and plays, a moment after its key.
    struct Player {
        dump: Cell<&'static str>,
        next: Cell<Option<(u8, &'static str)>>,
        old: bool,
        sent: RefCell<Vec<String>>,
    }

    impl Player {
        fn new(dump: &'static str) -> Player {
            Player { dump: Cell::new(dump), next: Cell::new(None), old: false, sent: RefCell::default() }
        }
        fn ask(&self, p: Value) -> Result<Value, String> {
            let time = Cell::new(0);
            answer(self, &parse(&p)?, &mut || time.get(), &mut |ms| time.set(time.get() + ms))
        }
    }

    impl Shell for Player {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            let line = argv.join(" ");
            if line == "dumpsys media_session" {
                match self.next.get() {
                    Some((0, dump)) => {
                        self.dump.set(dump);
                        self.next.set(None);
                    }
                    Some((n, dump)) => self.next.set(Some((n - 1, dump))),
                    None => {}
                }
                return Ok((self.dump.get().to_owned(), Some(0)));
            }
            self.sent.borrow_mut().push(line.clone());
            if self.old && line.starts_with("cmd") {
                return Ok(("cmd: Can't find service: media_session\n".into(), Some(20)));
            }
            match line.rsplit(' ').next() {
                Some("pause") => self.next.set(Some((2, keyed(PAUSED)))),
                Some("play") => self.next.set(Some((2, keyed(PLAYING)))),
                _ => {}
            }
            Ok((String::new(), Some(0)))
        }
    }

    const PLAYER: &str = "dev.jasonpearson.automobile.tvfixture";

    /// The captures come from a player media keys don't reach; in these it is the media button session.
    fn keyed(dump: &str) -> &'static str {
        let line = format!("Media button session is {PLAYER}/AutoMobileTvFixture (userId=0)");
        dump.replace("Media button session is null", &line).leak()
    }

    fn player(v: &Value) -> &Value {
        let sessions = v["sessions"].as_array().expect("sessions");
        sessions.iter().find(|s| s["package"] == PLAYER).unwrap_or_else(|| panic!("no player: {v}"))
    }

    #[test]
    fn sessions_are_listed_and_filtered_by_app() {
        let v = Player::new(keyed(PLAYING)).ask(json!({})).expect("reads");
        let s = player(&v);
        assert_eq!((s["state"].as_str(), s["is_media_button_session"].as_bool()), (Some("playing"), Some(true)), "{v}");
        assert_eq!(v["media_button_session"]["package"], PLAYER);
        let v = Player::new(PLAYING).ask(json!({})).expect("reads");
        assert_eq!((player(&v)["is_media_button_session"].as_bool(), &v["media_button_session"]), (Some(false), &Value::Null), "{v}");
        let v = Player::new(PLAYING).ask(json!({"bundle_id": "org.other"})).expect("reads");
        assert_eq!(v["sessions"], json!([]));
    }

    #[test]
    fn a_wait_ends_when_a_session_reports_the_state_or_says_it_did_not() {
        let p = Player::new(PLAYING);
        p.next.set(Some((3, PAUSED)));
        let v = p.ask(json!({"state": "paused"})).expect("waits");
        assert_eq!((v["matched"].as_bool(), v["waited_ms"].as_u64()), (Some(true), Some(600)), "{v}");
        let v = Player::new(PLAYING).ask(json!({"state": "paused", "timeout_ms": 500})).expect("waits");
        assert_eq!((v["matched"].as_bool(), v["waited_ms"].as_u64()), (Some(false), Some(500)), "{v}");
        let v = Player::new(PLAYING).ask(json!({"state": "playing", "bundle_id": "org.other", "timeout_ms": 1})).expect("waits");
        assert_eq!(v["matched"], false, "another app's session isn't this one's");
    }

    #[test]
    fn a_key_says_which_session_took_it_and_how_to_undo_it() {
        for old in [false, true] {
            let p = Player { old, ..Player::new(keyed(PLAYING)) };
            let v = p.ask(json!({"action": "pause", "bundle_id": PLAYER})).expect("sent");
            assert_eq!(
                (v["previous_state"].as_str(), v["state"].as_str(), v["state_changed"].as_bool(), v["restore"].as_str()),
                (Some("playing"), Some("paused"), Some(true), Some("play")),
                "{v}"
            );
            assert_eq!((v["handled_by"]["package"].clone(), v["key"].as_str()), (json!(PLAYER), Some("pause")));
            let sent = p.sent.borrow();
            assert_eq!(
                sent.last().map(String::as_str),
                Some(if old { "media dispatch pause" } else { "cmd media_session dispatch pause" })
            );
        }
        let v = Player::new(PLAYING).ask(json!({"action": "next"})).expect("sent");
        assert_eq!((v["state_changed"].as_bool(), v.get("restore")), (Some(false), None), "a track change has no undo: {v}");
        let v = Player::new(IDLE).ask(json!({"action": "play"})).expect("sent");
        assert_eq!(v["state_changed"], false, "{v}");
    }

    #[test]
    fn a_key_for_an_app_that_would_not_get_it_is_not_sent() {
        for dump in [PLAYING, IDLE] {
            let p = Player::new(dump);
            let e = p.ask(json!({"action": "pause", "bundle_id": "org.other"})).expect_err("another app's");
            assert!(e.contains("Nothing was sent"), "{e}");
            assert!(p.sent.borrow().is_empty());
        }
    }

    #[test]
    fn a_request_is_checked_before_the_device() {
        for (p, says) in [
            (json!({"action": "louder"}), "fast-forward"),
            (json!({"state": "loud"}), "buffering"),
            (json!({"timeout_ms": 5}), "goes with `state`"),
            (json!({"state": "playing", "timeout_ms": 0}), "1 to"),
            (json!({"action": "play", "state": "playing"}), "action get"),
            (json!({"bundle_id": "a; reboot"}), "a; reboot"),
        ] {
            let e = parse(&p).expect_err(says);
            assert!(e.contains(says), "{p}: {e}");
        }
        let broken = Player::new("Can't find service: media_session");
        assert!(broken.ask(json!({})).expect_err("no service").contains("didn't answer"));
    }
}
