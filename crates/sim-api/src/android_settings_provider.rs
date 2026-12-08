//! `settings` on Android (#2444): get, put, delete and list a key of the settings provider's
//! system, secure or global table, for the default user or the one `user` names. Two backends
//! (#2428): stock is adb's `settings` command (`sim_android::settings`); native, the guest
//! channel's settings provider call, isn't built yet (`backend::DECLARED` says missing), so
//! `auto` runs stock. put and delete read the key back, and a reading that isn't what they did
//! is an error. The request and the reading of the output are `sim_core::settings_provider`'s.

use serde_json::{Value, json};
use sim_core::settings_provider::{self as provider, Action, Request, User};

use crate::params::need_str;

/// Runs the guest's `settings` command with exactly these arguments: what it printed, or why it
/// failed.
pub(crate) trait SettingsCmd {
    fn settings(&self, args: &[String]) -> Result<String, String>;
}

impl SettingsCmd for sim_android::apps::Adb {
    fn settings(&self, args: &[String]) -> Result<String, String> {
        sim_android::apps::Adb::settings(self, args)
    }
}

/// The call's parameters, checked before anything reaches the device.
pub(crate) fn parse(p: &Value) -> Result<Request, String> {
    let (action, namespace) = (need_str(p, "action")?, need_str(p, "namespace")?);
    let user = p.get("user").filter(|v| !v.is_null()).map(User::parse).transpose()?;
    let key = match p.get("key").filter(|v| !v.is_null()) {
        Some(v) => Some(v.as_str().ok_or_else(|| format!("key must be a string, not {v}"))?),
        None => None,
    };
    Request::parse(action, namespace, key, p.get("value"), user)
}

/// Carries out `req` with `sh`.
pub(crate) fn run(sh: &impl SettingsCmd, req: &Request) -> Result<Value, String> {
    let mut out = json!({"namespace": req.namespace.as_str()});
    if let Some(user) = &req.user {
        out["user"] = user.to_json();
    }
    match &req.action {
        Action::Get { key } => {
            out["key"] = json!(key);
            out["value"] = json!(provider::parse_get(&sh.settings(&req.args())?));
        }
        Action::Put { key, value } => {
            sh.settings(&req.args())?;
            let now = read_back(sh, req)?;
            if now.as_deref() != Some(value.as_str()) {
                return Err(format!(
                    "{}/{key} reads {} after putting {value:?}",
                    req.namespace.as_str(),
                    now.map_or("null".to_owned(), |v| format!("{v:?}"))
                ));
            }
            out["key"] = json!(key);
            out["value"] = json!(value);
        }
        Action::Delete { key } => {
            let deleted = provider::parse_deleted(&sh.settings(&req.args())?);
            if let Some(left) = read_back(sh, req)? {
                return Err(format!("{}/{key} still reads {left:?} after delete", req.namespace.as_str()));
            }
            out["key"] = json!(key);
            out["value"] = Value::Null;
            // Whether there was a row to delete, as the command counted it (null if it didn't say).
            out["deleted"] = json!(deleted.map(|n| n > 0));
        }
        Action::List => {
            let rows = provider::parse_list(&sh.settings(&req.args())?);
            out["count"] = json!(rows.len());
            out["settings"] = json!(rows);
        }
    }
    Ok(out)
}

