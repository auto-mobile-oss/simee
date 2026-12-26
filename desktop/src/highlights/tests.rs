use rune::{Env, Runtime};
use sim_core::highlight_store::Active;

use super::*;

const SCREEN: (u32, u32) = (1080, 2400);
const VIEW: (f32, f32) = (270.0, 600.0);

fn rect(x: i32, y: i32, w: u32, h: u32) -> Shape {
    Shape::Rect { bounds: Bounds::new(x, y, w, h), color: None, stroke_width: Some(8.0) }
}

/// A state directory of the test's own, and the store in it.
fn stored(name: &str) -> (sim_core::scratch::Scratch, crate::state_dir::TestDir, Store) {
    let dir = sim_core::scratch::Scratch::new(&format!("simee-desktop-highlights-{name}"));
    let guard = crate::state_dir::for_test(dir.path());
    let store = store().expect("a state directory");
    (dir, guard, store)
}

fn write(store: &Store, device: &str, shapes: Vec<Shape>, expires_at_ms: u64) {
    store.write(device, &Active { shapes, expires_at_ms }).expect("write");
}

/// A pixel of the picture, its position in device pixels.
fn pixel(h: &Highlights, x: u32, y: u32) -> [u8; 4] {
    let (d, pixels) = h.drawn.as_ref().expect("a picture");
    let (px, py) = (x * d.size.0 / d.screen.0, y * d.size.1 / d.screen.1);
    pixels.with_rgba(|w, _, rgba| rgba.as_chunks::<4>().0[(py * w + px) as usize]).expect("pixels")
}

#[test]
fn a_shape_is_drawn_where_it_is_on_the_screen() {
    let (_dir, _guard, store) = stored("place");
    write(&store, "A1", vec![rect(200, 400, 400, 600)], 10_000);
    let mut h = Highlights::default();
    assert_eq!(h.update(Some("A1"), 1_000, SCREEN, VIEW), (true, Some(9_000)));
    assert_eq!(h.drawn.as_ref().map(|(d, _)| d.size), Some((540, 1200)), "two pixels to a point");
    assert_eq!(pixel(&h, 200, 700), [255, 0, 0, 255], "the left side, red by default");
    assert_eq!(pixel(&h, 400, 700), [0; 4], "clear inside");
    assert_eq!(h.update(Some("A1"), 1_010, SCREEN, VIEW), (false, Some(8_990)), "not drawn again");
    // The view got larger than the screen: the picture stays at the screen's own size.
    assert!(h.update(Some("A1"), 1_020, SCREEN, (2_000.0, 4_000.0)).0);
    assert_eq!(h.drawn.as_ref().map(|(d, _)| d.size), Some(SCREEN));
}

#[test]
fn a_see_through_color_keeps_its_hue() {
    let (_dir, _guard, store) = stored("alpha");
    let bounds = Bounds::new(0, 0, 400, 200);
    let shape = Shape::Rect { bounds, color: Some(highlight::Color([0, 200, 100, 128])), stroke_width: Some(64.0) };
    write(&store, "A1", vec![shape], 10_000);
    let mut h = Highlights::default();
    h.update(Some("A1"), 0, SCREEN, VIEW);
    let [r, g, b, a] = pixel(&h, 200, 8);
    assert_eq!((r, a), (0, 128));
    assert!(g.abs_diff(200) <= 1 && b.abs_diff(100) <= 1, "{g} {b}");
}

#[test]
fn shapes_go_at_their_end_and_with_their_device() {
    let (_dir, _guard, store) = stored("end");
    write(&store, "A1", vec![rect(0, 0, 100, 100)], 4_000);
    let mut h = Highlights::default();
    assert!(h.update(Some("A1"), 1_000, SCREEN, VIEW).0);
    assert_eq!(h.update(Some("A1"), 4_000, SCREEN, VIEW), (true, None), "gone at its end");
    assert!(h.drawn.is_none());
    assert!(h.update(Some("A1"), 3_000, SCREEN, VIEW).0);
    assert_eq!(h.update(Some("B2"), 3_010, SCREEN, VIEW), (true, None), "another device has none");
    assert_eq!(h.update(None, 3_020, SCREEN, VIEW), (false, None));
}

#[test]
fn a_corrupt_file_or_a_bad_device_shows_nothing() {
    let (_dir, _guard, store) = stored("corrupt");
    write(&store, "A1", vec![rect(0, 0, 100, 100)], 10_000);
    std::fs::write(store.file("A1").expect("file"), b"{not json").expect("write");
    let mut h = Highlights::default();
    assert_eq!(h.update(Some("A1"), 0, SCREEN, VIEW), (false, None));
    assert_eq!(h.update(Some("../x"), 0, SCREEN, VIEW), (false, None));
}

#[test]
fn the_thread_wakes_the_window_when_a_highlight_is_written() {
    let (_dir, _guard, store) = stored("wake");
    let (tx, woken) = std::sync::mpsc::channel();
    let h = Highlights::default();
    let tx = std::sync::Mutex::new(tx);
    h.start(Arc::new(move || {
        let _ = tx.lock().map(|tx| tx.send(()));
    }));
    write(&store, "A1", vec![rect(0, 0, 10, 10)], u64::MAX);
    woken.recv_timeout(Duration::from_secs(20)).expect("a wake");
    assert!(h.changed.load(Ordering::Acquire));
}

fn window(set: impl FnOnce(&mut State)) -> Runtime<State> {
    let mut s = crate::init();
    set(&mut s);
    let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
    rt.poll = Some(crate::poll);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn shown(rt: &Runtime<State>) -> bool {
    rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some(KEY))
}

#[test]
fn the_selected_devices_shapes_lie_over_its_screen() {
    let (_dir, _guard, store) = stored("window");
    write(&store, "A1", vec![rect(10, 10, 100, 100)], now_ms() + 600_000);
    let mut rt = window(crate::demo);
    assert!(shown(&rt), "A1 is selected");
    rt.state.selected = Some("pixel_9".into());
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(!shown(&rt), "another device's are not drawn");
}

#[test]
fn the_scene_draws_its_shapes() {
    assert!(shown(&window(scene)));
    assert!(!shown(&window(crate::demo)));
}
