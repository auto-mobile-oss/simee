//! `build_app` (#4784): the command lines that build an Xcode, Gradle or Bazel project's app, the
//! artifacts each leaves, and the error lines of a build that failed. Pure: `sim-api` runs the
//! commands and looks at the files.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::bazel_test;
use crate::gradle_test;

/// The error lines an answer carries, and the most characters of one.
pub const MAX_ERRORS: usize = 40;
pub const MAX_ERROR_CHARS: usize = 500;
/// How far below `outputs/apk` an APK is looked for: `<flavor>/<build type>/x.apk`.
pub const APK_DEPTH: usize = 3;

/// The build tool of a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Xcode,
    Gradle,
    Bazel,
}

impl Tool {
    pub const ALL: [Tool; 3] = [Tool::Xcode, Tool::Gradle, Tool::Bazel];

    pub fn name(self) -> &'static str {
        match self {
            Tool::Xcode => "xcode",
            Tool::Gradle => "gradle",
            Tool::Bazel => "bazel",
        }
    }

    pub fn parse(s: &str) -> Result<Tool, String> {
        Self::ALL.into_iter().find(|t| t.name() == s).ok_or_else(|| format!("`tool` is xcode, gradle or bazel, not `{s}`"))
    }
}

/// What the app runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Ios,
    TvOs,
    WatchOs,
    VisionOs,
    Android,
}

impl Target {
    pub const ALL: [Target; 5] = [Target::Ios, Target::TvOs, Target::WatchOs, Target::VisionOs, Target::Android];

    pub fn name(self) -> &'static str {
        match self {
            Target::Ios => "ios",
            Target::TvOs => "tvos",
            Target::WatchOs => "watchos",
            Target::VisionOs => "visionos",
            Target::Android => "android",
        }
    }

    pub fn parse(s: &str) -> Result<Target, String> {
        Self::ALL
            .into_iter()
            .find(|t| t.name() == s)
            .ok_or_else(|| format!("`target_os` is ios, tvos, watchos, visionos or android, not `{s}`"))
    }

    /// `xcodebuild`'s simulator SDK and destination platform.
    fn simulator(self) -> Option<(&'static str, &'static str)> {
        match self {
            Target::Ios => Some(("iphonesimulator", "iOS Simulator")),
            Target::TvOs => Some(("appletvsimulator", "tvOS Simulator")),
            Target::WatchOs => Some(("watchsimulator", "watchOS Simulator")),
            Target::VisionOs => Some(("xrsimulator", "visionOS Simulator")),
            Target::Android => None,
        }
    }
}

/// The file names in a project's directory, as its tool is told from.
pub fn tools_of(names: &[String]) -> Vec<Tool> {
    let has = |any: &[&str]| names.iter().any(|n| any.contains(&n.as_str()));
    let mut found = Vec::new();
    if !xcode_projects(names).is_empty() {
        found.push(Tool::Xcode);
    }
    if has(&["gradlew", "gradlew.bat", "settings.gradle", "settings.gradle.kts"]) {
        found.push(Tool::Gradle);
    }
    if has(&bazel_test::WORKSPACE_FILES) {
        found.push(Tool::Bazel);
    }
    found
}

/// The workspaces in a directory, else its projects: a workspace holds the projects beside it.
pub fn xcode_projects(names: &[String]) -> Vec<String> {
    let with = |ext: &str| {
        let mut found: Vec<String> = names.iter().filter(|n| n.ends_with(ext) && n.len() > ext.len()).cloned().collect();
        found.sort();
        found
    };
    let workspaces = with(".xcworkspace");
    if workspaces.is_empty() { with(".xcodeproj") } else { workspaces }
}

/// Text that becomes one argument of a build tool: not empty, no option, no control character.
pub fn argument(name: &str, s: &str) -> Result<String, String> {
    if s.is_empty() || s.starts_with('-') || s.chars().any(char::is_control) {
        return Err(format!("`{name}` is a name, not empty and not an option (`{}`)", s.escape_debug()));
    }
    Ok(s.to_owned())
}

/// One `xcodebuild` of a scheme for a simulator.
#[derive(Clone, Debug)]
pub struct Xcodebuild {
    /// A `.xcodeproj` or `.xcworkspace`.
    pub project: PathBuf,
    pub scheme: String,
    pub configuration: String,
    pub target: Target,
    /// Build for this simulator, else for any.
    pub simulator: Option<String>,
    pub derived_data: PathBuf,
}

