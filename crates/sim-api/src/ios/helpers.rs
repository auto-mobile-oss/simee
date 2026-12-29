//! What simee builds for a simulator (#3666): the programs it runs in one and the libraries it
//! inserts, with the platforms each is for. [`write_all`] makes the release's `ios-helpers/`, which
//! [`sim_apple_tooling::prebuilt`] reads; a helper that isn't in it is built on first use.

use std::path::{Path, PathBuf};

use sim_netshape::Sdk;

type Built = Result<PathBuf, String>;

pub(super) fn ui_tracer(sdk: Sdk) -> Built {
    sim_netshape::c_dylib(sdk, crate::ui_trace::HELPER_NAME, crate::ui_trace::HELPER_SOURCE, &[])
}

pub(super) fn nav_reader(sdk: Sdk) -> Built {
    use crate::nav_reader::{BUILD_FLAGS, BUILD_NAME, SOURCE};
    sim_netshape::c_dylib(sdk, BUILD_NAME, SOURCE, BUILD_FLAGS)
}

pub(super) fn app_shim(sdk: Sdk) -> Built {
    use crate::app_shim::{BUILD_FLAGS, BUILD_NAME, SOURCE};
    sim_netshape::c_dylib(sdk, BUILD_NAME, SOURCE, BUILD_FLAGS)
}

pub(super) fn icon_drag_shim(sdk: Sdk) -> Built {
    use crate::icon_drag_shim::{BUILD_FLAGS, BUILD_NAME, SOURCE};
    sim_netshape::c_dylib(sdk, BUILD_NAME, SOURCE, BUILD_FLAGS)
}

pub(super) fn carplay_shim(sdk: Sdk) -> Built {
    use crate::carplay_shim::{BUILD_FLAGS, BUILD_NAME, SOURCE};
    sim_netshape::c_dylib(sdk, BUILD_NAME, SOURCE, BUILD_FLAGS)
}

fn built_pencil(sdk: Sdk) -> Built {
    let (source, entitlements) = (sim_coresim::PENCIL_SOURCE, sim_coresim::PENCIL_ENTITLEMENTS);
    sim_netshape::entitled_tool(sdk, "pencil", source, entitlements, &["-framework", "Foundation"])
}

/// The Apple Pencil's program, built on first use and started on `device` (an iPad of a verified
/// runtime: checked before anything is built).
pub(super) fn pencil(device: &sim_coresim::Device) -> Result<sim_coresim::Pencil, String> {
    let runtime = device.info().runtime_id;
    if let Some(why) = sim_core::pencil::refusal(&runtime) {
        return Err(format!("unavailable: {why}"));
    }
    sim_coresim::Pencil::start(device, &built_pencil(Sdk::for_runtime(&runtime)?)?).map_err(super::err)
}

const IOS: &[Sdk] = &[Sdk::Ios];
const IOS_TV: &[Sdk] = &[Sdk::Ios, Sdk::Tvos];
const ALL: &[Sdk] = &[Sdk::Ios, Sdk::Tvos, Sdk::Watchos, Sdk::Xros];

/// What it is, the platforms it is for, and what builds it for one.
type Helper = (&'static str, &'static [Sdk], fn(Sdk) -> Built);

/// Every helper: a new one gets a row.
const HELPERS: &[Helper] = &[
    ("the network shaper", IOS_TV, sim_netshape::dylib),
    ("the proxy tool", IOS_TV, sim_netshape::scproxy_tool),
    ("the accessibility helper", ALL, crate::observe_ios::built),
    ("the launchctl helper", IOS_TV, crate::launchctl_helper::built),
    ("the preferences helper", IOS_TV, sim_prefs_links::prefs::ios::built_tool),
    ("the preferences observer", IOS_TV, sim_prefs_links::prefs::ios::built_watcher),
    ("the SwiftUI tracer", ALL, ui_tracer),
    ("the navigation reader", IOS_TV, nav_reader),
    ("the in-app shim", IOS_TV, app_shim),
    ("the icon drag shim", IOS, icon_drag_shim),
    ("the CarPlay shim", IOS, carplay_shim),
    ("the Siri tool", IOS, super::siri::built),
    ("the notification settings tool", IOS, super::privacy::built_notify_tool),
    ("the display tool", IOS, crate::duo::built_display_tool),
    ("the hinge relay", IOS, crate::duo::built_hinge_relay),
    ("the Apple Pencil", IOS, built_pencil),
];

/// Builds every helper and copies it to `out` under its cached name. Returns the files, and why each
/// one that couldn't be built wasn't.
pub fn write_all(out: &Path) -> Result<(Vec<PathBuf>, Vec<String>), String> {
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let simulators = HELPERS.iter().flat_map(|(what, sdks, built)| sdks.iter().map(move |sdk| (format!("{what} ({sdk:?})"), built(*sdk))));
    let audio = std::iter::once_with(|| ("the audio helper".to_owned(), sim_audio::helper()));
    let (mut files, mut failed) = (Vec::new(), Vec::new());
    for (what, built) in simulators.chain(audio) {
        match built {
            Ok(from) => {
                let to = out.join(from.file_name().ok_or_else(|| format!("{}: no file name", from.display()))?);
                std::fs::copy(&from, &to).map_err(|e| format!("{}: {e}", to.display()))?;
                files.push(to);
            }
            Err(why) => failed.push(format!("{what}: {why}")),
        }
    }
    Ok((files, failed))
}
