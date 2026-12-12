//! The device bodies' headless scenes (`--scene`, #1765): each body running on the stage, face on,
//! from behind (`-back`) and from its rail (`-side`), the 3D cabins of CarPlay and Android Auto,
//! and the glasses' Link control. Other modules build their own scenes on these (a pane over
//! `android_scene`, say).

use crate::{
    DUO_INNER_TURN, DeviceInfo, DeviceState, FormFactor, Rotation, Scene, Shape, State, android_info, car, demo, gradient, info,
    link_control, scene, select_running, show_offline_carplay, synthetic_rgba, vision_nav,
};

/// The bodies' scenes, a base scene then its variants (a test in main.rs lets this set keep that
/// order): a new body's scenes change only this file.
pub static SCENES: &[Scene] = &[
    ("android", android_scene),
    ("foldable", foldable_scene),
    ("folded", folded_scene),
    ("duo", duo_scene),
    ("duo-half", duo_half_scene),
    ("duo-17", duo_17_scene),
    ("foldable-half", foldable_half_scene),
    ("tablet", tablet_scene),
    ("ipad", ipad_scene),
    ("watch", watch_scene),
    ("tv", tv_scene),
    ("apple-watch", apple_watch_scene),
    ("apple-tv", apple_tv_scene),
    ("auto", auto_scene),
    ("carplay", carplay_scene),
    ("android-car", android_car_scene),
    ("carplay-pair", scene::carplay_pair_scene),
    // The head unit and its cabin in 3D (#1376).
    ("carplay-3d", carplay_3d_scene),
    ("carplay-3d-face", carplay_3d_face_scene),
    ("carplay-3d-low", carplay_3d_low_scene),
    ("carplay-27-3d", carplay_27_3d_scene),
    ("carplay-wide-3d", carplay_wide_3d_scene),
    ("android-auto-3d", auto_3d_scene),
    ("android-auto-3d-angle", auto_3d_angle_scene),
    ("vision-pro", vision_pro_scene),
    ("android-xr", android_xr_scene),
    // Navigate on, then with the key help (#1135).
    ("android-xr-navigate", android_xr_navigate_scene),
    ("android-xr-help", android_xr_help_scene),
    ("glasses", glasses_scene),
    // The Link control of glasses and their phone (#1451).
    ("glasses-unlinked", glasses_unlinked_scene),
    ("glasses-linking", glasses_linking_scene),
    ("glasses-linked", glasses_linked_scene),
    ("glasses-unavailable", glasses_unavailable_scene),
    ("phone-link-glasses", phone_link_glasses_scene),
    ("iphone-pro", iphone_pro_scene),
    ("pixel-pro", pixel_pro_scene),
    // Each Pixel from behind (#1469).
    ("android-back", android_back_scene),
    ("android-generic-back", android_generic_back_scene),
    ("pixel-pro-back", pixel_pro_back_scene),
    ("foldable-back", foldable_back_scene),
    ("tablet-back", tablet_back_scene),
    ("pro-fold", pro_fold_scene),
    ("pro-fold-folded", pro_fold_folded_scene),
    ("pro-fold-back", pro_fold_back_scene),
    ("pro-fold-half", pro_fold_half_scene),
    ("watch-ultra", watch_ultra_scene),
    // The other bodies from behind (#1470).
    ("watch-back", watch_back_scene),
    ("apple-watch-back", apple_watch_back_scene),
    ("watch-ultra-back", watch_ultra_back_scene),
    ("ipad-back", ipad_back_scene),
    ("tv-back", tv_back_scene),
    ("apple-tv-back", apple_tv_back_scene),
    ("apple-tv-remote", apple_tv_remote_scene),
    ("tv-remote", tv_remote_scene),
    ("android-xr-back", android_xr_back_scene),
    ("glasses-back", glasses_back_scene),
    ("duo-back", duo_back_scene),
    ("surface-duo", surface_duo_scene),
    ("surface-duo-back", surface_duo_back_scene),
    // Each body from its rail (#1470).
    ("android-side", |s| {
        android_scene(s);
        side_angle(s);
    }),
    ("android-generic-side", |s| {
        android_generic_scene(s);
        side_angle(s);
    }),
    ("pixel-pro-side", |s| {
        pixel_pro_scene(s);
        side_angle(s);
    }),
    ("foldable-side", |s| {
        foldable_scene(s);
        side_angle(s);
    }),
    ("tablet-side", |s| {
        tablet_scene(s);
        side_angle(s);
    }),
    ("pro-fold-folded-side", |s| {
        pro_fold_folded_scene(s);
        side_angle(s);
    }),
    ("iphone-pro-side", |s| {
        iphone_pro_scene(s);
        side_angle(s);
    }),
    ("watch-side", |s| {
        watch_scene(s);
        side_angle(s);
    }),
    ("apple-watch-side", |s| {
        apple_watch_scene(s);
        side_angle(s);
    }),
    ("watch-ultra-side", |s| {
        watch_ultra_scene(s);
        side_angle(s);
    }),
    ("ipad-side", |s| {
        ipad_scene(s);
        side_angle(s);
    }),
    ("tv-side", |s| {
        tv_scene(s);
        side_angle(s);
    }),
    ("apple-tv-side", |s| {
        apple_tv_scene(s);
        side_angle(s);
    }),
    ("android-xr-side", |s| {
        android_xr_scene(s);
        side_angle(s);
    }),
    ("glasses-side", |s| {
        glasses_scene(s);
        side_angle(s);
    }),
    ("duo-side", |s| {
        duo_scene(s);
        side_angle(s);
    }),
    ("surface-duo-side", |s| {
        surface_duo_scene(s);
        side_angle(s);
    }),
    ("vision-pro-side", |s| {
        vision_pro_scene(s);
        side_angle(s);
    }),
    ("turned", turned_scene),
    ("turned-tablet", turned_tablet_scene),
];

