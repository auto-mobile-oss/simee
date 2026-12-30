//! `simee observe` and `simee watch` (#2121): the device's whole UI in the observe/watch wire format
//! v1 (docs/observe.md), as JSON lines. `observe` prints one observe frame; `watch` prints the frame
//! the feed starts from and then each diff (or, after a reset, the whole frame again) as it comes,
//! from the `watch` method's cursor long poll, until the feed ends, `--count` frames are out, or
//! Ctrl+C. `observe-stop` (#2173) stops the device's reader and gives UiAutomation back (on iOS,
//! the helper, which puts back automation mode an observe or watch turned on, #2180, #2228).
//! `act`, `global-action` and `hit-test` (#2115) act on a node by its window and key, run a global
//! action, and find the node at a pixel, through the same reader. `keyboard` and `ime-action`
//! (#2436) read or hide the software keyboard and perform the focused field's editor action.

use std::io::Write;

use anyhow::{Context as _, Result, bail};
use base64::Engine as _;
use serde_json::{Value, json};

/// `simee observe`'s arguments.
#[derive(clap::Args)]
pub struct ObserveArgs {
    /// A UDID, AVD name, adb serial or `booted`.
    #[arg(default_value = "booted")]
    pub device: String,
    /// iOS: left out, the call turns the device's automation mode on (device-wide; without it iOS
    /// answers no windows) and puts it back as it was when the reader stops: as the call ends here,
    /// or, when the call goes to a running `simee serve`, at `simee observe-stop` or the server's
    /// end. If simee and its in-device helper are both killed, the next observe or watch puts it
    /// back. `assert` fails where another simee process holds it instead of reading as it is; `off`
    /// (`report`) never sets it. Every frame says `automation`.
    #[arg(long, value_parser = ["assert", "off", "report"])]
    pub automation: Option<String>,
    /// Which path reads it: `native` (simee's resident reader) or `auto`, which is the same;
    /// `stock` is answered `unsupported` (no stock tool reads this).
    #[arg(long, value_parser = ["auto", "native", "stock"])]
    pub backend: Option<String>,
    /// `raw` (the default) is the frame as the reader read it; `automobile` is AutoMobile's tree:
    /// pruned, windows bottom first, node keys kept; of one display and occlusion-marked on Android,
    /// of the app in front with AutoMobile's attributes in `$` on iOS (docs/observe.md "AutoMobile's
    /// view").
    #[arg(long, value_parser = ["raw", "automobile"])]
    pub view: Option<String>,
    /// Android: the display to read, an id from `displays`, `active` (AutoMobile's target display)
    /// or `all` (every display, the default): the windows AutoMobile's capture reads for it
    /// (docs/observe.md "One display"). With `--view automobile` it is that tree's display
    /// (`active` by default; `all` adds every other display's frame in `other_displays`, and goes
    /// without `--focus`, `--region` and `--overview`).
    #[arg(long, value_parser = display_arg)]
    pub display: Option<Display>,
    /// Android: when the reader couldn't read a window, merge the nodes of a `uiautomator dump`
    /// into it, coordinate-only (reads a dump, 1 to 2 s more, only when the frame is short).
    #[arg(long)]
    pub supplement: bool,
    /// Android: how long a stock read's `uiautomator dump` may take, all its tries together (at most
    /// 90000). uiautomator waits for a still screen: without this, a moving one fails after about 34 s.
    #[arg(long, value_name = "MS")]
    pub stock_timeout_ms: Option<u64>,
    /// Only one element and what is below it: its text, or a selector as JSON; `app` is the app in
    /// front, without the status bar, the keyboard and system windows.
    #[arg(long, value_parser = focus_arg)]
    pub focus: Option<Value>,
    /// Only what touches this part of the screen: X,Y,WIDTH,HEIGHT in pixels, or `content`, the
    /// screen without its system bars.
    #[arg(long, value_parser = region_arg)]
    pub region: Option<Value>,
    /// Only containers, named nodes and controls, with fewer fields.
    #[arg(long)]
    pub overview: bool,
    /// Also this many of the likeliest actions on the screen (1 to 50), best first, each with the
    /// method and parameters that do it.
    #[arg(long)]
    pub suggest: Option<u32>,
    /// Also a picture of the main display taken right after the read, written to this PNG file; the
    /// frame's `screenshot` says its size and how long after the frame it was taken (`skew_ms`).
    #[arg(long, value_name = "FILE")]
    pub screenshot: Option<std::path::PathBuf>,
}

fn focus_arg(s: &str) -> Result<Value, String> {
    if s == "app" { Ok(json!(true)) } else { crate::element(s) }
}

fn region_arg(s: &str) -> Result<Value, String> {
    if s == "content" { Ok(json!(true)) } else { crate::part(s) }
}

/// `simee watch`'s arguments.
#[derive(clap::Args)]
pub struct WatchArgs {
    /// A UDID, AVD name, adb serial or `booted`.
    #[arg(default_value = "booted")]
    pub device: String,
    /// Stop after this many frames (the first, whole one included). A diff with no changes (a
    /// feed's way of moving a watcher to the reader's newer read) is printed and not counted.
    #[arg(long)]
    pub count: Option<u64>,
    /// How long one poll waits for a change, in ms (the method's most is 60000).
    #[arg(long, default_value_t = 30_000)]
    pub wait_ms: u64,
    /// iOS: as `observe --automation`, asked by the call that starts (or joins) the feed; the
    /// mode is put back when the watch ends here, or, when the call goes to a running `simee
    /// serve`, at `simee observe-stop` or the server's end.
    #[arg(long, value_parser = ["assert", "off", "report"])]
    pub automation: Option<String>,
    /// Also print the transient UI events after each poll's frames (Android: toasts, snackbars and
    /// other live regions, announcements, notifications; iOS: announcements; docs/observe.md "UI
    /// events"), one JSON line
    /// each with `"frame": "event"`. `--count` counts frames only.
    #[arg(long)]
    pub events: bool,
    /// With `--events`: only these kinds (repeatable): toast, snackbar, live_region, announcement,
    /// notification.
    #[arg(long = "kind", requires = "events")]
    pub kinds: Vec<String>,
    /// As `observe --view`: the frame and its diffs as AutoMobile's tree (Android: of one display).
    #[arg(long, value_parser = ["raw", "automobile"])]
    pub view: Option<String>,
    /// Android: as `observe --display`: the feed of one display's windows (`all` is refused with
    /// `--view automobile`).
    #[arg(long, value_parser = display_arg)]
    pub display: Option<Display>,
}

