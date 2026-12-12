//! The pure engines of screen comparison (#2585, #2586, #3044), below `sim-plan` (which re-exports
//! them for differential testing) and `sim-api`'s `screenshot_compare` and `screen_compare`:
//! [`tree`] matches and diffs two observe frames, [`pixels`] diffs two screenshots and names each
//! changed region by a tree node, with [`delta_e`] as its CIEDE2000 metric, and [`screen`] scores
//! whether two frames show the same screen. Pure logic over frames; no device.

pub mod delta_e;
pub mod pixels;
pub mod screen;
pub mod tree;