pub fn android_scene(s: &mut State) {
    select_running(s, "pixel_9", (360, 800), Shape::Rounded);
}

/// A Pixel 9 with the Android Auto head unit on: the DHU's 1280x720 in the phone's place, and the
/// car button that turns it off (#1960).
pub fn android_car_scene(s: &mut State) {
    android_scene(s);
    let (w, h) = car::DEFAULT_SIZE;
    s.car.show(car::Car::synthetic("pixel_9", (w, h), synthetic_rgba(w, h)));
}

/// A phone turned a quarter clockwise: its frames lie as the panel does (360x800) and the view
/// turns them as it draws, so the screen shows 800x360, upright.
pub fn turned_scene(s: &mut State) {
    select_running(s, "pixel_9", (360, 800), Shape::Rounded);
    (s.offline_size, s.offline_turn) = ((800, 360), Rotation::Deg90);
}

/// A Pixel Tablet (landscape panel, at half size) turned a quarter clockwise: portrait.
pub fn turned_tablet_scene(s: &mut State) {
    select_running(s, "pixel_tablet", (1280, 800), Shape::Rounded);
    (s.offline_size, s.offline_turn) = ((800, 1280), Rotation::Deg90);
}

pub fn foldable_scene(s: &mut State) {
    select_running(s, "pixel_fold", (552, 460), Shape::Rectangle);
}

/// The Pixel Fold folded: emu streams only its outer screen (949x1840 of the 2208x1840 scanout,
/// here at a quarter), so the view takes that shape.
pub fn folded_scene(s: &mut State) {
    select_running(s, "pixel_fold", (237, 460), Shape::Rectangle);
}

/// An iPhone Duo unfolded, running: its inner screen as the simulator stores it (2007x2853, a
/// landscape panel stored portrait), at full size: a quarter would be close enough in shape to
/// the outer screen to be taken for it (`scene::place` matches exact sizes first).
pub fn duo_scene(s: &mut State) {
    demo(s);
    s.devices.iter_mut().for_each(|d| d.state = DeviceState::Shutdown);
    s.devices.push(info("H8", "iPhone Duo", "iPhone-Duo", "iOS-27-2", DeviceState::Booted));
    s.selected = Some("H8".into());
    let (w, h) = sim_core::duo::INNER_PX;
    gradient(s, w, h);
    // The frames lie as the panel is stored; the view turns them upright (#880).
    (s.offline_size, s.offline_turn) = ((h, w), DUO_INNER_TURN);
}

/// The iPhone Duo in the 3D view, half folded (the book posture) from the three-quarter view:
/// each panel carries its half of the inner screen, and the hinge controls show (#154).
pub fn duo_half_scene(s: &mut State) {
    duo_scene(s);
    s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
    s.scene.view3d.view = scene::View::new(scene::Preset::ThreeQuarter);
    scene::rest_hinge(s, sim_core::duo::BOOK as f32);
}

