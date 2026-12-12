use std::time::Duration;

use sim_core::highlight::{Bounds, Color, Shape};
use sim_core::highlight_store::{Active, Store};

use super::*;

/// A source of one 32x24 gray frame, shown again on every call.
struct Still {
    picture: Picture,
    calls: u32,
}

impl Still {
    fn new() -> Still {
        Still { picture: Picture::new(32, 24, PixelOrder::Rgba, [40, 40, 40, 255].repeat(32 * 24)), calls: 0 }
    }
}

impl Source for Still {
    type Picture = Picture;
    fn wait(&mut self, _: Instant) -> Result<Option<Instant>> {
        Ok(Some(Instant::now()))
    }
    fn picture(&mut self) -> Result<Option<&Picture>> {
        self.calls += 1;
        Ok(Some(&self.picture))
    }
}

fn store(name: &str) -> (sim_core::scratch::Scratch, Store) {
    let dir = sim_core::scratch::Scratch::new(&format!("simee-encode-highlight-{name}"));
    let store = Store::at(dir.path().to_path_buf());
    (dir, store)
}

fn boxed(x: i32, y: i32, width: u32, height: u32, stroke: f32) -> Shape {
    Shape::Rect { bounds: Bounds::new(x, y, width, height), color: Some(Color::RED), stroke_width: Some(stroke) }
}

fn rect() -> Shape {
    boxed(4, 4, 24, 16, 2.0)
}

fn reddish(p: &Picture) -> usize {
    p.data.chunks(4).filter(|px| px[0] > 150 && px[1] < 80).count()
}

fn clock_at_zero() -> u64 {
    0
}

fn clock_after_ttl() -> u64 {
    10_000
}

#[test]
fn live_shapes_are_drawn_on_a_copy_and_the_sources_frame_is_untouched() {
    let (_dir, st) = store("copy");
    st.write("A1", &Active { shapes: vec![rect()], expires_at_ms: 5_000 }).expect("write");
    let mut s = HighlightSource::with_clock(Still::new(), Watcher::new(st, "A1"), |_| None, clock_at_zero);
    for _ in 0..3 {
        let p = s.picture().expect("picture").expect("some");
        assert!(reddish(p) > 40, "the outline is drawn: {}", reddish(p));
        assert_eq!(p.data.len(), 32 * 24 * 4);
    }
    assert_eq!(reddish(&s.inner.picture), 0, "the source's own frame never changes, so a heartbeat can't draw twice");
}

#[test]
fn without_live_shapes_the_sources_picture_goes_through() {
    let (_dir, st) = store("none");
    let mut s = HighlightSource::with_clock(Still::new(), Watcher::new(st.clone(), "A1"), |_| None, clock_at_zero);
    assert_eq!(reddish(s.picture().expect("picture").expect("some")), 0);
    assert!(s.drawn.is_none(), "nothing was copied");
    // Shapes that ended by the clock's time draw nothing either.
    st.write("A1", &Active { shapes: vec![rect()], expires_at_ms: 5_000 }).expect("write");
    let mut s = HighlightSource::with_clock(Still::new(), Watcher::new(st, "A1"), |_| None, clock_after_ttl);
    assert_eq!(reddish(s.picture().expect("picture").expect("some")), 0);
    assert!(s.drawn.is_none());
    let _ = s.wait(Instant::now() + Duration::ZERO);
}

#[test]
fn shapes_in_device_pixels_scale_to_a_smaller_frame_in_its_orientation() {
    let (_dir, st) = store("scale");
    // The device is 64x48 (landscape), reported as 48x64: the frame is 32x24, landscape.
    let big = boxed(8, 8, 48, 32, 4.0);
    st.write("A1", &Active { shapes: vec![big], expires_at_ms: 5_000 }).expect("write");
    let mut s = HighlightSource::with_clock(Still::new(), Watcher::new(st, "A1"), |_| Some((48, 64)), clock_at_zero);
    let p = s.picture().expect("picture").expect("some");
    let at = |x: usize, y: usize| p.data[(y * 32 + x) * 4];
    assert!(at(4, 12) > 150, "the left edge of the halved box (x 4) is red");
    assert!(at(16, 2) < 100, "outside the box stays gray");
}
