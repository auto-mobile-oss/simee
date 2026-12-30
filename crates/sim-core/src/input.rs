//! Touch and button input over `adb shell input` (#2452): the stock path of `tap`, `swipe` and
//! `button`, whose native paths are emu's display socket and console. Commands are built here
//! from numbers and a closed table of keycodes, so nothing a caller types reaches the shell as
//! text; [`check_output`] reads `input`'s own failures, since it exits 0 on most of them.

use std::time::Duration;

use crate::hid::Button;

/// The largest pixel coordinate a command takes: well past any screen, short of overflowing
/// `input`'s own integer parsing.
pub const MAX_COORD: f64 = 100_000.0;

/// The longest gesture one command may run (`input` blocks for it).
pub const MAX_DURATION: Duration = Duration::from_secs(60);

/// A coordinate as the whole pixel `input` takes: finite, within the screen's reach, rounded.
fn pixel(name: &str, v: f64) -> Result<u32, String> {
    if v.is_finite() && (0.0..=MAX_COORD).contains(&v) {
        Ok(v.round() as u32)
    } else {
        Err(format!("`{name}` must be a pixel from 0 to {MAX_COORD}, not {v}"))
    }
}

fn millis(d: Duration) -> Result<u128, String> {
    if d > MAX_DURATION {
        return Err(format!("{} ms is over the {} s one gesture may run", d.as_millis(), MAX_DURATION.as_secs()));
    }
    Ok(d.as_millis())
}

/// `tap`: `input touchscreen tap x y`, or with a `hold` a zero-length swipe of that duration,
/// which is how `input` holds a touch down.
pub fn tap_command(x: f64, y: f64, hold: Option<Duration>) -> Result<String, String> {
    let (x, y) = (pixel("x", x)?, pixel("y", y)?);
    Ok(match hold {
        Some(h) => format!("input touchscreen swipe {x} {y} {x} {y} {}", millis(h)?),
        None => format!("input touchscreen tap {x} {y}"),
    })
}

/// `swipe`: `input touchscreen swipe x1 y1 x2 y2 duration_ms`.
pub fn swipe_command(from: (f64, f64), to: (f64, f64), duration: Duration) -> Result<String, String> {
    let (x1, y1, x2, y2) = (pixel("x1", from.0)?, pixel("y1", from.1)?, pixel("x2", to.0)?, pixel("y2", to.1)?);
    Ok(format!("input touchscreen swipe {x1} {y1} {x2} {y2} {}", millis(duration)?))
}

/// `command` (a touch from [`tap_command`] or [`swipe_command`]) sent to the logical display `id`.
pub fn on_display(command: &str, id: u32) -> String {
    command.replacen("input touchscreen ", &format!("input touchscreen -d {id} "), 1)
}

/// The `KeyEvent` code of a hardware button, if Android has it (`KEYCODE_HOME` is 3, `APP_SWITCH`
/// 187, `DPAD_CENTER` 23); the buttons only Apple devices have are `None`.
pub fn button_keycode(button: Button) -> Option<u16> {
    Some(match button {
        Button::Home => 3,
        Button::Back => 4,
        Button::DpadUp => 19,
        Button::DpadDown => 20,
        Button::DpadLeft => 21,
        Button::DpadRight => 22,
        Button::DpadCenter => 23,
        Button::VolumeUp => 24,
        Button::VolumeDown => 25,
        Button::Lock | Button::Side => 26,
        Button::Menu => 82,
        Button::PlayPause => 85,
        Button::Recents => 187,
        Button::Siri | Button::ApplePay | Button::Action => return None,
    })
}

/// `button`: [`crate::keys::stock_command`] for the button's keycode, held `hold` when the caller
/// asked for a hold.
pub fn button_command(button: Button, hold: Option<Duration>) -> Result<String, String> {
    let code = button_keycode(button).ok_or_else(|| format!("the {} button doesn't exist on Android", button.as_str()))?;
    if let Some(h) = hold {
        millis(h)?;
    }
    Ok(crate::keys::stock_command(&[code], false, hold))
}

/// The first failure in `input`'s output: it prints `Error: ...`, a usage text or a Java
/// exception and still exits 0.
pub fn check_output(command: &str, out: &str) -> Result<(), String> {
    let usage = out.lines().any(|l| l.trim_start().starts_with("Usage: input"));
    match out.lines().find(|l| l.contains("Error") || l.contains("Exception") || l.contains("Unknown command")) {
        Some(line) => Err(format!("{command}: {}", line.trim())),
        None if usage => Err(format!("{command}: input printed its usage; this Android doesn't take the command")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taps_round_to_whole_pixels() {
        assert_eq!(tap_command(10.4, 20.6, None).expect("command"), "input touchscreen tap 10 21");
        assert_eq!(tap_command(5.0, 6.0, Some(Duration::from_millis(600))).expect("command"), "input touchscreen swipe 5 6 5 6 600");
    }

    #[test]
    fn swipes_name_both_ends_and_the_duration() {
        let c = swipe_command((300.0, 900.0), (300.0, 300.0), Duration::from_millis(200)).expect("command");
        assert_eq!(c, "input touchscreen swipe 300 900 300 300 200");
    }

    #[test]
    fn coordinates_that_aren_t_pixels_are_refused() {
        for bad in [-1.0, f64::NAN, f64::INFINITY, 1e9] {
            let e = tap_command(bad, 1.0, None).expect_err("refused");
            assert!(e.contains("`x`"), "{e}");
            assert!(swipe_command((1.0, 1.0), (1.0, bad), Duration::ZERO).expect_err("refused").contains("`y2`"));
        }
        assert!(swipe_command((0.0, 0.0), (1.0, 1.0), Duration::from_secs(61)).expect_err("refused").contains("61000 ms"));
    }

    #[test]
    fn buttons_are_keycodes_and_apple_only_ones_have_none() {
        assert_eq!(button_command(Button::Home, None).expect("command"), "input keyevent 3");
        assert_eq!(button_command(Button::Lock, None).expect("command"), "input keyevent 26");
        assert_eq!(
            button_command(Button::Recents, Some(Duration::from_millis(500))).expect("command"),
            "input keyevent --duration 500 187"
        );
        assert!(button_command(Button::Siri, None).expect_err("refused").contains("doesn't exist on Android"));
        // The console path's table and this one name the same buttons.
        for b in Button::ALL {
            assert_eq!(b.android_key().is_some(), button_keycode(b).is_some(), "{b:?}");
        }
    }

    /// Output as `input` prints it: a clean run is silent, failures exit 0 with text.
    #[test]
    fn input_failures_are_read_from_its_output() {
        assert_eq!(check_output("input keyevent 3", ""), Ok(()));
        let e = check_output("input touchscreen tap 1 2", "java.lang.SecurityException: Injecting input events requires the caller (or the source of the instrumentation) to have the INJECT_EVENTS permission.\n").expect_err("refused");
        assert!(e.contains("INJECT_EVENTS"), "{e}");
        let e = check_output("input touchscreen tap 1", "Error: Invalid arguments for command: tap\n").expect_err("refused");
        assert!(e.contains("Invalid arguments"), "{e}");
        let e = check_output("input bogus", "Usage: input [<source>] <command> [<arg>...]\n").expect_err("refused");
        assert!(e.contains("usage"), "{e}");
    }
}
