//! A device's highlight shapes (#2525) drawn into the pictures a stream or a recording encodes.
//! [`HighlightSource`] wraps a [`Source`] of CPU [`Picture`]s: while the device has live shapes
//! (`sim_core::highlight_store`), each picture is copied into a buffer of its own and the shapes
//! are drawn there, so the source's frame (a heartbeat shows it again) never gains a second
//! layer; with none, the source's picture goes through untouched and nothing is copied.

use std::time::Instant;

use sim_core::highlight::{Canvas, Order};
use sim_core::highlight_store::{Watcher, now_ms};

use crate::Result;
use crate::i420::{Picture, PixelOrder};
use crate::stream::Source;

/// A [`Source`] of pictures with the device's highlights drawn on them.
pub struct HighlightSource<S> {
    inner: S,
    watcher: Watcher,
    /// The device's screen size, for a source whose frames are smaller than the screen.
    device_size: fn(&S) -> Option<(u32, u32)>,
    clock: fn() -> u64,
    drawn: Option<Picture>,
}

impl<S: Source<Picture = Picture>> HighlightSource<S> {
    pub fn new(inner: S, watcher: Watcher, device_size: fn(&S) -> Option<(u32, u32)>) -> Self {
        Self::with_clock(inner, watcher, device_size, now_ms)
    }

    pub fn with_clock(inner: S, watcher: Watcher, device_size: fn(&S) -> Option<(u32, u32)>, clock: fn() -> u64) -> Self {
        HighlightSource { inner, watcher, device_size, clock, drawn: None }
    }

    /// Copies the source's current picture into `drawn` with the live shapes on it; whether any were.
    fn compose(&mut self) -> Result<bool> {
        let device = (self.device_size)(&self.inner);
        let Some(picture) = self.inner.picture()? else { return Ok(false) };
        let row = picture.width as usize * 4;
        if picture.stride != row || picture.data.len() < row * picture.height as usize {
            return Ok(false);
        }
        let now = (self.clock)();
        if self.watcher.shapes(now).is_empty() {
            return Ok(false);
        }
        let device = device.map(|(w, h)| {
            // The device's size in the frame's orientation (a rotated display turns the frame).
            if (picture.width <= picture.height) == (w <= h) { (w, h) } else { (h, w) }
        });
        let out = self.drawn.get_or_insert_with(|| Picture::new(0, 0, picture.order, Vec::new()));
        out.width = picture.width;
        out.height = picture.height;
        out.stride = picture.stride;
        out.order = picture.order;
        out.data.clear();
        out.data.extend_from_slice(&picture.data);
        let order = match out.order {
            PixelOrder::Rgba => Order::Rgba,
            PixelOrder::Bgra => Order::Bgra,
        };
        let mut canvas = Canvas { width: out.width, height: out.height, pixels: &mut out.data, order };
        Ok(self.watcher.draw(&mut canvas, now, device))
    }
}

impl<S: Source<Picture = Picture>> Source for HighlightSource<S> {
    type Picture = Picture;

    fn wait(&mut self, deadline: Instant) -> Result<Option<Instant>> {
        self.inner.wait(deadline)
    }

    fn picture(&mut self) -> Result<Option<&Picture>> {
        // No live shapes: the source's picture goes straight through, read once.
        if self.watcher.shapes((self.clock)()).is_empty() {
            return self.inner.picture();
        }
        if self.compose()? { Ok(self.drawn.as_ref()) } else { self.inner.picture() }
    }

    fn take_captured(&mut self) -> Option<Instant> {
        self.inner.take_captured()
    }

    fn take_unreported(&mut self) -> u64 {
        self.inner.take_unreported()
    }
}

#[cfg(test)]
mod tests;