/// The iPhone Duo folded, the cover live, opened 17° in the 3D view: the cover lit on the cover
/// half and the inner faces lit behind it (both displays on mid-fold).
pub fn duo_17_scene(s: &mut State) {
    duo_scene(s);
    gradient(s, sim_core::duo::OUTER_PX.0, sim_core::duo::OUTER_PX.1);
    s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
    s.scene.view3d.view = scene::View::new(scene::Preset::ThreeQuarter);
    scene::rest_hinge(s, 17.0);
}

/// The Pixel Fold half folded in the 3D view: the same hinge path as the Duo's (#154).
pub fn foldable_half_scene(s: &mut State) {
    foldable_scene(s);
    s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
    s.scene.view3d.view = scene::View::new(scene::Preset::ThreeQuarter);
    scene::rest_hinge(s, 100.0);
}

/// A Pixel Tablet in landscape (its natural orientation), at half size.
pub fn tablet_scene(s: &mut State) {
    select_running(s, "pixel_tablet", (1280, 800), Shape::Rounded);
}

/// An 11-inch iPad Pro, portrait, at half size.
pub fn ipad_scene(s: &mut State) {
    select_running(s, "D4", (834, 1210), Shape::Rounded);
}

pub fn watch_scene(s: &mut State) {
    select_running(s, "wear_round", (454, 454), Shape::Round);
}

pub fn tv_scene(s: &mut State) {
    select_running(s, "google_tv", (960, 540), Shape::Rectangle);
}

pub fn apple_watch_scene(s: &mut State) {
    select_running(s, "E5", (416, 496), Shape::Rounded);
}

pub fn apple_tv_scene(s: &mut State) {
    select_running(s, "F6", (960, 540), Shape::Rectangle);
}

/// The iPhone 17 (iOS 26.5) with its CarPlay display on: the car display's 800x480 in the
/// iPhone's place. The 3D view draws the `CarPlay-800x480` head unit, flat while there is none.
pub fn carplay_scene(s: &mut State) {
    select_running(s, "A1", (402, 874), Shape::Rounded);
    show_offline_carplay(s, true);
}

/// The 3D view on from `preset`, as a headless scene starts it.
pub fn view_3d(s: &mut State, preset: scene::Preset) {
    s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
    s.scene.view3d.view = scene::View::new(preset);
}

/// The 3D view on a head unit's cabin (#1450), from a little above: `high` a three-quarter view
/// from over the passenger's shoulder looking down into the cockpit, else square to the screen and
/// raised enough that the console, the seats and the floor show in depth.
pub fn cabin_view(s: &mut State, high: bool) {
    let (yaw, pitch) = if high { (24f32, 24f32) } else { (0.0, 12.0) };
    view_3d(s, scene::Preset::Front);
    s.scene.view3d.view = scene::View::from(scene::Camera { yaw: yaw.to_radians(), pitch: pitch.to_radians(), ..scene::Camera::default() });
}

/// The iPhone's CarPlay display, 800x480, as a head unit in its cabin in the 3D view (#1376).
pub fn carplay_3d_scene(s: &mut State) {
    carplay_scene(s);
    cabin_view(s, true);
}

/// [`carplay_3d_scene`] square to the screen: the bezel round the picture, and the cabin in depth.
pub fn carplay_3d_face_scene(s: &mut State) {
    carplay_scene(s);
    cabin_view(s, false);
}

/// An iOS 27 runtime's CarPlay display, 720x480: its own head unit, the picture never stretched.
pub fn carplay_27_3d_scene(s: &mut State) {
    carplay_scene(s);
    gradient(s, sim_core::carplay::IOS27_WIDTH, sim_core::carplay::HEIGHT);
    cabin_view(s, false);
}

/// A wide CarPlay display, 1920x720, in the 3D view.
pub fn carplay_wide_3d_scene(s: &mut State) {
    carplay_scene(s);
    gradient(s, 1920, 720);
    cabin_view(s, false);
}

/// The Android Automotive head unit, 1024x768, in the 3D view.
pub fn auto_3d_scene(s: &mut State) {
    auto_scene(s);
    cabin_view(s, false);
}

/// [`auto_3d_scene`] from the high three-quarter view.
pub fn auto_3d_angle_scene(s: &mut State) {
    auto_scene(s);
    cabin_view(s, true);
}

/// [`carplay_3d_face_scene`] at the low level of detail: what many devices or software rendering get.
pub fn carplay_3d_low_scene(s: &mut State) {
    carplay_3d_face_scene(s);
    s.scene.view3d.detail = Some(sim_body::body::Detail::Low);
}

