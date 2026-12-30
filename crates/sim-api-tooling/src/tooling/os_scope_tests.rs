//! `os` and `SIMEE_APPLE_OSES` over #6185's host: four Xcodes, four iOS runtimes and nothing for
//! tvOS, watchOS and visionOS, whose unscoped stage plans ten downloads. No Xcode, no download.

use std::cell::RefCell;
use std::path::Path;
use std::time::Duration;

use sim_apple_tooling::apple_setup::{Probe, XcodeState};
use sim_apple_tooling::apple_tooling::{self as at, Available, Inventory, Known, Xcode};
use sim_apple_tooling::runtime_fetch::Curl;
use sim_core::apple_runtime::{Runtime, parse_runtimes};

use super::super::apple_native::Native;
use super::super::setup::{self, Exec};
use super::*;

/// The builds of each Xcode's SDKs: iOS, tvOS, visionOS, watchOS.
const XCODES: [(&str, &str, [&str; 4]); 4] = [
    ("Xcode-26.6", "26.6", ["23L471", "23L470", "23O469", "23T570"]),
    ("Xcode-27.0", "27.0", ["24A360", "24J360", "24M361", "24R360"]),
    ("Xcode-27.1-RC", "27.1", ["24A94232", "24J360", "24M361", "24R360"]),
    ("Xcode-27.2-beta", "27.2", ["24B5088", "24K5088l", "24N5088l", "24S5086l"]),
];
/// The installed iOS runtimes: 27.1's isn't one of them.
const IOS: [(&str, &str); 4] = [("18.6", "22G86"), ("26.6", "23L471"), ("27.0", "24A360"), ("27.2", "24B5088")];
/// What the default stage planned there.
const TEN: [&str; 10] = [
    "ios:24A94232",
    "tvos:23L470",
    "tvos:24J360",
    "tvos:24K5088l",
    "visionos:23O469",
    "visionos:24M361",
    "visionos:24N5088l",
    "watchos:23T570",
    "watchos:24R360",
    "watchos:24S5086l",
];

fn xcodes() -> Vec<Xcode> {
    let platforms = ["iphoneos", "appletvos", "xros", "watchos"];
    XCODES
        .iter()
        .map(|(app, version, builds)| {
            let matches: serde_json::Map<String, Value> = platforms
                .iter()
                .zip(builds)
                .map(|(name, build)| {
                    let row = json!({"platform": format!("com.apple.platform.{name}"), "sdkVersion": version, "sdkBuild": build,
                                     "defaultBuild": build, "chosenRuntimeBuild": build});
                    (format!("{name}{version}"), row)
                })
                .collect();
            Xcode {
                app: format!("/Applications/{app}.app"),
                version: sim_core::support::Version::parse(version),
                build: None,
                bytes: None,
                selected: false,
                simee: false,
                matches: at::parse_matches(&Value::Object(matches).to_string()),
            }
        })
        .collect()
}

fn runtimes() -> Vec<Runtime> {
    let rows: serde_json::Map<String, Value> = IOS
        .iter()
        .map(|(version, build)| {
            let id = format!("com.apple.CoreSimulator.SimRuntime.iOS-{}", version.replace('.', "-"));
            let row = json!({"identifier": build, "runtimeIdentifier": id, "platformIdentifier": "com.apple.platform.iphonesimulator",
                             "version": version, "build": build, "state": "Ready"});
            ((*build).to_owned(), row)
        })
        .collect();
    parse_runtimes(&Value::Object(rows).to_string()).expect("runtimes")
}

fn inventory(kind: Option<&str>) -> Value {
    let runtimes = Ok(runtimes());
    let device_types = Ok(Default::default());
    at::inventory(
        &Inventory { xcodes: xcodes(), runtimes, device_types, sets: vec![], sizes: false, goldens: vec![], goldens_error: None },
        kind,
    )
}

