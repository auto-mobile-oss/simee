//! `host_app` (#4487): the steps it does in an app on host ART, what the process wrote about them, and which of the
//! stand-ins it used are known to change nothing.
//!
//! The program (`crates/emu-hostart/app/src/HostApp.kt`) reads the steps as JSON lines ([`Step::to_json`]) and appends
//! one JSON object per line to a results file: `started` once the activity has resumed and settled, `step` after each
//! step, `refused` when a strict run reaches a stand-in that isn't [`reviewed`], `failed` when something threw outside
//! a step, and `done` at the end. A file with no `done` is a process that ended some other way: [`Report::status`]
//! says so, and never calls it done.
//!
//! No system runs behind the app, so what it asks of one is answered by the program itself. Where the answer is only
//! its type's default (a service's call), or nothing at all (a native function), or stands for something beyond the app
//! (another app, a dialog, the network), the step that first asked lists it as a [`StoodIn`]. A run is `exact` while
//! each of those is reviewed: read in the framework's source and found to change nothing an app or its screen shows.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::host_test::Ending;

/// The screen: a phone's, in pixels, at its density (`app/src/Services.kt` has the same).
pub const WIDTH: u32 = 1080;
pub const HEIGHT: u32 = 2400;
pub const DPI: u32 = 420;

/// The most steps one run does.
pub const MAX_STEPS: usize = 500;
/// How long a swipe takes when the step doesn't say, and the most it may.
const SWIPE_MS: u32 = 300;
const MAX_SWIPE_MS: u32 = 60_000;

/// What a tap or a hold touches.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// The middle of the first element with this text or description, upper and lower case alike.
    Text(String),
    /// A point of the screen, in pixels.
    Point(f32, f32),
}

/// One step.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// The window's elements.
    Observe,
    /// A picture of the screen, kept at the path when one is given.
    Screenshot(Option<String>),
    Tap(Target),
    Hold(Target),
    Swipe {
        from: (f32, f32),
        to: (f32, f32),
        ms: u32,
    },
    /// Text into the focused field.
    Text(String),
    Back,
    /// The network of the steps after it (#6177). `asked` is `network_shape`'s parameters as the step gave them, which
    /// `sim-api` checks as the method does; `shape` is what came of that, for the app's process.
    Network {
        asked: Value,
        shape: Option<Shape>,
    },
}

/// A run's network from one point on, as the app's process takes it (`app/src/Online.kt`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Shape {
    /// Nothing is reachable, as in flight mode: the phone says it has no network.
    pub flight: bool,
    /// The shaper's profile file (`sim-netshape`'s `Profile::to_conf`), without its `fail`.
    pub conf: String,
    /// `fail` in force: its kind, host or `*`, limit and seconds, with 0 for none, and a space between.
    pub fail: Option<String>,
    /// `fail` is set here: its hits and its time count from now.
    pub set_fail: bool,
    /// Why this step can't be done, which ends the run at it.
    pub error: Option<String>,
}

/// What the shaper counted of a `fail`, after a step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct NetSeen {
    /// The calls it counted: one past the limit once that is reached.
    pub hits: u64,
    /// Its `duration_s` is over.
    pub timed_out: bool,
}

/// The steps as a caller writes them, for a message about one that isn't.
const GRAMMAR: &str = "observe, screenshot [PATH], tap TEXT|X,Y, hold TEXT|X,Y, swipe X,Y X,Y [MS], text TEXT, back, network offline|online|none|PRESET|FIELD=VALUE...";

/// `network_shape`'s fields, which a `network` step takes as `FIELD=VALUE`.
pub const SHAPE_FIELDS: [&str; 8] = ["preset", "offline", "latency_ms", "down_kbps", "up_kbps", "loss_pct", "fail", "rules"];

fn numbers(s: &str) -> Option<Vec<f32>> {
    s.split([',', ' ']).filter(|p| !p.is_empty()).map(|p| p.parse::<f32>().ok().filter(|n| n.is_finite() && *n >= 0.0)).collect()
}

