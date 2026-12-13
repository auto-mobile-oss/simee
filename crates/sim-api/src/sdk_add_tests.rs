#![allow(clippy::unwrap_used)]

use super::*;

const SETTINGS_KTS: &str =
    "dependencyResolutionManagement {\n    repositories {\n        google()\n        mavenCentral()\n    }\n}\ninclude(\":app\")\n";
const APP_KTS: &str = "plugins {\n    id(\"com.android.application\")\n    id(\"org.jetbrains.kotlin.android\")\n}\n\nandroid {\n    namespace = \"com.example.shop\"\n    defaultConfig {\n        minSdk = 26\n    }\n}\n\ndependencies {\n    implementation(\"androidx.core:core-ktx:1.15.0\")\n}\n";
const APP_GROOVY: &str = "plugins {\n    id 'com.android.application'\n    id 'org.jetbrains.kotlin.android'\n}\n\nandroid {\n    namespace 'com.example.old'\n    defaultConfig {\n        minSdkVersion 26\n    }\n}\n\ndependencies {\n    implementation 'androidx.core:core-ktx:1.15.0'\n}\n";
const CATALOG: &str = "[versions]\nagp = \"8.7.0\"\n\n[libraries]\nandroidx-core = { module = \"androidx.core:core-ktx\", version = \"1.15.0\" }\n\n[plugins]\nandroid-application = { id = \"com.android.application\", version.ref = \"agp\" }\n";
const APP_CATALOG: &str = "plugins {\n    alias(libs.plugins.android.application)\n    alias(libs.plugins.kotlin.android)\n}\n\nandroid {\n    namespace = \"com.example.cat\"\n    defaultConfig {\n        minSdk = 26\n    }\n}\n\ndependencies {\n    implementation(libs.androidx.core)\n}\n";
const PACKAGE_SWIFT: &str = "// swift-tools-version: 6.0\nimport PackageDescription\n\nlet package = Package(\n    name: \"Shop\",\n    platforms: [.iOS(.v17)],\n    dependencies: [\n        .package(url: \"https://github.com/apple/swift-collections\", from: \"1.1.0\"),\n    ],\n    targets: [\n        .executableTarget(\n            name: \"Shop\",\n            dependencies: [\n                .product(name: \"Collections\", package: \"swift-collections\"),\n            ],\n            path: \"Sources/Shop\"\n        ),\n    ]\n)\n";
const SWIFTUI_APP: &str = "import SwiftUI\n\n@main\nstruct ShopApp: App {\n    init() {\n        setup()\n    }\n\n    var body: some Scene {\n        WindowGroup { ContentView() }\n    }\n}\n";
const PROJECT_YML: &str = "name: Shop\npackages:\n  Collections:\n    url: https://github.com/apple/swift-collections\n    from: 1.1.0\ntargets:\n  Shop:\n    type: application\n    platform: iOS\n    sources:\n      - path: Shop\n    dependencies:\n      - package: Collections\n";

fn project(list: &[(&str, &str)]) -> sim_core::scratch::Scratch {
    let t = sim_core::scratch::Scratch::new("sdk-add");
    for (path, text) in list {
        let p = t.path().join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    t
}

fn git(root: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "-C"])
        .arg(root)
        .args(args)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git {args:?}");
}

fn committed(list: &[(&str, &str)]) -> sim_core::scratch::Scratch {
    let t = project(list);
    git(t.path(), &["init", "-q"]);
    git(t.path(), &["add", "."]);
    git(t.path(), &["commit", "-q", "-m", "init"]);
    t
}

fn read(t: &sim_core::scratch::Scratch, rel: &str) -> String {
    std::fs::read_to_string(t.path().join(rel)).unwrap()
}

fn run(t: &sim_core::scratch::Scratch, params: Value) -> Result<Value, String> {
    let mut p = params;
    p["path"] = json!(t.path().to_str().unwrap());
    call(&mut crate::methods::Session::default(), "sdk_add", &p)
}

