//! `ui_updates`' `file` and `line` on iOS (#734): where each of the app's SwiftUI views declares
//! `body`, from the app's debug symbols. `sim_trace::swift_symbols` parses and matches; this file
//! finds the symbols and runs the tools, each with a deadline:
//!
//! 1. the app's executable (the traced process's own path; a simulator app is a host process) and
//!    its UUID for the host's architecture (`dwarfdump --uuid`);
//! 2. its dSYM: the caller's `dsym`, else `<Executable>.dSYM` beside the executable (inside the
//!    bundle, where `swiftc -g` and `dsymutil` write it), else `<App>.app.dSYM` beside the bundle, else the one
//!    Spotlight indexed for that UUID (`mdfind com_apple_xcode_dsym_uuids == <UUID>`; Xcode's
//!    DerivedData products are indexed), each checked to have the same UUID; with none, the
//!    executable itself, whose debug map `atos` can follow to the build's object files;
//! 3. every `body` getter of a type with a SwiftUI `View` conformance in its symbol table (`nm`,
//!    then `swift-demangle`), and each getter's file
//!    and line (`atos`), once per UUID: the answers are kept for the server's life.
//!
//! Without a usable dSYM, or for a stripped (release) build, `file` and `line` stay null and the
//! window's `limits` say why. The window itself never fails for it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::Value;
use sim_trace::swift_symbols::{self, BodyGetter, SourceLine};

use crate::memtools;

/// How long one tool run may take: `nm` and `atos` of a large app's dSYM take seconds.
const TOOL_TIMEOUT: Duration = Duration::from_secs(60);
/// Names or addresses per `swift-demangle` or `atos` run, well under the argument limit.
const CHUNK: usize = 1000;

/// The limit line a trace window has until its locations are filled.
pub const NO_LOCATIONS: &str = "no source locations: a trace has type names only";

/// The tools, by path (a test's stand-ins).
#[derive(Clone, Debug)]
pub struct Tools {
    /// Runs `dwarfdump`, `nm`, `swift-demangle` and `atos` as its first argument.
    pub xcrun: String,
    pub mdfind: String,
}

impl Default for Tools {
    fn default() -> Self {
        Self { xcrun: "/usr/bin/xcrun".into(), mdfind: "/usr/bin/mdfind".into() }
    }
}

impl Tools {
    fn xcrun(&self, tool: &str, args: &[String]) -> Result<String, String> {
        let all: Vec<String> = std::iter::once(tool.to_owned()).chain(args.iter().cloned()).collect();
        let out = memtools::run(&self.xcrun, &all, TOOL_TIMEOUT)
            .map_err(|e| e.replace(&self.xcrun, tool).replace(" (give a longer timeout_s)", ""))?;
        if out.code != Some(0) {
            let said = out.stderr.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no message");
            return Err(format!("{tool} failed ({}): {said}", out.code.map_or_else(|| "a signal".to_owned(), |c| format!("exit {c}"))));
        }
        Ok(out.stdout)
    }

    /// The UUID and architecture of the host's slice of `file`.
    fn uuid(&self, file: &Path) -> Result<(String, String), String> {
        let out = self.xcrun("dwarfdump", &["--uuid".to_owned(), file.display().to_string()])?;
        let all = swift_symbols::uuids(&out);
        swift_symbols::uuid_for(&all, host_arch())
            .map(|(u, a)| (u.to_owned(), a.to_owned()))
            .ok_or_else(|| format!("{} has no {} slice with a UUID", file.display(), host_arch()))
    }

    /// The dSYMs Spotlight indexed for `uuid`.
    fn spotlight(&self, uuid: &str) -> Vec<PathBuf> {
        memtools::run(&self.mdfind, &[swift_symbols::dsym_query(uuid)], TOOL_TIMEOUT)
            .map(|out| out.stdout.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect())
            .unwrap_or_default()
    }
}

/// The architecture a simulator app runs as on this host.
fn host_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" }
}

/// Every `body` getter of one app build, with the file and line each declares.
#[derive(Debug)]
pub struct Resolved {
    pub uuid: String,
    /// The dSYM's DWARF file, or the executable when no dSYM was found.
    pub source: PathBuf,
    pub from_dsym: bool,
    /// The app's main module (its executable's name).
    pub main_module: Option<String>,
    pub getters: Vec<(BodyGetter, SourceLine)>,
}

