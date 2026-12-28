use super::*;
use crate::dropbox;

fn dropbox_entry(tag: &str, time: &str, text: &str) -> Entry {
    let out = format!("========================================\n{time} {tag} (text, 1 bytes)\n{text}\n");
    dropbox::parse(&out).pop().expect("an entry")
}

fn failure(device: &str, entry: Entry) -> Failure {
    Failure { device: device.to_owned(), report: Report::Android(entry) }
}

fn java(tag: &str, time: &str, exception: &str, frames: &[&str]) -> Entry {
    let at: String = frames.iter().map(|f| format!("\tat {f}\n")).collect();
    dropbox_entry(tag, time, &format!("Process: com.example.app\nPID: 4242\nPackage: com.example.app v1 (1.0)\n\n{exception}\n{at}"))
}

const NPE: &str = "java.lang.NullPointerException: Attempt to invoke virtual method 'int java.util.List.size()' on a null object";

#[test]
fn same_crash_on_two_devices_with_different_addresses_is_one_group() {
    let a = java(
        "data_app_crash",
        "2026-11-29 10:15:42",
        NPE,
        &[
            "com.example.app.cart.CartViewModel.load(CartViewModel.kt:42)",
            "com.example.app.cart.CartViewModel.lambda$refresh$3(CartViewModel.kt:57)",
            "android.os.Handler.dispatchMessage(Handler.java:106)",
        ],
    );
    let b = java(
        "data_app_crash",
        "2026-11-29 11:00:01",
        "java.lang.NullPointerException: Attempt to invoke virtual method on com.example.Foo@1f2e3d4",
        &[
            "com.example.app.cart.CartViewModel.load(CartViewModel.kt:44)",
            "com.example.app.cart.CartViewModel.lambda$refresh$7(CartViewModel.kt:60)",
            "android.os.Handler.dispatchMessage(Handler.java:110)",
        ],
    );
    let groups = group(&[failure("emulator-5554", a), failure("emulator-5556", b)]);
    assert_eq!(groups.len(), 1);
    let g = &groups[0];
    assert_eq!(g.count, 2);
    assert_eq!(g.devices, ["emulator-5554", "emulator-5556"]);
    assert_eq!((g.first.as_str(), g.last.as_str()), ("2026-11-29 10:15:42", "2026-11-29 11:00:01"));
    assert_eq!(g.representative.device, "emulator-5556");
    assert_eq!(
        g.signature,
        "crash|java.lang.NullPointerException|com.example.app.cart.CartViewModel.load(CartViewModel.kt);com.example.app.cart.CartViewModel.lambda$refresh$N(CartViewModel.kt)"
    );
    assert_eq!(g.id.len(), 12);
}

#[test]
fn different_exception_types_are_two_groups() {
    let frames = ["com.example.app.Repo.get(Repo.kt:9)"];
    let a = java("data_app_crash", "2026-11-29 10:00:00", NPE, &frames);
    let b = java("data_app_crash", "2026-11-29 10:00:01", "java.lang.IllegalStateException: no", &frames);
    assert_eq!(group(&[failure("d1", a), failure("d1", b)]).len(), 2);
}

#[test]
fn the_four_mock_stacks_give_four_groups() {
    let stacks: [(&str, &[&str]); 4] = [
        ("java.lang.NullPointerException: x", &["com.example.app.home.HomeViewModel.load(HomeViewModel.kt:31)"]),
        ("java.lang.IllegalStateException: y", &["com.example.app.data.UserRepository.fetch(UserRepository.kt:88)"]),
        (
            "java.io.IOException: z",
            &["com.example.app.net.ApiClient.call(ApiClient.kt:120)", "okhttp3.internal.connection.RealCall.execute(RealCall.kt:5)"],
        ),
        ("java.lang.IndexOutOfBoundsException: Index: 3, Size: 2", &["com.example.app.list.ItemAdapter.bind(ItemAdapter.kt:17)"]),
    ];
    let failures: Vec<Failure> = stacks
        .iter()
        .enumerate()
        .map(|(i, (e, f))| failure("d", java("data_app_crash", &format!("2026-11-29 10:00:0{i}"), e, f)))
        .collect();
    let groups = group(&failures);
    assert_eq!(groups.len(), 4);
    assert!(groups.iter().all(|g| g.count == 1));
}