impl Xcodebuild {
    fn common(&self) -> Result<Vec<String>, String> {
        let (sdk, platform) = self.target.simulator().ok_or("Xcode builds for Apple simulators, not Android")?;
        let kind = if self.project.extension().is_some_and(|e| e == "xcworkspace") { "-workspace" } else { "-project" };
        let destination = match &self.simulator {
            Some(udid) => format!("platform={platform},id={udid}"),
            None => format!("generic/platform={platform}"),
        };
        let text = |p: &Path| p.display().to_string();
        Ok([
            kind,
            &text(&self.project),
            "-scheme",
            &self.scheme,
            "-configuration",
            &self.configuration,
            "-sdk",
            sdk,
            "-destination",
            &destination,
            "-derivedDataPath",
            &text(&self.derived_data),
            "CODE_SIGNING_ALLOWED=NO",
        ]
        .map(str::to_owned)
        .to_vec())
    }

    /// The build. `-quiet` prints warnings and errors only, so a large project's errors aren't lost
    /// in what it compiled.
    pub fn build(&self) -> Result<Vec<String>, String> {
        let mut a = self.common()?;
        a.extend(["-quiet", "build"].map(str::to_owned));
        Ok(a)
    }

    /// The same build's settings, which name its products.
    pub fn settings(&self) -> Result<Vec<String>, String> {
        let mut a = self.common()?;
        a.extend(["-showBuildSettings", "-json"].map(str::to_owned));
        Ok(a)
    }
}

/// The `.app`s `-showBuildSettings -json` names, in the scheme's order.
pub fn xcode_apps(settings: &str) -> Vec<PathBuf> {
    // Xcode may print a line of its own before the array.
    let from = if settings.starts_with('[') { Some(0) } else { settings.find("\n[").map(|i| i + 1) };
    let entries: Vec<Value> = from.and_then(|i| serde_json::from_str(settings[i..].trim_end()).ok()).unwrap_or_default();
    let mut apps = Vec::new();
    for e in &entries {
        let s = &e["buildSettings"];
        if let (Some(dir), Some(name)) = (s["TARGET_BUILD_DIR"].as_str(), s["FULL_PRODUCT_NAME"].as_str())
            && name.ends_with(".app")
        {
            let app = Path::new(dir).join(name);
            if !apps.contains(&app) {
                apps.push(app);
            }
        }
    }
    apps
}

/// `<module>:assemble<Variant>`.
pub fn gradle_args(module: &str, variant: &str) -> Result<Vec<String>, String> {
    gradle_test::check_task(variant).map_err(|_| format!("`variant` is a build variant (`debug`, `freeDebug`), not `{variant}`"))?;
    let task = format!("assemble{}{}", variant[..1].to_uppercase(), &variant[1..]);
    Ok(vec![format!("{}:{task}", gradle_test::module_path(module)?), "--console=plain".to_owned()])
}

/// What prints a module's build directory, for one its settings put elsewhere.
pub fn gradle_properties_args(module: &str) -> Result<Vec<String>, String> {
    let task = format!("{}:properties", gradle_test::module_path(module)?);
    Ok(vec![task, "--console=plain".to_owned(), "-q".to_owned()])
}

/// The build directory in Gradle's `properties` report: `buildDir`, else `build` in `projectDir`.
pub fn gradle_build_dir(report: &str) -> Option<PathBuf> {
    let value = |key: &str| {
        let path = report.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix(": "))?;
        Some(PathBuf::from(path.trim())).filter(|p| p.is_absolute())
    };
    value("buildDir").or_else(|| Some(value("projectDir")?.join("build")))
}

/// Whether the APK at `path`, relative to `outputs/apk`, is one `variant` makes and a device
/// installs: its directories spell the variant (`free/debug` for `freeDebug`), or end with it, since
/// `assembleDebug` builds every flavor. Test APKs and unsigned ones aren't.
pub fn is_variant_apk(path: &Path, variant: &str) -> bool {
    let parts: Vec<String> = path.iter().map(|c| c.to_string_lossy().to_lowercase()).collect();
    let Some((file, dirs)) = parts.split_last() else { return false };
    let wanted = variant.to_lowercase();
    file.ends_with(".apk")
        && !file.ends_with("-unsigned.apk")
        && dirs.first().is_none_or(|d| d != "androidtest")
        && (dirs.concat() == wanted || dirs.last() == Some(&wanted))
}

