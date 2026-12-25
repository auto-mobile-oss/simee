use super::*;

const LATIN: &str = "com.android.inputmethod.latin/.LatinIME";

/// A device whose keyboards and profile change as asked, with a call that can fail.
struct Phone {
    current: Option<String>,
    enabled: Vec<String>,
    profile: String,
    field: String,
    fails: Option<&'static str>,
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
                if delivery == "clearField" {
                    self.field.clear()
                } else {
                    self.field.push_str(&text)
                }
                json!({})
            }
            other => return Err(format!("unexpected {other}")),
        };
        Ok(reply.as_object().expect("object").clone())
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
