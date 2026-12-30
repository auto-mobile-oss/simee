//! The question before a second Android device on a host without KVM (#4837): whether it starts with less memory. The window boots
//! an Android device through the API's `boot` with `lower_memory: ask`. The API decides whether there is anything to ask (never with
//! KVM, on macOS, or with the host's setting at `yes` or `no`) and answers with a `question` instead of a start; the window shows
//! its text and answers, and calls again with the one picked. Cancel and Escape start nothing.

use std::sync::{Arc, Mutex, PoisonError};

use rune::El;
use rune::tok::{self, type_};
use serde_json::{Value, json};
use sim_api::Session;

use crate::admission::Call;
use crate::{Action, State};

/// `lower_memory` of a boot nobody has answered for yet.
pub const ASK: &str = "ask";

/// One of the question's answers.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    /// The `lower_memory` that says it.
    pub value: String,
    /// "less memory, slower app starts".
    pub text: String,
}

/// A device that wasn't started, and what the API asks first.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub udid: String,
    pub text: String,
    pub answers: Vec<Answer>,
}

impl Question {
    /// The question in `boot`'s result, if it has one. One that can't be read is an error: nothing was started.
    fn read(udid: &str, r: &Value) -> Result<Option<Question>, String> {
        let Some(q) = r.get("question").filter(|q| !q.is_null()) else { return Ok(None) };
        let answer = |a: &Value| Some(Answer { value: a["lower_memory"].as_str()?.to_owned(), text: a["text"].as_str()?.to_owned() });
        let answers: Vec<Answer> = q["answers"].as_array().into_iter().flatten().filter_map(answer).collect();
        match q["text"].as_str() {
            Some(text) if !answers.is_empty() => Ok(Some(Question { udid: udid.to_owned(), text: text.to_owned(), answers })),
            _ => Err(format!("not started: boot asked something this window can't show: {q}")),
        }
    }
}

/// Where the boots' threads leave their questions.
pub type Inbox = Arc<Mutex<Vec<Question>>>;

/// The questions that wait for the user; the first is on screen.
#[derive(Default)]
pub struct Ui {
    pub inbox: Inbox,
    pub open: Vec<Question>,
}

/// Boots the AVD `udid` through the API, on the caller's thread. A question goes to `inbox` and nothing has started.
/// With audio: a person is watching this one (tools and farms boot silent). `gpu` is emu's renderer, where the settings name one.
pub fn boot(call: Call, udid: &str, lower_memory: &str, gpu: Option<&str>, inbox: &Inbox) -> Result<(), String> {
    let mut params = json!({"device": udid, "platform": "android", "audio": true, "lower_memory": lower_memory});
    if let Some(gpu) = gpu {
        params["gpu"] = json!(gpu);
    }
    let r = call(&mut Session::default(), "boot", &params)?;
    if let Some(q) = Question::read(udid, &r)? {
        inbox.lock().unwrap_or_else(PoisonError::into_inner).push(q);
    }
    Ok(())
}

/// Every poll, once the finished jobs are taken: shows the questions whose boot has ended, so that an answer can start another.
/// Returns whether the window should redraw.
pub fn poll(s: &mut State) -> bool {
    let landed: Vec<Question> = {
        let mut inbox = s.lower_memory.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        inbox.extract_if(.., |q| s.jobs.label(&q.udid).is_none()).collect()
    };
    let changed = !landed.is_empty();
    for q in landed {
        // Asked again (the tray's Boot): one question a device.
        s.lower_memory.open.retain(|o| o.udid != q.udid);
        s.lower_memory.open.push(q);
    }
    changed
}

/// An answer: boots the device with it.
fn answer(s: &mut State, value: &str) {
    if s.lower_memory.open.is_empty() {
        return;
    }
    let q = s.lower_memory.open.remove(0);
    s.status = None;
    s.actions.push(Action::BootAnswered(q.udid, value.to_owned()));
}

/// Cancel and Escape: the device stays shut down.
fn cancel(s: &mut State) {
    if s.lower_memory.open.is_empty() {
        return;
    }
    let q = s.lower_memory.open.remove(0);
    s.status = Some(format!("Boot canceled: {} was not started. The next boot asks again", s.device_name(&q.udid)));
}

