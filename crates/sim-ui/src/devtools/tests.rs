use super::*;

/// A made-up token with `prefix`: never a real credential.
fn fake(prefix: &str) -> String {
    format!("{prefix}{}", "a1B2".repeat(8))
}

fn ring_with(lines: &[(Level, &str, &str)]) -> Ring {
    let mut ring = Ring::new(100);
    for (i, (level, target, msg)) in lines.iter().enumerate() {
        ring.push(1_000 + i as u64, *level, target, msg, &[]);
    }
    ring
}

#[test]
fn the_ring_is_bounded_and_counts_what_it_dropped() {
    let mut ring = Ring::new(3);
    for i in 0..5 {
        ring.push(i, Level::Info, "t", &format!("m{i}"), &[]);
    }
    let kept: Vec<_> = ring.iter().map(|e| e.message.as_str()).collect();
    assert_eq!(kept, ["m2", "m3", "m4"]);
    assert_eq!((ring.len(), ring.dropped(), ring.next_seq()), (3, 2, 5));
    assert_eq!(ring.iter().map(|e| e.seq).collect::<Vec<_>>(), [2, 3, 4], "sequence numbers never repeat");
}

#[test]
fn a_ring_of_no_room_still_keeps_one() {
    let mut ring = Ring::new(0);
    ring.push(0, Level::Info, "t", "a", &[]);
    ring.push(0, Level::Info, "t", "b", &[]);
    assert_eq!(ring.iter().map(|e| e.message.as_str()).collect::<Vec<_>>(), ["b"]);
}

#[test]
fn a_console_opened_later_sees_events_from_before() {
    let mut ring = Ring::default();
    ring.push(1, Level::Warn, "boot", "before the host opened", &[]);
    let console = Console::default();
    assert_eq!(console.visible(&ring).len(), 1);
}

#[test]
fn a_token_shaped_string_never_reaches_the_ring() {
    let tokens = [
        fake("ghp_"),
        fake("sk-"),
        fake("xoxb-"),
        format!("AKIA{}", "Q7".repeat(8)),
        format!("eyJ{}.{}.{}", "abcd1234", "efgh5678", "ijkl9012"),
        "a1b2g3h4".repeat(5),
    ];
    for token in &tokens {
        let mut ring = Ring::default();
        ring.push(0, Level::Info, "t", &format!("sent {token} to the server"), &[("note", &format!("x {token}"))]);
        let console = Console::default();
        for text in [console.snapshot(&ring, 10).to_string(), console.export(&ring), ring.iter().map(Event::line).collect::<String>()] {
            assert!(!text.contains(token.as_str()), "{token} leaked into {text}");
            assert!(text.contains(REDACTED), "{text}");
        }
    }
}

#[test]
fn credential_shaped_fields_and_secret_words_are_masked() {
    let mut ring = Ring::default();
    ring.push(
        0,
        Level::Info,
        "t",
        "login password=hunter2 Authorization: Bearer abc.def url https://me:pw@host/x",
        &[("api_key", "plain"), ("Authorization", "x"), ("device", "emulator-5554")],
    );
    let e = ring.iter().next().expect("event");
    assert!(!e.message.contains("hunter2") && !e.message.contains("abc.def") && !e.message.contains("me:pw"), "{}", e.message);
    assert_eq!(e.fields[0].value, REDACTED);
    assert_eq!(e.fields[1].value, REDACTED);
    assert_eq!(e.fields[2].value, "emulator-5554", "an ordinary field is kept");
}

#[test]
fn ordinary_text_is_not_mistaken_for_a_token() {
    for keep in [
        "550e8400-e29b-41d4-a716-446655440000",
        "/Users/someone/Library/Application Support/simee/desktop.json",
        "pneumonoultramicroscopicsilicovolcanoconiosis_is_a_long_word",
        &"1234567890".repeat(4),
        // A lowercase hex digest (SHA-256) is kept.
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
    ] {
        assert_eq!(redact_text(keep), keep);
    }
}