/// A Bazel target: a label in the workspace or a repository of it.
pub fn bazel_label(label: &str) -> Result<String, String> {
    let ok = ["//", "@", ":"].iter().any(|p| label.starts_with(p))
        && !label.contains("...")
        && !label.contains('*')
        && !label.chars().any(|c| c.is_whitespace() || c.is_control());
    if ok { Ok(label.to_owned()) } else { Err(format!("`target` is one Bazel label (`//app:app`), not `{}`", label.escape_debug())) }
}

/// `bazel build` of `label` with its events in `events`. An Apple app is asked for as a `.app`
/// directory, which a simulator installs, and not as the `.ipa` rules_apple packs by default.
pub fn bazel_args(label: &str, configs: &[String], apple: bool, events: &Path) -> Vec<String> {
    let mut a = bazel_test::dex_args(label, None, events);
    let mut options: Vec<String> = configs.iter().map(|c| format!("--config={c}")).collect();
    if apple {
        options.push("--define=apple.experimental.tree_artifact_outputs=1".to_owned());
    }
    a.splice(1..1, options);
    a
}

/// The apps among the files a Bazel build names: APKs and `.app` directories (named by the files in
/// them), then the `.ipa`s, which no simulator installs.
pub fn bazel_apps(files: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut apps, mut ipas) = (Vec::new(), Vec::new());
    let ends = |p: &Path, ext: &str| p.extension().is_some_and(|e| e == ext);
    for f in files {
        // The outermost `.app`: a watch app or an extension is inside its phone app.
        let outer = f.ancestors().filter(|p| ends(p, "app")).last();
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (list, found) = match outer {
            Some(app) => (&mut apps, app),
            None if ends(f, "apk") && !name.ends_with("_unsigned.apk") => (&mut apps, f.as_path()),
            None if ends(f, "ipa") => (&mut ipas, f.as_path()),
            None => continue,
        };
        if !list.iter().any(|a: &PathBuf| a == found) {
            list.push(found.to_owned());
        }
    }
    (apps, ipas)
}

/// The lines of a failed build's output that say why, in order and once each; its last lines when
/// none does.
pub fn errors(output: &str) -> Vec<String> {
    let lines = || output.lines().map(str::trim_end).filter(|l| !l.trim().is_empty());
    let mut found: Vec<&str> = Vec::new();
    for l in lines().filter(|l| is_error(l.trim())) {
        if found.len() < MAX_ERRORS && !found.contains(&l) {
            found.push(l);
        }
    }
    if found.is_empty() {
        let all: Vec<&str> = lines().collect();
        found = all[all.len().saturating_sub(MAX_ERRORS)..].to_vec();
    }
    found.iter().map(|l| l.chars().take(MAX_ERROR_CHARS).collect()).collect()
}

/// What to do about a Gradle build that found no JDK, or one its Android plugin or Gradle itself
/// can't run on (#4396); None for any other output. The Android Gradle plugin has needed JDK 17
/// since 8.0, and Gradle refuses a JDK newer than it knows.
pub fn jdk_advice(output: &str, windows: bool, mac: bool) -> Option<String> {
    let install = match (windows, mac) {
        (true, _) => "`winget install EclipseAdoptium.Temurin.17.JDK`",
        (_, true) => "`brew install --cask temurin@17`",
        _ => "`sudo apt-get install -y openjdk-17-jdk-headless` (Debian, Ubuntu)",
    };
    let has = |text: &str| output.contains(text);
    if has("JAVA_HOME is not set and no 'java' command") || has("Unable to locate a Java Runtime") {
        Some(format!("Gradle found no JDK: install JDK 17, {install}, or set JAVA_HOME to one"))
    } else if has("JAVA_HOME is set to an invalid directory") {
        Some(format!("JAVA_HOME names no JDK: set it to one, or install JDK 17: {install}"))
    } else if has("Android Gradle plugin requires Java ") {
        Some(format!("this project's Android Gradle plugin needs a newer JDK: set JAVA_HOME to it (JDK 17: {install})"))
    } else if has("Unsupported class file major version") {
        Some(format!("the JDK is newer than this project's Gradle supports: set JAVA_HOME to JDK 17 ({install})"))
    } else {
        None
    }
}

