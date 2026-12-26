//! A foldable's hinge, as stock's `FoldableModel` drives it: the console's `fold`, `unfold` and
//! `posture <id>` (and `sensor set hinge-angle0`) move the hinge angle the guest's sensors HAL
//! reports, the posture follows from the angle, and at the AVD's fold posture the device shows
//! only its folded screen (`hw.displayRegion.0.1.*`: a fold-in's outer screen, one side of a
//! dual-screen).
//!
//! Stock gives a Pixel Fold its outer screen as a second display; simee's board has one, so a
//! folded device's display is forced to the folded screen's size (`wm size`), and readers of the
//! scanout (the display socket, screenshots) see only where the guest then draws it
//! ([`FrameStore::request_view`]: once the guest reports laying out at that size, from its next
//! frame; touches on it land there too). Those frames are that region at the
//! scanout's scale (a Pixel Fold's 949x1840), not the 1080x2092 the guest lays out for: the API
//! maps its points (`tap`, uiautomator's bounds) from the one to the other.
//!
//! The forced size is the guest's (`/data`), so it would outlive the emulator: emu resets it
//! before it stops ([`Foldable::release`]), and a size it couldn't reset (a crash, a guest powered
//! off, adb offline) stays recorded in `<avd>/simee/` ([`OVERRIDE_MARKER`]) and is reset at the next
//! unfold, stop or boot. A size
//! simee didn't set (a user's, a test harness's `wm size`) is never reset.
//!
//! What the guest is told besides, as stock tells it: an image that follows the hinge with its
//! own device states (a Pixel Fold's `data/misc/pixel_fold`, sent at boot as
//! `androidboot.qemu.device_state`) gets nothing more; any other foldable gets the
//! `device_posture` and `display_features` global settings Jetpack WindowManager's emulator
//! support reads, over adb, as stock sends them.
//!
//! Builds and tests on any host; every board `emu` boots a guest on serves it.
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use emu_vmm::display::FrameStore;
use emu_vmm::pipe::misc::GuestEvent;
use sim_core::fold::{Hinge, Rect, StockPosture, ViewState};

/// Runs shell commands in the guest, in order (stock's `AdbInterface`), without waiting: the
/// receiver says, once they have run, whether every one succeeded.
pub type GuestShell = Arc<dyn Fn(Vec<String>) -> Receiver<bool> + Send + Sync>;

/// The file in `<avd>/simee/` that says the guest's display size is forced by simee (it holds the
/// `wm size` sent): present from a fold until the guest has reset the size and written that out.
pub const OVERRIDE_MARKER: &str = "fold-wm-size";

/// What [`Foldable::release`] runs in the guest: the reset, then, once SettingsProvider has
/// written `display_size_forced` (200 ms after a change), a `sync`. Without it the stop loses both
/// files' renames to the guest's journal (measured on a Pixel Fold, API 36: the size was back at
/// the next boot), and WindowManager reads either at boot.
pub const RELEASE_COMMAND: &str = "wm size reset && sleep 1 && sync";

/// How long after a reset the guest has written it, so that a `sync` keeps it ([`RELEASE_COMMAND`]).
const RESET_SETTLE: Duration = Duration::from_secs(1);

/// How long [`Foldable::release`] waits for [`RELEASE_COMMAND`] before the emulator stops.
const RELEASE_WAIT: Duration = Duration::from_secs(4);

/// The guest's display size as far as it is ours: whether a fold forced it and it still has to be
/// reset, mirrored in `marker`.
#[derive(Default)]
struct ForcedSize {
    /// [`OVERRIDE_MARKER`] in the AVD's state dir, so a boot after a crash knows to reset it.
    marker: Option<PathBuf>,
    /// Forced by us, and no reset known to have worked since.
    ours: bool,
    /// A reset is on its way to the guest.
    resetting: bool,
    /// Counts the sizes and resets sent, so that a late answer to an old reset changes nothing.
    turn: u64,
}

impl ForcedSize {
    fn force(&mut self, size: &str) {
        self.turn += 1;
        (self.ours, self.resetting) = (true, false);
        if let Some(marker) = &self.marker {
            let _ = marker.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(marker, size));
        }
    }

    /// A reset goes out: the turn to answer it with ([`ForcedSize::answered`]).
    fn reset_sent(&mut self) -> u64 {
        self.turn += 1;
        self.resetting = true;
        self.turn
    }

    /// The reset of `turn` worked and the guest wrote it out, or didn't. Nothing if a size or
    /// another reset was sent since.
    fn answered(&mut self, turn: u64, reset: bool) {
        if turn != self.turn {
            return;
        }
        self.resetting = false;
        if reset {
            self.ours = false;
            if let Some(marker) = &self.marker {
                let _ = std::fs::remove_file(marker);
            }
        }
    }
}

