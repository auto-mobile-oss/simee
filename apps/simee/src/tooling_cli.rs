//! `simee tooling ...`: the `tooling_*` methods (docs/api.md, #834). `list` is
//! `tooling_inventory`: one line an item (kind, id, revision, size, use, references), then the AVD
//! homes scanned and the total.

use std::io::Write;

use anyhow::Result;
use clap::Subcommand;
use serde_json::{Value, json};

#[derive(Subcommand)]
pub enum ToolingCmd {
    /// What the Android tools take on this host: system images, simee's renderer, the SDK's own
    /// emulator package (listed, never managed), platform-tools, .downloads, and in every known AVD
    /// home its AVDs, orphan .avd directories and goldens, each with its size, what references it
    /// and whether a running device uses it. Changes nothing.
    List(ListArgs),
}

/// `simee tooling list`'s arguments.
#[derive(clap::Args)]
pub struct ListArgs {
    /// Only this kind: system_image, renderer, sdk_emulator, platform_tools, downloads, avd,
    /// orphan_avd_dir, golden.
    #[arg(long)]
    pub kind: Option<String>,
    /// Skip the size walk (faster on a large SDK).
    #[arg(long)]
    pub no_sizes: bool,
    /// List the AVD homes recorded earlier that are gone (by default they fold into one count).
    #[arg(long)]
    pub missing: bool,
    #[arg(long)]
    pub json: bool,
}

