//! `app_compat` (#2589): list Android's compatibility changes, and enable, disable or reset them
//! per app, over `dumpsys platform_compat` and the setters. Two paths (#2428): stock runs `am
//! compat` through the `adb` binary, native runs the service's own `cmd platform_compat` through
//! simee's adb client. `target_sdk:N` expands to every change a target bump to N turns on, so a
//! test previews "this app targeting N" without rebuilding it. The commands and the reading of
//! their output are `sim_core::compat`'s.
//!
//! Each override should become a mutation-journal entry of kind `compat:<package>:<change>`,
//! reverted on release (#2462, waiting on the journal): [`journal_override`] is where that
//! happens; until it lands, overrides stay until `reset`.

use serde_json::{Value, json};
use sim_android::compat::Transport;
use sim_android::{Android, Device, apps::Adb};
use sim_core::compat::{self as compat, Action, Change, Selector, Tool};
use sim_core::fault::Argv;

use crate::params::{need_str, str_param};

/// One `app_compat` call, its parameters checked.
#[derive(Debug, PartialEq)]
pub(crate) enum Plan {
    List { package: Option<String>, filter: Option<Selector> },
    Set { action: Action, package: String, change: Option<Selector> },
}

/// The parameters of a call as a [`Plan`], checked before adb is looked for.
pub(crate) fn parse(p: &Value) -> Result<Plan, String> {
    let action = need_str(p, "action")?;
    let package = match str_param(p, "bundle_id") {
        Some(b) => Some(sim_android::apps::package_name(b)?.to_owned()),
        None => None,
    };
    let change = str_param(p, "change").map(Selector::parse).transpose()?;
    let action = match action {
        "list" => return Ok(Plan::List { package, filter: change }),
        "enable" => Action::Enable,
        "disable" => Action::Disable,
        "reset" => Action::Reset,
        other => return Err(format!("unknown action `{other}` (list, enable, disable or reset)")),
    };
    let package = package.ok_or_else(|| format!("{} needs `bundle_id`", action.word()))?;
    if change.is_none() && action != Action::Reset {
        return Err(format!("{} needs `change`: a change id or name, or target_sdk:N", action.word()));
    }
    Ok(Plan::Set { action, package, change })
}

/// Where an override becomes a mutation-journal entry of kind `kind` (`compat:<package>:<change>`),
/// reverted on release (#2462). No journal exists yet: the override stays until a `reset`.
fn journal_override(_kind: &str, _action: Action) {}

/// A change as the platform is told it, with its name when the dump gave one.
type Target = (String, Option<String>);

/// Runs one command on a transport: whether it exited 0 and its output.
type Runner<'a> = &'a dyn Fn(&Argv) -> Result<(bool, String), String>;

fn change_json(c: &Change, package: Option<&str>) -> Value {
    json!({
        "id": c.id,
        "name": c.name,
        "enable_since_target_sdk": c.enable_since_target_sdk,
        "disabled": c.disabled,
        "logging_only": c.logging_only,
        "overridable": c.overridable,
        "override": package.and_then(|p| c.override_for(p)),
    })
}

fn dump(run: Runner<'_>) -> Result<Vec<Change>, String> {
    let (_, out) = run(&compat::dump())?;
    let all = compat::parse_changes(&out);
    if all.is_empty() {
        return Err(format!("`dumpsys platform_compat` listed no changes: {}", out.lines().next().unwrap_or("no output").trim()));
    }
    Ok(all)
}

