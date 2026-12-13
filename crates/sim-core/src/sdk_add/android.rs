//! The Android plan: the application module, its DSL and catalog, the `debugImplementation`
//! dependency and the initializer in the debug source set.

use regex::Regex;

use super::coords::*;
use super::scan::{self, TextEdit};
use super::{Answer, FileChange, Files, Manual, Options, Plan, Platform, Step};

const CATALOG: &str = "gradle/libs.versions.toml";
const INIT_CLASS: &str = "SimeeSdkInit";

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a fixed pattern")
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn join(dir: &str, rest: &str) -> String {
    if dir.is_empty() { rest.to_string() } else { format!("{dir}/{rest}") }
}

fn is_build(path: &str) -> bool {
    matches!(file_name(path), "build.gradle" | "build.gradle.kts")
}

fn is_settings(path: &str) -> bool {
    matches!(file_name(path), "settings.gradle" | "settings.gradle.kts")
}

/// Whether the root holds a Gradle build.
pub fn detected(files: &Files) -> bool {
    files.keys().any(|p| is_build(p) || is_settings(p))
}

/// A module's Gradle path: `:app`, `:apps:shop`, `:` for the root.
fn gradle_path(dir: &str) -> String {
    if dir.is_empty() { ":".into() } else { format!(":{}", dir.replace('/', ":")) }
}

/// A name from the caller as a directory: `:apps:shop`, `apps/shop` and `./apps/shop` agree.
fn module_dir(name: &str) -> String {
    name.trim().trim_start_matches("./").replace(':', "/").trim_matches('/').to_string()
}

/// `libs.versions.toml`, parsed.
struct Catalog {
    text: String,
    doc: toml_edit::DocumentMut,
}

impl Catalog {
    fn read(files: &Files) -> Result<Option<Catalog>, String> {
        let Some(text) = files.get(CATALOG) else { return Ok(None) };
        let doc = text.parse::<toml_edit::DocumentMut>().map_err(|e| format!("{CATALOG} doesn't parse: {e}"))?;
        Ok(Some(Catalog { text: text.clone(), doc }))
    }

    fn entries(&self, section: &str) -> Vec<(String, &toml_edit::Item)> {
        let Some(t) = self.doc.get(section).and_then(|i| i.as_table_like()) else { return vec![] };
        t.iter().map(|(k, v)| (k.to_string(), v)).collect()
    }

    /// The accessor names of the plugins that are the Android application plugin.
    fn app_plugin_aliases(&self) -> Vec<String> {
        self.entries("plugins")
            .into_iter()
            .filter(|(_, v)| {
                let id = match v {
                    toml_edit::Item::Value(toml_edit::Value::String(s)) => Some(s.value().split(':').next().unwrap_or("").to_string()),
                    other => other.as_table_like().and_then(|t| t.get("id")).and_then(|i| i.as_str()).map(String::from),
                };
                id.as_deref() == Some("com.android.application")
            })
            .map(|(k, _)| accessor(&k))
            .collect()
    }