/// A `--display`: an id, `active` or `all`, as the method takes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Display(serde_json::Value);

fn display_arg(s: &str) -> Result<Display, String> {
    match s {
        "active" | "all" => Ok(Display(json!(s))),
        _ => s.parse::<i64>().map(|id| Display(json!(id))).map_err(|_| format!("`{s}` is a display's id, `active` or `all`")),
    }
}

/// `simee observe-stop`'s arguments.
#[derive(clap::Args)]
pub struct StopArgs {
    /// A UDID, AVD name, adb serial or `booted`.
    #[arg(default_value = "booted")]
    pub device: String,
    /// Print the method's answer as JSON.
    #[arg(long)]
    pub json: bool,
}

/// `simee act`'s arguments.
#[derive(clap::Args)]
pub struct ActArgs {
    /// A UDID, AVD name, adb serial or `booted`.
    pub device: String,
    /// The window's `id`, from observe, watch or hit-test.
    pub window: i64,
    /// The node's `key` in that window.
    pub key: String,
    /// An action the node lists (`click`, `scroll_forward`, `set_text`, `custom:<label>`...) or
    /// `clear_text`; iOS (`simee help act`): `click`, `long_click`, `increment`, `decrement`,
    /// `show_on_screen`, `scroll_forward`, `dismiss`, `focus`, `activate_link`, `custom:<name>`...,
    /// and `set_text`, `append_text` or `clear_text` on a text field.
    pub action: String,
    /// `set_text`'s and `append_text`'s text (`args.text`).
    #[arg(long)]
    pub text: Option<String>,
    /// The action's arguments as a JSON object (`{"start":0,"end":4}`).
    #[arg(long)]
    pub args: Option<String>,
    /// What the node must still show, as a JSON object of `label`, `value` and `identifier` from
    /// observe (`{"label":"Battery"}`): a recycled row now showing something else answers `stale`.
    #[arg(long)]
    pub expect: Option<String>,
    /// iOS: which path acts (`auto`, `native`, `stock`); only native exists.
    #[arg(long)]
    pub backend: Option<String>,
    /// After the action, wait until the tree holds still for two reads (`settle` in the answer).
    #[arg(long)]
    pub wait_settled: bool,
    /// Answer system alerts before and after the action: `off`, `report`, `allow`, `deny` or
    /// `allow_once` (the device's `system-alert-policy` without it).
    #[arg(long)]
    pub system_alerts: Option<String>,
}

/// `simee global-action`'s arguments.
#[derive(clap::Args)]
pub struct GlobalArgs {
    /// A UDID, AVD name, adb serial or `booted`.
    pub device: String,
    /// `back`, `home`, `recents`, `notifications`, `quick_settings`, `power_dialog`, `lock_screen`...
    /// (iOS: `home`).
    pub action: String,
}

/// `simee keyboard`'s arguments.
#[derive(clap::Args)]
pub struct KeyboardArgs {
    /// A UDID, AVD name, adb serial or `booted`.
    #[arg(default_value = "booted")]
    pub device: String,
    /// Hide a shown keyboard first (Back on Android, a hardware key on iOS) and wait for it to go.
    #[arg(long)]
    pub hide: bool,
    /// Read again until a keyboard comes up or this many ms pass (0-10000), as right after a tap on a field.
    #[arg(long)]
    pub wait_ms: Option<u64>,
    /// auto (default), native (the UI reader) or stock (Android's dumpsys input_method).
    #[arg(long)]
    pub backend: Option<String>,
}

/// `simee ime-action`'s arguments.
#[derive(clap::Args)]
pub struct ImeActionArgs {
    /// A UDID, AVD name, adb serial or `booted`.
    pub device: String,
    /// The focused field's action: go, search, send, done or next.
    pub action: String,
    /// auto (default), native (act ime_enter, or iOS's Return key) or stock (`input keyevent KEYCODE_ENTER`).
    #[arg(long)]
    pub backend: Option<String>,
}

/// `simee focus-navigate`'s arguments.
#[derive(clap::Args)]
pub struct FocusNavigateArgs {
    /// A UDID, AVD name, adb serial or `booted`.
    pub device: String,
    /// The element's text or description, resolved as a tap would: an exact one first.
    #[arg(long)]
    pub label: Option<String>,
    /// Its resource id, accessibility identifier or observe node key.
    #[arg(long)]
    pub element_id: Option<String>,
    /// In its text, ignoring case.
    #[arg(long)]
    pub text: Option<String>,
    /// Android: in its content description, ignoring case.
    #[arg(long)]
    pub content_desc: Option<String>,
    /// Its whole resource id or accessibility identifier.
    #[arg(long)]
    pub resource_id: Option<String>,
    /// Press this every time instead of steering: up, down, left or right.
    #[arg(long)]
    pub direction: Option<String>,
    /// The most presses (1-100, default 30).
    #[arg(long)]
    pub max_steps: Option<u32>,
    /// The wait after each press before the next read (0-5000 ms, default 200).
    #[arg(long)]
    pub settle_ms: Option<u64>,
    /// Press select once the element has focus.
    #[arg(long)]
    pub select: bool,
    /// auto (default), native (the UI reader and simee's input) or stock (Android's `uiautomator dump` and `input keyevent`).
    #[arg(long)]
    pub backend: Option<String>,
}

/// `simee screen-reader`'s arguments.
#[derive(clap::Args)]
pub struct ScreenReaderArgs {
    /// `on` and `off` turn the platform's reader (TalkBack, VoiceOver) on or off; `next`, `prev`,
    /// `scroll-forward` and `scroll-backward` are its own gestures; `activate` and `first` are too on one
    /// platform each, and an accessibility action on the other (`activate` on iOS, `first` on Android).
    #[arg(value_parser = ["on", "off", "next", "prev", "activate", "first", "scroll-forward", "scroll-backward"])]
    pub action: String,
    /// A UDID, AVD name, adb serial or `booted`.
    pub device: String,
    /// `next`, `prev` and the scrolls: how many times (1-50, default 1); stops where the reader does.
    #[arg(long)]
    pub count: Option<u64>,
    /// `activate`: `gesture` (a double tap, Android's default) or `action` (the accessibility
    /// activate action on the focused element). By default iOS takes the action, then the double tap
    /// if the app refuses it.
    #[arg(long, value_parser = ["gesture", "action"])]
    pub via: Option<String>,
    /// The moves on Android: `auto`, `native`, or `stock` (the device's `uinput` command, which can't say where the focus went).
    #[arg(long, value_parser = ["auto", "native", "stock"])]
    pub backend: Option<String>,
}