/// The value of the key `req` names, read again after a put or delete.
fn read_back(sh: &impl SettingsCmd, req: &Request) -> Result<Option<String>, String> {
    let args = req.read_back_args().ok_or("list reads nothing back")?;
    sh.settings(&args).map(|o| provider::parse_get(&o))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    /// A guest's `settings` command over per-user tables, printing what an API 36 guest prints.
    #[derive(Default)]
    struct Guest {
        log: RefCell<Vec<String>>,
        rows: RefCell<BTreeMap<(u32, String, String), String>>,
        /// A put that the provider ignores (a key the system resets at once).
        inert: bool,
    }

    impl SettingsCmd for Guest {
        fn settings(&self, args: &[String]) -> Result<String, String> {
            self.log.borrow_mut().push(provider::command_line(args));
            let w: Vec<&str> = args.iter().map(String::as_str).collect();
            let (user, w) = match w.as_slice() {
                ["--user", "current", rest @ ..] => (0, rest),
                ["--user", "0", rest @ ..] => (0, rest),
                ["--user", "10", rest @ ..] => (10, rest),
                ["--user", u, ..] => return Err(format!("`settings` failed: Invalid user: {u}")),
                rest => (0, rest),
            };
            let row = |ns: &str, k: &str| (user, ns.to_owned(), k.to_owned());
            let mut rows = self.rows.borrow_mut();
            Ok(match w {
                ["get", ns, k] => rows.get(&row(ns, k)).cloned().unwrap_or("null".into()) + "\n",
                ["put", ns, k, v] => {
                    if !self.inert {
                        rows.insert(row(ns, k), (*v).to_owned());
                    }
                    String::new()
                }
                ["delete", ns, k] => format!("Deleted {} rows\n", u8::from(rows.remove(&row(ns, k)).is_some())),
                ["list", ns] => {
                    rows.iter().filter(|((u, n, _), _)| *u == user && n == ns).map(|((_, _, k), v)| format!("{k}={v}\n")).collect()
                }
                _ => return Err(format!("fake guest: {w:?}")),
            })
        }
    }

    fn go(g: &Guest, p: Value) -> Result<Value, String> {
        run(g, &parse(&p)?)
    }

    #[test]
    fn put_get_list_and_delete_round_trip_per_namespace_and_user() {
        let g = Guest::default();
        let put = go(&g, json!({"action": "put", "namespace": "global", "key": "simee_t", "value": "a b"})).expect("put");
        assert_eq!(put, json!({"namespace": "global", "key": "simee_t", "value": "a b"}));
        assert_eq!(go(&g, json!({"action": "get", "namespace": "global", "key": "simee_t"})).expect("get")["value"], "a b");
        assert_eq!(go(&g, json!({"action": "get", "namespace": "secure", "key": "simee_t"})).expect("other table")["value"], Value::Null);
        let as_ten = json!({"action": "put", "namespace": "secure", "key": "simee_t", "value": 5, "user": 10});
        assert_eq!(go(&g, as_ten).expect("user 10"), json!({"namespace": "secure", "user": 10, "key": "simee_t", "value": "5"}));
        let other_user = go(&g, json!({"action": "get", "namespace": "secure", "key": "simee_t", "user": "0"})).expect("user 0");
        assert_eq!((&other_user["value"], &other_user["user"]), (&Value::Null, &json!(0)), "users keep their own tables");
        let list = go(&g, json!({"action": "list", "namespace": "secure", "user": "10"})).expect("list");
        assert_eq!(list, json!({"namespace": "secure", "user": 10, "count": 1, "settings": {"simee_t": "5"}}));
        let del = go(&g, json!({"action": "delete", "namespace": "global", "key": "simee_t"})).expect("delete");
        assert_eq!(del, json!({"namespace": "global", "key": "simee_t", "value": null, "deleted": true}));
        let again = go(&g, json!({"action": "delete", "namespace": "global", "key": "simee_t"})).expect("delete again");
        assert_eq!(again["deleted"], false, "nothing left to delete isn't an error");
        assert_eq!(
            g.log.borrow().as_slice(),
            [
                "settings put global simee_t 'a b'",
                "settings get global simee_t",
                "settings get global simee_t",
                "settings get secure simee_t",
                "settings --user 10 put secure simee_t 5",
                "settings --user 10 get secure simee_t",
                "settings --user 0 get secure simee_t",
                "settings --user 10 list secure",
                "settings delete global simee_t",
                "settings get global simee_t",
                "settings delete global simee_t",
                "settings get global simee_t",
            ]
        );
    }

    #[test]
    fn a_put_that_does_not_read_back_is_an_error() {
        let g = Guest { inert: true, ..Guest::default() };
        let e = go(&g, json!({"action": "put", "namespace": "system", "key": "k", "value": "1"})).expect_err("ignored");
        assert_eq!(e, r#"system/k reads null after putting "1""#);
    }

    #[test]
    fn parameters_are_checked_before_the_device_is_asked() {
        let g = Guest::default();
        for (p, want) in [
            (json!({"namespace": "global"}), "parameter `action`"),
            (json!({"action": "get", "namespace": "global", "key": 3}), "key must be a string"),
            (json!({"action": "list", "namespace": "global", "user": "all"}), "user must be"),
            (json!({"action": "list", "namespace": "device"}), "namespace must be one of"),
        ] {
            let e = go(&g, p.clone()).expect_err("refused");
            assert!(e.contains(want), "{p}: {e}");
        }
        assert!(g.log.borrow().is_empty());
        let e = go(&g, json!({"action": "list", "namespace": "global", "user": 11})).expect_err("no such user");
        assert!(e.contains("Invalid user: 11"), "{e}");
    }
}
