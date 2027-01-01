//! Which of an Apple simulator's framebuffer ports is its main display.
//!
//! A device's I/O ports include one framebuffer per screen. Most devices have a single class-0
//! (built-in) framebuffer; Apple TV renders only to its TVOut port (class 1). The iPhone Duo
//! (iOS 27.1 runtimes on) has two built-in screens, the outer one (`LCD`, the device type's main
//! screen, which `simctl io` calls `primary`) and the inner one (`LCD-1`), and the inner one comes
//! first in port order; folded, it stays black.

/// What is known of one framebuffer port, in port order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Port {
    /// The display class: 0 built-in, 1 external (TVOut). `None` when the port doesn't say.
    pub class: Option<u16>,
    /// The surface's size in pixels, once it has rendered one.
    pub size: Option<(u32, u32)>,
}

/// The main display's index: the built-in (class-0) port whose surface is the device type's main
/// screen (`screen`, in pixels, either orientation) when there are several, else the first
/// built-in port, else the first port. `None` without ports.
pub fn main_port(ports: &[Port], screen: Option<(u32, u32)>) -> Option<usize> {
    let builtin: Vec<usize> = (0..ports.len()).filter(|&i| ports[i].class == Some(0)).collect();
    if builtin.len() > 1
        && let Some((w, h)) = screen
        && let Some(&i) = builtin.iter().find(|&&i| ports[i].size.is_some_and(|s| s == (w, h) || s == (h, w)))
    {
        return Some(i);
    }
    builtin.first().copied().or(if ports.is_empty() { None } else { Some(0) })
}

/// The second built-in screen's index (the iPhone Duo's inner screen): the built-in port that
/// isn't [`main_port`]. `None` for a device with one built-in screen.
pub fn inner_port(ports: &[Port], screen: Option<(u32, u32)>) -> Option<usize> {
    let main = main_port(ports, screen)?;
    (0..ports.len()).find(|&i| i != main && ports[i].class == Some(0))
}

/// Whether the main display can only be chosen by its size: more than one built-in port.
pub fn needs_sizes(classes: &[Option<u16>]) -> bool {
    classes.iter().filter(|c| **c == Some(0)).count() > 1
}

/// One screen of an iPhone as `devices` lists it under `displays`.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct DisplayRow {
    /// The `display` parameter's name for it: `main`, `carplay` (`car` is an alias) or `external`.
    pub name: &'static str,
    /// What the screen is: the device's own (`builtin`), the car's (`car`) or an external display (`external`).
    pub kind: &'static str,
    /// The surface's width in pixels; `None` when the screen isn't up and its size isn't known.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Surface pixels per point; `None` when not known. CarPlay's surface is 1x pixels.
    pub scale: Option<f64>,
    /// Whether the screen exists now: the main one on a booted phone, CarPlay once attached.
    pub on: bool,
}