fn whole_check() -> Value {
    at::check(&xcodes(), &runtimes(), &Available::Unavailable("offline".into()), &Known::default())
}

fn only(oses: &[&str]) -> Scope {
    scope(&json!({"os": oses}), None).expect("scope").expect("one")
}

/// A host whose inventory is `inv`, which can fetch nothing.
fn view<'a>(state: &'a Path, curl: &'a Curl, inv: Value, run: &'a dyn Fn(&str, &[String]) -> Exec) -> AppleChangeView<'a> {
    AppleChangeView {
        state,
        inventory: Box::new(move |_| Ok(inv.clone())),
        run,
        free: &|_| None,
        store: Path::new("/store"),
        minute: None,
        poll: Duration::from_millis(1),
        arm64: true,
        native: Native {
            fetch: curl,
            catalog_url: String::new(),
            cache_default: None,
            var: &|_| None,
            arch: sim_apple_tooling::runtime_catalog::Arch::Arm64,
        },
    }
}

/// `tooling_stage {platform: ios}` with `extra` and the host setting `env`, and what it ran.
fn staged(name: &str, extra: Value, env: Option<&str>) -> (Result<Value, String>, Vec<Vec<String>>) {
    let state = sim_core::scratch::Scratch::new(&format!("simee-os-scope-{name}"));
    let mut p = extra;
    p["platform"] = json!("ios");
    let ran = RefCell::new(Vec::new());
    let run = |_: &str, argv: &[String]| {
        ran.borrow_mut().push(argv.to_vec());
        Exec::Failed { status: "exit status: 1".into(), tail: "a fake".into() }
    };
    let curl = Curl::default();
    let view = view(&state, &curl, inventory(Some("sim_runtime")), &run);
    let out = apple_change::stage_options(&p).and_then(|o| stage(view, &o, scope(&p, env)?.as_ref()));
    (out, ran.into_inner())
}

fn ids(out: &Value) -> Vec<&str> {
    out["results"].as_array().expect("results").iter().map(|r| r["id"].as_str().expect("id")).collect()
}

/// The `platform` of each row, once each.
fn platforms(rows: &Value) -> Vec<&str> {
    let mut out: Vec<&str> = rows.as_array().expect("rows").iter().filter_map(|m| m["platform"].as_str()).collect();
    out.sort_unstable();
    out.dedup();
    out
}

#[test]
fn a_stage_plans_only_the_oses_it_was_given() {
    let (all, _) = staged("all", json!({}), None);
    assert_eq!(ids(all.as_ref().expect("stage")), TEN);

    let (ios, ran) = staged("ios", json!({"os": ["ios"]}), None);
    let ios = ios.expect("stage");
    assert_eq!(ids(&ios), ["ios:24A94232"]);
    assert_eq!((&ios["scoped_to"], &ios["scoped_by"]), (&json!(["ios"]), &json!("os")));
    assert_eq!((ios["needs_confirmation"].clone(), ran.len()), (json!(true), 0), "a plan runs nothing");

    let (two, _) = staged("two", json!({"os": ["watchos", "ios", "ios"]}), None);
    let two = two.expect("stage");
    assert_eq!(ids(&two), ["ios:24A94232", "watchos:23T570", "watchos:24R360", "watchos:24S5086l"]);
    assert_eq!(two["scoped_to"], json!(["ios", "watchos"]));
}

