//! `external_display` (#6423): an iPhone's or iPad's external screen as a plain display, which an app puts a scene of its
//! own on. Native: CoreSimulator in process. Stock: `simctl io <udid> screenConfig --display=external`, which sets a size
//! and the power and can't say which are in force.

use std::time::Duration;

use serde_json::{Value, json};
use sim_core::duo;
use sim_core::external_display::{Action, CARPLAY_HAS_IT, DISPLAY_HAS_IT, Mode, asked, choose};
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;
use sim_coresim::{Device, Display, ExternalScreen};

use super::stock_settings::simctl_within;
use super::{Session, booted_with_simctl};
use crate::params::err;

/// How long one `simctl` run may take.
const LIMIT: Duration = Duration::from_secs(30);

/// What every action answers: the screen as it is now.
fn answer(s: &ExternalScreen) -> Value {
    let mut v = json!({"display": "external", "on": s.on && !s.carplay, "carplay": s.carplay, "sizes": s.modes.iter().map(Mode::name).collect::<Vec<_>>()});
    if let Some(mode) = s.mode.filter(|_| s.on) {
        (v["width"], v["height"], v["scale"]) = (json!(mode.width), json!(mode.height), json!(mode.scale));
    }
    v
}

/// A device that can have an external display: an iPhone or an iPad.
pub(super) fn has_screen(info: &sim_core::device::DeviceInfo) -> Result<(), String> {
    match info.form_factor {
        Some(FormFactor::Phone | FormFactor::Foldable | FormFactor::Tablet) => Ok(()),
        _ => Err(format!("an external display connects to an iPhone or iPad; {} is {}", info.name, info.label())),
    }
}

pub(super) fn run(s: &mut Session, p: &Value) -> Result<Value, String> {
    let act = asked(p)?;
    has_screen(&s.device(p)?.info())?;
    crate::backend::run(
        "external_display",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| {
                let d = s.device(p)?;
                d.offers_external().map_err(err)?;
                Ok(d)
            },
            |_: &mut Session, d: Device| {
                let now = match act {
                    Action::Status => d.external_screen(),
                    Action::Off => d.set_external(None),
                    Action::On(size) => d.set_external(Some(size)),
                };
                now.map(|now| answer(&now)).map_err(err)
            },
        ),
        (
            |s: &mut Session| match act {
                Action::Status => Err("simctl sets the external screen but doesn't say whether it is on".into()),
                _ => booted_with_simctl(s, p),
            },
            |_: &mut Session, d: Device| stock(&d, act),
        ),
    )
}

/// `simctl`'s way. It would take the screen from CarPlay, so CarPlay is asked after in process.
fn stock(d: &Device, act: Action) -> Result<Value, String> {
    let now = d.external_screen().map_err(err)?;
    if now.carplay {
        return Err(CARPLAY_HAS_IT.into());
    }
    let config = |args: &[&str]| {
        let all: Vec<Option<&str>> =
            [Some("io"), None, Some("screenConfig"), Some("--display=external")].into_iter().chain(args.iter().map(|a| Some(*a))).collect();
        simctl_within(d, "io screenConfig", &all, LIMIT).map(drop)
    };
    if let Action::On(size) = act {
        let sizes: Vec<(Mode, usize)> = now.modes.iter().enumerate().map(|(i, m)| (*m, i)).collect();
        let (mode, _) = choose(&sizes, size)?;
        if !(now.on && now.mode == Some(mode)) {
            if now.on {
                config(&["power", "off"])?;
            }
            config(&["geometry", &format!("{}x{}@{}", mode.width, mode.height, mode.scale)])?;
            config(&["power", "on"])?;
        }
    } else {
        config(&["power", "off"])?;
    }
    d.external_screen().map(|now| answer(&now)).map_err(err)
}

/// `carplay on` while the external display is on would take the screen from it.
pub(super) fn refuse_carplay(d: &Device) -> Result<(), String> {
    // A host whose CoreSimulator can't say is let through, as before.
    match d.external_screen() {
        Ok(now) if now.on && !now.carplay => Err(DISPLAY_HAS_IT.into()),
        _ => Ok(()),
    }
}

/// The display behind `display: external` or `display: carplay`, which are one screen: refused when the other has it.
pub(super) fn shown(d: &Device, which: duo::Display) -> Result<Display, String> {
    if which == duo::Display::External {
        let now = d.external_screen().map_err(err)?;
        if now.carplay {
            return Err(format!("display=external: {CARPLAY_HAS_IT}"));
        }
        if !now.on {
            return Err("display=external: the external display is off (`external_display` with action=on turns it on)".into());
        }
    }
    d.external_display().map_err(err)
}

/// A device's external display for `devices`: its size while it is on, and not as the car's.
pub(super) fn size_of(d: &Device) -> Option<((u32, u32), f64)> {
    let now = d.external_screen().ok().filter(|now| now.on && !now.carplay)?;
    now.mode.map(|m| ((m.width, m.height), m.scale))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carplay_on_the_screen_is_not_the_external_display() {
        let hd = Mode { width: 1920, height: 1080, scale: 1.0 };
        let on = ExternalScreen { on: true, carplay: false, mode: Some(hd), modes: vec![hd] };
        assert_eq!(
            answer(&on),
            json!({"display": "external", "on": true, "carplay": false, "sizes": ["1920x1080"], "width": 1920, "height": 1080, "scale": 1.0})
        );
        let car = answer(&ExternalScreen { carplay: true, ..on.clone() });
        assert_eq!((&car["on"], &car["carplay"]), (&json!(false), &json!(true)));
        let off = answer(&ExternalScreen { on: false, ..on });
        assert!(off.get("width").is_none(), "a screen that is off shows no size: {off}");
    }
}
