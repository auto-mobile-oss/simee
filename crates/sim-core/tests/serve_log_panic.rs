//! A panic under a JSON logger (#4242), in a process of its own: the logger and the panic hook are
//! the process's.

use serde_json::Value;
use simee_core::serve_log::{self, Flags, Settings};

#[test]
fn a_panic_is_one_json_line_in_the_log() {
    let dir = std::env::temp_dir().join(format!("simee-log-panic-{}", std::process::id()));
    let file = dir.join("simee-serve.log");
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !serve_log::log_panic(info) {
            hook(info);
        }
    }));
    assert!(!serve_log::is_json(), "no logger yet");
    let flags = Flags { format: Some("json".into()), sink: Some("file".into()), ..Flags::default() };
    serve_log::init(Settings::resolve(&flags, |_| None).expect("settings"), Some(&file)).expect("the logger");
    let thread = std::thread::Builder::new().name("worker".into()).spawn(|| panic!("it broke\non {}", "two lines")).expect("a thread");
    assert!(thread.join().is_err());
    let text = std::fs::read_to_string(&file).expect("the log");
    std::fs::remove_dir_all(&dir).ok();
    let v: Value = serde_json::from_str(text.trim_end()).expect("one JSON line");
    assert_eq!((v["level"].as_str(), v["target"].as_str(), v["thread"].as_str()), (Some("error"), Some("panic"), Some("worker")), "{v}");
    assert_eq!(v["message"], "panicked: it broke\non two lines");
    assert!(v["location"].as_str().is_some_and(|l| l.contains("serve_log_panic.rs:")), "{v}");
}