impl Step {
    /// A step in words: a verb, and after one space what it takes.
    pub fn parse(line: &str) -> Result<Step, String> {
        let (verb, rest) = line.trim_start().split_once(' ').unwrap_or((line.trim(), ""));
        let arg = rest.trim();
        let wrong = |why: &str| format!("step `{line}`: {why} (steps: {GRAMMAR})");
        let target = || match (arg.strip_prefix("text="), numbers(arg).as_deref()) {
            (Some(""), _) | (None, _) if arg.is_empty() || arg == "text=" => Err(wrong("nothing to touch")),
            (Some(text), _) => Ok(Target::Text(text.to_owned())),
            (None, Some([x, y])) => Ok(Target::Point(*x, *y)),
            (None, _) => Ok(Target::Text(arg.to_owned())),
        };
        let alone = |s: Step| if arg.is_empty() { Ok(s) } else { Err(wrong("takes nothing after it")) };
        match verb {
            "observe" => alone(Step::Observe),
            "back" => alone(Step::Back),
            "screenshot" => Ok(Step::Screenshot((!arg.is_empty()).then(|| arg.to_owned()))),
            "tap" => target().map(Step::Tap),
            "hold" => target().map(Step::Hold),
            "swipe" => {
                let (from, to, ms) = match numbers(arg).as_deref() {
                    Some([a, b, c, d]) => ((*a, *b), (*c, *d), SWIPE_MS as f32),
                    Some([a, b, c, d, ms]) => ((*a, *b), (*c, *d), *ms),
                    _ => return Err(wrong("takes two points and maybe a time")),
                };
                if ms.fract() != 0.0 || !(1.0..=MAX_SWIPE_MS as f32).contains(&ms) {
                    return Err(wrong(&format!("the time is whole milliseconds from 1 to {MAX_SWIPE_MS}")));
                }
                Ok(Step::Swipe { from, to, ms: ms as u32 })
            }
            // As given, its spaces too: they are typed.
            "text" if !rest.is_empty() => Ok(Step::Text(rest.to_owned())),
            "text" => Err(wrong("nothing to type")),
            "network" => network(arg).map_err(|why| wrong(&why)),
            _ => Err(wrong("there is no such step")),
        }
    }

    /// The step for the program; `png` is where a screenshot's picture goes.
    pub fn to_json(&self, png: &str) -> Value {
        let touch = |verb: &str, t: &Target| match t {
            Target::Text(s) => json!({"do": verb, "text": s}),
            Target::Point(x, y) => json!({"do": verb, "x": x, "y": y}),
        };
        match self {
            Step::Observe => json!({"do": "observe"}),
            Step::Screenshot(_) => json!({"do": "screenshot", "path": png}),
            Step::Tap(t) => touch("tap", t),
            Step::Hold(t) => touch("hold", t),
            Step::Swipe { from, to, ms } => json!({"do": "swipe", "x": from.0, "y": from.1, "to_x": to.0, "to_y": to.1, "ms": ms}),
            Step::Text(s) => json!({"do": "text", "text": s}),
            Step::Back => json!({"do": "back"}),
            Step::Network { shape, .. } => json!({"do": "network", "shape": shape}),
        }
    }
}

/// What a `network` step takes after its verb.
fn network(arg: &str) -> Result<Step, String> {
    let mut asked = serde_json::Map::new();
    match arg {
        "" => return Err("says nothing of the network".into()),
        // The network alone: what else shapes it is kept, so each undoes the other.
        "offline" | "online" => {
            asked.insert("offline".into(), json!(arg == "offline"));
        }
        word if !word.contains(['=', ' ']) => {
            asked.insert("preset".into(), json!(word));
        }
        fields => {
            for field in fields.split_whitespace() {
                let (name, value) = field.split_once('=').ok_or_else(|| format!("`{field}` isn't FIELD=VALUE"))?;
                let value = serde_json::from_str(value).unwrap_or_else(|_| json!(value));
                if asked.insert(name.into(), value).is_some() {
                    return Err(format!("`{name}` is there twice"));
                }
            }
        }
    }
    Ok(Step::Network { asked: Value::Object(asked), shape: None })
}

