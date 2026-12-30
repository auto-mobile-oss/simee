#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::json;
use sim_core::form_factor::FormFactor;

use super::include::{MAX_INCLUDE_DEPTH, resolve};
use super::*;

/// Files by root-relative id.
struct Mem(BTreeMap<String, String>);

impl Mem {
    fn new(files: &[(&str, &str)]) -> Mem {
        Mem(files.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
    }
}

impl Loader for Mem {
    fn read(&mut self, id: &str) -> Result<String, String> {
        self.0.get(id).cloned().ok_or_else(|| format!("`{id}` does not exist"))
    }
}

fn expand(files: &[(&str, &str)]) -> Result<Plan, PlanError> {
    let mut m = Mem::new(files);
    let main = m.read("main.yaml").unwrap();
    Plan::parse(&main).unwrap().expand_includes("main.yaml", &mut m)
}

const MAIN: &str = "name: main
steps:
  - tool: homeScreen
  - include: flows/login.yaml
    params: { user: ada, tries: 3 }
  - tool: observe
";

const LOGIN: &str = "name: login
steps:
  - tool: inputText
    text: '${user}'
    label: sign in ${user} (${tries}) ${keep}
  - include: ../common/wait.yaml
";

const WAIT: &str = "name: wait
requires: { platform: android }
steps:
  - tool: observe
";

#[test]
fn includes_expand_in_place_and_name_their_file() {
    let p = expand(&[("main.yaml", MAIN), ("flows/login.yaml", LOGIN), ("common/wait.yaml", WAIT)]).unwrap();
    let tools: Vec<_> = p.steps.iter().map(|s| (s.tool.as_str(), s.source.as_deref())).collect();
    assert_eq!(
        tools,
        [("homeScreen", None), ("inputText", Some("flows/login.yaml")), ("observe", Some("common/wait.yaml")), ("observe", None)]
    );
    // Parameters fill the included steps; a name the include doesn't give stays for the run.
    assert_eq!(p.steps[1].params["text"], "ada");
    assert_eq!(p.steps[1].label.as_deref(), Some("sign in ada (3) ${keep}"));
    // The included plan's `requires:` guards what it brought; the including plan's steps stay free.
    assert!(p.steps[0].guards.is_empty() && p.steps[1].guards.is_empty() && p.steps[3].guards.is_empty());
    let Guard::Requires { file, .. } = &p.steps[2].guards[0] else { panic!("a requires") };
    assert_eq!(file, "common/wait.yaml");
    // Positions are those of the file the step is in.
    assert_eq!(p.steps[1].at.line, 3);
}

#[test]
fn an_unexpanded_include_maps_to_a_named_error() {
    let e = Plan::parse(MAIN).unwrap().map(None).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unsupported { tool: "include".into() });
    assert!(e.message.contains("flows/login.yaml") && e.line == 4, "{e}");
}

#[test]
fn a_when_on_an_include_guards_everything_it_brought() {
    let main = "name: m\nsteps:\n  - include: a.yaml\n    when: { formFactor: tablet }\n";
    let a = "name: a\nsteps:\n  - tool: homeScreen\n  - tool: observe\n    when: { platform: ios }\n";
    let p = expand(&[("main.yaml", main), ("a.yaml", a)]).unwrap();
    assert_eq!((p.steps[0].guards.len(), p.steps[1].guards.len()), (1, 2));
    let Guard::When(w) = &p.steps[0].guards[0] else { panic!() };
    assert_eq!(w.form_factor, [FormFactor::Tablet]);
}

#[test]
fn an_included_plans_secrets_join_the_plan() {
    let a = "name: a\nsecretParameters: [PIN]\nsteps:\n  - tool: homeScreen\n";
    let main = "name: m\nsecretParameters: [KEY]\nsteps:\n  - include: a.yaml\n";
    let p = expand(&[("main.yaml", main), ("a.yaml", a)]).unwrap();
    assert_eq!(p.secret_parameters, ["KEY", "PIN"]);
}

