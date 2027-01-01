//! `intent {dry_run: true}` (#4966): which activities, services or receivers would take an intent, and
//! what starting it would open, from the package manager's own `cmd package query-activities`,
//! `resolve-activity`, `query-services` and `query-receivers`. Nothing is sent. Pure: the commands'
//! words and the reading of what they print; running them is `sim_api`'s.

use serde_json::{Value, json};

use crate::intent::{Intent, Kind, User, quote};

/// The commands that answer for `intent`, each as `cmd package`'s arguments: who can take it, and for
/// a start what the system would open. Its extras are left out: they play no part.
pub fn queries(intent: &Intent) -> Result<Vec<Vec<String>>, String> {
    if intent.user == Some(User::All) {
        return Err("`dry_run` asks for one user: give a user id or `current`, not `all`".into());
    }
    if intent.wait {
        return Err("`dry_run` starts nothing to `wait` for".into());
    }
    let verbs: &[&str] = match intent.kind {
        Kind::Start => &["query-activities", "resolve-activity"],
        Kind::Service => &["query-services"],
        Kind::Broadcast => &["query-receivers"],
    };
    let mut asked = Intent { extras: Vec::new(), ..intent.clone() };
    // A start reaches only filters with this category, though the intent doesn't carry it.
    let default = "android.intent.category.DEFAULT";
    if intent.kind == Kind::Start && intent.component.is_none() && !asked.categories.iter().any(|c| c == default) {
        asked.categories.push(default.into());
    }
    // `am start ...` without its first two words.
    let words = asked.argv().split_off(2);
    Ok(verbs
        .iter()
        .map(|v| [*v, "--brief", "--components"].map(str::to_owned).into_iter().chain(words.iter().cloned()).collect())
        .collect())
}

/// One of [`queries`] as a line for the guest's shell.
pub fn line(query: &[String]) -> String {
    let words = query.iter().enumerate().map(|(i, w)| if i < 3 || w.starts_with('-') { w.clone() } else { quote(w) });
    format!("cmd package {}", words.collect::<Vec<_>>().join(" "))
}

/// The components a query printed, as package and full class name, in the system's order. It prints one
/// `package/class` a line, or `No activities found`; anything else is its error.
pub fn components(out: &str) -> Result<Vec<(String, String)>, String> {
    let mut found = Vec::new();
    for l in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match l.split_once('/') {
            Some((package, class)) if !l.contains(char::is_whitespace) => {
                let class = if class.starts_with('.') { format!("{package}{class}") } else { class.to_owned() };
                let one = (package.to_owned(), class);
                if !found.contains(&one) {
                    found.push(one);
                }
            }
            _ if l.starts_with("No ") && l.ends_with(" found") => {}
            _ => return Err(out.trim().to_owned()),
        }
    }
    Ok(found)
}