/// The steps of a call.
/// `dns`: `{hosts?: {NAME: ADDRESS}, servers?: [ADDRESS or ADDRESS:PORT]}`, as the lines `host NAME ADDRESS` and
/// `server ADDRESS:PORT` that the app's process reads; `None` when it says nothing.
pub fn dns(value: &Value) -> Result<Option<String>, String> {
    let shape = "`dns` is {hosts?: {NAME: ADDRESS}, servers?: [ADDRESS or ADDRESS:PORT]}";
    let object = match value {
        Value::Null => return Ok(None),
        Value::Object(o) => o,
        v => return Err(format!("{shape}, not {v}")),
    };
    if let Some(key) = object.keys().find(|k| !matches!(k.as_str(), "hosts" | "servers")) {
        return Err(format!("{shape}: there is no `{key}`"));
    }
    let mut lines = String::new();
    match value.get("hosts") {
        None | Some(Value::Null) => {}
        Some(Value::Object(hosts)) => {
            for (name, address) in hosts {
                let label = |l: &str| (1..64).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
                if name.len() > 253 || !name.strip_suffix('.').unwrap_or(name).split('.').all(label) {
                    return Err(format!("`dns.hosts`: {name:?} isn't a name (write one that isn't ASCII in its xn-- form)"));
                }
                let address: std::net::IpAddr = address
                    .as_str()
                    .and_then(|a| a.parse().ok())
                    .ok_or_else(|| format!("`dns.hosts`: {name} has {address}, not an IP address"))?;
                lines.push_str(&format!("host {name} {address}\n"));
            }
        }
        Some(v) => return Err(format!("`dns.hosts` maps names to addresses, not {v}")),
    }
    match value.get("servers") {
        None | Some(Value::Null) => {}
        Some(Value::Array(servers)) => {
            for server in servers {
                use std::net::{IpAddr, SocketAddr};
                let at = server
                    .as_str()
                    .and_then(|s| s.parse::<SocketAddr>().ok().or_else(|| s.parse::<IpAddr>().ok().map(|a| SocketAddr::new(a, 53))))
                    .filter(|a| a.port() != 0)
                    .ok_or_else(|| format!("`dns.servers` holds addresses such as 192.0.2.1 or 127.0.0.1:5353, not {server}"))?;
                lines.push_str(&format!("server {at}\n"));
            }
        }
        Some(v) => return Err(format!("`dns.servers` is a list of addresses, not {v}")),
    }
    Ok((!lines.is_empty()).then_some(lines))
}

pub fn parse_steps(lines: &[String]) -> Result<Vec<Step>, String> {
    if lines.len() > MAX_STEPS {
        return Err(format!("{} steps, and a run does {MAX_STEPS} at most", lines.len()));
    }
    lines.iter().map(|l| Step::parse(l)).collect()
}

/// Something the app asked for that nothing real answered.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct StoodIn {
    /// `service` (a call of a system service, which got its type's default), `native` (a framework function that did
    /// nothing), `library` (the app's own, which doesn't load on this host) or `outside` (another app, a dialog, the network).
    pub kind: String,
    pub name: String,
    /// The app's innermost line in the call that asked first; none when the framework did, or for a `native`.
    #[serde(default)]
    pub from: Option<String>,
}

impl StoodIn {
    /// A library of the app's own, by its file name.
    pub fn library(file: &str) -> StoodIn {
        StoodIn { kind: "library".into(), name: file.into(), from: None }
    }

    pub fn harmless(&self) -> Option<&'static str> {
        let head = self.name.find(": ").map(|at| &self.name[..=at]);
        REVIEWED.iter().find(|r| r.0 == self.kind && (r.1 == self.name || Some(r.1) == head)).map(|r| r.2)
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({"kind": self.kind, "name": self.name});
        if let Some(from) = &self.from {
            v["from"] = json!(from);
        }
        if let Some(why) = self.harmless() {
            v["harmless"] = json!(why);
        }
        v
    }
}

