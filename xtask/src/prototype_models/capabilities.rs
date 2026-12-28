//! The lists of what each prototype renderer advertises, written from one file
//! (`crates/sim-prototype/contract/prototype-capabilities.json`, #4056). CtrlProxy, the embedded
//! Android renderer, the app shell's templates and the iOS agent each used to keep their own, so one
//! new capability was edited into six files. `cargo xtask prototype-models` writes these beside the
//! spec models, and a test fails while a written file is stale.

use std::collections::BTreeSet;

use super::contract::Json;

/// The file the lists come from.
pub const SOURCE: &str = "crates/sim-prototype/contract/prototype-capabilities.json";

const KOTLIN: &str = "ondevice/android/protocol/src/main/kotlin/dev/jasonpearson/automobile/protocol/PrototypeCapabilityLists.generated.kt";
const SWIFT: &str = "ondevice/ios/prototype-agent/Sources/AutoMobilePrototypeAgentCore/PrototypeCapabilityLists.generated.swift";
const BASE_TEMPLATE: &str = "ondevice/android/prototype-app-shell/src/base/assets/capabilities.json";
const MAP_TEMPLATE: &str = "ondevice/android/prototype-app-shell/map/src/main/assets/capabilities.json";

/// Who a capability can be on.
const RENDERERS: [&str; 5] = ["ctrlproxy", "renderer", "app_shell", "app_shell_map", "ios"];

/// The written files: each one's path in the repository, and its text.
pub fn render(source: &str) -> Result<Vec<(&'static str, String)>, String> {
    let source = Json::parse(source).map_err(|e| format!("{SOURCE}: {e}"))?;
    let rows = source.get("capabilities").and_then(Json::items).ok_or_else(|| format!("{SOURCE}: no `capabilities`"))?;
    let mut lists: [Vec<&str>; 5] = Default::default();
    let mut last = "";
    for row in rows {
        let name = row.get("name").and_then(Json::text).ok_or_else(|| format!("{SOURCE}: a capability has no `name`"))?;
        if name <= last {
            return Err(format!("{SOURCE}: `{name}` comes after `{last}`: keep the names sorted, each once"));
        }
        last = name;
        if !matches!(row.get("spec"), Some(Json::Bool(_))) {
            return Err(format!("{SOURCE}: `{name}` doesn't say whether a spec can need it (`spec`)"));
        }
        for on in row.get("on").and_then(Json::items).ok_or_else(|| format!("{SOURCE}: `{name}` has no `on`"))? {
            let on = on.text().unwrap_or_default();
            let at = RENDERERS.iter().position(|r| *r == on);
            let at = at.ok_or_else(|| format!("{SOURCE}: `{name}` is on `{on}`, which is none of {}", RENDERERS.join(", ")))?;
            lists[at].push(name);
        }
    }
    let [ctrlproxy, renderer, app_shell, app_shell_map, ios] = &lists;
    let header = format!("// Generated from {SOURCE}; do not edit.\n// Regenerate: cargo xtask prototype-models\n");
    let kotlin = format!(
        "{header}package dev.jasonpearson.automobile.protocol\n\n\
         /** What each Android renderer always advertises, whatever the device's API level. */\n\
         object PrototypeCapabilityLists {{\n{}\n{}}}\n",
        kotlin_list("CtrlProxy's overlay.", "CTRLPROXY", ctrlproxy),
        kotlin_list("The embedded renderer.", "RENDERER", renderer),
    );
    let swift = format!(
        "{header}\n/// The spec features this agent always advertises.\nenum PrototypeCapabilityLists {{\n    static let agent = [\n{}    ]\n}}\n",
        lines(ios, "        ", true)
    );
    // Sorted, each once.
    let with_map: Vec<&str> = app_shell.iter().chain(app_shell_map).copied().collect::<BTreeSet<_>>().into_iter().collect();
    let template =
        |name: &str, of: &[&str]| format!("{{\n  \"template\": \"{name}\",\n  \"capabilities\": [\n{}  ]\n}}\n", lines(of, "    ", false));
    Ok(vec![(KOTLIN, kotlin), (SWIFT, swift), (BASE_TEMPLATE, template("base", app_shell)), (MAP_TEMPLATE, template("map", &with_map))])
}

fn kotlin_list(about: &str, name: &str, of: &[&str]) -> String {
    format!("  /** {about} */\n  val {name}: List<String> =\n    listOf(\n{}    )\n", lines(of, "      ", true))
}

/// One quoted name to a line, with a comma after the last when `trailing`.
fn lines(names: &[&str], indent: &str, trailing: bool) -> String {
    let mut out = String::new();
    for (i, name) in names.iter().enumerate() {
        let comma = if trailing || i + 1 < names.len() { "," } else { "" };
        out.push_str(&format!("{indent}\"{name}\"{comma}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_renderer_gets_the_names_it_is_on() {
        let source = r#"{"capabilities": [
            {"name": "a_v1", "spec": true, "on": ["ctrlproxy", "ios"]},
            {"name": "b_v1", "spec": true, "on": ["app_shell_map"]},
            {"name": "c_v1", "spec": false, "on": ["renderer", "app_shell", "ctrlproxy"]}
        ]}"#;
        let out = render(source).expect("rendered");
        let kotlin = &out[0].1;
        assert!(kotlin.contains("val CTRLPROXY: List<String> =\n    listOf(\n      \"a_v1\",\n      \"c_v1\",\n    )\n"), "{kotlin}");
        assert!(kotlin.contains("val RENDERER: List<String> =\n    listOf(\n      \"c_v1\",\n    )\n}\n"), "{kotlin}");
        assert!(
            out[1].1.ends_with("enum PrototypeCapabilityLists {\n    static let agent = [\n        \"a_v1\",\n    ]\n}\n"),
            "{}",
            out[1].1
        );
        assert_eq!(out[2].1, "{\n  \"template\": \"base\",\n  \"capabilities\": [\n    \"c_v1\"\n  ]\n}\n");
        assert_eq!(out[3].1, "{\n  \"template\": \"map\",\n  \"capabilities\": [\n    \"b_v1\",\n    \"c_v1\"\n  ]\n}\n");
    }

    #[test]
    fn a_wrong_row_is_named() {
        let refused = |row: &str| {
            let source = format!(r#"{{"capabilities": [{{"name": "b_v1", "spec": true, "on": []}}, {row}]}}"#);
            render(&source).expect_err("refused")
        };
        assert!(refused(r#"{"name": "a_v1", "spec": true, "on": []}"#).contains("keep the names sorted"));
        assert!(refused(r#"{"name": "b_v1", "spec": true, "on": []}"#).contains("each once"));
        assert!(refused(r#"{"name": "c_v1", "spec": true, "on": ["web"]}"#).contains("none of ctrlproxy"));
        assert!(refused(r#"{"name": "c_v1", "on": []}"#).contains("whether a spec can need it"));
        assert!(refused(r#"{"name": "c_v1", "spec": true}"#).contains("no `on`"));
    }
}
