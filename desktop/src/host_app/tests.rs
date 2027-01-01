use std::sync::MutexGuard;
use std::time::{Duration, Instant};

use rune::{Env, Key, KeyEvent, Runtime};

use super::*;
use crate::registry::testing::{info, press, settle};

/// What the stand-in API was asked and what it says, across the job threads; one test at a time.
#[derive(Default)]
struct Api {
    calls: Vec<(String, Value)>,
    /// A method's answers in order, the last one kept. A dry run's are under `method?`.
    answers: BTreeMap<String, Vec<Result<Value, String>>>,
    /// Methods that wait until they are canceled.
    held: Vec<String>,
}

static API: Mutex<Option<Api>> = Mutex::new(None);
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn api<R>(f: impl FnOnce(&mut Api) -> R) -> R {
    f(API.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_default())
}

fn fake(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let key = if p["dry_run"] == true { format!("{method}?") } else { method.to_owned() };
    let held = api(|a| {
        a.calls.push((method.to_owned(), p.clone()));
        a.held.contains(&key)
    });
    if held {
        sim_api::call_progress("system-image: 640 MB of 1.6 GB");
        let from = Instant::now();
        while !sim_api::call_canceled() {
            assert!(from.elapsed() < Duration::from_secs(20), "{key} is canceled");
            std::thread::sleep(Duration::from_millis(2));
        }
        return Err("canceled".into());
    }
    api(|a| {
        let Some(all) = a.answers.get_mut(&key) else { return Ok(Value::Null) };
        if all.len() > 1 { all.remove(0) } else { all[0].clone() }
    })
}

/// The window on `scene` with the stand-in API, polled as the app is.
fn window(scene: fn(&mut State)) -> (Runtime<State>, MutexGuard<'static, ()>) {
    let guard = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    api(|a| *a = Api::default());
    let mut s = crate::init();
    scene(&mut s);
    s.api = fake;
    let mut rt = Runtime::new(s, crate::view::view, (1240.0, 970.0), Env::new(true, 2.0));
    rt.poll = Some(crate::poll);
    rt.on_key = Some(crate::on_key);
    settle(&mut rt);
    (rt, guard)
}

fn says(key: &str, answers: Vec<Result<Value, String>>) {
    api(|a| a.answers.insert(key.to_owned(), answers));
}

fn calls(method: &str) -> Vec<Value> {
    api(|a| a.calls.iter().filter(|(m, _)| m == method).map(|(_, p)| p.clone()).collect())
}

/// Frames until `done`.
fn until(rt: &mut Runtime<State>, what: &str, done: impl Fn(&Runtime<State>) -> bool) {
    let from = Instant::now();
    while !done(rt) {
        assert!(from.elapsed() < Duration::from_secs(10), "{what}");
        std::thread::sleep(Duration::from_millis(2));
        rt.frame(1.0 / 60.0);
    }
    settle(rt);
}

fn shown(key: &'static str) -> impl Fn(&Runtime<State>) -> bool {
    move |rt| info(rt, key).is_some()
}

fn words(rt: &Runtime<State>, key: &str) -> String {
    info(rt, key).unwrap_or_else(|| panic!("{key} is on screen")).text.unwrap_or_default()
}

fn on_screen(rt: &Runtime<State>, needle: &str) -> bool {
    rt.elements().iter().any(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains(needle)))
}

fn focused(rt: &Runtime<State>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused && !e.exiting).and_then(|e| e.key)
}

fn escape(rt: &mut Runtime<State>) {
    rt.key(KeyEvent::from(Key::Escape));
    settle(rt);
}

fn open_why(rt: &Runtime<State>) -> Option<String> {
    why(&rt.state, rt.state.selected_info().expect("a device"))
}

/// A screen's PNG as `host_app` sends it, with the demo run around it.
fn run_answer() -> Value {
    let png = sim_core::frame::encode_rgba(2, 1, &[255; 8]).expect("png");
    let mut v = demo_run();
    v["steps"][1]["screenshot"] = json!({"png": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png)});
    v
}

