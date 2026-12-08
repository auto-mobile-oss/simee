//! `simee doctor`: this host against the support matrix (`sim_core::support`): the chip, macOS,
//! Xcode, Hypervisor.framework, the host's health (the `host` method), and which features are on
//! or off and why. Local reads only (sysctls, version files, `xcode-select -p` when no selection
//! link exists, `codesign -d` on emu); nothing touches the network.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use sim_core::support::{self, Host, Version};

/// The developer directory and who chose it (`sim_apple_tooling::xcode_host`: `DEVELOPER_DIR`, the selection
/// link, `xcode-select -p`, else the newest installed Xcode with SimulatorKit), with the reason and
/// what was tried.
fn developer_dir() -> (Option<(String, &'static str)>, Option<String>, Vec<Value>) {
    if !cfg!(target_os = "macos") && std::env::var_os("DEVELOPER_DIR").is_none() {
        return (None, None, Vec::new());
    }
    let r = sim_apple_tooling::xcode_host::resolve();
    let tried = r
        .tried
        .iter()
        .map(|c| json!({"developer_dir": c.dir, "source": c.source.label(), "exists": c.exists, "simulator_kit": c.simulator_kit, "version": c.version}))
        .collect();
    match r.chosen {
        Ok(c) => (Some((c.dir, c.source.label())), Some(c.reason), tried),
        // Never an explicit DEVELOPER_DIR (that is always accepted): the message says what was tried.
        Err(e) => (None, Some(e).filter(|e| !e.is_empty()), tried),
    }
}

/// The newest installed Xcode app with SimulatorKit (`/Applications/Xcode-27.2.0.app`).
fn installed_xcode() -> Option<String> {
    let installed = sim_apple_tooling::xcode_host::installed();
    let best = sim_apple_tooling::xcode::newest_installed(&installed, true)?;
    support::xcode_app(&best.dir).map(str::to_owned)
}

/// The selected Xcode: its version and build, read from `Contents/version.plist`.
fn xcode(dir: &str) -> Option<(Version, Option<String>)> {
    let app = support::xcode_app(dir)?;
    support::xcode_version(&std::fs::read_to_string(Path::new(app).join("Contents/version.plist")).ok()?)
}

/// The `emu` simee will run, when it exists: what the launch resolves, not a PATHEXT search.
fn emu() -> Option<PathBuf> {
    sim_android::emu_launch_preview()
}

/// Whether `emu` carries the hypervisor entitlement (`codesign -d --entitlements`); `None` when
/// codesign can't tell (not macOS, not signed at all reads as `false`).
fn entitled(emu: &Path) -> Option<bool> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = Command::new("/usr/bin/codesign").args(["-d", "--entitlements", "-", "--xml"]).arg(emu).output().ok()?;
    Some(has_hypervisor_entitlement(&String::from_utf8_lossy(&out.stdout)))
}

/// Whether an entitlements plist (as `codesign -d --entitlements - --xml` prints it) grants
/// `com.apple.security.hypervisor`.
fn has_hypervisor_entitlement(xml: &str) -> bool {
    xml.split_once("<key>com.apple.security.hypervisor</key>").is_some_and(|(_, rest)| rest.trim_start().starts_with("<true/>"))
}

/// Everything `doctor` prints, as JSON. `health` is the `host` method's report, if it answered.
pub fn report(health: Option<&Value>) -> Value {
    let m = sim_host::machine();
    let (dev, reason, tried) = developer_dir();
    let xc = dev.as_ref().and_then(|(d, _)| xcode(d));
    let emu = emu();
    let emu_entitled = emu.as_deref().and_then(entitled);
    let host = Host {
        chip: m.chip,
        macos: m.macos,
        xcode: xc.as_ref().map(|x| x.0),
        // Looked for only when no Xcode is in use (the fix names it).
        installed_xcode: if xc.is_none() && cfg!(target_os = "macos") { installed_xcode() } else { None },
        developer_dir_env: std::env::var_os("DEVELOPER_DIR").is_some_and(|v| !v.is_empty()),
        hv_support: m.hv_support,
        // An emu codesign couldn't read counts as unsigned: it can't be shown to be entitled.
        emu_entitled: emu.as_ref().map(|_| emu_entitled.unwrap_or(false)),
    };
    let features = support::evaluate(&host);
    json!({
        "chip": {"family": m.chip, "cpu": m.cpu, "model": m.model, "translated": m.translated},
        "macos": {"version": m.macos, "build": m.macos_build},
        "xcode": {
            "version": xc.as_ref().map(|x| x.0),
            "build": xc.as_ref().and_then(|x| x.1.clone()),
            "developer_dir": dev.as_ref().map(|d| &d.0),
            "selected_by": dev.as_ref().map(|d| d.1),
            "reason": reason,
            "tried": tried,
        },
        "hypervisor": {
            "hv_support": m.hv_support,
            "emu": emu.as_ref().map(|p| p.display().to_string()),
            "emu_entitled": emu_entitled,
        },
        "health": health.map(|h| json!({
            "thermal_state": h["thermal_state"],
            "power": h["snapshot"]["power"]["summary"],
            "verdict": h["verdict"]["verdict"],
            "reason": h["verdict"]["reason"],
        })),
        "features": features,
        "floors": support::FLOORS,
    })
}