#[test]
fn a_cycle_is_refused_with_its_chain() {
    let inc = |to: &str| format!("name: x\nsteps:\n  - include: {to}\n");
    let e = expand(&[("main.yaml", &inc("a.yaml")), ("a.yaml", &inc("b.yaml")), ("b.yaml", &inc("a.yaml"))]).unwrap_err();
    assert!(e.message.contains("a cycle: a.yaml -> b.yaml -> a.yaml"), "{e}");
    assert_eq!(e.line, 3);
    let e = expand(&[("main.yaml", &inc("main.yaml"))]).unwrap_err();
    assert!(e.message.contains("a cycle: main.yaml -> main.yaml"), "{e}");
    // The same file twice, side by side, is no cycle.
    let twice = "name: m\nsteps:\n  - include: a.yaml\n  - include: a.yaml\n";
    let leaf = "name: a\nsteps:\n  - tool: homeScreen\n";
    assert_eq!(expand(&[("main.yaml", twice), ("a.yaml", leaf)]).unwrap().steps.len(), 2);
}

#[test]
fn nesting_has_a_depth_limit() {
    let leaf = "name: x\nsteps:\n  - tool: homeScreen\n".to_string();
    let chain = |levels: usize| {
        let mut files = vec![("main.yaml".to_string(), "name: x\nsteps:\n  - include: l1.yaml\n".to_string())];
        for i in 1..=levels {
            let body = if i == levels { leaf.clone() } else { format!("name: x\nsteps:\n  - include: l{}.yaml\n", i + 1) };
            files.push((format!("l{i}.yaml"), body));
        }
        let refs: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        expand(&refs)
    };
    assert_eq!(chain(MAX_INCLUDE_DEPTH).unwrap().steps.len(), 1);
    let e = chain(MAX_INCLUDE_DEPTH + 1).unwrap_err();
    assert!(e.message.contains("nest more than 8 deep"), "{e}");
}

#[test]
fn a_missing_file_names_the_include_and_its_line() {
    let e = expand(&[("main.yaml", MAIN)]).unwrap_err();
    assert_eq!(e.line, 4);
    assert!(e.message.contains("include `flows/login.yaml`") && e.message.contains("does not exist"), "{e}");
    // From inside an included plan the message says which one.
    let e = expand(&[("main.yaml", MAIN), ("flows/login.yaml", LOGIN)]).unwrap_err();
    assert!(e.message.starts_with("flows/login.yaml: include `../common/wait.yaml`"), "{e}");
}

#[test]
fn an_error_in_an_included_plan_names_its_file() {
    let e = expand(&[("main.yaml", "name: m\nsteps:\n  - include: a.yaml\n"), ("a.yaml", "name: a\nsteps:\n  - label: no tool\n")])
        .unwrap_err();
    assert!(e.message.starts_with("a.yaml: ") && e.line == 3, "{e}");
}

#[test]
fn an_included_step_names_a_device_the_including_plan_declares() {
    let a = "name: a\ndevices: [x]\nsteps:\n  - tool: homeScreen\n    device: x\n";
    let e = expand(&[("main.yaml", "name: m\nsteps:\n  - include: a.yaml\n"), ("a.yaml", a)]).unwrap_err();
    assert!(e.message.contains("device `x`") && e.message.contains("does not declare"), "{e}");
    let ok = "name: m\ndevices: [x]\nsteps:\n  - include: a.yaml\n";
    assert_eq!(expand(&[("main.yaml", ok), ("a.yaml", a)]).unwrap().steps[0].device.as_deref(), Some("x"));
}

#[test]
fn include_parameters_are_scalars_and_the_key_is_a_path() {
    let bad = |step: &str| {
        expand(&[("main.yaml", &format!("name: m\nsteps:\n  - {step}\n")), ("a.yaml", "name: a\nsteps:\n  - tool: homeScreen\n")])
            .unwrap_err()
    };
    assert!(bad("include: a.yaml\n    params: { x: [1] }").message.contains("parameter `x`"));
    assert!(Plan::parse("name: m\nsteps:\n  - include: ''\n").unwrap_err().message.contains("relative path"));
    assert!(Plan::parse("name: m\nsteps:\n  - tool: homeScreen\n    include: a.yaml\n").unwrap_err().message.contains("not both"));
}

