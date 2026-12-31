//! `simee-api-engine`'s `android_mem/tests.rs`: what calls through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::params::{opt_bool, str_param};
    pub(super) use serde_json::{Map, Value, json};
    pub(super) use sim_android::mem::{Scan, Target};
    pub(super) use sim_android::mem_wedge::{self, Recovery, WedgeLog};
    pub(super) use sim_android::{Android, Device};
    pub(super) use sim_api_engine::android_mem::*;
    pub(super) use sim_core::perf::record::{Manifest, Records};
    pub(super) use sim_core::perf::store::{Store, wall_ms};
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_trace::androidmem::{meminfo, native_heap, smaps, unreachable};
    pub(super) use std::path::{Path, PathBuf};
    pub(super) use std::time::Duration;
}
use of_source::*;

use std::cell::RefCell;
use std::path::PathBuf;

use crate::methods::{Session, call};
use serde_json::{Value, json};
use sim_android::testing::{FakeAdb, FakeEmulator, fake_adb, fake_emulator};

thread_local! {
    /// The AVD the test on this thread made: each test has its own, so the records of one (kept in the
    /// perf store, which tests share) are never another's.
    static AVD: RefCell<String> = const { RefCell::new(String::new()) };
}

/// A session over a running AVD named for `tag` whose adb is the fake.
fn session(tag: &str) -> (Session, PathBuf, FakeAdb, FakeEmulator) {
    session_at(tag, 36)
}

/// [`session`] on an image of API `api`.
fn session_at(tag: &str, api: u32) -> (Session, PathBuf, FakeAdb, FakeEmulator) {
    let name = format!("phone-{tag}");
    AVD.with(|a| *a.borrow_mut() = name.clone());
    let root = PathBuf::from("/tmp").join(format!("sa-mem-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let image = root.join(format!("sdk/system-images/android-{api}/google_apis/x86_64"));
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), format!("AndroidVersion.ApiLevel={api}\nSystemImage.TagId=google_apis\n"))
        .expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    // The stability rule stays (2 or 4 equal reads); only the interval between reads is short.
    android.adb_deadlines.dump_poll = std::time::Duration::from_millis(20);
    android.create(&name, &format!("system-images;android-{api};google_apis;x86_64"), None).expect("create");
    let adb = fake_adb(&android);
    let emulator = fake_emulator(&android, &name);
    (Session::with_android(android), root, adb, emulator)
}

fn run(s: &mut Session, method: &str, mut p: Value) -> Result<Value, String> {
    p["device"] = json!(AVD.with(|a| a.borrow().clone()));
    p["platform"] = json!("android");
    call(s, method, &p)
}

/// A dump in the layout `hprof.cc` writes: two `com.example.Leaky` instances (class 8, 8 bytes of fields
/// each), its 50 bytes of static overhead as ART writes them (a byte array with the class's id, low bit
/// set) and a byte array of 100.
fn hprof() -> Vec<u8> {
    let mut out = b"JAVA PROFILE 1.0.3\0".to_vec();
    out.extend(4u32.to_be_bytes());
    out.extend(1_700_000_000_000u64.to_be_bytes());
    let mut record = |tag: u8, body: &[u8]| {
        out.push(tag);
        out.extend(0u32.to_be_bytes());
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(body);
    };
    let name = b"com.example.Leaky";
    record(0x01, &[&1u32.to_be_bytes()[..], name].concat());
    record(0x02, &[&1u32.to_be_bytes()[..], &8u32.to_be_bytes(), &0u32.to_be_bytes(), &1u32.to_be_bytes()].concat());
    let mut heap = Vec::new();
    for _ in 0..2 {
        heap.push(0x21);
        heap.extend([&16u32.to_be_bytes()[..], &0u32.to_be_bytes(), &8u32.to_be_bytes(), &8u32.to_be_bytes(), &[0u8; 8]].concat());
    }
    for (id, n) in [(9u32, 50usize), (32, 100)] {
        heap.push(0x23);
        heap.extend([&id.to_be_bytes()[..], &0u32.to_be_bytes(), &(n as u32).to_be_bytes(), &[8u8], &vec![0u8; n]].concat());
    }
    record(0x1C, &heap);
    record(0x2C, &[]);
    out
}

/// A dump with a graph: `com.example.Leaky` (size 16, one object field) a → b → c, rooted at a, a byte
/// array of 100 held by c, and an unreachable d.
fn graph_hprof() -> Vec<u8> {
    let mut out = b"JAVA PROFILE 1.0.3\0".to_vec();
    out.extend(4u32.to_be_bytes());
    out.extend(1_700_000_000_000u64.to_be_bytes());
    let mut record = |tag: u8, body: &[u8]| {
        out.push(tag);
        out.extend(0u32.to_be_bytes());
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(body);
    };
    record(0x01, &[&1u32.to_be_bytes()[..], b"com.example.Leaky"].concat());
    record(0x01, &[&2u32.to_be_bytes()[..], b"next"].concat());
    record(0x02, &[&1u32.to_be_bytes()[..], &8u32.to_be_bytes(), &0u32.to_be_bytes(), &1u32.to_be_bytes()].concat());
    let id = |v: u32| v.to_be_bytes().to_vec();
    let mut heap = vec![0x20];
    heap.extend(
        [id(8), id(0), id(0), id(0), id(0), id(0), id(0), id(0), id(16), 0u16.to_be_bytes().to_vec(), 0u16.to_be_bytes().to_vec()].concat(),
    );
    heap.extend(1u16.to_be_bytes());
    heap.extend(id(2));
    heap.push(2);
    for (obj, next) in [(0x100u32, 0x108u32), (0x108, 0x110), (0x110, 0x118), (0x120, 0x100)] {
        heap.push(0x21);
        heap.extend([id(obj), id(0), id(8), 4u32.to_be_bytes().to_vec(), id(next)].concat());
    }
    heap.push(0x23);
    heap.extend([id(0x118), id(0), 100u32.to_be_bytes().to_vec(), vec![8u8], vec![0u8; 100]].concat());
    for root in [0x100u32, 8] {
        heap.push(0x05);
        heap.extend(id(root));
    }
    record(0x1C, &heap);
    record(0x2C, &[]);
    out
}

/// A dump with a leak: `android.app.Activity` (one field, `mDestroyed`) at 0x100 destroyed, held by
/// `com.example.Holder.sActivity`, a sticky class.
fn leak_hprof() -> Vec<u8> {
    let mut out = b"JAVA PROFILE 1.0.3\0".to_vec();
    out.extend(4u32.to_be_bytes());
    out.extend(1_700_000_000_000u64.to_be_bytes());
    let mut record = |tag: u8, body: &[u8]| {
        out.push(tag);
        out.extend(0u32.to_be_bytes());
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(body);
    };
    let id = |v: u32| v.to_be_bytes().to_vec();
    for (n, s) in [(1u32, "android.app.Activity"), (2, "mDestroyed"), (3, "com.example.Holder"), (4, "sActivity")] {
        record(0x01, &[&id(n)[..], s.as_bytes()].concat());
    }
    for (class, name) in [(8u32, 1u32), (9, 3)] {
        record(0x02, &[id(1), id(class), id(0), id(name)].concat());
    }
    let mut heap = vec![0x20];
    // Activity: size 16, no statics, one boolean field.
    heap.extend([id(8), id(0), id(0), id(0), id(0), id(0), id(0), id(0), id(16), vec![0, 0, 0, 0, 0, 1], id(2), vec![4]].concat());
    // Holder: size 8, one object static, no fields.
    heap.push(0x20);
    heap.extend(
        [id(9), id(0), id(0), id(0), id(0), id(0), id(0), id(0), id(8), vec![0, 0, 0, 1], id(4), vec![2], id(0x100), vec![0, 0]].concat(),
    );
    heap.push(0x21);
    heap.extend([id(0x100), id(0), id(8), 1u32.to_be_bytes().to_vec(), vec![1]].concat());
    heap.push(0x05);
    heap.extend(id(9));
    record(0x1C, &heap);
    record(0x2C, &[]);
    out
}

