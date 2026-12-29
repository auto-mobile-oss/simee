use serde_json::json;

use super::*;
use crate::backend::fake::Scratch;

fn entry(tool: &str, status: &'static str) -> Entry {
    Entry {
        client: "agent".into(),
        tool: tool.into(),
        args: json!({}),
        status,
        duration_ms: 3,
        detail: None,
        admission: None,
        preauthorized: None,
    }
}

fn log_at(dir: &Scratch, max_bytes: u64) -> (AuditLog, PathBuf) {
    let path = dir.0.join("state").join("audit.log");
    (AuditLog::open(Config { path: path.clone(), max_bytes }).expect("open"), path)
}

#[test]
fn secrets_are_removed_by_key_wherever_they_are() {
    let args = json!({
        "device": "d",
        "password": "hunter2",
        "Authorization": "Bearer abc",
        "env": {"API_KEY": "k", "PATH": "/bin", "nested": {"client_secret": "s", "ok": 1}},
        "list": [{"token": "t"}, "fine"],
        "apiKey": null,
        "x-api-key": false,
    });
    let out = redact("exec", &args);
    assert_eq!(out["device"], "d");
    for path in ["/password", "/Authorization", "/env/API_KEY", "/env/nested/client_secret", "/list/0/token", "/apiKey", "/x-api-key"] {
        assert_eq!(out.pointer(path), Some(&json!(REDACTED)), "{path}");
    }
    assert_eq!(out["env"]["PATH"], "/bin");
    assert_eq!(out["env"]["nested"]["ok"], 1);
    assert_eq!(out["list"][1], "fine");
    assert!(!out.to_string().contains("hunter2"));
}

#[test]
fn secrets_are_masked_inside_text() {
    for (text, masked) in [
        ("password=hunter2", "password=[redacted]"),
        ("curl -d 'password: hunter2' x", "curl -d 'password: [redacted]' x"),
        ("a=1&token=abc123&b=2", "a=1&token=[redacted]&b=2"),
        ("TOKEN=abc", "TOKEN=[redacted]"),
        ("Authorization: Bearer abc.def-ghi", "Authorization: [redacted]"),
        ("curl -H 'Authorization: Bearer abc' x", "curl -H 'Authorization: [redacted]' x"),
        ("sent Bearer abc to x", "sent Bearer [redacted] to x"),
        ("https://me:pw@example.com/a/b", "https://[redacted]@example.com/a/b"),
        ("postgres://me:pw@db:5432/x and http://a:b@c", "postgres://[redacted]@db:5432/x and http://[redacted]@c"),
        ("--api_key=abc --other", "--api_key=[redacted] --other"),
        ("secret = \"quoted value\"", "secret = \"[redacted] value\""),
        // Not secrets.
        ("tokens: 5", "tokens: 5"),
        ("the token_count is 3", "the token_count is 3"),
        ("https://example.com/path?x=1", "https://example.com/path?x=1"),
        ("https://example.com/a@b", "https://example.com/a@b"),
        ("nothing here", "nothing here"),
        ("", ""),
        ("password", "password"),
        ("password=", "password="),
        ("bearer", "bearer"),
        ("héllo password=wörld ünïcode", "héllo password=[redacted] ünïcode"),
    ] {
        assert_eq!(scrub_string(text), masked, "{text}");
    }
}

#[test]
fn what_a_tool_carries_as_content_is_kept_by_size_not_by_text() {
    let out = redact("type", &json!({"device": "d", "text": "my password is hunter2"}));
    assert_eq!(out["text"], "[redacted] (22 bytes)");
    assert_eq!(redact("write", &json!({"device": "d", "path": "p", "base64": "QUJD"}))["base64"], "[redacted] (4 bytes)");
    assert_eq!(redact("defaults_write", &json!({"key": "k", "value": "v"}))["value"], "[redacted] (1 bytes)");
    assert_eq!(redact("prefs_batch", &json!({"ops": [{"key": "k", "value": "v"}]}))["ops"], REDACTED);
    assert_eq!(redact("push", &json!({"payload": {"aps": {"alert": "hi"}}}))["payload"], REDACTED);
    assert_eq!(redact("notify", &json!({"name": "a.b", "extras": {"k": "v"}}))["extras"], REDACTED);
    assert_eq!(redact("notify", &json!({"name": "a.b"}))["name"], "a.b");
    // The same word in another tool is an argument like any other.
    assert_eq!(redact("tap", &json!({"text": "kept"}))["text"], "kept");
    assert_eq!(redact("type", &json!({"device": "d"})).get("text"), None);
}

