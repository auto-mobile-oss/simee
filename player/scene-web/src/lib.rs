//! The web player's 3D module: `simee-scene` on a browser canvas. JavaScript loads it only after it has found a
//! WebGPU adapter, and draws the flat picture where the module gives a reason instead of a scene.
//!
//! What a drawing shows is a function of what `draw` is given, the pictures on the glasses and the camera. The
//! scene carries just this between calls, and says each: which picture is on which glass (`pictureOf`, by its time),
//! the camera's mode with the hand's camera ([`sim_body::scene::viewer`]), the script, the stage's color and less
//! motion. So a pause shows what a seek shows as soon as `pictureOf` names the same frames for both.

use wasm_bindgen::prelude::wasm_bindgen;

#[cfg(target_family = "wasm")]
mod bindings;
#[cfg(all(target_family = "wasm", feature = "checks"))]
mod checks;
pub mod device;
#[cfg(target_family = "wasm")]
mod gpu;
pub mod pace;

/// The version of this module, which the package's JavaScript compares with its own.
#[wasm_bindgen(js_name = version)]
#[must_use]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_module_says_its_version() {
        assert_eq!(super::version(), env!("CARGO_PKG_VERSION"));
    }
}
