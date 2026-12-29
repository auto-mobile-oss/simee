//! Screenshots as PNGs, compressed in strips on several threads.
//!
//! A picture is cut into strips of rows. Each strip is filtered and compressed without looking at
//! the others and becomes one `IDAT` chunk; together the strips are one ordinary zlib stream, so
//! every PNG reader opens the file. A private chunk, `stRP`, says how many rows a strip has, which
//! lets [`decode()`] read the strips on several threads too. Other readers skip it.
//!
//! The compressor is `fdeflate`, the one the `png` crate's `Fastest` setting uses, so files are the
//! same size to within a percent and the total CPU time is about the same.

mod decode;
mod encode;
pub mod strips;

pub use decode::{Decoded, decode};
pub use encode::{Error, Pixels, encode, encode_on};

const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// The chunk that says how the picture is cut: one version byte (1), then the rows in a strip as a
/// big-endian u32 (the last strip may have fewer). The name's letters make it one that readers may
/// skip (`s`), private (`t`), and not to be copied by an editor that changes the pixels (`P`).
const STRIPS: &[u8; 4] = b"stRP";
const STRIPS_VERSION: u8 = 1;

/// The zlib header fdeflate writes, at the start of the first `IDAT`.
const ZLIB_HEADER: [u8; 2] = [0x78, 0x01];

/// An empty stored block that ends the deflate stream, in the last `IDAT` before the Adler-32.
const FINAL_BLOCK: [u8; 5] = [1, 0, 0, 0xff, 0xff];

#[cfg(test)]
mod tests;