pub struct Foldable {
    hinge: Hinge,
    /// The unfolded screen.
    screen: (u32, u32),
    angle: Mutex<f32>,
    sensors: Arc<emu_vmm::pipe::sensors::Sensors>,
    /// Whether the guest follows the hinge through its own device states (a Pixel Fold image):
    /// stock then sends it no posture ("no need to send posture to pixel_fold device").
    guest_device_states: bool,
    shell: Option<GuestShell>,
    display: Option<Arc<FrameStore>>,
    /// Sent once the guest has booted, before its posture: the device's skin overlays.
    boot_commands: Vec<String>,
    size: Arc<Mutex<ForcedSize>>,
    /// [`RESET_SETTLE`], but for tests.
    settle: Duration,
}

impl Foldable {
    /// The hinge `hinge` on a `screen` (width, height); the hinge sensor starts at its default.
    pub fn new(hinge: Hinge, screen: (u32, u32), sensors: Arc<emu_vmm::pipe::sensors::Sensors>, guest_device_states: bool) -> Foldable {
        let angle = hinge.default;
        sensors.set("hinge-angle0", vec![angle]);
        Foldable {
            hinge,
            screen,
            angle: Mutex::new(angle),
            sensors,
            guest_device_states,
            shell: None,
            display: None,
            boot_commands: Vec::new(),
            size: Arc::default(),
            settle: RESET_SETTLE,
        }
    }

    /// Records the forced size in `marker` ([`OVERRIDE_MARKER`]); one already there is a size a
    /// previous run left forced, which the next boot resets.
    pub fn with_override_marker(self, marker: PathBuf) -> Foldable {
        *self.size() = ForcedSize { ours: marker.is_file(), marker: Some(marker), ..ForcedSize::default() };
        self
    }

    fn size(&self) -> MutexGuard<'_, ForcedSize> {
        self.size.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the guest's display size is ours to reset: forced, or not yet known to be reset.
    pub fn overridden(&self) -> bool {
        self.size().ours
    }

    /// Commands the guest gets once it has booted, before its posture.
    pub fn with_boot_commands(mut self, commands: Vec<String>) -> Foldable {
        self.boot_commands = commands;
        self
    }

    /// Commands the guest settings go through.
    pub fn with_shell(mut self, shell: GuestShell) -> Foldable {
        self.shell = Some(shell);
        self
    }

    /// The scanout whose readers see only the folded screen while folded.
    pub fn with_display(mut self, display: Option<Arc<FrameStore>>) -> Foldable {
        self.display = display;
        self.apply_view();
        self
    }

    pub fn hinge(&self) -> &Hinge {
        &self.hinge
    }

