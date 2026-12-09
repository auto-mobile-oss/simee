//! The 3D device bodies and scenes, above `sim-core`: the body table and its meshes, the scene and
//! its frame, hinges, finishes, the environment, head navigation and the brand mark. Used by
//! `sim-api`, `sim-android` and the desktop, so the emulator side doesn't build it.

pub mod body;
pub mod environment;
pub mod finish;
pub mod headnav;
pub mod hinge;
pub mod mark;
pub mod scene;
pub mod screen_hold;
