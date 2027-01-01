use super::*;

fn files(list: &[(&str, &str)]) -> Files {
    list.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect()
}

fn plan_of(f: &Files, opts: &Options) -> Plan {
    match plan(f, opts) {
        Answer::Plan(p) => p,
        other => panic!("expected a plan, got {other:?}"),
    }
}

fn change<'a>(p: &'a Plan, path: &str) -> &'a FileChange {
    p.changes
        .iter()
        .find(|c| c.path == path)
        .unwrap_or_else(|| panic!("no change for {path}: {:?}", p.changes.iter().map(|c| &c.path).collect::<Vec<_>>()))
}

/// Applies the plan and plans again: the answer must be `AlreadyAdded`.
fn assert_idempotent(mut f: Files, opts: &Options) {
    let p = plan_of(&f, opts);
    p.apply_to(&mut f);
    match plan(&f, opts) {
        Answer::AlreadyAdded(_) => {}
        Answer::Plan(second) if second.changes.is_empty() => {}
        other => panic!("a second run planned {other:?}"),
    }
}

const SETTINGS_KTS: &str = "pluginManagement {\n    repositories {\n        google()\n        mavenCentral()\n    }\n}\ndependencyResolutionManagement {\n    repositories {\n        google()\n        mavenCentral()\n    }\n}\nrootProject.name = \"Shop\"\ninclude(\":app\")\n";

const APP_KTS: &str = "plugins {\n    id(\"com.android.application\")\n    id(\"org.jetbrains.kotlin.android\")\n}\n\nandroid {\n    namespace = \"com.example.shop\"\n    compileSdk = 35\n\n    defaultConfig {\n        applicationId = \"com.example.shop\"\n        minSdk = 26\n    }\n}\n\ndependencies {\n    implementation(\"androidx.core:core-ktx:1.15.0\")\n    testImplementation(\"junit:junit:4.13.2\")\n}\n";

const APP_GROOVY: &str = "plugins {\n    id 'com.android.application'\n    id 'org.jetbrains.kotlin.android'\n}\n\nandroid {\n    namespace 'com.example.old'\n    defaultConfig {\n        minSdkVersion 21\n    }\n}\n\ndependencies {\n    implementation 'androidx.core:core-ktx:1.15.0'\n}\n";

const CATALOG_TOML: &str = "[versions]\nagp = \"8.7.0\"\nminSdk = \"26\"\n\n[libraries]\nandroidx-core = { module = \"androidx.core:core-ktx\", version = \"1.15.0\" }\n\n[plugins]\nandroid-application = { id = \"com.android.application\", version.ref = \"agp\" }\n";

const APP_CATALOG_KTS: &str = "plugins {\n    alias(libs.plugins.android.application)\n    alias(libs.plugins.kotlin.android)\n}\n\nandroid {\n    namespace = \"com.example.cat\"\n    defaultConfig {\n        minSdk = libs.versions.minSdk.get().toInt()\n    }\n}\n\ndependencies {\n    implementation(libs.androidx.core)\n}\n";