    pub fn angle(&self) -> f32 {
        *self.angle.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn posture(&self) -> StockPosture {
        self.hinge.posture_at(self.angle())
    }

    pub fn folded(&self) -> bool {
        self.hinge.folded_at(self.angle())
    }

    /// Where on the scanout the device shows now: the folded screen while folded, else all of it.
    pub fn visible(&self) -> Rect {
        self.hinge.visible(self.angle(), self.screen)
    }

    /// The display size the guest lays out for now.
    pub fn logical_size(&self) -> (u32, u32) {
        self.hinge.logical_size(self.angle(), self.screen)
    }

    /// Moves the hinge to `angle` (within its range): the sensor, then, if the posture changed,
    /// the screen and the guest's settings. Unfolded, a reset that failed goes out again.
    pub fn set_angle(&self, angle: f32) -> Result<StockPosture, String> {
        let (lo, hi) = self.hinge.range;
        if !(lo..=hi).contains(&angle) {
            return Err(format!("hinge angle {angle} is outside {lo}-{hi}"));
        }
        // Held while the guest is told, so two changes reach it in the order they were made.
        let mut a = self.angle.lock().unwrap_or_else(|e| e.into_inner());
        let (posture, folded) = (self.hinge.posture_at(*a), self.hinge.folded_at(*a));
        *a = angle;
        self.sensors.set("hinge-angle0", vec![angle]);
        let now = self.hinge.posture_at(angle);
        let folds = self.hinge.folded_at(angle) != folded;
        if folds {
            self.request_view_at(angle);
        }
        let owes_reset = !self.hinge.folded_at(angle) && {
            let size = self.size();
            size.ours && !size.resetting
        };
        if now != posture || folds || owes_reset {
            self.tell_guest(angle, folds || owes_reset);
        }
        Ok(now)
    }

    /// Jumps the hinge to `posture`'s angle.
    pub fn set_posture(&self, posture: StockPosture) -> Result<f32, String> {
        let angle = self.hinge.angle_for(posture).ok_or_else(|| format!("Posture {} not supported", posture.id()))?;
        self.set_angle(angle)?;
        Ok(angle)
    }

    /// `fold`: to the posture that shows the folded screen.
    pub fn fold(&self) -> Result<f32, String> {
        self.set_posture(self.hinge.fold_at)
    }

    /// `unfold`: open flat.
    pub fn unfold(&self) -> Result<f32, String> {
        self.set_posture(StockPosture::Open)
    }

    /// Tells the guest what holds at `angle`: the display size when the fold changed it (`resize`):
    /// forced while folded, else reset if we forced it; and [`Foldable::posture_settings`].
    fn tell_guest(&self, angle: f32, resize: bool) {
        if resize && self.hinge.folded_at(angle) {
            let (w, h) = self.hinge.logical_size(angle, self.screen);
            let size = format!("{w}x{h}");
            self.size().force(&size);
            self.send(vec![format!("wm size {size}")]);
        } else if resize && self.overridden() {
            self.reset_size();
        }
        self.send(self.posture_settings(angle));
    }

    /// Resets the size we forced. It stays ours, and recorded, until the guest has done it and
    /// written it out: the reset may fail (adb offline), and a stop right after it would lose it.
    /// The wait is on a thread of its own, so a fold that follows goes out at once.
    fn reset_size(&self) {
        let Some(shell) = self.shell.clone() else { return };
        let turn = self.size().reset_sent();
        // Alone, so that its answer is about nothing else.
        let ran = shell(vec!["wm size reset".to_owned()]);
        let (size, settle) = (self.size.clone(), self.settle);
        let _ = std::thread::Builder::new().name("fold-reset".into()).spawn(move || {
            let current = || size.lock().unwrap_or_else(PoisonError::into_inner);
            let mut reset = ran.recv() == Ok(true);
            if reset {
                std::thread::sleep(settle);
                let latest = current().turn == turn;
                reset = latest && shell(vec!["sync".to_owned()]).recv() == Ok(true);
            }
            current().answered(turn, reset);
        });
    }

    /// For an image that doesn't follow the hinge itself, the settings stock's
    /// `sendPostureToSystem` writes: the posture at `angle`, and where the fold or hinge is.
    fn posture_settings(&self, angle: f32) -> Vec<String> {
        let mut out = Vec::new();
        if !self.guest_device_states {
            out.push(format!("settings put global device_posture {}", self.hinge.posture_at(angle).id()));
            if let Some(feature) = self.hinge.display_feature() {
                out.push(format!("settings put global display_features {feature}"));
            }
        }
        out
    }

    /// Tells the guest the current state once it has booted, after the boot commands: folded, its
    /// size is forced again; unfolded, a size we left forced (a reboot, a crash) is reset, and any
    /// other is left alone.
    pub fn announce(&self) {
        let a = self.angle.lock().unwrap_or_else(|e| e.into_inner());
        self.send(self.boot_commands.clone());
        self.tell_guest(*a, true);
    }

    /// Before the emulator stops, while the guest still runs: resets a display size we forced (also
    /// one whose reset the guest may not have written out yet), so
    /// the AVD's next boot (under any emulator) lays out for its own screen. Waits for it, up to
    /// [`RELEASE_WAIT`]; a reset that didn't happen stays recorded for the next boot.
    pub fn release(&self) {
        let _a = self.angle.lock().unwrap_or_else(|e| e.into_inner());
        let Some(shell) = self.shell.as_ref().filter(|_| self.overridden()) else { return };
        let turn = self.size().reset_sent();
        let reset = shell(vec![RELEASE_COMMAND.to_owned()]).recv_timeout(RELEASE_WAIT) == Ok(true);
        self.size().answered(turn, reset);
    }

    /// Whether readers see the layout for the hinge as it is now, or still the one before the
    /// last fold or turn while the guest catches up ([`FrameStore::view_waiting`]).
    pub fn view_state(&self) -> ViewState {
        if self.display.as_ref().is_some_and(|d| d.view_waiting()) { ViewState::Waiting } else { ViewState::Shown }
    }

    /// Where readers' view of the scanout is at `angle`: the folded screen's region, or all of it.
    fn view_at(&self, angle: f32) -> Option<emu_vmm::display::View> {
        let r = self.hinge.visible(angle, self.screen);
        self.hinge.folded_at(angle).then_some((r.x, r.y, r.width, r.height))
    }

    /// At once: before the guest runs, nothing to wait for.
    fn apply_view(&self) {
        if let Some(display) = &self.display {
            display.set_view(self.view_at(self.angle()));
        }
    }

    /// Once the guest lays out for `angle`'s size (#3056): readers keep the old view until it has
    /// drawn the new layout, rather than see the old layout cropped to the new view.
    fn request_view_at(&self, angle: f32) {
        let Some(display) = &self.display else { return };
        display.request_view(self.view_at(angle), self.hinge.logical_size(angle, self.screen));
        // A screen that draws nothing after the deadline still gets the view.
        let display = display.clone();
        let _ = std::thread::Builder::new().name("fold-view".into()).spawn(move || {
            std::thread::sleep(emu_vmm::display::VIEW_WAIT);
            display.tick_view();
        });
    }

    fn send(&self, commands: Vec<String>) {
        if let (Some(shell), false) = (&self.shell, commands.is_empty()) {
            drop(shell(commands));
        }
    }
}

/// Adds to a machine's guest events (`on_event`) that a foldable tells the guest its posture once it
/// has booted (stock sends it after boot).
pub fn announce_at_boot(on_event: &mut Option<GuestEvent>, fold: Option<&Arc<Foldable>>) {
    let Some(fold) = fold.cloned() else { return };
    let before = on_event.take();
    *on_event = Some(Arc::new(move |event: &str| {
        if let Some(f) = &before {
            f(event);
        }
        if event == "bootcomplete" {
            fold.announce();
        }
    }));
}

/// `fold`, `unfold`, `posture <id>` (stock's console syntax and replies).
pub fn console(fold: Option<&Foldable>, words: &[&str]) -> String {
    let Some(&cmd) = words.first() else { return String::new() };
    let Some(fold) = fold else { return "KO: Device is not foldable".into() };
    let done = |r: Result<f32, String>| match r {
        Ok(_) => "OK".to_string(),
        Err(e) => format!("KO: {e}"),
    };
    match (cmd, &words[1..]) {
        ("fold", []) => done(fold.fold()),
        ("fold", _) => "KO: Usage: \"fold\"".into(),
        ("unfold", []) => done(fold.unfold()),
        ("unfold", _) => "KO: Usage: \"unfold\"".into(),
        ("posture", [id]) => match id.parse::<u8>().ok().and_then(StockPosture::from_id) {
            Some(p) if p != StockPosture::Unknown => match fold.set_posture(p) {
                Ok(_) => "OK".into(),
                Err(_) => format!("KO: Posture {} not supported", p.id()),
            },
            _ => format!("KO: Posture {id} not supported"),
        },
        ("posture", _) => "KO: Usage: \"posture <posture_id>\" 1: closed, 2: half-open, 3: open, 4: flipped, 5: tent".into(),
        _ => String::new(),
    }
}

/// `fold status` (simee): the hinge angle, the posture, whether folded, the region shown, and
/// whether readers see it yet (`view: waiting` while a fold's view or a turn waits for the guest,
/// #3056: what the API's `fold` waits out before it returns).
pub fn status(fold: Option<&Foldable>) -> String {
    let Some(fold) = fold else { return "KO: Device is not foldable".into() };
    let r = fold.visible();
    format!(
        "angle: {}\r\nposture: {} ({})\r\nfolded: {}\r\nvisible: {}x{}+{}+{}\r\nsize: {}x{}\r\npostures: {}\r\nview: {}\r\nOK",
        fold.angle(),
        fold.posture().name(),
        fold.posture().id(),
        fold.folded(),
        r.width,
        r.height,
        r.x,
        r.y,
        fold.logical_size().0,
        fold.logical_size().1,
        fold.hinge().posture_list().iter().map(|p| p.id().to_string()).collect::<Vec<_>>().join(","),
        fold.view_state().name(),
    )
}

/// The AVD's hinge, if it has one, driving `sensors` and the readers' view of `display`; its guest
/// commands go, in order, through `adb -s emulator-<console_port> shell` (stock's `AdbInterface`
/// runs the SDK's adb the same way).
pub fn for_avd(
    avd: &emu_avd::Avd,
    sensors: Arc<emu_vmm::pipe::sensors::Sensors>,
    display: Option<Arc<FrameStore>>,
    console_port: u16,
) -> Option<Foldable> {
    let hinge = Hinge::from_config(|k| avd.get(k).map(str::to_owned))?;
    let (w, h, _) = avd.lcd();
    let adb = avd
        .sdk_root
        .as_ref()
        .map(|r| sim_core::exe::in_dir(&r.join("platform-tools"), "adb", sim_core::exe::Os::HOST))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| std::path::PathBuf::from("adb"));
    let serial = format!("emulator-{console_port}");
    let (tx, rx) = std::sync::mpsc::channel::<(Vec<String>, std::sync::mpsc::Sender<bool>)>();
    // One thread, so a fold and the unfold after it reach the guest in that order.
    let _ = std::thread::Builder::new().name("fold-guest".into()).spawn(move || {
        for (commands, done) in rx {
            let ok = commands.iter().fold(true, |ok, c| {
                let status = std::process::Command::new(&adb)
                    .args(["-s", &serial, "shell", c])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
                ok & status.is_ok_and(|s| s.success())
            });
            let _ = done.send(ok);
        }
    });
    let tx = Mutex::new(tx);
    let shell: GuestShell = Arc::new(move |commands| {
        let (done, ran) = std::sync::mpsc::channel();
        let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send((commands, done));
        ran
    });
    Some(
        Foldable::new(hinge, (w, h), sensors, guest_device_states(avd).is_some())
            .with_override_marker(emu_avd::state_dir(&avd.dir).join(OVERRIDE_MARKER))
            .with_shell(shell)
            .with_display(display)
            .with_boot_commands(skin_overlays(avd)),
    )
}