#[test]
fn without_an_os_every_answer_is_byte_for_byte_what_it_was() {
    let (scoped, _) = staged("same", json!({}), None);
    let (empty, _) = staged("same", json!({"os": null}), Some(" "));
    let state = sim_core::scratch::Scratch::new("simee-os-scope-same");
    let curl = Curl::default();
    let view = view(&state, &curl, inventory(Some("sim_runtime")), &|_, _| panic!("a plan runs nothing"));
    let plain = apple_change::stage(&view, &apple_change::stage_options(&json!({"platform": "ios"})).expect("options")).expect("stage");
    // The scratch folders' names differ from run to run, and are in the commands.
    let text = |v: &Value| {
        let mut v = v.clone();
        for r in v["results"].as_array_mut().into_iter().flatten() {
            for key in ["command", "would"] {
                r[key] = json!(r[key].as_str().map(|s| s.split(['/', '\\']).next().unwrap_or_default().to_owned()));
            }
        }
        v.to_string()
    };
    assert_eq!(text(&scoped.expect("stage")), text(&plain));
    assert_eq!(text(&empty.expect("stage")), text(&plain));
    assert!(plain.get("scoped_to").is_none());

    for (whole, how) in [(inventory(None), Scope::inventory as fn(&Scope, &mut Value)), (whole_check(), Scope::check)] {
        let mut out = whole.clone();
        narrow(&mut out, half(&json!({}), Some("ios"), true, None).expect("no scope"), how);
        assert_eq!(out.to_string(), whole.to_string());
    }
}

#[test]
fn an_inventory_lists_only_the_scopes_pairings_and_everything_installed() {
    let whole = inventory(None);
    assert_eq!(platforms(&whole["mismatches"]), ["ios", "tvos", "visionos", "watchos"]);
    let mut out = whole.clone();
    only(&["ios"]).inventory(&mut out);
    assert_eq!(platforms(&out["mismatches"]), ["ios"]);
    assert_eq!(out["mismatches"].as_array().map(Vec::len), Some(1), "{}", out["mismatches"]);
    assert_eq!((&out["scoped_to"], &out["scoped_by"]), (&json!(["ios"]), &json!("os")));
    let sdks: Vec<&Value> = out["items"].as_array().expect("items").iter().filter(|i| i["kind"] == "xcode").map(|x| &x["sdks"]).collect();
    assert_eq!(sdks.len(), 4);
    assert!(
        sdks.iter().all(|s| s.as_array().is_some_and(|s| s.len() == 1 && s[0]["sdk"].as_str().is_some_and(|n| n.starts_with("iphoneos"))))
    );

    // Another scope hides no runtime on disk.
    let mut tv = whole.clone();
    only(&["tvos"]).inventory(&mut tv);
    assert_eq!(platforms(&tv["mismatches"]), ["tvos"]);
    assert_eq!((&tv["totals"], tv["items"].as_array().map(Vec::len)), (&whole["totals"], whole["items"].as_array().map(Vec::len)));
}

#[test]
fn a_pairing_whose_os_isnt_known_stays() {
    let mut out = json!({"platform": "ios", "mismatches": [{"platform": null, "sdk": "newos1.0"}, {"platform": "tvos"}],
                         "items": [{"kind": "xcode", "sdks": [{"sdk": "newos1.0"}, {"sdk": "xros27.2"}]}]});
    only(&["ios"]).inventory(&mut out);
    assert_eq!(out["mismatches"], json!([{"platform": null, "sdk": "newos1.0"}]));
    assert_eq!(out["items"][0]["sdks"], json!([{"sdk": "newos1.0"}]));
}

#[test]
fn a_check_counts_only_the_scopes_pairings_and_updates() {
    let mut out = whole_check();
    assert_eq!(platforms(&out["matches"]), ["ios", "tvos", "visionos", "watchos"]);
    // Every Xcode's three other SDKs, and 27.1's iOS one.
    assert_eq!(out["mismatches"], 13);
    let runtimes = out["items"].as_array_mut().expect("items");
    runtimes.push(json!({"kind": "sim_runtime", "id": "tvOS", "platform": "tvos", "status": "update"}));
    out["matches"].as_array_mut().expect("matches").push(json!({"xcode": "xcode 9", "status": "unknown", "reason": "no answer"}));
    out["updates"] = json!(1);
    only(&["ios"]).check(&mut out);
    assert_eq!((&out["mismatches"], &out["updates"]), (&json!(1), &json!(0)));
    assert_eq!(platforms(&out["matches"]), ["ios"]);
    assert_eq!(out["matches"].as_array().map(Vec::len), Some(5), "four iOS pairings, and the Xcode that didn't answer");
    assert_eq!(out["items"].as_array().expect("items").iter().filter(|i| i["kind"] == "xcode").count(), 4, "the Xcodes stay");
}