/// An iPhone's or iPad's screens: its main one, an iPhone's CarPlay display, and the external display
/// (#6423). The last two are the device's one external (TVOut) screen, so at most one of them is on.
/// `main` is the main surface's size and scale on a booted device. `carplay` is the car's size when
/// attached, else `None`, with `carplay_plan` the size `carplay on` would attach (`carplay::plan`),
/// shown while it is off; `None` for a device CarPlay can't attach to, which gets no row for it.
/// `external` is the external display's size and scale while it is on.
pub fn phone_displays(
    main: Option<((u32, u32), Option<f64>)>,
    carplay: Option<(u32, u32)>,
    carplay_plan: Option<(u32, u32)>,
    external: Option<((u32, u32), f64)>,
) -> Vec<DisplayRow> {
    let size = |s: Option<(u32, u32)>| (s.map(|s| s.0), s.map(|s| s.1));
    let (mw, mh) = size(main.map(|m| m.0));
    let (cw, ch) = size(carplay.or(carplay_plan));
    let (ew, eh) = size(external.map(|e| e.0));
    let mut rows =
        vec![DisplayRow { name: "main", kind: "builtin", width: mw, height: mh, scale: main.and_then(|m| m.1), on: main.is_some() }];
    if carplay_plan.is_some() {
        rows.push(DisplayRow { name: "carplay", kind: "car", width: cw, height: ch, scale: Some(1.0), on: carplay.is_some() });
    }
    rows.push(DisplayRow {
        name: "external",
        kind: "external",
        width: ew,
        height: eh,
        scale: external.map(|e| e.1),
        on: external.is_some(),
    });
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phone_lists_its_car_display_beside_its_own_screen() {
        let up = phone_displays(Some(((1206, 2622), Some(3.0))), Some((800, 480)), Some((720, 480)), None);
        assert_eq!((up[0].name, up[0].on, up[0].width, up[0].scale), ("main", true, Some(1206), Some(3.0)));
        assert_eq!(
            (up[1].name, up[1].kind, up[1].on, up[1].width, up[1].height, up[1].scale),
            ("carplay", "car", true, Some(800), Some(480), Some(1.0))
        );
        // Off: the size is the one `carplay on` would attach, and it isn't on.
        let off = phone_displays(Some(((1206, 2622), None)), None, Some((800, 480)), None);
        assert_eq!((off[1].on, off[1].width), (false, Some(800)));
        // A shut-down phone has neither screen up.
        let down = phone_displays(None, None, Some((800, 480)), None);
        assert_eq!((down[0].on, down[0].width, down[1].on), (false, None, false));
        assert_eq!(serde_json::to_value(&down[1]).expect("json")["name"], "carplay");
    }

    #[test]
    fn an_external_display_is_a_row_of_its_own_and_an_ipad_has_no_car() {
        let phone = phone_displays(Some(((1206, 2622), Some(3.0))), None, Some((720, 480)), Some(((1920, 1080), 1.0)));
        assert_eq!(phone.iter().map(|r| (r.name, r.on)).collect::<Vec<_>>(), [("main", true), ("carplay", false), ("external", true)]);
        assert_eq!((phone[2].kind, phone[2].width, phone[2].height, phone[2].scale), ("external", Some(1920), Some(1080), Some(1.0)));
        let pad = phone_displays(Some(((1668, 2420), Some(2.0))), None, None, None);
        assert_eq!(
            pad.iter().map(|r| (r.name, r.on, r.width)).collect::<Vec<_>>(),
            [("main", true, Some(1668)), ("external", false, None)]
        );
    }

    fn port(class: u16, size: Option<(u32, u32)>) -> Port {
        Port { class: Some(class), size }
    }

    #[test]
    fn a_single_built_in_screen_is_main_wherever_it_is() {
        let ports = [port(1, None), port(0, Some((1179, 2556))), port(1, None)];
        assert_eq!(main_port(&ports, Some((1179, 2556))), Some(1));
        assert_eq!(main_port(&ports, None), Some(1));
        // The size isn't checked with one built-in screen: a rotated or odd surface still wins.
        assert_eq!(main_port(&ports, Some((1, 1))), Some(1));
    }

    #[test]
    fn the_iphone_duo_s_main_screen_is_the_outer_one_not_the_first() {
        // As an iPhone Duo on iOS 27.1 lists them: the inner screen (2007x2853) comes first.
        let ports = [port(1, None), port(1, None), port(0, Some((2007, 2853))), port(1, None), port(0, Some((1398, 2034)))];
        assert_eq!(main_port(&ports, Some((1398, 2034))), Some(4));
        assert_eq!(main_port(&ports, Some((2034, 1398))), Some(4), "either orientation");
        // Without the device type's size, or with no match, the first built-in port, as before.
        assert_eq!(main_port(&ports, None), Some(2));
        assert_eq!(main_port(&ports, Some((100, 100))), Some(2));
        let unrendered = [port(0, None), port(0, None)];
        assert_eq!(main_port(&unrendered, Some((1398, 2034))), Some(0));
    }

    #[test]
    fn the_iphone_duo_s_inner_screen_is_the_other_built_in_port() {
        let ports = [port(1, None), port(1, None), port(0, Some((2007, 2853))), port(1, None), port(0, Some((1398, 2034)))];
        assert_eq!(inner_port(&ports, Some((1398, 2034))), Some(2));
        // Unrendered or unmatched, the main port is the first built-in one and the inner the next.
        assert_eq!(inner_port(&ports, None), Some(4));
        // One built-in screen (an iPhone 17 Pro, an iPad, Apple TV's TVOut): no inner screen.
        assert_eq!(inner_port(&[port(1, None), port(0, Some((1206, 2622))), port(1, None)], Some((1206, 2622))), None);
        assert_eq!(inner_port(&[port(1, Some((3840, 2160)))], None), None);
        assert_eq!(inner_port(&[], None), None);
    }

    #[test]
    fn apple_tv_renders_to_its_only_port() {
        assert_eq!(main_port(&[port(1, Some((3840, 2160)))], Some((3840, 2160))), Some(0));
        assert_eq!(main_port(&[Port::default()], None), Some(0));
        assert_eq!(main_port(&[], None), None);
    }

    #[test]
    fn sizes_are_read_only_with_several_built_in_screens() {
        assert!(!needs_sizes(&[Some(1), Some(0), Some(1)]));
        assert!(!needs_sizes(&[Some(1)]));
        assert!(needs_sizes(&[Some(1), Some(0), Some(1), Some(0)]));
        assert!(!needs_sizes(&[None, None]));
    }
}
