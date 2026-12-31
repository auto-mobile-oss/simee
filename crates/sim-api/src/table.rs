//! The method table as the modules below it call it (#2633): one place to change when they leave
//! this crate.

#[cfg(target_os = "macos")]
pub(crate) use crate::methods::dispatch;
pub(crate) use crate::methods::{call, resolve};