/// `simee system-alert`'s arguments.
#[derive(clap::Args)]
pub struct SystemAlertArgs {
    /// A UDID, AVD name, adb serial or `booted`.
    #[arg(default_value = "booted")]
    pub device: String,
    /// Press a button of the alert: `accept`, `deny` or a button's label. Without it, only reads.
    #[arg(long)]
    pub press: Option<String>,
    /// auto (default), native (the UI reader and `act click`) or stock (Android's `uiautomator dump` and `input tap`).
    #[arg(long)]
    pub backend: Option<String>,
}

/// `simee system-alert-policy`'s arguments.
#[derive(clap::Args)]
pub struct SystemAlertPolicyArgs {
    /// A UDID, AVD name, adb serial or `booted`.
    #[arg(default_value = "booted")]
    pub device: String,
    /// Set the policy: `off` (clears it), `report`, `allow`, `deny` or `allow_once`. Without it, reads it.
    #[arg(long)]
    pub mode: Option<String>,
    /// Buttons to press by alert text, a JSON list: `[{"text_contains":"location","button":"Don't allow"}]`;
    /// `"leave":true` instead of `button` leaves that alert showing.
    #[arg(long = "match")]
    pub matches: Option<String>,
}

/// `simee hit-test`'s arguments.
#[derive(clap::Args)]
pub struct HitArgs {
    /// A UDID, AVD name, adb serial or `booted`.
    pub device: String,
    /// Screen pixels, as `tap` takes them.
    pub x: f64,
    pub y: f64,
    /// A display's `id` from observe (0 by default).
    #[arg(long)]
    pub display: Option<i64>,
    /// Print the answer as one JSON line, not text.
    #[arg(long)]
    pub json: bool,
}

type Call<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value>;

pub fn observe(a: ObserveArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let mut params = json!({"device": a.device});
    if let Some(mode) = a.automation {
        params["automation"] = json!(mode);
    }
    if let Some(backend) = a.backend {
        params["backend"] = json!(backend);
    }
    if let Some(view) = a.view {
        params["view"] = json!(view);
    }
    if let Some(display) = a.display {
        params["display"] = display.0;
    }
    if a.supplement {
        params["supplement"] = json!(true);
    }
    if let Some(ms) = a.stock_timeout_ms {
        params["stock_timeout_ms"] = json!(ms);
    }
    for (key, part) in [("focus", a.focus), ("region", a.region), ("overview", a.overview.then_some(json!(true)))] {
        if let Some(part) = part {
            params["scope"][key] = part;
        }
    }
    if let Some(n) = a.suggest {
        params["suggest"] = json!(n);
    }
    if a.screenshot.is_some() {
        params["screenshot"] = json!(true);
    }
    let mut frame = call("observe", params)?;
    if let Some(path) = a.screenshot {
        let png = frame["screenshot"].as_object_mut().and_then(|s| s.remove("png"));
        let png = png.as_ref().and_then(Value::as_str).context("the answer has no picture")?;
        let png = base64::engine::general_purpose::STANDARD.decode(png)?;
        std::fs::write(&path, png).with_context(|| path.display().to_string())?;
        frame["screenshot"]["path"] = json!(path);
    }
    writeln!(out, "{}", serde_json::to_string(&frame)?)?;
    Ok(())
}

/// A diff frame that changes nothing but the read it names (`DiffFrame::is_empty`).
fn changes_nothing(frame: &Value) -> bool {
    frame["frame"] == "diff" && serde_json::from_value::<sim_a11y::wire::DiffFrame>(frame.clone()).is_ok_and(|d| d.is_empty())
}

pub fn watch(a: WatchArgs, call: Call<'_>, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    if a.count == Some(0) {
        bail!("`--count 0` would print nothing: give 1 or more, or leave it out");
    }
    let mut printed = 0u64;
    let mut params = json!({"device": a.device});
    if let Some(mode) = &a.automation {
        params["automation"] = json!(mode);
    }
    // The view goes with every poll: a feed is one view's.
    let mut view = serde_json::Map::new();
    if let Some(v) = &a.view {
        view.insert("view".into(), json!(v));
    }
    if let Some(d) = a.display {
        view.insert("display".into(), d.0);
    }
    params.as_object_mut().into_iter().for_each(|p| p.extend(view.clone()));
    loop {
        let answer = call("watch", params.clone())?;
        if answer["reset"] == true {
            writeln!(err, "simee watch: the feed started again from a whole frame; replace what you hold with it")?;
        }
        for frame in answer["frames"].as_array().into_iter().flatten() {
            writeln!(out, "{}", serde_json::to_string(frame)?)?;
            if !changes_nothing(frame) {
                printed += 1;
            }
            if a.count.is_some_and(|n| printed >= n) {
                out.flush()?;
                return stop(call, &params, &answer);
            }
        }
        out.flush()?;
        if answer["ended"] == true {
            match answer["error"].as_str() {
                Some(why) => bail!("the watch ended: {why}"),
                None => {
                    writeln!(err, "simee watch: the feed ended")?;
                    return Ok(());
                }
            }
        }
        if a.events {
            for event in answer["events"].as_array().into_iter().flatten() {
                let mut line = json!({"frame": "event"});
                if let (Some(line), Some(fields)) = (line.as_object_mut(), event.as_object()) {
                    line.extend(fields.clone());
                }
                writeln!(out, "{}", serde_json::to_string(&line)?)?;
            }
            out.flush()?;
        }
        let Some(cursor) = answer["cursor"].as_str() else { bail!("`watch` answered no cursor: {answer}") };
        params = json!({"device": a.device, "cursor": cursor, "wait_ms": a.wait_ms});
        params.as_object_mut().into_iter().for_each(|p| p.extend(view.clone()));
        if !a.kinds.is_empty() {
            params["kinds"] = json!(a.kinds);
        }
    }
}

