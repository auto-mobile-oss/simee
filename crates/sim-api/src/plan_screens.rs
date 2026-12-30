//! A recording's screens on a device and on disk (#5476): `plan_run {screens}` compares what each step
//! left on the screen with the folder a recording keeps, or writes that folder, and `record_calls
//! {screens}` keeps one while it records. `sim_plan::screens` says what a screen is and how two differ.
//!
//! The folder holds `screens.json` (each step's elements, and the `ignore` rules a person adds) and a
//! picture per step. The pictures are for a person: only the elements are compared.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_plan::plan::MappedStep;
use sim_plan::plan::run::PortError;
use sim_plan::screens::{Divergence, FILE, Rules, Screen, Screens, compare, read};

use super::{Port, frame_of, write_atomic};
use crate::params::str_param;

/// How long a step's screen may take to become the recorded one: what a step starts (a page that loads,
/// an animation) goes on after its calls answered.
pub(crate) const CHECK_MS: u64 = 5000;
/// How long a screen may take to hold still before it is written as it is.
pub(crate) const STEADY_MS: u64 = 10_000;
/// Between two reads.
pub(crate) const POLL_MS: u64 = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Check,
    Write,
}

/// What a call asks: the folder, and what to do with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ask {
    pub(crate) dir: PathBuf,
    pub(crate) mode: Mode,
}

/// The folder a call names, checked.
pub(crate) fn dir_of(p: &Value) -> Result<Option<PathBuf>, String> {
    let Some(dir) = str_param(p, "screens") else { return Ok(None) };
    let path = Path::new(dir);
    if !path.is_absolute() {
        return Err(format!("`screens` is a folder's absolute path: `{dir}`"));
    }
    Ok(Some(path.to_owned()))
}

pub(crate) fn parse(p: &Value) -> Result<Option<Ask>, String> {
    let mode = match str_param(p, "screens_mode") {
        None | Some("check") => Mode::Check,
        Some("write") => Mode::Write,
        Some(other) => return Err(format!("`screens_mode` is check or write, not `{other}`")),
    };
    match dir_of(p)? {
        Some(dir) => Ok(Some(Ask { dir, mode })),
        None if p.get("screens_mode").is_some_and(|v| !v.is_null()) => Err("`screens_mode` goes with `screens`, the folder".into()),
        None => Ok(None),
    }
}

/// A step's picture in the folder.
fn picture(step: usize) -> String {
    format!("step-{step:03}.png")
}

