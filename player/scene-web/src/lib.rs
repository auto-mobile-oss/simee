//! The web player's 3D module. JavaScript loads it only after it has found a WebGPU adapter.
//!
//! A stub for now: it exports what the player's loader needs to tell the module is there.

use wasm_bindgen::prelude::wasm_bindgen;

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
