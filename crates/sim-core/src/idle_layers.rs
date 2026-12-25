//! Which windows drew an Android screen's last frames, for `wait_idle`'s native path (#3938). Emu
//! counts every frame the guest posts, so an animated icon in the status bar (any download's
//! notification) keeps the count moving on a screen where nothing else changes. `SurfaceFlinger`
//! keeps the times of each layer's last frames (`dumpsys SurfaceFlinger --latency`), which tells a
//! system bar's frames from the rest and names what was drawing when a wait runs out. Reading them
//! changes nothing in the guest.

use std::time::Duration;

/// Prints the guest's uptime, then each layer (`L <name>`) and the times of its last frames.
/// `--list` prints a layer bare or in `RequestedLayerState{... parentId=N}` by release; animation
/// leashes, input sinks and the window manager's containers hold no pictures of their own.
pub const SCRIPT: &str = r#"cat /proc/uptime
dumpsys SurfaceFlinger --list | while read -r l; do
case "$l" in *animation-leash*|*ActivityRecord*|*InputSink*) continue ;; *'#'*) ;; *) continue ;; esac
case "$l" in RequestedLayerState*) l=${l#*\{}; l=${l%\}}; l=${l%% parentId=*}; l=${l%% z=*} ;; esac
case "$l" in Task=*|WindowToken*|Leaf:*|OneHanded:*|*Magnification:*|HideDisplayCutout:*|"[Gesture Monitor]"*) continue ;; esac
echo "L $l"
dumpsys SurfaceFlinger --latency "$l" </dev/null | tail -n 64 | grep -v '^0'
done"#;

/// The windows of the system's bars: a phone's status and navigation bars, the taskbar, a car's bars.
const BARS: &[&str] =
    &["StatusBar", "NavigationBar", "Taskbar", "TopCarSystemBar", "BottomCarSystemBar", "LeftCarSystemBar", "RightCarSystemBar"];

/// How many frames the guest may post for one a bar drew: its own, and the one the composer posts
/// about 50 ms later when it flattens the layers that stopped changing (measured on API 35: 51
/// posted for 26 drawn).
const POSTED_PER_FRAME: u64 = 2;

/// A layer and when its last frames were shown, in nanoseconds of the guest's uptime.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Layer {
    name: String,
    shown: Vec<u64>,
}

/// One read of [`SCRIPT`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layers {
    now: u64,
    layers: Vec<Layer>,
}

impl Layers {
    /// Reads [`SCRIPT`]'s output; `None` without the uptime or any layer.
    pub fn parse(out: &str) -> Option<Layers> {
        let mut lines = out.lines();
        let up: f64 = lines.next()?.split_whitespace().next()?.parse().ok()?;
        let now = (up * 1e9) as u64;
        let mut layers: Vec<Layer> = Vec::new();
        for line in lines {
            if let Some(name) = line.strip_prefix("L ") {
                layers.push(Layer { name: name.trim().to_owned(), shown: Vec::new() });
                continue;
            }
            let columns: Vec<&str> = line.split_whitespace().collect();
            if let (Some(layer), [_, shown, _]) = (layers.last_mut(), &columns[..])
                && let Ok(at) = shown.parse::<u64>()
            {
                // A frame not shown yet has the largest number there is.
                layer.shown.push(at);
            }
        }
        (!layers.is_empty()).then_some(Layers { now, layers })
    }

    /// The frames `layer` showed in the last `window`, or is about to.
    fn frames(&self, layer: &Layer, window: Duration) -> u64 {
        let from = self.now.saturating_sub(window.as_nanos() as u64);
        layer.shown.iter().filter(|at| **at > from).count() as u64
    }

    /// The bars that drew in the last `window`, when they alone account for the `posted` frames
    /// the guest posted in it. `None` when another window drew, no bar did, or more frames were
    /// posted than the bars explain (a window moved without drawing).
    pub fn only_bars(&self, window: Duration, posted: u64) -> Option<Vec<String>> {
        let drew: Vec<(&Layer, u64)> = self.layers.iter().map(|l| (l, self.frames(l, window))).filter(|(_, n)| *n > 0).collect();
        let frames: u64 = drew.iter().map(|(_, n)| n).sum();
        (frames > 0 && posted <= frames * POSTED_PER_FRAME && drew.iter().all(|(l, _)| is_bar(&l.name))).then(|| {
            let mut names: Vec<String> = drew.iter().map(|(l, _)| short(&l.name).to_owned()).collect();
            names.sort();
            names.dedup();
            names
        })
    }