pub fn stop_reader(a: StopArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let answer = call("observe_stop", json!({"device": a.device}))?;
    if a.json {
        writeln!(out, "{}", serde_json::to_string(&answer)?)?;
        return Ok(());
    }
    let reader = if answer["stopped"] == true { "stopped the UI reader" } else { "no UI reader was running" };
    let feed = if answer["watch_ended"] == true { "; its watch feed ended" } else { "" };
    writeln!(out, "{}: {reader}{feed}", a.device)?;
    Ok(())
}

pub fn act(a: ActArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let mut args = match a.args.as_deref() {
        None => serde_json::Map::new(),
        Some(text) => match serde_json::from_str(text) {
            Ok(Value::Object(m)) => m,
            Ok(other) => bail!("`--args` must be a JSON object, not {other}"),
            Err(e) => bail!("`--args` isn't JSON: {e}"),
        },
    };
    if let Some(text) = a.text {
        args.insert("text".into(), text.into());
    }
    let mut params = json!({"device": a.device, "window": a.window, "key": a.key, "action": a.action});
    if !args.is_empty() {
        params["args"] = Value::Object(args);
    }
    if let Some(text) = a.expect.as_deref() {
        params["expect"] = match serde_json::from_str(text) {
            Ok(v @ Value::Object(_)) => v,
            Ok(other) => bail!("`--expect` must be a JSON object, not {other}"),
            Err(e) => bail!("`--expect` isn't JSON: {e}"),
        };
    }
    if let Some(backend) = a.backend {
        params["backend"] = backend.into();
    }
    if a.wait_settled {
        params["wait_settled"] = true.into();
    }
    if let Some(mode) = a.system_alerts {
        params["system_alerts"] = mode.into();
    }
    let answer = call("act", params)?;
    writeln!(out, "{}", serde_json::to_string(&answer)?)?;
    // A refusal (`accepted: false`) is printed above and ends the command nonzero, for a script's `&&` (#4190).
    if answer["accepted"] == false {
        let why = ["error", "reason", "note"].iter().find_map(|k| answer[*k].as_str()).unwrap_or("the action was not accepted");
        bail!("act refused: {why}");
    }
    Ok(())
}

pub fn global_action(a: GlobalArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let answer = call("global_action", json!({"device": a.device, "action": a.action}))?;
    writeln!(out, "{}", serde_json::to_string(&answer)?)?;
    Ok(())
}

pub fn keyboard(a: KeyboardArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let mut params = json!({"device": a.device});
    if a.hide {
        params["hide"] = true.into();
    }
    if let Some(w) = a.wait_ms {
        params["wait_ms"] = w.into();
    }
    if let Some(b) = a.backend {
        params["backend"] = b.into();
    }
    let answer = call("keyboard", params)?;
    writeln!(out, "{}", serde_json::to_string(&answer)?)?;
    Ok(())
}

pub fn ime_action(a: ImeActionArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let mut params = json!({"device": a.device, "action": a.action});
    if let Some(b) = a.backend {
        params["backend"] = b.into();
    }
    let answer = call("ime_action", params)?;
    writeln!(out, "{}", serde_json::to_string(&answer)?)?;
    Ok(())
}

/// Prints the answer, then fails when the element didn't get focus.
pub fn focus_navigate(a: FocusNavigateArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let mut params = json!({"device": a.device});
    let named = [
        ("label", a.label),
        ("element_id", a.element_id),
        ("text", a.text),
        ("content_desc", a.content_desc),
        ("resource_id", a.resource_id),
        ("direction", a.direction),
        ("backend", a.backend),
    ];
    for (name, value) in named {
        if let Some(v) = value {
            params[name] = v.into();
        }
    }
    if let Some(n) = a.max_steps {
        params["max_steps"] = n.into();
    }
    if let Some(ms) = a.settle_ms {
        params["settle_ms"] = ms.into();
    }
    if a.select {
        params["select"] = true.into();
    }
    let answer = call("focus_navigate", params)?;
    writeln!(out, "{}", serde_json::to_string(&answer)?)?;
    if answer["success"] != true {
        bail!("{}", answer["message"].as_str().unwrap_or("the element didn't get focus"));
    }
    Ok(())
}

/// `on` and `off` set `accessibility`'s reader and print its field; the rest are `screen_reader_nav`,
/// whose answer is printed, then fails the command when the reader's focus didn't move or can't be read.
pub fn screen_reader(a: ScreenReaderArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let action = match a.action.as_str() {
        on @ ("on" | "off") => {
            if a.count.is_some() || a.via.is_some() || a.backend.is_some() {
                bail!("--count, --via and --backend go with the reader's moves, not with {on}");
            }
            let fields = call("accessibility", json!({"device": a.device}))?;
            let has = |name: &&str| fields["fields"][*name]["supported"].as_bool() == Some(true);
            let reader = ["talkback", "voiceover"].into_iter().find(has).context("this device has no screen reader simee can turn on")?;
            let answer = call("accessibility", json!({"device": a.device, reader: on == "on"}))?;
            let mut line = json!({"reader": reader, "on": answer["fields"][reader]["value"]});
            if let Some(prompt) = answer.get("blocking_prompt") {
                line["blocking_prompt"] = prompt.clone();
            }
            writeln!(out, "{}", serde_json::to_string(&line)?)?;
            return Ok(());
        }
        "prev" => "previous".to_owned(),
        other => other.replace('-', "_"),
    };
    let mut params = json!({"device": a.device, "action": action});
    if let Some(n) = a.count {
        params["count"] = n.into();
    }
    if let Some(via) = a.via {
        params["via"] = via.into();
    }
    if let Some(backend) = a.backend {
        params["backend"] = backend.into();
    }
    let answer = call("screen_reader_nav", params)?;
    writeln!(out, "{}", serde_json::to_string(&answer)?)?;
    // The stock path never reads the focus: what it sent is the answer.
    if let Some(why) = answer["focus_error"].as_str().filter(|_| answer["backend_used"] != "stock") {
        bail!("the reader's focus can't be read: {why}");
    }
    if matches!(action.as_str(), "next" | "previous") && answer["moved"] == false {
        bail!("{}", answer["note"].as_str().unwrap_or("the reader's focus didn't move"));
    }
    Ok(())
}

