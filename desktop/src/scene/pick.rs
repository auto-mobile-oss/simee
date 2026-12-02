//! Picking the drawn screen (#1220): `sim_core::scene::pick`, which the API casts `scene_locate`
//! and `scene_tap` through too (#156), so a client's point lands on the pixel the window's would.

pub use sim_core::scene::pick::*;