/// What the server has resolved, by UUID. Only successes are kept: a dSYM built after a miss is
/// found by the next window.
#[derive(Default)]
pub struct Cache(Mutex<HashMap<String, Arc<Resolved>>>);

static CACHE: std::sync::LazyLock<Cache> = std::sync::LazyLock::new(Cache::default);

/// The DWARF file of a dSYM bundle (`X.dSYM/Contents/Resources/DWARF/<one file>`), or `path` when it
/// is a file already.
fn dwarf_file(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_owned());
    }
    let dir = path.join("Contents/Resources/DWARF");
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_file()).collect();
    files.sort();
    files.into_iter().next()
}

/// The dSYMs a build leaves by the app: `<Executable>.dSYM` beside the executable (where `swiftc -g`
/// and `dsymutil` write it, inside the bundle, so `simctl install` copies it along), then
/// `<App>.app.dSYM` beside the bundle (Xcode's products directory).
fn beside(exec: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    if let Some(name) = exec.file_name().and_then(|n| n.to_str()) {
        found.push(exec.with_file_name(format!("{name}.dSYM")));
    }
    if let Some(bundle) = exec.parent()
        && let Some(name) = bundle.file_name().and_then(|n| n.to_str())
        && name.ends_with(".app")
    {
        found.push(bundle.with_file_name(format!("{name}.dSYM")));
    }
    found
}

/// The symbols of the app whose executable is `exec`, from `dsym` when the caller gave one.
pub fn load(tools: &Tools, cache: &Cache, exec: &Path, dsym: Option<&Path>) -> Result<Arc<Resolved>, String> {
    let (uuid, arch) = tools.uuid(exec).map_err(|e| format!("the app's executable {}: {e}", exec.display()))?;
    if let Some(hit) = cache.0.lock().unwrap_or_else(PoisonError::into_inner).get(&uuid) {
        return Ok(hit.clone());
    }
    let matches = |path: &Path| -> Result<PathBuf, String> {
        let file = dwarf_file(path).ok_or_else(|| format!("{} is no dSYM: it has no DWARF file", path.display()))?;
        let (other, _) = tools.uuid(&file)?;
        if other == uuid { Ok(file) } else { Err(format!("{} is for UUID {other}, not the app's {uuid}", path.display())) }
    };
    let (source, from_dsym) = if let Some(given) = dsym {
        (matches(given).map_err(|e| format!("dsym: {e}"))?, true)
    } else {
        // Spotlight is asked only when no dSYM is by the app.
        let found = beside(exec)
            .into_iter()
            .filter(|p| p.exists())
            .chain(std::iter::once_with(|| tools.spotlight(&uuid)).flatten())
            .find_map(|p| matches(&p).ok());
        match found {
            Some(file) => (file, true),
            None => (exec.to_owned(), false),
        }
    };
    let nm = tools.xcrun("nm", &["-U".to_owned(), "-arch".to_owned(), arch.clone(), source.display().to_string()])?;
    let candidates = swift_symbols::nm_body_candidates(&nm);
    let no_dsym = || {
        format!(
            "no dSYM for the app's UUID {uuid}: none beside the app, none Spotlight indexed, and dsym wasn't given (pass the build's \
             .dSYM; Xcode writes one for a debug build with DWARF with dSYM File)"
        )
    };
    // One run for every name: a getter and its type's View conformance must be demangled together.
    let mut getters = Vec::new();
    if !candidates.is_empty() {
        let mut demangled = String::new();
        for chunk in candidates.chunks(CHUNK) {
            let mut args = vec!["--compact".to_owned()];
            args.extend(chunk.iter().map(|(_, name)| name.clone()));
            let out = tools.xcrun("swift-demangle", &args)?;
            // A chunk of another length is left out, so the whole is too short and trusted for nothing.
            if out.lines().count() == chunk.len() {
                demangled.push_str(&out);
                if !demangled.ends_with('\n') {
                    demangled.push('\n');
                }
            }
        }
        getters = swift_symbols::body_getters(&candidates, &demangled);
    }
    if getters.is_empty() {
        return Err(if from_dsym || !candidates.is_empty() {
            format!("{} has no SwiftUI view body getters in its symbols", source.display())
        } else {
            format!("{}; the executable is stripped (a release build): it has no body symbols", no_dsym())
        });
    }
    let mut located = Vec::new();
    for chunk in getters.chunks(CHUNK) {
        let mut args = vec!["-arch".to_owned(), arch.clone(), "-o".to_owned(), source.display().to_string()];
        args.extend(chunk.iter().map(|g| format!("{:#x}", g.address)));
        let lines = swift_symbols::atos_lines(&tools.xcrun("atos", &args)?, chunk.len());
        located.extend(chunk.iter().cloned().zip(lines).filter_map(|(g, l)| Some((g, l?))));
    }
    if located.is_empty() {
        return Err(if from_dsym {
            format!("atos found no source lines for the body getters in {}", source.display())
        } else {
            format!("{}; the executable's debug map led atos to no line table (the build's object files are gone)", no_dsym())
        });
    }
    let main_module = exec.to_str().and_then(swift_symbols::image_module).map(str::to_owned);
    let resolved = Arc::new(Resolved { uuid: uuid.clone(), source, from_dsym, main_module, getters: located });
    cache.0.lock().unwrap_or_else(PoisonError::into_inner).insert(uuid, resolved.clone());
    Ok(resolved)
}