#[test]
fn long_messages_and_values_are_cut_and_extra_fields_dropped() {
    let mut ring = Ring::default();
    let long = "word ".repeat(2_000);
    let many: Vec<(String, String)> = (0..40).map(|i| (format!("k{i}"), "v".repeat(2_000))).collect();
    let fields: Vec<(&str, &str)> = many.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    ring.push(0, Level::Info, "t", &long, &fields);
    let e = ring.iter().next().expect("event");
    assert!(e.message.chars().count() < MAX_MESSAGE + 40);
    assert_eq!(e.fields.len(), MAX_FIELDS);
    assert!(e.fields[0].value.chars().count() < MAX_FIELD_VALUE + 40);
}

#[test]
fn filters_by_level_target_and_find() {
    let ring = ring_with(&[
        (Level::Debug, "simee_desktop::health", "read doctor"),
        (Level::Info, "simee_desktop::lease", "lease held by alice"),
        (Level::Error, "simee_desktop::health", "doctor failed"),
    ]);
    let mut c = Console::default();
    c.filter.set_min_level(Level::Info);
    assert_eq!(c.visible(&ring).len(), 2);
    c.filter.target = "HEALTH".into();
    assert_eq!(c.visible(&ring).iter().map(|e| e.level).collect::<Vec<_>>(), [Level::Error]);
    c.filter.target = "lease, nothing".into();
    assert_eq!(c.visible(&ring).len(), 1);
    c.filter.target.clear();
    c.filter.set_find("ALICE", false, false);
    assert_eq!(c.visible(&ring).len(), 1);
    c.filter.set_find("ALICE", false, true);
    assert_eq!(c.visible(&ring).len(), 0, "case sensitive");
    c.filter.set_find("doc.*failed", true, false);
    assert_eq!(c.visible(&ring).len(), 1);
}

#[test]
fn a_find_matches_field_values_too() {
    let mut ring = Ring::default();
    ring.push(0, Level::Info, "t", "boot", &[("device", "pixel_9")]);
    let mut c = Console::default();
    c.filter.set_find("device=pixel", false, false);
    assert_eq!(c.visible(&ring).len(), 1);
}

#[test]
fn a_find_that_is_not_a_pattern_says_why_and_hides_nothing() {
    let ring = ring_with(&[(Level::Info, "t", "a"), (Level::Info, "t", "b")]);
    let mut c = Console::default();
    c.filter.set_find("(", true, false);
    assert!(c.filter.error().is_some());
    assert_eq!(c.visible(&ring).len(), 2);
    assert!(c.run("regex (", &ring).is_err());
    c.filter.set_find(&"a".repeat(MAX_PATTERN + 1), true, false);
    assert!(c.filter.error().is_some_and(|e| e.contains("at most")));
    c.filter.set_find("(a*)*b{1000}{1000}", true, false);
    assert!(c.filter.error().is_some(), "a pattern too big to compile is refused");
}

#[test]
fn commands_change_the_view() {
    let mut ring = ring_with(&[(Level::Debug, "a", "one"), (Level::Warn, "b", "two"), (Level::Error, "b", "three")]);
    let mut c = Console::default();
    assert_eq!(c.run("level warn", &ring), Ok(Outcome::Done("showing warn and worse".into())));
    assert_eq!(c.visible(&ring).len(), 2);
    c.run("hide error", &ring).expect("hide");
    assert_eq!(c.visible(&ring).len(), 1);
    c.run("show debug", &ring).expect("show");
    assert_eq!(c.visible(&ring).len(), 2);
    c.run("target b", &ring).expect("target");
    assert_eq!(c.visible(&ring).len(), 1);
    c.run("target off", &ring).expect("target off");
    c.run("find thr", &ring).expect("find");
    assert_eq!(c.visible(&ring).len(), 0, "error is hidden");
    c.run("reset", &ring).expect("reset");
    assert_eq!(c.visible(&ring).len(), 3);
    c.run("clear", &ring).expect("clear");
    assert_eq!(c.visible(&ring).len(), 0);
    ring.push(9, Level::Info, "a", "after", &[]);
    assert_eq!(c.visible(&ring).len(), 1, "new events show after a clear");
    c.run("reset", &ring).expect("reset");
    assert_eq!(c.visible(&ring).len(), 1, "reset keeps the clear");
}

