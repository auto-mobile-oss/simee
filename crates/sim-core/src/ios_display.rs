//! What iOS itself reports about an Apple device type's display (#1355): the sensor housing it
//! keeps content out of (the Dynamic Island or the notch) and the safe-area insets a full-screen
//! app gets, portrait and landscape, in points.
//!
//! These are the device's own values, not a model. Each row was read from a booted simulator of
//! that type by a probe app: the housing is `UIScreen`'s `_exclusionArea` (its `rect`, in points
//! on the portrait screen, the region the system keeps out and draws the island in) and the insets
//! are a root view's `safeAreaInsets` with the app full screen, upright and turned to landscape.
//! Every row's landscape was measured both ways round (landscape-left and landscape-right, turned
//! with simee's own `rotate`) and the two are the same on every iPhone and iPad here
//! (`scripts/ios-safe-areas.sh`, #1511). Simulator framebuffers don't contain the island (the system draws it over the hardware cutout),
//! so a screenshot can't give it. A type with no row has no measured values; its overlays fall
//! back to simee's screen model ([`crate::overlay::Keepout::of`]).
//!
//! The desktop draws the safe-area outline and the cutout from these (`Keepout::with_display`),
//! and the body table places an iPhone's Dynamic Island with them, so the 3D view's island is the
//! one the system keeps out.

use sim_a11y::Bounds;
use sim_a11y::wire::{DisplaySafeArea, EdgeInsets};

use crate::overlay::{Insets, Rect, turn_rect};
use crate::rotation::Rotation;
use crate::screen_spec::CutoutKind;

/// The source of every row.
pub const SOURCE: &str = concat!(
    "measured on booted simulators on an Apple silicon Mac (Xcode 27.2 (27B52); iOS 26.5 (23F77), ",
    "the iPhone 17 also and the iPhone 18 Pro only on iOS 27.2 (24B8117); 2026-12-02, ",
    "scripts/ios-safe-areas.sh): UIScreen._exclusionArea.rect and a full-screen root view's ",
    "safeAreaInsets, portrait, landscape-left and landscape-right, on every iPhone and iPad in the ",
    "table but the aliases iPad-Pro-11-inch-M4-16GB and iPad-Pro-13-inch-M4-16GB, which were not ",
    "booted and share their 8 GB types' rows",
);

/// One device type's display as iOS reports it. Lengths are points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IosDisplay {
    /// The device type's identifier without `com.apple.CoreSimulator.SimDeviceType.`.
    pub id: &'static str,
    /// Other device types with the same display (a memory variant of an iPad).
    pub aliases: &'static [&'static str],
    /// The screen, portrait: width and height.
    pub points: (f32, f32),
    /// Pixels per point.
    pub scale: f32,
    /// The sensor housing as the system keeps it out: left, top, width, height on the portrait
    /// screen.
    pub cutout: Option<(CutoutKind, Rect)>,
    /// A full-screen app's safe area upright, and turned to landscape: either way round, since
    /// landscape-left and landscape-right measured the same on every row (#1511).
    pub portrait: Insets,
    pub landscape: Insets,
}

const fn insets(top: f32, left: f32, bottom: f32, right: f32) -> Insets {
    Insets { top, right, bottom, left }
}

const fn island(x: f32, y: f32, w: f32, h: f32) -> Option<(CutoutKind, Rect)> {
    Some((CutoutKind::Island, [x, y, w, h]))
}