/// Fills `file` and `line` of a `ui_updates` result's nodes from `symbols`, and replaces the
/// window's [`NO_LOCATIONS`] limit with what was done, or why nothing could be.
pub fn fill(result: &mut Value, symbols: Result<Arc<Resolved>, String>) {
    let limit = match symbols {
        Ok(resolved) => {
            let all: Vec<BodyGetter> = resolved.getters.iter().map(|(g, _)| g.clone()).collect();
            let line_of: HashMap<u64, &SourceLine> = resolved.getters.iter().map(|(g, l)| (g.address, l)).collect();
            let (mut filled, mut missed) = (0usize, 0usize);
            for node in result["nodes"].as_array_mut().into_iter().flatten() {
                // A framework's view has no body in the app's symbols.
                if node["app"] == Value::Bool(false) {
                    continue;
                }
                let (Some(name), module) = (node["name"].as_str(), node["module"].as_str()) else { continue };
                let found = swift_symbols::find(&all, name, module, resolved.main_module.as_deref()).and_then(|g| line_of.get(&g.address));
                match found {
                    Some(at) => {
                        node["file"] = Value::String(at.file.clone());
                        node["line"] = Value::from(at.line);
                        filled += 1;
                    }
                    None => missed += 1,
                }
            }
            let what = if resolved.from_dsym { "dSYM" } else { "executable's debug map" };
            format!(
                "file, line: the line of each app view's `var body`, from the {what} {} (UUID {}) through atos; {filled} filled, {missed} not: \
                 null for a framework's view, a type local to a function, a body in a constrained extension or another module's extension, \
                 and a name two of the app's types share (two files' private types of one name included)",
                resolved.source.display(),
                resolved.uuid
            )
        }
        Err(why) => format!("file, line: null: {why}"),
    };
    if let Some(limits) = result["limits"].as_array_mut() {
        match limits.iter_mut().find(|l| l.as_str() == Some(NO_LOCATIONS)) {
            Some(slot) => *slot = Value::String(limit),
            None => limits.push(Value::String(limit)),
        }
    }
}

/// [`fill`] for the app whose executable is `exec`, through the server's cache.
pub fn fill_from(result: &mut Value, exec: &Path, dsym: Option<&Path>) {
    fill(result, load(&Tools::default(), &CACHE, exec, dsym));
}

#[cfg(all(test, unix))]
mod tests {
    use serde_json::json;
    use sim_android::testing::write_script;

    use super::*;

    const UUID: &str = "B09A65EA-3880-46F9-A1F7-0EC7F5A7E70A";

    /// Stand-in `xcrun` and `mdfind`: shell scripts that answer as a debug build of the research
    /// note's sample would, and log their arguments.
    struct Fake {
        dir: sim_core::scratch::Scratch,
    }