#[test]
fn pause_holds_the_view_and_resume_follows_again() {
    let mut ring = ring_with(&[(Level::Info, "a", "one")]);
    let mut c = Console::default();
    c.run("pause", &ring).expect("pause");
    ring.push(5, Level::Info, "a", "two", &[]);
    assert_eq!(c.visible(&ring).len(), 1);
    assert!(c.is_paused());
    c.run("resume", &ring).expect("resume");
    assert_eq!(c.visible(&ring).len(), 2);
}

#[test]
fn the_command_language_is_closed() {
    for bad in ["", "rm -rf /", "eval 1+1", "level loud", "case maybe", "clear now", "target", "find", "show"] {
        assert!(Command::parse(bad).is_err(), "{bad:?} must not parse");
    }
    assert!(Command::parse("nope").expect_err("an error").contains("unknown command"));
    assert_eq!(Command::parse("  LEVEL  Warning "), Ok(Command::Level(Level::Warn)));
    assert_eq!(Command::parse("regex a.b"), Ok(Command::Find { text: Some("a.b".into()), regex: true }));
    assert_eq!(Command::parse("find off"), Ok(Command::Find { text: None, regex: false }));
    let Ok(Outcome::Done(help)) = Console::default().run("help", &Ring::default()) else { panic!("help") };
    for (cmd, _) in COMMANDS {
        assert!(help.contains(cmd), "help lists {cmd}");
    }
}

#[test]
fn export_and_snapshot_carry_the_shown_events_only_and_are_bounded() {
    let mut ring = Ring::new(3_000);
    for i in 0..2_500 {
        ring.push(i, if i % 2 == 0 { Level::Info } else { Level::Error }, "t", &format!("m{i}"), &[]);
    }
    let mut c = Console::default();
    c.run("level error", &ring).expect("level");
    let snap = c.snapshot(&ring, 5);
    assert_eq!(snap["panel"], "console");
    assert_eq!(snap["shown"], 1_250);
    assert_eq!(snap["events"].as_array().map(Vec::len), Some(5));
    assert_eq!(snap["events"][4]["message"], "m2499");
    assert_eq!(snap["ring"]["len"], 2_500);
    assert_eq!(c.snapshot(&ring, 1_000_000)["events"].as_array().map(Vec::len), Some(MAX_EVENTS));
    assert_eq!(c.export(&ring).lines().count(), MAX_EVENTS);
    assert!(c.export(&ring).lines().all(|l| l.contains("\"level\":\"error\"")));
}

#[test]
fn levels_parse_and_infer() {
    assert_eq!(Level::parse("WARN"), Some(Level::Warn));
    assert_eq!(Level::parse("loud"), None);
    assert_eq!(Level::infer("simee-desktop: could not read the file"), Level::Error);
    assert_eq!(Level::infer("simee-desktop: ignoring the setting"), Level::Warn);
    assert_eq!(Level::infer("simee-desktop: started"), Level::Info);
    assert!(Level::Trace < Level::Error);
}

#[test]
fn the_panel_registry_names_the_console_and_sizes_are_kept_sane() {
    assert_eq!(PANELS[0].id, "console");
    assert_eq!(clamp_size(0.0, Dock::Bottom), 260.0);
    assert_eq!(clamp_size(f32::NAN, Dock::Left), 420.0);
    assert_eq!(clamp_size(5.0, Dock::Bottom), 120.0);
    assert_eq!(clamp_size(5_000.0, Dock::Right), 900.0);
    assert_eq!(serde_json::to_string(&Dock::Right).ok().as_deref(), Some("\"right\""));
}

#[test]
fn text_is_cut_by_bytes_at_a_character_boundary() {
    let mut ring = Ring::default();
    ring.push(0, Level::Info, "t", &"é".repeat(MAX_MESSAGE), &[]);
    let e = ring.iter().next().expect("event");
    assert!(e.message.len() <= MAX_MESSAGE + 40, "{}", e.message.len());
    assert!(e.message.contains("bytes]"));
}
