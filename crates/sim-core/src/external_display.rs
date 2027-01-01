//! An iOS simulator's external display (`external_display`, #6423): the sizes its TVOut screen takes and the one a call
//! asks for. An iPhone or iPad simulator has the screen all along, turned off; an app puts a scene of its own on it once it
//! is on. CarPlay uses the same screen ([`crate::carplay`]), so only one of the two can be on.

/// A size the screen can be turned on at, in pixels, and its pixels per point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

impl Mode {
    /// `1920x1080`, or `3840x2160@2` at another scale than 1.
    pub fn name(&self) -> String {
        let Mode { width, height, scale } = self;
        if (scale - 1.0).abs() < 1e-6 { format!("{width}x{height}") } else { format!("{width}x{height}@{scale}") }
    }
}

/// A mode as the screen advertises it: one size, or a list of sizes at one scale.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Advertised {
    pub exact: Option<(u32, u32)>,
    pub allowed: Vec<(u32, u32)>,
    pub scale: f64,
}

impl Advertised {
    fn sizes(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.exact.into_iter().chain(self.allowed.iter().copied())
    }
}

/// What a guest on iOS 26 and earlier shows whatever size the host sets: its own list has this one mode, so an app's scene
/// takes a corner of a bigger screen (measured on iOS 26.5).
const OLD_GUEST: (u32, u32) = (720, 480);
/// The size `on` takes without `size`, where the screen has it: what a projector or a TV offers most often.
const DEFAULT: (u32, u32) = (1920, 1080);

/// The iOS major version of a runtime identifier (`com.apple.CoreSimulator.SimRuntime.iOS-27-2`).
fn ios_major(runtime_id: &str) -> Option<u32> {
    runtime_id.rsplit('.').next()?.strip_prefix("iOS-")?.split('-').next()?.parse().ok()
}

/// The modes an app on this runtime gets in full, each with its place in `advertised`, smallest first.
pub fn modes(runtime_id: &str, advertised: &[Advertised]) -> Vec<(Mode, usize)> {
    let old = ios_major(runtime_id).is_some_and(|major| major < 27);
    let mut out: Vec<(Mode, usize)> = Vec::new();
    for (i, a) in advertised.iter().enumerate() {
        for (width, height) in a.sizes() {
            let mode = Mode { width, height, scale: a.scale };
            let fits = !old || ((width, height) == OLD_GUEST && (a.scale - 1.0).abs() < 1e-6);
            if fits && !out.iter().any(|(m, _)| *m == mode) {
                out.push((mode, i));
            }
        }
    }
    out.sort_by(|(a, _), (b, _)| a.scale.total_cmp(&b.scale).then((a.width, a.height).cmp(&(b.width, b.height))));
    out
}

/// `size` as a call gives it: `1920x1080`, or `3840x2160@2`.
pub fn parse_size(size: &str) -> Result<Mode, String> {
    let bad = || format!("`size` is a width and height in pixels like 1920x1080, or 3840x2160@2 at 2 pixels a point, not `{size}`");
    let (pixels, scale) = match size.split_once('@') {
        Some((pixels, scale)) => (pixels, scale.trim_end_matches('x').parse().map_err(|_| bad())?),
        None => (size, 1.0),
    };
    let (w, h) = pixels.split_once(['x', 'X', '×']).ok_or_else(bad)?;
    let side = |s: &str| s.trim().parse::<u32>().ok().filter(|n| *n > 0);
    match (side(w), side(h)) {
        (Some(width), Some(height)) if scale > 0.0 && f64::is_finite(scale) => Ok(Mode { width, height, scale }),
        _ => Err(bad()),
    }
}

/// The mode to turn the screen on at: the one asked for, else 1920×1080 where there is one, else the biggest at scale 1.
pub fn choose(modes: &[(Mode, usize)], want: Option<Mode>) -> Result<(Mode, usize), String> {
    let names = || modes.iter().map(|(m, _)| m.name()).collect::<Vec<_>>().join(", ");
    if modes.is_empty() {
        return Err("the external screen offers no size".into());
    }
    if let Some(want) = want {
        return modes
            .iter()
            .find(|(m, _)| *m == want)
            .copied()
            .ok_or_else(|| format!("the external screen has no {}; on this runtime it takes {}", want.name(), names()));
    }
    let plain = || modes.iter().filter(|(m, _)| (m.scale - 1.0).abs() < 1e-6);
    plain().find(|(m, _)| (m.width, m.height) == DEFAULT).or_else(|| plain().next_back()).or(modes.last()).copied().ok_or_else(names)
}