    /// The accessor of the entry that already names the SDK.
    /// Every library with its key; a dotted key (`simee.sdk = { ... }`) is a table inside a
    /// table, so its parts are joined.
    fn libraries(&self) -> Vec<(String, &toml_edit::Item)> {
        fn walk<'a>(prefix: &str, items: Vec<(String, &'a toml_edit::Item)>, out: &mut Vec<(String, &'a toml_edit::Item)>) {
            for (k, v) in items {
                let key = if prefix.is_empty() { k } else { format!("{prefix}.{k}") };
                match v.as_table_like() {
                    Some(t) if !t.contains_key("module") && !t.contains_key("group") => {
                        walk(&key, t.iter().map(|(k, v)| (k.to_string(), v)).collect(), out)
                    }
                    _ => out.push((key, v)),
                }
            }
        }
        let mut out = vec![];
        walk("", self.entries("libraries"), &mut out);
        out
    }

    /// Whether a library's accessor is `name` (`simee-sdk`, `simee_sdk` and `simee.sdk` all are).
    fn has_accessor(&self, name: &str) -> bool {
        self.libraries().iter().any(|(k, _)| accessor(k) == name)
    }

    fn sdk_alias(&self) -> Option<String> {
        let want = format!("{ANDROID_GROUP}:{ANDROID_ARTIFACT}");
        self.libraries().into_iter().find(|(_, v)| library_coords(v).is_some_and(|c| c == want)).map(|(k, _)| accessor(&k))
    }

    /// A version by key, as its number.
    fn version(&self, accessor_name: &str) -> Option<u32> {
        self.entries("versions").into_iter().find(|(k, _)| accessor(k) == accessor_name).and_then(|(_, v)| {
            let s = v.as_str().map(String::from).or_else(|| v.as_integer().map(|n| n.to_string()))?;
            s.parse().ok()
        })
    }
}

/// `android-application` and `android_application` are `android.application` in a build file.
fn accessor(key: &str) -> String {
    key.replace(['-', '_'], ".")
}

fn library_coords(item: &toml_edit::Item) -> Option<String> {
    let t = item.as_table_like()?;
    if let Some(m) = t.get("module").and_then(|m| m.as_str()) {
        return Some(m.to_string());
    }
    let group = t.get("group")?.as_str()?;
    let name = t.get("name")?.as_str()?;
    Some(format!("{group}:{name}"))
}

/// Whether a build file applies the Android application plugin (a root file's `apply false` is
/// not the application).
fn is_app(text: &str, aliases: &[String]) -> bool {
    let masked = scan::mask(text, true, false);
    let alias_re = re(r"alias\s*\(?\s*libs\.plugins\.([A-Za-z0-9_.]+)");
    masked
        .lines()
        .filter(|l| !l.contains("apply false") && !l.contains("apply(false)"))
        .any(|l| l.contains("com.android.application") || alias_re.captures(l).is_some_and(|c| aliases.contains(&accessor(&c[1]))))
}

/// The code of a Gradle file with its `pluginManagement` and `buildscript` blocks blanked: their
/// repositories resolve plugins, not the app's dependencies.
fn dependency_code(text: &str) -> String {
    let mut masked = scan::mask(text, false, false);
    let depths = scan::depths(&masked);
    let mut blanks = vec![];
    for word in ["pluginManagement", "buildscript"] {
        for at in scan::words_at_depth(&masked, &depths, word, 0) {
            if let Some(open) = masked[at..].find('{').map(|n| at + n)
                && let Some(close) = scan::close_of(&masked, open)
            {
                blanks.push((open, close));
            }
        }
    }
    for (a, b) in blanks {
        let blank: String = masked[a..=b].chars().map(|c| if c == '\n' { '\n' } else { ' ' }).collect();
        masked.replace_range(a..=b, &blank);
    }
    masked
}