/// Stand-ins that change nothing an app or its screen shows, as (kind, name, why). An entry is here because what the
/// framework does with the answer was read, in the sources of Android 15 and the code of Android 16, and never because
/// of its name alone. A name that ends in a colon stands for any that starts so. Anything not here makes a run inexact.
pub const REVIEWED: &[(&str, &str, &str)] = &[
    (
        "native",
        "android.app.Activity.getDlWarning",
        "none: read only to warn, in a debuggable app, of trouble with its own native libraries, which are listed themselves",
    ),
    ("native", "android.app.ActivityThread.nInitZygoteChildHeapProfiling", "returns nothing: lets a heap profiler attach"),
    (
        "native",
        "android.hardware.OverlayProperties.nGetDestructor",
        "the function that frees an object: the object is a stand-in too, with nothing to free",
    ),
    ("native", "android.net.NetworkUtils.getBoundNetworkHandleForProcess", "0: the process is bound to no network, and there is none"),
    ("native", "android.os.GraphicsEnvironment.hintActivityLaunch", "returns nothing: allows the driver's statistics to be sent"),
    (
        "native",
        "android.os.GraphicsEnvironment.isDebuggable",
        "false: read only to pick GPU debug layers and drivers, which the unset settings turn off either way",
    ),
    ("native", "android.os.GraphicsEnvironment.setGpuStats", "returns nothing: the driver's name and version for statistics"),
    ("native", "android.os.GraphicsEnvironment.setLayerPaths", "returns nothing: where to look for GPU debug layers"),
    ("native", "android.os.Process.getProcessGroup", "0: read only to name a thread's scheduling group in a trace of slow messages"),
    ("native", "android.os.Process.setArgV0Native", "returns nothing: the process's name in a process list"),
    (
        "native",
        "android.os.Process.setThreadPriority",
        "returns nothing: how much of the processor a thread gets, which changes when work is done and not what",
    ),
    ("native", "android.os.Trace.nativeIsTagEnabled", "false: no trace is being taken, so nothing is written to one"),
    ("native", "android.tracing.perfetto.DataSource.nativeCreate", "a handle only the other tracing functions take"),
    (
        "native",
        "android.tracing.perfetto.DataSource.nativeRegisterDataSource",
        "returns nothing: offers a source of traces, and no trace is taken",
    ),
    ("native", "android.tracing.perfetto.Producer.nativePerfettoProducerInit", "returns nothing: connects to the tracing service"),
    ("native", "android.util.StatsLog.writeImpl", "returns nothing: one event for the statistics log"),
    (
        "native",
        "android.view.DisplayEventReceiver.nativeGetDisplayEventReceiverFinalizer",
        "the function that frees an object: the object is a stand-in too, with nothing to free",
    ),
    (
        "native",
        "android.view.DisplayEventReceiver.nativeGetLatestVsyncEventData",
        "none: a late frame then keeps the times it has, and frames here come from a timer, not from the screen",
    ),
    (
        "native",
        "android.view.DisplayEventReceiver.nativeInit",
        "a handle only the receiver's other functions take: frames here come from a timer, not from the screen",
    ),
    (
        "native",
        "android.view.InputChannel.nativeDispose",
        "returns nothing: closes a channel that was never open, since a step's touches and keys go to the window itself",
    ),
    (
        "native",
        "android.view.InputChannel.nativeGetFinalizer",
        "the function that frees an object: the object is a stand-in too, with nothing to free",
    ),
    (
        "native",
        "android.view.InputEventReceiver.nativeDispose",
        "returns nothing: closes a receiver that was never open, since a step's touches and keys go to the window itself",
    ),
    (
        "native",
        "android.view.InputEventReceiver.nativeInit",
        "a handle only the receiver's other functions take: a step's touches and keys go to the window itself",
    ),
    (
        "native",
        "android.view.SurfaceControl.nativeCreateTransaction",
        "a handle only the other surface functions take, and each of those is listed itself when called",
    ),
    (
        "native",
        "android.view.SurfaceControl.nativeGetNativeSurfaceControlFinalizer",
        "the function that frees an object: the object is a stand-in too, with nothing to free",
    ),
    (
        "native",
        "android.view.SurfaceControl.nativeGetNativeTransactionFinalizer",
        "the function that frees an object: the object is a stand-in too, with nothing to free",
    ),
    (
        "native",
        "android.view.SurfaceControl.nativeSetTransformHint",
        "returns nothing: how a turned screen's buffers are turned, and this one never turns",
    ),
    (
        "native",
        "android.view.SurfaceSession.nativeCreate",
        "a handle only the other surface functions take, and each of those is listed itself when called",
    ),
    (
        "native",
        "android.view.SurfaceSession.nativeDestroy",
        "returns nothing: frees a session that is a stand-in too, with nothing to free",
    ),
    ("native", "com.android.internal.os.BinderInternal.handleGc", "returns nothing: binder's own count after a garbage collection"),
    (
        "native",
        "com.android.internal.os.ClassLoaderFactory.createClassloaderNamespace",
        "none, which is success: where native libraries may be loaded from, and the app's are listed themselves",
    ),
    (
        "native",
        "com.android.internal.os.DebugStore.beginEventNative",
        "0: the number of a note about a broadcast or a service, for a report of a hung app, given back only when it ends",
    ),
    ("native", "com.android.internal.os.DebugStore.endEventNative", "returns nothing: the end of such a note"),
    ("native", "com.android.internal.os.DebugStore.recordEventNative", "returns nothing: a note for a report of a hung app"),
    (
        "outside",
        "a broadcast nothing here receives:",
        "the sender isn't told who received it, and a phone that lacks the other app does the same",
    ),
    (
        "service",
        "android.app.IActivityClientController.activityIdle",
        "returns nothing: says the activity has nothing left to do, after which a system stops the ones below, as the program does itself",
    ),
    (
        "service",
        "android.app.IActivityClientController.reportSizeConfigurations",
        "returns nothing: which size changes restart the activity, and the screen's size never changes",
    ),
    ("service", "android.app.IActivityClientController.setTaskDescription", "returns nothing: the app's card among the recent apps"),
    (
        "service",
        "android.app.IActivityManager.attachApplication",
        "returns nothing: asks the system to start the app in this process, which the program does itself",
    ),
    ("service", "android.app.IActivityManager.finishAttachApplication", "returns nothing: says the app has started"),
    (
        "service",
        "android.app.IActivityManager.publishContentProviders",
        "returns nothing: offers the app's providers to other apps, after they were installed in this process",
    ),
    ("service", "android.app.IActivityManager.setRenderThread", "returns nothing: the drawing thread's scheduling"),
    ("service", "android.content.pm.IPackageManager.notifyDexLoad", "returns nothing: which dex files to compile ahead of time"),
    (
        "service",
        "android.hardware.display.IDisplayManager.registerCallbackWithEventMask",
        "returns nothing: asks to be told when a screen comes, goes or changes, and none does",
    ),
    (
        "service",
        "android.hardware.input.IInputManager.getVelocityTrackerStrategy",
        "none: the framework then uses its own way of measuring a swipe's speed, as on a phone where nobody set another",
    ),
    (
        "service",
        "android.hardware.input.IInputManager.registerInputDevicesChangedListener",
        "returns nothing: asks to be told when an input device comes, goes or changes, and none does",
    ),
    (
        "service",
        "android.media.IAudioService.areNavigationRepeatSoundEffectsEnabled",
        "false: whether a held arrow key clicks, and nothing is heard",
    ),
    ("service", "android.media.IAudioService.playSoundEffect", "returns nothing: a click's sound"),
    (
        "service",
        "android.net.IConnectivityManager.getEnabledConnectivityManagerFeatures",
        "0: whether the app says which news of a network it listens to, and there is no news",
    ),
    (
        "service",
        "android.os.INetworkManagementService.setUidCleartextNetworkPolicy",
        "returns nothing: a rule for network traffic, and there is none",
    ),
    ("service", "android.os.IVibratorManagerService.performHapticFeedback", "returns nothing: a vibration"),
    (
        "service",
        "android.view.IGraphicsStats.requestBufferForProcess",
        "none: a buffer for frame time statistics, and the framework goes on without one",
    ),
    (
        "service",
        "android.view.IWindowSession.onRectangleOnScreenRequested",
        "returns nothing: where a screen magnifier should look, and there is none",
    ),
    (
        "service",
        "android.view.IWindowSession.reportSystemGestureExclusionChanged",
        "returns nothing: where the system's own swipes must not start, and a step's touches go to the window",
    ),
    (
        "service",
        "android.view.IWindowSession.setOnBackInvokedCallbackInfo",
        "returns nothing: what a back swipe calls. The window keeps it too, and the back step's key calls it there",
    ),
    (
        "service",
        "android.view.accessibility.IAccessibilityManager.addAccessibilityInteractionConnection",
        "no window id: how the system asks an app for its nodes, and `observe` asks the views themselves",
    ),
    (
        "service",
        "android.view.accessibility.IAccessibilityManager.removeAccessibilityInteractionConnection",
        "returns nothing: the window is not asked for its nodes any more, and never was",
    ),
    (
        "service",
        "android.view.accessibility.IAccessibilityManager.sendAccessibilityEvent",
        "returns nothing: tells accessibility services what happened on the screen, and simee reads the screen instead",
    ),
    (
        "service",
        "android.view.accessibility.IAccessibilityManager.setAccessibilityWindowAttributes",
        "returns nothing: a window's title and languages for accessibility services",
    ),
    (
        "service",
        "com.android.internal.app.IVoiceInteractionManagerService.notifyActivityEventChanged",
        "returns nothing: tells the voice assistant of an activity",
    ),
    (
        "service",
        "com.android.internal.inputmethod.IImeTracker.onCancelled",
        "returns nothing: a record of how a request for the keyboard ended",
    ),
    (
        "service",
        "com.android.internal.inputmethod.IImeTracker.onProgress",
        "returns nothing: a record of how far a request for the keyboard got",
    ),
    (
        "service",
        "com.android.internal.inputmethod.IImeTracker.onStart",
        "a name for the record of a request for the keyboard, which is listed itself",
    ),
    (
        "service",
        "com.android.internal.view.IInputMethodManager.isImeTraceEnabled",
        "false: whether the keyboard's service is recording a trace, and there is none",
    ),
];