/// clang's, swiftc's, javac's and Bazel's `error:`, kotlinc's `e: `, Gradle's summary and the
/// causes it lists (`> `), which its progress lines begin with too.
fn is_error(line: &str) -> bool {
    let lower = line.to_lowercase();
    let word = lower.match_indices("error:").any(|(i, _)| lower[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric() && c != '_'));
    let cause = line.strip_prefix("> ").is_some_and(|rest| !["Task ", "Configure ", "Transform "].iter().any(|p| rest.starts_with(p)));
    word || cause
        || line.starts_with("e: ")
        || line.contains("BUILD FAILED")
        || line.contains("What went wrong")
        || line.starts_with("FAILURE:")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_directory_says_which_tools_build_it() {
        assert_eq!(tools_of(&names(&["App.xcodeproj", "README.md"])), [Tool::Xcode]);
        assert_eq!(tools_of(&names(&["gradlew", "settings.gradle.kts"])), [Tool::Gradle]);
        assert_eq!(tools_of(&names(&["MODULE.bazel", "gradlew"])), [Tool::Gradle, Tool::Bazel]);
        assert!(tools_of(&names(&[".xcodeproj", "src"])).is_empty());
        assert_eq!(xcode_projects(&names(&["B.xcodeproj", "A.xcodeproj"])), ["A.xcodeproj", "B.xcodeproj"]);
        assert_eq!(xcode_projects(&names(&["A.xcodeproj", "A.xcworkspace"])), ["A.xcworkspace"], "the workspace holds the project");
    }

    #[test]
    fn xcodebuild_builds_a_scheme_for_any_simulator_or_one() {
        let mut x = Xcodebuild {
            project: "/p/App.xcodeproj".into(),
            scheme: "App".into(),
            configuration: "Debug".into(),
            target: Target::Ios,
            simulator: None,
            derived_data: "/p/build/dd".into(),
        };
        assert_eq!(
            x.build().unwrap().join(" "),
            "-project /p/App.xcodeproj -scheme App -configuration Debug -sdk iphonesimulator -destination generic/platform=iOS Simulator \
             -derivedDataPath /p/build/dd CODE_SIGNING_ALLOWED=NO -quiet build"
        );
        x.project = "/p/App.xcworkspace".into();
        x.target = Target::TvOs;
        x.simulator = Some("U-1".into());
        let settings = x.settings().unwrap();
        assert_eq!(settings[0], "-workspace");
        assert!(settings.contains(&"platform=tvOS Simulator,id=U-1".to_owned()), "{settings:?}");
        assert!(settings.ends_with(&names(&["-showBuildSettings", "-json"])), "{settings:?}");
        x.target = Target::Android;
        assert!(x.build().is_err());
    }

    #[test]
    fn a_schemes_apps_are_read_from_its_settings() {
        let one = |name: &str| format!(r#"{{"buildSettings":{{"TARGET_BUILD_DIR":"/dd/Debug","FULL_PRODUCT_NAME":"{name}"}}}}"#);
        let json = format!("[{},{},{},{{}}]", one("App.app"), one("Kit.framework"), one("App.app"));
        assert_eq!(xcode_apps(&json), [PathBuf::from("/dd/Debug/App.app")]);
        assert_eq!(xcode_apps(&format!("note: using the first destination\n{json}\n")).len(), 1);
        assert!(xcode_apps("xcodebuild: error: no scheme").is_empty());
    }

    #[test]
    fn gradle_assembles_a_variant_and_its_apks_are_told_from_the_others() {
        assert_eq!(gradle_args("app", "freeDebug").unwrap(), [":app:assembleFreeDebug", "--console=plain"]);
        assert_eq!(gradle_args("", "debug").unwrap()[0], ":assembleDebug");
        assert!(
            gradle_args("app", "debug --init-script x").is_err()
                && gradle_args("app", "").is_err()
                && gradle_args("../x", "debug").is_err()
        );
        for (path, variant, yes) in [
            ("debug/app-debug.apk", "debug", true),
            ("free/debug/app-free-debug.apk", "freeDebug", true),
            ("free/debug/app-free-debug.apk", "debug", true),
            ("paid/debug/app-paid-debug.apk", "freeDebug", false),
            ("release/app-release-unsigned.apk", "release", false),
            ("androidTest/debug/app-debug-androidTest.apk", "debug", false),
            ("debug/output-metadata.json", "debug", false),
        ] {
            assert_eq!(is_variant_apk(Path::new(path), variant), yes, "{path} {variant}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_moved_build_directory_is_read_from_gradles_properties() {
        assert_eq!(gradle_build_dir("projectDir: /p/app\nbuildDir: /out/app\n"), Some("/out/app".into()));
        assert_eq!(gradle_build_dir("projectDir: /p/app\n"), Some("/p/app/build".into()));
        assert_eq!(gradle_build_dir("buildDir: build\n"), None);
    }

    #[test]
    fn bazel_builds_one_label_and_names_its_apps() {
        assert!(bazel_label("//app:app").is_ok() && bazel_label(":app").is_ok());
        for bad in ["//...", "--config=x", "app", "//a b", "//a:*", ""] {
            assert!(bazel_label(bad).is_err(), "{bad}");
        }
        let args = bazel_args("//app", &names(&["android"]), false, Path::new("/e"));
        assert_eq!((args[0].as_str(), args[1].as_str()), ("build", "--config=android"));
        assert_eq!(args.last().map(String::as_str), Some("//app"));
        assert!(bazel_args("//app", &[], true, Path::new("/e"))[1].contains("tree_artifact_outputs"));
        let files = ["/o/App.app/Info.plist", "/o/App.app/Watch/W.app/W", "/o/a.apk", "/o/a_unsigned.apk", "/o/a_deploy.jar", "/o/App.ipa"];
        let (apps, ipas) = bazel_apps(&files.map(PathBuf::from));
        assert_eq!(apps, [PathBuf::from("/o/App.app"), PathBuf::from("/o/a.apk")]);
        assert_eq!(ipas, [PathBuf::from("/o/App.ipa")]);
    }

    #[test]
    fn a_gradle_build_without_a_jdk_it_can_use_says_which_to_install() {
        let none =
            "\nERROR: JAVA_HOME is not set and no 'java' command could be found in your PATH.\n\nPlease set the JAVA_HOME variable\n";
        let stub = "The operation couldn\u{2019}t be completed. Unable to locate a Java Runtime.\nPlease visit http://www.java.com\n";
        let advice = |out: &str| jdk_advice(out, false, false).unwrap_or_default();
        assert!(advice(none).starts_with("Gradle found no JDK: install JDK 17, `sudo apt-get install"), "{}", advice(none));
        assert!(jdk_advice(stub, false, true).unwrap().contains("brew install --cask temurin@17"));
        assert!(jdk_advice(none, true, false).unwrap().contains("winget install"));
        assert!(advice("ERROR: JAVA_HOME is set to an invalid directory: /nope").contains("names no JDK"));
        assert!(
            advice("   > Android Gradle plugin requires Java 17 to run. You are currently using Java 11.").contains("needs a newer JDK")
        );
        assert!(advice("> Unsupported class file major version 71").contains("newer than this project's Gradle"));
        assert_eq!(jdk_advice("e: file:///p/Main.kt:3:9 Unresolved reference: nope", false, false), None);
    }

    #[test]
    fn a_failed_builds_errors_are_picked_out_of_its_log() {
        let gradle = "> Task :app:preBuild UP-TO-DATE\n> Task :app:compileDebugKotlin FAILED\ne: file:///p/Main.kt:3:9 Unresolved reference 'nope'.\n\nFAILURE: Build failed with an exception.\n\n* What went wrong:\nExecution failed for task ':app:compileDebugKotlin'.\n> Compilation error. See log for more details\n\nBUILD FAILED in 2s\n";
        let found = errors(gradle);
        assert_eq!(found[0], "e: file:///p/Main.kt:3:9 Unresolved reference 'nope'.", "{found:?}");
        assert!(found.iter().all(|l| !l.contains("Task :app:pre")), "{found:?}");
        assert_eq!(
            errors("/p/A.swift:1:5: error: cannot find 'x'\n/p/A.swift:1:5: error: cannot find 'x'\nnote: y"),
            ["/p/A.swift:1:5: error: cannot find 'x'"]
        );
        assert_eq!(errors("one\n\ntwo\n"), ["one", "two"], "nothing matched: the last lines");
        assert_eq!(errors("ld: no_error: here\nx").len(), 2, "no word of its own: the tail");
        let many: String = (0..200).map(|i| format!("a.c:{i}: error: {}\n", "é".repeat(900))).collect();
        let found = errors(&many);
        assert_eq!((found.len(), found[0].chars().count()), (MAX_ERRORS, MAX_ERROR_CHARS));
    }
}
