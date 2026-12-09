//! Eased, interruptible motion on the window's clock: `sim_body::scene::motion`, the same
//! [`Motion`] a take (`scene_record`) moves by, so the window and a take ease a script the same
//! way (#2309). The camera's and the turn's blends (`Lerp`) live there too.

pub use sim_body::scene::motion::{DURATION, Motion};
