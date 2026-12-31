//! The web player's core module: reading a recording and laying out its timeline, without 3D.
//!
//! A stub for now: it exports only its version. `simee-recording`'s readers come once they build for wasm.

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
