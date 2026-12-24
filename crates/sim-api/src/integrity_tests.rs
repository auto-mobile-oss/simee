use std::cell::RefCell;

use super::*;

/// A phone with an `su`, whose apps' view is what the last script made of it.
struct Phone {
    root: bool,
    over: RefCell<Overrides>,
    permissive: std::cell::Cell<bool>,
}

impl Phone {
    fn new(root: bool) -> Phone {
        Phone { root, over: RefCell::default(), permissive: std::cell::Cell::new(false) }
    }
}

impl Shell for Phone {
    fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
        let line = argv.join(" ");
        let words: Vec<&str> = argv.iter().map(String::as_str).filter(|w| !matches!(*w, "su" | "0")).collect();
        let out = match words[..] {
            ["getenforce"] => if self.permissive.get() { "Permissive" } else { "Enforcing" }.to_owned(),
            ["setenforce"] | ["setenforce", _] => {
                self.permissive.set(line.ends_with(" 0"));
                String::new()
            }
            ["sh", "-c", script] if script.starts_with("echo @props") => {
                let base = ["/system/xbin/su", "/system/etc/security/otacerts.zip"];
                let over = self.over.borrow();
                let mut apps: Vec<&str> = base.into_iter().filter(|p| over.get(*p) != Some(&false)).collect();
                apps.extend(over.iter().filter(|(_, there)| **there).map(|(p, _)| p.as_str()));
                let marks: String = over.iter().map(|(p, t)| format!("{}{p}\n", if *t { '+' } else { '-' })).collect();
                format!(
                    "@props\nro.debuggable=1\n@selinux\n{}\n@base\n{}\n@apps\n{}\n@dirs\n/system/xbin\n/system/app\n/system/etc/security\n@overrides\n{marks}@end\n",
                    if self.permissive.get() { "Permissive" } else { "Enforcing" },
                    base.join("\n"),
                    apps.join("\n")
                )
            }
            ["sh", "-c", script] if script.starts_with("fail()") => {
                let marks = script.split("echo '").skip(1).filter_map(|s| s.split('\'').next());
                *self.over.borrow_mut() = marks
                    .filter_map(|m| {
                        m.strip_prefix('+').map(|p| (p.to_owned(), true)).or(m.strip_prefix('-').map(|p| (p.to_owned(), false)))
                    })
                    .collect();
                String::new()
            }
            _ => String::new(),
        };
        Ok((out, Some(0)))
    }

    fn root_prefix(&self) -> Result<Vec<String>, String> {
        if self.root { Ok(vec!["su".into(), "0".into()]) } else { Err("a user build".into()) }
    }
}

fn ask(phone: &Phone, path: &Path, p: Value) -> Result<Value, String> {
    call(phone, Some(path), &Request::parse(&p).expect("request"))
}

#[test]
fn signs_of_root_go_and_come_and_a_reset_leaves_none_of_it() {
    let phone = Phone::new(true);
    let path = crate::TestStore::new("integrity", |dir| dir.join("fault.json"));
    let active =
        |r: &Value, id: &str| r["signals"].as_array().expect("signals").iter().any(|s| s["id"] == id && s["active"] == json!(true));
    let hidden = ask(&phone, &path, json!({"preset": "minimally-detectable"})).expect("hidden");
    assert_eq!((&hidden["changed"], &hidden["unchanged"], &hidden["seen_by"]), (&json!(["su-binary"]), &json!([]), &json!("apps")));
    assert!(!active(&hidden, "su-binary") && hidden["note"].is_string());

    let shown = ask(&phone, &path, json!({"preset": "maximally-detectable", "signals": {"debuggable-build": "off"}})).expect("shown");
    assert_eq!(shown["changed"], json!(["su-binary", "superuser-apk", "selinux-permissive"]));
    assert_eq!(shown["unchanged"], json!(["debuggable-build"]), "the image's own");
    assert!(read_record(Some(&path)).expect("record").selinux_permissive);

    let back = ask(&phone, &path, json!({"reset": true})).expect("reset");
    assert_eq!(back["changed"], json!(["superuser-apk", "selinux-permissive"]));
    assert!(phone.over.borrow().is_empty() && read_record(Some(&path)).expect("record").is_empty());
}

#[test]
fn without_root_it_reads_and_changes_nothing() {
    let phone = Phone::new(false);
    let path = crate::TestStore::new("integrity-user", |dir| dir.join("fault.json"));
    assert_eq!(ask(&phone, &path, json!({})).expect("read")["seen_by"], "adb");
    let e = ask(&phone, &path, json!({"signals": {"superuser-apk": "on"}})).expect_err("no root");
    assert!(e.contains("needs root: a user build"), "{e}");
}