/// Whether a name a `screens.json` gives is one [`picture`] writes: the file may come from anyone.
fn is_picture(name: &str) -> bool {
    name.strip_prefix("step-").and_then(|n| n.strip_suffix(".png")).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn load(dir: &Path) -> Result<Option<Screens>, String> {
    let file = dir.join(FILE);
    match std::fs::read_to_string(&file) {
        Ok(text) => Screens::parse(&text).map(Some).map_err(|e| format!("{}: {e}", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

/// One element a line, so a changed screen is a small diff in review.
fn text_of(screens: &Screens) -> String {
    let mut s = serde_json::to_string_pretty(screens).expect("plain data");
    s.push('\n');
    s
}

pub(crate) fn save(dir: &Path, screens: &Screens) -> Result<(), String> {
    let file = dir.join(FILE);
    write_atomic(&file, text_of(screens).as_bytes()).map_err(|e| format!("the screens could not be written: {e}"))
}

/// A folder for a recording that begins: one that holds screens is another recording's.
pub(crate) fn begin(dir: &Path, platform: &str) -> Result<Screens, String> {
    if load(dir)?.is_some() {
        return Err(format!(
            "{} holds the screens of a recording already: name another folder, or write its screens again with `plan_run` and `screens_mode: write`",
            dir.display()
        ));
    }
    let screens = Screens::new(platform);
    save(dir, &screens)?;
    Ok(screens)
}

/// Reads until two reads in a row are the same, or `STEADY_MS` ends: the last read, and whether it held still.
pub(crate) fn steady<E>(
    mut look: impl FnMut() -> Result<Screen, E>,
    rules: &Rules,
    mut wait: impl FnMut(u64) -> Result<(), E>,
) -> Result<(Screen, bool), E> {
    let mut last = look()?;
    let mut spent = 0;
    while spent < STEADY_MS {
        wait(POLL_MS)?;
        spent += POLL_MS;
        let next = look()?;
        if compare(&last, &next, rules).is_empty() {
            return Ok((next, true));
        }
        last = next;
    }
    Ok((last, false))
}

/// The screens of a run under way.
pub(super) struct Run {
    ask: Ask,
    screens: Screens,
    rules: Rules,
    /// Where the run's own files go: `<state dir>/broker/plans/<run>`.
    out: PathBuf,
    pictures: bool,
    /// How many steps were compared or written.
    done: usize,
    /// The pictures taken for a folder being written, by their name in it.
    taken: BTreeMap<String, PathBuf>,
    warnings: Vec<String>,
    /// The step that differed (its index in the plan), how, and its two pictures.
    diverged: Option<(usize, Divergence, Value)>,
}

impl Run {
    /// Opens the folder before anything runs, so a plan it doesn't belong to sends nothing.
    pub(super) fn open(ask: &Ask, platform: &str, steps: &[MappedStep], out: PathBuf, pictures: bool) -> Result<Run, String> {
        let old = load(&ask.dir)?;
        let screens = match (ask.mode, old) {
            (Mode::Check, None) => {
                return Err(format!("{}: no {FILE} there. `screens_mode: write` makes one from this plan", ask.dir.display()));
            }
            (Mode::Check, Some(s)) => {
                if s.platform != platform {
                    return Err(format!("{}: its screens are {}'s, and the device is {platform}", ask.dir.display(), s.platform));
                }
                let tools: Vec<&str> = steps.iter().map(|s| s.tool.as_str()).collect();
                s.fits(&tools).map_err(|e| format!("{}: {e}", ask.dir.join(FILE).display()))?;
                s
            }
            // The rules are a person's work: they outlive the screens.
            (Mode::Write, old) => Screens { ignore: old.map(|s| s.ignore).unwrap_or_default(), ..Screens::new(platform) },
        };
        let rules = screens.rules()?;
        Ok(Run { ask: ask.clone(), screens, rules, out, pictures, done: 0, taken: BTreeMap::new(), warnings: Vec::new(), diverged: None })
    }

    /// Ends the run's part: writes the folder of a run that passed, and says what was done. `Err` is why a
    /// run that passed its steps didn't pass.
    pub(super) fn finish(&mut self, passed: bool) -> Result<(), String> {
        if !passed {
            return Ok(());
        }
        if self.done == 0 {
            return Err("no step's screen was compared: the steps the recording has screens for were all skipped".into());
        }
        if self.ask.mode == Mode::Check {
            return Ok(());
        }
        let dir = &self.ask.dir;
        // The old pictures go only once there is a new recording to take their place.
        if let Some(old) = load(dir)? {
            for name in old.steps.iter().filter_map(|s| s.screenshot.as_deref()).filter(|n| is_picture(n)) {
                let _ = std::fs::remove_file(dir.join(name));
            }
        }
        save(dir, &self.screens)?;
        for (name, from) in &self.taken {
            std::fs::copy(from, dir.join(name)).map_err(|e| format!("{}: {e}", dir.join(name).display()))?;
            let _ = std::fs::remove_file(from);
        }
        Ok(())
    }

    /// Adds what the comparison found to the run's record.
    pub(super) fn describe(self, doc: &mut Value) {
        let what = if self.ask.mode == Mode::Check { "compared" } else { "written" };
        let mut s = json!({"dir": self.ask.dir, what: self.done});
        if !self.warnings.is_empty() {
            s["warnings"] = json!(self.warnings);
        }
        doc["screens"] = s;
        let Some((index, how, pictures)) = self.diverged else { return };
        doc["diverged_step"] = json!(index + 1);
        let mut how = serde_json::to_value(&how).expect("plain data");
        if let (Some(how), Value::Object(pictures)) = (how.as_object_mut(), pictures) {
            how.extend(pictures);
        }
        if let Some(step) = doc["steps"].as_array_mut().into_iter().flatten().find(|s| s["index"] == json!(index)) {
            step["divergence"] = how;
        }
    }
}

impl Port<'_> {
    /// [`sim_plan::plan::run::StepPort::step_passed`]: the screen `step` left, compared or kept.
    pub(super) fn screen_after(&mut self, step: &MappedStep, redact: &dyn Fn(&str) -> String) -> Result<(), PortError> {
        // Taken out while the port reads the device.
        let Some(mut run) = self.screens.take() else { return Ok(()) };
        let answer = match run.ask.mode {
            Mode::Check => self.check_screen(&mut run, step, redact),
            Mode::Write => self.write_screen(&mut run, step, redact),
        };
        self.screens = Some(run);
        answer
    }

    fn read_screen(&mut self, step: &MappedStep, redact: &dyn Fn(&str) -> String) -> Result<Screen, PortError> {
        let frame = self.observe_within(None, "reading the screen a step left")?;
        Ok(read(step.index + 1, &step.tool, &frame_of(&frame)?, redact))
    }

    fn screen_pause(&mut self, ms: u64) -> Result<(), PortError> {
        if self.watch.poll() {
            self.stopped_wait = true;
            return Err(PortError::Interrupted(format!("canceled while reading the screen a step left{}", self.sent.earlier())));
        }
        self.clock.sleep_ms(ms);
        Ok(())
    }

    /// A picture of the screen in `path`, or why there is none.
    fn take_picture(&mut self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        self.send_bounded("screenshot", json!({"path": path}), None).map(|_| ())
    }

    fn check_screen(&mut self, run: &mut Run, step: &MappedStep, redact: &dyn Fn(&str) -> String) -> Result<(), PortError> {
        let Some(want) = run.screens.step(step.index + 1).cloned() else { return Ok(()) };
        let started = self.clock.now_ms();
        let how = loop {
            let found = self.read_screen(step, redact)?;
            let how = compare(&want, &found, &run.rules);
            if how.is_empty() {
                run.done += 1;
                return Ok(());
            }
            if self.clock.now_ms().saturating_sub(started) >= CHECK_MS {
                break how;
            }
            self.screen_pause(POLL_MS)?;
        };
        run.done += 1;
        let mut pictures = json!({});
        if run.pictures {
            let found = run.out.join(format!("step-{}.found.png", step.index));
            match self.take_picture(&found) {
                Ok(()) => pictures["found_screenshot"] = json!(found),
                Err(e) => pictures["screenshot_error"] = json!(redact(&e)),
            }
            let name = want.screenshot.as_deref().filter(|n| is_picture(n));
            let kept = run.out.join(format!("step-{}.expected.png", step.index));
            if name.is_some_and(|n| std::fs::copy(run.ask.dir.join(n), &kept).is_ok()) {
                pictures["expected_screenshot"] = json!(kept);
            }
        }
        let message = format!("the screen isn't the recorded one: {}", how.message());
        run.diverged = Some((step.index, how, pictures));
        Err(PortError::Failed(message))
    }

    fn write_screen(&mut self, run: &mut Run, step: &MappedStep, redact: &dyn Fn(&str) -> String) -> Result<(), PortError> {
        let port = std::cell::RefCell::new(&mut *self);
        let (mut screen, still) =
            steady(|| port.borrow_mut().read_screen(step, redact), &run.rules, |ms| port.borrow_mut().screen_pause(ms))?;
        let n = step.index + 1;
        if !still {
            run.warnings.push(unsteady(n));
        }
        if run.pictures {
            let name = picture(n);
            let to = run.out.join(&name);
            match self.take_picture(&to) {
                Ok(()) => {
                    run.taken.insert(name.clone(), to);
                    screen.screenshot = Some(name);
                }
                Err(e) => run.warnings.push(format!("step {n} has no picture: {}", redact(&e))),
            }
        }
        run.screens.keep(screen);
        run.done += 1;
        Ok(())
    }
}

fn unsteady(step: usize) -> String {
    format!("the screen after step {step} kept changing: name the text that changes in an `ignore` rule, or a check will fail there")
}

/// The screen a recorded call left, kept in `dir`. Answers what a check should know.
pub(crate) fn keep_call(
    dir: &Path,
    screens: &mut Screens,
    step: usize,
    tool: &str,
    mut call: impl FnMut(&str, Value) -> Result<Value, String>,
) -> Result<Option<String>, String> {
    let rules = screens.rules()?;
    let look = || {
        let frame = call("observe", json!({}))?;
        let frame = frame_of(&frame).map_err(|e| format!("{e:?}"))?;
        Ok::<_, String>(read(step, tool, &frame, &str::to_owned))
    };
    let (mut screen, still) = steady(look, &rules, |ms| {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        Ok(())
    })?;
    let name = picture(step);
    let taken = call("screenshot", json!({"path": dir.join(&name)}));
    screen.screenshot = taken.is_ok().then_some(name);
    screens.keep(screen);
    save(dir, screens)?;
    Ok(match (still, taken) {
        (false, _) => Some(unsteady(step)),
        (true, Err(e)) => Some(format!("step {step} has no picture: {e}")),
        (true, Ok(_)) => None,
    })
}

#[cfg(test)]
#[path = "plan_screens_tests.rs"]
mod tests;