/// The device's skin overlays, which stock enables once the guest has booted ("Enable overlay
/// packages with name ending in ..."): on images that ship them (`DeviceSkinOverlay`), e.g. the
/// Pixel Fold's `com.android.internal.emulation.pixel_fold`, which gives the framework the fold's
/// `config_display_features` and the device states' postures that Jetpack WindowManager reads.
pub fn skin_overlays(avd: &emu_avd::Avd) -> Vec<String> {
    let device = avd.get("hw.device.name").map(str::trim).unwrap_or_default();
    let valid = !device.is_empty() && device.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if avd.image_feature("DeviceSkinOverlay") != Some(true) || !valid {
        return Vec::new();
    }
    ["com.android.internal.emulation", "com.android.systemui.emulation"].map(|p| format!("cmd overlay enable {p}.{device}")).to_vec()
}

/// The device states a Pixel Fold-style image follows its hinge with, when it has them: the image
/// asks for them (`DeviceStateOnBoot`) and ships a configuration for the AVD's device
/// (`hw.device.name`, e.g. `pixel_fold`, `pixel_9_pro_fold`).
pub fn guest_device_states(avd: &emu_avd::Avd) -> Option<String> {
    if avd.image_feature("DeviceStateOnBoot") != Some(true) {
        return None;
    }
    let device = avd.get("hw.device.name")?.trim();
    if device.is_empty() || device.contains(['/', '.']) {
        return None;
    }
    device_state_config(&avd.sysdir, device)
}

