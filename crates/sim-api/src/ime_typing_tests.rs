use super::*;

const LATIN: &str = "com.android.inputmethod.latin/.LatinIME";

/// A device whose keyboards and profile change as asked, with a call that can fail.
struct Phone {
    current: Option<String>,
    enabled: Vec<String>,
    profile: String,
    field: String,
    fails: Option<&'static str>,
    /// Commits the editor drops by restarting, before one lands.
    restarts: usize,
    /// What the field makes of text, when CtrlProxy can read it.
    takes: Option<fn(&str) -> String>,
    /// What its state directory holds.
    record: Option<Before>,
    did: Vec<String>,
}

impl Phone {
    fn new() -> Phone {
        Phone {
            current: Some(LATIN.into()),
            enabled: vec![LATIN.into()],
            profile: "gboard".into(),
            field: "old".into(),
            fails: None,
            restarts: 0,
            takes: None,
            record: None,
            did: vec![],
        }
    }
    fn note(&mut self, what: String) -> Result<(), String> {
        let bad = self.fails.is_some_and(|f| what.starts_with(f));
        self.did.push(what.clone());
        if bad { Err(format!("{what} refused")) } else { Ok(()) }
    }
}

impl Keyboard for Phone {
    fn ime(&mut self, p: Value) -> Result<Value, String> {
        let (action, id) = (p["action"].as_str().expect("action"), p["id"].as_str().unwrap_or_default().to_owned());
        if action != "current" {
            self.note(format!("{action} {id}"))?;
        }
        match action {
            "enable" => self.enabled.push(id),
            "disable" => self.enabled.retain(|e| *e != id),
            "set" if self.enabled.contains(&id) => self.current = Some(id),
            "set" => return Err("not enabled".into()),
            "reset" => self.current = Some(LATIN.into()),
            _ => {}
        }
        Ok(json!({"current": self.current, "enabled": self.enabled}))
    }
    fn ask(&mut self, r: Request) -> Result<Map<String, Value>, String> {
        let f = &r.fields;
        let reply = match r.kind {
            "request_list_keyboard_profiles" => json!({"activeProfileId": self.profile, "profiles": [
                {"id": "gboard", "displayName": "Gboard", "version": 1, "evidenceStatus": "verified", "behavior": {"composeWords": true, "enterStrategy": "EDITOR_ACTION"}}]}),
            "request_set_keyboard_profile" => {
                let id = f["profileId"].as_str().expect("id").to_owned();
                self.note(format!("profile {id}"))?;
                json!({"previousProfileId": std::mem::replace(&mut self.profile, id)})
            }
            "request_commit_text" => {
                assert!(self.current.as_deref().is_some_and(is_ours), "typed through another keyboard");
                let (text, delivery) = (
                    f.get("text").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    f.get("delivery").and_then(Value::as_str).unwrap_or("commit").to_owned(),
                );
                self.note(format!("{delivery} {text} as {}", self.profile))?;
                if self.restarts > 0 {
                    self.restarts -= 1;
                    return Err(format!("CtrlProxy: Editor restarted its input connection during IME commit; {NONE_APPLIED}"));
                }
                if delivery == "clearField" {
                    self.field.clear()
                } else {
                    let took = self.takes.map_or(text.clone(), |f| f(&text));
                    self.field.push_str(&took);
                    if self.takes.is_some() {
                        return Ok(Map::from_iter([("insertedText".to_owned(), json!(took))]));
                    }
                }
                json!({})
            }
            other => return Err(format!("unexpected {other}")),
        };
        Ok(reply.as_object().expect("object").clone())
    }
    fn before(&mut self) -> Option<Before> {
        self.record.clone()
    }
    fn remember(&mut self, before: Option<&Before>) -> Result<(), String> {
        self.record = before.cloned();
        Ok(())
    }
    fn wait(&mut self, time: Duration) {
        self.did.push(format!("wait {}", time.as_millis()));
    }
}

fn typed(d: &mut Phone, mut p: Value, clear: bool) -> Result<Value, String> {
    if p.get("mode").is_none() {
        p["mode"] = json!("ime");
    }
    let text = p["text"].as_str().expect("text").to_owned();
    let how = ImeTyping::parse(&p, &text)?.expect("an input method's mode");
    type_text(d, how, &text, clear)
}

#[test]
fn text_is_committed_and_the_users_keyboard_comes_back() {
    let mut d = Phone::new();
    let v = typed(&mut d, json!({"text": "héllo 日本 👍", "keyboard_profile": "samsung"}), true).expect("types");
    assert_eq!(v, json!({"mode": "ime", "keyboard_profile": "samsung"}));
    assert_eq!((d.field.as_str(), d.current.as_deref(), d.profile.as_str()), ("héllo 日本 👍", Some(LATIN), "gboard"));
    assert_eq!(d.enabled, [LATIN]);
    let mut want = vec![
        format!("enable {IME}"),
        format!("set {IME}"),
        "profile samsung".into(),
        "clearField  as samsung".into(),
        "commit héllo 日本 👍 as samsung".into(),
        "profile gboard".into(),
        format!("set {LATIN}"),
        format!("disable {IME}"),
    ];
    assert_eq!(d.did, want);

    let mut d = Phone { current: Some(IME.into()), enabled: vec![LATIN.into(), IME.into()], ..Phone::new() };
    let v = typed(&mut d, json!({"text": "hi", "mode": "ime_keys"}), false).expect("types");
    assert_eq!(v, json!({"mode": "ime_keys", "keyboard_profile": "gboard"}));
    want = vec!["keyEvents hi as gboard".into()];
    assert_eq!(d.did, want, "nothing to switch or put back");
}