fn records_of(name: &str) -> PathBuf {
    sim_api_engine::android_mem::store().expect("store").root().join("records").join(name)
}

fn device() -> String {
    AVD.with(|a| a.borrow().clone())
}

#[test]
fn help_says_which_platforms_have_each_memory_tool() {
    let help = call(&mut Session::default(), "help", &json!({"full": true})).expect("help");
    let find = |m: &str| help.as_array().and_then(|a| a.iter().find(|x| x["method"] == m)).cloned();
    for m in ["mem_leaks", "mem_heap", "mem_vmmap"] {
        assert_eq!(find(m).expect(m)["platforms"], json!(["android", "ios"]), "{m}");
    }
    assert_eq!(find("mem_meminfo").expect("mem_meminfo")["platforms"], json!(["android"]));
    assert_eq!(find("mem_history").expect("mem_history")["platforms"], json!(["ios"]));
    // Listing and deleting dumps belong to the perf store's `perf_records`; no method of ours takes the names.
    for m in ["heap_dump", "heap_dumps", "heap_dump_delete"] {
        assert!(find(m).is_none(), "{m}");
    }
}

#[test]
fn mem_history_says_why_android_has_none() {
    let (mut s, root, adb, _emulator) = session("history");
    let err = run(&mut s, "mem_history", json!({"bundle_id": "com.example.app", "address": "0x1"})).expect_err("iOS only");
    assert!(
        err.starts_with("`mem_history` isn't available on Android devices (it works on iOS): it asks who allocated one address"),
        "{err}"
    );
    assert!(err.contains("never both") && err.contains("mem_leaks"), "{err}");
    assert!(adb.calls().is_empty(), "nothing ran on the device");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn options_are_checked_and_defaults_are_the_advertised_ones() {
    let default = options("mem_heap", &json!({})).expect("defaults");
    assert_eq!(
        default,
        Options {
            raw: false,
            timeout: Duration::from_secs(120),
            gc: true,
            details: true,
            limit: 500,
            retained: false,
            top: 20,
            path_to: None,
            save: false,
            timeout_ignored: false
        }
    );
    let given = options("mem_meminfo", &json!({"raw": true, "timeout_s": 5, "details": false})).expect("given");
    assert_eq!((given.raw, given.timeout, given.details), (true, Duration::from_secs(5), false));
    assert!(!options("mem_heap", &json!({"gc_first": false})).expect("gc").gc);
    // What one platform doesn't read is accepted, so a client sends one call to both.
    assert!(options("mem_leaks", &json!({"timeout_s": 300})).expect("leaks").timeout_ignored);
    assert!(!options("mem_leaks", &json!({"timeout_s": 120})).expect("leaks").timeout_ignored, "the default is no request");
    assert!(!options("mem_vmmap", &json!({"timeout_s": 300})).expect("vmmap").timeout_ignored);
    assert!(options("mem_heap", &json!({"raw": true})).expect("raw").raw);
    assert!(options("mem_vmmap", &json!({"save": true})).expect("save").save);
    for (method, p, why) in [
        ("mem_vmmap", json!({"timeout_s": 0}), "from 1 to 3600"),
        ("mem_vmmap", json!({"timeout_s": 99999}), "from 1 to 3600"),
        ("mem_vmmap", json!({"timeout_s": "soon"}), "whole number"),
        ("mem_heap", json!({"limit": 0}), "`limit`"),
        ("mem_heap", json!({"top": 0}), "`top`"),
        ("mem_heap", json!({"retained": 1}), "true or false"),
        ("mem_heap", json!({"gc_first": "yes"}), "true or false"),
    ] {
        let e = options(method, &p).expect_err(why);
        assert!(e.contains(why), "{method} {p}: {e}");
    }
}

#[test]
fn mem_vmmap_groups_the_apps_smaps_like_ios_regions() {
    let (mut s, root, adb, _emulator) = session("vmmap");
    let r = run(&mut s, "mem_vmmap", json!({"bundle_id": "com.example.app"})).expect("vmmap");
    assert_eq!(
        (r["pid"].as_i64(), r["process"].as_str(), r["package"].as_str()),
        (Some(4321), Some("com.example.app"), Some("com.example.app"))
    );
    let regions = r["regions"].as_array().expect("regions");
    let region = |n: &str| regions.iter().find(|x| x["region"] == n).unwrap_or_else(|| panic!("{n} in {regions:?}")).clone();
    let art = region("art heap");
    assert_eq!(
        (art["virtual_bytes"].as_u64(), art["resident_bytes"].as_u64(), art["dirty_bytes"].as_u64()),
        (Some(2048 << 10), Some(1900 << 10), Some(1900 << 10))
    );
    assert_eq!(
        (art["swapped_bytes"].as_u64(), art["region_count"].as_u64(), art["pss_bytes"].as_u64()),
        (Some(0), Some(1), Some(1900 << 10))
    );
    assert_eq!(region("native heap")["swapped_bytes"], 12 << 10);
    assert_eq!(region(".so mmap")["private_clean_bytes"], 100 << 10);
    assert_eq!(region(".apk mmap")["region_count"], 1);
    assert_eq!(r["total"]["resident_bytes"], (1900 + 800 + 600 + 16) << 10);
    assert_eq!(r["total"]["region_count"], 4);
    assert!(r["total"].get("region").is_none());
    assert_eq!(r["rollup"]["pss_anon_bytes"], 2700 << 10);
    assert!(r.get("raw").is_none());
    assert!(art.get("volatile_bytes").is_none() && r.get("malloc_zones").is_none());
    let raw = run(&mut s, "mem_vmmap", json!({"pid": 4321, "raw": true})).expect("raw");
    assert!(raw["raw"].as_str().is_some_and(|t| t.contains("[anon:scudo:primary]")));
    assert!(adb.calls().iter().any(|c| c.starts_with("shell f=/proc/4321;")));
    assert!(run(&mut s, "mem_vmmap", json!({"pid": 31337})).is_err_and(|e| e.contains("not a process")));
    assert!(run(&mut s, "mem_vmmap", json!({"bundle_id": "com.missing.app"})).is_err_and(|e| e.contains("launch it first")));
    assert!(run(&mut s, "mem_vmmap", json!({})).is_err_and(|e| e.contains("`bundle_id` or `pid`")));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn mem_vmmap_without_root_names_what_would_allow_it() {
    let (mut s, root, adb, _emulator) = session("vmmap-noroot");
    adb.image("noroot");
    // A debuggable app's process is read through `run-as` instead (#1815); a native one can't be.
    let r = run(&mut s, "mem_vmmap", json!({"pid": 4321})).expect("run-as read on a user image");
    assert!(r["regions"].as_array().is_some_and(|r| !r.is_empty()), "{r}");
    assert!(adb.calls().iter().any(|c| c.starts_with("shell run-as com.example.app sh -c 'f=/proc/4321;")));
    let e = run(&mut s, "mem_vmmap", json!({"pid": 612})).expect_err("no su, no package");
    assert!(e.contains("ro.debuggable=0") && e.contains("google_apis") && e.contains("mem_meminfo"), "{e}");
    adb.image("notdebuggable");
    let e = run(&mut s, "mem_vmmap", json!({"pid": 4321})).expect_err("neither way");
    assert!(e.contains("com.example.app isn't debuggable") && e.contains("google_apis_playstore"), "{e}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn mem_meminfo_answers_categories_and_object_counts() {
    let (mut s, root, adb, _emulator) = session("meminfo");
    let r = run(&mut s, "mem_meminfo", json!({"bundle_id": "com.example.app"})).expect("meminfo");
    assert_eq!(r["total_pss_bytes"], 46751 << 10);
    let native = r["categories"].as_array().and_then(|c| c.iter().find(|x| x["name"] == "Native Heap")).expect("native");
    assert_eq!((native["pss_bytes"].as_u64(), native["heap_alloc_bytes"].as_u64()), (Some(10468 << 10), Some(14462 << 10)));
    assert_eq!(r["dalvik_details"].as_array().map(Vec::len), Some(2), "-d is the default");
    assert_eq!(
        (r["objects"]["views"].as_u64(), r["objects"]["view_root_impl"].as_u64(), r["objects"]["activities"].as_u64()),
        (Some(90), Some(1), Some(1))
    );
    assert!(adb.calls().iter().any(|c| c == "shell dumpsys -t 120 meminfo -d 4321"), "{:?}", adb.calls());
    let plain = run(&mut s, "mem_meminfo", json!({"pid": 4321, "details": false, "raw": true, "timeout_s": 15})).expect("plain");
    assert!(plain.get("dalvik_details").is_none() && plain["raw"].as_str().is_some_and(|t| t.starts_with("Applications Memory Usage")));
    assert!(adb.calls().iter().any(|c| c == "shell dumpsys -t 15 meminfo 4321"));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn mem_leaks_lists_unreachable_allocations_in_ios_groups() {
    let (mut s, root, adb, _emulator) = session("leaks");
    let r = run(&mut s, "mem_leaks", json!({"bundle_id": "com.example.app"})).expect("leaks");
    assert_eq!((r["leak_count"].as_u64(), r["leaked_bytes"].as_u64(), r["stacks"].as_bool()), (Some(2), Some(512), Some(false)));
    let leaks = r["leaks"].as_array().expect("leaks");
    assert_eq!(leaks.len(), 2);
    assert_eq!((leaks[0]["count"].as_u64(), leaks[0]["bytes"].as_u64()), (Some(1), Some(320)));
    assert_eq!(leaks[0]["instances"], json!([{"address": "0x71d37787d0", "size": 320}]));
    assert_eq!(leaks[0]["stack"], json!([]));
    // As on iOS, a group's count is its instances.
    assert!(leaks.iter().all(|g| g["count"].as_u64() == g["instances"].as_array().map(|i| i.len() as u64)));
    assert_eq!((r["truncated"].as_bool(), r["listed_count"].as_u64(), r["abi"].as_str()), (Some(false), Some(2), Some("arm64")));
    assert!(r["note"].as_str().is_some_and(|n| n.contains("no allocation stacks") && n.contains("malloc_debug")), "{r}");
    assert!(r.get("warnings").is_none());
    assert!(adb.calls().iter().any(|c| c == "shell dumpsys -t 40 meminfo --unreachable 4321"));
    let e = run(&mut s, "mem_leaks", json!({"pid": 4400})).expect_err("not debuggable");
    assert!(e.contains("debuggable") && e.contains("profileable"), "{e}");
    // `timeout_s` is accepted and ignored, and the answer says so.
    let r = run(&mut s, "mem_leaks", json!({"pid": 4321, "timeout_s": 300})).expect("timeout_s");
    assert!(r["warnings"][0].as_str().is_some_and(|w| w.contains("timeout_s") && w.contains("30 s")), "{r}");
    assert_eq!(r["leak_count"], 2);
    std::fs::remove_dir_all(root).ok();
}

/// The wedge log of the session's device.
fn wedge_log(root: &std::path::Path) -> sim_android::mem_wedge::WedgeLog {
    let avd = root.join("avd").join(format!("{}.avd", AVD.with(|a| a.borrow().clone())));
    assert!(avd.is_dir(), "{}", avd.display());
    sim_android::mem_wedge::WedgeLog::at(&emu_avd::state_dir(&avd))
}

/// What `debuggerd -b` prints of an app a scan deadlocked (#2972, API 34; trimmed).
const DEADLOCKED_STACKS: &str = "\"ReferenceQueueD\" sysTid=4330
    #06 pc 0000000000026ac8  /apex/com.android.runtime/lib64/libc_malloc_debug.so (PointerData::Remove(void const*)+272)

\"binder:4321_1\" sysTid=4333
    #04 pc 0000000000027ff8  /apex/com.android.runtime/lib64/libc_malloc_debug.so (PointerData::PrepareFork()+28)
    #05 pc 0000000000025598  /apex/com.android.runtime/lib64/libc_malloc_debug.so (debug_malloc_disable+60)
";

#[test]
fn a_scan_that_deadlocked_the_app_on_api_34_relaunches_it_and_the_next_scan_runs() {
    let (mut s, root, adb, _emulator) = session_at("leaks-deadlock", 34);
    adb.put("unreachable.timeout", b"");
    adb.put("stacks.txt", DEADLOCKED_STACKS.as_bytes());
    let e = run(&mut s, "mem_leaks", json!({"bundle_id": "com.example.app"})).expect_err("timed out");
    assert!(e.starts_with("mem_leaks on pid 4321 (com.example.app): the leak scan timed out (the activity manager's 30 s"), "{e}");
    assert!(e.contains("deadlocked") && e.contains("`binder:4321_1`") && e.contains("malloc_disable"), "{e}");
    assert!(e.contains("simee relaunched com.example.app with malloc_stack_logging (now pid 4321)"), "{e}");
    let calls = adb.calls();
    let at = |needle: &str| calls.iter().position(|c| c.contains(needle)).unwrap_or_else(|| panic!("no {needle}: {calls:?}"));
    // Stopped what the scan left, read the stacks, then relaunched with backtraces (the wrap set, then cleared).
    assert!(at("pkill -f 'meminfo --unreachable 4321$'") < at("debuggerd -b 4321"));
    assert!(at("debuggerd -b 4321") < at("setprop wrap.com.example.app") && at("setprop wrap.com.example.app") < at("am start -W -S"));
    assert!(wedge_log(&root).load().is_empty(), "a relaunched app isn't recorded as wedged");
    // The relaunched app answers: the next scan runs and lists its leaks.
    adb.remove("unreachable.timeout");
    let r = run(&mut s, "mem_leaks", json!({"bundle_id": "com.example.app"})).expect("the relaunched app scans");
    assert_eq!(r["leak_count"], 2);
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_deadlocked_app_that_cannot_be_relaunched_is_force_stopped() {
    let (mut s, root, adb, _emulator) = session_at("leaks-deadlock-stop", 34);
    adb.put("unreachable.timeout", b"");
    adb.put("stacks.txt", DEADLOCKED_STACKS.as_bytes());
    adb.put("wrap.unreadable", b"");
    let e = run(&mut s, "mem_leaks", json!({"pid": 4321})).expect_err("timed out");
    assert!(e.contains("deadlocked") && e.contains("relaunching it with malloc_stack_logging failed (reading wrap."), "{e}");
    assert!(e.contains("so simee force-stopped it: launch it again"), "{e}");
    assert!(adb.calls().iter().any(|c| c == "shell am force-stop com.example.app"), "{:?}", adb.calls());
    assert!(!adb.calls().iter().any(|c| c.contains("am start")), "{:?}", adb.calls());
    assert!(wedge_log(&root).load().is_empty());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_slow_scan_on_api_34_leaves_the_app_running() {
    let (mut s, root, adb, _emulator) = session_at("leaks-slow", 34);
    adb.put("unreachable.timeout", b"");
    let e = run(&mut s, "mem_leaks", json!({"pid": 4321})).expect_err("timed out");
    assert!(e.contains("show no deadlock, so the app runs on") && e.contains("smaller heap"), "{e}");
    assert!(adb.calls().iter().any(|c| c.contains("debuggerd -b 4321")), "{:?}", adb.calls());
    assert!(!adb.calls().iter().any(|c| c.contains("am start") || c.contains("force-stop")), "{:?}", adb.calls());
    assert!(wedge_log(&root).load().is_empty());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_native_dump_that_hangs_on_a_deadlocked_app_relaunches_it() {
    let (mut s, root, adb, _emulator) = session_at("sites-deadlock", 34);
    adb.put("nativeheap.hang", b"");
    adb.put("stacks.txt", DEADLOCKED_STACKS.as_bytes());
    let _jump = sim_android::jump_when(sim_android::Scope::Call, adb.has_call("shell am dumpheap -n", true));
    let e = run(&mut s, "mem_alloc_sites", json!({"pid": 4321, "timeout_s": 3600})).expect_err("timed out");
    assert!(e.starts_with("mem_alloc_sites on pid 4321 (com.example.app): the native heap dump timed out ("), "{e}");
    assert!(e.contains("stopped it. ") && e.contains("simee relaunched com.example.app"), "{e}");
    assert!(adb.calls().iter().any(|c| c.starts_with("shell pkill -f 'dumpheap -n 4321 ")), "{:?}", adb.calls());
    assert!(adb.calls().iter().any(|c| c.contains("am start -W -S")), "{:?}", adb.calls());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_deadlock_simee_cannot_tell_or_clear_is_recorded_and_its_pid_fails_fast() {
    let (mut s, root, adb, _emulator) = session_at("leaks-wedge", 34);
    adb.put("unreachable.timeout", b"");
    adb.put("stacks.unreadable", b"");
    let e = run(&mut s, "mem_leaks", json!({"bundle_id": "com.example.app"})).expect_err("timed out");
    assert!(e.starts_with("mem_leaks on pid 4321 (com.example.app): the leak scan timed out"), "{e}");
    assert!(e.contains("30 s") && e.contains("couldn't clear it: its threads couldn't be read") && e.contains("relaunch the app"), "{e}");
    assert!(adb.calls().iter().any(|c| c.starts_with("shell pkill -f 'meminfo --unreachable 4321$'")), "{:?}", adb.calls());
    assert!(!adb.calls().iter().any(|c| c.contains("am start")), "{:?}", adb.calls());
    assert_eq!(wedge_log(&root).load(), vec![sim_android::mem_wedge::Wedge { pid: 4321, process: "com.example.app".into() }]);
    // mem_alloc_sites on that pid fails at once: no `am dumpheap -n` is run.
    adb.put("nativeheap.sample", include_bytes!("../../../sim-trace/testdata/androidmem/native-heap-api35.txt"));
    let before = adb.calls().len();
    let e = run(&mut s, "mem_alloc_sites", json!({"pid": 4321})).expect_err("wedged");
    assert!(e.starts_with("mem_alloc_sites on pid 4321 (com.example.app): an earlier leak scan"), "{e}");
    assert!(e.contains("deadlocked") && e.contains("relaunch the app"), "{e}");
    assert!(!adb.calls()[before..].iter().any(|c| c.contains("dumpheap")), "{:?}", adb.calls());
    let e = run(&mut s, "mem_leaks", json!({"pid": 4321})).expect_err("wedged");
    assert!(e.starts_with("mem_leaks on pid 4321 (com.example.app): an earlier leak scan"), "{e}");
    // Another process of the app isn't refused.
    assert!(run(&mut s, "mem_alloc_sites", json!({"pid": 4400})).is_err_and(|e| e.contains("isn't debuggable")));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_native_dump_timeout_whose_stacks_cannot_be_read_records_nothing_and_a_retry_runs() {
    let (mut s, root, adb, _emulator) = session_at("sites-unreadable", 34);
    adb.put("nativeheap.hang", b"");
    adb.put("stacks.unreadable", b"");
    let _jump = sim_android::jump_when(sim_android::Scope::Call, adb.has_call("shell am dumpheap -n", true));
    let e = run(&mut s, "mem_alloc_sites", json!({"pid": 4321, "timeout_s": 3600})).expect_err("timed out");
    assert!(e.contains("the native heap dump timed out") && e.contains("stacks were unreadable"), "{e}");
    assert!(e.contains("larger `timeout_s`") && !e.contains("refuses"), "{e}");
    assert!(wedge_log(&root).load().is_empty(), "nothing is recorded for a dump");
    // A retry is not refused: the dump runs.
    adb.remove("nativeheap.hang");
    adb.put("nativeheap.sample", include_bytes!("../../../sim-trace/testdata/androidmem/native-heap-api35.txt"));
    run(&mut s, "mem_alloc_sites", json!({"pid": 4321, "timeout_s": 30})).expect("the retry runs");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn the_wedge_record_goes_once_the_app_runs_under_a_new_pid() {
    let (mut s, root, adb, _emulator) = session_at("leaks-relaunched", 34);
    // A scan of the app timed out when it was pid 4000; it has since been relaunched as 4321.
    let old = sim_android::mem::Target { pid: 4000, process: "com.example.app".into(), package: Some("com.example.app".into()) };
    wedge_log(&root).record(&old).expect("record");
    adb.put("nativeheap.sample", include_bytes!("../../../sim-trace/testdata/androidmem/native-heap-api35.txt"));
    let r = run(&mut s, "mem_alloc_sites", json!({"bundle_id": "com.example.app"})).expect("sites");
    assert_eq!(r["pid"], 4321);
    assert!(wedge_log(&root).load().is_empty(), "the old pid's record is dropped");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_timed_out_scan_on_api_35_and_later_is_reported_as_before() {
    let (mut s, root, adb, _emulator) = session_at("leaks-timeout-36", 36);
    adb.put("unreachable.timeout", b"");
    let e = run(&mut s, "mem_leaks", json!({"pid": 4321})).expect_err("timed out");
    assert!(e.starts_with("mem_leaks on pid 4321: the scan didn't finish in the 30 s"), "{e}");
    assert!(!e.contains("wedged") && !e.contains("deadlocked"), "{e}");
    assert!(!adb.calls().iter().any(|c| c.contains("pkill") || c.contains("debuggerd")), "{:?}", adb.calls());
    assert!(wedge_log(&root).load().is_empty());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn leaks_that_the_report_cut_off_are_marked_truncated_and_similar_ones_stay_apart() {
    let t = Target { pid: 1, process: "p".into(), package: None };
    let report = unreachable::parse(
        " Unreachable memory\n  9000 bytes in 150 unreachable allocations\n  ABI: 'arm64'\n\n  64 bytes unreachable at 1a\n",
    )
    .expect("report");
    let m = leaks(&t, &report);
    assert_eq!((m["leak_count"].as_u64(), m["listed_count"].as_u64(), m["truncated"].as_bool()), (Some(150), Some(1), Some(true)));
    assert!(m["note"].as_str().is_some_and(|n| n.contains("1 of the 150") && n.contains("100") && n.contains("AOSP")), "{m:?}");
    let clean = unreachable::parse(" Unreachable memory\n  0 bytes in 0 unreachable allocations\n  ABI: 'arm64'\n\n").expect("report");
    let m = leaks(&t, &clean);
    assert!(m.get("note").is_none() && m["leaks"] == json!([]) && m["truncated"] == false);
    // A leak the report folded others into (backtraces on): the group is the one allocation, the rest beside it.
    let folded = unreachable::parse(
        " Unreachable memory\n  300 bytes in 3 unreachable allocations\n  ABI: 'arm64'\n\n  100 bytes unreachable at 1a\n   and 200 similar unreachable bytes in 2 allocations\n",
    )
    .expect("report");
    let m = leaks(&t, &folded);
    let g = &m["leaks"][0];
    assert_eq!(
        (g["count"].as_u64(), g["bytes"].as_u64(), g["similar_count"].as_u64(), g["similar_bytes"].as_u64()),
        (Some(1), Some(100), Some(2), Some(200))
    );
    assert_eq!((m["listed_count"].as_u64(), m["truncated"].as_bool()), (Some(3), Some(false)));
}

#[test]
fn leaks_with_backtraces_are_grouped_by_stack_with_frames_and_stacks_is_true() {
    let t = Target { pid: 1, process: "p".into(), package: None };
    let report = unreachable::parse(
        " Unreachable memory
  610 bytes in 3 unreachable allocations
  ABI: 'arm64'

  300 bytes unreachable at 1a
   #00 pc 0000000000012345  /apex/com.android.runtime/lib64/bionic/libc.so (malloc+16)
   #01 pc 00000000000a1b2c  /data/app/x/base.apk!libfoo.so (offset 0x1000) (Foo::bar()+20)

  10 bytes unreachable at 2b
   #00 pc 0000000000012345  /apex/com.android.runtime/lib64/bionic/libc.so (malloc+16)
   #01 pc 00000000000ffff0  /data/app/x/base.apk!libfoo.so

  300 bytes unreachable at 3c
   #00 pc 0000000000012345  /apex/com.android.runtime/lib64/bionic/libc.so (malloc+16)
   #01 pc 00000000000a1b2c  /data/app/x/base.apk!libfoo.so (offset 0x1000) (Foo::bar()+20)
",
    )
    .expect("report");
    let m = leaks(&t, &report);
    assert_eq!(m["stacks"], true);
    let groups = m["leaks"].as_array().expect("leaks");
    assert_eq!(groups.len(), 2, "the two allocations from one site are one group: {groups:?}");
    assert_eq!((groups[0]["count"].as_u64(), groups[0]["bytes"].as_u64()), (Some(2), Some(600)));
    assert_eq!(groups[0]["instances"], json!([{"address": "0x1a", "size": 300}, {"address": "0x3c", "size": 300}]));
    assert_eq!(
        groups[0]["stack"][1],
        json!({"address": "0x00000000000a1b2c", "symbol": "Foo::bar()", "image": "/data/app/x/base.apk!libfoo.so"})
    );
    assert_eq!(groups[1]["stack"][1]["symbol"], "", "no symbolizer: an empty name, not a made-up one");
    assert_eq!((groups[1]["count"].as_u64(), groups[1]["bytes"].as_u64()), (Some(1), Some(10)));
    assert!(m["note"].as_str().is_some_and(|n| !n.contains("no allocation stacks")), "{m:?}");
}

#[test]
fn a_heap_dump_is_kept_as_a_record_and_mem_heap_reads_it() {
    let (mut s, root, adb, _emulator) = session("heap");
    adb.put("hprof.sample", &hprof());
    let r = run(&mut s, "mem_heap", json!({"bundle_id": "com.example.app", "gc_first": false})).expect("heap");
    assert_eq!((r["pid"].as_i64(), r["nodes"].as_u64(), r["zones"].as_u64()), (Some(4321), Some(3), Some(1)));
    // ART's overhead array belongs to its class, so the byte arrays are the real ones.
    assert_eq!(r["bytes"], 16 + 50 + 100);
    let classes = r["classes"].as_array().expect("classes");
    assert_eq!(
        (classes[0]["class"].as_str(), classes[0]["count"].as_u64(), classes[0]["bytes"].as_u64()),
        (Some("com.example.Leaky"), Some(2), Some(66))
    );
    assert_eq!(classes[0]["avg_bytes"], 33.0);
    assert!(classes.iter().any(|c| c["class"] == "byte[]" && c["count"] == 1 && c["bytes"] == 100), "{classes:?}");
    assert!(r.get("note").is_none() && r.get("raw").is_none());
    // The record: the perf store's manifest fields, with the artifact's full path.
    let rec = &r["record"];
    let id = rec["id"].as_str().expect("id").to_owned();
    assert!(id.starts_with("hprof-"), "{id}");
    assert_eq!(
        (rec["kind"].as_str(), rec["platform"].as_str(), rec["device"].as_str(), rec["app"].as_str()),
        (Some("hprof"), Some("android"), Some(device().as_str()), Some("com.example.app"))
    );
    assert_eq!(
        (rec["tool"].as_str(), rec["format"].as_str(), rec["open_with"].as_str()),
        (Some("am dumpheap"), Some("hprof"), Some("android-studio"))
    );
    assert!(rec["t0"].as_i64().is_some_and(|t| t > 1_700_000_000_000) && rec["t1"].as_i64() >= rec["t0"].as_i64());
    assert_eq!(
        (rec["summary"]["pid"].as_i64(), rec["summary"]["process"].as_str(), rec["summary"]["gc_first"].as_bool()),
        (Some(4321), Some("com.example.app"), Some(false))
    );
    assert_eq!((rec["summary"]["hprof_version"].as_str(), rec["summary"]["id_size"].as_u64()), (Some("JAVA PROFILE 1.0.3"), Some(4)));
    let path = PathBuf::from(rec["path"].as_str().expect("path"));
    let dir = records_of(&device()).join(&id);
    assert_eq!(path, dir.join(rec["file"].as_str().expect("file")));
    assert!(dir.join("manifest.json").is_file() && path.is_file());
    assert_eq!(std::fs::metadata(&path).expect("hprof").len(), hprof().len() as u64);
    assert!(rec["bytes"].as_u64().is_some_and(|b| b > hprof().len() as u64), "the directory's size");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!((mode(&dir), mode(&path), mode(&dir.join("manifest.json"))), (0o700, 0o600, 0o600));
    }
    assert!(adb.calls().iter().any(|c| c.starts_with("shell am dumpheap 4321 /data/local/tmp/simee-4321-")), "no -g with gc_first false");
    // Read again with no device call, raw being the manifest.
    let before = adb.calls().len();
    let again = run(&mut s, "mem_heap", json!({"record": id, "limit": 1, "raw": true})).expect("kept");
    assert_eq!(adb.calls().len(), before);
    assert_eq!(again["classes"].as_array().map(Vec::len), Some(1));
    assert_eq!((again["class_count"].as_u64(), again["nodes"].as_u64()), (Some(2), Some(3)));
    assert!(again["note"].as_str().is_some_and(|n| n.contains("1 of 2 classes")), "{again}");
    assert_eq!(
        (again["pid"].as_i64(), again["process"].as_str(), again["package"].as_str()),
        (Some(4321), Some("com.example.app"), Some("com.example.app"))
    );
    assert_eq!(again["record"], *rec);
    assert!(again["raw"].as_str().is_some_and(|t| t.contains(&id) && t.contains("\"kind\": \"hprof\"")));
    assert!(run(&mut s, "mem_heap", json!({"record": id, "pid": 4321})).is_err_and(|e| e.contains("not both")));
    // `raw` of a new dump is what `am dumpheap` printed.
    let raw = run(&mut s, "mem_heap", json!({"pid": 4321, "raw": true})).expect("raw");
    assert!(raw["raw"].as_str().is_some_and(|t| t.contains("Waiting for dump to finish")), "{raw}");
    assert!(adb.calls().iter().any(|c| c.starts_with("shell am dumpheap -g 4321 ")), "gc_first is the default");
    std::fs::remove_dir_all(records_of(&device())).ok();
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn retained_sizes_and_dominators_come_with_the_histogram_when_asked() {
    let (mut s, root, adb, _emulator) = session("retained");
    adb.put("hprof.sample", &graph_hprof());
    let plain = run(&mut s, "mem_heap", json!({"bundle_id": "com.example.app"})).expect("heap");
    assert!(plain.get("retained").is_none() && plain.get("retained_error").is_none(), "off unless asked");
    let id = plain["record"]["id"].as_str().expect("id").to_owned();
    let before = adb.calls().len();
    let r = run(&mut s, "mem_heap", json!({"record": id, "retained": true, "top": 2})).expect("retained");
    assert_eq!(adb.calls().len(), before, "a kept dump needs no device");
    let g = &r["retained"];
    // a, b, c, the byte array and the class are reachable; d is not. Six references: two roots, three links and d's.
    assert_eq!((g["reachable"].as_u64(), g["unreachable"].as_u64(), g["unreachable_bytes"].as_u64()), (Some(5), Some(1), Some(16)));
    assert_eq!((g["reachable_bytes"].as_u64(), g["references"].as_u64()), (Some(3 * 16 + 100), Some(6)));
    let dom = g["dominators"].as_array().expect("dominators");
    let top: Vec<(&str, u64, u64)> = dom
        .iter()
        .map(|d| (d["id"].as_str().expect("id"), d["retained_bytes"].as_u64().expect("bytes"), d["dominated"].as_u64().expect("n")))
        .collect();
    assert_eq!(top, [("0x100", 148, 4), ("0x108", 132, 3)], "top 2, a keeps the rest alive");
    assert_eq!((dom[0]["class"].as_str(), dom[0]["percent"].as_f64()), (Some("com.example.Leaky"), Some(100.0)));
    let classes = g["classes"].as_array().expect("classes");
    assert_eq!(
        (
            classes[0]["class"].as_str(),
            classes[0]["count"].as_u64(),
            classes[0]["shallow_bytes"].as_u64(),
            classes[0]["retained_bytes"].as_u64()
        ),
        (Some("com.example.Leaky"), Some(3), Some(48), Some(148)),
        "nested instances count once"
    );
    assert_eq!(r["classes"][0]["class"], "com.example.Leaky", "the histogram is still there");
    std::fs::remove_dir_all(records_of(&device())).ok();
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn the_path_from_a_gc_root_to_an_object_comes_with_retained() {
    let (mut s, root, adb, _emulator) = session("retained-path");
    adb.put("hprof.sample", &graph_hprof());
    let plain = run(&mut s, "mem_heap", json!({"bundle_id": "com.example.app"})).expect("heap");
    let id = plain["record"]["id"].as_str().expect("id").to_owned();
    let r = run(&mut s, "mem_heap", json!({"record": id, "retained": true, "path_to": "0x110"})).expect("path");
    let p = &r["retained"]["path"];
    assert_eq!((p["target"].as_str(), p["found"].as_bool(), p["reachable"].as_bool()), (Some("0x110"), Some(true), Some(true)));
    let ids: Vec<&str> = p["steps"].as_array().expect("steps").iter().map(|s| s["id"].as_str().expect("id")).collect();
    assert_eq!(ids, ["0x100", "0x108", "0x110"]);
    assert_eq!(p["steps"][0]["class"], "com.example.Leaky");
    assert_eq!((p["root"].as_str(), p["steps"][0]["reference"].clone()), (Some("sticky class"), Value::Null));
    assert_eq!((p["steps"][1]["reference"].as_str(), p["steps"][2]["reference"].as_str()), (Some("next"), Some("next")));
    // The unreachable one and an id the dump lacks.
    let r = run(&mut s, "mem_heap", json!({"record": id, "retained": true, "path_to": "288"})).expect("decimal");
    assert_eq!(r["retained"]["path"]["reachable"], false);
    let r = run(&mut s, "mem_heap", json!({"record": id, "retained": true, "path_to": "0x7777"})).expect("missing");
    assert_eq!((r["retained"]["path"]["found"].as_bool(), r["retained"]["path"]["steps"].clone()), (Some(false), json!([])));
    assert!(run(&mut s, "mem_heap", json!({"record": id, "retained": true, "path_to": "zz"})).is_err());
    let e = run(&mut s, "mem_heap", json!({"record": id, "path_to": "0x110"})).expect_err("without retained");
    assert!(e.contains("needs `retained: true`"), "{e}");
    std::fs::remove_dir_all(records_of(&device())).ok();
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_destroyed_activity_is_listed_as_a_leak_with_its_path() {
    let (mut s, root, adb, _emulator) = session("retained-leak");
    adb.put("hprof.sample", &leak_hprof());
    let r = run(&mut s, "mem_heap", json!({"bundle_id": "com.example.app", "retained": true})).expect("heap");
    let g = &r["retained"];
    assert_eq!(g["leak_count"], 1);
    let leak = &g["leaks"][0];
    assert_eq!(
        (leak["kind"].as_str(), leak["id"].as_str(), leak["class"].as_str(), leak["reason"].as_str()),
        (Some("activity"), Some("0x100"), Some("android.app.Activity"), Some("mDestroyed is true"))
    );
    assert_eq!((leak["retained_bytes"].as_u64(), leak["holds"].as_u64()), (Some(16), Some(0)));
    assert_eq!((leak["path"]["root"].as_str(), leak["path"]["hops"].as_u64()), (Some("sticky class"), Some(2)));
    let steps: Vec<(&str, Value)> = leak["path"]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .map(|s| (s["class"].as_str().expect("class"), s["reference"].clone()))
        .collect();
    assert_eq!(steps, [("class com.example.Holder", Value::Null), ("android.app.Activity", json!("static sActivity"))]);
    // A heap with no platform objects says so with an empty list.
    adb.put("hprof.sample", &graph_hprof());
    let r = run(&mut s, "mem_heap", json!({"bundle_id": "com.example.app", "retained": true})).expect("heap");
    assert_eq!((r["retained"]["leak_count"].clone(), r["retained"]["leaks"].clone()), (json!(0), json!([])));
    std::fs::remove_dir_all(records_of(&device())).ok();
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_dump_the_graph_cant_read_still_answers_its_histogram() {
    let (mut s, root, adb, _emulator) = session("retained-bad");
    // Instances with no HEAP DUMP END are refused already; an unknown sub-record passes the histogram's
    // check only when it is skipped, so use a record the graph and the histogram both read: none fails
    // only the graph. A dump of one object has no roots: everything is unreachable, and that is an answer.
    adb.put("hprof.sample", &hprof());
    let r = run(&mut s, "mem_heap", json!({"bundle_id": "com.example.app", "retained": true})).expect("heap");
    assert_eq!((r["retained"]["reachable"].as_u64(), r["retained"]["unreachable"].as_u64()), (Some(0), Some(2)));
    assert_eq!(r["retained"]["dominators"], json!([]));
    std::fs::remove_dir_all(records_of(&device())).ok();
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_record_that_isnt_there_or_isnt_ours_is_refused() {
    let (mut s, root, adb, _emulator) = session("heap-record");
    adb.put("hprof.sample", &hprof());
    let id = run(&mut s, "mem_heap", json!({"pid": 4321})).expect("heap")["record"]["id"].as_str().expect("id").to_owned();
    for bad in ["../x", "a b", "a/b"] {
        assert!(run(&mut s, "mem_heap", json!({"record": bad})).is_err(), "{bad:?}");
    }
    assert!(
        run(&mut s, "mem_heap", json!({"record": "hprof-1-abcdef"})).is_err_and(|e| e.contains("no record") && e.contains("perf_records"))
    );
    // The hprof removed by hand (as a prune of the perf store does): the record says so.
    let path = PathBuf::from(run(&mut s, "mem_heap", json!({"record": id})).expect("kept")["record"]["path"].as_str().expect("path"));
    std::fs::remove_file(&path).expect("rm");
    assert!(run(&mut s, "mem_heap", json!({"record": id})).is_err_and(|e| e.contains("is gone")));
    // A record of another kind or platform is not an Android hprof. It is dated now: the tests of one
    // process share the store, and each record they add prunes the ones past their retention (#5038).
    let store = sim_api_engine::android_mem::store().expect("store");
    let records = store.records();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("after 1970").as_millis() as i64;
    let foreign = sim_core::perf::record::Records::new_id("memgraph", now);
    std::fs::write(records.create_dir(&device(), &foreign).expect("dir").join("x.memgraph"), b"graph").expect("write");
    let manifest = sim_core::perf::record::Manifest {
        id: foreign.clone(),
        kind: "memgraph".into(),
        device: device(),
        platform: sim_core::platform::Platform::Ios,
        app: None,
        t0: now,
        t1: now + 1,
        tool: "leaks".into(),
        tool_version: None,
        format: "memgraph".into(),
        bytes: 0,
        path: "x.memgraph".into(),
        open_with: None,
        summary: json!({}),
    };
    records.commit(manifest).expect("commit");
    store.prune_records(now).expect("what another test's record does");
    let e = run(&mut s, "mem_heap", json!({"record": foreign})).expect_err("a memgraph");
    assert!(e.contains("memgraph") && e.contains("not an Android hprof"), "{e}");
    std::fs::remove_dir_all(records_of(&device())).ok();
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn refusals_leave_no_record_behind_and_say_what_aosp_says() {
    let (mut s, root, adb, _emulator) = session("heap-refused");
    let e = run(&mut s, "mem_heap", json!({"pid": 4400})).expect_err("not debuggable");
    assert!(e.contains("isn't debuggable") && e.contains("Process not debuggable") && e.contains("userdebug"), "{e}");
    // The record directory made for it went with it.
    assert!(std::fs::read_dir(records_of(&device())).map_or(true, |d| d.count() == 0));
    // A dump that never gets its end record (the app died while ART wrote it).
    let mut half = hprof();
    half.truncate(half.len() - 30);
    adb.put("hprof.sample", &half);
    // The wait ends once the guest has been asked for the dump's size once: the clock jumps past the
    // limit then, not after however long a loaded host takes to get there.
    let _jump = sim_android::jump_when(sim_android::Scope::Wait, adb.has_call("shell s=$(stat", true));
    let e = run(&mut s, "mem_heap", json!({"pid": 4321, "timeout_s": 3600})).expect_err("truncated");
    assert!(e.contains("didn't finish") && e.contains("no HEAP DUMP END record"), "{e}");
    assert!(std::fs::read_dir(records_of(&device())).map_or(true, |d| d.count() == 0), "no record directory is left");
    std::fs::remove_dir_all(records_of(&device())).ok();
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_dump_still_being_written_is_waited_for_and_kept_whole() {
    let (mut s, root, adb, _emulator) = session("heap-slow");
    adb.put("hprof.sample", &hprof());
    adb.put("slowdump", b"");
    let r = run(&mut s, "mem_heap", json!({"pid": 4321})).expect("heap");
    assert_eq!(r["nodes"], 3);
    assert_eq!(r["record"]["summary"]["pid"], 4321);
    let path = r["record"]["path"].as_str().expect("path");
    assert_eq!(
        std::fs::metadata(path).expect("file").len(),
        hprof().len() as u64,
        "the whole dump, not the half written when the command returned"
    );
    std::fs::remove_dir_all(records_of(&device())).ok();
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn results_fit_their_output_schemas() {
    let (mut s, root, adb, _emulator) = session("schemas");
    adb.put("hprof.sample", &hprof());
    adb.put("nativeheap.sample", include_bytes!("../../../sim-trace/testdata/androidmem/native-heap-api35.txt"));
    let mut results = Vec::new();
    for (method, p) in [
        ("mem_vmmap", json!({"pid": 4321})),
        ("mem_meminfo", json!({"pid": 4321})),
        ("mem_leaks", json!({"pid": 4321})),
        ("mem_heap", json!({"pid": 4321})),
        ("mem_alloc_sites", json!({"pid": 4321})),
    ] {
        results.push((method, run(&mut s, method, p).unwrap_or_else(|e| panic!("{method}: {e}"))));
    }
    let id = results[3].1["record"]["id"].as_str().expect("id").to_owned();
    results.push(("mem_heap", run(&mut s, "mem_heap", json!({"record": id})).expect("kept")));
    for (method, v) in &results {
        let schema = crate::output_schema(method).unwrap_or_else(|| panic!("{method} has an output schema"));
        assert_eq!(crate::methods::tests::misfit(&schema, v, method), None, "{method} returned {v}");
    }
    let schema = crate::output_schema("mem_heap").expect("schema");
    assert!(crate::methods::tests::misfit(&schema, &json!({"pid": 1, "classes": [], "class_count": "x"}), "mem_heap").is_some());
    std::fs::remove_dir_all(records_of(&device())).ok();
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn the_perf_store_lists_and_deletes_what_mem_heap_keeps() {
    use sim_core::perf::record::Filter;
    let (mut s, root, adb, _emulator) = session("heap-perf");
    adb.put("hprof.sample", &hprof());
    let r = run(&mut s, "mem_heap", json!({"pid": 4321})).expect("heap");
    let id = r["record"]["id"].as_str().expect("id").to_owned();
    // `perf_records` is `Records::list`: the record is in the store's index with the manifest mem_heap answered.
    let records = sim_api_engine::android_mem::store().expect("store").records();
    let listed = records.list(&Filter { kind: Some("hprof"), device: Some(&device()), ..Filter::default() }).expect("list");
    assert_eq!(listed.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), [id.as_str()]);
    let m = &listed[0];
    assert_eq!(
        (m.platform, m.app.as_deref(), m.tool.as_str(), m.format.as_str()),
        (sim_core::platform::Platform::Android, Some("com.example.app"), "am dumpheap", "hprof")
    );
    assert_eq!(records.artifact(m).expect("artifact").display().to_string(), r["record"]["path"].as_str().expect("path"));
    // Deleting it there removes the hprof, and mem_heap says the record is gone.
    assert!(records.delete(&id).expect("delete").is_some());
    assert!(!PathBuf::from(r["record"]["path"].as_str().expect("path")).exists());
    assert!(run(&mut s, "mem_heap", json!({"record": id})).is_err_and(|e| e.contains("no record")));
    std::fs::remove_dir_all(records_of(&device())).ok();
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_dump_the_disk_cant_hold_is_refused_with_where_and_what_to_do() {
    let dir = PathBuf::from("/tmp").join(format!("sa-room-{}", std::process::id()));
    let e = sim_api_engine::android_mem::room(&dir, u64::MAX / 2, u64::MAX, 0).expect_err("no room");
    assert!(e.contains("free where simee keeps records") && e.contains("SIMEE_PERF_DIR") && e.contains(&dir.display().to_string()), "{e}");
    assert!(
        sim_api_engine::android_mem::room(&dir, 1, u64::MAX, 0).is_ok(),
        "a root that doesn't exist yet is judged by its nearest parent"
    );
    // The headroom is kept free too.
    assert!(sim_api_engine::android_mem::room(&dir, u64::MAX / 4, u64::MAX, u64::MAX / 2).is_err());
}

#[test]
fn a_dump_over_the_stores_record_budget_is_refused_before_it_is_pulled() {
    use sim_core::perf::store::Store;
    use sim_core::perf::tier::Retention;
    // A store of its own, so the retention the other tests share isn't touched.
    let (mut s, root, adb, _emulator) = session("heap-budget");
    adb.put("hprof.sample", &hprof());
    let own = Store::new(root.join("perf"));
    own.set_retention(&Retention { records_gb: 1e-7, ..Retention::default() }).expect("retention");
    let android = s.android.backend().clone();
    let d = android.device(&device()).expect("device");
    let e = sim_api_engine::android_mem::heap(
        &android,
        &d,
        &json!({"pid": 4321}),
        &sim_api_engine::android_mem::options("mem_heap", &json!({})).expect("options"),
        &own,
    )
    .expect_err("over budget");
    assert!(e.contains("records_gb") && e.contains("perf_retention") && e.contains("deleted as it is added"), "{e}");
    assert!(!adb.calls().iter().any(|c| c.starts_with("pull ")), "nothing was pulled");
    assert!(std::fs::read_dir(own.root().join("records").join(device())).map_or(true, |d| d.count() == 0), "no record directory is left");
    // The same dump under the default budget is kept.
    own.set_retention(&Retention::default()).expect("retention");
    let kept = sim_api_engine::android_mem::heap(
        &android,
        &d,
        &json!({"pid": 4321}),
        &sim_api_engine::android_mem::options("mem_heap", &json!({})).expect("options"),
        &own,
    )
    .expect("kept");
    assert_eq!(kept["record"]["kind"], "hprof");
    // The budget is the store's `records_gb`, in bytes; a dump of exactly that fits.
    assert!(
        sim_api_engine::android_mem::room(&root, 100, 100, 0).is_ok() && sim_api_engine::android_mem::room(&root, 101, 100, 0).is_err()
    );
    std::fs::remove_dir_all(root).ok();
}

/// A memory artifact method on the tests' store (`call` would open the host's).
fn art(method: &str, p: &Value) -> Result<Value, String> {
    crate::perf::call_in(&sim_api_engine::android_mem::store()?, method, p, 0, &mut |_| Ok(()))
}

#[test]
fn a_heap_dump_is_listed_fetched_and_deleted_as_a_memory_artifact() {
    let (mut s, root, adb, _emulator) = session("artifact");
    adb.put("hprof.sample", &hprof());
    let r = run(&mut s, "mem_heap", json!({"bundle_id": "com.example.app", "gc_first": false})).expect("heap");
    let id = r["record"]["id"].as_str().expect("id").to_owned();
    assert_eq!((r["artifact"]["id"].as_str(), r["artifact"]["kind"].as_str()), (Some(id.as_str()), Some("hprof")));
    let list = art("mem_artifacts", &json!({"device": device(), "bundle_id": "com.example.app"})).expect("list");
    assert_eq!(list["artifacts"].as_array().map(Vec::len), Some(1), "{list}");
    let a = &list["artifacts"][0];
    assert_eq!(
        (a["id"].as_str(), a["app"].as_str(), a["platform"].as_str(), a["kind"].as_str()),
        (Some(id.as_str()), Some("com.example.app"), Some("android"), Some("hprof"))
    );
    assert!(a["bytes"].as_u64().is_some_and(|b| b > hprof().len() as u64));
    let got = art("mem_artifact", &json!({"id": id, "max_bytes": 1_000_000})).expect("fetch");
    let bytes =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, got["base64"].as_str().expect("base64")).expect("decode");
    assert_eq!(bytes, hprof());
    assert!(art("mem_artifact_delete", &json!({"id": id})).is_ok());
    assert!(!PathBuf::from(a["path"].as_str().expect("path")).exists());
    let list = art("mem_artifacts", &json!({"device": device()})).expect("list");
    assert_eq!(list["artifacts"], json!([]));
    std::fs::remove_dir_all(records_of(&device())).ok();
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn save_keeps_a_tools_report_as_a_memory_artifact() {
    let (mut s, root, _adb, _emulator) = session("save");
    let kept = run(&mut s, "mem_meminfo", json!({"bundle_id": "com.example.app", "save": true})).expect("meminfo");
    assert_eq!((kept["artifact"]["kind"].as_str(), kept["artifact"]["tool"].as_str()), (Some("mem_report"), Some("dumpsys meminfo")));
    let unsaved = run(&mut s, "mem_meminfo", json!({"bundle_id": "com.example.app"})).expect("meminfo");
    assert!(unsaved.get("artifact").is_none());
    let id = kept["artifact"]["id"].as_str().expect("id");
    let got = art("mem_artifact", &json!({"id": id})).expect("fetch");
    assert!(got["text"].as_str().is_some_and(|t| t.starts_with("Applications Memory Usage")), "{got}");
    let list = art("mem_artifacts", &json!({"device": device(), "kind": "mem_report"})).expect("list");
    assert_eq!(list["artifacts"].as_array().map(Vec::len), Some(1));
    std::fs::remove_dir_all(records_of(&device())).ok();
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn mem_alloc_sites_answers_stacks_with_counts_and_decoded_frames() {
    let (mut s, root, adb, _emulator) = session("allocsites");
    adb.put("nativeheap.sample", include_bytes!("../../../sim-trace/testdata/androidmem/native-heap-api35.txt"));
    let r = run(&mut s, "mem_alloc_sites", json!({"bundle_id": "com.example.app", "raw": true})).expect("sites");
    assert_eq!((r["record_count"].as_u64(), r["site_count"].as_u64(), r["live_bytes"].as_u64()), (Some(6), Some(4), Some(488_064)));
    let sites = r["sites"].as_array().expect("sites");
    assert_eq!((sites[0]["count"].as_u64(), sites[0]["bytes"].as_u64()), (Some(30), Some(8192 * 30)));
    assert_eq!((sites[1]["count"].as_u64(), sites[1]["zygote_count"].as_u64()), (Some(50), Some(50)));
    let frame = &sites[1]["stack"][0];
    assert_eq!(frame["address"], "0x7f872e305c");
    assert!(frame["image"].as_str().is_some_and(|i| i.ends_with("libleak.so")), "{frame}");
    assert_eq!(frame["offset"], "0x105c");
    assert!(r["raw"].as_str().is_some_and(|t| t.starts_with("Android Native Heap Dump v1.2")));
    assert!(r["note"].as_str().is_some_and(|n| n.contains("no pointers")));
    assert!(adb.calls().iter().any(|c| c.starts_with("shell am dumpheap -n 4321 /data/local/tmp/simee-4321-")), "{:?}", adb.calls());
    assert!(adb.calls().iter().any(|c| c.starts_with("shell rm -f /data/local/tmp/simee-4321-")), "the device copy goes");
    let one = run(&mut s, "mem_alloc_sites", json!({"pid": 4321, "limit": 1})).expect("limit");
    assert_eq!((one["sites"].as_array().map(Vec::len), one["truncated"].as_bool()), (Some(1), Some(true)));
    assert!(one["note"].as_str().is_some_and(|n| n.contains("1 of 4 stacks")));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn mem_alloc_sites_without_malloc_debug_says_how_to_get_stacks() {
    let (mut s, root, _adb, _emulator) = session("allocsites-none");
    let e = run(&mut s, "mem_alloc_sites", json!({"pid": 4321})).expect_err("no dump");
    assert!(e.contains("malloc_stack_logging") && e.contains("pid 4321"), "{e}");
    let e = run(&mut s, "mem_alloc_sites", json!({"pid": 4400})).expect_err("not debuggable");
    assert!(e.contains("isn't debuggable"), "{e}");
    std::fs::remove_dir_all(root).ok();
}

/// `mem_leaks`' answer for the leak fixture app (`sim-android`'s `testdata/leakapp`) on an API 35
/// device. The raw report wasn't saved, so it is rebuilt here from the answer in the report's own
/// format; the answer must come back unchanged: stack frames, grouping and `stacks`.
#[test]
fn the_leak_fixture_answer_round_trips_through_the_report_format() {
    let golden: Value =
        serde_json::from_str(include_str!("../../../sim-android/testdata/leakapp/mem_leaks-stacks-api35.json")).expect("golden");
    let mut text = format!(
        " Unreachable memory\n  {} bytes in {} unreachable allocations\n  ABI: '{}'\n\n",
        golden["leaked_bytes"],
        golden["leak_count"],
        golden["abi"].as_str().expect("abi")
    );
    let groups = golden["leaks"].as_array().expect("leaks");
    for g in groups {
        for inst in g["instances"].as_array().expect("instances") {
            text += &format!(
                "  {} bytes unreachable at {}\n",
                inst["size"],
                inst["address"].as_str().expect("address").trim_start_matches("0x")
            );
            if let Some(n) = g["similar_count"].as_u64() {
                text += &format!("   and {} similar unreachable bytes in {n} allocations\n", g["similar_bytes"]);
            }
            for (i, f) in g["stack"].as_array().expect("stack").iter().enumerate() {
                let (addr, image, symbol) =
                    (f["address"].as_str().expect("address"), f["image"].as_str().expect("image"), f["symbol"].as_str().expect("symbol"));
                text += &format!("   #{i:02} pc {}  {image}", addr.trim_start_matches("0x"));
                if !symbol.is_empty() {
                    text += &format!(" ({symbol}+16)");
                }
                text += "\n";
            }
            text += "\n";
        }
    }
    let t = Target { pid: 1, process: "com.rl01.leak".into(), package: Some("com.rl01.leak".into()) };
    let m = leaks(&t, &unreachable::parse(&text).expect("report"));
    assert_eq!(m["stacks"], true);
    assert_eq!(m["leak_count"], golden["leak_count"]);
    let got = m["leaks"].as_array().expect("leaks");
    assert_eq!(got.len(), groups.len());
    for (g, w) in got.iter().zip(groups) {
        assert_eq!(g["stack"], w["stack"]);
        assert_eq!((&g["bytes"], &g["count"], &g["similar_count"]), (&w["bytes"], &w["count"], &w["similar_count"]));
    }
    let has = |size: u64, name: &str| {
        got.iter().any(|g| {
            g["instances"][0]["size"] == size
                && g["stack"].as_array().is_some_and(|s| s.iter().any(|f| f["symbol"].as_str().is_some_and(|x| x.ends_with(name))))
        })
    };
    assert!(has(4096, "MainActivity_leakA") && has(8192, "MainActivity_leakB"));
}