pub fn system_alert(a: SystemAlertArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let mut params = json!({"device": a.device});
    if let Some(p) = a.press {
        params["press"] = p.into();
    }
    if let Some(b) = a.backend {
        params["backend"] = b.into();
    }
    let answer = call("system_alert", params)?;
    writeln!(out, "{}", serde_json::to_string(&answer)?)?;
    Ok(())
}

#[derive(clap::Args)]
pub struct ShareSheetArgs {
    device: String,
    /// list, select or dismiss.
    action: String,
    /// select: the target's label or title, exactly.
    #[arg(long)]
    label: Option<String>,
    /// select: the target's package (Android).
    #[arg(long)]
    bundle_id: Option<String>,
    /// auto (default), native or stock.
    #[arg(long)]
    backend: Option<String>,
}

pub fn share_sheet(a: ShareSheetArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let mut params = json!({"device": a.device, "action": a.action});
    for (k, v) in [("label", a.label), ("bundle_id", a.bundle_id), ("backend", a.backend)] {
        if let Some(v) = v {
            params[k] = v.into();
        }
    }
    writeln!(out, "{}", serde_json::to_string(&call("share_sheet", params)?)?)?;
    Ok(())
}

pub fn system_alert_policy(a: SystemAlertPolicyArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let mut params = json!({"device": a.device});
    if let Some(mode) = a.mode {
        params["mode"] = mode.into();
    }
    if let Some(text) = a.matches.as_deref() {
        params["match"] = match serde_json::from_str(text) {
            Ok(v @ Value::Array(_)) => v,
            Ok(other) => bail!("`--match` must be a JSON list, not {other}"),
            Err(e) => bail!("`--match` isn't JSON: {e}"),
        };
    }
    let answer = call("system_alert_policy", params)?;
    writeln!(out, "{}", serde_json::to_string(&answer)?)?;
    Ok(())
}

pub fn hit_test(a: HitArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let mut params = json!({"device": a.device, "x": a.x, "y": a.y});
    if let Some(d) = a.display {
        params["display"] = d.into();
    }
    let answer = call("hit_test", params)?;
    if a.json {
        writeln!(out, "{}", serde_json::to_string(&answer)?)?;
    } else {
        write!(out, "{}", crate::text_out::hit_test(&answer, a.x, a.y))?;
    }
    Ok(())
}