#[test]
fn long_text_is_cut_and_deep_nesting_is_dropped() {
    let long = "x".repeat(10_000);
    let out = redact("write", &json!({"path": long}));
    let kept = out["path"].as_str().expect("path");
    assert!(kept.len() < 300 && kept.contains("[10000 bytes]"), "{kept}");
    let multibyte = "é".repeat(1000);
    assert!(redact("tap", &json!({"s": multibyte}))["s"].as_str().expect("s").starts_with("éé"));
    let mut deep = json!("leaf-secret");
    for _ in 0..40 {
        deep = json!({"a": deep});
    }
    assert!(!redact("tap", &deep).to_string().contains("leaf-secret"));
}

#[cfg(unix)]
#[test]
fn the_log_is_private_and_so_is_its_directory() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new("audit-perms");
    let (log, path) = log_at(&dir, 1 << 20);
    log.record(&entry("tap", status::OK));
    let mode = |p: &Path| std::fs::metadata(p).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().expect("dir")), 0o700);
    drop(log);

    // A file that exists with looser permissions is tightened when it is opened.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let _again = AuditLog::open(Config::new(path.clone())).expect("reopen");
    assert_eq!(mode(&path), 0o600);
}

#[cfg(unix)]
#[test]
fn the_log_is_never_written_through_a_link() {
    let dir = Scratch::new("audit-link");
    let target = dir.0.join("elsewhere");
    std::fs::write(&target, "mine\n").expect("target");
    let path = dir.0.join("audit.log");
    std::os::unix::fs::symlink(&target, &path).expect("link");
    assert!(AuditLog::open(Config::new(path)).is_err(), "opening a link is refused");
    assert_eq!(std::fs::read_to_string(&target).expect("target"), "mine\n");
}

#[test]
fn the_log_is_capped_and_rotated_and_each_file_is_private() {
    let dir = Scratch::new("audit-rotate");
    let (log, path) = log_at(&dir, 600);
    let total = 40;
    for n in 0..total {
        let mut e = entry("tap", status::OK);
        e.args = json!({"n": n});
        log.record(&e);
    }
    let named = |suffix: &str| PathBuf::from(format!("{}{suffix}", path.display()));
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    for file in [path.clone(), named(".1"), named(".2"), named(".3")] {
        assert!(file.is_file(), "{} exists", file.display());
        assert!(size(&file) <= 600, "{} is {} bytes, past the cap", file.display(), size(&file));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).expect("metadata").permissions().mode() & 0o777, 0o600, "{}", file.display());
        }
    }
    assert!(!named(".4").exists(), "at most {KEEP} rotated files");
    // What is kept is the most recent, in order, with nothing torn.
    let kept = query(&path, &Query { limit: Some(1000), ..Query::default() }).expect("query");
    let ns: Vec<u64> = kept.iter().map(|e| e["args"]["n"].as_u64().expect("n")).collect();
    assert!(ns.len() > 10 && ns.len() < total as usize, "{} of {total} kept", ns.len());
    assert_eq!(ns.last(), Some(&(total - 1)), "the newest is there");
    assert!(ns.windows(2).all(|w| w[1] == w[0] + 1), "unbroken, oldest first: {ns:?}");
}

#[test]
fn a_log_that_is_reopened_goes_on_where_it_stopped() {
    let dir = Scratch::new("audit-reopen");
    let (log, path) = log_at(&dir, 1 << 20);
    log.record(&entry("tap", status::OK));
    drop(log);
    let log = AuditLog::open(Config::new(path.clone())).expect("reopen");
    log.record(&entry("swipe", status::ERROR));
    let tools: Vec<String> =
        query(&path, &Query::default()).expect("query").iter().map(|e| e["tool"].as_str().expect("tool").to_owned()).collect();
    assert_eq!(tools, ["tap", "swipe"]);
    assert_eq!(log.path(), path);
}