#[test]
fn an_item_outside_the_os_is_refused_naming_both() {
    let (r, ran) =
        staged("outside", json!({"os": ["ios"], "items": ["ios:24A94232", "tvos:24J360", "watchos:26.6"], "confirm": true}), None);
    let e = r.expect_err("refused");
    assert!(e.contains("tvos:24J360") && e.contains("watchos:26.6") && e.contains("`os` (ios)"), "{e}");
    assert!(!e.contains("24A94232") && ran.is_empty(), "{e}");
    // The host's setting refuses too, and says a call can choose otherwise.
    let (r, _) = staged("outside-host", json!({"items": ["tvos:24J360"]}), Some("ios"));
    let e = r.expect_err("refused");
    assert!(e.contains("tvos:24J360") && e.contains("`SIMEE_APPLE_OSES` (ios)") && e.contains("a call's `os` wins"), "{e}");
    let (r, _) = staged("inside", json!({"items": ["tvos:24J360"], "os": ["tvos"]}), Some("ios"));
    assert_eq!(ids(&r.expect("the call wins")), ["tvos:24J360"]);
}

#[test]
fn the_hosts_setting_limits_a_call_and_the_calls_os_wins() {
    let (host, _) = staged("host", json!({}), Some("ios"));
    let host = host.expect("stage");
    assert_eq!(ids(&host), ["ios:24A94232"]);
    assert_eq!((&host["scoped_to"], &host["scoped_by"]), (&json!(["ios"]), &json!(ENV)));
    let (call, _) = staged("call", json!({"os": ["tvos"]}), Some("ios"));
    let call = call.expect("stage");
    assert_eq!(ids(&call), ["tvos:23L470", "tvos:24J360", "tvos:24K5088l"]);
    assert_eq!(call["scoped_by"], "os");
    // A list, in any case and spacing; a wrong one is said, naming the variable.
    let s = scope(&json!({}), Some("tvOS, iOS,")).expect("list").expect("scope");
    assert_eq!((names(&s.oses), s.by), ("ios, tvos".to_owned(), ENV));
    let e = scope(&json!({}), Some("ios,ipados")).expect_err("wrong");
    assert!(e.contains("SIMEE_APPLE_OSES") && e.contains("ipados") && e.contains("visionos"), "{e}");
}

#[test]
fn a_scope_with_nothing_missing_says_what_it_left_out() {
    // An inventory whose only missing pairing is out of scope.
    let scratch = sim_core::scratch::Scratch::new("simee-os-scope-nothing-left");
    let curl = Curl::default();
    let mut inv = inventory(Some("sim_runtime"));
    inv["mismatches"].as_array_mut().expect("rows").retain(|m| m["platform"] == "tvos");
    let view = view(&scratch, &curl, inv, &|_, _| panic!("nothing to run"));
    let o = apple_change::stage_options(&json!({"platform": "ios"})).expect("options");
    let out = stage(view, &o, Some(&only(&["ios"]))).expect("stage");
    assert!(ids(&out).is_empty());
    assert!(out["note_nothing"].as_str().is_some_and(|n| n.contains("no iOS SDK pairing") && n.contains("`os`")), "{out}");
}

