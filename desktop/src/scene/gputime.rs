//! The GPU time of the scene's pass (#1479), metered with timestamp queries where the adapter has
//! them. The governor used to see only the CPU time of encoding, so a GPU-bound frame read as
//! cheap. A frame writes two timestamps (the pass's beginning and end), resolves them into a
//! buffer and copies that into one of a few readback buffers. Nothing waits: the next frame maps
//! the copy (the submit has happened by then), and a frame after that a non-blocking poll hands
//! the elapsed time out. A sample is so one to three frames late, which a governor that judges
//! 60 frames at a time doesn't mind.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::wgpu;

/// Readback buffers in flight; a frame that finds none free skips its timestamps.
const SLOTS: usize = 3;
/// A pass longer than this is a stalled or wrapped counter, not a frame time.
const MAX_MS: f32 = 1000.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Free,
    /// The copy into the buffer is recorded; the submit hasn't been seen yet.
    Recorded,
    /// `map_async` is asked for; `ready` says when the callback ran.
    Mapping,
}

struct Slot {
    buffer: wgpu::Buffer,
    state: State,
    /// The quality generation the slot's pass was recorded under.
    epoch: u32,
    ready: Arc<AtomicBool>,
}

pub struct GpuTimer {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    slots: Vec<Slot>,
    /// Nanoseconds a timestamp tick lasts.
    period: f32,
    /// The slot this frame's pass writes to, between [`GpuTimer::writes`] and [`GpuTimer::finish`].
    current: Option<usize>,
}

/// Whether `device` can meter a pass.
pub fn supported(device: &wgpu::Device) -> bool {
    device.features().contains(wgpu::Features::TIMESTAMP_QUERY)
}

/// Elapsed milliseconds between two ticks of `period_ns` each; `None` for a counter that went
/// backwards or an implausible span.
pub fn elapsed_ms(begin: u64, end: u64, period_ns: f32) -> Option<f32> {
    let ticks = end.checked_sub(begin)?;
    let ms = ticks as f64 * f64::from(period_ns) / 1e6;
    (ms.is_finite() && ms >= 0.0 && ms <= f64::from(MAX_MS)).then_some(ms as f32)
}

impl GpuTimer {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<GpuTimer> {
        if !supported(device) {
            return None;
        }
        let buffer =
            |label, usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: 16, usage, mapped_at_creation: false });
        Some(GpuTimer {
            queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("simee scene timestamps"),
                ty: wgpu::QueryType::Timestamp,
                count: 2,
            }),
            resolve: buffer("simee scene timestamps resolve", wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
            slots: (0..SLOTS)
                .map(|_| Slot {
                    buffer: buffer("simee scene timestamps readback", wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
                    state: State::Free,
                    epoch: 0,
                    ready: Arc::new(AtomicBool::new(false)),
                })
                .collect(),
            period: queue.get_timestamp_period(),
            current: None,
        })
    }

    /// Frame start: maps what the last frames copied, and returns the finished pass times (ms), each with the generation it was recorded under.
    pub fn collect(&mut self, device: &wgpu::Device) -> Vec<(f32, u32)> {
        for s in &mut self.slots {
            if s.state == State::Recorded {
                s.ready.store(false, Ordering::Release);
                let ready = s.ready.clone();
                s.buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| ready.store(r.is_ok(), Ordering::Release));
                s.state = State::Mapping;
            }
        }
        // Never blocks: callbacks of work the GPU has already finished run here.
        let _ = device.poll(wgpu::PollType::Poll);
        let mut out = Vec::new();
        for s in &mut self.slots {
            if s.state == State::Mapping && s.ready.load(Ordering::Acquire) {
                {
                    if let Ok(data) = s.buffer.slice(..).get_mapped_range() {
                        let tick = |i: usize| u64::from_le_bytes(data[i * 8..i * 8 + 8].try_into().unwrap_or([0; 8]));
                        out.extend(elapsed_ms(tick(0), tick(1), self.period).map(|ms| (ms, s.epoch)));
                    }
                }
                s.buffer.unmap();
                s.state = State::Free;
            }
        }
        out
    }

    /// The timestamp writes for this frame's pass, when a readback buffer is free.
    pub fn writes(&mut self) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let i = self.slots.iter().position(|s| s.state == State::Free)?;
        self.current = Some(i);
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(0),
            end_of_pass_write_index: Some(1),
        })
    }

    /// After the pass ends: resolves its two timestamps and copies them into the slot, tagged
    /// with the quality generation (`environment::epoch`) the pass drew under.
    pub fn finish(&mut self, encoder: &mut wgpu::CommandEncoder, epoch: u32) {
        let Some(i) = self.current.take() else { return };
        encoder.resolve_query_set(&self.queries, 0..2, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.slots[i].buffer, 0, 16);
        self.slots[i].epoch = epoch;
        self.slots[i].state = State::Recorded;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_become_milliseconds_and_nonsense_is_dropped() {
        // 1 GHz counter: a tick is a nanosecond.
        assert_eq!(elapsed_ms(1_000, 6_001_000, 1.0), Some(6.0));
        // Apple's 41.67 ns tick.
        let ms = elapsed_ms(0, 400_000, 41.666_668).expect("sample");
        assert!((ms - 16.666).abs() < 0.01, "{ms}");
        assert_eq!(elapsed_ms(10, 5, 1.0), None, "a counter that went backwards");
        assert_eq!(elapsed_ms(0, 5_000_000_000, 1.0), None, "5 s is not a frame");
        assert_eq!(elapsed_ms(0, 100, f32::NAN), None);
    }
}
