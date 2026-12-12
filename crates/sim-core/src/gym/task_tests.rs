#![allow(clippy::unwrap_used)]

use super::*;

const SMS: &str = r#"id: sms_send_message
platforms: [android, ios]
requirements: {platform: android, api: 36, form_factor: phone}
params:
  contact: {kind: person_name}
  body: {kind: sentence, words: [3, 8]}
goal: "Send {contact} the message '{body}'."
fixture:
  base: golden
  apps: [bundles/messages.simee-app]
  steps:
    - {method: launch, bundle_id: com.example.messages, restart: true}
budget: {steps: 30, seconds: 300}
success:
  - db: {bundle_id: com.example.messages, path: databases/messages.db,
         sql: "select count(*) from msg where addr=? and body=?",
         params: ["{contact.phone}", "{body}"], expect: 1}
  - observe: {text: "{body}"}
precondition:
  - foreground: {bundle_id: com.example.messages}
reset: journal
"#;

fn err(yaml: &str) -> TaskError {
    Task::parse(yaml).expect_err("should not parse")
}

#[test]
fn parses_the_design_example() {
    let t = Task::parse(SMS).unwrap();
    assert_eq!(t.id, "sms_send_message");
    assert_eq!(t.platforms, [Platform::Android, Platform::Ios]);
    assert_eq!(t.requirements.api, Some(36));
    assert_eq!(t.fixture.base, Base::Golden);
    assert_eq!(t.fixture.steps[0].method, "launch");
    assert_eq!(t.fixture.steps[0].args["restart"], true);
    assert_eq!(t.budget, Budget { steps: 30, seconds: 300 });
    assert_eq!(t.success.len(), 2);
    assert_eq!(t.success[0].kind(), "db");
    assert_eq!(t.precondition[0].kind(), "foreground");
    assert_eq!(t.reset, Reset::Journal);
}

#[test]
fn defaults_apply() {
    let t = Task::parse(
        "id: t\nplatforms: [ios]\ngoal: g\nbudget: {steps: 1, seconds: 1}\n\
         success:\n  - answer: {equals: done}\n",
    )
    .unwrap();
    assert_eq!(t.reset, Reset::Journal);
    assert_eq!(t.fixture.base, Base::Golden);
    assert!(t.precondition.is_empty() && t.params.is_empty());
}

#[test]
fn syntax_errors_carry_a_position() {
    let e = err("id: t\nplatforms: [android\n");
    assert!(e.line >= 2, "{e}");
    let e = err(&SMS.replace("budget:", "budgit:"));
    assert!(e.line > 0 && e.message.contains("budgit"), "{e}");
}

#[test]
fn unknown_check_kind_points_at_its_line() {
    let e = err(&SMS.replace("  - observe:", "  - screenshot:"));
    assert_eq!(e.line, 18, "{e}");
    assert!(e.message.contains("unknown check kind `screenshot`"), "{e}");
}

#[test]
fn check_bodies_reject_unknown_keys() {
    let e = err(&SMS.replace("expect: 1}", "expect: 1, extra: 2}"));
    assert!(e.message.contains("extra"), "{e}");
}

#[test]
fn placeholders_must_name_a_parameter_and_field() {
    let e = err(&SMS.replace("{contact.phone}", "{nobody}"));
    assert!(e.message.contains("{nobody}"), "{e}");
    let e = err(&SMS.replace("{contact.phone}", "{contact.email}"));
    assert!(e.message.contains("no such field"), "{e}");
    let e = err(&SMS.replace("Send {contact}", "Send {contact"));
    assert!(e.message.contains("unterminated"), "{e}");
}

#[test]
fn rejects_bad_structure() {
    assert!(err(&SMS.replace("[android, ios]", "[android, symbian]")).line > 0);
    assert!(err(&SMS.replace("[android, ios]", "[]")).message.contains("at least one platform"));
    assert!(err(&SMS.replace("steps: 30", "steps: 0")).message.contains("above zero"));
    assert!(err(&SMS.replace("id: sms_send_message", "id: Bad Id")).message.contains("id is"));
    assert!(err(&SMS.replace("base: golden", "base: snapshot:")).message.contains("base"));
    assert!(err(&SMS.replace("words: [3, 8]", "words: [8, 3]")).message.contains("min <= max"));
    assert!(err(&SMS.replace("{method: launch,", "{")).message.contains("`method`"));
    let no_success = SMS.split("success:").next().unwrap().to_string() + "success: []\n";
    assert!(err(&no_success).message.contains("at least one success check"));
}