/// The reviewed ones as the program's strict run reads them: `kind name`, one a line.
pub fn reviewed() -> String {
    REVIEWED.iter().map(|(kind, name, _)| format!("{kind} {name}\n")).collect()
}

/// What a step did, as the program wrote it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct StepResult {
    pub ok: bool,
    pub ms: u64,
    /// Where a tap or a hold touched.
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub error: Option<String>,
    /// The app threw: on a device it would be gone.
    pub crashed: bool,
    /// The app's activities, the one on the screen last.
    pub activities: Vec<String>,
    /// The app left the screen: a device would show its home screen.
    pub home: bool,
    /// The screen, as the app has it turned; 0 of a program that didn't say.
    pub width: u32,
    pub height: u32,
    /// What the top window says, its texts and descriptions in order.
    pub texts: Vec<String>,
    /// The top window as `uiautomator dump` writes it, for `observe`.
    pub xml: Option<String>,
    pub stood_in: Vec<StoodIn>,
    /// Of a run whose network is shaped.
    pub net: Option<NetSeen>,
}

impl StepResult {
    /// The screen's size: upright, unless the app has it turned.
    #[must_use]
    pub fn screen(&self) -> (u32, u32) {
        if self.width > self.height { (HEIGHT, WIDTH) } else { (WIDTH, HEIGHT) }
    }
}