    /// Who drew in the last `window`, most frames first: `com.example.app/.Main (57 frames)`.
    pub fn drawing(&self, window: Duration) -> Vec<String> {
        let mut drew: Vec<(&str, u64)> =
            self.layers.iter().map(|l| (short(&l.name), self.frames(l, window))).filter(|(_, n)| *n > 0).collect();
        drew.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        drew.iter().map(|(name, n)| format!("{name} ({n} frame{})", if *n == 1 { "" } else { "s" })).collect()
    }
}

fn is_bar(name: &str) -> bool {
    BARS.contains(&short(name).trim_end_matches(|c: char| c.is_ascii_digit()))
}

/// A layer's window title: `5a9962c StatusBar#701` is `StatusBar`.
fn short(name: &str) -> &str {
    let name = name.rsplit_once('#').map_or(name, |(n, _)| n);
    match name.split_once(' ') {
        Some((id, rest)) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()) => rest,
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An API 35 emulator with Settings in front and the animated download icon in its status bar.
    const DOWNLOAD: &str = include_str!("../testdata/layers-download-icon-api35.txt");
    const HALF: Duration = Duration::from_millis(500);

    fn layers(lines: &[(&str, &[u64])]) -> Layers {
        let ms = |t: &u64| if *t == u64::MAX { i64::MAX as u64 } else { t * 1_000_000 };
        let body: String = lines
            .iter()
            .map(|(name, at)| format!("L {name}\n{}", at.iter().map(|t| format!("1\t{}\t1\n", ms(t))).collect::<String>()))
            .collect();
        Layers::parse(&format!("10.00 5.00\n{body}")).expect("layers")
    }

    #[test]
    fn a_download_icon_is_the_status_bars_alone() {
        let l = Layers::parse(DOWNLOAD).expect("layers");
        // Its two frames in the half second explain four posted ones.
        assert_eq!(l.only_bars(HALF, 4), Some(vec!["StatusBar".to_owned()]));
        assert_eq!(l.only_bars(HALF, 5), None);
        assert!(l.drawing(HALF)[0].starts_with("StatusBar ("), "{:?}", l.drawing(HALF));
    }

    #[test]
    fn another_window_drawing_is_not_the_bars_alone() {
        let l = layers(&[("StatusBar#7", &[9_600, 9_800]), ("com.example.app/.Main#9", &[9_700])]);
        assert_eq!(l.only_bars(HALF, 3), None);
        // The shade is the status bar's process, not a bar.
        assert_eq!(layers(&[("33ba883 NotificationShade#6", &[9_700])]).only_bars(HALF, 1), None);
        // Before the window it doesn't count.
        let l = layers(&[("StatusBar#7", &[9_600, 9_800]), ("com.example.app/.Main#9", &[9_400])]);
        assert_eq!(l.only_bars(HALF, 4), Some(vec!["StatusBar".to_owned()]));
        // A frame on its way to the screen is in it.
        let l = layers(&[("StatusBar#7", &[9_600, 9_800]), ("com.example.app/.Main#9", &[u64::MAX])]);
        assert_eq!(l.only_bars(HALF, 3), None);
    }

    #[test]
    fn frames_no_window_drew_are_a_window_moving() {
        let l = layers(&[("StatusBar#7", &[9_600, 9_800])]);
        assert_eq!(l.only_bars(HALF, 4), Some(vec!["StatusBar".to_owned()]));
        assert_eq!(l.only_bars(HALF, 5), None);
        assert_eq!(layers(&[("StatusBar#7", &[])]).only_bars(HALF, 0), None);
    }

    #[test]
    fn every_bar_is_known_by_its_title() {
        for name in ["StatusBar#703", "5a9962c StatusBar#701", "NavigationBar0#12", "Taskbar#725", "TopCarSystemBar#3"] {
            assert!(is_bar(name), "{name}");
        }
        for name in ["com.example.app/com.example.app.StatusBar#1", "NotificationShade#2", "StatusBarFake#1", "InputMethod#4"] {
            assert!(!is_bar(name), "{name}");
        }
    }

    #[test]
    fn what_was_drawing_is_named_most_first() {
        let l = layers(&[("StatusBar#7", &[9_800]), ("ab12 com.example.app/.Main#9", &[9_600, 9_700, 9_900]), ("Wallpaper#1", &[1_000])]);
        assert_eq!(l.drawing(HALF), ["com.example.app/.Main (3 frames)", "StatusBar (1 frame)"]);
        assert_eq!(Layers::parse(""), None);
        assert_eq!(Layers::parse("10.0 5.0\nCan't find service: SurfaceFlinger\n"), None);
    }
}