/// `text` as a button has it, with a capital.
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// The question over the window. The answer that keeps what a device takes anyway (`no`) is the default.
pub fn view(s: &State) -> Option<El> {
    let q = s.lower_memory.open.first()?;
    let t = tok::theme(s.dark);
    let default = q.answers.iter().position(|a| a.value == "no");
    let answers = q.answers.iter().enumerate().map(|(i, a)| {
        let fill = if Some(i) == default { crate::host_look::dialog_accent(tok::accent(0, true)) } else { t.control_off };
        let value = a.value.clone();
        // One a line: both side by side are wider than the window can be.
        crate::palette::sheet_button(&format!("lower-memory-{}", a.value), &capitalized(&a.text), fill, t.text)
            .w_full()
            .justify_center()
            .on_press(move |s: &mut State| answer(s, &value))
    });
    let mut body = vec![rune::text(q.text.clone()).key("lower-memory-text").font(type_::BODY).color(t.text_secondary).wrap()];
    body.extend(crate::palette::dialog_buttons(answers.collect(), default));
    let buttons = vec![crate::palette::sheet_button("lower-memory-cancel", "Cancel", t.control_off, t.text).on_press(cancel)];
    let title = format!("Boot {}", s.device_name(&q.udid));
    Some(crate::palette::alert::<State>("lower-memory", title, body, buttons, None, cancel, t))
}

// ----- scenes -----------------------------------------------------------------------------------

/// The headless `lower-memory` scene: booting the shut-down Android tablet beside the running phone.
pub fn scene(s: &mut State) {
    crate::demo(s);
    s.selected = Some("pixel_tablet".into());
    let r = sim_core::lower_memory::question(&["pixel_9".into()], &["pixel_tablet".into()]);
    s.lower_memory.open.extend(Question::read("pixel_tablet", &r).ok().flatten());
}

