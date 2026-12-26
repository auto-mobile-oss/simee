//! Which display a boot on x86_64 Linux gives the guest (#1655), on simee's own board or in QEMU: the
//! AVD's own, or the `software-lite` profile's 540x960 at 30 Hz.
//!
//! Without KVM (software mode) the guest's CPU and SwiftShader's frames share the host's few cores, and a 30 Hz
//! display settled idle host CPU at 0.61 against 0.73 cores (docs/android.md "Software mode").
//! A headless boot (no window: `-no-window`, CI, a host with no display) has nobody to see 60 Hz,
//! so it defaults to the lite profile; a person at a display, an explicit `-profile` or an AVD that
//! sets its own screen or refresh rate keeps what they chose. Only phones are shrunk, asked or
//! not: the other form factors have screens of their own (`-create-avd` refuses the profile for
//! them too). The AVD's files are never rewritten: the choice is applied to the in-memory config of
//! this boot. Only x86_64 Linux reads it; a boot on Apple silicon or arm64 Linux refuses
//! `-profile software-lite` ([`hypervisor_boot`]) rather than ignore it.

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
    /// The user chose the screen (`Avd::lcd_chosen`), whatever its size.
    pub avd_lcd_chosen: bool,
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
    match (i.requested, i.phone) {
        (Some(FULL), _) => return Decision::full("-profile full"),
        (Some(_), false) => {
            return Decision::full("-profile software-lite shrinks phones only; this image's form factor has a screen of its own");
        }
        (Some(_), true) => {
            return Decision { lcd: Some(SOFTWARE_LITE_LCD), vsync_hz: Some(SOFTWARE_LITE_VSYNC_HZ), why: "-profile software-lite".into() };
        }
        (None, false) => return Decision::full("this image's form factor has a screen of its own"),
        (None, true) => {}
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
    let screen_free = !i.avd_lcd_chosen && i.avd_lcd == CREATED_LCD;
    let vsync_free = !i.avd_vsync_set;
    if !screen_free && !vsync_free {
        return Decision::full("the AVD sets its own screen and refresh rate");
    }
    Decision {
        lcd: screen_free.then_some(SOFTWARE_LITE_LCD),
        vsync_hz: vsync_free.then_some(SOFTWARE_LITE_VSYNC_HZ),
        why: format!("the default for a headless boot on x86_64 Linux ({headless})"),
    }
}

/// Whether a boot on Apple silicon or arm64 Linux can take `-profile requested`.
/// It gives the guest the AVD's own display, so `full` is what it does anyway; `software-lite` is
/// refused, not ignored.
#[cfg_attr(not(hv), allow(dead_code))]
pub fn hypervisor_boot(requested: Option<&str>) -> Result<(), String> {
    match requested {
        None | Some(FULL) => Ok(()),
        Some(name) => Err(format!(
            "-profile {name} chooses the display of a boot on x86_64 Linux; this host boots \
             at the AVD's own display. For a smaller phone make one with \
             emu -create-avd NAME -sysdir ... -profile {name}, or boot with -profile full"
        )),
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
        avd_lcd_chosen: avd.lcd_chosen(),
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
    fn a_headless_boot_defaults_to_lite() {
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
    fn a_chosen_default_sized_screen_stays() {
        let d = decide(&Input { avd_lcd_chosen: true, ..headless() });
        assert_eq!((d.lcd, d.vsync_hz), (None, Some(30)), "720x1280@320 was the user's choice");
        // An unmarked AVD of the same size still counts as untouched.
        assert_eq!(decide(&headless()).lcd, Some(SOFTWARE_LITE_LCD));
    }

    #[test]
    fn software_lite_shrinks_only_phones() {
        // A TV, watch or other form factor keeps its own screen even when asked, as `-create-avd`
        // refuses to make one with the profile.
        let tv = Input { requested: Some("software-lite"), phone: false, avd_lcd: (1920, 1080, 320), ..headless() };
        let d = decide(&tv);
        assert!(!d.lite(), "{d:?}");
        assert!(d.why.contains("software-lite") && d.why.contains("phone"), "says why it wasn't applied: {}", d.why);
        assert!(d.banner().contains("full"), "{}", d.banner());
        // A phone asked for it still gets it, whatever it set and wherever it shows.
        let phone = Input { requested: Some("software-lite"), no_window: false, avd_lcd: (1080, 2400, 420), ..headless() };
        assert_eq!((decide(&phone).lcd, decide(&phone).vsync_hz), (Some(SOFTWARE_LITE_LCD), Some(SOFTWARE_LITE_VSYNC_HZ)));
    }

    #[test]
    fn a_hypervisor_boot_refuses_software_lite_and_takes_full() {
        assert_eq!(hypervisor_boot(None), Ok(()));
        assert_eq!(hypervisor_boot(Some(FULL)), Ok(()), "the AVD's own display is what a hypervisor boot gives");
        let why = hypervisor_boot(Some("software-lite")).expect_err("refused, not silently ignored");
        assert!(why.contains("-profile software-lite") && why.contains("a boot on x86_64 Linux"), "{why}");
        assert!(why.contains("-create-avd") && why.contains("-profile full"), "says what to do instead: {why}");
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
            features: Default::default(),
        };
        std::sync::Arc::make_mut(&mut avd.config).extend([("hw.lcd.width".to_owned(), "720".to_owned())]);
        let before = avd.config.clone();
        let d = decide(&headless());
        apply(&mut avd, &d);
        assert_eq!((avd.lcd(), avd.vsync_hz()), ((540, 960, 240), 30));
        assert_ne!(before, avd.config);
    }
}
