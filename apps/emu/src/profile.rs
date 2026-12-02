//! Which display a software-mode boot gives the guest (#1655): the AVD's own, or the
//! `software-lite` profile's 540x960 at 30 Hz.
//!
//! In software mode the guest's CPU and SwiftShader's frames share the host's few cores, and a 30 Hz
//! display settled idle host CPU at 0.61 against 0.73 cores (docs/android.md "Software mode").
//! A headless boot (no window: `-no-window`, CI, a host with no display) has nobody to see 60 Hz,
//! so it defaults to the lite profile; a person at a display, an explicit `-profile` or an AVD that
//! sets its own screen or refresh rate keeps what they chose. The AVD's files are never rewritten:
//! the choice is applied to the in-memory config of this boot.

use emu_avd::{Avd, SOFTWARE_LITE_LCD, SOFTWARE_LITE_VSYNC_HZ};

/// The screen `emu -create-avd` gives a phone without `-lcd`; an AVD still at it hasn't chosen one.
const CREATED_LCD: (u32, u32, u32) = (720, 1280, 320);

/// `-profile full`: the AVD's own display, whatever the host.
pub const FULL: &str = "full";

/// What the decision reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Input<'a> {
    /// `-profile NAME` at boot (`software-lite` or `full`).
    pub requested: Option<&'a str>,
    pub no_window: bool,
    /// `CI` is set in the environment.
    pub ci: bool,
    /// The host has a display to show a window on.
    pub display: bool,
    /// The AVD is a phone: the other form factors have screens of their own.
    pub phone: bool,
    /// `hw.lcd.vsync` is in the AVD's `config.ini`.
    pub avd_vsync_set: bool,
    pub avd_lcd: (u32, u32, u32),
}

/// What a boot applies on top of the AVD's config, and why (the boot banner's line).
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub lcd: Option<(u32, u32, u32)>,
    pub vsync_hz: Option<u32>,
    pub why: String,
}

impl Decision {
    fn full(why: &str) -> Decision {
        Decision { lcd: None, vsync_hz: None, why: why.to_owned() }
    }

    /// Whether the boot runs the lite profile (in whole or in part).
    pub fn lite(&self) -> bool {
        self.lcd.is_some() || self.vsync_hz.is_some()
    }

    /// The `emu:` line the boot prints.
    pub fn banner(&self) -> String {
        if self.lite() {
            let (w, h, dpi) = self.lcd.unwrap_or_default();
            let screen = if self.lcd.is_some() { format!("{w}x{h} at {dpi} dpi") } else { "the AVD's screen".into() };
            let hz = self.vsync_hz.map_or("the AVD's refresh rate".to_owned(), |hz| format!("{hz} Hz"));
            format!("emu: display profile software-lite ({screen}, {hz}): {}; -profile full keeps the AVD's own display", self.why)
        } else {
            format!("emu: display profile full (the AVD's own display): {}", self.why)
        }
    }
}

/// Whether `CI` names a CI run (any value but empty, `0` or `false`).
pub fn is_ci(value: Option<&str>) -> bool {
    value.is_some_and(|v| !matches!(v.trim(), "" | "0" | "false"))
}

pub fn decide(i: &Input) -> Decision {
    match i.requested {
        Some(FULL) => return Decision::full("-profile full"),
        Some(_) => {
            return Decision { lcd: Some(SOFTWARE_LITE_LCD), vsync_hz: Some(SOFTWARE_LITE_VSYNC_HZ), why: "-profile software-lite".into() };
        }
        None => {}
    }
    if !i.phone {
        return Decision::full("this image's form factor has a screen of its own");
    }
    let headless = if i.no_window {
        "-no-window"
    } else if i.ci {
        "CI is set"
    } else if !i.display {
        "no display on this host"
    } else {
        return Decision::full("a window can show it");
    };
    let screen_free = i.avd_lcd == CREATED_LCD;
    let vsync_free = !i.avd_vsync_set;
    if !screen_free && !vsync_free {
        return Decision::full("the AVD sets its own screen and refresh rate");
    }
    Decision {
        lcd: screen_free.then_some(SOFTWARE_LITE_LCD),
        vsync_hz: vsync_free.then_some(SOFTWARE_LITE_VSYNC_HZ),
        why: format!("headless software mode by default ({headless})"),
    }
}