fn anr_text(subject: &str, main: &[&str]) -> String {
    let at: String = main.iter().map(|f| format!("  at {f}\n")).collect();
    format!(
        "Process: com.example.app\nPID: 4242\nSubject: {subject}\n\n----- pid 4242 at 2026-11-29 10:15:42 -----\nCmd line: com.example.app\n\n\"main\" prio=5 tid=1 Blocked\n  | group=\"main\" sCount=1\n{at}\n\"Binder:4242_1\" prio=5 tid=7 Native\n  at android.os.BinderProxy.transactNative(Native Method)\n"
    )
}

#[test]
fn anrs_group_by_main_thread_frames_not_subject() {
    let main = ["com.example.app.db.Store.query(Store.kt:12)", "android.os.Handler.handleCallback(Handler.java:938)"];
    let a = dropbox_entry("data_app_anr", "2026-11-29 10:00:00", &anr_text("Input dispatching timed out (window 0x1a2b)", &main));
    let b = dropbox_entry("data_app_anr", "2026-11-29 10:05:00", &anr_text("Input dispatching timed out (window 0x9f)", &main));
    let c = dropbox_entry("data_app_anr", "2026-11-29 10:06:00", &anr_text("same", &["com.example.app.net.Sync.wait(Sync.kt:3)"]));
    let groups = group(&[failure("d1", a), failure("d2", b), failure("d1", c)]);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].count, 2);
    assert!(groups[0].signature.starts_with("anr|main|com.example.app.db.Store.query(Store.kt)"));
}

fn tombstone_text(signal: &str, addr: &str, frames: &[&str]) -> String {
    let bt: String = frames.iter().enumerate().map(|(i, f)| format!("    #{i:02} pc {addr}  {f}\n")).collect();
    format!(
        "*** *** ***\npid: 4242, tid: 4250, name: RenderThread  >>> com.example.app <<<\nsignal {signal}\n\nbacktrace:\n{bt}\nmemory near x0:\n"
    )
}

#[test]
fn tombstones_group_by_signal_plus_frames() {
    let frames =
        ["/data/app/~~x==/com.example.app-y==/lib/arm64/libgame.so (Render::draw+120)", "/system/lib64/libc.so (abort+164) (BuildId: abc)"];
    let a = dropbox_entry(
        "SYSTEM_TOMBSTONE",
        "2026-11-29 10:00:00",
        &tombstone_text("11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x0", "000000000004a1b4", &frames),
    );
    let b = dropbox_entry(
        "SYSTEM_TOMBSTONE",
        "2026-11-29 10:01:00",
        &tombstone_text("11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x7ff0", "000000000005b2c8", &frames),
    );
    let c = dropbox_entry(
        "SYSTEM_TOMBSTONE",
        "2026-11-29 10:02:00",
        &tombstone_text("6 (SIGABRT), code -1 (SI_QUEUE), fault addr --------", "000000000004a1b4", &frames),
    );
    let groups = group(&[failure("d1", a), failure("d2", b), failure("d1", c)]);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].signature, "native|SIGSEGV/SEGV_MAPERR|libgame.so!Render::draw");
}

#[test]
fn an_unparsable_entry_still_groups_by_its_first_line() {
    let a = dropbox_entry("data_app_crash", "2026-11-29 10:00:00", "Process: x\n\nsomething odd 123 at 0xdeadbeef");
    let b = dropbox_entry("data_app_crash", "2026-11-29 10:01:00", "Process: x\n\nsomething odd 456 at 0xcafe");
    let groups = group(&[failure("d1", a), failure("d2", b)]);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].signature, "raw|something odd # at ADDR");
    assert_eq!(groups[0].count, 2);
}