/// #5124
#[test]
fn a_typed_parameter_passed_through_an_include_waits_for_the_runs() {
    let main = "name: m\nsteps:\n  - include: a.yaml\n    params: { n: '${count}', o: true }\n";
    let p = expand(&[("main.yaml", main), ("a.yaml", "name: a\nsteps:\n  - tool: homeScreen\n    retries: ${n}\n    optional: ${o}\n")])
        .unwrap();
    assert_eq!(p.steps[0].late, BTreeMap::from([("retries", "${count}".to_owned())]));
    assert!(p.steps[0].optional);
}

#[test]
fn paths_resolve_against_the_including_plans_directory() {
    assert_eq!(resolve("a/b", "c.yaml").unwrap(), "a/b/c.yaml");
    assert_eq!(resolve("a/b", "../c.yaml").unwrap(), "a/c.yaml");
    assert_eq!(resolve("a", "./x/../y.yaml").unwrap(), "a/y.yaml");
    assert_eq!(resolve("", "y.yaml").unwrap(), "y.yaml");
}

#[test]
fn a_path_cannot_leave_the_plan_root() {
    for (dir, rel) in [("", "../x.yaml"), ("a", "../../x.yaml"), ("a", "b/../../../x.yaml")] {
        assert!(resolve(dir, rel).unwrap_err().contains("climbs out of the plan root"), "{dir} + {rel}");
    }
    for rel in ["/etc/passwd", "\\x.yaml", "C:/x.yaml", ""] {
        assert!(resolve("a", rel).is_err(), "{rel}");
    }
    assert!(resolve("a", "..").unwrap_err().contains("plan root"));
    let e = expand(&[("main.yaml", "name: m\nsteps:\n  - include: ../secret.yaml\n")]).unwrap_err();
    assert!(e.message.contains("climbs out of the plan root"), "{e}");
}

// ---- the file system ----------------------------------------------------------------------------