/// Whether the module applies a Kotlin plugin (`id`, `alias`, `kotlin("android")`, `apply plugin`).
fn uses_kotlin(code: &str) -> bool {
    let plugin = re(r#"(?i)(\bid\b|\balias\b|apply\s+plugin)[^\n]*kotlin|\bkotlin\s*\(\s*["'](android|jvm)["']"#);
    plugin.is_match(code)
}

fn min_sdk(code: &str, catalog: Option<&Catalog>) -> Option<u32> {
    if let Some(c) = re(r"minSdk(?:Version)?\s*[=(]?\s*(\d+)").captures(code) {
        return c[1].parse().ok();
    }
    let c = re(r"minSdk(?:Version)?\s*[=(]?\s*libs\.versions\.([A-Za-z0-9_.]+?)\.get\(\)").captures(code)?;
    catalog?.version(&accessor(&c[1]))
}

fn namespace(files: &Files, dir: &str, code: &str) -> Option<String> {
    if let Some(c) = re(r#"namespace\s*=?\s*["']([^"']+)["']"#).captures(code) {
        return Some(c[1].to_string());
    }
    let manifest = files.get(&join(dir, "src/main/AndroidManifest.xml"))?;
    re(r#"<manifest[^>]*\spackage\s*=\s*"([^"]+)""#).captures(manifest).map(|c| c[1].to_string())
}

struct Module<'a> {
    build_path: &'a str,
    dir: &'a str,
    kts: bool,
    /// The catalog entry the dependency uses, `libs.simee.sdk`, when the project has a catalog.
    catalog_ref: Option<String>,
    namespace: Option<String>,
}

impl Module<'_> {
    fn dep_line(&self) -> String {
        let spec = match &self.catalog_ref {
            Some(r) => r.clone(),
            None if self.kts => format!("\"{ANDROID_GROUP}:{ANDROID_ARTIFACT}:{ANDROID_VERSION}\""),
            None => format!("'{ANDROID_GROUP}:{ANDROID_ARTIFACT}:{ANDROID_VERSION}'"),
        };
        if self.kts { format!("debugImplementation({spec})") } else { format!("debugImplementation {spec}") }
    }

    fn ns(&self) -> &str {
        self.namespace.as_deref().unwrap_or("<namespace>")
    }

    fn kotlin_path(&self) -> String {
        join(self.dir, &format!("src/debug/kotlin/{}/{INIT_CLASS}.kt", self.ns().replace('.', "/")))
    }

    fn manifest_path(&self) -> String {
        join(self.dir, "src/debug/AndroidManifest.xml")
    }

    fn kotlin_source(&self) -> String {
        format!(
            "package {ns}\n\
             \n\
             import android.content.ContentProvider\n\
             import android.content.ContentValues\n\
             import android.database.Cursor\n\
             import android.net.Uri\n\
             import {ANDROID_INIT_IMPORT}\n\
             \n\
             /** Starts the in-app SDK in debug builds. It lives in the debug source set, so a release build never holds it. */\n\
             class {INIT_CLASS} : ContentProvider() {{\n\
             \x20   override fun onCreate(): Boolean {{\n\
             \x20       {ANDROID_INIT_STATEMENT}\n\
             \x20       return true\n\
             \x20   }}\n\
             \n\
             \x20   override fun query(uri: Uri, projection: Array<String>?, selection: String?, selectionArgs: Array<String>?, sortOrder: String?): Cursor? = null\n\
             \n\
             \x20   override fun getType(uri: Uri): String? = null\n\
             \n\
             \x20   override fun insert(uri: Uri, values: ContentValues?): Uri? = null\n\
             \n\
             \x20   override fun delete(uri: Uri, selection: String?, selectionArgs: Array<String>?): Int = 0\n\
             \n\
             \x20   override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<String>?): Int = 0\n\
             }}\n",
            ns = self.ns(),
        )
    }

    /// The `<provider>` element's lines at `indent`.
    fn provider(&self, indent: &str) -> Vec<String> {
        vec![
            format!("{indent}<provider"),
            format!("{indent}    android:name=\"{}.{INIT_CLASS}\"", self.ns()),
            format!("{indent}    android:authorities=\"${{applicationId}}.simee-sdk-init\""),
            format!("{indent}    android:exported=\"false\" />"),
        ]
    }

    fn new_manifest(&self) -> String {
        let mut lines = vec![
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>".to_string(),
            "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\">".into(),
            String::new(),
            "    <application>".into(),
        ];
        lines.extend(self.provider("        "));
        lines.extend(["    </application>".into(), String::new(), "</manifest>".into()]);
        lines.join("\n") + "\n"
    }

    /// Every piece by hand, for a shape the plan won't edit.
    fn steps(&self, with_catalog_entry: bool) -> Vec<Step> {
        let mut steps = vec![];
        if with_catalog_entry {
            steps.push(Step { file: CATALOG.into(), place: "under [libraries]".into(), lines: vec![catalog_entry()] });
        }
        steps.push(Step {
            file: self.build_path.to_string(),
            place: "inside the top-level dependencies { } block".into(),
            lines: vec![self.dep_line()],
        });
        steps.push(Step {
            file: self.manifest_path(),
            place: "inside <application> (create the file with <manifest> and <application> if the module has no debug manifest)".into(),
            lines: self.provider("        "),
        });
        steps.push(Step {
            file: self.kotlin_path(),
            place: "a new file".into(),
            lines: self.kotlin_source().lines().map(String::from).collect(),
        });
        steps
    }
}