/// How the app came up.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Started {
    pub package: String,
    pub activity: String,
    pub ms: u64,
    pub stood_in: Vec<StoodIn>,
}

/// What a run's results file says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub started: Option<Started>,
    pub steps: Vec<StepResult>,
    /// What threw outside a step, with its stack.
    pub failed: Option<(String, String)>,
    /// What was answered before a run that failed outside a step had an activity to tell it of.
    pub before_failing: Vec<StoodIn>,
    /// The stand-in that ended a strict run.
    pub refused: Option<StoodIn>,
    pub done: bool,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Started(Started),
    Step(StepResult),
    Failed {
        error: String,
        stack: String,
        stood_in: Vec<StoodIn>,
    },
    Refused {
        stood_in: StoodIn,
    },
    /// The runner couldn't set the framework up: its one record of that, as `host_test` has it.
    Finished {
        #[serde(default)]
        stack: String,
    },
    Done,
}

/// Reads a results file. A line that is no record is passed over: a kill can tear the last one.
pub fn parse(results: &str) -> Report {
    let mut r = Report::default();
    for event in results.lines().filter_map(|l| serde_json::from_str::<Event>(l).ok()) {
        match event {
            Event::Started(s) => r.started = Some(s),
            Event::Step(s) => r.steps.push(s),
            Event::Failed { error, stack, stood_in } => {
                r.failed = Some((error, stack));
                r.before_failing = stood_in;
            }
            Event::Refused { stood_in } => r.refused = Some(stood_in),
            Event::Finished { stack } => {
                r.failed = Some((format!("the framework didn't load: {}", stack.lines().next().unwrap_or("no reason given")), stack));
            }
            Event::Done => r.done = true,
        }
    }
    r
}