/// The demo data with `device`, which the demo list doesn't have, added, selected and running.
pub fn select_added(s: &mut State, device: DeviceInfo, size: (u32, u32), shape: Shape) {
    select_running(s, &device.udid.clone(), size, shape);
    s.devices.push(DeviceInfo { state: DeviceState::Booted, ..device });
}

/// What a form factor's scene says with the 3D view on (`SIMEE_VIEW=3d`) while its form factor
/// has no body: what ⌘3 would, the screen staying flat.
pub fn say_if_no_body(s: &mut State) {
    if s.scene.view3d.on && s.showing_screen() && scene::body_for(s).is_none() {
        s.status = Some(scene::NO_BODY.clone());
    }
}

/// An Android Automotive head unit (the reference 1024x768 screen).
pub fn auto_scene(s: &mut State) {
    select_running(s, "automotive", (1024, 768), Shape::Rectangle);
    say_if_no_body(s);
}

/// Apple Vision Pro, at half size.
pub fn vision_pro_scene(s: &mut State) {
    select_running(s, "G7", (1366, 1024), Shape::Rectangle);
    say_if_no_body(s);
}

/// An Android XR headset (the SDK's `xr_headset_device`), at half size.
pub fn android_xr_scene(s: &mut State) {
    let headset = android_info("xr_headset", FormFactor::Vision, "android-36;google-xr", DeviceState::Booted);
    select_added(s, headset, (1280, 1279), Shape::Rectangle);
    say_if_no_body(s);
}

/// An Android XR headset in Navigate: a drag, W A S D and scroll move the head (#1135).
pub fn android_xr_navigate_scene(s: &mut State) {
    android_xr_scene(s);
    s.nav.look_around = true;
    s.status = Some(vision_nav::xr_help());
}

/// [`android_xr_navigate_scene`] with the key help over the screen.
pub fn android_xr_help_scene(s: &mut State) {
    android_xr_navigate_scene(s);
    s.nav.help = true;
}

/// Android XR AI glasses (the SDK's `ai_glasses_device`, 450x450).
pub fn glasses_scene(s: &mut State) {
    let glasses = android_info("ai_glasses", FormFactor::Vision, "android-36;ai-glasses", DeviceState::Booted);
    select_added(s, glasses, (450, 450), Shape::Rectangle);
    say_if_no_body(s);
}

/// Glasses with a phone running: the Link control offers it.
pub fn glasses_unlinked_scene(s: &mut State) {
    glasses_scene(s);
    s.devices.push(android_info("pixel_9_glasses_host", FormFactor::Phone, "android-37.0;google_apis", DeviceState::Booted));
}

/// Glasses while their `link` runs.
pub fn glasses_linking_scene(s: &mut State) {
    glasses_unlinked_scene(s);
    s.links.busy.push("ai_glasses".into());
}

/// Glasses linked with their phone, both on the link's Bluetooth, waiting for the Glasses app.
pub fn glasses_linked_scene(s: &mut State) {
    glasses_unlinked_scene(s);
    s.links.known.insert(
        "ai_glasses".into(),
        link_control::Known {
            id: "lnk-0000abcd".into(),
            peer: "pixel_9_glasses_host".into(),
            peer_name: "pixel_9_glasses_host".into(),
            state: "active".into(),
            reason: "both run".into(),
            needs: Some(sim_core::link::glasses_pairing_steps("ai_glasses")),
        },
    );
}

/// Glasses with no phone running: the control stays, dimmed, and says why.
pub fn glasses_unavailable_scene(s: &mut State) {
    glasses_scene(s);
}

/// An Android phone while glasses run: Link glasses.
pub fn phone_link_glasses_scene(s: &mut State) {
    select_running(s, "pixel_9", (360, 800), Shape::Rounded);
    s.devices.push(android_info("ai_glasses", FormFactor::Vision, "android-36;ai-glasses", DeviceState::Booted));
}

/// An iPhone 17 Pro: the camera plateau across its back (the 3D view's back and side views).
pub fn iphone_pro_scene(s: &mut State) {
    let pro = info("P1", "iPhone 17 Pro", "iPhone-17-Pro", "iOS-26-5", DeviceState::Booted);
    select_added(s, pro, (402, 874), Shape::Rounded);
}

