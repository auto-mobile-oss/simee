//! simee's 3D device scene on Rune's GPU layer, one copy for the desktop, the website and the web player (#3655).
//!
//! Plain data in, a picture out: a caller makes a [`gpu::Shot`] of the device it shows (and, lit by an environment,
//! an [`environment::Draw`]) and [`gpu::Gpu`] draws it into a target. [`offscreen`] owns its target and reads it back;
//! `gpu::compositor` (feature `compose`) draws in the slots of a Rune window. Nothing here reads a clock: the frame
//! meter's times are the caller's, since a browser has no `Instant`.

/// The GPU API the scene draws with. The desktop's `rune::wgpu` is this same crate, so their types match.
pub use rune_gpu as wgpu;

pub mod environment;
pub mod gpu;
mod gputime;
mod layout;
pub mod margins;

pub use gpu::offscreen;