#[test]
fn os_is_refused_where_there_is_no_apple_half() {
    let os = json!({"os": ["ios"]});
    for method in ["tooling_stage", "tooling_inventory", "tooling_check", "tooling_setup_plan", "tooling_setup"] {
        let e = refuse_on_android(method, &json!({"os": ["ios"], "platform": "android"})).expect_err(method);
        assert!(e.contains("platform: android"), "{method}: {e}");
        refuse_on_android(method, &json!({"platform": "android"})).expect(method);
        refuse_on_android(method, &json!({"os": ["ios"], "platform": "ios"})).expect(method);
    }
    assert!(refuse_on_android("tooling_stage", &os).expect_err("Android's by default").contains("add `platform: ios`"));
    refuse_on_android("tooling_check", &os).expect("both platforms");
    assert!(half(&os, None, false, None).expect_err("no Apple half").contains("platform: ios"));
    // The host's setting never stands in the way of an Android call.
    assert_eq!(half(&json!({}), Some("android"), false, Some("nonsense")), Ok(Ok(None)));
}

#[test]
fn a_list_that_isnt_one_is_refused() {
    for (os, why) in
        [(json!([]), "names no OS"), (json!("ios"), "is a list"), (json!([1]), "is a list"), (json!(["ipados"]), "not 'ipados'")]
    {
        let e = scope(&json!({"os": os}), Some("ios")).expect_err("refused");
        assert!(e.contains(why) && e.contains("ios, tvos, watchos, visionos"), "{e}");
    }
}

#[test]
fn a_call_for_both_platforms_scopes_apples_half_alone() {
    let both = || json!({"platform": "android", "items": [{"kind": "xcode"}], "mismatches": 7, "apple": inventory(None)});
    let mut out = both();
    narrow(&mut out, half(&json!({"os": ["ios"]}), None, true, None).expect("scope"), Scope::inventory);
    assert_eq!(platforms(&out["apple"]["mismatches"]), ["ios"]);
    assert!(out.get("scoped_to").is_none() && out["mismatches"] == 7, "Android's half is as it was");
    // A setting that can't be read spoils Apple's half only; asked for by name, or for iOS, it refuses.
    let mut out = both();
    narrow(&mut out, half(&json!({}), None, true, Some("nonsense")).expect("Android's half answers"), Scope::inventory);
    assert!(out["apple"]["error"].as_str().is_some_and(|e| e.contains(ENV)) && out["mismatches"] == 7, "{out}");
    half(&json!({}), Some("ios"), true, Some("nonsense")).expect_err("iOS only");
    half(&json!({"os": ["nonsense"]}), None, true, None).expect_err("the call's own");
    // An Apple half that failed, and an Android answer, stay as they are.
    for mut out in [json!({"platform": "android", "apple": {"error": "no simctl"}}), json!({"platform": "android"})] {
        let before = out.clone();
        narrow(&mut out, Ok(Some(only(&["ios"]))), Scope::inventory);
        assert_eq!(out, before);
    }
}

#[test]
fn a_setup_refuses_runtimes_outside_the_scope_and_lists_only_its_own() {
    let s = only(&["ios"]);
    s.allows_runtimes(&[AppleOs::Ios], false).expect("the default");
    let e = s.allows_runtimes(&[AppleOs::Ios, AppleOs::TvOs], true).expect_err("tvOS");
    assert!(e.contains("`runtimes` names tvOS") && e.contains("`os` (ios)"), "{e}");
    let e = only(&["tvos"]).allows_runtimes(&[AppleOs::Ios], false).expect_err("the default is iOS");
    assert!(e.contains("iOS when it isn't given") && e.contains("(tvos)"), "{e}");

    let xcode = XcodeState {
        app: "/Applications/Xcode-27.0.app".into(),
        version: None,
        build: None,
        license_accepted: Some(true),
        first_launch_done: Some(true),
        license_id: None,
        ready: Ok(vec![AppleOs::Ios, AppleOs::VisionOs]),
        simee: true,
        selected: false,
    };
    let mut out = json!({"platform": "ios", "detected": setup::detected(&Probe { installed: vec![xcode], ..Probe::default() })});
    s.setup(&mut out);
    assert_eq!(out["detected"]["xcodes"][0]["runtimes_ready"], json!(["iOS"]));
    assert_eq!(out["scoped_to"], json!(["ios"]));
    // A run's answer has no `detected`.
    let mut ran = json!({"executed": true});
    s.setup(&mut ran);
    assert_eq!(ran, json!({"executed": true, "scoped_to": ["ios"], "scoped_by": "os"}));
}