/// One row per measured device type. Every row (cutout, portrait, both landscapes) was measured
/// again on 2026-12-02 with Xcode 27.2 on iOS 26.5 (the iPhone 18 Pro on iOS 27.2, the iPhone 17
/// on both) and matched; `measured_on_ios_26_5_and_27_2_both_ways_round` pins the readings.
pub const TABLE: &[IosDisplay] = &[
    IosDisplay {
        id: "iPhone-17",
        aliases: &[],
        points: (402.0, 874.0),
        scale: 3.0,
        cutout: island(138.333, 14.0, 125.0, 36.667),
        portrait: insets(62.0, 0.0, 34.0, 0.0),
        landscape: insets(0.0, 62.0, 20.0, 62.0),
    },
    IosDisplay {
        id: "iPhone-17-Pro",
        aliases: &[],
        points: (402.0, 874.0),
        scale: 3.0,
        cutout: island(138.333, 14.0, 125.0, 36.667),
        portrait: insets(62.0, 0.0, 34.0, 0.0),
        landscape: insets(0.0, 62.0, 20.0, 62.0),
    },
    IosDisplay {
        id: "iPhone-17-Pro-Max",
        aliases: &[],
        points: (440.0, 956.0),
        scale: 3.0,
        cutout: island(157.333, 14.0, 125.333, 36.667),
        portrait: insets(62.0, 0.0, 34.0, 0.0),
        landscape: insets(0.0, 62.0, 20.0, 62.0),
    },
    IosDisplay {
        id: "iPhone-Air",
        aliases: &[],
        points: (420.0, 912.0),
        scale: 3.0,
        cutout: island(147.333, 20.0, 125.333, 36.667),
        portrait: insets(68.0, 0.0, 34.0, 0.0),
        landscape: insets(0.0, 68.0, 20.0, 68.0),
    },
    IosDisplay {
        id: "iPhone-16e",
        aliases: &[],
        points: (390.0, 844.0),
        scale: 3.0,
        cutout: Some((CutoutKind::Notch, [90.0, 0.0, 210.0, 32.0])),
        portrait: insets(47.0, 0.0, 34.0, 0.0),
        landscape: insets(0.0, 47.0, 20.0, 47.0),
    },
    IosDisplay {
        id: "iPhone-16",
        aliases: &[],
        points: (393.0, 852.0),
        scale: 3.0,
        cutout: island(134.0, 11.333, 125.0, 36.667),
        portrait: insets(59.0, 0.0, 34.0, 0.0),
        landscape: insets(0.0, 59.0, 20.0, 59.0),
    },
    IosDisplay {
        id: "iPhone-16-Plus",
        aliases: &[],
        points: (430.0, 932.0),
        scale: 3.0,
        cutout: island(152.333, 11.333, 125.333, 36.667),
        portrait: insets(59.0, 0.0, 34.0, 0.0),
        landscape: insets(0.0, 59.0, 20.0, 59.0),
    },
    IosDisplay {
        id: "iPhone-16-Pro",
        aliases: &[],
        points: (402.0, 874.0),
        scale: 3.0,
        cutout: island(138.333, 14.0, 125.0, 36.667),
        portrait: insets(62.0, 0.0, 34.0, 0.0),
        landscape: insets(0.0, 62.0, 20.0, 62.0),
    },
    IosDisplay {
        id: "iPhone-16-Pro-Max",
        aliases: &[],
        points: (440.0, 956.0),
        scale: 3.0,
        cutout: island(157.333, 14.0, 125.333, 36.667),
        portrait: insets(62.0, 0.0, 34.0, 0.0),
        landscape: insets(0.0, 62.0, 20.0, 62.0),
    },
    // iOS 27.2: a narrower island than the 17 Pro's.
    IosDisplay {
        id: "iPhone-18-Pro",
        aliases: &[],
        points: (402.0, 874.0),
        scale: 3.0,
        cutout: island(153.667, 14.0, 94.667, 36.667),
        portrait: insets(62.0, 0.0, 34.0, 0.0),
        landscape: insets(0.0, 62.0, 20.0, 62.0),
    },
    // No cutout; landscape hides the status bar, so nothing is kept out.
    IosDisplay {
        id: "iPhone-SE-3rd-generation",
        aliases: &[],
        points: (375.0, 667.0),
        scale: 2.0,
        cutout: None,
        portrait: insets(20.0, 0.0, 0.0, 0.0),
        landscape: insets(0.0, 0.0, 0.0, 0.0),
    },
    // iPads: no cutout; the status bar (32 pt with iPadOS 26's window controls) and the home
    // indicator keep the same insets either way round (measured on each iPad, #1511).
    IosDisplay {
        id: "iPad-Pro-11-inch-M4",
        aliases: &["iPad-Pro-11-inch-M4-8GB", "iPad-Pro-11-inch-M4-16GB"],
        points: (834.0, 1210.0),
        scale: 2.0,
        cutout: None,
        portrait: insets(32.0, 0.0, 25.0, 0.0),
        landscape: insets(32.0, 0.0, 25.0, 0.0),
    },
    IosDisplay {
        id: "iPad-Pro-13-inch-M4",
        aliases: &["iPad-Pro-13-inch-M4-8GB", "iPad-Pro-13-inch-M4-16GB"],
        points: (1032.0, 1376.0),
        scale: 2.0,
        cutout: None,
        portrait: insets(32.0, 0.0, 25.0, 0.0),
        landscape: insets(32.0, 0.0, 25.0, 0.0),
    },
    IosDisplay {
        id: "iPad-Air-11-inch-M3",
        aliases: &[],
        points: (820.0, 1180.0),
        scale: 2.0,
        cutout: None,
        portrait: insets(32.0, 0.0, 25.0, 0.0),
        landscape: insets(32.0, 0.0, 25.0, 0.0),
    },
    IosDisplay {
        id: "iPad-Air-13-inch-M3",
        aliases: &[],
        points: (1024.0, 1366.0),
        scale: 2.0,
        cutout: None,
        portrait: insets(32.0, 0.0, 25.0, 0.0),
        landscape: insets(32.0, 0.0, 25.0, 0.0),
    },
    IosDisplay {
        id: "iPad-mini-A17-Pro",
        aliases: &[],
        points: (744.0, 1133.0),
        scale: 2.0,
        cutout: None,
        portrait: insets(32.0, 0.0, 25.0, 0.0),
        landscape: insets(32.0, 0.0, 25.0, 0.0),
    },
    IosDisplay {
        id: "iPad-A16",
        aliases: &[],
        points: (820.0, 1180.0),
        scale: 2.0,
        cutout: None,
        portrait: insets(32.0, 0.0, 25.0, 0.0),
        landscape: insets(32.0, 0.0, 25.0, 0.0),
    },
];

