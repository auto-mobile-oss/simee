use serde_json::json;

use super::*;

fn dir(tag: &str) -> sim_core::scratch::Scratch {
    sim_core::scratch::Scratch::new(&format!("simee-build-app-{tag}"))
}

/// This host, with its locks in the test's directory, so that they go with it (#5664).
fn host(d: &Path) -> Host {
    Host { locks: Some(d.join("locks")), ..Host::default() }
}

fn executable(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    sim_core::script::write_script(path, body);
}

#[test]
fn a_gradle_project_answers_its_variants_apk_and_a_failure_its_errors() {
    let d = dir("gradle");
    executable(
        &d.join("gradlew"),
        "echo \"$@\" >> calls\nif [ -f broken ]; then\n  echo '> Task :app:compileDebugKotlin FAILED'\n  echo 'e: file:///p/Main.kt:3:9 Unresolved reference: nope' >&2\n  exit 1\nfi\n\
         mkdir -p app/build/outputs/apk/debug app/build/outputs/apk/androidTest/debug\ntouch app/build/outputs/apk/debug/app-debug.apk app/build/outputs/apk/androidTest/debug/t.apk\n",
    );
    let v = run_with(&host(&d), &json!({"project": d.join("")})).expect("builds");
    let apk = d.join("app/build/outputs/apk/debug/app-debug.apk");
    assert_eq!((v["status"].as_str(), v["built"].as_bool(), v["tool"].as_str()), (Some("built"), Some(true), Some("gradle")), "{v}");
    assert_eq!(
        (v["artifact"].as_str(), v["artifacts"].as_array().map(Vec::len), v["target_os"].as_str()),
        (apk.to_str(), Some(1), Some("android")),
        "{v}"
    );
    assert_eq!(std::fs::read_to_string(d.join("calls")).expect("calls"), ":app:assembleDebug --console=plain\n");

    std::fs::write(d.join("broken"), "").expect("file");
    let v = run_with(&host(&d), &json!({"project": d.join("")})).expect("a failed build answers");
    assert_eq!((v["status"].as_str(), v["built"].as_bool(), v["exit_code"].as_i64()), (Some("failed"), Some(false), Some(1)), "{v}");
    assert_eq!(v["errors"], json!(["e: file:///p/Main.kt:3:9 Unresolved reference: nope"]), "an old APK isn't answered: {v}");
    assert!(v.get("artifact").is_none(), "{v}");
}

#[test]
fn a_gradle_build_with_no_jdk_says_what_to_install_first() {
    let d = dir("nojdk");
    executable(&d.join("gradlew"), "echo \"ERROR: JAVA_HOME is not set and no 'java' command could be found in your PATH.\" >&2\nexit 1\n");
    let v = run_with(&host(&d), &json!({"project": d.join("")})).expect("a failed build answers");
    assert_eq!(v["status"], "failed", "{v}");
    assert!(v["errors"][0].as_str().is_some_and(|e| e.starts_with("Gradle found no JDK: install JDK 17")), "{v}");
    assert!(v["errors"][1].as_str().is_some_and(|e| e.contains("JAVA_HOME is not set")), "Gradle's own line stays: {v}");
}

#[test]
fn a_module_built_elsewhere_is_found_by_asking_gradle() {
    let d = dir("moved");
    let out = d.join("out");
    executable(
        &d.join("gradlew"),
        &format!(
            "case \"$1\" in *:properties) echo 'buildDir: {0}';; *) mkdir -p {0}/outputs/apk/free/release; touch {0}/outputs/apk/free/release/a.apk;; esac\n",
            out.display()
        ),
    );
    let ask = |variant: &str| run_with(&host(&d), &json!({"project": d.join(""), "module": ":mobile", "variant": variant})).expect("runs");
    assert_eq!(ask("freeRelease")["artifact"], json!(out.join("outputs/apk/free/release/a.apk")));
    let none = ask("paidRelease");
    assert_eq!((none["status"].as_str(), none["built"].as_bool()), (Some("no_artifact"), Some(false)), "{none}");
    assert!(none["errors"][0].as_str().is_some_and(|e| e.contains("paidRelease")), "{none}");
}

