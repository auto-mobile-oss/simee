//! The web player's core module (#6293): reading a recording and laying out its timeline, without 3D.
//!
//! [`recording`], [`video`] and [`timeline`] are what it does, over `simee-recording`'s readers, and build
//! for every target, so their tests run natively. `bindings` is what JavaScript calls, on wasm alone: it
//! only turns their answers into numbers, typed arrays and JSON.
//!
//! The module stops for good when it panics or runs out of memory, and every player of a page shares it. So
//! what a page passes in is measured before it is copied, and nothing here trusts a recording: see
//! [`sim_recording::untrusted`].

#[cfg(target_family = "wasm")]
mod bindings;
pub mod budget;
pub mod fault;
pub mod pack;
pub mod recording;
pub mod timeline;
pub mod video;

/// The version of this module, which the package's JavaScript compares with its own.
#[must_use]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

/// `{roles, displays, postures, screens, metrics}`: what the numbers of [`pack`] and of
/// [`recording::Recording::state_at`] stand for, each a list by number.
#[must_use]
pub fn names() -> String {
    #[derive(serde::Serialize)]
    struct Names {
        roles: Vec<pack::RoleInfo>,
        displays: [sim_recording::recording::device_state::Display; 4],
        postures: [sim_recording::recording::device_state::Posture; 6],
        screens: [sim_recording::recording::device_state::Screen; 4],
        metrics: [&'static str; 4],
    }
    json(&Names {
        roles: pack::roles(),
        displays: recording::DISPLAYS,
        postures: recording::POSTURES,
        screens: recording::SCREENS,
        metrics: sim_recording::timeline::lanes::PERF_METRICS,
    })
}

/// A time from JavaScript: a number of nanoseconds, where below 0 and what isn't a number is 0.
#[must_use]
pub fn ns(t: f64) -> u64 {
    // A cast from a float saturates, and NaN is 0.
    t as u64
}

/// A place in a file from JavaScript; `None` for a number that is none, which must not become the file's start.
#[must_use]
pub fn place(at: f64) -> Option<u64> {
    (at >= 0.0 && at.is_finite() && at.fract() == 0.0).then_some(at as u64)
}

/// `v` as JSON. Nothing given to it can fail: its maps have text for keys.
fn json(v: &impl serde::Serialize) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_module_says_its_version() {
        assert_eq!(super::version(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn a_place_that_is_none_is_refused() {
        assert_eq!([0.0, 5e9, -0.0].map(super::place), [Some(0), Some(5_000_000_000), Some(0)]);
        assert!([f64::NAN, -1.0, 0.5, f64::INFINITY].iter().all(|at| super::place(*at).is_none()));
    }

    #[test]
    fn a_time_that_is_no_time_is_the_nearest_one() {
        assert_eq!([f64::NAN, -1.0, 1.9, 1e300].map(super::ns), [0, 0, 1, u64::MAX]);
    }
}