/// The row for a device type (`com.apple.CoreSimulator.SimDeviceType.iPhone-17` or `iPhone-17`).
pub fn get(device_type_id: &str) -> Option<&'static IosDisplay> {
    let id = device_type_id.rsplit('.').next().unwrap_or(device_type_id);
    TABLE.iter().find(|d| d.id == id || d.aliases.contains(&id))
}

impl IosDisplay {
    /// The runtimes this row was measured on ([`SOURCE`]): iOS 26.5 for every row but the iPhone
    /// 18 Pro (iOS 27.2 only, its first runtime) and the iPhone 17 (both), as runtime identifiers
    /// end (`com.apple.CoreSimulator.SimRuntime.iOS-26-5`).
    pub fn measured_on(&self) -> &'static [&'static str] {
        match self.id {
            "iPhone-18-Pro" => &["iOS-27-2"],
            "iPhone-17" => &["iOS-26-5", "iOS-27-2"],
            _ => &["iOS-26-5"],
        }
    }

    /// Whether this row was measured on runtime `runtime_id` (a full identifier or its last part).
    pub fn measured_on_runtime(&self, runtime_id: &str) -> bool {
        let id = runtime_id.rsplit('.').next().unwrap_or(runtime_id);
        self.measured_on().contains(&id)
    }

    /// The safe area in points for a screen shown turned clockwise by `turn` (the interface's
    /// orientation): iOS reports the insets in the turned interface's own frame, and they aren't
    /// the upright ones turned (an iPhone's landscape keeps the same margin left and right, and a
    /// shorter home indicator).
    pub fn safe_area_pt(&self, turn: Rotation) -> Insets {
        if turn.is_sideways() { self.landscape } else { self.portrait }
    }

    /// The safe area in the pixels of a frame drawn `panel` (as the panel lies, portrait) and
    /// shown turned by `turn`.
    pub fn safe_area_px(&self, panel: (u32, u32), turn: Rotation) -> Insets {
        let k = self.px_per_pt(panel);
        let Insets { top, right, bottom, left } = self.safe_area_pt(turn);
        Insets { top: top * k, right: right * k, bottom: bottom * k, left: left * k }
    }

    /// The cutout in the pixels of a frame drawn `panel`, as the panel lies (before any turn).
    pub fn cutout_px(&self, panel: (u32, u32)) -> Option<(CutoutKind, Rect)> {
        let k = self.px_per_pt(panel);
        self.cutout.map(|(kind, [x, y, w, h])| (kind, [x * k, y * k, w * k, h * k]))
    }

    /// The cutout on a body's screen of `ppi`: its center relative to the screen's center (y up)
    /// and its size, mm.
    pub fn cutout_mm(&self, ppi: f32) -> Option<(CutoutKind, [f32; 2], [f32; 2])> {
        let mm = self.scale * crate::screen_spec::MM_PER_INCH / ppi.max(f32::EPSILON);
        let (w, h) = self.points;
        self.cutout.map(|(kind, [x, y, cw, ch])| {
            let center = [(x + cw / 2.0 - w / 2.0) * mm, (h / 2.0 - (y + ch / 2.0)) * mm];
            (kind, center, [cw * mm, ch * mm])
        })
    }

    /// The frame's pixels per point: its width over the portrait screen's, so a frame drawn smaller
    /// than the panel (a headless scene) keeps the proportions.
    pub fn px_per_pt(&self, panel: (u32, u32)) -> f32 {
        panel.0.min(panel.1).max(1) as f32 / self.points.0.min(self.points.1).max(1.0)
    }
}