pub fn run(command: ToolingCmd, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write) -> Result<()> {
    match command {
        ToolingCmd::List(ListArgs { kind, no_sizes, json, missing }) => {
            let r = call("tooling_inventory", json!({"kind": kind, "sizes": !no_sizes}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
                return Ok(());
            }
            print_inventory(&r, missing, out)?;
        }
    }
    Ok(())
}

fn print_inventory(r: &Value, missing: bool, out: &mut dyn Write) -> Result<()> {
    let empty = Vec::new();
    if r["stock_emulators_running"] == true {
        writeln!(out, "a stock emulator is running: images nothing here claims show `use unknown`")?;
    }
    for i in r["items"].as_array().unwrap_or(&empty) {
        writeln!(out, "{}", item_line(i))?;
    }
    let (gone, present): (Vec<&Value>, Vec<&Value>) =
        r["avd_homes"].as_array().unwrap_or(&empty).iter().partition(|h| h["exists"] == false);
    for h in present {
        writeln!(out, "AVD home {}", text(&h["path"]))?;
    }
    if missing {
        for h in &gone {
            writeln!(out, "AVD home {} (missing)", text(&h["path"]))?;
        }
    } else if !gone.is_empty() {
        let n = gone.len();
        let (noun, verb) = if n == 1 { ("home", "is") } else { ("homes", "are") };
        writeln!(out, "{n} AVD {noun} recorded earlier {verb} gone (`simee tooling list --missing` lists them)")?;
    }
    if let Some(sdk) = r["sdk_root"].as_str() {
        writeln!(out, "SDK {sdk}")?;
    }
    if let Some(note) = r["note"].as_str() {
        writeln!(out, "note: {note}")?;
    }
    if let Some(note) = r["registry_note"].as_str() {
        writeln!(out, "registry: {note}")?;
    }
    if let Some(b) = r["bytes"].as_u64() {
        let unreferenced: u64 = r["items"]
            .as_array()
            .unwrap_or(&empty)
            .iter()
            .filter(|i| matches!(i["kind"].as_str(), Some("system_image" | "orphan_avd_dir")))
            .filter(|i| i["in_use"] == false)
            .filter(|i| i["referenced_by"].as_array().is_none_or(Vec::is_empty))
            .filter_map(|i| i["bytes"].as_u64())
            .sum();
        // Goldens are left out (nothing records what uses one) and so are images of unknown use:
        // the total is what can be reclaimed for sure, not an upper bound.
        writeln!(
            out,
            "total on disk: {}, of which unreferenced {} (idle images and orphan AVD directories; goldens and images of unknown use aren't counted)",
            size(b),
            size(unreferenced)
        )?;
    }
    Ok(())
}

/// `kind  id  rev R  SIZE  in use (who)|idle|use unknown  N refs|unreferenced  [loaded] [not managed]`.
fn item_line(i: &Value) -> String {
    let mut parts = vec![text(&i["kind"]), text(&i["id"])];
    if let Some(rev) = i["revision"].as_str() {
        parts.push(format!("rev {rev}"));
    }
    if let Some(b) = i["bytes"].as_u64() {
        parts.push(size(b));
    }
    parts.push(match i["in_use"].as_bool() {
        Some(true) => {
            let by: Vec<String> = i["in_use_by"].as_array().map(|a| a.iter().map(text).collect()).unwrap_or_default();
            if by.is_empty() { "in use".into() } else { format!("in use ({})", by.join(", ")) }
        }
        Some(false) => "idle".into(),
        None => "use unknown".into(),
    });
    let refs = i["referenced_by"].as_array().map_or(0, Vec::len);
    if matches!(i["kind"].as_str(), Some("system_image" | "golden")) || refs > 0 {
        parts.push(if refs == 0 { "unreferenced".into() } else { format!("{refs} refs") });
    }
    if i["loaded"] == true {
        parts.push("loaded".into());
    }
    if i["kind"] == "orphan_avd_dir" && i["empty"] == true {
        parts.push("empty".into());
    }
    if i["kind"] == "sdk_emulator" {
        parts.push("not managed".into());
    }
    parts.join("  ")
}

/// Bytes in decimal units, as `du -h --si` and Finder print them.
fn size(b: u64) -> String {
    match b {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b if b >= 1_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        b if b >= 1_000 => format!("{:.1} kB", b as f64 / 1e3),
        b => format!("{b} B"),
    }
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printed(cmd: ToolingCmd, reply: Value) -> (String, Vec<(String, Value)>) {
        let mut calls = Vec::new();
        let mut out = Vec::new();
        run(
            cmd,
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(reply.clone())
            },
            &mut out,
        )
        .expect("run");
        (String::from_utf8(out).expect("utf8"), calls)
    }

    #[test]
    fn list_prints_a_line_an_item_then_homes_and_total() {
        let reply = json!({
            "sdk_root": "/sdk",
            "avd_homes": [{"path": "/home/.android/avd", "sources": ["env"], "exists": true}, {"path": "/lane", "sources": ["registry"], "exists": false}],
            "items": [
                {"kind": "system_image", "id": "system-images;android-36;google_apis;arm64-v8a", "revision": "6", "bytes": 4_300_000_000u64,
                 "in_use": true, "in_use_by": ["emulator-5554"], "referenced_by": [{"kind": "avd", "id": "pixel"}, {"kind": "golden", "id": "g"}]},
                {"kind": "system_image", "id": "system-images;android-35;default;arm64-v8a", "revision": "2", "bytes": 2_000_000,
                 "in_use": false, "in_use_by": [], "referenced_by": []},
                {"kind": "system_image", "id": "system-images;android-34;default;arm64-v8a", "bytes": 1_000_000, "in_use": null, "in_use_by": [], "referenced_by": []},
                {"kind": "golden", "id": "g", "bytes": 3_000_000, "in_use": false, "in_use_by": [], "referenced_by": []},
                {"kind": "sdk_emulator", "id": "emulator", "revision": "37.2.13", "in_use": false, "in_use_by": [], "referenced_by": [], "loaded": true},
                {"kind": "platform_tools", "id": "platform-tools", "revision": "37.0.3", "bytes": 512, "in_use": null, "in_use_by": [], "referenced_by": []},
                {"kind": "orphan_avd_dir", "id": "gone.avd", "bytes": 4096, "in_use": false, "in_use_by": [], "referenced_by": [], "empty": true}
            ],
            "bytes": 4_302_004_608u64
        });
        let (out, calls) = printed(ToolingCmd::List(ListArgs { kind: None, no_sizes: false, json: false, missing: false }), reply);
        assert_eq!(calls, [("tooling_inventory".to_owned(), json!({"kind": null, "sizes": true}))]);
        assert_eq!(
            out,
            "system_image  system-images;android-36;google_apis;arm64-v8a  rev 6  4.3 GB  in use (emulator-5554)  2 refs\n\
             system_image  system-images;android-35;default;arm64-v8a  rev 2  2.0 MB  idle  unreferenced\n\
             system_image  system-images;android-34;default;arm64-v8a  1.0 MB  use unknown  unreferenced\n\
             golden  g  3.0 MB  idle  unreferenced\n\
             sdk_emulator  emulator  rev 37.2.13  idle  loaded  not managed\n\
             platform_tools  platform-tools  rev 37.0.3  512 B  use unknown\n\
             orphan_avd_dir  gone.avd  4.1 kB  idle  empty\n\
             AVD home /home/.android/avd\n\
             1 AVD home recorded earlier is gone (`simee tooling list --missing` lists them)\n\
             SDK /sdk\n\
             total on disk: 4.3 GB, of which unreferenced 2.0 MB (idle images and orphan AVD directories; goldens and images of unknown use aren't counted)\n"
        );
    }

    #[test]
    fn missing_lists_gone_homes_and_the_stock_note_comes_first() {
        let reply = json!({
            "avd_homes": [{"path": "/a", "exists": false}, {"path": "/b", "exists": false}],
            "items": [{"kind": "platform_tools", "id": "platform-tools", "in_use": null, "referenced_by": []}],
            "stock_emulators_running": true
        });
        let (out, _) = printed(ToolingCmd::List(ListArgs { kind: None, no_sizes: true, json: false, missing: false }), reply.clone());
        assert!(out.starts_with("a stock emulator is running"), "{out}");
        assert!(out.contains("2 AVD homes recorded earlier are gone"), "{out}");
        assert!(!out.contains("(missing)"), "{out}");
        let (out, _) = printed(ToolingCmd::List(ListArgs { kind: None, no_sizes: true, json: false, missing: true }), reply);
        assert!(out.contains("AVD home /a (missing)\nAVD home /b (missing)\n"), "{out}");
        assert!(!out.contains("recorded earlier"), "{out}");
    }

    #[test]
    fn list_passes_kind_and_no_sizes_and_prints_json() {
        let reply = json!({"items": [], "avd_homes": []});
        let (out, calls) =
            printed(ToolingCmd::List(ListArgs { kind: Some("golden".into()), no_sizes: true, json: true, missing: false }), reply.clone());
        assert_eq!(calls[0].1, json!({"kind": "golden", "sizes": false}));
        assert_eq!(serde_json::from_str::<Value>(&out).expect("json"), reply);
    }

    #[test]
    fn list_prints_the_registry_note_and_the_stock_emulator_warning() {
        let reply = json!({"items": [], "avd_homes": [], "registry_note": "r.json doesn't parse", "stock_emulators_running": true});
        let (out, _) = printed(ToolingCmd::List(ListArgs { kind: None, no_sizes: true, json: false, missing: false }), reply);
        assert!(out.contains("registry: r.json doesn't parse\n"), "{out}");
        assert!(out.contains("a stock emulator is running"), "{out}");
    }
}