/// The library a throwable's text says is missing, by its name in the APK: `... couldn't find "libx.so"`, or
/// `"libx.dylib"` on a Mac.
pub fn missing_library(text: &str) -> Option<String> {
    let name = text.split_once("couldn't find \"")?.1.split('"').next()?;
    let name = name.strip_suffix(".so").or_else(|| name.strip_suffix(".dylib"))?;
    Some(format!("{name}.so"))
}

/// The exit code of a process that the loader of the app's native libraries ended (`emu-elfload`).
const LOADER_ENDED: i32 = 97;

/// Why the loader ended the process, by the last thing it wrote: `libx.so called function y, which the host doesn't have`.
pub fn loader_said<'a>(ending: &Ending, output: &'a str) -> Option<&'a str> {
    let ended = matches!(ending, Ending::Exited { code: LOADER_ENDED });
    ended.then(|| output.lines().rev().find_map(|l| l.strip_prefix("loader: ")))?
}

impl Report {
    /// How the run ended: `done` (every step worked), `step_failed`, `crashed` (the app threw), `not_started`,
    /// `refused` (a strict run), or what ended the process: `timeout`, `exit`, `crash`.
    pub fn status(&self, ending: &Ending, steps: usize) -> &'static str {
        if self.refused.is_some() {
            return "refused";
        }
        if self.steps.iter().any(|s| s.crashed) {
            return "crashed";
        }
        if self.steps.iter().any(|s| !s.ok) {
            return "step_failed";
        }
        match ending {
            Ending::Completed if self.done && self.failed.is_some() => {
                if self.started.is_some() {
                    "crashed"
                } else {
                    "not_started"
                }
            }
            Ending::Completed if self.done && self.started.is_some() && self.steps.len() == steps => "done",
            Ending::TimedOut { .. } => "timeout",
            Ending::Crashed { .. } => "crash",
            _ => "exit",
        }
    }

    /// Why the run isn't `done`, in a sentence.
    pub fn error(&self, ending: &Ending, steps: &[String]) -> Option<String> {
        let at = |i: usize| steps.get(i).map_or_else(|| "a step".to_owned(), |s| format!("step {} (`{s}`)", i + 1));
        let reached = || if self.started.is_none() { "while the app started".to_owned() } else { format!("in {}", at(self.steps.len())) };
        let bad = self.steps.iter().position(|s| !s.ok);
        let status = self.status(ending, steps.len());
        let text = match status {
            "done" => return None,
            "refused" => {
                let s = self.refused.as_ref()?;
                let from = s.from.as_ref().map(|f| format!(", asked by {f}")).unwrap_or_default();
                format!("strict: {} this got only a stand-in's answer, which nobody has reviewed: {} {}{from}", reached(), s.kind, s.name)
            }
            "step_failed" | "crashed" if bad.is_some() => {
                let i = bad?;
                format!("{}: {}", at(i), self.steps[i].error.as_deref().unwrap_or("it failed"))
            }
            "not_started" => format!("the app didn't start: {}", self.failed.as_ref()?.0),
            "crashed" => format!("the app failed after it started: {}", self.failed.as_ref()?.0),
            "timeout" => format!("the run hit its deadline {}", reached()),
            "crash" => format!("the runtime ended with a signal {}", reached()),
            _ => format!("the process ended {}", reached()),
        };
        let whole = [Some(text.as_str()), self.failed.as_ref().map(|f| f.1.as_str())];
        let library = whole.into_iter().flatten().find_map(missing_library);
        Some(match library {
            Some(l) => format!("the app needs its own native library {l}, which doesn't load on this host (issue 5573); {text}"),
            None => text,
        })
    }

    /// Everything that stood in, in the order it was first asked for.
    pub fn stood_in(&self) -> impl Iterator<Item = &StoodIn> {
        let started = self.started.iter().flat_map(|s| &s.stood_in);
        started.chain(self.steps.iter().flat_map(|s| &s.stood_in)).chain(&self.before_failing).chain(&self.refused)
    }

    /// Whether nothing stood in but what is known to change nothing.
    pub fn exact(&self) -> bool {
        self.stood_in().all(|s| s.harmless().is_some())
    }
}

#[cfg(test)]
#[path = "host_app_tests.rs"]
mod tests;