fn catalog_entry() -> String {
    format!("{ANDROID_CATALOG_ALIAS} = {{ module = \"{ANDROID_GROUP}:{ANDROID_ARTIFACT}\", version = \"{ANDROID_VERSION}\" }}")
}

pub fn plan(files: &Files, opts: &Options) -> Answer {
    let catalog = match Catalog::read(files) {
        Ok(c) => c,
        Err(reason) => return Answer::Manual(Manual { reason, steps: generic_steps() }),
    };
    let aliases = catalog.as_ref().map(Catalog::app_plugin_aliases).unwrap_or_default();
    let apps: Vec<&str> = files.iter().filter(|(p, t)| is_build(p) && is_app(t, &aliases)).map(|(p, _)| p.as_str()).collect();
    if apps.is_empty() {
        return Answer::Manual(Manual { reason: "no Gradle module applies com.android.application".into(), steps: generic_steps() });
    }
    let build_path = match &opts.module {
        Some(m) => {
            let want = module_dir(m);
            match apps.iter().find(|p| dir_of(p) == want) {
                Some(p) => *p,
                None => {
                    return Answer::Choose {
                        reason: format!("{m} is not an application module"),
                        options: apps.iter().map(|p| gradle_path(dir_of(p))).collect(),
                    };
                }
            }
        }
        None if apps.len() == 1 => apps[0],
        None => {
            return Answer::Choose {
                reason: "the project has several application modules; pass one as the module".into(),
                options: apps.iter().map(|p| gradle_path(dir_of(p))).collect(),
            };
        }
    };
    let text = &files[build_path];
    let code = scan::mask(text, true, false);
    let existing = catalog.as_ref().and_then(Catalog::sdk_alias);
    // The entry's accessor is another library's: a second key would break the catalog.
    let taken = existing.is_none() && catalog.as_ref().is_some_and(|c| c.has_accessor(&accessor(ANDROID_CATALOG_ALIAS)));
    let module = Module {
        build_path,
        dir: dir_of(build_path),
        kts: build_path.ends_with(".kts"),
        catalog_ref: catalog
            .as_ref()
            .filter(|_| !taken)
            .map(|_| format!("libs.{}", existing.clone().unwrap_or_else(|| accessor(ANDROID_CATALOG_ALIAS)))),
        namespace: namespace(files, dir_of(build_path), &code),
    };
    let fail = |reason: &str| {
        Answer::Manual(Manual { reason: reason.into(), steps: module.steps(catalog.is_some() && existing.is_none() && !taken) })
    };
    if module.namespace.is_none() {
        return fail(&format!("{build_path} has no namespace and the module's main manifest has no package"));
    }

    if taken {
        return fail(&format!(
            "{CATALOG} already has a library named {ANDROID_CATALOG_ALIAS} with other coordinates; add the dependency by its coordinates"
        ));
    }
    // AGP 9's built-in Kotlin applies no plugin, so Kotlin sources in the module count too.
    let src = join(module.dir, "src/");
    if !uses_kotlin(&code) && !files.keys().any(|p| p.starts_with(&src) && p.ends_with(".kt")) {
        return fail(&format!("{build_path} doesn't apply a Kotlin plugin, and the initializer is Kotlin source"));
    }

    let mut changes = vec![];
    // The catalog entry.
    if let Some(c) = &catalog
        && existing.is_none()
    {
        changes.push(FileChange { path: CATALOG.into(), before: Some(c.text.clone()), edits: vec![catalog_entry_edit(&c.text)] });
    }
    // The dependency.
    let dep_present = match &module.catalog_ref {
        Some(r) => code.contains(r.as_str()),
        None => code.contains(&format!("{ANDROID_GROUP}:{ANDROID_ARTIFACT}")),
    } || code.contains(&format!("{ANDROID_GROUP}:{ANDROID_ARTIFACT}"));
    if !dep_present {
        match dependency_edit(text, &module.dep_line()) {
            Some(e) => changes.push(FileChange { path: build_path.into(), before: Some(text.clone()), edits: vec![e] }),
            None => return fail(&format!("can't find where {build_path}'s dependencies block ends")),
        }
    }
    // The debug manifest.
    let manifest_path = module.manifest_path();
    match files.get(&manifest_path) {
        Some(m) if xml_code(m).contains(INIT_CLASS) => {}
        Some(m) => match manifest_edit(m, &module) {
            Some(e) => changes.push(FileChange { path: manifest_path, before: Some(m.clone()), edits: vec![e] }),
            None => return fail(&format!("{manifest_path} has no <application> or <manifest> element to add to")),
        },
        None => {
            changes.push(FileChange { path: manifest_path, before: None, edits: vec![TextEdit { at: 0, text: module.new_manifest() }] })
        }
    }
    // The initializer.
    let kotlin_path = module.kotlin_path();
    match files.get(&kotlin_path) {
        Some(k) if scan::mask(k, true, false).contains(&format!("class {INIT_CLASS}")) => {}
        Some(_) => return fail(&format!("{kotlin_path} exists and isn't the SDK initializer")),
        None => changes.push(FileChange { path: kotlin_path, before: None, edits: vec![TextEdit { at: 0, text: module.kotlin_source() }] }),
    }

    let mut manual = vec![];
    if !has_maven_central(files) {
        manual.push(Step {
            file: "settings.gradle(.kts)".into(),
            place: "inside dependencyResolutionManagement { repositories { } } (or the build files' repositories { })".into(),
            lines: vec!["mavenCentral()".into()],
        });
    }
    let mut warnings = vec![];
    let spec = [format!("{ANDROID_GROUP}:{ANDROID_ARTIFACT}")].into_iter().chain(module.catalog_ref.clone());
    for needle in spec {
        if code.lines().any(|l| l.contains(&needle) && !l.trim_start().starts_with("debugImplementation")) {
            warnings.push(format!("{build_path} depends on the SDK outside debugImplementation; a release build would hold its classes"));
            break;
        }
    }
    match min_sdk(&code, catalog.as_ref()) {
        Some(n) if n < ANDROID_MIN_SDK => {
            warnings.push(format!("minSdk is {n}; the SDK needs {ANDROID_MIN_SDK}. The debug build won't merge until it is raised."));
        }
        None => warnings.push(format!("minSdk wasn't found in {build_path}; the SDK needs {ANDROID_MIN_SDK}.")),
        Some(_) => {}
    }

    if changes.is_empty() && manual.is_empty() {
        return Answer::AlreadyAdded(format!("{} already has the SDK dependency and its debug initializer", gradle_path(module.dir)));
    }
    Answer::Plan(Plan { platform: Platform::Android, module: gradle_path(module.dir), changes, manual, warnings })
}