fn s(v: &Value) -> String {
    v.as_str().map_or_else(|| if v.is_null() { "unknown".to_owned() } else { v.to_string() }, str::to_owned)
}

/// The report as text: a line per fact, then a line per feature.
pub fn text(r: &Value) -> String {
    let c = &r["chip"];
    let family = match c["family"].as_str() {
        Some("apple_silicon") => "Apple silicon",
        Some("intel") => "Intel",
        _ => "not a Mac",
    };
    let mut out = format!("chip:        {} ({}), {family}", s(&c["cpu"]), s(&c["model"]));
    if c["translated"] == json!(true) {
        out.push_str(", this simee runs under Rosetta");
    }
    out.push_str(&format!("\nmacOS:       {} ({})\n", s(&r["macos"]["version"]), s(&r["macos"]["build"])));
    let x = &r["xcode"];
    match (&x["version"], &x["developer_dir"]) {
        (Value::String(v), dir) => {
            out.push_str(&format!("Xcode:       {v} ({}) at {} ({})\n", s(&x["build"]), s(dir), s(&x["selected_by"])))
        }
        (_, Value::String(dir)) => out.push_str(&format!("Xcode:       none: {dir} ({}) is not an Xcode\n", s(&x["selected_by"]))),
        _ => {
            out.push_str("Xcode:       none selected\n");
            if let Value::String(why) = &x["reason"] {
                out.push_str(&format!("             {why}\n"));
            }
        }
    }
    let h = &r["hypervisor"];
    let hv = match h["hv_support"].as_bool() {
        Some(true) => "available (kern.hv_support 1)",
        Some(false) => "unavailable (kern.hv_support 0)",
        None => "none",
    };
    let emu = match (&h["emu"], h["emu_entitled"].as_bool()) {
        (Value::String(p), Some(true)) => format!("{p}, signed with com.apple.security.hypervisor"),
        (Value::String(p), Some(false)) => format!("{p}, NOT signed with com.apple.security.hypervisor"),
        (Value::String(p), None) => p.clone(),
        _ => "no emu found".to_owned(),
    };
    out.push_str(&format!("hypervisor:  {hv}; emu: {emu}\n"));
    if let (Value::String(p), Some(false)) = (&h["emu"], h["emu_entitled"].as_bool()) {
        out.push_str(&format!(
            "             {}\n",
            sim_core::emu_help::sign_hint(sim_core::state_dir::state_dir().as_deref(), Path::new(p))
        ));
    }
    if let Some(health) = r["health"].as_object() {
        out.push_str(&format!(
            "health:      thermal {}, power {}, {} ({})\n",
            s(&health["thermal_state"]),
            s(&health["power"]),
            s(&health["verdict"]),
            s(&health["reason"])
        ));
    }
    out.push_str("features:\n");
    for f in r["features"].as_array().into_iter().flatten() {
        let on = if f["on"] == json!(true) { "on " } else { "off" };
        out.push_str(&format!("  {on}  {:<14} {}: {}\n", s(&f["id"]), s(&f["name"]), s(&f["reason"])));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entitlement_must_be_true() {
        let yes = "<plist><dict><key>com.apple.security.hypervisor</key>\n\t<true/></dict></plist>";
        assert!(has_hypervisor_entitlement(yes));
        assert!(!has_hypervisor_entitlement(&yes.replace("<true/>", "<false/>")));
        assert!(!has_hypervisor_entitlement("<plist><dict><key>com.apple.security.get-task-allow</key><true/></dict></plist>"));
        assert!(!has_hypervisor_entitlement(""));
    }

    /// Smoke: the report on this host, as JSON and text.
    #[test]
    fn the_report_on_this_host() {
        let health =
            json!({"thermal_state": "nominal", "snapshot": {"power": {"summary": "AC"}}, "verdict": {"verdict": "admit", "reason": "ok"}});
        let r = report(Some(&health));
        let ids: Vec<_> = r["features"].as_array().expect("features").iter().map(|f| s(&f["id"])).collect();
        assert_eq!(ids, support::FLOORS.iter().map(|f| f.id).collect::<Vec<_>>());
        assert!(r["features"].as_array().expect("features").iter().all(|f| f["on"].is_boolean() && f["reason"].is_string()));
        assert_eq!(r["floors"][1]["macos"], json!("14.2"));
        assert_eq!(r["health"]["verdict"], json!("admit"));
        if cfg!(target_os = "macos") {
            assert!(r["macos"]["version"].is_string() && r["chip"]["cpu"].is_string(), "{r:#}");
            assert!(r["hypervisor"]["hv_support"].is_boolean());
        }
        let t = text(&r);
        assert!(t.starts_with("chip:") && t.contains("\nmacOS:") && t.contains("\nfeatures:\n  "), "{t}");
        assert!(t.contains("health:      thermal nominal, power AC, admit (ok)"), "{t}");
        println!("{t}");
    }

    #[test]
    fn text_shows_why_no_xcode_was_found() {
        let mut r = report(None);
        r["xcode"] = json!({"version": null, "developer_dir": null, "reason": "no Xcode with SimulatorKit found; run `sudo xcode-select -s /Applications/Xcode-27.2.0.app`"});
        let t = text(&r);
        assert!(t.contains("Xcode:       none selected\n") && t.contains("sudo xcode-select -s /Applications/Xcode-27.2.0.app"), "{t}");
    }
}