/// The decision for `avd` under `opts`, read from the host's environment.
pub fn for_boot(avd: &Avd, requested: Option<&str>, no_window: bool) -> Decision {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    decide(&Input {
        requested,
        no_window,
        ci: is_ci(std::env::var("CI").ok().as_deref()),
        display: var("DISPLAY").is_some() || var("WAYLAND_DISPLAY").is_some(),
        phone: avd.is_phone(),
        avd_vsync_set: avd.get("hw.lcd.vsync").is_some(),
        avd_lcd: avd.lcd(),
    })
}

/// `avd` with the decision applied to its in-memory config (never written back).
pub fn apply(avd: &mut Avd, d: &Decision) {
    let config = std::sync::Arc::make_mut(&mut avd.config);
    if let Some((w, h, dpi)) = d.lcd {
        config.insert("hw.lcd.width".into(), w.to_string());
        config.insert("hw.lcd.height".into(), h.to_string());
        config.insert("hw.lcd.density".into(), dpi.to_string());
    }
    if let Some(hz) = d.vsync_hz {
        config.insert("hw.lcd.vsync".into(), hz.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headless() -> Input<'static> {
        Input { no_window: true, display: true, phone: true, avd_lcd: CREATED_LCD, ..Input::default() }
    }

    #[test]
    fn headless_software_mode_defaults_to_lite() {
        for i in [
            headless(),
            Input { no_window: false, ci: true, display: true, ..headless() },
            Input { no_window: false, display: false, ..headless() },
        ] {
            let d = decide(&i);
            assert_eq!((d.lcd, d.vsync_hz), (Some((540, 960, 240)), Some(30)), "{i:?}");
            assert!(d.banner().contains("software-lite") && d.banner().contains("-profile full"), "{}", d.banner());
        }
        assert!(decide(&headless()).why.contains("-no-window"));
    }

    #[test]
    fn a_window_on_a_display_keeps_the_full_profile() {
        let d = decide(&Input { no_window: false, ..headless() });
        assert!(!d.lite());
        assert!(d.banner().contains("full") && d.banner().contains("window"), "{}", d.banner());
    }

    #[test]
    fn an_explicit_profile_wins_both_ways() {
        let lite =
            Input { requested: Some("software-lite"), no_window: false, avd_vsync_set: true, avd_lcd: (1080, 2400, 420), ..headless() };
        assert_eq!(decide(&lite).lcd, Some(SOFTWARE_LITE_LCD));
        assert_eq!(decide(&lite).vsync_hz, Some(30));
        let full = Input { requested: Some(FULL), ..headless() };
        assert!(!decide(&full).lite());
        assert!(decide(&full).why.contains("-profile full"));
    }

    #[test]
    fn what_the_avd_sets_stays() {
        let d = decide(&Input { avd_vsync_set: true, ..headless() });
        assert_eq!((d.lcd, d.vsync_hz), (Some(SOFTWARE_LITE_LCD), None), "the screen is still free");
        let d = decide(&Input { avd_lcd: (1080, 2400, 420), ..headless() });
        assert_eq!((d.lcd, d.vsync_hz), (None, Some(30)), "the screen is the AVD's own");
        let d = decide(&Input { avd_vsync_set: true, avd_lcd: (1080, 2400, 420), ..headless() });
        assert!(!d.lite() && d.why.contains("AVD"), "{d:?}");
    }

    #[test]
    fn other_form_factors_keep_their_screens() {
        let d = decide(&Input { phone: false, ..headless() });
        assert!(!d.lite() && d.why.contains("form factor"), "{d:?}");
    }

    #[test]
    fn ci_reads_the_usual_values() {
        assert!(is_ci(Some("true")) && is_ci(Some("1")));
        assert!(!is_ci(None) && !is_ci(Some("")) && !is_ci(Some("0")) && !is_ci(Some("false")));
    }

    #[test]
    fn applying_edits_the_copy_only() {
        let mut avd = emu_avd::Avd {
            name: "t".into(),
            dir: "/nonexistent".into(),
            config: Default::default(),
            sysdir: "/nonexistent".into(),
            sdk_root: None,
        };
        std::sync::Arc::make_mut(&mut avd.config).extend([("hw.lcd.width".to_owned(), "720".to_owned())]);
        let before = avd.config.clone();
        let d = decide(&headless());
        apply(&mut avd, &d);
        assert_eq!((avd.lcd(), avd.vsync_hz()), ((540, 960, 240), 30));
        assert_ne!(before, avd.config);
    }
}