/// A directory removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let p = std::env::temp_dir().join(format!("simee-plan-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
    fn write(&self, rel: &str, text: &str) {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn load_reads_a_plan_and_its_includes_from_a_root() {
    let d = Dir::new("load");
    d.write("plans/main.yaml", MAIN.replace("flows/", "../flows/").as_str());
    d.write("flows/login.yaml", LOGIN);
    d.write("common/wait.yaml", WAIT);
    let p = Plan::load(&d.0, Path::new("plans/main.yaml")).unwrap();
    assert_eq!(p.steps.len(), 4);
    assert_eq!(p.steps[2].source.as_deref(), Some("common/wait.yaml"));
    // An absolute path inside the root works too.
    assert_eq!(Plan::load(&d.0, &d.0.join("plans/main.yaml")).unwrap().steps.len(), 4);
}

#[test]
fn load_reports_a_missing_include_and_a_missing_plan() {
    let d = Dir::new("missing");
    d.write("main.yaml", "name: m\nsteps:\n  - include: nope.yaml\n");
    let e = Plan::load(&d.0, Path::new("main.yaml")).unwrap_err();
    assert!(e.message.contains("`nope.yaml` does not exist") && e.line == 3, "{e}");
    let e = Plan::load(&d.0, Path::new("absent.yaml")).unwrap_err();
    assert!(e.message.contains("does not exist"), "{e}");
}

#[test]
fn load_refuses_a_plan_outside_the_root() {
    let d = Dir::new("outside");
    let other = Dir::new("outside-other");
    other.write("evil.yaml", "name: e\nsteps:\n  - tool: homeScreen\n");
    let e = Plan::load(&d.0, &other.0.join("evil.yaml")).unwrap_err();
    assert!(e.message.contains("outside the plan root"), "{e}");
    d.write("main.yaml", &format!("name: m\nsteps:\n  - include: ../simee-plan-outside-other-{}/evil.yaml\n", std::process::id()));
    let e = Plan::load(&d.0, Path::new("main.yaml")).unwrap_err();
    assert!(e.message.contains("climbs out of the plan root"), "{e}");
}

#[cfg(unix)]
#[test]
fn a_symlink_out_of_the_root_is_refused() {
    let d = Dir::new("link");
    let other = Dir::new("link-other");
    other.write("evil.yaml", "name: e\nsteps:\n  - tool: homeScreen\n");
    d.write("main.yaml", "name: m\nsteps:\n  - include: link.yaml\n  - include: dir/evil.yaml\n");
    std::os::unix::fs::symlink(other.0.join("evil.yaml"), d.0.join("link.yaml")).unwrap();
    let e = Plan::load(&d.0, Path::new("main.yaml")).unwrap_err();
    assert!(e.message.contains("outside the plan root (a symlink leaves it)") && e.line == 3, "{e}");
    // A directory link is no way out either.
    d.write("main.yaml", "name: m\nsteps:\n  - include: dir/evil.yaml\n");
    std::os::unix::fs::symlink(&other.0, d.0.join("dir")).unwrap();
    let e = Plan::load(&d.0, Path::new("main.yaml")).unwrap_err();
    assert!(e.message.contains("outside the plan root"), "{e}");
    // A link that stays inside is fine.
    d.write("real.yaml", "name: r\nsteps:\n  - tool: homeScreen\n");
    std::os::unix::fs::symlink(d.0.join("real.yaml"), d.0.join("ok.yaml")).unwrap();
    d.write("main.yaml", "name: m\nsteps:\n  - include: ok.yaml\n");
    assert_eq!(Plan::load(&d.0, Path::new("main.yaml")).unwrap().steps.len(), 1);
}

#[test]
fn an_oversize_include_and_a_directory_are_refused() {
    let d = Dir::new("big");
    d.write("big.yaml", &" ".repeat(include::MAX_PLAN_BYTES as usize + 1));
    d.write("main.yaml", "name: m\nsteps:\n  - include: big.yaml\n");
    assert!(Plan::load(&d.0, Path::new("main.yaml")).unwrap_err().message.contains("a plan file has at most"));
    d.write("main.yaml", "name: m\nsteps:\n  - include: sub\n");
    std::fs::create_dir_all(d.0.join("sub")).unwrap();
    assert!(Plan::load(&d.0, Path::new("main.yaml")).unwrap_err().message.contains("not a file"));
}

#[test]
fn guards_from_includes_skip_at_run_time() {
    use super::run::{Outcome, RunOptions, StepStatus};
    let p = expand(&[("main.yaml", MAIN), ("flows/login.yaml", LOGIN), ("common/wait.yaml", WAIT)]).unwrap();
    let steps = p.map(None).unwrap();
    assert_eq!(steps[2].source.as_deref(), Some("common/wait.yaml"));
    struct Ok_;
    impl super::run::StepPort for Ok_ {
        fn call(&mut self, _: &str, _: serde_json::Value) -> Result<serde_json::Value, super::run::PortError> {
            Ok(json!({}))
        }
    }
    struct Clk;
    impl super::run::Clock for Clk {
        fn now_ms(&mut self) -> u64 {
            0
        }
        fn sleep_ms(&mut self, _: u64) {}
    }
    let opts = RunOptions { facts: DeviceFacts { platform: Some(PlanPlatform::Ios), ..DeviceFacts::default() }, ..RunOptions::default() };
    let mut port = Ok_;
    let rec = super::run::run(
        &steps,
        &opts,
        &mut super::run::Ports { default: &mut port, devices: BTreeMap::new() },
        &mut Clk,
        &std::sync::atomic::AtomicBool::new(false),
    );
    assert_eq!(rec.outcome, Outcome::Passed);
    assert_eq!(rec.steps[2].status, StepStatus::Skipped);
    assert_eq!(rec.steps[2].source.as_deref(), Some("common/wait.yaml"));
    assert!(
        rec.steps[2].skip_reason.as_deref().unwrap().starts_with("`common/wait.yaml` requires platform android, but the device is ios")
    );
    assert_eq!(rec.steps[3].status, StepStatus::Passed);
}