/// What to add when not even the application module is known.
fn generic_steps() -> Vec<Step> {
    let spec = format!("\"{ANDROID_GROUP}:{ANDROID_ARTIFACT}:{ANDROID_VERSION}\"");
    vec![Step {
        file: "<application module>/build.gradle(.kts)".into(),
        place: "inside the top-level dependencies { } block".into(),
        lines: vec![format!("debugImplementation({spec})")],
    }]
}

fn has_maven_central(files: &Files) -> bool {
    files.iter().filter(|(p, _)| is_build(p) || is_settings(p)).any(|(_, t)| dependency_code(t).contains("mavenCentral()"))
}

fn catalog_entry_edit(text: &str) -> TextEdit {
    let eol = scan::eol(text);
    let mut offset = 0;
    let mut in_libs = false;
    let mut after_last = None;
    for line in text.split_inclusive('\n') {
        let t = line.trim();
        if t.starts_with('[') {
            in_libs = t.split('#').next().unwrap_or("").trim() == "[libraries]";
            if in_libs {
                after_last = Some(offset + line.len());
            }
        } else if in_libs && !t.is_empty() && !t.starts_with('#') {
            after_last = Some(offset + line.len());
        }
        offset += line.len();
    }
    match after_last {
        Some(at) => {
            let lead = if text[..at].ends_with('\n') { "" } else { eol };
            TextEdit { at, text: format!("{lead}{}{eol}", catalog_entry()) }
        }
        None => {
            let lead = if text.is_empty() || text.ends_with('\n') { "" } else { eol };
            TextEdit { at: text.len(), text: format!("{lead}{eol}[libraries]{eol}{}{eol}", catalog_entry()) }
        }
    }
}

