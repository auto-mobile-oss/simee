//! `wear` on Android (#2523): a Wear OS watch's ambient mode and its tile, complication and watch
//! face. Two backends (#2428): stock is adb (the power keys, `dumpsys power` and the `DEBUG_SURFACE`
//! broadcast); native, the guest agent, isn't built, so `backend::DECLARED` says missing and `auto`
//! runs stock. The requests and the answers are `sim_core::wear_surface`'s.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::wear_surface::{Ambient, Answer, Request, Surface, show_tile_command, wakefulness};

const LIMIT: Duration = Duration::from_secs(15);
/// How long the power state gets to follow a key, and how often it is read.
const SETTLE: Duration = Duration::from_secs(3);
const EVERY: Duration = Duration::from_millis(200);

pub(crate) const NATIVE_MISSING: &str = "this has no native path yet (the guest agent); use backend stock or auto";

/// The parameters, checked before anything reaches the device.
pub(crate) fn request(p: &Value) -> Result<Request, String> {
    Request::parse(p)
}

pub(crate) fn wear_stock(adb: &sim_android::apps::Adb, req: &Request) -> Result<Value, String> {
    let wake = match req.ambient {
        Some(state) => {
            adb.shell_output(state.command(), LIMIT)?;
            settled(adb, state)?
        }
        None => wakefulness(&adb.shell_output("dumpsys power", LIMIT)?.1).map(str::to_owned),
    };
    let surface = req.surface.as_ref().map(|s| run_surface(adb, s)).transpose()?;
    Ok(sim_core::wear_surface::result(req.ambient, wake.as_deref(), surface))
}

/// The wakefulness once it is the one `state` means, else the last one read.
fn settled(adb: &sim_android::apps::Adb, state: Ambient) -> Result<Option<String>, String> {
    let start = Instant::now();
    loop {
        let (_, dump) = adb.shell_output("dumpsys power", LIMIT)?;
        let wake = wakefulness(&dump).map(str::to_owned);
        if state.reached(wake.as_deref()) || start.elapsed() >= settle() {
            return Ok(wake);
        }
        std::thread::sleep(EVERY);
    }
}

#[cfg(test)]
thread_local! {
    static TEST_SETTLE: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

fn settle() -> Duration {
    #[cfg(test)]
    if let Some(d) = TEST_SETTLE.get() {
        return d;
    }
    SETTLE
}

#[cfg(all(test, unix))]
pub(crate) fn settle_for_test(d: Duration) {
    TEST_SETTLE.set(Some(d));
}

fn run_surface(adb: &sim_android::apps::Adb, surface: &Surface) -> Result<Value, String> {
    let command = surface.command();
    let (_, out) = adb.shell_output(&command, LIMIT)?;
    let answer = Answer::check(&out, &command)?;
    let mut res = json!({"command": command, "result": answer.result});
    if let Surface::Tile { .. } = surface {
        let index = answer.index().ok_or_else(|| format!("add-tile answered no carousel index: {}", out.trim()))?;
        let show = show_tile_command(index);
        let (_, shown) = adb.shell_output(&show, LIMIT)?;
        Answer::check(&shown, &show)?;
        res["index"] = json!(index);
        res["shown"] = json!(true);
    }
    Ok(res)
}