/// Carries out a [`Plan`] with `tool`'s commands on `run`.
pub(crate) fn apply(run: Runner<'_>, tool: Tool, plan: &Plan) -> Result<Value, String> {
    match plan {
        Plan::List { package, filter } => {
            let all = dump(run)?;
            let shown: Vec<&Change> = match filter {
                Some(f) => f.expand(&all),
                None => all.iter().collect(),
            };
            let changes: Vec<Value> = shown.iter().map(|c| change_json(c, package.as_deref())).collect();
            Ok(json!({"bundle_id": package, "count": changes.len(), "changes": changes}))
        }
        Plan::Set { action, package, change } => {
            // (the change as the platform is told it, its name when known)
            let targets: Vec<Target> = match change {
                None => Vec::new(),
                Some(sel @ Selector::TargetSdk(n)) => {
                    let all = dump(run)?;
                    let picked = sel.expand(&all);
                    if picked.is_empty() {
                        return Err(format!("no change turns on at target SDK {n} on this device"));
                    }
                    picked.iter().map(|c| (c.id.to_string(), c.name.clone())).collect()
                }
                Some(Selector::One(text)) => vec![(text.clone(), None)],
            };
            let mut done = Vec::new();
            let commands: Vec<(Argv, Option<Target>)> = if targets.is_empty() {
                vec![(compat::reset_all(tool, package), None)]
            } else {
                targets.into_iter().map(|t| (compat::set(tool, *action, &t.0, package), Some(t))).collect()
            };
            for (argv, target) in commands {
                let said = run(&argv).and_then(|(_, out)| compat::setter_result(&out));
                match said {
                    Ok(result) => {
                        let id = target.as_ref().map_or("all", |t| t.0.as_str());
                        journal_override(&format!("compat:{package}:{id}"), *action);
                        done.push(json!({"change": id, "name": target.as_ref().and_then(|t| t.1.clone()), "result": result}));
                    }
                    Err(why) => {
                        let applied = done.len();
                        return Err(format!("`{}` failed: {why} ({applied} change(s) set before it)", argv.join(" ")));
                    }
                }
            }
            // The platform stops the app's process when an override changes: a running app must be launched again to see it.
            Ok(json!({"action": action.word(), "bundle_id": package, "changes": done, "app_killed": true}))
        }
    }
}

/// A path's check, before anything reaches the device: the parameters read, and `transport` can
/// run on this device.
pub(crate) fn ready(android: &Android, d: &Device, transport: Transport, p: &Value) -> Result<(Adb, Plan), String> {
    let plan = parse(p)?;
    let adb = d.adb(android)?;
    adb.can_run_on(transport)?;
    Ok((adb, plan))
}

/// The native path: `cmd platform_compat` over simee's own adb client.
pub(crate) fn native(adb: &Adb, plan: &Plan) -> Result<Value, String> {
    apply(&|argv| adb.shell_argv(Transport::Native, argv), Tool::Cmd, plan)
}