// ----- the answers as data ------------------------------------------------------------------------

#[test]
fn support_says_yes_no_or_that_the_check_failed() {
    let yes = |v| Support::parse(Ok(v));
    assert_eq!(yes(json!({"supported": true, "data": {"supported": true}})), Support::Yes { no_data: None });
    let Support::Yes { no_data: Some(_) } = yes(json!({"supported": true})) else { panic!("no data unless the API says so") };
    assert_eq!(yes(json!({"supported": false, "reason": "an Intel Mac"})), Support::No("an Intel Mac".into()));
    assert_eq!(Support::parse(Err("offline".into())), Support::Failed("offline".into()));
    assert!(matches!(yes(json!({})), Support::Failed(_)), "an answer without it is no yes");
}

#[test]
fn the_button_counts_what_a_yes_gets() {
    let setup = |needs: Value| Setup {
        app: demo_app(),
        with_data: false,
        items: Needs::parse(&needs).items,
        accepted: false,
        note: None,
        hidden: false,
    };
    let some = setup(demo_needs("would_install", "needs_license", "missing"));
    assert_eq!(some.to_get(), (3, Some(human_bytes(48_000_000 + 1_610_000_000 + 31_000_000))), "the compiler is the person's to install");
    assert!(some.button().starts_with("Get 3 Components ("), "{}", some.button());
    assert!(some.why().is_some(), "the license isn't accepted");
    assert!(Setup { accepted: true, ..some.clone() }.why().is_none());
    assert_eq!(some.licenses().len(), 1);

    let mut needs = demo_needs("have", "have", "missing");
    needs["items"][3]["status"] = json!("refused");
    let left = setup(needs);
    assert_eq!((left.button().as_str(), left.why()), ("Check Again", None), "nothing a yes gets");
    assert!(left.licenses().is_empty(), "the license of what is here isn't asked for");
}

#[test]
fn a_run_reads_its_screen_its_stand_ins_and_why_it_stopped() {
    let run = Run::parse(App { bundle_id: None, ..demo_app() }, false, &demo_run(), None);
    assert_eq!(run.app.bundle_id.as_deref(), Some(DEMO_APP), "the app it turned out to be");
    assert_eq!(run.path.as_deref(), Some("/cache/host-app/playground"));
    assert_eq!(run.elements.len(), 6, "an element with nothing to read is left out");
    assert_eq!(run.stood_in.len(), 2, "the start's and the steps'");
    assert_eq!(run.stopped, None);
    let bad = json!({"status": "step_failed", "ok": false, "steps": [{"ok": false, "error": "nothing says Hi"}]});
    assert_eq!(Run::parse(demo_app(), false, &bad, None).stopped.as_deref(), Some("nothing says Hi"));
    let bare = json!({"status": "timeout", "steps": []});
    assert_eq!(Run::parse(demo_app(), false, &bare, None).stopped.as_deref(), Some("The run ended with timeout"));
}

// ----- whether it can open ------------------------------------------------------------------------