fn ips(symbol: &str, offset: u64) -> String {
    format!(
        r#"{{"app_name":"Demo","timestamp":"2026-11-29 10:15:42.00 +0000"}}
{{"procName":"Demo","captureTime":"2026-11-29 10:15:42.1234 +0000","exception":{{"type":"EXC_BAD_ACCESS","signal":"SIGSEGV"}},"faultingThread":0,
"usedImages":[{{"name":"Demo","path":"/private/var/containers/Bundle/Demo.app/Demo"}},{{"name":"libsystem_kernel.dylib","path":"/usr/lib/system/libsystem_kernel.dylib"}}],
"threads":[{{"triggered":true,"frames":[{{"imageIndex":1,"imageOffset":{offset}}},{{"imageIndex":0,"symbol":"{symbol}","imageOffset":{offset}}}]}}]}}"#
    )
}

#[test]
fn ios_reports_group_by_exception_and_in_app_frames() {
    let a = Failure { device: "A".into(), report: Report::Ios(IosCrash::parse(&ips("closure #1 in ViewController.tap()", 4096))) };
    let b = Failure { device: "B".into(), report: Report::Ios(IosCrash::parse(&ips("closure #2 in ViewController.tap()", 8192))) };
    let groups = group(&[a, b]);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].signature, "ios|EXC_BAD_ACCESS/SIGSEGV|Demo!closure #N in ViewController.tap()");
    assert_eq!(groups[0].first, "2026-11-29 10:15:42");
}

/// Two apps killed while idle in a simulator: the same platform frames, whose images the report
/// writes under `/Volumes/VOLUME/*`. They were one group, "2x MobileSafari" (#4018).
#[test]
fn two_apps_with_only_platform_frames_are_two_groups() {
    let idle = |app: &str| {
        let text = format!(
            r#"{{"app_name":"{app}","timestamp":"2026-12-24 20:25:54.00 -0600"}}
{{"procName":"{app}","captureTime":"2026-12-24 20:25:36.8900 -0600","exception":{{"type":"EXC_CRASH","signal":"SIGSEGV"}},"faultingThread":0,
"usedImages":[{{"name":"libsystem_kernel.dylib","path":"/usr/lib/system/libsystem_kernel.dylib"}},{{"name":"CoreFoundation","path":"/Volumes/VOLUME/*/CoreFoundation.framework/CoreFoundation"}},{{"name":"{app}","path":"/Volumes/VOLUME/*/{app}.app/{app}"}}],
"threads":[{{"triggered":true,"frames":[{{"imageIndex":0,"symbol":"mach_msg2_trap"}},{{"imageIndex":1,"symbol":"__CFRunLoopRun"}}]}}]}}"#
        );
        Failure { device: "A".into(), report: Report::Ios(IosCrash::parse(&text)) }
    };
    let groups = group(&[idle("Maps"), idle("MobileSafari"), idle("Maps")]);
    let signatures: Vec<_> = groups.iter().map(|g| (g.count, g.signature.as_str())).collect();
    assert_eq!(
        signatures,
        [
            (2, "ios|EXC_CRASH/SIGSEGV|Maps;libsystem_kernel.dylib!mach_msg2_trap;CoreFoundation!__CFRunLoopRun"),
            (1, "ios|EXC_CRASH/SIGSEGV|MobileSafari;libsystem_kernel.dylib!mach_msg2_trap;CoreFoundation!__CFRunLoopRun"),
        ]
    );
    assert!(ios_platform("/Volumes/VOLUME/*/CoreFoundation.framework/CoreFoundation"));
    assert!(!ios_platform("/Volumes/VOLUME/*/Maps.app/Maps"), "a system app's own code is the app's");
}

#[test]
fn an_unreadable_ios_report_groups_by_its_first_line() {
    let c = Failure { device: "A".into(), report: Report::Ios(IosCrash::parse("Incident Identifier: 1234\nrest")) };
    assert_eq!(signature(&c.report), "raw|Incident Identifier: #");
}