fn dependency_edit(text: &str, line: &str) -> Option<TextEdit> {
    let masked = scan::mask(text, false, false);
    let depths = scan::depths(&masked);
    let block = scan::words_at_depth(&masked, &depths, "dependencies", 0).into_iter().find_map(|at| {
        let open = scan::skip_space(&masked, at + "dependencies".len())?;
        (masked.as_bytes()[open] == b'{').then_some(open)
    });
    let Some(open) = block else {
        return Some(scan::insert_lines(text, text.len(), &[String::new(), "dependencies {".into(), format!("    {line}"), "}".into()]));
    };
    let close = scan::close_of(&masked, open)?;
    let ls = scan::line_start(text, close);
    if !text[ls..close].trim().is_empty() || ls <= open {
        return None;
    }
    let indent = match masked[open + 1..ls].rfind(|c: char| !c.is_whitespace()) {
        Some(n) => scan::indent_of(text, open + 1 + n).to_string(),
        None => format!("{}    ", scan::indent_of(text, open)),
    };
    Some(scan::insert_lines(text, ls, &[format!("{indent}{line}")]))
}

/// `text` with XML comments blanked (same length).
fn xml_code(text: &str) -> String {
    let mut out = text.to_string();
    let mut from = 0;
    while let Some(a) = out[from..].find("<!--").map(|n| from + n) {
        let end = out[a..].find("-->").map_or(out.len(), |n| a + n + 3);
        let blank: String = out[a..end].chars().map(|c| if c == '\n' { '\n' } else { ' ' }).collect();
        out.replace_range(a..end, &blank);
        from = end;
    }
    out
}

fn manifest_edit(text: &str, module: &Module) -> Option<TextEdit> {
    let code = xml_code(text);
    // A self-closing <application/> has no body to add to; editing it is a guess.
    if re(r"<application\b[^>]*/>").is_match(&code) {
        return None;
    }
    if let Some(at) = code.find("</application>") {
        let ls = scan::line_start(text, at);
        if !text[ls..at].trim().is_empty() {
            return None;
        }
        let indent = format!("{}    ", &text[ls..at]);
        return Some(scan::insert_lines(text, ls, &module.provider(&indent)));
    }
    let at = code.find("</manifest>")?;
    let ls = scan::line_start(text, at);
    if !text[ls..at].trim().is_empty() {
        return None;
    }
    let mut lines = vec!["    <application>".to_string()];
    lines.extend(module.provider("        "));
    lines.push("    </application>".into());
    Some(scan::insert_lines(text, ls, &lines))
}