/// The stock path: `am compat` through the `adb` binary.
pub(crate) fn stock(adb: &Adb, plan: &Plan) -> Result<Value, String> {
    apply(&|argv| adb.shell_argv(Transport::Stock, argv), Tool::Am, plan)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const DUMP: &str = "\
ChangeId(135634846; name=DOWNSCALED; enableSinceTargetSdk=29)
ChangeId(174042980; name=RESTRICT_STORAGE_ACCESS_FRAMEWORK; enableSinceTargetSdk=36; packageOverrides={com.example.app=false})
ChangeId(300; name=LOCAL_NETWORK; enableSinceTargetSdk=36)
ChangeId(400; name=LOG_ONLY; enableSinceTargetSdk=36; loggingOnly)
";

    /// A guest that answers the dump, and a setter by its words; every command is kept.
    struct Guest {
        ran: RefCell<Vec<String>>,
        refuse: Option<&'static str>,
    }

    impl Guest {
        fn new() -> Guest {
            Guest { ran: RefCell::new(Vec::new()), refuse: None }
        }
        fn run(&self, argv: &Argv) -> Result<(bool, String), String> {
            let line = argv.join(" ");
            self.ran.borrow_mut().push(line.clone());
            if argv[0] == "dumpsys" {
                return Ok((true, DUMP.to_owned()));
            }
            if self.refuse.is_some_and(|r| line.contains(r)) {
                return Ok((false, "Cannot override a change on a non-debuggable app\n".to_owned()));
            }
            let verb = &argv[2];
            let id = argv.get(3).filter(|_| verb != "reset-all");
            Ok((
                true,
                match (verb.as_str(), id) {
                    ("enable", Some(id)) => format!("Enabled change {id} for {}.\n", argv[4]),
                    ("disable", Some(id)) => format!("Disabled change {id} for {}.\n", argv[4]),
                    ("reset", Some(id)) => format!("Reset change {id} for {}.\n", argv[4]),
                    _ => format!("Reset all compat changes for {}.\n", argv[3]),
                },
            ))
        }
    }

    fn go(g: &Guest, tool: Tool, p: Value) -> Result<Value, String> {
        apply(&|a| g.run(a), tool, &parse(&p)?)
    }

    #[test]
    fn parameters_are_checked() {
        assert!(parse(&json!({})).expect_err("refused").contains("action"));
        assert!(parse(&json!({"action": "toggle"})).expect_err("refused").contains("unknown action"));
        assert!(parse(&json!({"action": "enable", "change": "X"})).expect_err("refused").contains("needs `bundle_id`"));
        assert!(parse(&json!({"action": "enable", "bundle_id": "com.a"})).expect_err("refused").contains("needs `change`"));
        assert!(parse(&json!({"action": "enable", "bundle_id": "com.a", "change": "target_sdk:x"})).is_err());
        assert!(parse(&json!({"action": "reset", "bundle_id": "com.a"})).is_ok());
        assert!(parse(&json!({"action": "list"})).is_ok());
    }

    #[test]
    fn list_shows_each_change_and_the_apps_override() {
        let g = Guest::new();
        let out = go(&g, Tool::Cmd, json!({"action": "list", "bundle_id": "com.example.app"})).expect("list");
        assert_eq!(out["count"], 4);
        let rsa = &out["changes"][1];
        assert_eq!((rsa["name"].as_str(), rsa["override"].as_bool()), (Some("RESTRICT_STORAGE_ACCESS_FRAMEWORK"), Some(false)));
        assert!(out["changes"][0]["override"].is_null());
        let one = go(&g, Tool::Cmd, json!({"action": "list", "change": "target_sdk:36"})).expect("filtered");
        assert_eq!(one["count"], 2, "the logging-only change isn't one a target turns on");
    }

    #[test]
    fn enable_by_name_goes_to_the_platform_as_given() {
        let g = Guest::new();
        let out = go(&g, Tool::Am, json!({"action": "enable", "bundle_id": "com.a", "change": "DOWNSCALED"})).expect("enable");
        assert_eq!(*g.ran.borrow(), ["am compat enable DOWNSCALED com.a"]);
        assert_eq!(out["changes"][0]["result"], "Enabled change DOWNSCALED for com.a.");
        assert_eq!(out["app_killed"], true);
    }

    #[test]
    fn a_target_expands_to_each_change_it_turns_on() {
        let g = Guest::new();
        let out = go(&g, Tool::Cmd, json!({"action": "enable", "bundle_id": "com.a", "change": "target_sdk:36"})).expect("expand");
        assert_eq!(
            *g.ran.borrow(),
            ["dumpsys platform_compat", "cmd platform_compat enable 174042980 com.a", "cmd platform_compat enable 300 com.a"]
        );
        assert_eq!(out["changes"][1]["name"], "LOCAL_NETWORK");
        let none = go(&g, Tool::Cmd, json!({"action": "disable", "bundle_id": "com.a", "change": "target_sdk:99"})).expect_err("refused");
        assert!(none.contains("no change turns on at target SDK 99"), "{none}");
    }

    #[test]
    fn reset_without_a_change_clears_the_app() {
        let g = Guest::new();
        go(&g, Tool::Cmd, json!({"action": "reset", "bundle_id": "com.a"})).expect("reset");
        assert_eq!(*g.ran.borrow(), ["cmd platform_compat reset-all com.a"]);
    }

    #[test]
    fn a_refusal_is_an_error_naming_the_command_and_progress() {
        let mut g = Guest::new();
        g.refuse = Some(" 300 ");
        let e = go(&g, Tool::Cmd, json!({"action": "enable", "bundle_id": "com.a", "change": "target_sdk:36"})).expect_err("refused");
        assert!(e.contains("enable 300 com.a") && e.contains("non-debuggable") && e.contains("1 change(s) set before"), "{e}");
    }

    #[test]
    fn an_empty_dump_is_not_an_empty_list() {
        let run = |_: &Argv| Ok((true, "Can't find service: platform_compat\n".to_owned()));
        let e = apply(&run, Tool::Am, &parse(&json!({"action": "list"})).expect("plan")).expect_err("refused");
        assert!(e.contains("listed no changes") && e.contains("Can't find service"), "{e}");
    }
}
