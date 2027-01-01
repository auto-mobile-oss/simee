use serde_json::json;

use super::*;

#[test]
fn an_event_rows_args_are_redacted_like_the_audit_log_writes_them() {
    let row = json!({"t": 5, "d": 7, "track": "input", "type": "type", "src": "mcp",
        "args": {"device": "d", "text": "hunter2", "password": "p"}, "ok": true});
    let out = redact_event_row(&row);
    assert_eq!(out["args"], redact("type", &row["args"]));
    assert_eq!(out["args"]["text"], "[redacted] (7 bytes)");
    assert_eq!(out["args"]["password"], REDACTED);
    for kept in ["t", "d", "track", "type", "src", "ok"] {
        assert_eq!(out[kept], row[kept], "{kept}");
    }
    assert!(!out.to_string().contains("hunter2"));
}

#[test]
fn a_key_events_usage_is_masked_but_its_time_type_and_device_stay() {
    // The shape sim-api's `key` records: `{device, usage}` (iOS may add `set`).
    let row = json!({"t": 9, "track": "input", "type": "key", "args": {"device": "d", "usage": 11}});
    let out = redact_event_row(&row);
    assert_eq!(out["args"], json!({"device": "d", "usage": REDACTED}));
    assert_eq!((&out["t"], &out["type"]), (&json!(9), &json!("key")));
    // Text-like arguments go too, and other events keep a plain argument.
    let odd = redact_event_row(&json!({"type": "key", "args": {"device": "d", "usage": 4, "text": "h", "keys": [4, 5]}}));
    assert_eq!(odd["args"], json!({"device": "d", "usage": REDACTED, "text": REDACTED, "keys": REDACTED}));
    assert_eq!(redact_event_row(&json!({"type": "button", "args": {"name": "home"}}))["args"]["name"], "home");
}