fn kts_project() -> Files {
    files(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", APP_KTS)])
}

#[test]
fn kotlin_dsl_adds_a_debug_dependency_and_a_debug_initializer() {
    let p = plan_of(&kts_project(), &Options::default());
    assert_eq!((p.platform, p.module.as_str()), (Platform::Android, ":app"));
    let build = change(&p, "app/build.gradle.kts").after();
    assert!(build.contains("    debugImplementation(\"dev.simee:simee-sdk:0.1.0\")\n}\n"), "{build}");
    let init = change(&p, "app/src/debug/kotlin/com/example/shop/SimeeSdkInit.kt");
    assert!(init.before.is_none());
    let src = init.after();
    assert!(src.starts_with("package com.example.shop\n"));
    assert!(src.contains("class SimeeSdkInit : ContentProvider()") && src.contains(coords::ANDROID_INIT_STATEMENT));
    let manifest = change(&p, "app/src/debug/AndroidManifest.xml").after();
    assert!(manifest.contains("android:name=\"com.example.shop.SimeeSdkInit\"") && manifest.contains("${applicationId}.simee-sdk-init"));
    assert!(p.manual.is_empty() && p.warnings.is_empty());
}

#[test]
fn the_diff_is_unified_with_hunk_headers() {
    let p = plan_of(&kts_project(), &Options::default());
    let d = change(&p, "app/build.gradle.kts").diff();
    assert_eq!(
        d,
        "--- a/app/build.gradle.kts\n+++ b/app/build.gradle.kts\n@@ -16,4 +16,5 @@\n dependencies {\n     implementation(\"androidx.core:core-ktx:1.15.0\")\n     testImplementation(\"junit:junit:4.13.2\")\n+    debugImplementation(\"dev.simee:simee-sdk:0.1.0\")\n }\n"
    );
    let all = p.diff();
    assert!(all.contains("--- /dev/null\n+++ b/app/src/debug/AndroidManifest.xml\n@@ -0,0 +1,"), "{all}");
}

#[test]
fn groovy_dsl_uses_groovy_syntax_and_the_manifest_namespace_fallback() {
    let f = files(&[
        ("settings.gradle", "include ':app'\ndependencyResolutionManagement { repositories { mavenCentral() } }\n"),
        ("app/build.gradle", APP_GROOVY),
    ]);
    let p = plan_of(&f, &Options::default());
    let build = change(&p, "app/build.gradle").after();
    assert!(build.contains("    debugImplementation 'dev.simee:simee-sdk:0.1.0'\n}"), "{build}");
    assert!(p.changes.iter().any(|c| c.path == "app/src/debug/kotlin/com/example/old/SimeeSdkInit.kt"));
    // minSdkVersion 21 is below the SDK's.
    assert_eq!(p.warnings.len(), 1);
    assert!(p.warnings[0].contains("minSdk is 21"));
}

#[test]
fn a_version_catalog_gets_an_entry_and_the_build_file_an_alias() {
    let f = files(&[
        ("settings.gradle.kts", SETTINGS_KTS),
        ("gradle/libs.versions.toml", CATALOG_TOML),
        ("app/build.gradle.kts", APP_CATALOG_KTS),
    ]);
    let p = plan_of(&f, &Options::default());
    let cat = change(&p, "gradle/libs.versions.toml").after();
    assert!(
        cat.contains("androidx-core = {")
            && cat.contains("\nsimee-sdk = { module = \"dev.simee:simee-sdk\", version = \"0.1.0\" }\n\n[plugins]"),
        "{cat}"
    );
    let build = change(&p, "app/build.gradle.kts").after();
    assert!(build.contains("    debugImplementation(libs.simee.sdk)\n"), "{build}");
    // minSdk came through the catalog's versions table: 26 is enough.
    assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    assert_idempotent(f, &Options::default());
}

#[test]
fn a_catalog_without_a_libraries_table_gets_one() {
    let f = files(&[
        ("settings.gradle.kts", SETTINGS_KTS),
        ("gradle/libs.versions.toml", "[plugins]\nandroid-application = { id = \"com.android.application\", version = \"8.7.0\" }\n"),
        ("app/build.gradle.kts", APP_CATALOG_KTS),
    ]);
    let p = plan_of(&f, &Options::default());
    assert!(
        change(&p, "gradle/libs.versions.toml")
            .after()
            .ends_with("\n[libraries]\nsimee-sdk = { module = \"dev.simee:simee-sdk\", version = \"0.1.0\" }\n")
    );
}

#[test]
fn an_existing_catalog_entry_under_another_name_is_reused() {
    let cat = CATALOG_TOML.replace("[plugins]", "mine = { group = \"dev.simee\", name = \"simee-sdk\", version = \"0.1.0\" }\n\n[plugins]");
    let f = files(&[("settings.gradle.kts", SETTINGS_KTS), ("gradle/libs.versions.toml", &cat), ("app/build.gradle.kts", APP_CATALOG_KTS)]);
    let p = plan_of(&f, &Options::default());
    assert!(p.changes.iter().all(|c| c.path != "gradle/libs.versions.toml"));
    assert!(change(&p, "app/build.gradle.kts").after().contains("debugImplementation(libs.mine)"));
}

#[test]
fn several_application_modules_ask_for_one() {
    let mut f = kts_project();
    f.insert("wear/build.gradle.kts".into(), APP_KTS.replace("com.example.shop", "com.example.wear"));
    // A root file only declares the plugin without applying it.
    f.insert("build.gradle.kts".into(), "plugins {\n    id(\"com.android.application\") version \"8.7.0\" apply false\n}\n".into());
    match plan(&f, &Options::default()) {
        Answer::Choose { options, .. } => assert_eq!(options, vec![":app".to_string(), ":wear".to_string()]),
        other => panic!("{other:?}"),
    }
    let p = plan_of(&f, &Options { module: Some(":wear".into()), ..Options::default() });
    assert_eq!(p.module, ":wear");
    assert!(p.changes.iter().any(|c| c.path == "wear/src/debug/AndroidManifest.xml"));
    let p = plan_of(&f, &Options { module: Some("app".into()), ..Options::default() });
    assert_eq!(p.module, ":app");
    match plan(&f, &Options { module: Some(":lib".into()), ..Options::default() }) {
        Answer::Choose { reason, options } => assert!(reason.contains(":lib") && options.len() == 2),
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_unknown_layout_returns_the_exact_lines_and_where() {
    let f = files(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", "plugins { id(\"java\") }\n")]);
    match plan(&f, &Options::default()) {
        Answer::Manual(m) => {
            assert!(m.reason.contains("com.android.application"));
            assert_eq!(m.steps[0].lines, vec!["debugImplementation(\"dev.simee:simee-sdk:0.1.0\")".to_string()]);
            assert!(m.steps[0].place.contains("dependencies"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_dependencies_block_closed_on_its_own_line_of_code_is_never_guessed() {
    let f = files(&[
        ("settings.gradle.kts", SETTINGS_KTS),
        (
            "app/build.gradle.kts",
            &APP_KTS.replace("    testImplementation(\"junit:junit:4.13.2\")\n}\n", "    testImplementation(\"junit:junit:4.13.2\") }\n"),
        ),
    ]);
    match plan(&f, &Options::default()) {
        Answer::Manual(m) => {
            assert!(m.reason.contains("dependencies block"));
            // Every piece is listed: dependency, debug manifest, initializer.
            assert_eq!(m.steps.len(), 3);
            assert_eq!(m.steps[2].file, "app/src/debug/kotlin/com/example/shop/SimeeSdkInit.kt");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_module_without_a_namespace_is_manual() {
    let f = files(&[
        ("settings.gradle.kts", SETTINGS_KTS),
        ("app/build.gradle.kts", &APP_KTS.replace("    namespace = \"com.example.shop\"\n", "")),
    ]);
    assert!(matches!(plan(&f, &Options::default()), Answer::Manual(m) if m.reason.contains("namespace")));
}

#[test]
fn a_module_without_a_dependencies_block_gets_one() {
    let f = files(&[
        ("settings.gradle.kts", SETTINGS_KTS),
        (
            "app/build.gradle.kts",
            "plugins {\n    id(\"com.android.application\")\n    kotlin(\"android\")\n}\nandroid {\n    namespace = \"a.b\"\n}",
        ),
    ]);
    let after = change(&plan_of(&f, &Options::default()), "app/build.gradle.kts").after();
    assert!(after.ends_with("}\n\ndependencies {\n    debugImplementation(\"dev.simee:simee-sdk:0.1.0\")\n}\n"), "{after}");
}

#[test]
fn braces_in_strings_and_comments_dont_end_the_dependencies_block() {
    let app = "plugins { id(\"com.android.application\"); id(\"org.jetbrains.kotlin.android\") }\nandroid { namespace = \"a.b\" }\ndependencies {\n    // } not the end\n    implementation(\"x:y:1\") /* } */\n    api(\"}\")\n}\n";
    let f = files(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", app)]);
    let after = change(&plan_of(&f, &Options::default()), "app/build.gradle.kts").after();
    assert!(after.ends_with("    api(\"}\")\n    debugImplementation(\"dev.simee:simee-sdk:0.1.0\")\n}\n"), "{after}");
}

#[test]
fn a_missing_maven_central_is_a_manual_step_and_plugin_repositories_dont_count() {
    let settings = "pluginManagement {\n    repositories {\n        mavenCentral()\n    }\n}\ndependencyResolutionManagement {\n    repositories {\n        google()\n    }\n}\n";
    let f = files(&[("settings.gradle.kts", settings), ("app/build.gradle.kts", APP_KTS)]);
    let p = plan_of(&f, &Options::default());
    assert_eq!(p.manual.len(), 1);
    assert_eq!(p.manual[0].lines, vec!["mavenCentral()".to_string()]);
    // A comment is no repository either.
    let f = files(&[("settings.gradle.kts", "// mavenCentral()\n"), ("app/build.gradle.kts", APP_KTS)]);
    assert_eq!(plan_of(&f, &Options::default()).manual.len(), 1);
    // The project-level repositories count.
    let f = files(&[("build.gradle.kts", "allprojects { repositories { mavenCentral() } }\n"), ("app/build.gradle.kts", APP_KTS)]);
    assert!(plan_of(&f, &Options::default()).manual.is_empty());
}

#[test]
fn an_existing_debug_manifest_gets_the_provider_inside_application() {
    let mut f = kts_project();
    f.insert(
        "app/src/debug/AndroidManifest.xml".into(),
        "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\">\n    <application android:label=\"Debug\">\n        <activity android:name=\".Dev\" />\n    </application>\n</manifest>\n".into(),
    );
    let p = plan_of(&f, &Options::default());
    let m = change(&p, "app/src/debug/AndroidManifest.xml").after();
    assert!(m.contains("/>\n        <provider\n            android:name=\"com.example.shop.SimeeSdkInit\""), "{m}");
    assert!(m.contains("    </application>"));
    // With no <application>, one is added.
    f.insert(
        "app/src/debug/AndroidManifest.xml".into(),
        "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\">\n</manifest>\n".into(),
    );
    let m = change(&plan_of(&f, &Options::default()), "app/src/debug/AndroidManifest.xml").after();
    assert!(m.contains("    <application>\n        <provider") && m.contains("    </application>\n</manifest>"), "{m}");
    assert_idempotent(f, &Options::default());
}

#[test]
fn a_second_run_plans_nothing_for_every_android_fixture() {
    assert_idempotent(kts_project(), &Options::default());
    assert_idempotent(files(&[("settings.gradle", "mavenCentral()\n"), ("app/build.gradle", APP_GROOVY)]), &Options::default());
    let mut f = kts_project();
    let p = plan_of(&f, &Options::default());
    p.apply_to(&mut f);
    assert!(matches!(plan(&f, &Options::default()), Answer::AlreadyAdded(m) if m.contains(":app")));
}

#[test]
fn a_partly_edited_project_plans_only_what_is_missing() {
    let mut f = kts_project();
    f.insert(
        "app/build.gradle.kts".into(),
        APP_KTS.replace("    testImplementation", "    debugImplementation(\"dev.simee:simee-sdk:0.1.0\")\n    testImplementation"),
    );
    let p = plan_of(&f, &Options::default());
    assert!(p.changes.iter().all(|c| c.path != "app/build.gradle.kts"));
    assert_eq!(p.changes.len(), 2);
}

#[test]
fn a_catalog_that_does_not_parse_is_manual() {
    let f =
        files(&[("settings.gradle.kts", SETTINGS_KTS), ("gradle/libs.versions.toml", "[libraries\n"), ("app/build.gradle.kts", APP_KTS)]);
    assert!(matches!(plan(&f, &Options::default()), Answer::Manual(m) if m.reason.contains("libs.versions.toml")));
}

// --- iOS ---

const SWIFTUI_APP: &str =
    "import SwiftUI\n\n@main\nstruct ShopApp: App {\n    var body: some Scene {\n        WindowGroup { ContentView() }\n    }\n}\n";

const PACKAGE_SWIFT_SRC: &str = "// swift-tools-version: 6.0\nimport PackageDescription\n\nlet package = Package(\n    name: \"Shop\",\n    platforms: [.iOS(.v17)],\n    dependencies: [\n        .package(url: \"https://github.com/apple/swift-collections\", from: \"1.1.0\"),\n    ],\n    targets: [\n        .executableTarget(\n            name: \"Shop\",\n            dependencies: [\n                .product(name: \"Collections\", package: \"swift-collections\"),\n            ],\n            path: \"Sources/Shop\"\n        ),\n        .testTarget(name: \"ShopTests\", dependencies: [\"Shop\"]),\n    ]\n)\n";

fn package_project() -> Files {
    files(&[("Package.swift", PACKAGE_SWIFT_SRC), ("Sources/Shop/ShopApp.swift", SWIFTUI_APP)])
}

#[test]
fn package_swift_gets_the_package_the_product_and_a_debug_init() {
    let p = plan_of(&package_project(), &Options::default());
    assert_eq!((p.platform, p.module.as_str()), (Platform::Ios, "Shop"));
    let pkg = change(&p, "Package.swift").after();
    assert!(
        pkg.contains(
            "from: \"1.1.0\"),\n        .package(url: \"https://github.com/auto-mobile-oss/simee-sdk-ios\", from: \"0.1.0\"),\n    ],"
        ),
        "{pkg}"
    );
    assert!(
        pkg.contains(
            "package: \"swift-collections\"),\n                .product(name: \"SimeeSDK\", package: \"simee-sdk-ios\"),\n            ],"
        ),
        "{pkg}"
    );
    // The test target's dependencies array is left alone.
    assert!(pkg.contains(".testTarget(name: \"ShopTests\", dependencies: [\"Shop\"])"));
    let app = change(&p, "Sources/Shop/ShopApp.swift").after();
    assert_eq!(
        app,
        "import SwiftUI\n#if DEBUG\nimport SimeeSDK\n#endif\n\n@main\nstruct ShopApp: App {\n    init() {\n        #if DEBUG\n        Simee.initialize()\n        #endif\n    }\n\n    var body: some Scene {\n        WindowGroup { ContentView() }\n    }\n}\n"
    );
    assert_idempotent(package_project(), &Options::default());
}

#[test]
fn an_existing_init_gets_the_call_at_its_top() {
    let app = "import SwiftUI\n\n@main\nstruct ShopApp: App {\n    init() {\n        setup()\n    }\n    var body: some Scene { WindowGroup { Text(\"x\") } }\n}\n";
    let f = files(&[("Package.swift", PACKAGE_SWIFT_SRC), ("Sources/Shop/ShopApp.swift", app)]);
    let after = change(&plan_of(&f, &Options::default()), "Sources/Shop/ShopApp.swift").after();
    assert!(after.contains("    init() {\n        #if DEBUG\n        Simee.initialize()\n        #endif\n        setup()\n"), "{after}");
}

#[test]
fn a_uikit_app_delegate_gets_the_call_in_did_finish_launching() {
    let app = "import UIKit\n\n@main\nclass AppDelegate: UIResponder, UIApplicationDelegate {\n    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?) -> Bool {\n        return true\n    }\n}\n";
    let f = files(&[("Package.swift", PACKAGE_SWIFT_SRC), ("Sources/Shop/AppDelegate.swift", app)]);
    let after = change(&plan_of(&f, &Options::default()), "Sources/Shop/AppDelegate.swift").after();
    assert!(after.contains("-> Bool {\n        #if DEBUG\n        Simee.initialize()\n        #endif\n        return true"), "{after}");
    assert_idempotent(f, &Options::default());
}

#[test]
fn no_entry_point_leaves_the_dependency_planned_and_the_call_manual() {
    let f = files(&[("Package.swift", PACKAGE_SWIFT_SRC), ("Sources/Shop/Lib.swift", "struct Lib {}\n")]);
    let p = plan_of(&f, &Options::default());
    assert_eq!(p.changes.len(), 1);
    assert_eq!(p.manual.len(), 1);
    assert!(p.manual[0].lines.contains(&"Simee.initialize()".to_string()));
}

#[test]
fn package_swift_shapes_that_cant_be_edited_are_manual() {
    let no_deps = PACKAGE_SWIFT_SRC.replace(
        "    dependencies: [\n        .package(url: \"https://github.com/apple/swift-collections\", from: \"1.1.0\"),\n    ],\n",
        "",
    );
    let f = files(&[("Package.swift", &no_deps)]);
    assert!(matches!(plan(&f, &Options::default()), Answer::Manual(m) if m.steps[0].lines.len() == 2));
    let lib = "import PackageDescription\nlet package = Package(name: \"L\", targets: [.target(name: \"L\")])\n";
    assert!(
        matches!(plan(&files(&[("Package.swift", lib)]), &Options::default()), Answer::Manual(m) if m.reason.contains("executableTarget"))
    );
}

#[test]
fn several_executable_targets_ask_for_one() {
    let two = PACKAGE_SWIFT_SRC
        .replace("        .testTarget", "        .executableTarget(name: \"Tool\", dependencies: []),\n        .testTarget");
    let f = files(&[("Package.swift", &two), ("Sources/Shop/ShopApp.swift", SWIFTUI_APP)]);
    assert!(matches!(plan(&f, &Options::default()), Answer::Choose { options, .. } if options == ["Shop", "Tool"]));
    let p = plan_of(&f, &Options { module: Some("Tool".into()), ..Options::default() });
    assert_eq!(p.module, "Tool");
    let pkg = change(&p, "Package.swift").after();
    assert!(
        pkg.contains(".executableTarget(name: \"Tool\", dependencies: [.product(name: \"SimeeSDK\", package: \"simee-sdk-ios\")])"),
        "{pkg}"
    );
}

const PROJECT_YML_SRC: &str = "name: Shop\noptions:\n  bundleIdPrefix: com.example\npackages:\n  Collections:\n    url: https://github.com/apple/swift-collections\n    from: 1.1.0\ntargets:\n  Shop:\n    type: application\n    platform: iOS\n    sources:\n      - path: Shop\n    dependencies:\n      - package: Collections\n  ShopTests:\n    type: bundle.unit-test\n    platform: iOS\n    sources: [ShopTests]\n";

fn xcodegen_project() -> Files {
    files(&[("project.yml", PROJECT_YML_SRC), ("Shop/ShopApp.swift", SWIFTUI_APP), ("ShopTests/ShopTests.swift", "import XCTest\n")])
}

#[test]
fn xcodegen_gets_a_package_and_a_target_dependency() {
    let p = plan_of(&xcodegen_project(), &Options::default());
    assert_eq!(p.module, "Shop");
    let yml = change(&p, "project.yml").after();
    assert!(
        yml.contains(
            "    from: 1.1.0\n  simee-sdk-ios:\n    url: https://github.com/auto-mobile-oss/simee-sdk-ios\n    from: \"0.1.0\"\ntargets:"
        ),
        "{yml}"
    );
    assert!(yml.contains("      - package: Collections\n      - package: simee-sdk-ios\n        product: SimeeSDK\n  ShopTests:"), "{yml}");
    assert!(change(&p, "Shop/ShopApp.swift").after().contains("Simee.initialize()"));
    assert!(p.changes.iter().all(|c| c.path != "ShopTests/ShopTests.swift"));
    assert_idempotent(xcodegen_project(), &Options::default());
}

#[test]
fn xcodegen_without_packages_or_dependencies_gets_both_keys() {
    let yml = "name: Shop\ntargets:\n  Shop:\n    type: application\n    platform: iOS\n    sources: Shop\n";
    let f = files(&[("project.yml", yml), ("Shop/ShopApp.swift", SWIFTUI_APP)]);
    let after = change(&plan_of(&f, &Options::default()), "project.yml").after();
    assert_eq!(
        after,
        format!(
            "{yml}    dependencies:\n      - package: simee-sdk-ios\n        product: SimeeSDK\n\npackages:\n  simee-sdk-ios:\n    url: https://github.com/auto-mobile-oss/simee-sdk-ios\n    from: \"0.1.0\"\n"
        )
    );
    assert_idempotent(f, &Options::default());
}

#[test]
fn xcodegen_with_several_apps_or_none() {
    let two = format!("{PROJECT_YML_SRC}  ShopClip:\n    type: application\n    platform: iOS\n");
    let f = files(&[("project.yml", &two)]);
    assert!(matches!(plan(&f, &Options::default()), Answer::Choose { options, .. } if options == ["Shop", "ShopClip"]));
    let p = plan_of(&f, &Options { module: Some("ShopClip".into()), ..Options::default() });
    assert_eq!(p.module, "ShopClip");
    let none = "name: X\ntargets:\n  Kit:\n    type: framework\n    platform: iOS\n";
    assert!(matches!(plan(&files(&[("project.yml", none)]), &Options::default()), Answer::Manual(m) if m.steps.len() == 2));
}

#[test]
fn an_xcodeproj_only_prints_the_manual_instructions() {
    let f = files(&[("Shop.xcodeproj/project.pbxproj", "// !$*UTF8*$!\n"), ("Shop/ShopApp.swift", SWIFTUI_APP)]);
    match plan(&f, &Options::default()) {
        Answer::Manual(m) => {
            assert!(m.reason.contains("project.pbxproj"));
            assert!(m.steps[0].lines.iter().any(|l| l.contains("https://github.com/auto-mobile-oss/simee-sdk-ios")));
            assert!(m.steps[1].lines.contains(&"Simee.initialize()".to_string()));
        }
        other => panic!("{other:?}"),
    }
    // XcodeGen's spec wins over the project it generates.
    let mut g = xcodegen_project();
    g.insert("Shop.xcodeproj/project.pbxproj".into(), String::new());
    assert!(matches!(plan(&g, &Options::default()), Answer::Plan(_)));
}

#[test]
fn platform_detection() {
    assert!(matches!(plan(&Files::new(), &Options::default()), Answer::NoProject(_)));
    let mut both = kts_project();
    both.extend(xcodegen_project());
    assert!(matches!(plan(&both, &Options::default()), Answer::Choose { options, .. } if options == ["android", "ios"]));
    let ios = Options { platform: Some(Platform::Ios), ..Options::default() };
    assert_eq!(plan_of(&both, &ios).platform, Platform::Ios);
    assert!(matches!(plan(&kts_project(), &ios), Answer::NoProject(_)));
}

#[test]
fn the_coordinates_live_in_one_place() {
    // Every planned line comes from `coords`; this fails if one is spelled out elsewhere.
    for (path, text) in
        [("android.rs", include_str!("android.rs")), ("ios.rs", include_str!("ios.rs")), ("swift.rs", include_str!("swift.rs"))]
    {
        for literal in [coords::IOS_PACKAGE_URL, coords::ANDROID_INIT_IMPORT, "simee-sdk-ios\"", "dev.simee:"] {
            assert!(!text.contains(literal), "{path} spells out {literal}");
        }
    }
}

#[test]
fn unified_diff_edge_cases() {
    assert_eq!(diff::unified("a", Some("x\ny\n"), "x\ny\n"), "");
    let d = diff::unified("a", Some("1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n"), "1\n2\n3\nX\n5\n6\n7\n8\n9\n10\n11\n12\nY\n");
    assert_eq!(d.matches("@@").count(), 4, "two hunks: {d}");
    assert!(d.contains("-4\n+X\n") && d.contains("+Y\n"));
}

#[test]
fn edits_at_one_offset_keep_their_order_and_clamp() {
    let e = |at, t: &str| TextEdit { at, text: t.into() };
    assert_eq!(scan::apply_edits("abc", &[e(1, "X"), e(1, "Y"), e(99, "Z"), e(0, "S")]), "SaXYbcZ");
}

// --- review fixes ---

fn kotlin_app(extra_before: &str) -> String {
    format!(
        "plugins {{\n    id(\"com.android.application\")\n    id(\"org.jetbrains.kotlin.android\")\n}}\n{extra_before}android {{\n    namespace = \"a.b\"\n    defaultConfig {{ minSdk = 26 }}\n}}\n\ndependencies {{\n    implementation(\"x:y:1\")\n}}\n"
    )
}

#[test]
fn a_libraries_header_with_a_comment_is_the_same_table() {
    let cat = CATALOG_TOML.replace("[libraries]", "[libraries] # the libs");
    let f = files(&[("settings.gradle.kts", SETTINGS_KTS), ("gradle/libs.versions.toml", &cat), ("app/build.gradle.kts", APP_CATALOG_KTS)]);
    let after = change(&plan_of(&f, &Options::default()), "gradle/libs.versions.toml").after();
    assert_eq!(after.matches("[libraries]").count(), 1, "{after}");
    after.parse::<toml_edit::DocumentMut>().expect("still valid TOML");
    assert!(after.contains("simee-sdk = {"));
}

#[test]
fn a_taken_accessor_with_other_coordinates_is_never_duplicated() {
    for key in ["simee-sdk", "simee_sdk", "simee.sdk"] {
        let cat = CATALOG_TOML.replace("[plugins]", &format!("{key} = {{ module = \"other:lib\", version = \"1\" }}\n\n[plugins]"));
        let f =
            files(&[("settings.gradle.kts", SETTINGS_KTS), ("gradle/libs.versions.toml", &cat), ("app/build.gradle.kts", APP_CATALOG_KTS)]);
        match plan(&f, &Options::default()) {
            Answer::Manual(m) => {
                assert!(m.reason.contains("other coordinates"), "{key}");
                // Nothing refers to the other library's accessor or adds a second entry.
                assert!(m.steps.iter().all(|s| s.file != "gradle/libs.versions.toml"));
                assert_eq!(m.steps[0].lines, vec!["debugImplementation(\"dev.simee:simee-sdk:0.1.0\")".to_string()]);
            }
            other => panic!("{key}: {other:?}"),
        }
    }
}

#[test]
fn a_java_only_module_is_manual() {
    let app = APP_KTS.replace("    id(\"org.jetbrains.kotlin.android\")\n", "");
    let f = files(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", &app)]);
    assert!(matches!(plan(&f, &Options::default()), Answer::Manual(m) if m.reason.contains("Kotlin")));
    // `kotlin("android")`, `apply plugin:` and an alias all count.
    for plugins in ["kotlin(\"android\")", "id(\"kotlin-android\")"] {
        let app = APP_KTS.replace("id(\"org.jetbrains.kotlin.android\")", plugins);
        let f = files(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", &app)]);
        assert!(matches!(plan(&f, &Options::default()), Answer::Plan(_)), "{plugins}");
    }
}

#[test]
fn quotes_inside_a_string_template_dont_break_the_block_search() {
    let app = kotlin_app("val tag = \"${\"}\"}\"\n");
    let f = files(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", &app)]);
    let after = change(&plan_of(&f, &Options::default()), "app/build.gradle.kts").after();
    assert_eq!(after.matches("dependencies {").count(), 1, "{after}");
    assert!(after.ends_with("    debugImplementation(\"dev.simee:simee-sdk:0.1.0\")\n}\n"));
}

#[test]
fn a_release_dependency_on_the_sdk_warns() {
    let app = APP_KTS.replace("    testImplementation", "    implementation(\"dev.simee:simee-sdk:0.1.0\")\n    testImplementation");
    let f = files(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", &app)]);
    let p = plan_of(&f, &Options::default());
    assert!(p.warnings.iter().any(|w| w.contains("outside debugImplementation")), "{:?}", p.warnings);
    assert!(p.changes.iter().all(|c| c.path != "app/build.gradle.kts"));
}

#[test]
fn a_comment_naming_the_initializer_is_not_the_initializer() {
    let mut f = kts_project();
    f.insert(
        "app/src/debug/AndroidManifest.xml".into(),
        "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\">\n    <!-- SimeeSdkInit goes here -->\n    <application>\n    </application>\n</manifest>\n".into(),
    );
    f.insert("app/src/debug/kotlin/com/example/shop/SimeeSdkInit.kt".into(), "// class SimeeSdkInit\n".into());
    // The manifest still gets its provider; the commented file is not the initializer.
    match plan(&f, &Options::default()) {
        Answer::Manual(m) => assert!(m.reason.contains("isn't the SDK initializer")),
        other => panic!("{other:?}"),
    }
    f.remove("app/src/debug/kotlin/com/example/shop/SimeeSdkInit.kt");
    let p = plan_of(&f, &Options::default());
    assert!(change(&p, "app/src/debug/AndroidManifest.xml").after().contains("<provider"));
}

#[test]
fn a_self_closing_application_in_the_debug_manifest_is_manual() {
    let mut f = kts_project();
    f.insert(
        "app/src/debug/AndroidManifest.xml".into(),
        "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\">\n    <application android:label=\"d\" />\n</manifest>\n"
            .into(),
    );
    assert!(matches!(plan(&f, &Options::default()), Answer::Manual(m) if m.reason.contains("<application>")));
}

#[test]
fn a_package_url_or_import_in_a_comment_is_not_already_added() {
    let pkg = PACKAGE_SWIFT_SRC.replace("    targets: [", "    // https://github.com/auto-mobile-oss/simee-sdk-ios\n    targets: [");
    let app = SWIFTUI_APP.replace("import SwiftUI", "import SwiftUI\n// import SimeeSDK");
    let f = files(&[("Package.swift", &pkg), ("Sources/Shop/ShopApp.swift", &app)]);
    let p = plan_of(&f, &Options::default());
    let after = change(&p, "Package.swift").after();
    assert!(after.contains(".package(url: \"https://github.com/auto-mobile-oss/simee-sdk-ios\", from: \"0.1.0\")"), "{after}");
    assert!(change(&p, "Sources/Shop/ShopApp.swift").after().contains("Simee.initialize()"));
    // Same for XcodeGen.
    let yml = format!("# {}\n{PROJECT_YML_SRC}", coords::IOS_PACKAGE_URL);
    let f = files(&[("project.yml", &yml), ("Shop/ShopApp.swift", SWIFTUI_APP)]);
    assert!(change(&plan_of(&f, &Options::default()), "project.yml").after().contains("  simee-sdk-ios:\n"));
    // A longer module name is not the import.
    let app = SWIFTUI_APP.replace("import SwiftUI", "import SwiftUI\nimport SimeeSDKExtras");
    let f = files(&[("Package.swift", PACKAGE_SWIFT_SRC), ("Sources/Shop/ShopApp.swift", &app)]);
    assert!(plan_of(&f, &Options::default()).changes.iter().any(|c| c.path == "Sources/Shop/ShopApp.swift"));
}

#[test]
fn an_app_with_only_a_parameterized_init_is_manual_for_the_call() {
    let app = SWIFTUI_APP.replace("    var body", "    init(store: Int = 1) {}\n    var body");
    let f = files(&[("Package.swift", PACKAGE_SWIFT_SRC), ("Sources/Shop/ShopApp.swift", &app)]);
    let p = plan_of(&f, &Options::default());
    assert!(p.changes.iter().all(|c| c.path != "Sources/Shop/ShopApp.swift"));
    assert_eq!(p.manual.len(), 1);
}

#[test]
fn one_line_bodies_are_manual_for_the_call() {
    let app = "import SwiftUI\n\n@main\nstruct ShopApp: App {\n    init() { setup() }\n    var body: some Scene { WindowGroup { Text(\"x\") } }\n}\n";
    let f = files(&[("Package.swift", PACKAGE_SWIFT_SRC), ("Sources/Shop/ShopApp.swift", app)]);
    assert_eq!(plan_of(&f, &Options::default()).manual.len(), 1);
    let ui = "import UIKit\n\n@main\nclass AppDelegate: UIResponder, UIApplicationDelegate {\n    func application(_ a: UIApplication, didFinishLaunchingWithOptions o: [UIApplication.LaunchOptionsKey: Any]?) -> Bool { true }\n}\n";
    let f = files(&[("Package.swift", PACKAGE_SWIFT_SRC), ("Sources/Shop/AppDelegate.swift", ui)]);
    assert_eq!(plan_of(&f, &Options::default()).manual.len(), 1);
}

#[test]
fn the_diff_keeps_crlf_and_marks_a_missing_final_newline() {
    let d = diff::unified("a", Some("x\r\ny\r\n"), "x\r\ny\r\nz\r\n");
    assert_eq!(d, "--- a/a\n+++ b/a\n@@ -1,2 +1,3 @@\n x\r\n y\r\n+z\r\n");
    let d = diff::unified("a", Some("x\ny"), "x\ny\nz\n");
    assert!(d.contains("-y\n\\ No newline at end of file\n+y\n+z\n"), "{d}");
    // Inserted lines follow the file's line ending.
    let f = files(&[("Package.swift", &PACKAGE_SWIFT_SRC.replace('\n', "\r\n")), ("Sources/Shop/ShopApp.swift", SWIFTUI_APP)]);
    let after = change(&plan_of(&f, &Options::default()), "Package.swift").after();
    assert!(!after.replace("\r\n", "").contains('\n'), "mixed endings");
}

#[test]
fn kotlin_sources_count_as_kotlin_without_a_plugin() {
    // AGP 9's built-in Kotlin: no plugin line, but the module has .kt files.
    let app = APP_KTS.replace("    id(\"org.jetbrains.kotlin.android\")\n", "");
    let mut f = files(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", &app)]);
    f.insert("app/src/main/kotlin/com/example/shop/Main.kt".into(), "class Main\n".into());
    assert!(matches!(plan(&f, &Options::default()), Answer::Plan(_)));
    // A .kt file in another module doesn't count.
    let mut g = files(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", &app)]);
    g.insert("lib/src/main/kotlin/Lib.kt".into(), "class Lib\n".into());
    assert!(matches!(plan(&g, &Options::default()), Answer::Manual(_)));
}

#[test]
fn a_crlf_catalog_gets_crlf_entries_and_a_char_literal_brace_stays_in_its_template() {
    let cat = CATALOG_TOML.replace('\n', "\r\n");
    let f = files(&[("settings.gradle.kts", SETTINGS_KTS), ("gradle/libs.versions.toml", &cat), ("app/build.gradle.kts", APP_CATALOG_KTS)]);
    let after = change(&plan_of(&f, &Options::default()), "gradle/libs.versions.toml").after();
    assert!(!after.replace("\r\n", "").contains('\n'), "mixed endings: {after:?}");
    let app = kotlin_app("val c = \"${'}'}\"\n");
    let f = files(&[("settings.gradle.kts", SETTINGS_KTS), ("app/build.gradle.kts", &app)]);
    let after = change(&plan_of(&f, &Options::default()), "app/build.gradle.kts").after();
    assert_eq!(after.matches("dependencies {").count(), 1, "{after}");
}