    impl Fake {
        /// `dsym_uuid` is the UUID the dSYM's DWARF file reports; `nm` is what `nm` prints for any file;
        /// `spotlight` is whether mdfind finds the dSYM.
        fn new(name: &str, dsym_uuid: &str, nm: &str, spotlight: bool) -> Self {
            let dir = sim_core::scratch::Scratch::new(&format!("simee-fake-symbols-{name}"));
            let app = dir.join("Build/UpdatesSample.app");
            std::fs::create_dir_all(&app).expect("dir");
            std::fs::write(app.join("UpdatesSample"), "").expect("exec");
            let dwarf = dir.join("DerivedData/UpdatesSample.app.dSYM/Contents/Resources/DWARF");
            std::fs::create_dir_all(&dwarf).expect("dir");
            std::fs::write(dwarf.join("UpdatesSample"), "").expect("dwarf");
            std::fs::write(dir.join("nm.txt"), nm).expect("nm");
            let arch = host_arch();
            let script = format!(
                r#"here="{here}"
echo "$*" >> "$here/calls.log"
tool="$1"; shift
last=""; for a in "$@"; do last="$a"; done
case "$tool" in
  dwarfdump)
    case "$last" in
      *.dSYM/*) echo "UUID: {dsym_uuid} ({arch}) $last" ;;
      *) echo "UUID: {UUID} ({arch}) $last" ;;
    esac ;;
  nm) cat "$here/nm.txt" ;;
  swift-demangle)
    for a in "$@"; do
      case "$a" in
        --compact) ;;
        *12CounterLabelV4body*) echo "UpdatesSample.CounterLabel.body.getter : some" ;;
        *12CounterLabelV7SwiftUI4ViewAAMc) echo "protocol conformance descriptor for UpdatesSample.CounterLabel : SwiftUI.View in UpdatesSample" ;;
        *3RowV4body*) echo "UpdatesSample.Row.body.getter : some" ;;
        *3RowVyxG7SwiftUI4ViewAAMc) echo "protocol conformance descriptor for UpdatesSample.Row<A> : SwiftUI.View in UpdatesSample" ;;
        *7MessageV4body*) echo "UpdatesSample.Message.body.getter : Swift.String" ;;
        *) echo "$a" ;;
      esac
    done ;;
  atos)
    for a in "$@"; do
      case "$a" in
        0x100001000) echo "CounterLabel.body.getter (in UpdatesSample) (UpdatesSample.swift:71)" ;;
        0x100002000) echo "0x0000000100002000 (in UpdatesSample) + 0" ;;
      esac
    done ;;
esac
"#,
                here = dir.display()
            );
            let mdfind = if spotlight {
                format!(
                    "echo \"mdfind $*\" >> \"{here}/calls.log\"\necho \"{here}/DerivedData/UpdatesSample.app.dSYM\"\n",
                    here = dir.display()
                )
            } else {
                format!("echo \"mdfind $*\" >> \"{here}/calls.log\"\n", here = dir.display())
            };
            for (name, body) in [("xcrun", script), ("mdfind", mdfind)] {
                write_script(&dir.join(name), &body);
            }
            Self { dir }
        }

        fn tools(&self) -> Tools {
            Tools { xcrun: self.dir.join("xcrun").display().to_string(), mdfind: self.dir.join("mdfind").display().to_string() }
        }

        fn exec(&self) -> PathBuf {
            self.dir.join("Build/UpdatesSample.app/UpdatesSample")
        }

        fn dsym(&self) -> PathBuf {
            self.dir.join("DerivedData/UpdatesSample.app.dSYM")
        }

        fn calls(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.join("calls.log")).unwrap_or_default().lines().map(str::to_owned).collect()
        }
    }

    /// The sample's two views' body getters and conformances (the generic `Row`'s getter has no
    /// line, as for a getter atos can't place), and a model's `var body: String`, which is no view's.
    const NM: &str = "\
0000000100001000 t _$s13UpdatesSample12CounterLabelV4bodyQrvg
0000000100002000 t _$s13UpdatesSample3RowV4bodyQrvg
0000000100004000 t _$s13UpdatesSample7MessageV4bodySSvg
0000000100003000 s _$s13UpdatesSample12CounterLabelV4bodyQrvpMXX
0000000100005000 s _$s13UpdatesSample12CounterLabelV7SwiftUI4ViewAAMc
0000000100006000 s _$s13UpdatesSample3RowVyxG7SwiftUI4ViewAAMc
";

    fn window() -> Value {
        json!({
            "nodes": [
                {"name": "CounterLabel", "module": "UpdatesSample", "app": true, "file": null, "line": null},
                {"name": "Row<Text>", "module": null, "app": null, "file": null, "line": null},
                {"name": "Text", "module": null, "app": false, "file": null, "line": null},
            ],
            "limits": ["skips: …", NO_LOCATIONS],
        })
    }

    #[test]
    fn the_fakes_are_written_by_write_script() {
        let fake = Fake::new("probe", UUID, NM, false);
        for name in ["xcrun", "mdfind"] {
            let text = std::fs::read_to_string(fake.dir.join(name)).expect("script");
            assert!(text.contains("SIMEE_FAKE_PROBE"), "{name}: no probe guard: {text}");
            assert_eq!(text.matches("#!/bin/sh").count(), 1, "{name}: one shebang: {text}");
        }
    }

    #[test]
    fn a_debug_build_with_a_dsym_fills_the_body_line_once_per_uuid() {
        let fake = Fake::new("found", UUID, NM, true);
        let cache = Cache::default();
        let mut result = window();
        fill(&mut result, load(&fake.tools(), &cache, &fake.exec(), None));
        assert_eq!(result["nodes"][0]["file"], "UpdatesSample.swift");
        assert_eq!(result["nodes"][0]["line"], 71);
        assert_eq!(result["nodes"][1]["line"], Value::Null, "atos had no line for Row");
        assert_eq!(result["nodes"][2]["file"], Value::Null);
        let limits = result["limits"].as_array().expect("limits");
        assert_eq!(limits.len(), 2);
        let limit = limits[1].as_str().expect("text");
        assert!(limit.contains("from the dSYM") && limit.contains(UUID) && limit.contains("1 filled, 1 not"), "{limit}");
        let calls = fake.calls();
        assert!(calls.iter().any(|c| c == &format!("mdfind com_apple_xcode_dsym_uuids == {UUID}")), "{calls:?}");
        let atos = calls.iter().find(|c| c.starts_with("atos ")).expect("atos ran");
        assert!(
            atos.contains("/DerivedData/UpdatesSample.app.dSYM/Contents/Resources/DWARF/UpdatesSample 0x100001000 0x100002000"),
            "{atos}"
        );
        assert!(!atos.contains("0x100004000"), "a model's body property is no view's: {atos}");
        // A second window of the same build asks only the executable's UUID.
        let before = fake.calls().len();
        load(&fake.tools(), &cache, &fake.exec(), None).expect("cached");
        let after = fake.calls();
        assert_eq!(after.len(), before + 1);
        assert!(after[before].starts_with("dwarfdump --uuid "), "{after:?}");
    }

    #[test]
    fn a_given_dsym_is_used_and_checked() {
        let fake = Fake::new("given", UUID, NM, false);
        let resolved = load(&fake.tools(), &Cache::default(), &fake.exec(), Some(&fake.dsym())).expect("resolved");
        assert!(resolved.from_dsym);
        assert!(!fake.calls().iter().any(|c| c.starts_with("mdfind")), "a given dsym needs no search");

        let other = Fake::new("mismatch", "00000000-0000-0000-0000-000000000000", NM, false);
        let err = load(&other.tools(), &Cache::default(), &other.exec(), Some(&other.dsym())).expect_err("another build's dSYM");
        assert!(err.starts_with("dsym: ") && err.contains("not the app's"), "{err}");
    }

    #[test]
    fn without_a_dsym_a_stripped_build_says_why() {
        let fake = Fake::new("stripped", UUID, "0000000100000e00 T _main\n", false);
        let mut result = window();
        fill(&mut result, load(&fake.tools(), &Cache::default(), &fake.exec(), None));
        assert_eq!(result["nodes"][0]["file"], Value::Null);
        let limit = result["limits"][1].as_str().expect("text");
        assert!(limit.starts_with("file, line: null: no dSYM for the app's UUID") && limit.contains("stripped"), "{limit}");
    }

    #[test]
    fn a_dsym_beside_the_executable_inside_the_bundle_is_found() {
        // swiftc -g and dsymutil write `<executable>.dSYM` next to the executable, so a bundle built
        // that way carries its dSYM inside it, and `simctl install` copies it along.
        let fake = Fake::new("inside", UUID, NM, false);
        let dwarf = fake.dir.join("Build/UpdatesSample.app/UpdatesSample.dSYM/Contents/Resources/DWARF");
        std::fs::create_dir_all(&dwarf).expect("dir");
        std::fs::write(dwarf.join("UpdatesSample"), "").expect("dwarf");
        let resolved = load(&fake.tools(), &Cache::default(), &fake.exec(), None).expect("resolved");
        assert!(resolved.from_dsym, "{resolved:?}");
        assert!(resolved.source.ends_with("UpdatesSample.app/UpdatesSample.dSYM/Contents/Resources/DWARF/UpdatesSample"), "{resolved:?}");
        assert!(!fake.calls().iter().any(|c| c.starts_with("mdfind")), "found before Spotlight");
    }

    #[test]
    fn a_spotlight_dsym_of_another_build_is_passed_over() {
        let fake = Fake::new("stale", "00000000-0000-0000-0000-000000000000", NM, true);
        // The executable's debug map still finds CounterLabel's line here.
        let resolved = load(&fake.tools(), &Cache::default(), &fake.exec(), None).expect("debug map");
        assert!(!resolved.from_dsym);
        assert!(resolved.source.ends_with("Build/UpdatesSample.app/UpdatesSample"));
    }

    /// The real tools on a real build: `swiftc -Onone -g` writes a dSYM beside the executable, and
    /// each view's body line comes back: a generic's, a nested type's in a generic outer type, a
    /// private and a fileprivate view's; a model's `var body: String` of a view's name is passed
    /// over. Needs Xcode's command line tools: `cargo test -p simee-api --lib ui_symbols -- --ignored`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "builds Swift with the host's Xcode"]
    fn real_tools_find_body_lines_in_a_debug_build() {
        let dir = sim_core::scratch::Scratch::new("simee-ui-symbols-real");
        let app = dir.join("Sample.app");
        std::fs::create_dir_all(&app).expect("dir");
        let source = dir.join("Sample.swift");
        std::fs::write(
            &source,
            "import SwiftUI\n\
             struct CounterLabel: View { var n: Int\n  var body: some View { Text(\"\\(n)\") } }\n\
             struct Row<T>: View { var t: T\n  var body: some View { Text(\"r\") } }\n\
             struct Outer<T> { struct Inner: View {\n  var body: Text { Text(\"i\") } } }\n\
             private struct Secret: View {\n  var body: some View { Text(\"s\") } }\n\
             fileprivate struct Cell: View {\n  var body: some View { Text(\"c\") } }\n\
             struct Message { var body: String }\n\
             enum Chat { struct Message: View {\n  var body: some View { Text(\"m\") } } }\n\
             print(CounterLabel(n: 1).body, Row(t: 1).body, Outer<Int>.Inner().body, Secret().body, Cell().body,\n\
               Message(body: \"x\").body, Chat.Message().body)\n",
        )
        .expect("source");
        let exec = app.join("Sample");
        let built = std::process::Command::new("/usr/bin/xcrun")
            .args(["swiftc", "-Onone", "-g", "-module-name", "Sample"])
            .arg(&source)
            .arg("-o")
            .arg(&exec)
            .status()
            .expect("swiftc");
        assert!(built.success());
        // swiftc writes `Sample.dSYM` beside the executable, inside the bundle, where load looks first.
        let resolved = load(&Tools::default(), &Cache::default(), &exec, None).expect("resolved");
        assert!(resolved.from_dsym);
        assert!(!resolved.getters.iter().any(|(g, _)| g.path == "Message"), "the model's getter: {:?}", resolved.getters);
        let mut result = json!({
            "nodes": [
                {"name": "CounterLabel", "module": "Sample", "app": true},
                {"name": "Row<Int>", "module": "Sample", "app": true},
                {"name": "Outer<Int>.Inner", "module": null, "app": null},
                {"name": "Secret", "module": "Sample", "app": true},
                {"name": "Cell", "module": "Sample", "app": true},
                {"name": "Message", "module": "Sample", "app": true},
            ],
            "limits": [NO_LOCATIONS],
        });
        fill(&mut result, Ok(resolved));
        let at = |i: usize| (result["nodes"][i]["file"].as_str().map(str::to_owned), result["nodes"][i]["line"].as_u64());
        for (node, line) in [(0, 3), (1, 5), (2, 7), (3, 9), (4, 11), (5, 14)] {
            assert_eq!(at(node), (Some("Sample.swift".into()), Some(line)), "node {node}: {result}");
        }
    }

    #[test]
    fn an_unreadable_executable_leaves_locations_null() {
        let fake = Fake::new("missing", UUID, NM, false);
        let tools = Tools { xcrun: fake.dir.join("nothing").display().to_string(), ..fake.tools() };
        let mut result = window();
        fill(&mut result, load(&tools, &Cache::default(), &fake.exec(), None));
        let limit = result["limits"][1].as_str().expect("text");
        assert!(limit.starts_with("file, line: null: the app's executable"), "{limit}");
    }
}
