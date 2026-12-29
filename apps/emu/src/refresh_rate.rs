//! Drawing above 60 Hz. An AVD's `hw.lcd.vsync=120` gives the guest a 120 Hz display, and Android still draws at 60 on it: the
//! images' default refresh rate (`config_defaultRefreshRate`) is 60, and from API 34 on it limits the rate apps draw at. The stock
//! emulator leaves it there. simee raises the least rate the display may draw at (`min_refresh_rate`, the developer option "Force
//! peak refresh rate") to the display's own once the guest has booted. It takes effect at once, and on Play Store images too.

use crate::locale::AtBoot;

/// The rate Android draws at by itself.
const DEFAULT_HZ: u32 = 60;

/// What raises this AVD's drawing rate after a boot. None at 60 Hz and below, and for a guest that boots as shipped.
pub fn at_boot(avd: &emu_avd::Avd, as_shipped: bool, console_port: u16) -> Option<AtBoot> {
    guest_command(avd.vsync_hz(), as_shipped).map(|command| AtBoot::running(avd, console_port, command, "refresh rate"))
}

/// A rate somebody chose in the guest stays.
fn guest_command(hz: u32, as_shipped: bool) -> Option<String> {
    (hz > DEFAULT_HZ && !as_shipped).then(|| {
        format!(r#"if [ "$(settings get system min_refresh_rate)" = null ]; then settings put system min_refresh_rate {hz}.0; fi"#)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_display_above_60_hz_is_raised_and_a_chosen_rate_stays() {
        assert_eq!(guest_command(60, false), None);
        assert_eq!(guest_command(30, false), None, "the software-lite profile");
        assert_eq!(guest_command(120, true), None, "an image booted as shipped draws as stock's does");
        let command = guest_command(120, false).expect("raised");
        assert!(command.contains("= null") && command.contains("put system min_refresh_rate 120.0"), "{command}");
        assert!(guest_command(61, false).is_some());
    }
}