/// The device-state configuration a Pixel Fold image reads at boot (`androidboot.qemu.device_state`,
/// which its `init` writes to `/data/vendor/device_state_configuration.xml`): the file the image
/// ships for its device in `data/misc/<device>/devicestate/`, as stock sends it (one line).
pub fn device_state_config(sysdir: &std::path::Path, device: &str) -> Option<String> {
    let text = std::fs::read_to_string(sysdir.join("data/misc").join(device).join("devicestate/device_state_configuration.xml")).ok()?;
    let line: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    Some(line.join(""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::fold::{dual_screen, pixel_fold};

    fn sensors() -> Arc<emu_vmm::pipe::sensors::Sensors> {
        Arc::new(emu_vmm::pipe::sensors::Sensors::new(1 << 11))
    }

    fn recording(fold: Foldable) -> (Foldable, Arc<Mutex<Vec<String>>>) {
        recording_as(fold, true)
    }

    /// A shell that records what it's told and says it ran (`ok`) or failed.
    /// The wait after a reset never ends, unless a test sets `settle`.
    fn recording_as(mut fold: Foldable, ok: bool) -> (Foldable, Arc<Mutex<Vec<String>>>) {
        fold.settle = Duration::from_secs(3600);
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let s = seen.clone();
        let shell: GuestShell = Arc::new(move |c| {
            s.lock().expect("lock").extend(c);
            let (done, ran) = std::sync::mpsc::channel();
            let _ = done.send(ok);
            ran
        });
        (fold.with_shell(shell), seen)
    }

    fn take(seen: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        std::mem::take(&mut *seen.lock().expect("lock"))
    }

    /// Waits for what a reset's own thread does.
    fn until(what: &str, done: impl Fn() -> bool) {
        let limit = std::time::Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(std::time::Instant::now() < limit, "never: {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn fold_and_unfold_move_the_hinge_and_the_screen() {
        let s = sensors();
        let display = Arc::new(FrameStore::default());
        let pixels = vec![0u8; 2208 * 1840 * 4];
        emu_vmm::display::DisplaySink::present(&*display, 2208, 1840, 2208 * 4, 1, &pixels);
        let fold = Foldable::new(pixel_fold().hinge, (2208, 1840), s.clone(), true).with_display(Some(display.clone()));
        assert_eq!((fold.posture(), fold.folded(), display.geometry().0), (StockPosture::Open, false, 2208));
        assert_eq!(console(Some(&fold), &["fold"]), "OK");
        assert_eq!(s.get("hinge-angle0"), Some(vec![0.0]));
        assert!(fold.folded());
        // The outer screen's 1080x2092, drawn at the inner screen's height, centered.
        assert_eq!((fold.logical_size(), fold.visible()), ((1080, 2092), Rect { x: 629, y: 0, width: 949, height: 1840 }));
        assert_eq!((display.geometry().0, display.geometry().1, display.view_origin()), (949, 1840, (629, 0)));
        assert_eq!(console(Some(&fold), &["posture", "2"]), "OK");
        assert_eq!((fold.angle(), fold.folded(), display.geometry().0), (90.0, false, 2208));
        assert_eq!(console(Some(&fold), &["unfold"]), "OK");
        assert_eq!(fold.visible(), Rect { x: 0, y: 0, width: 2208, height: 1840 });
        assert!(status(Some(&fold)).starts_with("angle: 180\r\nposture: opened (3)\r\nfolded: false\r\nvisible: 2208x1840+0+0"));
    }

    #[test]
    fn fold_status_says_while_the_view_waits_for_the_guest() {
        let display = Arc::new(FrameStore::default());
        let pixels = vec![0u8; 2208 * 1840 * 4];
        emu_vmm::display::DisplaySink::present(&*display, 2208, 1840, 2208 * 4, 1, &pixels);
        let fold = Foldable::new(pixel_fold().hinge, (2208, 1840), sensors(), true).with_display(Some(display.clone()));
        assert!(status(Some(&fold)).ends_with("view: shown\r\nOK"));
        // No guest followed: the view goes out at the fold, nothing to wait for.
        assert_eq!(console(Some(&fold), &["fold"]), "OK");
        assert!(status(Some(&fold)).contains("view: shown"));
        assert_eq!(console(Some(&fold), &["unfold"]), "OK");
        // A followed guest: the view waits until it lays out at the new size (#3056), and the
        // status says so, which the API's `fold` waits out.
        display.follow_guest();
        assert_eq!(console(Some(&fold), &["fold"]), "OK");
        let lines: Vec<String> = status(Some(&fold)).split("\r\n").map(String::from).collect();
        let state = sim_core::fold::FoldState::parse(&lines).expect("parses");
        assert!(state.folded && state.waiting(), "{lines:?}");
        assert_eq!(display.geometry().0, 2208, "readers still see the unfolded layout");
        display.set_view(Some((629, 0, 949, 1840)));
        assert!(status(Some(&fold)).contains("view: shown"));
        assert_eq!(status(None), "KO: Device is not foldable");
    }

    #[test]
    fn the_console_answers_as_stock_does() {
        let fold = Foldable::new(pixel_fold().hinge, (2208, 1840), sensors(), true);
        assert_eq!(console(None, &["fold"]), "KO: Device is not foldable");
        assert_eq!(console(Some(&fold), &["fold", "now"]), "KO: Usage: \"fold\"");
        assert_eq!(console(Some(&fold), &["unfold", "x"]), "KO: Usage: \"unfold\"");
        assert_eq!(console(Some(&fold), &["posture", "4"]), "KO: Posture 4 not supported", "a fold-in doesn't flip");
        assert_eq!(console(Some(&fold), &["posture", "9"]), "KO: Posture 9 not supported");
        assert!(console(Some(&fold), &["posture"]).starts_with("KO: Usage: \"posture <posture_id>\""));
        assert_eq!(fold.set_angle(200.0), Err("hinge angle 200 is outside 0-180".into()));
    }

    #[test]
    fn a_dual_screen_folds_back_to_one_screen() {
        let fold = Foldable::new(dual_screen().hinge, (2784, 1800), sensors(), false);
        assert_eq!(console(Some(&fold), &["fold"]), "OK");
        assert_eq!((fold.angle(), fold.posture()), (360.0, StockPosture::Flipped));
        assert_eq!((fold.logical_size(), fold.visible()), ((1350, 1800), Rect { x: 717, y: 0, width: 1350, height: 1800 }));
        assert_eq!(console(Some(&fold), &["posture", "1"]), "OK");
        assert!(!fold.folded(), "closed, both screens face each other: nothing to shrink to");
        assert_eq!(console(Some(&fold), &["posture", "5"]), "OK");
        assert_eq!(fold.angle(), 270.0);
    }

    #[test]
    fn the_guest_hears_of_posture_and_size_changes() {
        let (fold, seen) = recording(Foldable::new(dual_screen().hinge, (2784, 1800), sensors(), false));
        fold.set_angle(170.0).expect("same posture");
        assert!(take(&seen).is_empty(), "no posture change, nothing sent");
        fold.set_posture(StockPosture::HalfOpen).expect("half");
        let hinge = "settings put global display_features hinge-[1350,0,1434,1800]";
        assert_eq!(take(&seen), ["settings put global device_posture 2", hinge]);
        fold.fold().expect("flip");
        assert_eq!(take(&seen), ["wm size 1350x1800", "settings put global device_posture 4", hinge]);
        fold.unfold().expect("open");
        assert_eq!(take(&seen), ["wm size reset", "settings put global device_posture 3", hinge]);
        // A Pixel Fold image follows the hinge sensor with its own device states: only the size.
        let (mut pixel, seen) = recording(Foldable::new(pixel_fold().hinge, (2208, 1840), sensors(), true));
        pixel.settle = Duration::ZERO;
        pixel.fold().expect("fold");
        assert_eq!(take(&seen), ["wm size 1080x2092"]);
        pixel.set_posture(StockPosture::HalfOpen).expect("half");
        until("the reset is confirmed", || !pixel.overridden());
        assert_eq!(take(&seen), ["wm size reset", "sync"]);
        pixel.unfold().expect("open");
        assert!(take(&seen).is_empty());
        pixel.announce();
        assert!(take(&seen).is_empty(), "a boot unfolded leaves a size simee didn't force alone");
        pixel.fold().expect("fold");
        take(&seen);
        pixel.announce();
        assert_eq!(take(&seen), ["wm size 1080x2092"], "a guest rebooted folded gets the size again");
    }

    #[test]
    fn a_booted_guest_hears_its_posture_after_what_the_machine_does_at_boot() {
        let (fold, seen) =
            recording(Foldable::new(pixel_fold().hinge, (2208, 1840), sensors(), true).with_boot_commands(vec!["overlay".into()]));
        let events = seen.clone();
        let mut on_event: Option<GuestEvent> = Some(Arc::new(move |e: &str| events.lock().expect("lock").push(e.to_owned())));
        announce_at_boot(&mut on_event, Some(&Arc::new(fold)));
        let on_event = on_event.expect("an event handler");
        on_event("heartbeat");
        assert_eq!(*seen.lock().expect("lock"), ["heartbeat"]);
        on_event("bootcomplete");
        assert_eq!(*seen.lock().expect("lock"), ["heartbeat", "bootcomplete", "overlay"]);
        let mut phone: Option<GuestEvent> = None;
        announce_at_boot(&mut phone, None);
        assert!(phone.is_none(), "nothing for a device without a hinge");
    }

    #[test]
    fn a_forced_size_is_reset_before_the_emulator_stops_and_after_a_crash() {
        let dir = std::env::temp_dir().join(format!("emu-fold-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let marker = dir.join("simee").join(OVERRIDE_MARKER);
        let pixel = || Foldable::new(pixel_fold().hinge, (2208, 1840), sensors(), true).with_override_marker(marker.clone());
        // Unfolded, stopping sends nothing: a user's own `wm size` survives.
        let (fold, seen) = recording(pixel());
        fold.release();
        assert!(take(&seen).is_empty());
        // Folded, the size is recorded, and reset before the stop.
        fold.fold().expect("fold");
        assert_eq!(take(&seen), ["wm size 1080x2092"]);
        assert_eq!(std::fs::read_to_string(&marker).ok().as_deref(), Some("1080x2092"));
        fold.release();
        assert_eq!(take(&seen), [RELEASE_COMMAND]);
        assert!(!marker.exists() && !fold.overridden(), "reset: nothing left for the next boot");
        // A reset that fails (adb gone) stays recorded...
        let (fold, seen) = recording_as(pixel(), false);
        fold.fold().expect("fold");
        fold.release();
        assert_eq!(take(&seen), ["wm size 1080x2092", RELEASE_COMMAND]);
        assert!(marker.exists());
        // ...as does a crash while folded: the next boot (unfolded) resets it once.
        let (mut next, seen) = recording(pixel());
        next.settle = Duration::ZERO;
        assert!(next.overridden(), "found the marker");
        next.announce();
        until("the reset is confirmed", || !next.overridden());
        assert_eq!(take(&seen), ["wm size reset", "sync"]);
        assert!(!marker.exists());
        let (after, seen) = recording(pixel());
        after.announce();
        assert!(take(&seen).is_empty(), "and only once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Pixel Fold that records its forced size in a file of its own, named after `test`.
    fn marked(test: &str) -> (Foldable, PathBuf) {
        let marker = std::env::temp_dir().join(format!("emu-fold-{test}-{}", std::process::id())).join(OVERRIDE_MARKER);
        let _ = std::fs::remove_file(&marker);
        (Foldable::new(pixel_fold().hinge, (2208, 1840), sensors(), true).with_override_marker(marker.clone()), marker)
    }

    fn unmark(marker: &std::path::Path) {
        let _ = std::fs::remove_dir_all(marker.parent().expect("a directory"));
    }

    #[test]
    fn an_unfold_the_guest_never_heard_stays_recorded_and_is_sent_again() {
        // adb is offline, as on QEMU's board after a guest reboot.
        let (fold, marker) = marked("failed-unfold");
        let (fold, seen) = recording_as(fold, false);
        fold.fold().expect("fold");
        fold.unfold().expect("unfold");
        until("the reset failed", || !fold.size().resetting);
        assert_eq!(take(&seen), ["wm size 1080x2092", "wm size reset"], "nothing to sync");
        assert!(marker.exists() && fold.overridden());
        fold.unfold().expect("already open");
        assert_eq!(take(&seen), ["wm size reset"], "asked again, it tries again");
        until("the reset failed", || !fold.size().resetting);
        // The next boot, with adb back, resets it.
        let (mut next, seen) =
            recording(Foldable::new(pixel_fold().hinge, (2208, 1840), sensors(), true).with_override_marker(marker.clone()));
        next.settle = Duration::ZERO;
        next.announce();
        until("the reset is confirmed", || !next.overridden());
        assert_eq!(take(&seen), ["wm size reset", "sync"]);
        assert!(!marker.exists());
        unmark(&marker);
    }

    #[test]
    fn a_stop_right_after_an_unfold_still_writes_the_reset_out() {
        let (fold, marker) = marked("unfold-stop");
        let (fold, seen) = recording(fold);
        fold.fold().expect("fold");
        fold.unfold().expect("unfold");
        assert!(marker.exists(), "reset, but not known to be written");
        fold.release();
        assert_eq!(take(&seen), ["wm size 1080x2092", "wm size reset", RELEASE_COMMAND]);
        assert!(!marker.exists() && !fold.overridden());
        fold.release();
        assert!(take(&seen).is_empty(), "once");
        unmark(&marker);
    }

    #[test]
    fn a_late_answer_to_an_unfold_leaves_the_next_folds_record() {
        // Answers a reset only when the test says so; everything else at once.
        let (answer, held) = std::sync::mpsc::channel::<bool>();
        let held = Mutex::new(Some(held));
        let (fold, marker) = marked("unfold-fold");
        let mut fold = fold.with_shell(Arc::new(move |c: Vec<String>| {
            let reset = c == ["wm size reset"];
            if let Some(held) = held.lock().expect("lock").take_if(|_| reset) {
                return held;
            }
            let (done, ran) = std::sync::mpsc::channel();
            let _ = done.send(true);
            ran
        }));
        fold.settle = Duration::ZERO;
        fold.fold().expect("fold");
        fold.unfold().expect("unfold");
        fold.fold().expect("fold again");
        let waiting = Arc::strong_count(&fold.size);
        assert_eq!(waiting, 2, "the unfold's thread still waits");
        answer.send(true).expect("the reset ran");
        until("the unfold's thread ends", || Arc::strong_count(&fold.size) == 1);
        assert!(marker.exists() && fold.overridden(), "the size is forced again");
        unmark(&marker);
    }

    #[test]
    fn the_device_state_config_comes_from_the_image() {
        let dir = std::env::temp_dir().join(format!("emu-fold-{}", std::process::id()));
        let states = dir.join("data/misc/pixel_fold/devicestate");
        std::fs::create_dir_all(&states).expect("mkdir");
        std::fs::write(
            states.join("device_state_configuration.xml"),
            "<device-state-config>\n    <device-state>\n    </device-state>\n</device-state-config>\n",
        )
        .expect("write");
        assert_eq!(
            device_state_config(&dir, "pixel_fold").as_deref(),
            Some("<device-state-config><device-state></device-state></device-state-config>")
        );
        assert_eq!(device_state_config(&dir, "surface_duo"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