/// A Pixel 9 Pro (an AVD made for the `pixel_9_pro` hardware definition), at a quarter size.
pub fn pixel_pro_scene(s: &mut State) {
    let pro = android_info("pixel_9_pro", FormFactor::Phone, "android-36;google_apis", DeviceState::Booted);
    select_added(s, pro, (320, 714), Shape::Rounded);
}

/// The 3D view from behind and to the left (the right rail, as seen from the front), a little above: a body's back, its camera and the
/// rail its keys are on in one view (#1469).
pub fn back_angle(s: &mut State) {
    view_3d(s, scene::Preset::Back);
    let camera = scene::Camera { yaw: 152f32.to_radians(), pitch: 10f32.to_radians(), ..scene::Camera::default() };
    s.scene.view3d.view.camera = scene::Motion::still(camera);
}

/// The 3D view square to a body's rail from the right, a little above: the keys' side, the rail's
/// thickness and the camera's relief in profile (#1470).
pub fn side_angle(s: &mut State) {
    view_3d(s, scene::Preset::Side);
}

/// [`android_scene`]'s Pixel 9 from behind: its visor, matte back and keys.
pub fn android_back_scene(s: &mut State) {
    android_scene(s);
    back_angle(s);
}

/// An Android phone no row knows (no hardware definition) from behind: its generic body wears a
/// Pixel 9's visor and finish.
pub fn android_generic_back_scene(s: &mut State) {
    android_generic_scene(s);
    back_angle(s);
}

/// An Android phone no row knows: the generic body.
pub fn android_generic_scene(s: &mut State) {
    let phone = android_info("generic_phone", FormFactor::Phone, "android-36;google_apis", DeviceState::Booted);
    select_added(s, phone, (360, 800), Shape::Rounded);
}

/// [`pixel_pro_scene`]'s Pixel 9 Pro from behind: three lenses and a polished band.
pub fn pixel_pro_back_scene(s: &mut State) {
    pixel_pro_scene(s);
    back_angle(s);
}

/// The Pixel Fold unfolded, from behind: the cover screen on one half, the visor on the other.
pub fn foldable_back_scene(s: &mut State) {
    foldable_scene(s);
    back_angle(s);
}

/// A Pixel 9 Pro Fold (an AVD made for the `pixel_9_pro_fold` hardware definition) unfolded, at a
/// quarter size of its 2076x2152 inner screen.
pub fn pro_fold_scene(s: &mut State) {
    let fold = android_info("pixel_9_pro_fold", FormFactor::Foldable, "android-36;google_apis", DeviceState::Booted);
    select_added(s, fold, (519, 538), Shape::Rectangle);
}

/// [`pro_fold_scene`] folded: its 1080x2424 outer screen, at a quarter.
pub fn pro_fold_folded_scene(s: &mut State) {
    let fold = android_info("pixel_9_pro_fold", FormFactor::Foldable, "android-36;google_apis", DeviceState::Booted);
    select_added(s, fold, (270, 606), Shape::Rounded);
}

/// [`pro_fold_folded_scene`] from behind: the camera block.
pub fn pro_fold_back_scene(s: &mut State) {
    pro_fold_folded_scene(s);
    back_angle(s);
}

/// [`pro_fold_scene`] half folded, from the three-quarter view.
pub fn pro_fold_half_scene(s: &mut State) {
    pro_fold_scene(s);
    view_3d(s, scene::Preset::ThreeQuarter);
    scene::rest_hinge(s, 100.0);
}

/// [`tablet_scene`]'s Pixel Tablet from behind: the camera and the dock's pins.
pub fn tablet_back_scene(s: &mut State) {
    tablet_scene(s);
    back_angle(s);
}

/// An Apple Watch Ultra 3: the flat crystal, the crown guard and the Action button.
pub fn watch_ultra_scene(s: &mut State) {
    let ultra = info("U1", "Apple Watch Ultra 3 (49mm)", "Apple-Watch-Ultra-3-49mm", "watchOS-26-0", DeviceState::Booted);
    select_added(s, ultra, (422, 514), Shape::Rounded);
}

// #1470: each remaining body from behind, and the boxes and remotes beside the sets.

/// [`watch_scene`]'s round Wear OS watch from behind: the sensor dome in its polished collar, the
/// charging pins and the speaker slot.
pub fn watch_back_scene(s: &mut State) {
    watch_scene(s);
    back_angle(s);
}

/// [`apple_watch_scene`]'s Series 10 from behind: the sensor crystal, the band-release buttons.
pub fn apple_watch_back_scene(s: &mut State) {
    apple_watch_scene(s);
    back_angle(s);
}