pub static SCENES: &[crate::Scene] = &[("lower-memory", scene)];

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Key, KeyEvent, Runtime};
    use std::cell::RefCell;
    use std::time::{Duration, Instant};

    /// `boot`'s calls from every test, each on a device of its own.
    static CALLS: Mutex<Vec<Value>> = Mutex::new(Vec::new());

    fn record(p: &Value) {
        CALLS.lock().unwrap_or_else(PoisonError::into_inner).push(p.clone());
    }

    /// The `lower_memory` of each boot of `udid`, in order.
    fn boots(udid: &str) -> Vec<Value> {
        let calls = CALLS.lock().unwrap_or_else(PoisonError::into_inner);
        calls.iter().filter(|p| p["device"] == udid).map(|p| p["lower_memory"].clone()).collect()
    }

    /// The API on a host without KVM with another device running.
    fn asks(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        assert_eq!(method, "boot");
        record(p);
        let udid = p["device"].as_str().expect("a device").to_owned();
        Ok(if p["lower_memory"] == ASK { sim_core::lower_memory::question(&["pixel_9".into()], &[udid]) } else { json!({}) })
    }

    /// The API where nothing is to be asked: the setting at `yes`, KVM, macOS.
    fn starts(_: &mut Session, _: &str, p: &Value) -> Result<Value, String> {
        record(p);
        Ok(json!({"lower_memory": {"on": true, "why": "SIMEE_LOWER_MEMORY"}}))
    }

    fn admits(_: &mut Session, _: &str, _: &Value) -> Result<Value, String> {
        Ok(json!({"verdict": "admit"}))
    }

    /// The whole window with the live window's booter over `api`, and shut-down AVDs named `avds`.
    fn window(api: Call, avds: &[&str]) -> Runtime<State> {
        let mut s = crate::init();
        crate::demo(&mut s);
        let tablet = s.devices.iter().find(|d| d.udid == "pixel_tablet").cloned().expect("pixel_tablet");
        s.devices.extend(avds.iter().map(|avd| {
            let mut d = tablet.clone();
            (d.udid, d.name) = ((*avd).to_owned(), (*avd).to_owned());
            d
        }));
        s.offline_screen = false;
        s.admission = crate::admission::Gate::with_call(admits);
        s.booter = Some(crate::live_booter(Some(sim_android::Android::default()), api, s.lower_memory.inbox.clone()));
        let mut rt = Runtime::new(s, crate::admission::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.frame(0.0);
        rt
    }

    /// The Boot button's action for `udid`, and its job done.
    fn boot_button(rt: &mut Runtime<State>, udid: &str) {
        rt.state.actions.push(Action::Boot(udid.to_owned()));
        settle(rt);
    }

    fn settle(rt: &mut Runtime<State>) {
        let start = Instant::now();
        rt.frame(1.0 / 60.0);
        while rt.state.jobs.any() {
            assert!(start.elapsed() < Duration::from_secs(5), "the boot ended");
            std::thread::sleep(Duration::from_millis(2));
            rt.frame(1.0 / 60.0);
        }
        rt.frame(1.0 / 60.0);
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    fn shown(rt: &Runtime<State>, key: &str) -> Option<String> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text.clone())
    }

    #[test]
    fn a_second_device_shows_the_apis_question_and_each_answer_boots_with_it() {
        for (udid, value) in [("lm-yes", "yes"), ("lm-no", "no")] {
            let mut rt = window(asks, &[udid]);
            boot_button(&mut rt, udid);
            assert_eq!(boots(udid), [json!(ASK)], "asked, not started");
            let text = shown(&rt, "lower-memory-text").expect("the question");
            assert!(text.starts_with(&format!("pixel_9 runs already. Start {udid} with less memory?")), "{text}");
            let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
            for want in ["Less memory, slower app starts", "More memory, faster app starts", "Cancel"] {
                assert!(texts.iter().any(|t| t == want), "{want}: {texts:?}");
            }
            press(&mut rt, &format!("lower-memory-{value}"));
            assert_eq!(boots(udid), [json!(ASK), json!(value)]);
            assert!(rt.find("lower-memory-sheet").is_none(), "answered");
        }
    }

    #[test]
    fn closing_the_question_starts_nothing_and_the_next_boot_asks_again() {
        let udid = "lm-closed";
        let mut rt = window(asks, &[udid]);
        boot_button(&mut rt, udid);
        press(&mut rt, "lower-memory-cancel");
        assert!(rt.find("lower-memory-sheet").is_none());
        assert!(rt.state.status.as_deref().is_some_and(|m| m.contains("lm-closed was not started")), "{:?}", rt.state.status);
        boot_button(&mut rt, udid);
        assert!(rt.find("lower-memory-sheet").is_some(), "asked again");
        rt.key(KeyEvent::from(Key::Escape));
        settle(&mut rt);
        assert!(rt.find("lower-memory-sheet").is_none());
        assert_eq!(boots(udid), [json!(ASK), json!(ASK)], "no start");
    }

    #[test]
    fn where_the_api_asks_nothing_the_device_just_boots() {
        let udid = "lm-setting";
        let mut rt = window(starts, &[udid]);
        boot_button(&mut rt, udid);
        assert!(rt.find("lower-memory-sheet").is_none() && rt.state.lower_memory.open.is_empty());
        assert_eq!(boots(udid), [json!(ASK)], "one call, which started it");
    }

    #[test]
    fn two_devices_questions_are_shown_one_after_the_other() {
        let mut rt = window(asks, &["lm-first", "lm-second"]);
        boot_button(&mut rt, "lm-first");
        boot_button(&mut rt, "lm-second");
        // Asked for again from the tray while its question is up.
        boot_button(&mut rt, "lm-second");
        assert_eq!(rt.state.lower_memory.open.len(), 2);
        press(&mut rt, "lower-memory-yes");
        assert_eq!((boots("lm-first").last(), boots("lm-second").last()), (Some(&json!("yes")), Some(&json!(ASK))));
        press(&mut rt, "lower-memory-no");
        assert_eq!(boots("lm-second").last(), Some(&json!("no")));
        assert!(rt.find("lower-memory-sheet").is_none());
    }

    #[test]
    fn a_boot_names_the_renderer_only_when_set_and_a_question_it_cannot_read_is_an_error() {
        thread_local!(static GIVEN: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) });
        fn api(_: &mut Session, _: &str, p: &Value) -> Result<Value, String> {
            GIVEN.with(|g| g.borrow_mut().push(p.clone()));
            Ok(json!({"question": if p["device"] == "odd" { json!({"text": "?", "answers": []}) } else { Value::Null }}))
        }
        let inbox = Inbox::default();
        assert_eq!(boot(api, "a", ASK, Some("metal"), &inbox), Ok(()));
        assert_eq!(boot(api, "a", "no", None, &inbox), Ok(()));
        assert!(boot(api, "odd", ASK, None, &inbox).expect_err("nothing started").contains("not started"));
        assert!(inbox.lock().expect("inbox").is_empty());
        let given = GIVEN.with(|g| g.borrow().clone());
        assert_eq!(given[0], json!({"device": "a", "platform": "android", "audio": true, "lower_memory": "ask", "gpu": "metal"}));
        assert_eq!(given[1], json!({"device": "a", "platform": "android", "audio": true, "lower_memory": "no"}));
    }
}