/// Ends the feed now, rather than leaving it to its idle end (a server's feed outlives the command).
fn stop(call: Call<'_>, params: &Value, answer: &Value) -> Result<()> {
    if let Some(cursor) = answer["cursor"].as_str() {
        let _ = call("watch", json!({"device": params["device"], "cursor": cursor, "stop": true}));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use clap::Parser;

    use super::*;

    #[derive(clap::Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: Sub,
    }

    #[derive(clap::Subcommand)]
    enum Sub {
        Observe(ObserveArgs),
        Watch(WatchArgs),
        ObserveStop(StopArgs),
        Act(ActArgs),
        GlobalAction(GlobalArgs),
        HitTest(HitArgs),
        Keyboard(KeyboardArgs),
        ImeAction(ImeActionArgs),
        FocusNavigate(FocusNavigateArgs),
        ScreenReader(ScreenReaderArgs),
        SystemAlert(SystemAlertArgs),
        SystemAlertPolicy(SystemAlertPolicyArgs),
    }

    struct Script {
        answers: VecDeque<Result<Value, String>>,
        calls: Vec<(String, Value)>,
    }

    impl Script {
        fn new(answers: Vec<Result<Value, String>>) -> Script {
            Script { answers: answers.into(), calls: Vec::new() }
        }

        fn run(&mut self, args: &[&str]) -> Result<(String, String)> {
            let cli = Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied()))?;
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut call = |method: &str, params: Value| -> Result<Value> {
                self.calls.push((method.to_owned(), params));
                match self.answers.pop_front() {
                    Some(Ok(v)) => Ok(v),
                    Some(Err(e)) => Err(anyhow::anyhow!(e)),
                    None => bail!("no answer scripted for {method}"),
                }
            };
            match cli.cmd {
                Sub::Observe(a) => observe(a, &mut call, &mut out)?,
                Sub::Watch(a) => watch(a, &mut call, &mut out, &mut err)?,
                Sub::ObserveStop(a) => stop_reader(a, &mut call, &mut out)?,
                Sub::Act(a) => act(a, &mut call, &mut out)?,
                Sub::GlobalAction(a) => global_action(a, &mut call, &mut out)?,
                Sub::HitTest(a) => hit_test(a, &mut call, &mut out)?,
                Sub::Keyboard(a) => keyboard(a, &mut call, &mut out)?,
                Sub::ImeAction(a) => ime_action(a, &mut call, &mut out)?,
                Sub::FocusNavigate(a) => focus_navigate(a, &mut call, &mut out)?,
                Sub::ScreenReader(a) => screen_reader(a, &mut call, &mut out)?,
                Sub::SystemAlert(a) => system_alert(a, &mut call, &mut out)?,
                Sub::SystemAlertPolicy(a) => system_alert_policy(a, &mut call, &mut out)?,
            }
            Ok((String::from_utf8(out)?, String::from_utf8(err)?))
        }
    }

    fn whole(seq: u64) -> Value {
        json!({"wire": 1, "frame": "observe", "seq": seq, "windows": []})
    }

    fn diff(seq: u64) -> Value {
        json!({"wire": 1, "frame": "diff", "seq": seq, "base_seq": seq - 1})
    }

    #[test]
    fn observe_prints_one_frame_as_one_line() {
        let mut s = Script::new(vec![Ok(whole(3))]);
        let (out, _) = s.run(&["observe", "emulator-5554"]).expect("observe");
        assert_eq!(out, format!("{}\n", whole(3)));
        assert_eq!(s.calls, [("observe".to_owned(), json!({"device": "emulator-5554"}))]);
        let mut s = Script::new(vec![Ok(whole(1))]);
        s.run(&["observe"]).expect("observe");
        assert_eq!(s.calls[0].1, json!({"device": "booted"}));
    }

    #[test]
    fn watch_follows_the_cursor_and_prints_each_frame_until_the_feed_ends() {
        let mut s = Script::new(vec![
            Ok(json!({"cursor": "9:0", "frames": [whole(1)]})),
            Ok(json!({"cursor": "9:0", "frames": []})),
            Ok(json!({"cursor": "9:2", "frames": [diff(2), diff(3)]})),
            Ok(json!({"cursor": "9:3", "frames": [whole(8)], "reset": true})),
            Ok(json!({"cursor": "9:3", "frames": [], "ended": true})),
        ]);
        let (out, err) = s.run(&["watch", "pixel", "--wait-ms", "500"]).expect("watch");
        let lines: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).expect("a JSON line")).collect();
        assert_eq!(lines, [whole(1), diff(2), diff(3), whole(8)]);
        assert!(err.contains("started again") && err.contains("feed ended"), "{err}");
        let params: Vec<&Value> = s.calls.iter().map(|(_, p)| p).collect();
        assert_eq!(params[0], &json!({"device": "pixel"}));
        assert_eq!(params[1], &json!({"device": "pixel", "cursor": "9:0", "wait_ms": 500}));
        let cursors: Vec<&str> = params.iter().filter_map(|p| p["cursor"].as_str()).collect();
        assert_eq!(cursors, ["9:0", "9:0", "9:2", "9:3"]);
    }

    #[test]
    fn events_print_as_lines_only_when_asked() {
        let answers = || {
            vec![
                Ok(json!({"cursor": "9:0", "frames": [whole(1)], "events": []})),
                Ok(json!({"cursor": "9:1", "frames": [], "events": [{"kind": "toast", "text": "Saved", "captured_ns": 5}]})),
                Ok(json!({"cursor": "9:1", "frames": [], "events": [], "ended": true})),
            ]
        };
        let mut s = Script::new(answers());
        let (out, _) = s.run(&["watch", "pixel", "--events", "--kind", "toast"]).expect("watch");
        let lines: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).expect("a JSON line")).collect();
        assert_eq!(lines, [whole(1), json!({"frame": "event", "kind": "toast", "text": "Saved", "captured_ns": 5})]);
        assert_eq!(s.calls[1].1["kinds"], json!(["toast"]), "polls ask for the kinds");
        let mut s = Script::new(answers());
        let (out, _) = s.run(&["watch", "pixel"]).expect("watch");
        assert_eq!(out.lines().count(), 1, "frames only without --events: {out}");
        assert!(Script::new(vec![]).run(&["watch", "--kind", "toast"]).is_err(), "--kind needs --events");
    }

    #[test]
    fn keyboard_passes_wait_ms_only_when_given() {
        let mut s = Script::new(vec![Ok(json!({"shown": true})), Ok(json!({"shown": false}))]);
        s.run(&["keyboard", "UDID", "--wait-ms", "800"]).expect("keyboard");
        s.run(&["keyboard", "UDID", "--hide"]).expect("keyboard");
        assert_eq!(s.calls[0].1, json!({"device": "UDID", "wait_ms": 800}));
        assert_eq!(s.calls[1].1, json!({"device": "UDID", "hide": true}));
    }

    #[test]
    fn a_picture_goes_to_its_file_and_not_to_the_output() {
        let dir = sim_core::scratch::Scratch::new("simee-observe-shot");
        let path = dir.join("shot.png");
        let mut frame = whole(1);
        frame["screenshot"] = json!({"png": "YWJj", "skew_ms": 4});
        let mut s = Script::new(vec![Ok(frame)]);
        let (out, _) = s.run(&["observe", "UDID", "--screenshot", path.to_str().expect("path")]).expect("observe");
        assert_eq!(s.calls[0].1, json!({"device": "UDID", "screenshot": true}));
        assert_eq!(std::fs::read(&path).expect("written"), b"abc");
        assert!(out.contains("\"skew_ms\":4") && !out.contains("YWJj"), "{out}");
    }

    #[test]
    fn automation_is_passed_on_when_given() {
        let mut s = Script::new(vec![Ok(whole(1))]);
        s.run(&["observe", "UDID", "--focus", "app", "--region", "0,10,20,30", "--overview"]).expect("observe");
        assert_eq!(
            s.calls.pop().expect("a call").1["scope"],
            json!({"focus": true, "region": {"x": 0, "y": 10, "width": 20, "height": 30}, "overview": true})
        );
        let mut s = Script::new(vec![Ok(whole(1))]);
        s.run(&["observe", "UDID", "--suggest", "5"]).expect("observe");
        assert_eq!(s.calls[0].1, json!({"device": "UDID", "suggest": 5}));
        let mut s = Script::new(vec![Ok(whole(1))]);
        s.run(&["observe", "UDID", "--automation", "assert"]).expect("observe");
        assert_eq!(s.calls[0].1, json!({"device": "UDID", "automation": "assert"}));
        let mut s = Script::new(vec![
            Ok(json!({"cursor": "4:0", "frames": [whole(1)]})),
            Ok(json!({"cursor": "4:0", "frames": [], "ended": true})),
        ]);
        s.run(&["watch", "UDID", "--automation", "assert"]).expect("watch");
        assert_eq!(s.calls[0].1, json!({"device": "UDID", "automation": "assert"}), "the call that starts the feed asks");
        assert!(s.calls[1].1.get("automation").is_none(), "polls don't ask again");
        let mut s = Script::new(vec![Ok(whole(1))]);
        s.run(&["observe", "UDID", "--automation", "off"]).expect("observe");
        assert_eq!(s.calls[0].1, json!({"device": "UDID", "automation": "off"}));
        let mut s = Script::new(vec![Ok(whole(1))]);
        s.run(&["observe", "UDID"]).expect("observe");
        assert_eq!(s.calls[0].1, json!({"device": "UDID"}), "left out, the method's default (iOS asserts) applies");
        assert!(Script::new(vec![]).run(&["observe", "--automation", "on"]).is_err());
    }

    #[test]
    fn count_stops_after_that_many_frames_and_stops_the_feed() {
        let mut s = Script::new(vec![
            Ok(json!({"cursor": "4:0", "frames": [whole(1)]})),
            Ok(json!({"cursor": "4:2", "frames": [diff(2), diff(3)]})),
            Ok(json!({"cursor": "4:2", "frames": [], "ended": true})),
        ]);
        let (out, _) = s.run(&["watch", "pixel", "--count", "2"]).expect("watch");
        assert_eq!(out.lines().count(), 2);
        assert_eq!(s.calls.last().expect("a stop").1, json!({"device": "pixel", "cursor": "4:2", "stop": true}));
        assert!(Script::new(vec![]).run(&["watch", "--count", "0"]).is_err());
    }

    #[test]
    fn count_leaves_out_diffs_that_change_nothing() {
        let carry = |seq: u64| {
            json!({"wire": 1, "frame": "diff", "epoch": "e", "seq": seq, "base_seq": seq - 1,
                   "windows": {"added": [], "removed": [], "changed": []}})
        };
        let mut s = Script::new(vec![
            Ok(json!({"cursor": "4:0", "frames": [whole(1)]})),
            Ok(json!({"cursor": "4:2", "frames": [carry(2), diff(3)]})),
            Ok(json!({"cursor": "4:3", "frames": [carry(4), carry(5), diff(6)]})),
            Ok(json!({"cursor": "4:3", "frames": [], "ended": true})),
        ]);
        let (out, _) = s.run(&["watch", "pixel", "--count", "3"]).expect("watch");
        let lines: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).expect("a JSON line")).collect();
        // Every frame is printed (a caller applying them needs the carries), three of them count.
        assert_eq!(lines, [whole(1), carry(2), diff(3), carry(4), carry(5), diff(6)]);
        assert_eq!(s.calls.last().expect("a stop").1["stop"], true);
    }

    #[test]
    fn a_reader_failure_is_an_error_with_its_code() {
        let mut s = Script::new(vec![
            Ok(json!({"cursor": "4:0", "frames": [whole(1)]})),
            Ok(json!({"cursor": "4:0", "frames": [], "ended": true, "error": "extract: the UI server closed the connection"})),
        ]);
        let e = s.run(&["watch", "pixel"]).expect_err("ended with an error").to_string();
        assert!(e.contains("extract: the UI server closed"), "{e}");
        let mut s = Script::new(vec![Err("busy: another UiAutomation client holds it".into())]);
        let e = s.run(&["observe", "pixel"]).expect_err("busy").to_string();
        assert!(e.starts_with("busy: "), "{e}");
    }

    #[test]
    fn observe_stop_calls_the_method_and_says_what_it_stopped() {
        let mut s =
            Script::new(vec![Ok(json!({"stopped": true, "watch_ended": true})), Ok(json!({"stopped": false, "watch_ended": false}))]);
        let (out, _) = s.run(&["observe-stop", "pixel"]).expect("observe-stop");
        assert_eq!(out, "pixel: stopped the UI reader; its watch feed ended\n");
        assert_eq!(s.calls, [("observe_stop".to_owned(), json!({"device": "pixel"}))]);
        let (out, _) = s.run(&["observe-stop", "--json"]).expect("observe-stop");
        assert_eq!(out, "{\"stopped\":false,\"watch_ended\":false}\n");
        assert_eq!(s.calls[1].1, json!({"device": "booted"}));
    }

    #[test]
    fn act_global_action_and_hit_test_call_their_methods() {
        let acted = json!({"accepted": true, "offered": true, "window": 3, "key": "k", "action": "set_text"});
        let mut s = Script::new(vec![
            Ok(acted.clone()),
            Ok(acted.clone()),
            Ok(json!({"accepted": true, "action": "back"})),
            Ok(json!({"hit": true})),
            Ok(acted.clone()),
        ]);
        let (out, _) = s.run(&["act", "pixel", "3", "k", "set_text", "--text", "wifi"]).expect("act");
        assert_eq!(out, format!("{acted}\n"));
        assert_eq!(s.calls[0].1, json!({"device": "pixel", "window": 3, "key": "k", "action": "set_text", "args": {"text": "wifi"}}));
        s.run(&["act", "pixel", "3", "k", "click"]).expect("click");
        assert_eq!(s.calls[1].1, json!({"device": "pixel", "window": 3, "key": "k", "action": "click"}), "no args, none sent");
        s.run(&["global-action", "pixel", "back"]).expect("back");
        assert_eq!(s.calls[2], ("global_action".to_owned(), json!({"device": "pixel", "action": "back"})));
        s.run(&["hit-test", "pixel", "10", "20.5"]).expect("hit");
        assert_eq!(s.calls[3], ("hit_test".to_owned(), json!({"device": "pixel", "x": 10.0, "y": 20.5})));
        assert!(s.run(&["act", "pixel", "3", "k", "set_selection", "--args", "[1]"]).is_err());
        s.run(&["act", "pixel", "3", "k", "click", "--expect", r#"{"label":"Battery"}"#]).expect("expect");
        assert_eq!(s.calls[4].1["expect"], json!({"label": "Battery"}));
        assert!(s.run(&["act", "pixel", "3", "k", "click", "--expect", r#""Battery""#]).is_err(), "not an object");
        // A refusal is printed, then fails the command (#4190); a result with no `accepted` field doesn't.
        let mut s = Script::new(vec![Ok(json!({"accepted": false, "reason": "covered by another view"})), Ok(json!({"offered": true}))]);
        let e = s.run(&["act", "pixel", "3", "k", "click"]).expect_err("refused").to_string();
        assert_eq!(e, "act refused: covered by another view");
        s.run(&["act", "pixel", "3", "k", "click"]).expect("no accepted field is no refusal");
        // iOS's text edits (#2434) take `backend`.
        let mut s = Script::new(vec![Ok(json!({"accepted": true, "value": "wifi", "verified": true}))]);
        s.run(&["act", "iphone", "3", "k", "append_text", "--text", "fi", "--backend", "native"]).expect("append");
        assert_eq!(
            s.calls[0].1,
            json!({"device": "iphone", "window": 3, "key": "k", "action": "append_text", "args": {"text": "fi"}, "backend": "native"})
        );
    }

    #[test]
    fn focus_navigate_prints_the_answer_and_fails_when_the_element_was_not_reached() {
        let stuck = json!({"success": false, "status": "stuck", "message": "focus did not move after 4 presses"});
        let mut s = Script::new(vec![Ok(json!({"success": true, "status": "focused"})), Ok(stuck)]);
        s.run(&["focus-navigate", "tv", "--label", "Settings", "--max-steps", "9", "--settle-ms", "50", "--select"]).expect("reached");
        assert_eq!(
            s.calls[0],
            ("focus_navigate".to_owned(), json!({"device": "tv", "label": "Settings", "max_steps": 9, "settle_ms": 50, "select": true}))
        );
        let e = s.run(&["focus-navigate", "tv", "--element-id", "a", "--direction", "down"]).expect_err("stuck").to_string();
        assert_eq!(e, "focus did not move after 4 presses");
        assert_eq!(s.calls[1].1, json!({"device": "tv", "element_id": "a", "direction": "down"}));
    }

    #[test]
    fn screen_reader_turns_the_platforms_reader_on_and_off() {
        let fields = |talkback: Value, voiceover: Value| json!({"fields": {"talkback": talkback, "voiceover": voiceover}});
        let none = json!({"supported": false});
        let android = fields(json!({"supported": true, "value": false}), none.clone());
        let mut on = fields(json!({"supported": true, "value": true}), none.clone());
        on["blocking_prompt"] = json!({"package": "p", "activity": "a"});
        let mut s = Script::new(vec![Ok(android), Ok(on)]);
        let (out, _) = s.run(&["screen-reader", "on", "pixel"]).expect("on");
        assert_eq!(s.calls[1], ("accessibility".to_owned(), json!({"device": "pixel", "talkback": true})));
        let line: Value = serde_json::from_str(&out).expect("one JSON line");
        assert_eq!(line, json!({"reader": "talkback", "on": true, "blocking_prompt": {"package": "p", "activity": "a"}}));
        let ios = fields(none.clone(), json!({"supported": true, "value": false}));
        let mut s = Script::new(vec![Ok(ios.clone()), Ok(ios)]);
        s.run(&["screen-reader", "off", "iphone"]).expect("off");
        assert_eq!(s.calls[1].1, json!({"device": "iphone", "voiceover": false}));
        let mut s = Script::new(vec![Ok(fields(none.clone(), none))]);
        assert!(s.run(&["screen-reader", "on", "tv"]).expect_err("neither").to_string().contains("no screen reader"));
        assert!(Script::new(vec![]).run(&["screen-reader", "on", "pixel", "--count", "2"]).is_err());
    }

    #[test]
    fn screen_reader_moves_print_the_answer_and_fail_at_the_end_of_the_screen() {
        let moved = json!({"moved": true, "focused": {"announcement": "Send, button"}});
        let end = json!({"moved": false, "note": "TalkBack's focus didn't move"});
        let mut s = Script::new(vec![Ok(moved.clone()), Ok(end), Ok(json!({"moved": false, "changed": true}))]);
        let (out, _) = s.run(&["screen-reader", "next", "pixel", "--count", "3"]).expect("next");
        assert_eq!(out, format!("{moved}\n"));
        assert_eq!(s.calls[0], ("screen_reader_nav".to_owned(), json!({"device": "pixel", "action": "next", "count": 3})));
        let e = s.run(&["screen-reader", "prev", "pixel"]).expect_err("the start").to_string();
        assert_eq!(e, "TalkBack's focus didn't move");
        assert_eq!(s.calls[1].1["action"], "previous");
        s.run(&["screen-reader", "activate", "iphone", "--via", "gesture"]).expect("an activate needn't move");
        assert_eq!(s.calls[2].1, json!({"device": "iphone", "action": "activate", "via": "gesture"}));
        let mut s = Script::new(vec![Ok(json!({"moved": null, "focus_error": "AX error -25205"}))]);
        assert!(s.run(&["screen-reader", "scroll-forward", "iphone"]).expect_err("unread").to_string().contains("-25205"));
        assert_eq!(s.calls[0].1["action"], "scroll_forward");
    }

    #[test]
    fn keyboard_and_ime_action_call_their_methods() {
        let state = json!({"shown": true, "type": "text", "return_key": "search", "return_label": "Search", "window": 1});
        let mut s = Script::new(vec![Ok(state.clone()), Ok(state.clone()), Ok(json!({"action": "search"}))]);
        let (out, _) = s.run(&["keyboard"]).expect("keyboard");
        assert_eq!(out, format!("{state}\n"));
        assert_eq!(s.calls[0], ("keyboard".to_owned(), json!({"device": "booted"})));
        s.run(&["keyboard", "pixel", "--hide", "--backend", "stock"]).expect("hide");
        assert_eq!(s.calls[1].1, json!({"device": "pixel", "hide": true, "backend": "stock"}));
        s.run(&["ime-action", "pixel", "search"]).expect("ime");
        assert_eq!(s.calls[2], ("ime_action".to_owned(), json!({"device": "pixel", "action": "search"})));
    }

    #[test]
    fn system_alert_reads_by_default_and_presses_with_press() {
        let mut s = Script::new(vec![Ok(json!({"alert": null})), Ok(json!({"alert": {}, "pressed": {}}))]);
        let (out, _) = s.run(&["system-alert"]).expect("read");
        assert_eq!(out, "{\"alert\":null}\n");
        assert_eq!(s.calls[0], ("system_alert".to_owned(), json!({"device": "booted"})));
        s.run(&["system-alert", "pixel", "--press", "deny", "--backend", "stock"]).expect("press");
        assert_eq!(s.calls[1].1, json!({"device": "pixel", "press": "deny", "backend": "stock"}));
    }

    #[test]
    fn system_alert_policy_reads_sets_and_clears_and_act_passes_the_around_settings() {
        let mut s = Script::new(vec![
            Ok(json!({"mode": "off", "match": []})),
            Ok(json!({"mode": "allow"})),
            Ok(json!({"mode": "off"})),
            Ok(json!({"accepted": true})),
        ]);
        s.run(&["system-alert-policy"]).expect("read");
        assert_eq!(s.calls[0], ("system_alert_policy".to_owned(), json!({"device": "booted"})));
        s.run(&["system-alert-policy", "pixel", "--mode", "allow", "--match", r#"[{"button":"OK"}]"#]).expect("set");
        assert_eq!(s.calls[1].1, json!({"device": "pixel", "mode": "allow", "match": [{"button": "OK"}]}));
        s.run(&["system-alert-policy", "pixel", "--mode", "off"]).expect("clear");
        assert_eq!(s.calls[2].1, json!({"device": "pixel", "mode": "off"}));
        assert!(s.run(&["system-alert-policy", "--match", "{}"]).is_err(), "not a list");
        assert!(s.run(&["system-alert-policy", "--match", "nope"]).is_err(), "not JSON");
        s.run(&["act", "pixel", "3", "k", "click", "--wait-settled", "--system-alerts", "deny"]).expect("act");
        assert_eq!(s.calls[3].1["wait_settled"], true);
        assert_eq!(s.calls[3].1["system_alerts"], "deny");
    }
}