/// [`watch_ultra_scene`] from behind: the Action button, the speaker slots and the titanium back.
pub fn watch_ultra_back_scene(s: &mut State) {
    watch_ultra_scene(s);
    back_angle(s);
}

/// [`ipad_scene`]'s iPad Pro from behind: the camera island and the Smart Connector.
pub fn ipad_back_scene(s: &mut State) {
    ipad_scene(s);
    back_angle(s);
}

/// [`tv_scene`]'s Android TV from behind: the set's back, the streamer and its remote.
pub fn tv_back_scene(s: &mut State) {
    tv_scene(s);
    back_angle(s);
}

/// [`apple_tv_scene`] from behind: the set's back, the Apple TV box's ports and the Siri Remote.
pub fn apple_tv_back_scene(s: &mut State) {
    apple_tv_scene(s);
    back_angle(s);
}

/// The 3D view close on the surface in front of a TV: the box and the remote beside its stand,
/// from above and to the right.
pub fn tv_accessories(s: &mut State) {
    view_3d(s, scene::Preset::ThreeQuarter);
    let camera =
        scene::Camera { yaw: 20f32.to_radians(), pitch: 30f32.to_radians(), zoom: 0.9, pan: [0.0, -0.17], ..scene::Camera::default() };
    s.scene.view3d.view.camera = scene::Motion::still(camera);
}

/// [`apple_tv_scene`] close on the Apple TV 4K and the Siri Remote.
pub fn apple_tv_remote_scene(s: &mut State) {
    apple_tv_scene(s);
    tv_accessories(s);
}

/// [`tv_scene`] close on the Google TV Streamer and its voice remote.
pub fn tv_remote_scene(s: &mut State) {
    tv_scene(s);
    tv_accessories(s);
}

/// [`android_xr_scene`] from behind: the visor's front glass, its cameras and the head band.
pub fn android_xr_back_scene(s: &mut State) {
    android_xr_scene(s);
    back_angle(s);
}

/// [`glasses_scene`] from behind (the outside): the rims, the hinges and the camera.
pub fn glasses_back_scene(s: &mut State) {
    glasses_scene(s);
    back_angle(s);
}

/// [`duo_scene`]'s iPhone Duo unfolded, from behind: the cover screen and the camera plateau.
pub fn duo_back_scene(s: &mut State) {
    duo_scene(s);
    back_angle(s);
}

/// A Surface Duo (an AVD made for the `surface_duo` hardware definition) unfolded, at half size
/// of its 2784x1800 span.
pub fn surface_duo_scene(s: &mut State) {
    let duo = DeviceInfo {
        device_type_id: "surface_duo".into(),
        ..android_info("surface_duo", FormFactor::Foldable, "android-36;google_apis", DeviceState::Booted)
    };
    select_added(s, duo, (1392, 900), Shape::Rectangle);
}

/// [`surface_duo_scene`] from behind.
pub fn surface_duo_back_scene(s: &mut State) {
    surface_duo_scene(s);
    back_angle(s);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1470: every body with a `-back` scene has a `-side` one, and each side scene shows a body in
    /// the 3D view from the side preset.
    #[test]
    fn every_back_scene_has_a_side_scene_that_draws_its_body() {
        let name = |n: &str| SCENES.iter().find(|(name, _)| *name == n).map(|(_, f)| *f);
        let mut sides = 0;
        for (scene_name, _) in SCENES {
            let Some(stem) = scene_name.strip_suffix("-back") else { continue };
            let side = format!("{stem}-side");
            // The folded Pro Fold's scene is `pro-fold-folded`, not `pro-fold`.
            let side = if stem == "pro-fold" { "pro-fold-folded-side".to_string() } else { side };
            assert!(name(&side).is_some(), "{scene_name} has no {side}");
        }
        for (scene_name, f) in SCENES {
            if !scene_name.ends_with("-side") {
                continue;
            }
            let mut s = crate::init();
            f(&mut s);
            assert!(s.scene.view3d.on, "{scene_name}: the 3D view is on");
            assert!(scene::body_for(&s).is_some(), "{scene_name}: a body is drawn");
            let camera = s.scene.view3d.view.camera_now();
            assert!((camera.yaw - scene::Camera::preset(scene::Preset::Side).yaw).abs() < 1e-4, "{scene_name}: the side camera");
            sides += 1;
        }
        assert!(sides >= 18, "{sides} side scenes");
    }
}