#[test]
fn a_failure_still_puts_everything_back_and_says_what_it_could_not() {
    let mut d = Phone { fails: Some("commit"), ..Phone::new() };
    let e = typed(&mut d, json!({"text": "hi", "keyboard_profile": "samsung"}), false).expect_err("refused");
    assert!(e.contains("may hold part") && !e.contains("put back"), "{e}");
    assert_eq!((d.current.as_deref(), d.profile.as_str(), d.enabled.len()), (Some(LATIN), "gboard", 1));

    let mut d = Phone { fails: Some("disable"), ..Phone::new() };
    let v = typed(&mut d, json!({"text": "hi"}), false).expect("typed");
    assert!(v["warning"].as_str().is_some_and(|w| w.contains("wasn't put back")), "{v}");

    let mut d = Phone { fails: Some("enable"), ..Phone::new() };
    assert!(typed(&mut d, json!({"text": "hi"}), false).is_err());
    assert_eq!(d.field, "old");
}

#[test]
fn a_request_that_cannot_be_typed_is_refused() {
    let parse = |p: Value| ImeTyping::parse(&p, p["text"].as_str().unwrap_or_default()).map(|t| t.is_some());
    assert_eq!(parse(json!({"text": "a"})), Ok(false));
    assert_eq!(parse(json!({"text": "a", "mode": "keys"})), Ok(false));
    for (p, says) in [
        (json!({"text": "a", "keyboard_profile": "gboard"}), "goes with mode ime"),
        (json!({"text": "é", "mode": "ime_keys"}), "printable ASCII"),
        (json!({"text": "a", "mode": "ime_keys", "keyboard_profile": "gboard"}), "not ime_keys"),
        (json!({"text": "", "mode": "ime"}), "isn't empty"),
    ] {
        let e = parse(p).expect_err(says);
        assert!(e.contains(says), "{e}");
    }
}

#[test]
fn profiles_are_listed_and_one_is_set() {
    let mut d = Phone::new();
    let v = profiles(&mut d, None).expect("lists");
    assert_eq!(
        (v["active"].as_str(), v["profiles"][0]["name"].as_str(), v["profiles"][0]["behavior"]["compose_words"].as_bool()),
        (Some("gboard"), Some("Gboard"), Some(true)),
        "{v}"
    );
    let v = profiles(&mut d, Some("direct")).expect("sets");
    assert_eq!((v["active"].as_str(), v["previous"].as_str()), (Some("direct"), Some("gboard")), "{v}");
}

/// #5115: only the failure that says nothing landed is sent again, twice at most.
#[test]
fn a_commit_that_landed_nowhere_is_sent_again() {
    let mut d = Phone { restarts: 2, ..Phone::new() };
    typed(&mut d, json!({"text": "hi"}), false).expect("types");
    assert_eq!(d.field, "oldhi");
    assert_eq!(d.did[2..7], ["commit hi as gboard", "wait 100", "commit hi as gboard", "wait 200", "commit hi as gboard"]);

    let mut d = Phone { restarts: 3, ..Phone::new() };
    let e = typed(&mut d, json!({"text": "hi"}), false).expect_err("gives up");
    assert!(e.contains(NONE_APPLIED) && !e.contains("may hold part"), "{e}");
    assert_eq!((d.field.as_str(), d.current.as_deref()), ("old", Some(LATIN)));

    let mut d = Phone { fails: Some("commit"), ..Phone::new() };
    typed(&mut d, json!({"text": "hi"}), false).expect_err("refused");
    assert_eq!(d.did.iter().filter(|w| w.starts_with("commit")).count(), 1, "another failure may have typed some of it");
}

