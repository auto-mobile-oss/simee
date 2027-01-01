//! An iPhone's or iPad's external (TVOut) screen as a plain display (#6423), which CarPlay uses as the car's
//! ([`crate::carplay`], where the screen is found and powered).

use std::time::Duration;

use objc2::runtime::AnyObject;
use objc2::sel;
use sim_core::external_display::{self as plain, Advertised, Mode};

use crate::carplay::{self, Screen};
use crate::error::{Error, Result};
use crate::rt::{self, CGSize};

/// How long the screen stays off before it comes back at another size, for the guest to let go of the old one.
const RECONNECT: Duration = Duration::from_millis(500);

/// The external screen as it is now.
#[derive(Clone, Debug, PartialEq)]
pub struct ExternalScreen {
    pub on: bool,
    /// Whether it is on as the car's display.
    pub carplay: bool,
    /// The size it has, which a screen that is off keeps.
    pub mode: Option<Mode>,
    /// The sizes an app on the device's runtime gets in full.
    pub modes: Vec<Mode>,
}

fn pixels(size: CGSize) -> Option<(u32, u32)> {
    let side = |v: f64| (v >= 1.0 && v <= f64::from(u16::MAX)).then_some(v as u32);
    side(size.width).zip(side(size.height))
}

fn scale_of(mode: &AnyObject) -> f64 {
    // SAFETY: `preferredUIScale` returns a double.
    unsafe { rt::send_scalar(mode, sel!(preferredUIScale)) }.filter(|s| *s > 0.0).unwrap_or(1.0)
}

fn advertised(mode: &AnyObject) -> Advertised {
    // SAFETY: `exactSize` returns a CGSize (zero for a mode that lists its sizes).
    let exact = unsafe { rt::send_scalar::<CGSize>(mode, sel!(exactSize)) }.and_then(pixels);
    let allowed = rt::optional_prop(mode, sel!(allowedSizes)).map(|a| rt::array_items(&a)).unwrap_or_default();
    // SAFETY: each item is an NSValue holding a size; `sizeValue` returns it by value.
    let allowed = allowed.iter().filter_map(|v| unsafe { rt::send_scalar::<CGSize>(v, sel!(sizeValue)) }.and_then(pixels)).collect();
    Advertised { exact, allowed, scale: scale_of(mode) }
}

/// The screen, its modes as objects, and those an app on `runtime_id` can use with their places among the objects.
struct Found {
    screen: Screen,
    objects: Vec<rt::Obj>,
    modes: Vec<(Mode, usize)>,
    mode: Option<Mode>,
}

fn find(device: &AnyObject, runtime_id: &str) -> Result<Found> {
    let screen = carplay::tvout(device)?;
    let props = rt::object_prop(&screen.obj, sel!(screenProperties))?;
    let objects = rt::optional_prop(&props, sel!(supportedScreenModes)).map(|a| rt::array_items(&a)).unwrap_or_default();
    let modes = plain::modes(runtime_id, &objects.iter().map(|m| advertised(m)).collect::<Vec<_>>());
    // SAFETY: `pixelSize` returns a CGSize.
    let size = unsafe { rt::send_scalar::<CGSize>(&props, sel!(pixelSize)) }.and_then(pixels);
    let scale = rt::optional_prop(&props, sel!(currentMode)).map_or(1.0, |m| scale_of(&m));
    let mode = size.map(|(width, height)| Mode { width, height, scale });
    Ok(Found { screen, objects, modes, mode })
}

impl Found {
    fn state(&self) -> ExternalScreen {
        let Found { screen, modes, mode, .. } = self;
        ExternalScreen {
            on: screen.powered,
            carplay: screen.powered && screen.carplay,
            mode: *mode,
            modes: modes.iter().map(|(m, _)| *m).collect(),
        }
    }
}

pub(crate) fn read(device: &AnyObject, runtime_id: &str) -> Result<ExternalScreen> {
    Ok(find(device, runtime_id)?.state())
}

/// Turns the screen on at `want` (or the default size), or off where `want` is `None`. Refused while CarPlay has it.
pub(crate) fn set(device: &AnyObject, runtime_id: &str, want: Option<Option<Mode>>) -> Result<ExternalScreen> {
    let found = find(device, runtime_id)?;
    let now = found.state();
    if now.carplay {
        return Err(Error::Invalid(plain::CARPLAY_HAS_IT.into()));
    }
    let Some(want) = want else {
        if now.on {
            carplay::set_power(&found.screen.obj, false)?;
        }
        return Ok(ExternalScreen { on: false, ..now });
    };
    let (mode, place) = plain::choose(&found.modes, want).map_err(Error::Invalid)?;
    if now.on && now.mode == Some(mode) {
        return Ok(now);
    }
    if now.on {
        carplay::set_power(&found.screen.obj, false)?;
        std::thread::sleep(RECONNECT);
    }
    let object = found.objects.get(place).ok_or_else(|| Error::NoDisplay("the external screen advertises no mode".into()))?;
    carplay::set_mode(&found.screen.obj, object, (mode.width, mode.height), None)?;
    carplay::set_power(&found.screen.obj, true)?;
    Ok(ExternalScreen { on: true, mode: Some(mode), ..now })
}

/// Whether the host's CoreSimulator has the calls this needs, without changing anything.
pub(crate) fn available(device: &AnyObject) -> Result<()> {
    let screen = carplay::tvout(device)?;
    rt::require(&screen.obj, sel!(setCurrentMode:pixelSize:carPlayProperties:completionQueue:completionHandler:))?;
    rt::require(&screen.obj, sel!(setPowerState:completionQueue:completionHandler:))
}

#[cfg(test)]
mod tests {
    use objc2::msg_send;

    use super::*;

    #[test]
    fn a_zero_or_odd_size_is_no_size() {
        assert_eq!(pixels(CGSize { width: 720.0, height: 480.0 }), Some((720, 480)));
        assert_eq!(pixels(CGSize::default()), None);
        assert_eq!(pixels(CGSize { width: 1e9, height: 480.0 }), None);
        assert_eq!(pixels(CGSize { width: f64::NAN, height: 480.0 }), None);
    }

    /// The sizes of a mode come out of `NSValue`s, as CoreSimulator hands them over.
    #[test]
    fn a_size_in_an_nsvalue_reads_back() {
        let size = CGSize { width: 1920.0, height: 1080.0 };
        let class = rt::class(c"NSValue").expect("Foundation");
        // SAFETY: `+valueWithSize:` takes an NSSize (a CGSize) and returns an autoreleased NSValue, retained here.
        let value: rt::Obj = unsafe { msg_send![class, valueWithSize: size] };
        // SAFETY: `sizeValue` returns the NSSize the value holds.
        let back = unsafe { rt::send_scalar::<CGSize>(&value, sel!(sizeValue)) };
        assert_eq!(back.and_then(pixels), Some((1920, 1080)));
    }
}