#[test]
fn the_log_is_queried_by_tool_client_status_and_how_many() {
    let dir = Scratch::new("audit-query");
    let (log, path) = log_at(&dir, 1 << 20);
    for (client, tool, st) in [
        ("a", "tap", status::OK),
        ("b", "tap", status::REFUSED),
        ("a", "erase", status::REFUSED),
        ("b", "erase", status::OK),
        ("a", "tap", status::ERROR),
    ] {
        let mut e = entry(tool, st);
        e.client = client.into();
        log.record(&e);
    }
    let by = |q: Query| -> Vec<(String, String, String)> {
        query(&path, &q)
            .expect("query")
            .iter()
            .map(|e| {
                (
                    e["client"].as_str().unwrap_or("").to_owned(),
                    e["tool"].as_str().unwrap_or("").to_owned(),
                    e["status"].as_str().unwrap_or("").to_owned(),
                )
            })
            .collect()
    };
    assert_eq!(by(Query::default()).len(), 5);
    assert_eq!(by(Query { tool: Some("erase".into()), ..Query::default() }).len(), 2);
    assert_eq!(
        by(Query { client: Some("a".into()), status: Some("refused".into()), ..Query::default() }),
        [("a".into(), "erase".into(), "refused".into())]
    );
    let last_two = by(Query { limit: Some(2), ..Query::default() });
    assert_eq!(last_two.iter().map(|e| e.2.as_str()).collect::<Vec<_>>(), ["ok", "error"], "the most recent two, oldest first");
    assert!(by(Query { tool: Some("nope".into()), ..Query::default() }).is_empty());
    assert_eq!(by(Query { limit: Some(0), ..Query::default() }), []);
}

#[test]
fn a_torn_line_is_skipped_and_a_missing_log_is_an_error() {
    let dir = Scratch::new("audit-torn");
    let (log, path) = log_at(&dir, 1 << 20);
    log.record(&entry("tap", status::OK));
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open")
        .write_all(b"{\"ts_ms\": 1, \"tool\"\nnot json\n[1]\n")
        .expect("write");
    log.record(&entry("swipe", status::OK));
    let tools: Vec<String> =
        query(&path, &Query::default()).expect("query").iter().map(|e| e["tool"].as_str().expect("tool").to_owned()).collect();
    assert_eq!(tools, ["tap", "swipe"]);
    let error = query(&dir.0.join("missing.log"), &Query::default()).expect_err("no log");
    assert!(error.to_string().contains("no audit log at"), "{error}");
}

#[test]
fn an_entry_is_one_line_a_person_can_read() {
    let dir = Scratch::new("audit-describe");
    let (log, path) = log_at(&dir, 1 << 20);
    let mut e = entry("erase", status::REFUSED);
    e.detail = Some("needs confirmation; password=hunter2".into());
    e.args = json!({"device": "d"});
    log.record(&e);
    let entries = query(&path, &Query::default()).expect("query");
    let line = describe(&entries[0]);
    assert!(
        line.contains("agent erase refused 3 ms: needs confirmation; password=[redacted]") && line.ends_with(r#"{"device":"d"}"#),
        "{line}"
    );
    assert!(!std::fs::read_to_string(&path).expect("log").contains("hunter2"), "a detail is scrubbed too");
}

#[test]
fn the_audit_directory_variable_comes_before_the_state_directory() {
    // Absolute on this host: `/audit` has no drive on Windows, so it is relative there.
    let audit = PathBuf::from(if cfg!(windows) { r"C:\audit" } else { "/audit" });
    let state = || Some(PathBuf::from("/state"));
    assert_eq!(path_in(Some(audit.clone().into()), state).expect("a path"), audit.join(FILE));
    assert_eq!(path_in(None, state).expect("a path"), PathBuf::from("/state").join(FILE));
    assert_eq!(path_in(Some("".into()), state).expect("a path"), PathBuf::from("/state").join(FILE), "empty is unset");
    // With the variable set, no state directory is needed.
    assert_eq!(path_in(Some(audit.clone().into()), || None).expect("a path"), audit.join(FILE));
    let none = path_in(None, || None).expect_err("no place");
    assert!(none.to_string().contains("SIMEE_MCP_AUDIT_DIR"), "{none}");
}

#[cfg(unix)]
mod audit_dir_checks {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dir_with(mode: u32) -> Scratch {
        let dir = Scratch::new("auditdir");
        std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(mode)).expect("chmod");
        dir
    }

    #[test]
    fn a_relative_audit_directory_is_refused() {
        let err = path_in(Some("audit".into()), || None).expect_err("relative");
        assert!(err.to_string().contains("absolute"), "{err}");
    }

    #[test]
    fn an_own_private_directory_passes() {
        assert!(check_dir(&dir_with(0o700).0).is_ok());
    }

    #[test]
    fn a_group_or_world_writable_directory_is_refused_with_the_fix() {
        for mode in [0o770, 0o707, 0o777] {
            let dir = dir_with(mode);
            let err = check_dir(&dir.0).expect_err("writable");
            assert!(err.to_string().contains("chmod 700"), "{mode:o}: {err}");
        }
    }

    #[test]
    fn a_directory_someone_else_owns_is_refused() {
        // `/` is root's; skip when the tests run as root.
        if rustix::process::getuid().is_root() {
            return;
        }
        let err = check_dir(Path::new("/")).expect_err("not ours");
        assert!(err.to_string().contains("not owned"), "{err}");
    }

    #[test]
    fn a_missing_directory_is_created_0700_when_the_log_opens() {
        let parent = dir_with(0o700);
        let dir = parent.0.join("audit");
        check_dir(&dir).expect("missing passes");
        AuditLog::open(Config::new(dir.join(FILE))).expect("open");
        assert_eq!(std::fs::metadata(&dir).expect("meta").permissions().mode() & 0o777, 0o700);
    }
}