/// The safe area an observe frame's display carries (#4454): `device_type`'s measured insets and
/// housing on its `panel` (the portrait screen's pixels) turned `turn` clockwise quarter turns.
/// `None` for a type with no row, or a panel the row isn't of (an iPhone Duo's inner screen).
pub fn wire_safe_area(device_type: &str, panel: (u32, u32), turn: u8) -> Option<DisplaySafeArea> {
    let row = get(device_type)?;
    let of_row = |px: u32, pt: f32| (px as f32 - pt * row.scale).abs() <= row.scale;
    if !of_row(panel.0, row.points.0) || !of_row(panel.1, row.points.1) {
        return None;
    }
    // The content turned one way is shown upright by turning the panel back the other.
    let turn = Rotation::from_quarters(4 - u32::from(turn % 4));
    let insets = row.safe_area_px(panel, turn);
    let px = |v: f32| v.round() as i32;
    let cutout = row.cutout_px(panel).map(|(_, r)| {
        let [x, y, w, h] = turn_rect(r, (panel.0 as f32, panel.1 as f32), turn);
        Bounds { x: px(x), y: px(y), width: px(w), height: px(h) }
    });
    let insets = EdgeInsets { top: px(insets.top), bottom: px(insets.bottom), left: px(insets.left), right: px(insets.right) };
    Some(DisplaySafeArea { source: "measured".into(), insets, cutout })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frames_safe_area_turns_with_the_interface() {
        let at = |turn| wire_safe_area("com.apple.CoreSimulator.SimDeviceType.iPhone-17", (1206, 2622), turn).expect("a row");
        let edges = |a: &DisplaySafeArea| (a.insets.top, a.insets.bottom, a.insets.left, a.insets.right);
        assert_eq!(edges(&at(0)), (186, 102, 0, 0));
        assert_eq!(at(0).cutout, Some(Bounds { x: 415, y: 42, width: 375, height: 110 }));
        // Landscape right (the device turned counterclockwise): the housing is on the left.
        assert_eq!((edges(&at(1)), at(1).cutout.map(|c| (c.x, c.width, c.height))), ((0, 60, 186, 186), Some((42, 110, 375))));
        assert_eq!((edges(&at(3)), at(3).cutout.map(|c| (c.x, c.width, c.height))), ((0, 60, 186, 186), Some((2622 - 42 - 110, 110, 375))));
        // Another panel than the row's, and a type with none.
        assert_eq!(wire_safe_area("com.apple.CoreSimulator.SimDeviceType.iPhone-17", (2007, 2853), 1), None);
        assert_eq!(wire_safe_area("com.example.Unknown", (1206, 2622), 0), None);
    }

    #[test]
    fn each_row_names_the_runtimes_it_was_measured_on() {
        let row = |id| get(id).expect("a row");
        assert!(row("iPhone-17-Pro").measured_on_runtime("com.apple.CoreSimulator.SimRuntime.iOS-26-5"));
        assert!(!row("iPhone-17-Pro").measured_on_runtime("com.apple.CoreSimulator.SimRuntime.iOS-27-2"));
        assert!(row("iPhone-17").measured_on_runtime("iOS-27-2") && row("iPhone-17").measured_on_runtime("iOS-26-5"));
        assert_eq!(row("iPhone-18-Pro").measured_on(), ["iOS-27-2"]);
        for d in TABLE {
            assert!(SOURCE.contains("26.5") && !d.measured_on().is_empty(), "{}", d.id);
        }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn a_device_type_finds_its_row_by_either_spelling() {
        assert_eq!(get("com.apple.CoreSimulator.SimDeviceType.iPhone-17").map(|d| d.id), Some("iPhone-17"));
        assert_eq!(get("iPhone-17-Pro-Max").map(|d| d.id), Some("iPhone-17-Pro-Max"));
        assert!(get("iPhone-17-Pro-Maxi").is_none() && get("").is_none());
    }

    #[test]
    fn every_row_is_whole_pixels_and_inside_its_screen() {
        let mut ids = std::collections::HashSet::new();
        for d in TABLE {
            assert!(ids.insert(d.id) && d.aliases.iter().all(|a| ids.insert(a)), "{} listed twice", d.id);
            let (w, h) = d.points;
            assert!(w < h, "{}: portrait", d.id);
            // A point length times the scale is a whole number of pixels (the values are thirds).
            let px = |v: f32| (v * d.scale - (v * d.scale).round()).abs() < 0.01;
            assert!(px(w) && px(h), "{}", d.id);
            for i in [d.portrait, d.landscape] {
                assert!(i.top + i.bottom < h && i.left + i.right < h, "{}: {i:?}", d.id);
            }
            if let Some((_, [x, y, cw, ch])) = d.cutout {
                assert!([x, y, cw, ch].into_iter().all(px), "{}: whole pixels", d.id);
                assert!(x >= 0.0 && y >= 0.0 && x + cw <= w && y + ch <= h, "{}: on the screen", d.id);
                // Centered to within a pixel: iOS's rect is a third of a point off on some types.
                assert!((x + cw / 2.0 - w / 2.0).abs() <= 1.0 / d.scale + 0.01, "{}: centered", d.id);
                assert!(y + ch <= d.portrait.top, "{}: the safe area starts below the cutout", d.id);
            }
        }
    }

    #[test]
    fn the_iphone_17_matches_what_ios_26_5_reports() {
        // The values the owner's "AutoMobile CI iPhone (26.5)" (an iPhone 17) reports.
        let d = get("iPhone-17").expect("row");
        let (kind, r) = d.cutout_px((1206, 2622)).expect("island");
        assert_eq!(kind, CutoutKind::Island);
        // 125 x 36.67 pt from 14 pt down: 375 x 110 px from 42 px, centered on 1206 px.
        assert!(close(r[0], 415.0) && close(r[1], 42.0) && close(r[2], 375.0) && close(r[3], 110.0), "{r:?}");
        let up = d.safe_area_px((1206, 2622), Rotation::Deg0);
        assert_eq!(up, Insets { top: 186.0, right: 0.0, bottom: 102.0, left: 0.0 });
        // Landscape isn't the upright insets turned: 62 pt on both sides, 20 pt for the indicator.
        for turn in [Rotation::Deg90, Rotation::Deg270] {
            assert_eq!(d.safe_area_px((1206, 2622), turn), Insets { top: 0.0, right: 186.0, bottom: 60.0, left: 186.0 });
        }
        assert_ne!(d.safe_area_pt(Rotation::Deg90), d.portrait.turned(Rotation::Deg90));
    }

    #[test]
    fn landscape_is_what_ios_reports_not_portrait_turned() {
        // An iPhone with an island: the same margin both sides, a shorter home indicator.
        let pro = get("iPhone-16-Pro").expect("row");
        assert_eq!(pro.safe_area_pt(Rotation::Deg270), Insets { top: 0.0, right: 62.0, bottom: 20.0, left: 62.0 });
        // The SE hides its status bar in landscape; an iPad keeps its insets either way round.
        assert_eq!(get("iPhone-SE-3rd-generation").expect("row").safe_area_pt(Rotation::Deg90), Insets::default());
        let ipad = get("com.apple.CoreSimulator.SimDeviceType.iPad-Pro-11-inch-M4-16GB").expect("an alias");
        assert_eq!(ipad.safe_area_pt(Rotation::Deg90), ipad.safe_area_pt(Rotation::Deg0));
    }

    /// A device type, its cutout, and its insets portrait, landscape-left and landscape-right.
    type Reading = (&'static str, Option<[f32; 4]>, [f32; 4], [f32; 4], [f32; 4]);

    /// What iOS reported on 2026-12-02 (Xcode 27.2; iOS 26.5, the iPhone 18 Pro on iOS 27.2, the
    /// iPhone 17 on both), read by `scripts/ios-safe-areas.sh` after simee's `rotate` turned each
    /// device: the cutout, then the insets (top, left, bottom, right) portrait, landscape-left and
    /// landscape-right. The iPads were measured on their 8 GB / base variants; the iPad Pro M4
    /// `-16GB` aliases were not booted.
    #[rustfmt::skip]
    const MEASURED: &[Reading] = &[
        ("iPhone-17", Some([138.333, 14.0, 125.0, 36.667]), [62.0, 0.0, 34.0, 0.0], [0.0, 62.0, 20.0, 62.0], [0.0, 62.0, 20.0, 62.0]),
        ("iPhone-17-Pro", Some([138.333, 14.0, 125.0, 36.667]), [62.0, 0.0, 34.0, 0.0], [0.0, 62.0, 20.0, 62.0], [0.0, 62.0, 20.0, 62.0]),
        ("iPhone-17-Pro-Max", Some([157.333, 14.0, 125.333, 36.667]), [62.0, 0.0, 34.0, 0.0], [0.0, 62.0, 20.0, 62.0], [0.0, 62.0, 20.0, 62.0]),
        ("iPhone-Air", Some([147.333, 20.0, 125.333, 36.667]), [68.0, 0.0, 34.0, 0.0], [0.0, 68.0, 20.0, 68.0], [0.0, 68.0, 20.0, 68.0]),
        ("iPhone-16e", Some([90.0, 0.0, 210.0, 32.0]), [47.0, 0.0, 34.0, 0.0], [0.0, 47.0, 20.0, 47.0], [0.0, 47.0, 20.0, 47.0]),
        ("iPhone-16", Some([134.0, 11.333, 125.0, 36.667]), [59.0, 0.0, 34.0, 0.0], [0.0, 59.0, 20.0, 59.0], [0.0, 59.0, 20.0, 59.0]),
        ("iPhone-16-Plus", Some([152.333, 11.333, 125.333, 36.667]), [59.0, 0.0, 34.0, 0.0], [0.0, 59.0, 20.0, 59.0], [0.0, 59.0, 20.0, 59.0]),
        ("iPhone-16-Pro", Some([138.333, 14.0, 125.0, 36.667]), [62.0, 0.0, 34.0, 0.0], [0.0, 62.0, 20.0, 62.0], [0.0, 62.0, 20.0, 62.0]),
        ("iPhone-16-Pro-Max", Some([157.333, 14.0, 125.333, 36.667]), [62.0, 0.0, 34.0, 0.0], [0.0, 62.0, 20.0, 62.0], [0.0, 62.0, 20.0, 62.0]),
        ("iPhone-18-Pro", Some([153.667, 14.0, 94.667, 36.667]), [62.0, 0.0, 34.0, 0.0], [0.0, 62.0, 20.0, 62.0], [0.0, 62.0, 20.0, 62.0]),
        ("iPhone-SE-3rd-generation", None, [20.0, 0.0, 0.0, 0.0], [0.0; 4], [0.0; 4]),
        ("iPad-Pro-11-inch-M4-8GB", None, [32.0, 0.0, 25.0, 0.0], [32.0, 0.0, 25.0, 0.0], [32.0, 0.0, 25.0, 0.0]),
        ("iPad-Pro-13-inch-M4-8GB", None, [32.0, 0.0, 25.0, 0.0], [32.0, 0.0, 25.0, 0.0], [32.0, 0.0, 25.0, 0.0]),
        ("iPad-Air-11-inch-M3", None, [32.0, 0.0, 25.0, 0.0], [32.0, 0.0, 25.0, 0.0], [32.0, 0.0, 25.0, 0.0]),
        ("iPad-Air-13-inch-M3", None, [32.0, 0.0, 25.0, 0.0], [32.0, 0.0, 25.0, 0.0], [32.0, 0.0, 25.0, 0.0]),
        ("iPad-mini-A17-Pro", None, [32.0, 0.0, 25.0, 0.0], [32.0, 0.0, 25.0, 0.0], [32.0, 0.0, 25.0, 0.0]),
        ("iPad-A16", None, [32.0, 0.0, 25.0, 0.0], [32.0, 0.0, 25.0, 0.0], [32.0, 0.0, 25.0, 0.0]),
    ];

    #[test]
    fn measured_on_ios_26_5_and_27_2_both_ways_round() {
        let at = |[top, left, bottom, right]: [f32; 4]| insets(top, left, bottom, right);
        for &(id, cutout, portrait, left, right) in MEASURED {
            let d = get(id).unwrap_or_else(|| panic!("{id}: no row"));
            assert_eq!(d.cutout.map(|(_, r)| r), cutout, "{id}: cutout");
            assert_eq!(d.safe_area_pt(Rotation::Deg0), at(portrait), "{id}: portrait");
            // Rotation turns clockwise: a quarter turn shows the device turned right (its top on
            // the right, landscape-right), three show it turned left.
            assert_eq!(d.safe_area_pt(Rotation::Deg90), at(right), "{id}: landscape-right");
            assert_eq!(d.safe_area_pt(Rotation::Deg270), at(left), "{id}: landscape-left");
        }
        // Every row was measured.
        for d in TABLE {
            assert!(MEASURED.iter().any(|m| get(m.0).map(|r| r.id) == Some(d.id)), "{}: not measured", d.id);
        }
    }

    #[test]
    fn source_names_the_aliases_that_were_not_booted() {
        // An alias shares its row's display without having been booted itself: SOURCE says so.
        let booted = |a: &str| MEASURED.iter().any(|m| m.0 == a);
        for a in TABLE.iter().flat_map(|d| d.aliases).filter(|a| !booted(a)) {
            assert!(SOURCE.contains(a), "SOURCE doesn't name {a}, which wasn't booted");
        }
        assert!(SOURCE.contains("Apple silicon"), "SOURCE names the machine");
    }

    #[test]
    fn a_frame_drawn_smaller_scales_by_its_own_pixels_per_point() {
        // A headless scene draws the iPhone 17 at one pixel a point.
        let d = get("iPhone-17").expect("row");
        let (_, r) = d.cutout_px((402, 874)).expect("island");
        assert!(close(r[1], 14.0) && close(r[3], 36.667), "{r:?}");
        assert!(close(d.safe_area_px((402, 874), Rotation::Deg0).top, 62.0));
        // The panel's size as it lies decides, whichever way round it is passed.
        assert_eq!(d.safe_area_px((874, 402), Rotation::Deg0), d.safe_area_px((402, 874), Rotation::Deg0));
    }

    #[test]
    fn the_island_in_millimeters_lands_back_on_its_pixels() {
        let d = get("iPhone-17").expect("row");
        let (_, center, size) = d.cutout_mm(460.0).expect("island");
        let px = |mm: f32| mm * 460.0 / crate::screen_spec::MM_PER_INCH;
        // 14 + 36.67 / 2 = 32.33 pt from the top: 437 - 32.33 = 404.67 pt above the middle.
        // Its center is 200.83 pt across the 402 pt screen, as iOS reports it: 0.5 px left.
        assert!(close(px(center[1]), 404.667 * 3.0) && close(px(center[0]), -0.5), "{center:?}");
        assert!(close(px(size[0]), 375.0) && close(px(size[1]), 110.0), "{size:?}");
    }
}