fn native_group(frames: &[&str]) -> Vec<Group> {
    let a = dropbox_entry(
        "SYSTEM_TOMBSTONE",
        "2026-11-29 10:00:00",
        &tombstone_text("11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x0", "4a1b4", &frames[..1]),
    );
    let b = dropbox_entry(
        "SYSTEM_TOMBSTONE",
        "2026-11-29 10:01:00",
        &tombstone_text("11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x0", "4a1b4", &frames[1..]),
    );
    group(&[failure("d1", a), failure("d2", b)])
}

#[test]
fn tombstone_symbols_survive_a_trailing_build_id() {
    let lib = "/data/app/~~x==/com.example.app-y==/lib/arm64/libgame.so";
    let draw = format!("{lib} (Render::draw+120) (BuildId: 1a2b)");
    let load = format!("{lib} (Asset::load+44) (BuildId: 1a2b)");
    let groups = native_group(&[&draw, &load]);
    assert_eq!(groups.len(), 2);
    let sigs: Vec<&str> = groups.iter().map(|g| g.signature.as_str()).collect();
    assert!(sigs.contains(&"native|SIGSEGV/SEGV_MAPERR|libgame.so!Render::draw"));
    assert!(sigs.contains(&"native|SIGSEGV/SEGV_MAPERR|libgame.so!Asset::load"));
}

#[test]
fn an_offset_group_is_not_a_symbol() {
    let lib = "/data/app/~~x==/com.example.app-y==/base.apk!libgame.so";
    let frame = format!("{lib} (offset 0x2000) (Render::draw+8) (BuildId: 1a2b)");
    let e = dropbox_entry(
        "SYSTEM_TOMBSTONE",
        "2026-11-29 10:00:00",
        &tombstone_text("11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x0", "4a1b4", &[&frame]),
    );
    assert_eq!(signature(&Report::Android(e)), "native|SIGSEGV/SEGV_MAPERR|base.apk!libgame.so!Render::draw");
}

#[test]
fn r8_synthetic_lambda_indices_group_together() {
    let a =
        java("data_app_crash", "2026-11-29 10:00:00", NPE, &["com.example.app.Foo$$ExternalSyntheticLambda3.run(R8$$SyntheticClass:0)"]);
    let b =
        java("data_app_crash", "2026-11-29 10:00:01", NPE, &["com.example.app.Foo$$ExternalSyntheticLambda7.run(R8$$SyntheticClass:0)"]);
    assert_eq!(group(&[failure("d1", a), failure("d2", b)]).len(), 1);
}

fn mock(n: usize) -> Failure {
    let text = [
        include_str!("../../testdata/failure-group/mock-failure-group-1.txt"),
        include_str!("../../testdata/failure-group/mock-failure-group-2.txt"),
        include_str!("../../testdata/failure-group/mock-failure-group-3.txt"),
        include_str!("../../testdata/failure-group/mock-failure-group-4.txt"),
    ][n - 1];
    failure("Pixel 8", dropbox::parse(text).pop().expect("an entry"))
}

#[test]
fn the_four_mock_failure_group_fixtures_give_four_groups() {
    let failures: Vec<Failure> = (1..=4).map(mock).collect();
    let groups = group(&failures);
    assert_eq!(groups.len(), 4);
    let sig = |n: usize| signature(&failures[n - 1].report);
    assert_eq!(
        sig(1),
        "crash|java.lang.NullPointerException|com.example.app.LoginViewModel.validateUser(LoginViewModel.kt);com.example.app.LoginViewModel.onLoginClicked(LoginViewModel.kt);com.example.app.LoginFragment.onClick(LoginFragment.kt)"
    );
    assert_eq!(
        sig(2),
        "anr|main|com.example.app.data.UserDao.getAllUsers(UserDao.kt);com.example.app.HomeViewModel.loadUsers(HomeViewModel.kt);com.example.app.HomeFragment.onResume(HomeFragment.kt)"
    );
    assert_eq!(sig(3), "raw|tapOn failed: Element not found");
    assert_eq!(
        sig(4),
        "crash|java.lang.IndexOutOfBoundsException|com.example.app.MessageListAdapter.onBindViewHolder(MessageListAdapter.kt)"
    );
}
