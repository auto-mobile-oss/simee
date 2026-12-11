//! `simee doctor`: renders the `doctor` API method's report as text (`--json` prints it as is).
//! The host's facts and what they mean are `sim-api`'s `doctor` and `sim_core::doctor`; this
//! file only lays them out: a line per fact, a line per feature, then each finding with its fix.

use serde_json::{Value, json};

fn s(v: &Value) -> String {
    v.as_str().map_or_else(|| if v.is_null() { "unknown".to_owned() } else { v.to_string() }, str::to_owned)
}

/// A fix as one line: the command, the method call, or the doc.
pub fn fix_text(fix: &Value) -> String {
    match fix["kind"].as_str() {
        Some("command") => s(&fix["command"]),
        Some("method") => format!("simee call {} '{}'", s(&fix["method"]), fix["params"]),
        Some("doc") => format!("see {}", s(&fix["doc"])),
        _ => String::new(),
    }
}

/// The hypervisor line for the report's OS.
fn hypervisor(r: &Value) -> String {
    let h = &r["hypervisor"];
    let hv = match r["os"].as_str() {
        Some("linux") => match (h["kvm"]["present"].as_bool(), h["kvm"]["accessible"].as_bool()) {
            (Some(true), Some(true)) => "KVM available (/dev/kvm)",
            (Some(true), _) => "KVM present, but this user can't open /dev/kvm",
            _ => "no KVM (/dev/kvm is missing)",
        },
        Some("windows") => match h["whpx"].as_bool() {
            Some(true) => "Windows Hypervisor Platform on",
            Some(false) => "Windows Hypervisor Platform off",
            None => "Windows Hypervisor Platform unknown",
        },
        _ => match h["hv_support"].as_bool() {
            Some(true) => "available (kern.hv_support 1)",
            Some(false) => "unavailable (kern.hv_support 0)",
            None => "none",
        },
    };
    let emu = match (&h["emu"], h["emu_entitled"].as_bool()) {
        (Value::String(p), Some(true)) => format!("{p}, signed with com.apple.security.hypervisor"),
        (Value::String(p), Some(false)) => format!("{p}, NOT signed with com.apple.security.hypervisor"),
        (Value::String(p), None) => p.clone(),
        _ => "no emu found".to_owned(),
    };
    format!("hypervisor:  {hv}; emu: {emu}\n")
}

/// The report as text: a line per fact, a line per feature, then the findings that aren't fine
/// with their fixes (`ok` ones are counted in the summary line).
pub fn text(r: &Value) -> String {
    let mut out = format!("host:        {} ({})\n", s(&r["os"]).replace("mac_os", "macOS"), s(&r["arch"]));
    if r["os"] == json!("mac_os") {
        let c = &r["chip"];
        let family = match c["family"].as_str() {
            Some("apple_silicon") => "Apple silicon",
            Some("intel") => "Intel",
            _ => "not a Mac",
        };
        out.push_str(&format!("chip:        {} ({}), {family}", s(&c["cpu"]), s(&c["model"])));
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
    }
    out.push_str(&hypervisor(r));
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
    let sum = &r["summary"];
    out.push_str(&format!(
        "findings:    {} ok, {} info, {} warn, {} fail\n",
        sum["ok"].as_u64().unwrap_or(0),
        sum["info"].as_u64().unwrap_or(0),
        sum["warn"].as_u64().unwrap_or(0),
        sum["fail"].as_u64().unwrap_or(0)
    ));
    for f in r["findings"].as_array().into_iter().flatten() {
        let status = s(&f["status"]);
        if status == "ok" {
            continue;
        }
        out.push_str(&format!("  {:<4} {}: {}\n", status, s(&f["area"]), s(&f["finding"])));
        if f["fix"].is_object() {
            out.push_str(&format!("       fix: {}\n", fix_text(&f["fix"])));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(os: &str) -> Value {
        json!({
            "os": os, "arch": "x86_64",
            "chip": {"family": null, "cpu": null, "model": null, "translated": null},
            "macos": {"version": null, "build": null},
            "xcode": {"version": null, "developer_dir": null, "reason": null},
            "hypervisor": {"hv_support": null, "kvm": {"present": true, "accessible": false}, "whpx": null, "emu": "/bin/emu", "emu_entitled": null},
            "health": {"thermal_state": "nominal", "power": "AC", "verdict": "admit", "reason": "ok"},
            "features": [{"id": "android", "name": "Android emulator (emu)", "platform": "android", "on": false, "reason": "this user can't open /dev/kvm"}],
            "findings": [
                {"area": "host", "id": "android", "status": "fail", "finding": "no KVM access",
                 "fix": {"kind": "command", "command": "sudo usermod -aG kvm $USER"}},
                {"area": "android", "id": "sdk", "status": "ok", "finding": "SDK", "fix": null},
                {"area": "android", "id": "images", "status": "fail", "finding": "no image",
                 "fix": {"kind": "method", "method": "tooling_install", "params": {"api": 36}}},
                {"area": "android", "id": "x", "status": "warn", "finding": "see docs", "fix": {"kind": "doc", "doc": "docs/android.md#quick-start"}}
            ],
            "summary": {"ok": 1, "info": 0, "warn": 1, "fail": 2},
        })
    }

    #[test]
    fn a_linux_report_says_kvm_and_lists_each_fix_but_not_the_ok_rows() {
        let t = text(&report("linux"));
        assert!(t.starts_with("host:        linux (x86_64)\n"), "{t}");
        assert!(!t.contains("chip:") && !t.contains("macOS:") && !t.contains("Xcode:"), "no Mac facts on Linux: {t}");
        assert!(t.contains("hypervisor:  KVM present, but this user can't open /dev/kvm; emu: /bin/emu\n"), "{t}");
        assert!(t.contains("findings:    1 ok, 0 info, 1 warn, 2 fail\n"), "{t}");
        assert!(t.contains("  fail host: no KVM access\n       fix: sudo usermod -aG kvm $USER\n"), "{t}");
        assert!(t.contains("fix: simee call tooling_install '{\"api\":36}'") && t.contains("fix: see docs/android.md#quick-start"), "{t}");
        assert!(!t.contains("SDK\n"), "ok rows are only counted: {t}");
    }

    #[test]
    fn a_mac_report_keeps_its_chip_macos_and_xcode_lines() {
        let mut r = report("mac_os");
        r["chip"] = json!({"family": "apple_silicon", "cpu": "Apple M3", "model": "Mac15,3", "translated": false});
        r["macos"] = json!({"version": "26.0", "build": "25A1"});
        r["xcode"] = json!({"version": null, "developer_dir": null, "reason": "no Xcode with SimulatorKit found"});
        r["hypervisor"] = json!({"hv_support": true, "emu": "/bin/emu", "emu_entitled": false});
        let t = text(&r);
        assert!(
            t.starts_with("host:        macOS (x86_64)\nchip:        Apple M3 (Mac15,3), Apple silicon\nmacOS:       26.0 (25A1)\n"),
            "{t}"
        );
        assert!(t.contains("Xcode:       none selected\n             no Xcode with SimulatorKit found\n"), "{t}");
        assert!(
            t.contains("hypervisor:  available (kern.hv_support 1); emu: /bin/emu, NOT signed with com.apple.security.hypervisor\n"),
            "{t}"
        );
    }
}