/// The app in front is asked about once, and again when another comes to the front; a late answer
/// for the app before changes nothing.
#[test]
fn the_app_in_front_is_asked_about_once_per_app() {
    let (mut rt, _g) = window(ready_scene);
    let s = &mut rt.state;
    s.offline = false;
    s.host_app.support.clear();
    watch(s);
    assert!(s.host_app.support.is_empty(), "nothing until the foreground was read");
    s.foreground.header.started(0);
    says("host_app?", vec![Ok(json!({"supported": true}))]);
    watch(s);
    watch(s);
    assert_eq!(s.host_app.support("pixel_9"), Some(&Support::Checking));
    let from = Instant::now();
    while calls("host_app").is_empty() {
        assert!(from.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(calls("host_app"), [json!({"from_device": "pixel_9", "bundle_id": DEMO_APP, "dry_run": true})]);

    s.foreground.header.apply(Ok(json!({"bundle_id": "com.android.launcher3"})));
    watch(s);
    land(s, Landed::Support { device: "pixel_9".into(), app: Some(DEMO_APP.into()), answer: Ok(json!({"supported": true})) });
    assert_eq!(s.host_app.support("pixel_9"), Some(&Support::Checking), "the app before's answer isn't this one's");
    let no = json!({"supported": false, "reason": "the launcher is in front"});
    land(s, Landed::Support { device: "pixel_9".into(), app: Some("com.android.launcher3".into()), answer: Ok(no) });
    assert_eq!(s.host_app.support("pixel_9"), Some(&Support::No("the launcher is in front".into())));
    s.offline = true;
}

/// An unsupported host and the launcher in front: the action shows, dimmed, with the API's words,
/// in the header, the device menu and the menu bar; a press does nothing.
#[test]
fn what_cannot_open_is_dimmed_with_the_reason_and_never_hidden() {
    for (scene, reason) in [(unsupported_scene as fn(&mut State), "Intel Mac"), (launcher_scene, "the device's launcher")] {
        let (mut rt, _g) = window(scene);
        assert!(info(&rt, "host-app-open").is_some(), "shown");
        assert!(open_why(&rt).is_some_and(|w| w.contains(reason)));
        let d = rt.state.selected_info().cloned().expect("device");
        let entries = crate::device_menu::entries(&d, crate::device_menu::Facts::of(&rt.state, &d.udid));
        let item = crate::device_menu::items(&entries).into_iter().find(|i| i.label == OPEN).expect("in the menu").clone();
        assert!(item.why.is_some_and(|w| w.contains(reason)));
        // Native items, as macOS installs them: no shortcut is no key equivalent.
        assert!(menu(&rt.state).iter().all(|(e, _)| e.item().key_equivalent_shortcut().is_none() && e.item().title() == e.title));
        let [(_, open), (_, send)] = menu(&rt.state);
        assert!(open.is_some_and(|w| w.contains(reason)));
        assert!(send.is_some(), "nothing to send yet");
        press(&mut rt, "host-app-open");
        assert!(calls("host_app_setup").is_empty() && rt.state.host_app.sheet.is_none());
    }
}

/// The app and its button take room from the toolbar's buttons, not from the device's name and the
/// chevron of its menu.
#[test]
fn the_device_keeps_its_name_beside_the_app() {
    let (rt, _g) = window(ready_scene);
    let end = |key: &str| info(&rt, key).map(|e| (e.rect[0], e.rect[0] + e.rect[2])).unwrap_or_else(|| panic!("{key}"));
    let (name, chevron, app) = (end("device-title"), end(crate::device_menu::CHEVRON_KEY), end("device-header"));
    assert!(name.1 - name.0 >= 35.0, "the whole of pixel_9 shows: {name:?}");
    assert!(chevron.1 <= app.0, "the chevron ends before the app: {chevron:?} {app:?}");
    assert!(app.1 <= end("host-app-open").0, "the button is after the app");
}

#[test]
fn a_shut_down_device_says_to_boot_it() {
    let (rt, _g) = window(ready_scene);
    let d = rt.state.devices.iter().find(|d| d.udid == "pixel_fold").cloned().expect("pixel_fold");
    assert!(why(&rt.state, &d).is_some_and(|w| w.starts_with("Boot ")));
}

// ----- opening ------------------------------------------------------------------------------------

/// Everything is there: one press opens the app and its result shows; no license, no data and no
/// sandbox setting is sent.
#[test]
fn ready_opens_with_one_press_and_shows_the_result() {
    let (mut rt, _g) = window(ready_scene);
    says("host_app_setup?", vec![Ok(json!({"supported": true, "ready": true, "items": []}))]);
    says("host_app", vec![Ok(run_answer())]);
    press(&mut rt, "host-app-open");
    until(&mut rt, "the result shows", shown("host-app-picture"));
    assert_eq!(calls("host_app_setup"), [json!({"platform": "android", "dry_run": true})]);
    assert_eq!(calls("host_app"), [json!({"from_device": "pixel_9", "bundle_id": DEMO_APP, "steps": STEPS})]);
    assert_eq!(words(&rt, "host-app-count"), "6 elements");
    assert!(on_screen(&rt, "Animations"));
    // The stand-ins are one click away.
    assert!(!on_screen(&rt, "the clipboard"));
    press(&mut rt, "host-app-stand-ins");
    assert!(on_screen(&rt, "the clipboard"));
    assert!(!rt.state.jobs.any() && !rt.state.host_app.busy());
    press(&mut rt, "host-app-done");
    assert!(info(&rt, "host-app-sheet").is_none());
    assert!(send_why(&rt.state).is_none(), "the run can still be sent");
}

/// "With its data" is off at first; on, Run Again asks for it.
#[test]
fn run_again_takes_the_data_only_when_asked() {
    let (mut rt, _g) = window(result_scene);
    says("host_app_setup?", vec![Ok(json!({"supported": true, "ready": true}))]);
    says("host_app", vec![Ok(run_answer())]);
    press(&mut rt, "host-app-data");
    press(&mut rt, "host-app-again");
    until(&mut rt, "it ran again", |rt| info(rt, "host-app-picture").is_some() && !calls("host_app").is_empty());
    assert_eq!(calls("host_app")[0]["include"], json!(["binary", "data"]));
}

#[test]
fn data_that_cannot_move_is_dimmed_with_the_reason() {
    let (mut rt, _g) = window(result_scene);
    let no = json!({"supported": true, "data": {"supported": false, "reason": "a release app on an image without root"}});
    let asked = Asked { app: Some(DEMO_APP.into()), support: Support::parse(Ok(no)) };
    rt.update(move |s, _| {
        s.host_app.support.insert("pixel_9".into(), asked);
    });
    settle(&mut rt);
    assert!(on_screen(&rt, "an image without root"));
    press(&mut rt, "host-app-data");
    assert!(rt.state.host_app.last.as_ref().is_some_and(|r| !r.with_data));
}

// ----- what's missing -----------------------------------------------------------------------------

/// Missing components: the sheet lists them, a yes gets them, and the app opens.
#[test]
fn missing_components_are_listed_then_fetched_then_the_app_opens() {
    let (mut rt, _g) = window(ready_scene);
    says("host_app_setup?", vec![Ok(demo_needs("would_install", "needs_confirmation", "have"))]);
    says("host_app_setup", vec![Ok(demo_needs("installed", "installed", "have"))]);
    says("host_app", vec![Ok(run_answer())]);
    press(&mut rt, "host-app-open");
    until(&mut rt, "the sheet shows", shown("host-app-get"));
    for i in 0..4 {
        assert!(info(&rt, &format!("host-app-item-{i}")).is_some(), "item {i}");
    }
    assert!(on_screen(&rt, "Without it: no OpenGL"));
    assert!(info(&rt, "host-app-accept-checkbox").is_none(), "no license is waiting");
    assert!(calls("host_app").is_empty() && calls("host_app_setup").len() == 1, "nothing is fetched before the yes");
    press(&mut rt, "host-app-get");
    until(&mut rt, "the app opened", shown("host-app-picture"));
    assert_eq!(calls("host_app_setup")[1], json!({"platform": "android", "confirm": true}), "no license is claimed accepted");
}

/// A license that isn't accepted holds the button; its text is linked; a tick passes it on.
#[test]
fn the_license_is_accepted_by_the_person_or_not_at_all() {
    let (mut rt, _g) = window(license_scene);
    says("host_app_setup", vec![Ok(demo_needs("installed", "needs_license", "have"))]);
    assert!(rt.state.host_app.sheet.as_ref().is_some_and(|s| matches!(s, Sheet::Setup(s) if !s.accepted)), "unticked at first");
    assert!(words(&rt, "host-app-license-0").contains("Android SDK License"));
    press(&mut rt, "host-app-get");
    assert!(calls("host_app_setup").is_empty(), "nothing without the tick");
    press(&mut rt, "host-app-accept-checkbox");
    press(&mut rt, "host-app-get");
    until(&mut rt, "the answer is in", |rt| !rt.state.host_app.busy());
    assert_eq!(calls("host_app_setup"), [json!({"platform": "android", "confirm": true, "accept_android_sdk_license": true})]);
    // Still missing: the sheet says so, and the tick isn't kept for the next try.
    assert!(words(&rt, "host-app-note").contains("still missing"));
    let Some(Sheet::Setup(setup)) = &rt.state.host_app.sheet else { panic!("the sheet stays") };
    assert!(!setup.accepted);
}

/// A dry run says `would_install` with the license flagged beside it: the sheet asks at once, not
/// after a first try was refused. One accepted before isn't asked for again.
#[test]
fn a_dry_run_flags_the_license_to_accept() {
    let (mut rt, _g) = window(ready_scene);
    let mut needs = demo_needs("would_install", "would_install", "have");
    needs["items"][1]["needs_license"] = json!(true);
    says("host_app_setup?", vec![Ok(needs.clone())]);
    press(&mut rt, "host-app-open");
    until(&mut rt, "the sheet shows", shown("host-app-accept-checkbox"));
    press(&mut rt, "host-app-get");
    assert_eq!(calls("host_app_setup").len(), 1, "only the dry run: nothing is got without the tick");
    needs["items"][1]["needs_license"] = json!(false);
    assert!(Needs::parse(&needs).items.iter().all(|i| !i.needs_license), "accepted before");
}

/// What only the person can do: nothing to fetch, so the button looks again.
#[test]
fn a_missing_compiler_says_the_command_and_checks_again() {
    let (mut rt, _g) = window(compiler_scene);
    assert!(on_screen(&rt, "xcode-select --install"));
    assert!(on_screen(&rt, "Check Again"));
    says("host_app_setup?", vec![Ok(demo_needs("have", "have", "have"))]);
    says("host_app", vec![Ok(run_answer())]);
    press(&mut rt, "host-app-get");
    until(&mut rt, "the app opened", shown("host-app-picture"));
}

/// The sheet says each component's progress; Hide keeps the job going under the stage; Cancel
/// stops it and the sheet comes back.
#[test]
fn a_download_shows_progress_hides_and_cancels() {
    let (mut rt, _g) = window(missing_scene);
    api(|a| a.held.push("host_app_setup".into()));
    press(&mut rt, "host-app-get");
    until(&mut rt, "the image's row has its step", |rt| words(rt, "host-app-item-1-says") == "640 MB of 1.6 GB");
    assert_eq!(rt.state.jobs.label(crate::jobs::HOST_APP), Some(GETTING), "it is a job");
    assert!(info(&rt, "host-app-strip").is_none(), "the sheet shows it");
    press(&mut rt, "host-app-hide");
    assert!(info(&rt, "host-app-sheet").is_none() && info(&rt, "host-app-strip").is_some());
    assert!(rt.state.jobs.any(), "it goes on");
    press(&mut rt, "host-app-cancel");
    until(&mut rt, "it stopped", |rt| !rt.state.host_app.busy() && !rt.state.jobs.any());
    assert!(words(&rt, "host-app-note").contains("Canceled"));
    assert!(calls("host_app").is_empty(), "the app isn't opened");
    escape(&mut rt);
    assert!(info(&rt, "host-app-sheet").is_none());
}

/// A job's answer that is in before the job is done waits for it: the job that follows needs its
/// place.
#[test]
fn an_answer_waits_until_its_job_is_done() {
    let (mut rt, _g) = window(missing_scene);
    api(|a| a.held.push("host_app_setup".into()));
    press(&mut rt, "host-app-get");
    until(&mut rt, "it runs", |rt| rt.state.jobs.any());
    let early = Landed::Got { app: demo_app(), with_data: false, answer: Ok(demo_needs("installed", "installed", "have")) };
    HostApp::post(&rt.state.host_app.inbox, early);
    settle(&mut rt);
    assert!(rt.state.host_app.running.is_some() && calls("host_app").is_empty(), "not applied yet");
    rt.state.host_app.inbox.lock().unwrap_or_else(PoisonError::into_inner).clear();
    cancel(&mut rt.state);
    until(&mut rt, "it stopped", |rt| !rt.state.jobs.any() && !rt.state.host_app.busy());
}

// ----- failures and cancel ------------------------------------------------------------------------

/// A copy that fails says why, and Try Again starts over.
#[test]
fn a_failed_copy_says_why_and_can_be_tried_again() {
    let (mut rt, _g) = window(ready_scene);
    says("host_app_setup?", vec![Ok(json!({"supported": true, "ready": true}))]);
    says("host_app", vec![Err("the copy stopped: the device went offline".into()), Ok(run_answer())]);
    press(&mut rt, "host-app-open");
    until(&mut rt, "the failure shows", shown("host-app-retry"));
    assert!(words(&rt, "host-app-note").contains("the device went offline"));
    assert!(words(&rt, "host-app-title").starts_with("Playground didn't open"));
    press(&mut rt, "host-app-retry");
    until(&mut rt, "the app opened", shown("host-app-picture"));
}

#[test]
fn opening_can_be_canceled_from_the_strip() {
    let (mut rt, _g) = window(ready_scene);
    says("host_app_setup?", vec![Ok(json!({"supported": true, "ready": true}))]);
    api(|a| a.held.push("host_app".into()));
    press(&mut rt, "host-app-open");
    until(&mut rt, "the strip shows", shown("host-app-strip"));
    assert!(open_why(&rt).is_some_and(|w| w.contains("Opening Playground")), "one move at a time");
    press(&mut rt, "host-app-cancel");
    until(&mut rt, "it stopped", |rt| !rt.state.host_app.busy() && !rt.state.jobs.any());
    assert!(rt.state.host_app.sheet.is_none(), "a cancel is no failure");
    assert_eq!(rt.state.status.as_deref(), Some("Canceled opening Playground"));
}

/// A host the setup refuses, though the app's check let it through: said, nothing fetched.
#[test]
fn an_unsupported_setup_says_why_and_fetches_nothing() {
    let (mut rt, _g) = window(ready_scene);
    says("host_app_setup?", vec![Ok(json!({"supported": false, "reason": "the sandbox needs Linux 6.2"}))]);
    press(&mut rt, "host-app-open");
    until(&mut rt, "the reason shows", shown("host-app-note"));
    assert!(words(&rt, "host-app-note").contains("Linux 6.2"));
    assert!(calls("host_app").is_empty() && calls("host_app_setup").len() == 1);
}

// ----- to a device --------------------------------------------------------------------------------

/// The picker has the API's devices, shut-down ones included, those that can't take the app dimmed
/// with the reason; a pick sends the run's copy there as that device's job.
#[test]
fn send_to_device_lists_the_devices_and_sends_the_copy() {
    let (mut rt, _g) = window(result_scene);
    says("host_app_push?", vec![Ok(demo_targets())]);
    says("host_app_push", vec![Ok(json!({"device": "pixel_fold", "booted": true, "installed": true, "launched": true}))]);
    press(&mut rt, "host-app-send");
    until(&mut rt, "the devices show", shown("host-app-devices"));
    assert!(on_screen(&rt, "this device has Android 14"));
    press(&mut rt, "host-app-device-wear_round");
    assert_eq!(calls("host_app_push").len(), 1, "a refused device sends nothing");
    press(&mut rt, "host-app-device-pixel_fold");
    until(&mut rt, "it was sent", |rt| !rt.state.host_app.busy());
    let path = "/cache/host-app/playground";
    assert_eq!(calls("host_app_push"), [json!({"app": path, "dry_run": true}), json!({"app": path, "device": "pixel_fold"})]);
    assert!(rt.state.status.as_deref().is_some_and(|m| m.starts_with("Playground is open on")), "{:?}", rt.state.status);
    assert!(rt.state.host_app.sheet.is_none());
}

/// The launcher's reason names up to 30 apps: a tooltip keeps what to do and drops the list's end.
#[test]
fn a_long_reason_is_cut_after_a_word() {
    assert_eq!(brief("short"), "short");
    let (rt, _g) = window(launcher_scene);
    let why = open_why(&rt).expect("a reason");
    assert!(why.contains("open an app on the device") && why.ends_with('…'), "{why}");
    assert!(why.chars().count() <= REASON_MAX + 1, "{why}");
    assert!(brief(&"é".repeat(300)).starts_with('é'), "cut between characters");
}

/// Running devices come before shut-down ones, and those that can't take the app last, whatever
/// the API's order.
#[test]
fn the_picker_lists_running_devices_first() {
    let (mut rt, _g) = window(result_scene);
    let d = |id: &str, state: &str, can: bool| json!({"device": id, "name": id, "state": state, "supported": can, "reason": "no"});
    let all = [d("off", "Shutdown", true), d("no", "Booted", false), d("on", "Booted", true), d("off2", "Shutdown", true)];
    says("host_app_push?", vec![Ok(json!({"devices": all}))]);
    press(&mut rt, "host-app-send");
    until(&mut rt, "the devices show", shown("host-app-devices"));
    let y = |id: &str| info(&rt, &format!("host-app-device-{id}")).expect("a row").rect[1];
    assert!(y("on") < y("off") && y("off") < y("off2") && y("off2") < y("no"));
}

#[test]
fn a_refused_send_says_why_and_deletes_nothing() {
    let (mut rt, _g) = window(devices_scene);
    says("host_app_push", vec![Err("pixel_9 has the app with another signature".into())]);
    press(&mut rt, "host-app-device-pixel_9");
    until(&mut rt, "the reason shows", shown("host-app-retry"));
    assert!(words(&rt, "host-app-note").contains("another signature"));
    assert!(api(|a| a.calls.iter().all(|(m, _)| m != "uninstall")));
}

/// The run's copy lives in a cache with a size limit: when it is gone, the error shows, and Run
/// Again copies the app from its device again.
#[test]
fn a_copy_that_is_gone_says_so_and_can_be_made_again() {
    for at in ["host_app_push?", "host_app_push"] {
        let (mut rt, _g) = window(if at.ends_with('?') { result_scene } else { devices_scene });
        says(at, vec![Err("the copy is no longer in the cache".into())]);
        says("host_app_setup?", vec![Ok(json!({"supported": true, "ready": true}))]);
        says("host_app", vec![Ok(run_answer())]);
        press(&mut rt, if at.ends_with('?') { "host-app-send" } else { "host-app-device-pixel_9" });
        until(&mut rt, "Run Again shows", |rt| on_screen(rt, "no longer in the cache"));
        press(&mut rt, "host-app-again");
        until(&mut rt, "the app opened again", shown("host-app-picture"));
        assert_eq!(calls("host_app").len(), 1);
    }
}

/// The sheet's line about the step wraps instead of running under Cancel.
#[test]
fn a_long_step_stays_clear_of_cancel() {
    let (rt, _g) = window(getting_scene);
    let (line, cancel) = (info(&rt, "host-app-progress-text").expect("line"), info(&rt, "host-app-cancel").expect("cancel"));
    assert!(line.rect[0] + line.rect[2] <= cancel.rect[0], "{:?} {:?}", line.rect, cancel.rect);
}

/// A copy's progress counts bytes, which are read as sizes; other steps are counted.
#[test]
fn a_copy_is_counted_in_sizes() {
    let at = |phase: &str, total| count(&Progress { phase: phase.into(), done: 1, total, message: String::new() });
    assert_eq!(at("push", Some(3)), " (1 of 3)");
    assert_eq!(at("waiting", None), "");
    let (rt, _g) = window(opening_scene);
    let line = words(&rt, "host-app-strip-text");
    assert!(line.contains(&format!("{} of {}", human_bytes(12_000_000), human_bytes(41_000_000))), "{line}");
}

/// What is made on this computer, or waits for the rest, is no download and isn't called missing.
#[test]
fn what_is_made_here_is_not_counted_as_a_download() {
    let of = |status: &str| {
        let v = json!({"supported": true, "ready": false, "items": [{"id": "boot-image", "name": "Boot image", "status": status}]});
        Needs::parse(&v).items.remove(0)
    };
    for status in ["made", "would_make", "waits", "skipped", "needs_action"] {
        let item = of(status);
        assert!(!item.gettable() && item.says() != "Missing", "{status}: {}", item.says());
    }
    assert!(of("made").here());
    for status in ["canceled", "failed", "would_install", "needs_confirmation", "needs_license"] {
        assert!(of(status).gettable(), "{status} is got by asking again");
    }
}

/// An iOS runtime: its size is the most it can be, and its steps begin with its build.
#[test]
fn an_ios_runtime_has_a_size_at_most_and_steps_by_build() {
    let needs = Needs::parse(&json!({"supported": true, "ready": false, "items": [
        {"id": "ios-runtime", "name": "iOS 26.5", "status": "needs_confirmation", "archive_bytes_at_most": 8_000_000_000_u64}]}));
    let item = &needs.items[0];
    assert!(item.gettable() && item.says().contains("up to "), "{}", item.says());
    assert_eq!(item.step("ios:23F79: 2 GB of 8 GB").as_deref(), Some("2 GB of 8 GB"));
    assert_eq!(item.step("checking the disk"), None);
}

// ----- keyboard and names -------------------------------------------------------------------------

/// Every control of every sheet has a name and takes focus from the keyboard.
#[test]
fn every_control_has_a_name_and_takes_focus() {
    for (name, scene) in SCENES {
        let (mut rt, _g) = window(*scene);
        let controls: Vec<(String, Option<String>)> = rt
            .elements()
            .into_iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("host-app")) && !e.exiting)
            .filter(|e| ["button", "switch", "checkbox", "link"].contains(&e.role))
            .map(|e| (e.key.unwrap_or_default(), e.label))
            .collect();
        assert!(!controls.is_empty(), "{name} has controls");
        for (key, label) in &controls {
            assert!(label.as_ref().is_some_and(|l| !l.is_empty()), "{name}: {key} has a name");
        }
        if rt.state.host_app.sheet.is_none() {
            continue;
        }
        let mut reached = std::collections::BTreeSet::new();
        for _ in 0..controls.len() + 4 {
            reached.extend(focused(&rt));
            rt.key(KeyEvent::from(Key::Tab));
            rt.frame(1.0 / 60.0);
        }
        for key in ["host-app-close", "host-app-done", "host-app-hide", "host-app-data", "host-app-send", "host-app-device-pixel_9"] {
            // A dimmed one takes no focus: a run that says no copy can't be sent.
            let there = info(&rt, key).is_some() && !(key == "host-app-send" && send_why(&rt.state).is_some());
            assert!(!there || reached.contains(key), "{name}: Tab reaches {key}, not only {reached:?}");
        }
    }
}