#[test]
fn check_shapes_are_validated() {
    let bad = |c: &str| Check::from_json(&serde_json::from_str(c).unwrap()).unwrap_err();
    assert!(bad(r#"{"observe": {}}"#).contains("text"));
    assert!(bad(r#"{"answer": {}}"#).contains("exactly one"));
    assert!(bad(r#"{"answer": {"equals": "a", "matches": "b"}}"#).contains("exactly one"));
    assert!(bad(r#"{"db": {"bundle_id": "a"}}"#).contains("db check"));
    assert!(bad(r#"{"log": {"pattern": "a"}, "file": {}}"#).contains("one key"));
    assert!(bad("[]").contains("object"));
}

#[test]
fn checks_round_trip_through_json() {
    let t = Task::parse(SMS).unwrap();
    for c in t.success.iter().chain(&t.precondition) {
        assert_eq!(&Check::from_json(&c.to_json()).unwrap(), c);
    }
}

#[test]
fn generation_is_seeded_and_stable() {
    let t = Task::parse(SMS).unwrap();
    let a = Params::generate(&t, 7);
    assert_eq!(a, Params::generate(&t, 7));
    assert_ne!(a, Params::generate(&t, 8));
    // Pinned: a change to the generator changes every recorded episode's replay.
    assert_eq!(a.render("{contact} {contact.phone}").unwrap().split(' ').count(), 3);
    let words = a.render("{body}").unwrap().split(' ').count();
    assert!((3..=8).contains(&words), "{words}");
    let phone = a.render("{contact.phone}").unwrap();
    assert!(phone.starts_with("+1555") && phone.len() == 12, "{phone}");
}

#[test]
fn int_and_choice_draw_inside_their_bounds() {
    let t = Task::parse(
        "id: t\nplatforms: [android]\nparams:\n  n: {kind: int, range: [-3, 3]}\n  c: {kind: choice, values: [a, b]}\n\
         goal: '{n}{c}'\nbudget: {steps: 1, seconds: 1}\nsuccess:\n  - answer: {equals: x}\n",
    )
    .unwrap();
    for seed in 0..50 {
        let p = Params::generate(&t, seed);
        let n: i64 = p.render("{n}").unwrap().parse().unwrap();
        assert!((-3..=3).contains(&n));
        assert!(["a", "b"].contains(&p.render("{c}").unwrap().as_str()));
    }
}

#[test]
fn render_handles_braces_and_values() {
    let p = Params::from_texts([("x", "1")]);
    assert_eq!(p.render("a {{ {x} }} b").unwrap(), "a { 1 } b");
    assert!(p.render("{y}").is_err());
    assert!(p.render("a } b").is_err());
    let v = serde_json::json!({"a": ["{x}", 2], "b": {"c": "{x}{x}"}});
    assert_eq!(p.render_value(&v).unwrap(), serde_json::json!({"a": ["1", 2], "b": {"c": "11"}}));
    assert_eq!(p.to_json(), serde_json::json!({"x": "1"}));
}

#[test]
fn recorded_params_replay_to_the_same_texts() {
    let t = Task::parse(SMS).unwrap();
    let drawn = Params::generate(&t, 11);
    let recorded = drawn.to_json();
    assert!(recorded["contact.phone"].is_string());
    let replay = Params::from_json(&recorded).unwrap();
    for template in ["{contact}", "{contact.name}", "{contact.phone}", "{body}"] {
        assert_eq!(replay.render(template).unwrap(), drawn.render(template).unwrap(), "{template}");
    }
    assert_eq!(replay.to_json(), recorded);
    assert_eq!(Params::from_json(&serde_json::json!({"x": [1]})), None);
}

#[test]
fn platforms_and_form_factor_are_checked_as_a_kind() {
    let e = err(&SMS.replace("form_factor: phone", "form_factor: flipbook"));
    assert!(e.line > 0, "{e}");
    let e = err(&SMS.replace("platform: android", "platform: ios").replace("[android, ios]", "[android]"));
    assert!(e.message.contains("doesn't list"), "{e}");
    assert!(Task::parse(&SMS.replace("form_factor: phone", "form_factor: tablet")).is_ok());
    // Without `requirements` the task needs phones, which both platforms have.
    assert!(Task::parse(&SMS.replace("requirements: {platform: android, api: 36, form_factor: phone}\n", "")).is_ok());
}

#[test]
fn sizes_are_capped() {
    let e = err(&SMS.replace("words: [3, 8]", "words: [3, 4000000000]"));
    assert!(e.message.contains("at most 100 words"), "{e}");
    let many: String = (0..=MAX_CHOICES).map(|i| format!("v{i},")).collect();
    let e = err(&SMS.replace("body: {kind: sentence, words: [3, 8]}", &format!("body: {{kind: choice, values: [{many}]}}")));
    assert!(e.message.contains("1 to 1000 values"), "{e}");
    let params: String = (0..=MAX_PARAMS).map(|i| format!("  p{i}: {{kind: int, range: [0, 1]}}\n")).collect();
    let e = err(&SMS.replace("  body: {kind: sentence, words: [3, 8]}\n", &params));
    assert!(e.message.contains("at most 64 parameters"), "{e}");
}