fn kts() -> sim_core::scratch::Scratch {
    committed(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", APP_KTS)])
}

#[test]
fn a_dry_run_returns_the_plan_and_writes_nothing() {
    let t = kts();
    let out = run(&t, json!({})).unwrap();
    assert_eq!((out["status"].as_str(), out["applied"].as_bool(), out["platform"].as_str()), (Some("plan"), Some(false), Some("android")));
    let changes = out["changes"].as_array().unwrap();
    let build = changes.iter().find(|c| c["path"] == "app/build.gradle.kts").unwrap();
    assert!(build["diff"].as_str().unwrap().contains("+    debugImplementation(\"dev.simee:simee-sdk:0.1.0\")"));
    assert!(changes.iter().any(|c| c["created"] == true));
    assert_eq!(read(&t, "app/build.gradle.kts"), APP_KTS);
    assert!(!t.path().join("app/src/debug").exists());
    assert_eq!(out["written"], json!([]));
}

#[test]
fn apply_writes_the_plan_and_a_second_apply_changes_nothing() {
    let t = kts();
    let out = run(&t, json!({"apply": true})).unwrap();
    assert_eq!(out["status"], "applied");
    let written: Vec<&str> = out["written"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(written.contains(&"app/build.gradle.kts") && written.contains(&"app/src/debug/AndroidManifest.xml"), "{written:?}");
    assert!(read(&t, "app/build.gradle.kts").contains("    debugImplementation(\"dev.simee:simee-sdk:0.1.0\")\n}"));
    assert!(read(&t, "app/src/debug/kotlin/com/example/shop/SimeeSdkInit.kt").contains("Simee.initialize"));
    // No staging file is left, and nothing was committed.
    let names: Vec<String> =
        std::fs::read_dir(t.path().join("app")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert!(names.iter().all(|n| !n.ends_with(".simee-sdk-add")), "{names:?}");
    let before = read(&t, "app/build.gradle.kts");
    // The second run: the files are now uncommitted, and still nothing is planned, so nothing is refused or written.
    let again = run(&t, json!({"apply": true})).unwrap();
    assert_eq!((again["status"].as_str(), again["written"].clone()), (Some("already_added"), json!([])));
    assert_eq!(read(&t, "app/build.gradle.kts"), before);
}

#[test]
fn a_file_with_uncommitted_changes_is_refused_by_name_and_nothing_is_written() {
    let t = kts();
    std::fs::write(t.path().join("app/build.gradle.kts"), format!("{APP_KTS}// mine\n")).unwrap();
    let e = run(&t, json!({"apply": true})).unwrap_err();
    assert!(e.contains("app/build.gradle.kts") && e.contains("uncommitted") && e.contains("allow_dirty"), "{e}");
    assert!(!t.path().join("app/src/debug").exists());
    assert!(read(&t, "app/build.gradle.kts").ends_with("// mine\n"));
    // A dry run still plans, and names the file.
    let out = run(&t, json!({})).unwrap();
    assert_eq!(out["dirty"], json!(["app/build.gradle.kts"]));
    // The caller may override, and the edit lands beside the user's own.
    let out = run(&t, json!({"apply": true, "allow_dirty": true})).unwrap();
    assert_eq!(out["status"], "applied");
    let after = read(&t, "app/build.gradle.kts");
    assert!(after.contains("debugImplementation") && after.ends_with("// mine\n"));
}

#[test]
fn a_staged_change_and_an_untracked_file_count_as_uncommitted() {
    let t = kts();
    std::fs::write(t.path().join("app/build.gradle.kts"), format!("{APP_KTS}// staged\n")).unwrap();
    git(t.path(), &["add", "app/build.gradle.kts"]);
    assert!(run(&t, json!({"apply": true})).unwrap_err().contains("app/build.gradle.kts"));
    let u = project(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", APP_KTS)]);
    git(u.path(), &["init", "-q"]);
    assert!(run(&u, json!({"apply": true})).unwrap_err().contains("app/build.gradle.kts"));
}

#[test]
fn a_project_outside_git_is_edited() {
    let t = project(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", APP_KTS)]);
    assert_eq!(run(&t, json!({"apply": true})).unwrap()["status"], "applied");
}

#[test]
fn groovy_dsl_is_written_in_groovy() {
    let t = committed(&[("settings.gradle", SETTINGS_KTS), ("app/build.gradle", APP_GROOVY)]);
    run(&t, json!({"apply": true})).unwrap();
    assert!(read(&t, "app/build.gradle").contains("    debugImplementation 'dev.simee:simee-sdk:0.1.0'\n}"));
}

#[test]
fn a_version_catalog_gets_an_entry_and_the_build_file_an_alias() {
    let t =
        committed(&[("settings.gradle.kts", SETTINGS_KTS), ("gradle/libs.versions.toml", CATALOG), ("app/build.gradle.kts", APP_CATALOG)]);
    let out = run(&t, json!({"apply": true})).unwrap();
    assert_eq!(out["status"], "applied");
    assert!(read(&t, "gradle/libs.versions.toml").contains("simee-sdk = { module = \"dev.simee:simee-sdk\""));
    assert!(read(&t, "app/build.gradle.kts").contains("debugImplementation(libs.simee.sdk)"));
    assert_eq!(run(&t, json!({"apply": true})).unwrap()["status"], "already_added");
}

#[test]
fn several_app_modules_ask_for_one_and_apply_writes_nothing_until_named() {
    let wear = APP_KTS.replace("com.example.shop", "com.example.wear");
    let t = committed(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", APP_KTS), ("wear/build.gradle.kts", &wear)]);
    let out = run(&t, json!({"apply": true})).unwrap();
    assert_eq!(
        (out["status"].as_str(), out["options"].clone(), out["written"].clone()),
        (Some("choose"), json!([":app", ":wear"]), json!([]))
    );
    assert_eq!(read(&t, "wear/build.gradle.kts"), wear);
    let out = run(&t, json!({"apply": true, "module": ":wear"})).unwrap();
    assert_eq!(out["module"], ":wear");
    assert!(read(&t, "wear/build.gradle.kts").contains("debugImplementation"));
    assert_eq!(read(&t, "app/build.gradle.kts"), APP_KTS);
}

#[test]
fn an_unknown_layout_prints_the_lines_and_writes_nothing() {
    let t = committed(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", "plugins { id(\"java\") }\n")]);
    let out = run(&t, json!({"apply": true})).unwrap();
    assert_eq!((out["status"].as_str(), out["applied"].as_bool()), (Some("manual"), Some(false)));
    assert!(out["manual"][0]["lines"][0].as_str().unwrap().contains("debugImplementation"));
    assert_eq!(read(&t, "app/build.gradle.kts"), "plugins { id(\"java\") }\n");
}

#[test]
fn package_swift_gets_the_package_and_a_debug_initialize() {
    let t = committed(&[("Package.swift", PACKAGE_SWIFT), ("Sources/Shop/ShopApp.swift", SWIFTUI_APP)]);
    let out = run(&t, json!({"apply": true})).unwrap();
    assert_eq!(out["platform"], "ios");
    assert!(read(&t, "Package.swift").contains(".product(name: \"SimeeSDK\", package: \"simee-sdk\")"));
    let app = read(&t, "Sources/Shop/ShopApp.swift");
    assert!(app.contains("#if DEBUG\n        Simee.initialize()\n        #endif"), "{app}");
    assert_eq!(run(&t, json!({"apply": true})).unwrap()["status"], "already_added");
}

#[test]
fn xcodegen_gets_the_package_and_the_target_dependency() {
    let t = committed(&[("project.yml", PROJECT_YML), ("Shop/ShopApp.swift", SWIFTUI_APP)]);
    run(&t, json!({"apply": true, "platform": "ios"})).unwrap();
    let yml = read(&t, "project.yml");
    assert!(
        yml.contains("  simee-sdk:\n    url: https://github.com/auto-mobile-oss/simee-sdk\n") && yml.contains("        product: SimeeSDK"),
        "{yml}"
    );
    assert_eq!(run(&t, json!({"apply": true})).unwrap()["status"], "already_added");
}

#[test]
fn an_xcodeproj_is_manual_and_never_written() {
    let t = committed(&[("Shop.xcodeproj/project.pbxproj", "// !$*UTF8*$!\n"), ("Shop/ShopApp.swift", SWIFTUI_APP)]);
    let out = run(&t, json!({"apply": true})).unwrap();
    assert_eq!((out["status"].as_str(), out["written"].clone()), (Some("manual"), json!([])));
    assert_eq!(read(&t, "Shop.xcodeproj/project.pbxproj"), "// !$*UTF8*$!\n");
}

#[test]
fn no_project_and_bad_parameters_are_answered() {
    let t = project(&[("README.md", "hi")]);
    assert_eq!(run(&t, json!({})).unwrap()["status"], "no_project");
    assert!(run(&t, json!({"platform": "web"})).unwrap_err().contains("android"));
    assert!(run(&t, json!({"apply": "yes"})).unwrap_err().contains("apply"));
    assert!(call(&mut crate::methods::Session::default(), "sdk_add", &json!({"path": "/no/such/dir"})).is_err());
}

#[test]
fn build_output_and_hidden_directories_are_not_read() {
    let t = committed(&[
        ("settings.gradle.kts", SETTINGS_KTS),
        ("app/build.gradle.kts", APP_KTS),
        ("app/build/generated/build.gradle.kts", APP_KTS),
        (".idea/build.gradle", APP_GROOVY),
    ]);
    assert_eq!(run(&t, json!({})).unwrap()["status"], "plan");
}
