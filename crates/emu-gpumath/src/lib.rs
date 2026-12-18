//! virtio-gpu's scanout geometry: the width, height and stride a guest names in `SET_SCANOUT` and
//! `SET_SCANOUT_BLOB` (or in the 2D resource it points at), and the host buffer a flush reads the
//! scanout into. No I/O and no dependencies.
//!
//! The guest picks every value here. `emu-vmm`'s `virtio::gpu` checks a scanout with
//! [`scanout_layout`] when the guest sets it, and sizes the buffer of every `RESOURCE_FLUSH` with
//! the result, so a guest can neither make the host allocate more than [`MAX_SCANOUT_BYTES`] nor
//! hand the renderer a buffer shorter than the rows it writes. Charon and Aeneas translate this
//! crate to Lean, and `verify/` proves, for every input:
//!
//! - [`scanout_layout`] never panics or overflows;
//! - it accepts a scanout exactly when both sides are at most [`MAX_SIDE`] pixels, its stride
//!   (the packed row when the guest gives 0) holds a whole row of 4-byte pixels and fits `u32`,
//!   and `stride * height` is at most [`MAX_SCANOUT_BYTES`];
//! - the length it returns is exactly `stride * height`, so every row the renderer writes,
//!   `width * 4` bytes at `y * stride`, ends inside the buffer.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]

/// Bytes per pixel of every scanout format virtio-gpu defines (`B8G8R8A8` and its kin).
pub const BYTES_PER_PIXEL: u64 = 4;
/// The largest width or height a scanout may have, in pixels: twice an 8K display's width, far
/// past any display an Android image drives.
pub const MAX_SIDE: u32 = 16384;
/// The largest buffer a flush reads a scanout into: a `MAX_SIDE` square of 4-byte pixels (1 GiB).
pub const MAX_SCANOUT_BYTES: u64 = (MAX_SIDE as u64) * (MAX_SIDE as u64) * BYTES_PER_PIXEL;

/// A scanout's host buffer: the bytes from one row to the next, and its length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Bytes from the start of one row to the next: the guest's stride, or the packed row.
    pub stride: u32,
    /// `stride * height` bytes.
    pub len: u64,
}

/// The buffer for a `width` x `height` scanout of 4-byte pixels whose rows are `stride` bytes
/// apart (0: packed, `width * 4`), or `None` when the guest's numbers don't describe one the
/// host will hold (see the crate docs).
pub fn scanout_layout(width: u32, height: u32, stride: u32) -> Option<Layout> {
    if width > MAX_SIDE || height > MAX_SIDE {
        return None;
    }
    let row = (width as u64) * BYTES_PER_PIXEL;
    let stride = if stride == 0 { row } else { stride as u64 };
    if stride < row || stride > u32::MAX as u64 {
        return None;
    }
    let len = stride * (height as u64);
    if len > MAX_SCANOUT_BYTES {
        return None;
    }
    Some(Layout { stride: stride as u32, len })
}

#[cfg(test)]
mod tests;