#[test]
fn a_pin_typed_key_by_key_exports_nothing_readable() {
    // HID usages: 1 to 4 are 0x1e to 0x21, so the PIN 1234 is four `key` events.
    let pin = [0x1e, 0x1f, 0x20, 0x21];
    let exported: Vec<String> = pin
        .iter()
        .enumerate()
        .map(|(i, usage)| {
            let row = json!({"t": i * 100, "d": 15, "track": "input", "type": "key", "src": "mcp", "args": {"device": "d", "usage": usage}, "ok": true});
            redact_event_row(&row).to_string()
        })
        .collect();
    for (line, usage) in exported.iter().zip(pin) {
        assert!(!line.contains(&format!("\"usage\":{usage}")), "{line}");
        assert!(line.contains(r#""usage":"[redacted]""#), "{line}");
    }
    assert_eq!(exported.len(), 4, "every press stays a row, with its time");
}

#[test]
fn rows_without_the_expected_shape_pass_through() {
    for row in [json!(null), json!("x"), json!({"t": 1}), json!({"type": "tap"}), json!({"type": "tap", "args": null})] {
        assert_eq!(redact_event_row(&row), row);
        assert_eq!(redact_log_row(&row), row);
    }
}

#[test]
fn a_log_rows_msg_is_scrubbed_and_the_rest_kept() {
    let row = json!({"t": 3, "src_t": 4, "lvl": "E", "tag": "Auth", "pid": 1, "msg": "login password=hunter2 for https://me:pw@h/x"});
    let out = redact_log_row(&row);
    assert_eq!(out["msg"], "login password=[redacted] for https://[redacted]@h/x");
    for kept in ["t", "src_t", "lvl", "tag", "pid"] {
        assert_eq!(out[kept], row[kept], "{kept}");
    }
    let quiet = json!({"msg": "nothing to see"});
    assert_eq!(redact_log_row(&quiet), quiet);
    let long = "x".repeat(1000);
    assert_eq!(redact_log_row(&json!({"msg": long}))["msg"], long.as_str(), "log lines are not cut");
}

#[test]
fn a_client_rows_secrets_go_at_any_depth_and_its_text_is_not_cut() {
    let long = "x".repeat(1000);
    let row = json!({
        "t": 3, "kind": "call", "id": "c1", "title": "log_in token=tok-1", "body": long, "ok": true, "error": "Bearer tok-2 was refused",
        "args": {"user": "ann", "Password": 1234, "form": [{"api_key": {"v": "tok-3"}, "note": "password: tok-4"}]},
        "result": "opened /Users/ann/notes.txt", "data": {"n": 2}, "redacted": ["/args/password"], "hologram": "secret=tok-5",
    });
    let out = redact_client_row(&row);
    assert!(!out.to_string().contains("tok-") && !out.to_string().contains("1234"), "{out}");
    assert_eq!((&out["args"]["Password"], &out["args"]["form"][0]["api_key"]), (&json!(REDACTED), &json!(REDACTED)));
    assert_eq!((&out["title"], &out["result"]), (&json!("log_in token=[redacted]"), &json!("opened ~/notes.txt")));
    for kept in ["t", "kind", "id", "body", "ok", "data", "redacted"] {
        assert_eq!(out[kept], row[kept], "{kept}");
    }
    assert_eq!(out["args"]["user"], "ann");
}

#[test]
fn secrets_in_json_text_are_masked_by_key_however_it_is_quoted() {
    let inner =
        json!({"password": "hunter2", "access_token": "hunter2 abc", "user": "ann", "n": [{"clientSecret": {"v": "hunter2"}}]}).to_string();
    let nested = json!({"body": inner, "ok": true}).to_string();
    let deeper = json!([nested, "Cookie: s=hunter2"]).to_string();
    for text in [&inner, &nested, &deeper] {
        // Whole JSON, a string of it, text with JSON in it, and JSON that was cut.
        let quoted = Value::from(text.as_str()).to_string();
        let long = format!("{text} ");
        for shown in
            [text.clone(), quoted.clone(), format!("got {text} from x"), format!("got {quoted}"), long[..long.len() - 3].to_owned()]
        {
            let out = scrub_string(&shown);
            assert!(!out.contains("hunter2") && !out.contains(" abc"), "{shown}\n{out}");
            assert!(out.contains("ann"), "{shown}\n{out}");
            assert_eq!(scrub_string(&out), out, "a second time changes nothing");
        }
    }
    // JSON stays JSON, at every depth.
    let out: Value = serde_json::from_str(&scrub_string(&nested)).expect("JSON");
    let body: Value = serde_json::from_str(out["body"].as_str().expect("a string")).expect("JSON");
    assert_eq!(body, json!({"password": REDACTED, "access_token": REDACTED, "user": "ann", "n": [{"clientSecret": REDACTED}]}));
    let row = redact_client_row(&json!({"kind": "call", "body": inner, "result": nested, "args": {"raw": deeper}}));
    assert!(!row.to_string().contains("hunter2"), "{row}");
    // Past the depth its keys are read to, the text rule still finds them.
    let mut deep = json!({"password": "hunter2"}).to_string();
    for _ in 0..MAX_TEXT_DEPTH + 3 {
        deep = Value::from(deep).to_string();
    }
    assert!(!scrub_string(&deep).contains("hunter2"));
}

#[test]
fn a_value_in_text_is_masked_to_its_end() {
    for (text, want) in [
        (r#"password="two words" next"#, r#"password="[redacted]" next"#),
        (r#"password='two "of" words' next"#, r#"password='[redacted]' next"#),
        (r#"password="a \"b\" c\\" next"#, r#"password="[redacted]" next"#),
        (r#"x "password" : "two words", "a": 1"#, r#"x "password" : "[redacted]", "a": 1"#),
        (r#"x \"password\":\"two \\\"w\\\" words\",\"a\":1"#, r#"x \"password\":\"[redacted]\",\"a\":1"#),
        (r#"{'token' => 'two words', 'a' => 1}"#, r#"{'token' => '[redacted]', 'a' => 1}"#),
        (r#"x "token": 1234, "a": 1"#, r#"x "token": "[redacted]", "a": 1"#),
        (r#"x "token": {"v": ["a}", "b"]}, "a": 1"#, r#"x "token": "[redacted]", "a": 1"#),
        (r#"x "token": {"v": "cut in"#, r#"x "token": "[redacted]""#),
        (r#"password="cut in the mid"#, r#"password="[redacted]"#),
        (r#"-H "token: abc" x"#, r#"-H "token: [redacted]" x"#),
        (r#"-H \"token: abc\" x"#, r#"-H \"token: [redacted]\" x"#),
        ("passcode=1234 x", "passcode=[redacted] x"),
        ("password := abc", "password := [redacted]"),
        ("Cookie: session=abc", "Cookie: [redacted]"),
        ("cookie=abc x", "cookie=[redacted] x"),
        ("-H 'Cookie: session=abc; id=\"d e\"; k=f' x", "-H 'Cookie: [redacted]' x"),
        ("Set-Cookie: id=a,b; Path=/; HttpOnly", "Set-Cookie: [redacted]"),
        ("Cookie: a=1; foo[bar]=hunter2; HttpOnly", "Cookie: [redacted]"),
        ("Cookie: a=b c; d=hunter2\nHost: x.test", "Cookie: [redacted]\nHost: x.test"),
        ("don't send \"Cookie: a=b c; d='h 2'; e=3\" x", "don't send \"Cookie: [redacted]\" x"),
        (r#"password = """hunter2""" x"#, r#"password = """[redacted]""" x"#),
        (r#"password=""hunter2"" x"#, r#"password=""[redacted]"" x"#),
        ("password=''hunter2'' x", "password=''[redacted]'' x"),
        (r#"x \"password\":\"\"\"hunter \" 2\"\"\" x"#, r#"x \"password\":\"\"\"[redacted]\"\"\" x"#),
        ("password = \"\"\"\nhunter2\n\"\"\" x", "password = \"\"\"[redacted]\"\"\" x"),
        ("password=\"\"\"hunter2 a\nnext", "password=\"\"\"[redacted]\nnext"),
        (r#""{""password"":""hunter 2"",""a"":1}""#, r#""{""password"":""[redacted]"",""a"":1}""#),
        (r#"password="" user=ann"#, r#"password="" user=ann"#),
        (
            r#"HTTP 200 {"secretKey":"hunter2","tokenValue":"hunter2","tokens":3}"#,
            r#"HTTP 200 {"secretKey":"[redacted]","tokenValue":"[redacted]","tokens":3}"#,
        ),
        (r#"x {"access_key": 5, "token_code": 123456}"#, r#"x {"access_key": "[redacted]", "token_code": "[redacted]"}"#),
        (r#"{"access_key":"hunter2","a":1}"#, r#"{"a":1,"access_key":"[redacted]"}"#),
        (r#"{"https://me:pw@x.test/a":1}"#, r#"{"https://[redacted]@x.test/a":1}"#),
        (
            r#"x {"tokenizer_key": "hunter2", "tokenizer_auth": "hunter2", "tokenizer_path": "a/b"}"#,
            r#"x {"tokenizer_key": "[redacted]", "tokenizer_auth": "[redacted]", "tokenizer_path": "a/b"}"#,
        ),
        (r#"{"n":1,"tokenizerKey":"hunter2"}"#, r#"{"n":1,"tokenizerKey":"[redacted]"}"#),
        (r#"token:"""""-----BEGIN-----END----- a b"#, r#"token:"""""[redacted]"#),
        (r#"x {"tokenizer_password": "hunter2"}"#, r#"x {"tokenizer_password": "[redacted]"}"#),
        ("password='two\nlines'", "password='[redacted]\nlines'"),
        ("credential=hunter2 x", "credential=[redacted] x"),
        ("password=\"cut in the mid\nthe next line\nand \"more\"", "password=\"[redacted]\nthe next line\nand \"more\""),
        ("token: [\"cut\nthe next line", "token: [redacted]\nthe next line"),
        ("private_key=\"-----BEGIN KEY-----\nMII\n-----END KEY-----\n\" x", "private_key=\"[redacted]\" x"),
        ("private_key: -----BEGIN KEY-----\nMII\n-----END KEY-----\nx", "private_key: [redacted]\nx"),
        ("private_key=\"-----BEGIN KEY-----\nMII", "private_key=\"[redacted]"),
        ("Authorization: Bearer [redacted] x", "Authorization: [redacted] x"),
        ("Bearer [redacted] x", "Bearer [redacted] x"),
        ("password=pässwörd ü", "password=[redacted] ü"),
    ] {
        assert_eq!(scrub_string(text), want, "{text}");
    }
}

/// Lines as apps and tools log them: nothing in them is a secret, so nothing goes.
#[test]
fn ordinary_lines_are_kept_as_they_are() {
    for line in [
        "SyntaxError: Unexpected token < in JSON at position 0",
        "Unexpected token: ' at line 3, column 7",
        "expected token \"=\" but got \"name\": see line 5",
        "tokens: 512, token_count=3, max_tokens=4096",
        r#"{"usage":{"input_tokens":512,"output_tokens":7},"has_password":true,"token":null}"#,
        r#"usage {"input_tokens": 512, "token": null, "secret": false}"#,
        r#"{ "a" : 1.50,  "url" : "https://x.test/a" }"#,
        r#"{"a":"http://x.test","b":"me@y.test"}"#,
        r#"{"hint":"password:","next":"x"}"#,
        r#"got {"hint":"password:","next":"x"}"#,
        "echo 'password:' then wait 'x'",
        "the password field is empty; Password must have 8 characters",
        "cookies: 5, cookie jar cleared; accepted cookie",
        "secretary, tokenizer \"bert\" and bearer",
        "it's a \"quoted\" line with {braces} and [brackets]",
        "[1, 2",
        "GET https://x.test/cookies?page=2&sort=name#top 200 (12 ms)",
        "https://x.test/a?tokens=5&q=a%20b, https://y.test/secrets/list",
        "| token | count | secret |",
        "| ----- | ----- | ------ |",
        "fn parse(token_count: usize, tokens: &[Token]) -> Result<(), Error> {",
        "if (usage[\"tokens\"] == 5 && !cookies.isEmpty()) { return tokenizer('a'); }",
        "case \"password\": return x",
        "case 'token': break;",
        r#"{"tokenizer":"bert","n":1}"#,
        r#"loading {"tokenizer": "bert", "tokenizer_path": "a/b"}"#,
        "at com.example.TokenStore.read(TokenStore.kt:42)",
        r#"done {"max_tokens":4096,"token_count":-1.5e3,"has_credential":false}"#,
        "\\",
        "password",
        "\"password\"",
        "password=\"",
    ] {
        assert_eq!(scrub_string(line), line);
    }
}

/// Text made to be read again and again is read in proportion to its length: eight times the text takes a quadratic pass
/// 64 times the steps, and one that reads a line again for each of its quotes 22 times. Each is a part repeated, one part
/// once, and another repeated.
#[test]
fn hostile_text_is_read_in_linear_time() {
    let texts = [
        ("token", "", ""),
        ("token:\"", "", ""),
        ("token:\" ", "", ""),
        ("token: {\"", "", ""),
        ("token:[[", "", ""),
        ("token: [1\n", "", ""),
        ("\"token:\" ", "", ""),
        ("\"token\":{", "", ""),
        ("token\"", "", ""),
        ("token\"\"\"", "", ""),
        ("token=\"\"\"a", "", ""),
        ("cookie: a=", "", ""),
        ("cookie:a=1;", "", ""),
        ("cookie: a=' ", "", ""),
        ("cookie: a=1\n", "", ""),
        ("\\", "", ""),
        ("password=\\\"", "", ""),
        ("[\"", "", ""),
        ("bearer ", "", ""),
        ("bearer {\"", "", ""),
        ("bearer [[", "", ""),
        ("bearer {1", "", ""),
        ("token:-----BEGIN", "", ""),
        ("token:\"-----BEGIN\" ", "", ""),
        // Many words in one name, and what follows it.
        ("token", "", "\""),
        ("token", "", "\\\""),
        ("token", "", "\\"),
        ("token", "", " "),
        ("token", "\"", " "),
        ("token", "\"", ":"),
        ("token", "\"", " :"),
        ("token", "\":", " "),
        ("token", "\": 1", "1"),
        ("tokenizer", "", ""),
        ("tokenizer", "\": \"a\"", ""),
        ("tokenizer", "\"", " "),
        ("bearer", "", " "),
        // Reads that find nothing.
        ("cookie:a,", "", ""),
        ("cookie:a,", "=", ""),
        ("cookie:a,", "", "a"),
        ("cookie:a,", "\"", "a"),
        ("cookie:a,", "", "\\"),
        ("cookie: ", "", ""),
        ("cookie:;,", "", ""),
        ("token:", "", " "),
        ("token:[ ", "", ""),
        ("token:[a,", "", "\""),
        ("token: \"\" ", "", ""),
        ("token:\"\" ", "\"", " "),
        ("token:\"-----BEGIN-----END----- ", "", ""),
        ("token:-----BEGIN-----END----- ", "", "-"),
        ("password:1,", "", "1"),
        ("https://a", "", "a"),
        ("://", "", "@"),
        // A long tail after what looks like JSON.
        ("", "token:[[", "\\"),
        ("", "token:[\"", "\\"),
        ("", "\"token\":[1,", "\\x"),
        ("", "token:\"", "\\"),
        ("", "token:\"", "\n"),
    ];
    let check = |name: &str, build: &dyn Fn(usize) -> String| {
        let steps = |size: usize| {
            let text = build(size);
            STEPS.with(|steps| steps.set(0));
            for text in [format!("\"{text}\""), text] {
                assert!(scrub_string(&text).len() <= text.len() * 4, "{name}");
            }
            STEPS.with(|steps| steps.get())
        };
        let (short, long) = (steps(4 << 10), steps(32 << 10));
        assert!(long <= short * 10 + 1_000, "{name}: {short} steps, then {long}");
    };
    for (part, once, tail) in texts {
        check(&format!("{part:?} {once:?} {tail:?}"), &|size| {
            let size = if part.is_empty() || tail.is_empty() { size } else { size / 2 };
            let fill = |part: &str| part.repeat(size / part.len().max(1));
            format!("{}{once}{}", fill(part), fill(tail))
        });
    }
    // Quotes that are never closed, each with one more backslash than the one before, or one quote fewer, and then a long line.
    let quotes = |size: usize, quote: &dyn Fn(usize, usize) -> String| {
        let count = size.isqrt();
        let quotes: String = (count / 2..count).map(|n| quote(n, 2 * count - n)).collect();
        quotes + &"a".repeat(size / 2)
    };
    check("deeper quotes", &|size| quotes(size, &|n, _| format!("token:{}\" ", "\\".repeat(n))));
    check("deeper runs", &|size| quotes(size, &|n, _| format!("token:{0}\"{0}\"{0}\"-----BEGIN-----END----- ", "\\".repeat(n))));
    check("shorter runs", &|size| quotes(size, &|_, fewer| format!("token:{}-----BEGIN-----END----- ", "\"".repeat(fewer))));
}

/// What the steps don't count: the searches for words, quotes and URLs, and the JSON that is parsed. A quadratic pass over
/// these takes minutes.
#[test]
fn long_text_is_masked_in_time() {
    let size = 512 << 10;
    let keys: Vec<String> = (0..10_000).map(|n| format!("\"https://a{n}:b@x.test\":1")).collect();
    let mut texts = vec![format!("{{{}}}", keys.join(","))];
    for part in ["token", "token\" ", "token:-----BEGIN-----END----- ", "://", "https://a@", "[\"a\",", "\\\"", "{\"a\":"] {
        texts.push(part.repeat(size / part.len()));
    }
    texts.push(format!("https://{}", "@".repeat(size)));
    texts.push(Value::from(texts.clone()).to_string());
    let began = std::time::Instant::now();
    for text in &texts {
        assert!(!scrub_string(text).is_empty());
    }
    assert!(began.elapsed().as_secs() < 25, "{:?}", began.elapsed());
}

/// Two keys that read the same once masked are still two.
#[test]
fn keys_that_mask_to_the_same_text_keep_their_values() {
    let text = r#"{"https://a:1@x.test":1,"https://b:2@x.test":2,"https://c:3@x.test":3}"#;
    let mark = "https://[redacted]@x.test";
    let out: Value = serde_json::from_str(&scrub_string(text)).expect("JSON");
    assert_eq!(out, json!({mark: 1, format!("{mark} (2)"): 2, format!("{mark} (3)"): 3}));
    let mut homes = json!({"/Users/ann/k": 1, "/Users/bob/k": 2, "~/k (2)": 3});
    mask_home_in(&mut homes, &Home::default());
    let values: std::collections::BTreeSet<_> = homes.as_object().into_iter().flatten().filter_map(|(_, v)| v.as_i64()).collect();
    assert_eq!(values.into_iter().collect::<Vec<_>>(), [1, 2, 3], "{homes}");
}

#[test]
fn ids_that_hold_a_secret_stay_apart_and_still_match() {
    let row = |id: &str, parent: &str| redact_client_row(&json!({"kind": "span", "id": id, "parent": parent}));
    let (a, b) = (row("token:1", "run"), row("token:2", "token:1"));
    assert!(a["id"] != b["id"] && b["parent"] == a["id"] && a["parent"] == "run", "{a} {b}");
    assert!(a["id"].as_str().is_some_and(|id| id.starts_with("[redacted:") && !id.contains("token")), "{a}");
    assert_eq!(redact_client_row(&a), a);
    // So do two that only differ in whose home they are in.
    let (a, b) = (row("/Users/ann/x", "p"), row("/Users/bob/x", "p"));
    assert!(a["id"] != b["id"] && !a["id"].to_string().contains("ann"), "{a} {b}");
}

#[test]
fn the_rules_version_is_pinned() {
    // Bump RULES with any change to the keys, words or content fields, then update this.
    assert_eq!(RULES, 13);
}

#[test]
fn a_download_address_leaves_the_audit_row_without_its_query_and_user() {
    for (from, kept) in [
        ("https://me:s3cret@farm.example/x/Xcode_27.2.xip?X-Amz-Signature=s3cret#s3cret", "https://farm.example/x/Xcode_27.2.xip"),
        ("s3://farm/xcode/", "s3://farm/xcode/"),
    ] {
        let out = redact("tooling_xcode", &json!({"action": "install", "version": "27.2", "from": from}));
        assert_eq!((&out["from"], &out["version"]), (&json!(kept), &json!("27.2")));
        assert_eq!(redact("tooling_stage", &json!({"platform": "ios", "cache": from}))["cache"], json!(kept));
    }
    // Another method's `from` isn't an address.
    assert_eq!(redact("drag_and_drop", &json!({"from": {"x": 1}}))["from"], json!({"x": 1}));
}

#[test]
fn an_sms_body_and_console_commands_are_content_and_leave_as_a_size() {
    let sms = redact_event_row(
        &json!({"t": 1, "track": "device", "type": "sms", "args": {"device": "pixel", "from": "+15550100", "text": "code 482913"}}),
    );
    assert_eq!(sms["args"]["text"], "[redacted] (11 bytes)");
    assert_eq!(sms["args"]["from"], "+15550100", "who sent it stays");
    let console = redact_event_row(
        &json!({"t": 1, "track": "device", "type": "console", "args": {"commands": ["sms send 555 482913", "ping"], "device": "pixel"}}),
    );
    assert_eq!(console["args"]["commands"], "[redacted]");
    let one = redact("console", &json!({"command": "sms send 555 482913"}));
    assert_eq!(one["command"], "[redacted] (19 bytes)");
}

#[test]
fn clipboard_text_leaves_the_audit_row_as_a_size() {
    let args = json!({"device": "phone", "text": "hunter2"});
    let out = redact("clipboard_set", &args);
    assert_eq!(out["text"], "[redacted] (7 bytes)");
    assert_eq!(out["device"], "phone");
    assert!(!out.to_string().contains("hunter2"), "{out}");
}

#[test]
fn an_acts_set_text_leaves_the_audit_row_and_the_export_without_its_text() {
    let args = json!({"device": "d", "window": 3, "key": "k", "action": "set_text", "args": {"text": "s3cr3t-otp"},
        "expect": {"value": "old-otp"}});
    let out = redact("act", &args);
    assert_eq!(out["args"], REDACTED);
    assert_eq!(out["expect"], REDACTED);
    assert_eq!((&out["action"], &out["key"], &out["window"]), (&json!("set_text"), &json!("k"), &json!(3)), "where it went stays");
    let row = redact_event_row(&json!({"t": 1, "track": "input", "type": "act", "args": args}));
    assert!(!row.to_string().contains("s3cr3t") && !row.to_string().contains("old-otp"), "{row}");
}

#[test]
fn a_screen_lock_credential_and_the_old_one_leave_as_a_size() {
    let args = json!({"device": "pixel", "pin": "4821", "old": "hunter22"});
    let out = redact("screen_lock", &args);
    assert_eq!(out["pin"], "[redacted] (4 bytes)");
    assert_eq!(out["old"], "[redacted] (8 bytes)");
    assert_eq!(out["device"], "pixel");
    let pw = redact("screen_lock", &json!({"password": "s3cretpw"}));
    assert_eq!(pw["password"], "[redacted]");
    let row = redact_event_row(&json!({"t": 1, "track": "device", "type": "screen_lock", "args": args}));
    assert!(!row.to_string().contains("4821") && !row.to_string().contains("hunter22"), "screen_lock row kept a credential");
}

#[test]
fn a_wake_and_unlock_pin_leaves_as_a_size() {
    let args = json!({"device": "pixel", "pin": "4821"});
    let out = redact("wake_and_unlock", &args);
    assert_eq!(out["pin"], "[redacted] (4 bytes)");
    assert_eq!(out["device"], "pixel");
    let row = redact_event_row(&json!({"t": 1, "track": "device", "type": "wake_and_unlock", "args": args}));
    assert!(!row.to_string().contains("4821"), "the wake_and_unlock row kept the PIN: {row}");
}

#[test]
fn a_biometric_enroll_pin_leaves_as_a_size() {
    let args = json!({"device": "pixel", "action": "enroll", "pin": "4821", "finger_id": 2});
    let out = redact("biometric", &args);
    assert_eq!((&out["pin"], &out["action"], &out["finger_id"]), (&json!("[redacted] (4 bytes)"), &json!("enroll"), &json!(2)));
    let row = redact_event_row(&json!({"t": 1, "track": "device", "type": "biometric", "args": args}));
    assert!(!row.to_string().contains("4821"), "the biometric row kept the PIN: {row}");
}

#[test]
fn home_directories_leave_as_a_mark_whoever_they_belong_to() {
    let home = Home::new(Some("/Users/zelda/"), Some("zelda"));
    let cases = [
        ("/Users/zelda/Library/Developer/set", "~/Library/Developer/set"),
        ("set=/Users/zelda", "set=~"),
        ("/home/ci-runner/work/x.apk", "~/work/x.apk"),
        (r"C:\Users\zelda\AppData\simee", r"~\AppData\simee"),
        ("file:///Users/other.person/a b", "file://~/a b"),
        ("/var/folders/zelda/T", "/var/folders/~/T"),
        // A name that only starts like the user's stays, and so does a word that is one.
        ("/var/zeldas/x and zelda", "/var/zeldas/x and zelda"),
        ("/Users/", "/Users/"),
        ("nothing here", "nothing here"),
    ];
    for (text, want) in cases {
        assert_eq!(mask_home(text, &home), want, "{text}");
    }
    // A home outside any root is the host's own: masked whole.
    let odd = Home::new(Some("/opt/people/zelda"), None);
    assert_eq!(mask_home("/opt/people/zelda/x /opt/people/zeldas", &odd), "~/x /opt/people/zeldas");
    // The root and an empty home are no home.
    assert_eq!(mask_home("/x", &Home::new(Some("/"), Some(""))), "/x");
}

#[test]
fn a_rows_strings_and_keys_lose_the_home_but_keep_their_shape() {
    let home = Home::new(Some("/Users/zelda"), Some("zelda"));
    let mut v = json!({"set": "/Users/zelda/sets/a", "n": 3, "list": ["/home/zelda/x", "y"], "/Users/zelda/k": true});
    mask_home_in(&mut v, &home);
    assert_eq!(v, json!({"set": "~/sets/a", "n": 3, "list": ["~/x", "y"], "~/k": true}));
    assert!(!v.to_string().contains("zelda"));
}

#[test]
fn an_exported_rows_host_home_is_masked() {
    let Some(dir) = Home::host().dir.clone() else { return };
    let row = json!({"t": 1, "track": "app", "type": "install", "args": {"device": "d", "path": format!("{dir}/app.apk")}});
    let out = redact_event_row(&row);
    assert_eq!(out["args"]["path"], format!("{HOME_MARK}/app.apk"));
    let log = redact_log_row(&json!({"msg": format!("opened {dir}/x")}));
    assert_eq!(log["msg"], format!("opened {HOME_MARK}/x"));
}

#[test]
fn routes_and_urls_keep_their_home_segment_and_real_home_paths_are_masked() {
    let home = Home::new(Some("/home/dev"), Some("dev"));
    for kept in ["https://x.com/home/feed", "myapp://home/settings", "see https://x.com/Users/list"] {
        assert_eq!(mask_home(kept, &home), kept, "{kept}");
    }
    let mut v = json!({"route": "/home/feed", "deep_link": "/home/feed", "url": "myapp://home/settings", "path": "/home/alice/.android", "uri": "file:///Users/bob/page.html"});
    mask_home_in(&mut v, &home);
    assert_eq!(
        v,
        json!({"route": "/home/feed", "deep_link": "/home/feed", "url": "myapp://home/settings", "path": "~/.android", "uri": "file://~/page.html"}),
        "a file URL in a URL field is a path, another user's home included"
    );
    for (text, want) in [
        ("/home/alice/.android", "~/.android"),
        ("/Users/bob/Library/x", "~/Library/x"),
        ("C:\\Users\\carol\\AppData", "~\\AppData"),
        ("open /Users/bob/x", "open ~/x"),
        ("file:///Users/bob/x", "file://~/x"),
        ("disk:/Users/bob", "disk:~"),
    ] {
        assert_eq!(mask_home(text, &home), want, "{text}");
    }
    // The host's own home goes even from a route field.
    let mut v = json!({"url": "file:///home/dev/a"});
    mask_home_in(&mut v, &home);
    assert_eq!(v["url"], "file://~/a");
}

#[test]
fn text_a_person_typed_or_a_message_carries_never_reaches_the_log() {
    // A made-up secret in every parameter that carries typed text or a message's content (#4625).
    let secret = "hunter2-made-up";
    for (tool, field) in [
        ("settings", "value"),
        ("notification_post", "text"),
        ("notification_post", "title"),
        ("notification_post", "actions"),
        ("audio_synthesize", "text"),
        ("key", "usage"),
        ("key", "android_keycode"),
        ("content", "values"),
        ("content", "extras"),
        ("intent", "extras"),
        ("launch", "extras"),
        ("db_query", "params"),
        ("db_exec", "params"),
        ("network_release", "edit"),
        ("sdk_request", "payload"),
        ("plan_run", "params"),
        ("plan_suite", "params"),
        ("type", "text"),
    ] {
        let args = json!({"device": "d", field: {"k": secret}, "other": "kept"});
        for out in [redact(tool, &args), redact_content(tool, &args)] {
            assert!(!out.to_string().contains(secret), "{tool}.{field}: the log repeats typed text");
            assert_eq!(out["other"], "kept", "{tool}: the rest stays");
        }
        let text = json!({"device": "d", field: secret});
        assert!(!redact(tool, &text).to_string().contains(secret), "{tool}.{field}");
    }
}

#[test]
fn redact_content_keeps_the_rest_of_the_arguments_whole() {
    let long = "x".repeat(MAX_STRING + 10);
    let out = redact_content("type", &json!({"text": "abc", "note": long, "pw": "password=x"}));
    assert_eq!(out["text"], "[redacted] (3 bytes)");
    assert_eq!(
        (out["note"].as_str().map(str::len), out["pw"].as_str()),
        (Some(MAX_STRING + 10), Some("password=x")),
        "no cutting or scrubbing"
    );
}

#[test]
fn an_inline_plan_is_masked_and_a_plan_path_is_kept() {
    let inline = "name: t\nsteps:\n  - tool: inputText\n    text: hunter2-made-up\n";
    let out = redact("plan_run", &json!({"device": "d", "plan": inline}));
    assert!(!out.to_string().contains("hunter2"), "the audit repeats a typed step's text");
    assert_eq!(redact("plan_run", &json!({"plan": "/plans/login.yaml"}))["plan"], "/plans/login.yaml");
    assert_eq!(redact("plan_list", &json!({"plan": inline}))["plan"], json!(inline), "other methods are as they were");
}

/// #5518: a secret in a link's path, as a one-time sign-in link carries it.
#[test]
fn a_url_marked_secret_keeps_only_its_host() {
    let link = "https://acme.example/login/hunter2-made-up?next=home#top";
    for (tool, field) in [("open_url", "url"), ("intent", "data"), ("content", "uri")] {
        let marked = json!({"device": "d", field: link, "secret": true});
        let want = json!({"device": "d", field: "https://acme.example/[redacted]", "secret": REDACTED});
        assert_eq!(redact(tool, &marked), want, "{tool}");
        assert_eq!(redact_content(tool, &marked)[field], want[field], "{tool}");
        assert_eq!(redact(tool, &want), want, "{tool}: redacting twice changes nothing");
        // A recording's export.
        assert_eq!(redact_event_row(&json!({"type": tool, "args": marked}))["args"][field], want[field], "{tool}");
        // Without the flag the link is logged as before.
        for plain in [json!({"device": "d", field: link}), json!({"device": "d", field: link, "secret": false})] {
            assert_eq!(redact(tool, &plain)[field], link, "{tool}");
        }
    }
    // A `secret` of the wrong type is refused by the method; the log takes it as marked.
    assert!(!redact("open_url", &json!({"url": link, "secret": "yes"})).to_string().contains("hunter2"));
    assert_eq!(redact("open_url", &json!({"url": ["hunter2"], "secret": true}))["url"], REDACTED);
}

#[test]
fn host_only_keeps_a_scheme_and_a_host() {
    for (url, want) in [
        ("app://host/a/b", "app://host/[redacted]"),
        ("https://h.example:8443?code=1", "https://h.example:8443/[redacted]"),
        ("https://h.example#frag", "https://h.example/[redacted]"),
        ("https://h.example\\evil", "https://h.example/[redacted]"),
        ("https://h.example/", "https://h.example/"),
        ("app://host", "app://host"),
        ("https://me:pw@h.example/x", "https://[redacted]@h.example/[redacted]"),
        ("app:///only/a/path", "app:///[redacted]"),
        ("tel:5551234", "tel:[redacted]"),
        ("no scheme here/https://x", "[redacted]"),
        ("", "[redacted]"),
    ] {
        assert_eq!(host_only(url), want, "{url}");
    }
}

#[test]
fn an_error_about_a_secret_url_loses_the_url_and_its_parts() {
    let args = json!({"url": "app://host/login/hunter2-made-up?t=abcd1234", "secret": true});
    let text = "nothing opens app://host/login/hunter2-made-up?t=abcd1234 (path /hunter2-made-up, t abcd1234)";
    let masked = mask_secret_url("open_url", &args, text);
    assert_eq!(masked, "nothing opens app://host/[redacted] (path /[redacted], t [redacted])");
    let plain = json!({"url": "app://host/login/hunter2-made-up?t=abcd1234"});
    assert_eq!(mask_secret_url("open_url", &plain, text), text, "not marked");
    assert_eq!(mask_secret_url("tap", &args, text), text, "no URL parameter");
    assert_eq!(mask_secret_url("open_url", &json!({"url": "tel:5551234", "secret": true}), "no app for 5551234"), "no app for [redacted]");
}

#[test]
fn text_a_prototype_run_types_is_masked_and_its_other_steps_stay() {
    let args = json!({"steps": [{"tap": "add"}, {"type": {"node": "name", "text": "Jo"}}]});
    assert_eq!(redact("prototype_run", &args), json!({"steps": [{"tap": "add"}, {"type": {"node": "name", "text": REDACTED}}]}));
}

#[test]
fn a_number_is_what_the_parser_of_numbers_takes() {
    let parts = ["-", "+", ".", "e", "0", "5", "inf", "nan", "infinity", "x"];
    let mut all = vec![String::new()];
    for _ in 0..5 {
        let longer: Vec<_> = all.iter().flat_map(|s| parts.map(|p| format!("{s}{p}"))).collect();
        for s in longer.iter().filter(|s| !s.starts_with('+')) {
            assert_eq!(is_number(s), s.parse::<f64>().is_ok(), "{s:?}");
        }
        all = longer;
    }
    assert!(!is_number(""));
}

#[test]
fn a_client_rows_text_alone_is_what_it_is_in_its_row() {
    let texts = [
        "tap",
        " token=tok-1 ",
        "/Users/ann/x token: tok-2",
        "file:///home/ann/a",
        "{\"password\":\"tok-3\",\"n\":[1]}",
        "[\"/Users/ann\"]",
        "https://ann:tok-4@example.com/home/feed",
        "Bearer tok-5",
        "",
        "C:\\Users\\ann\\x",
    ];
    for name in ["kind", "id", "parent", "title", "role", "level", "source", "body", "error"] {
        for text in texts {
            let out = redact_client_text(name, text);
            let row = redact_client_row(&json!({name: text}))[name].as_str().unwrap_or_default().to_owned();
            assert_eq!(if matches!(name, "id" | "parent") { row } else { one_line(&row) }, out, "{name}: {text}");
            assert!(!out.contains("tok-") && !out.contains("ann"), "{out}");
        }
    }
}

#[test]
fn a_client_rows_text_is_redacted_as_it_is_shown() {
    for (text, shown) in [
        ("pass\u{1}word=tok-1 and", "password=[redacted] and"),
        ("api\u{202e}_k\u{200b}ey: tok-2", "api_key: [redacted]"),
        ("api\u{34f}_k\u{3164}e\u{2800}y: tok-2", "api_key: [redacted]"),
        ("password:\n\n tok-3", "password: [redacted]"),
        ("token\u{2028}=\r\n\ttok-4", "token = [redacted]"),
        ("Bearer\u{a0}tok-5", "Bearer [redacted]"),
        ("in /Us\u{7}ers/ann/x and /home/\u{2066}ann/y", "in ~/x and ~/y"),
        // Written anew, the escapes of the JSON's strings are characters.
        (
            "{\"token\":\"tok-6\",\"a\":\"pass\\u200bword=tok-7 \\u202eabc\"}",
            "{\"a\":\"password=[redacted] abc\",\"token\":\"[redacted]\"}",
        ),
        (" \u{1}\n\u{202e} ", ""),
        ("a\u{7}\n\tb  c ", "a b c"),
    ] {
        assert_eq!(redact_client_text("body", text), shown, "{text:?}");
        assert_eq!(redact_client_text("body", shown), shown);
    }
    // An id is a key: it is another's only when it holds a secret.
    assert_eq!(redact_client_text("id", "a  b\u{1}"), "a  b\u{1}");
    let id = redact_client_text("id", "to\u{1}ken=tok-8");
    assert!(id.starts_with("[redacted:") && id == redact_client_text("parent", "to\u{1}ken=tok-8"), "{id}");
}

#[test]
fn a_shown_client_row_hides_what_shows_on_one_line() {
    let row = json!({
        "kind": "call", "id": "a", "title": "tap", "body": "two\nlines \u{1f469}\u{200d}\u{1f4bb}",
        "args": {"pass\u{200b}word": "hunter2", "list": ["pass\u{0}word=hunter2", "password:\nhunter2"], "n": 5},
        "data": {"to\u{202e}ken=hunter2": 1},
    });
    let out = redact_shown_client_row(&row);
    assert!(!out.to_string().contains("hunter2"), "{out}");
    assert_eq!((&out["body"], &out["title"], &out["id"], &out["args"]["n"]), (&row["body"], &row["title"], &row["id"], &row["args"]["n"]));
    assert_eq!(redact_shown_client_row(&out), out);
    // It hides what the reader of the file hides, and the same `id` has the same mark.
    let row = json!({
        "id": "token=hunter2", "error": "401 for https://a:hunter2@h.test", "result": r#"{"api_key":"hunter2"}"#,
        "data": {"path": "/Users/hunter2/x", "input_tokens": 512, "has_password": true, "passcode": 1234},
    });
    let (out, file) = (redact_shown_client_row(&row), redact_client_row(&row));
    assert!(!out.to_string().contains("hunter2") && !out.to_string().contains("1234"), "{out}");
    assert_eq!((&out["id"], &out["error"], &out["result"]), (&file["id"], &file["error"], &file["result"]));
    assert_eq!((&out["data"]["input_tokens"], &out["data"]["has_password"]), (&json!(512), &json!(true)));
}

/// The same rule as the file's reader, on texts put together from what names, holds and ends a secret.
#[test]
fn a_shown_client_row_hides_what_the_files_reader_hides() {
    const PARTS: [&str; 30] = [
        "password",
        "=",
        ":",
        " ",
        "\n",
        "\"",
        "'",
        "hunter2",
        "token",
        "Bearer",
        "Cookie",
        "{",
        "}",
        ",",
        "\\",
        "https://a:",
        "@h",
        "\t",
        "Authorization",
        "&",
        ";",
        "null",
        "5",
        "return",
        "/Users/",
        "\r",
        "[",
        "]",
        "-----BEGIN PRIVATE KEY-----",
        "==",
    ];
    let mut seed = 1_u64;
    let mut below = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % n
    };
    let has = |row: &Value| row.to_string().contains("hunter2");
    let mut hidden = 0;
    for _ in 0..3000 {
        let mut text: String = (0..1 + below(7)).map(|_| PARTS[below(PARTS.len())]).collect();
        text.insert_str(0, ["", "/Users/", "hunter2"][below(3)]);
        for row in [
            json!({"body": text}),
            json!({"args": {"x": [text]}}),
            json!({"data": {text.clone(): "v"}}),
            json!({"data": {text.clone(): "hunter2"}}),
        ] {
            if has(&row) && !has(&redact_client_row(&row)) {
                hidden += 1;
                assert!(!has(&redact_shown_client_row(&row)), "{row}");
            }
        }
    }
    assert!(hidden > 200, "{hidden}");
}