/// Why `external_display {action: on}` can't run while CarPlay is on, and the other way round.
pub const CARPLAY_HAS_IT: &str = "CarPlay is on this device's external screen: turn it off first (`carplay` with on=false)";
pub const DISPLAY_HAS_IT: &str =
    "this device's external display is on, and CarPlay needs that screen: turn it off first (`external_display` with action=off)";

/// What an `external_display` call asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Status,
    Off,
    /// At a size, or the default one.
    On(Option<Mode>),
}

/// Reads a call's `action` and `size`.
pub fn asked(p: &serde_json::Value) -> Result<Action, String> {
    let text = |key: &str| p.get(key).and_then(serde_json::Value::as_str);
    let size = text("size").map(parse_size).transpose()?;
    match (text("action").unwrap_or("status"), size) {
        ("on", size) => Ok(Action::On(size)),
        ("off" | "status", Some(_)) => Err("`size` goes with action=on".into()),
        ("off", None) => Ok(Action::Off),
        ("status", None) => Ok(Action::Status),
        (other, _) => Err(format!("unknown action `{other}` (on, off or status)")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const IOS_27: &str = "com.apple.CoreSimulator.SimRuntime.iOS-27-2";
    const IOS_26: &str = "com.apple.CoreSimulator.SimRuntime.iOS-26-5";

    /// As an iPhone's TVOut screen lists them (CoreSimulator of Xcode 27.2).
    fn tvout() -> Vec<Advertised> {
        let allowed = vec![(640, 480), (720, 480), (1024, 768), (1280, 720), (1920, 1080), (3840, 2160)];
        vec![
            Advertised { exact: Some((720, 480)), allowed: Vec::new(), scale: 1.0 },
            Advertised { exact: None, allowed: allowed.clone(), scale: 1.0 },
            Advertised { exact: None, allowed, scale: 2.0 },
        ]
    }

    #[test]
    fn ios_27_takes_every_advertised_size_once() {
        let modes = modes(IOS_27, &tvout());
        let names: Vec<String> = modes.iter().map(|(m, _)| m.name()).collect();
        assert_eq!(names[..6], ["640x480", "720x480", "1024x768", "1280x720", "1920x1080", "3840x2160"]);
        assert_eq!((names.len(), names[11].as_str()), (12, "3840x2160@2"));
        assert_eq!(modes[1].1, 0, "the exact mode is the one that names 720x480 first");
        assert_eq!(choose(&modes, None).map(|(m, i)| (m.name(), i)), Ok(("1920x1080".into(), 1)));
        let uhd = parse_size("3840x2160@2").expect("size");
        assert_eq!(choose(&modes, Some(uhd)), Ok((uhd, 2)));
    }

    #[test]
    fn ios_26_takes_only_what_its_guest_shows() {
        let modes = modes(IOS_26, &tvout());
        assert_eq!(modes.len(), 1);
        assert_eq!(choose(&modes, None).map(|(m, _)| m.name()), Ok("720x480".into()));
        let e = choose(&modes, parse_size("1920x1080").ok()).expect_err("the guest has no such mode");
        assert!(e.contains("no 1920x1080") && e.ends_with("takes 720x480"), "{e}");
        assert!(choose(&[], None).is_err());
    }

    #[test]
    fn a_size_is_pixels_and_maybe_a_scale() {
        assert_eq!(parse_size("1280x720"), Ok(Mode { width: 1280, height: 720, scale: 1.0 }));
        assert_eq!(parse_size("1280×720@2x"), Ok(Mode { width: 1280, height: 720, scale: 2.0 }));
        for bad in ["", "1280", "x720", "0x720", "1280x-1", "1280x720@", "1280x720@0", "1280x720@inf", "large"] {
            assert!(parse_size(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_action_is_read_with_its_size() {
        assert_eq!(asked(&json!({})), Ok(Action::Status));
        assert_eq!(asked(&json!({"action": "on"})), Ok(Action::On(None)));
        let hd = Mode { width: 1280, height: 720, scale: 1.0 };
        assert_eq!(asked(&json!({"action": "on", "size": "1280x720"})), Ok(Action::On(Some(hd))));
        assert!(asked(&json!({"action": "off", "size": "1280x720"})).expect_err("size").contains("action=on"));
        assert!(asked(&json!({"action": "on", "size": "big"})).expect_err("size").contains("1920x1080"));
        assert!(asked(&json!({"action": "toggle"})).expect_err("action").contains("on, off or status"));
    }
}