#[test]
fn the_audit_log_writes_what_sim_core_redacts() {
    // The redactor moved to `sim_core::redact` (#1038): the log's line is that function's output.
    let args = json!({"device": "d", "text": "hunter2", "password": "p", "note": "token=abc"});
    let mut e = entry("type", status::OK);
    e.args = args.clone();
    e.detail = Some("password=hunter2".into());
    let line = e.to_json(1);
    assert_eq!(line["args"], sim_core::redact::redact("type", &args));
    assert_eq!(line["args"], json!({"device": "d", "text": "[redacted] (7 bytes)", "password": REDACTED, "note": "token=[redacted]"}));
    assert_eq!(line["detail"], "password=[redacted]");
}

#[test]
fn an_audit_line_never_holds_a_notification_a_setting_or_a_key_press() {
    // Made-up secrets in parameters the log used to keep whole (#4625); the whole line is searched.
    for (tool, args) in [
        ("notification_post", json!({"device": "d", "title": "code hunter2-made-up", "text": "your code is hunter2-made-up"})),
        ("settings", json!({"device": "d", "action": "put", "key": "k", "value": "hunter2-made-up"})),
        ("intent", json!({"device": "d", "action": "SEND", "extras": {"android.intent.extra.TEXT": "hunter2-made-up"}})),
        ("db_exec", json!({"device": "d", "sql": "insert into t values (?1)", "params": ["hunter2-made-up"]})),
        ("plan_run", json!({"device": "d", "params": {"PIN": "hunter2-made-up"}})),
    ] {
        let mut e = entry(tool, status::OK);
        e.args = args;
        let line = e.to_json(1).to_string();
        assert!(!line.contains("hunter2"), "{tool}: the audit line repeats typed text");
        assert!(line.contains(&format!("\"tool\":\"{tool}\"")), "{tool}: still says what ran");
    }
    let mut key = entry("key", status::OK);
    key.args = json!({"device": "d", "usage": 4242});
    assert!(!key.to_json(1).to_string().contains("4242"), "a key press is a character of typed text");
}

/// #5518: a link that carries a one-time sign-in value.
#[test]
fn a_link_marked_secret_is_logged_by_its_host_and_one_that_is_not_as_sent() {
    let url = "app://acme/login/hunter2-made-up";
    let mut e = entry("open_url", status::ERROR);
    e.args = json!({"device": "d", "url": url, "secret": true});
    e.detail = Some(format!("no app opens {url}"));
    let line = e.to_json(1);
    assert_eq!(line["args"], json!({"device": "d", "url": "app://acme/[redacted]", "secret": "[redacted]"}));
    assert_eq!(line["detail"], "no app opens app://acme/[redacted]");
    assert!(!line.to_string().contains("hunter2"));
    e.args = json!({"device": "d", "url": url});
    assert_eq!(e.to_json(1)["args"], e.args);
}