#[test]
fn a_check_asks_apples_catalog_only_for_a_pairing_the_scope_keeps() {
    // 27.1's iOS runtime is installed here, so only the other OSes want a download.
    let mut installed = runtimes();
    let mut added = installed[0].clone();
    (added.version, added.build) = ("27.1".into(), "24A94232".into());
    installed.push(added);
    let asked = std::cell::Cell::new(0);
    let catalog = || {
        asked.set(asked.get() + 1);
        Err("no network".to_owned())
    };
    let run = |s: Option<&Scope>| {
        super::check((&xcodes(), &installed), &Available::Unavailable("offline".into()), &Known::default(), s, &catalog)
    };
    let ios = run(Some(&only(&["ios"])));
    assert_eq!((asked.get(), ios.get("published_unknown"), &ios["mismatches"]), (0, None, &json!(0)));
    let tv = run(Some(&only(&["tvos"])));
    assert_eq!((asked.get(), &tv["mismatches"], &tv["scoped_to"]), (1, &json!(4), &json!(["tvos"])));
    assert!(tv["published_unknown"].as_str().is_some_and(|e| e.contains("no network")), "{tv}");
    assert!(run(None).get("scoped_to").is_none() && asked.get() == 2);

    // What the catalog says goes in, and the second verdict is scoped too.
    let read = || Ok(Catalog { assets: Vec::new(), refresh_secs: None });
    let tv =
        super::check((&xcodes(), &installed), &Available::Unavailable("offline".into()), &Known::default(), Some(&only(&["tvos"])), &read);
    assert_eq!(platforms(&tv["matches"]), ["tvos"]);
    assert!(tv["matches"].as_array().expect("rows").iter().all(|m| m["published"] == false), "{tv}");
}

#[test]
fn an_answer_without_pairings_gains_no_empty_ones() {
    let ffmpeg = json!({"platform": "ios", "items": [{"kind": "ffmpeg"}]});
    let mut out = ffmpeg.clone();
    only(&["ios"]).inventory(&mut out);
    assert_eq!(out, json!({"platform": "ios", "items": [{"kind": "ffmpeg"}], "scoped_to": ["ios"], "scoped_by": "os"}));
    let mut bare = json!({"items": [{"kind": "xcode"}], "detected": {"xcodes": [{"app": "a"}]}});
    let s = only(&["ios"]);
    s.inventory(&mut bare);
    s.setup(&mut bare);
    assert_eq!((&bare["items"], &bare["detected"]), (&json!([{"kind": "xcode"}]), &json!({"xcodes": [{"app": "a"}]})));
}

#[test]
fn a_command_names_the_os_the_hosts_setting_would_refuse() {
    assert!(!has_to_be_named(AppleOs::TvOs, None) && !has_to_be_named(AppleOs::Ios, Some("ios")));
    assert!(has_to_be_named(AppleOs::TvOs, Some("ios")) && has_to_be_named(AppleOs::Ios, Some("nonsense")));
    let host = scope(&json!({}), Some("ios")).expect("scope").expect("one");
    let e = host.allows_runtimes(&[AppleOs::TvOs], true).expect_err("tvOS");
    assert!(e.contains("`simee tooling setup --runtime tvOS --os tvos`"), "{e}");
    let e = host.allows_runtimes(&[AppleOs::Ios, AppleOs::VisionOs], true).expect_err("visionOS");
    assert!(e.contains("--runtime iOS --runtime visionOS --os ios,visionos`"), "{e}");
}
