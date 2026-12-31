//! simee's 3D device scene on Rune's GPU layer, one copy for the desktop, the website and the web player (#3655).
//!
//! Empty for now: the drawing code still lives in `desktop/src/scene/` and moves here in a change of its own.

/// The GPU API the scene draws with. The desktop's `rune::wgpu` is this same crate, so their types match.
pub use rune_gpu as wgpu;