#[test]
fn an_xcode_scheme_answers_the_app_its_settings_name() {
    let d = dir("xcode");
    std::fs::create_dir_all(d.join("App.xcodeproj")).expect("dir");
    let xcrun = d.join("xcrun");
    // Settings go to stdout with a warning on stderr, as xcodebuild prints them.
    executable(
        &xcrun,
        "case \"$*\" in\n*-showBuildSettings*) echo 'WARNING: Using the first of multiple destinations' >&2\n\
         echo \"[{\\\"buildSettings\\\":{\\\"TARGET_BUILD_DIR\\\":\\\"$PWD/out\\\",\\\"FULL_PRODUCT_NAME\\\":\\\"App.app\\\"}}]\";;\n\
         *'-scheme Bad'*) echo 'xcodebuild: error: The project does not contain a scheme named \"Bad\".' >&2; exit 65;;\n\
         *) echo \"$@\" > calls; mkdir -p out/App.app;; esac\n",
    );
    let faked = Host { xcrun: Some(xcrun), macos: Some(true), ..host(&d) };
    let v = run_with(&faked, &json!({"project": d.join(""), "scheme": "App", "simulator": "U-1"})).expect("builds");
    let app = v["artifact"].as_str().expect("an app");
    assert!(app.ends_with("out/App.app") && v["target_os"] == "ios" && v["built"] == true, "{v}");
    let calls = std::fs::read_to_string(d.join("calls")).expect("calls");
    assert!(calls.starts_with("xcodebuild -project") && calls.contains("platform=iOS Simulator,id=U-1"), "{calls}");
    let v = run_with(&faked, &json!({"project": d.join("App.xcodeproj"), "scheme": "Bad"})).expect("answers");
    assert_eq!((v["exit_code"].as_i64(), v["errors"].as_array().map(Vec::len)), (Some(65), Some(1)), "{v}");

    let e = run_with(&faked, &json!({"project": d.join("")})).expect_err("no scheme");
    assert!(e.contains("missing `scheme`"), "{e}");
    let linux = Host { macos: Some(false), ..host(&d) };
    let e = run_with(&linux, &json!({"project": d.join(""), "scheme": "App"})).expect_err("no Xcode");
    assert!(e.starts_with("unsupported"), "{e}");
}

#[test]
fn a_bazel_target_answers_the_app_its_events_name() {
    let d = dir("bazel");
    std::fs::write(d.join("MODULE.bazel"), "").expect("file");
    std::fs::write(d.join(".bazelrc"), "build:android --x\n").expect("file");
    let bazel = d.join("fake-bazel");
    executable(
        &bazel,
        "echo \"$@\" > calls\nfor a in \"$@\"; do case $a in --build_event_json_file=*) E=${a#*=};; esac; done\n\
         mkdir -p out/App.app; touch out/App.app/Info.plist out/app.apk\n\
         case \"$*\" in *//ios*) N=App.app/Info.plist;; *//pack*) N=App.ipa;; *) N=app.apk;; esac\n\
         echo \"{\\\"namedSetOfFiles\\\":{\\\"files\\\":[{\\\"uri\\\":\\\"file://$PWD/out/$N\\\"}]}}\" > $E\n",
    );
    let faked = Host { bazel: Some(bazel), macos: Some(true), ..host(&d) };
    let ask = |extra: Value| {
        let mut p = json!({"project": d.join("")});
        p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
        run_with(&faked, &p)
    };
    let v = ask(json!({"target": "//app:app"})).expect("builds");
    assert!(v["artifact"].as_str().is_some_and(|a| a.ends_with("out/app.apk")) && v["target_os"] == "android", "{v}");
    assert!(std::fs::read_to_string(d.join("calls")).expect("calls").starts_with("build --config=android "));
    let v = ask(json!({"target": "//ios:App", "target_os": "ios"})).expect("builds");
    assert!(v["artifact"].as_str().is_some_and(|a| a.ends_with("out/App.app")), "{v}");
    let calls = std::fs::read_to_string(d.join("calls")).expect("calls");
    assert!(calls.contains("tree_artifact_outputs=1") && !calls.contains("--config"), "{calls}");
    let v = ask(json!({"target": "//pack:App"})).expect("builds");
    assert!(v["status"] == "no_artifact" && v["errors"][0].as_str().is_some_and(|e| e.contains("target_os")), "{v}");
    assert!(ask(json!({})).expect_err("no target").contains("missing `target`"));
}

#[test]
fn a_build_past_its_deadline_is_ended_and_says_so() {
    let d = dir("slow");
    executable(&d.join("gradlew"), "echo 'error: still going'\nsleep 60\n");
    let v = run_with(&host(&d), &json!({"project": d.join(""), "timeout_s": 1})).expect("answers");
    assert_eq!((v["status"].as_str(), v["built"].as_bool()), (Some("timeout"), Some(false)), "{v}");
}

#[test]
fn a_call_that_names_no_one_build_is_refused() {
    let d = dir("refused");
    for f in ["gradlew", "MODULE.bazel"] {
        std::fs::write(d.join(f), "").expect("file");
    }
    let project = d.join("");
    for (extra, says) in [
        (json!({}), "say which with `tool`"),
        (json!({"scheme": "A", "module": "app"}), "`module` is an option of gradle"),
        (json!({"tool": "xcode", "variant": "debug"}), "`variant` is an option of gradle"),
        (json!({"tool": "make"}), "xcode, gradle or bazel"),
        (json!({"target_os": "windows"}), "`target_os` is"),
        (json!({"module": "app", "target_os": "ios"}), "Gradle builds Android"),
        (json!({"module": "app", "configuration": "Debug"}), "`variant`"),
        (json!({"variant": "a b"}), "`variant`"),
        (json!({"target": "//..."}), "one Bazel label"),
        (json!({"scheme": "-x"}), "`scheme`"),
        (json!({"simulator": "a,b"}), "UDID"),
        (json!({"timeout_s": 0}), "`timeout_s`"),
        (json!({"project": d.join("none")}), "doesn't exist"),
    ] {
        let mut p = json!({"project": project});
        p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
        let e = run_with(&Host { macos: Some(true), ..host(&d) }, &p).expect_err(says);
        assert!(e.contains(says), "{p}: {e}");
    }
    assert!(run_with(&host(&d), &json!({})).expect_err("no project").contains("missing `project`"));
}
