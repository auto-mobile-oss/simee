//! An Android guest's own display rotations as `device` events (#1344). emu tells a display
//! client that turns frames itself each rotation the guest makes (`EMUO`,
//! `sim_core::stream::Record::Rotation`): auto-rotate following the sensors, an app's orientation
//! request, the `rotate` method. The shared encoder takes upright frames and never sees those
//! records, so while this process records an Android device it holds a
//! [`sim_android::display::RotationWatch`] of its own, and each turn becomes an events line:
//! `{"track": "device", "type": "rotate", "src": "guest", "args": {"rotation", "from"}}`, degrees
//! clockwise from the natural orientation, as the `rotate` method answers. A `rotate` call shows
//! twice, then: the call (`src` `api`), and the guest's turn it caused (`src` `guest`), stamped
//! when emu's record arrived.
//!
//! The emulator's first record says where the guest is when the watch starts: it is the baseline,
//! not an event.

use std::sync::{MutexGuard, Weak};

use serde_json::json;
use sim_android::display::RotationWatch;
use sim_core::platform::Platform;
use sim_core::rotation::Rotation;

use super::Recorders;
use super::events::Note;
use crate::stream::Target;

/// The events line of a turn from `from` to `to`, or `None` when nothing turned.
pub(super) fn turn(from: Rotation, to: Rotation, t_ns: u64) -> Option<Note<'static>> {
    (from != to).then(|| Note {
        track: "device",
        kind: "rotate",
        src: "guest",
        args: json!({"rotation": to.degrees(), "from": from.degrees()}),
        t_ns,
        d_ns: 0,
        ok: None,
    })
}

/// What a watch calls with each record: the first is the baseline, each later one a turn fed to
/// `device`'s recorders.
pub(super) fn observer(recorders: Weak<Recorders>, device: String) -> impl FnMut(Rotation) + Send + 'static {
    let mut last: Option<Rotation> = None;
    move |to| {
        let Some(rec) = recorders.upgrade() else { return };
        let t_ns = (rec.mono)();
        if let Some(note) = last.replace(to).and_then(|from| turn(from, to, t_ns)) {
            rec.note(&device, note);
        }
    }
}

impl Recorders {
    fn rotations(&self) -> MutexGuard<'_, std::collections::HashMap<String, RotationWatch>> {
        self.rotations.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Starts watching `target`'s rotations if it is an Android device this process doesn't watch
    /// yet, or whose watch ended with its emulator (#1524: one restarted mid-recording serves a
    /// new display socket, and the next take or ring on it watches that). A device whose display
    /// can't be reached (an emulator without a display server) just has no rotation events: the
    /// take goes on, with a note on stderr.
    pub(super) fn watch_rotations(&self, target: &Target) {
        let (Platform::Android, Some(dir)) = (target.platform, target.avd_dir.as_ref()) else { return };
        let mut watches = self.rotations();
        if watches.get(&target.udid).is_some_and(RotationWatch::is_running) {
            return;
        }
        let dead = watches.remove(&target.udid);
        match RotationWatch::start(dir, observer(self.me.clone(), target.udid.clone())) {
            Ok(watch) => {
                watches.insert(target.udid.clone(), watch);
            }
            Err(e) => sim_core::serve_log::warn("sim_api", &format!("simee: {}: no rotation events in its recordings: {e}", target.name)),
        }
        drop(watches);
        drop(dead);
    }

    /// Stops watching `device` (it isn't recorded here any more); the watch closes as it drops.
    pub(super) fn unwatch_rotations(&self, device: &str) -> Option<RotationWatch> {
        self.rotations().remove(device)
    }

    #[cfg(all(test, unix))]
    pub(super) fn watches_rotations(&self, device: &str) -> bool {
        self.rotations().contains_key(device)
    }

    /// Whether `device`'s watch is still connected; None without one.
    #[cfg(all(test, unix))]
    pub(super) fn rotation_watch_running(&self, device: &str) -> Option<bool> {
        self.rotations().get(device).map(RotationWatch::is_running)
    }
}