/// #5114
#[test]
fn text_the_field_did_not_take_is_an_error_and_formatting_is_not() {
    let mut d = Phone { takes: Some(|t| t.chars().take(4).collect()), ..Phone::new() };
    let e = typed(&mut d, json!({"text": "123456"}), false).expect_err("cut");
    assert!(e.contains("of 6 characters") && e.contains("\"1234\""), "{e}");
    assert_eq!(d.current.as_deref(), Some(LATIN), "the keyboard is back all the same");

    let mut d = Phone { takes: Some(|_| "(512) 555-0142".into()), ..Phone::new() };
    let v = typed(&mut d, json!({"text": "5125550142"}), false).expect("formatted");
    assert_eq!(v["inserted"], "(512) 555-0142");
    let mut d = Phone { takes: Some(str::to_owned), ..Phone::new() };
    assert!(typed(&mut d, json!({"text": "hi"}), false).expect("types").get("inserted").is_none());

    let judged = |sent: &str, got: &str, consumed: bool| {
        let reply = json!({"insertedText": got, "editorConsumed": consumed});
        inserted(sent, reply.as_object().expect("object")).map(|r| r.is_ok())
    };
    for (sent, got, want) in [
        ("hi\n", "hi", None),
        ("stra\u{df}e", "STRASSE", Some(true)),
        ("e\u{301}t\u{e9}", "\u{e9}t\u{e9}", Some(true)),
        ("**bold**", "bold", Some(true)),
        ("**", "", Some(true)),
        ("12", "\u{661}\u{662}", Some(true)),
        ("!!", "", Some(false)),
        ("hi \u{1f44d}", "hi ", Some(false)),
        ("hi", "", Some(false)),
        ("ab", "ba", Some(false)),
        ("sent\n", "", None),
        ("1. Milk\n2. Eggs", "Milk\nEggs", Some(true)),
        ("- Milk", "\u{2022} Milk", Some(true)),
    ] {
        assert_eq!(judged(sent, got, false), want, "{sent:?} became {got:?}");
    }
    assert_eq!(judged("one\ntwo", "two", true), None, "the first line was sent");
    assert_eq!(judged("one\ntwo", "one", true), Some(false));
    assert_eq!(judged("one\ntwo", "", true), Some(false), "nothing came after the line it sent");
    // Punctuation that went is said: it may have been formatting, or the point of a price.
    let lost = |sent: &str, got: &str| {
        let reply = json!({"insertedText": got});
        inserted(sent, reply.as_object().expect("object")).expect("changed").expect("formatted").lost_marks
    };
    for (sent, got, want) in [
        ("1.5", "15", true),
        ("-5", "5", true),
        ("hello!!!", "hello", true),
        ("512-555-0142", "5125550142", true),
        ("1000", "1,000", false),
        ("**bold**", "bold", false),
        ("1. Milk", "Milk", false),
        ("a - b", "a  -  b", false),
    ] {
        assert_eq!(lost(sent, got), want, "{sent:?} became {got:?}");
    }
    let mut d = Phone { takes: Some(|t| t.replace('.', "")), ..Phone::new() };
    let v = typed(&mut d, json!({"text": "1.5"}), false).expect("types");
    assert!(v["inserted"] == "15" && v["warning"].as_str().is_some_and(|w| w.contains("punctuation")), "{v}");
    assert_eq!(inserted("hi", &Map::new()), None, "an older CtrlProxy doesn't say");
}

/// #5117: the call before was killed after it selected CtrlProxy's input method.
#[test]
fn a_call_cut_short_is_made_good_by_the_next() {
    let samsung = "com.samsung.android.honeyboard/.service.HoneyBoardService";
    let cut = Before { keyboard: Some(samsung.into()), enabled: false, back: false };
    let mut d = Phone {
        current: Some(IME.into()),
        enabled: vec![LATIN.into(), samsung.into(), IME.into()],
        record: Some(cut.clone()),
        ..Phone::new()
    };
    typed(&mut d, json!({"text": "hi"}), false).expect("types");
    assert_eq!((d.current.as_deref(), d.enabled.len(), &d.record), (Some(samsung), 2, &None));

    // The user chose another keyboard since: it stays, and only what the call enabled goes.
    let mut d = Phone { current: Some(LATIN.into()), enabled: vec![LATIN.into(), IME.into()], record: Some(cut), ..Phone::new() };
    typed(&mut d, json!({"text": "hi"}), false).expect("types");
    assert_eq!((d.current.as_deref(), d.enabled.len(), &d.record), (Some(LATIN), 1, &None));

    // What can't be put back is still known to the next call.
    let mut d = Phone { fails: Some("disable"), ..Phone::new() };
    typed(&mut d, json!({"text": "hi"}), false).expect("types");
    assert_eq!(d.record, Some(Before { keyboard: Some(LATIN.into()), enabled: false, back: true }));
    // CtrlProxy's, chosen after that, is the user's: it stays.
    (d.fails, d.current) = (None, Some(IME.into()));
    typed(&mut d, json!({"text": "hi"}), false).expect("types");
    assert!(d.current.as_deref().is_some_and(is_ours) && d.enabled.iter().any(|i| is_ours(i)));
    assert_eq!(d.record, None);
}

#[test]
fn the_record_is_a_file_of_the_devices_state_directory() {
    let dir = sim_core::scratch::Scratch::new("simee-ime-before");
    let dir = dir.join("simee");
    assert_eq!(Before::read(&dir), None);
    Before::write(&dir, None).expect("nothing to drop");
    let before = Before { keyboard: Some(LATIN.into()), enabled: true, back: false };
    Before::write(&dir, Some(&before)).expect("writes");
    assert_eq!(Before::read(&dir), Some(before));
    Before::write(&dir, None).expect("drops");
    assert_eq!(Before::read(&dir), None);
}