/// The answer, from what each of [`queries`] printed: `handlers`, and for a start `resolved` (what
/// would open), `preferred` (the handler it opens without asking) and `chooser` (it asks which).
pub fn answer(intent: &Intent, printed: &[String]) -> Result<Value, String> {
    let lines: Vec<String> = queries(intent)?.iter().map(|q| line(q)).collect();
    let read = |i: usize| -> Result<Vec<(String, String)>, String> {
        let what = lines.get(i).map_or("", String::as_str);
        components(printed.get(i).ok_or("a query is missing")?).map_err(|e| format!("`{what}`: {e}"))
    };
    let what = match intent.kind {
        Kind::Start => "activity",
        Kind::Service => "service",
        Kind::Broadcast => "receiver",
    };
    let shown = |(package, class): &(String, String)| json!({"package": package, what: class});
    let handlers = read(0)?;
    let mut v = json!({"kind": intent.kind.name(), "dry_run": true, "command": lines.join("; "),
        "handlers": handlers.iter().map(shown).collect::<Vec<_>>()});
    if intent.kind == Kind::Start {
        // Something that isn't a handler is the system's "Open with".
        let resolved = read(1)?.into_iter().next();
        let preferred = resolved.as_ref().filter(|r| handlers.contains(r));
        v["resolved"] = resolved.as_ref().map_or(Value::Null, shown);
        v["preferred"] = preferred.map_or(Value::Null, shown);
        v["chooser"] = json!(resolved.is_some() && preferred.is_none());
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent(p: Value) -> Intent {
        Intent::parse(&p).expect("parses")
    }

    #[test]
    fn a_link_asks_who_takes_it_and_what_opens() {
        let i = intent(json!({"action": "android.intent.action.VIEW", "data": "https://a.b/?x=1&y='", "extras": {"k": "v"}, "user": 10}));
        let lines: Vec<String> = queries(&i).expect("queries").iter().map(|q| line(q)).collect();
        let rest = concat!(
            "--brief --components -a 'android.intent.action.VIEW' -d 'https://a.b/?x=1&y='\\''' ",
            "-c 'android.intent.category.DEFAULT' --user '10'"
        );
        assert_eq!(lines, [format!("cmd package query-activities {rest}"), format!("cmd package resolve-activity {rest}")]);
        let own = intent(json!({"component": "a.b/.C"}));
        assert_eq!(line(&queries(&own).expect("queries")[0]), "cmd package query-activities --brief --components -n 'a.b/.C'");
        for refused in [json!({"action": "a.B", "user": "all"}), json!({"action": "a.B", "wait": true})] {
            assert!(queries(&intent(refused)).expect_err("refused").contains("dry_run"));
        }
    }

    /// What API 35 printed for a YouTube link: two apps, and the system's chooser.
    #[test]
    fn two_handlers_bring_up_the_chooser_and_a_default_does_not() {
        let i = intent(json!({"action": "android.intent.action.VIEW", "data": "https://www.youtube.com/watch?v=x"}));
        let both = "com.google.android.youtube/.UrlActivity\ncom.android.chrome/com.google.android.apps.chrome.IntentDispatcher\n";
        let v = answer(&i, &[both.into(), "android/com.android.internal.app.ResolverActivity\n".into()]).expect("answer");
        let youtube = json!({"package": "com.google.android.youtube", "activity": "com.google.android.youtube.UrlActivity"});
        assert_eq!((&v["chooser"], &v["preferred"], &v["handlers"][0]), (&json!(true), &Value::Null, &youtube), "{v}");
        assert_eq!(v["resolved"]["activity"], "com.android.internal.app.ResolverActivity");
        let v = answer(&i, &[both.into(), "com.google.android.youtube/.UrlActivity\n".into()]).expect("answer");
        assert_eq!((&v["chooser"], &v["preferred"], &v["resolved"]), (&json!(false), &youtube, &youtube), "{v}");
        let v = answer(&i, &["No activities found\n".into(), "No activity found\n".into()]).expect("answer");
        assert_eq!((&v["chooser"], &v["resolved"], &v["handlers"]), (&json!(false), &Value::Null, &json!([])), "{v}");
        let e = answer(&i, &["java.lang.SecurityException: Shell does not have permission\n".into(), String::new()]).expect_err("refused");
        assert!(e.contains("query-activities") && e.contains("SecurityException"), "{e}");
    }

    #[test]
    fn services_and_receivers_name_who_would_get_it() {
        let i = intent(json!({"kind": "service", "action": "android.view.InputMethod"}));
        assert_eq!(queries(&i).expect("queries").len(), 1);
        let v = answer(&i, &["a.b/.Ime\na.b/.Ime\n".into()]).expect("answer");
        assert_eq!((&v["handlers"], v.get("resolved")), (&json!([{"package": "a.b", "service": "a.b.Ime"}]), None), "{v}");
        let i = intent(json!({"kind": "broadcast", "action": "a.PING"}));
        assert_eq!(answer(&i, &["a.b/c.D\n".into()]).expect("answer")["handlers"], json!([{"package": "a.b", "receiver": "c.D"}]));
    }
}
