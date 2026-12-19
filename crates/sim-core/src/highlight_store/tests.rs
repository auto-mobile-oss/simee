use super::*;
use crate::highlight::Order;

fn temp(name: &str) -> (crate::scratch::Scratch, Store) {
    let dir = crate::scratch::Scratch::new(&format!("simee-highlight-store-{name}"));
    let store = Store::at(dir.path().to_path_buf());
    (dir, store)
}

fn rect() -> Shape {
    serde_json::from_value(
        json!({"type": "rect", "bounds": {"x": 2, "y": 2, "width": 12, "height": 8}, "stroke_width": 2.0, "color": "#ff0000"}),
    )
    .expect("shape")
}

fn canvas(px: &mut Vec<u8>) -> Canvas<'_> {
    px.clear();
    px.resize(16 * 12 * 4, 0);
    Canvas { width: 16, height: 12, pixels: px, order: Order::Rgba }
}

#[test]
fn a_watcher_parses_a_file_once_and_follows_changes() {
    let (_dir, st) = temp("parse");
    let mut w = Watcher::new(st.clone(), "A1");
    assert!(w.shapes(0).is_empty(), "no file");
    st.write("A1", &Active { shapes: vec![rect()], expires_at_ms: 10_000 }).expect("write");
    assert_eq!(w.shapes(1_000).len(), 1);
    assert_eq!(w.parses(), 1);
    for t in [1_001, 1_060, 2_000, 5_000] {
        assert_eq!(w.shapes(t).len(), 1);
    }
    assert_eq!(w.parses(), 1, "an unchanged file is not parsed again");
    st.write("A1", &Active { shapes: vec![rect(), rect()], expires_at_ms: 10_000 }).expect("rewrite");
    assert_eq!(w.shapes(6_000).len(), 2, "a rewrite shows at the next look");
    assert_eq!(w.parses(), 2);
    st.write("A1", &Active::default()).expect("clear");
    assert!(w.shapes(7_000).is_empty(), "a removed file clears");
}

#[test]
fn a_watcher_honors_the_ttl_without_touching_the_file() {
    let (_dir, st) = temp("ttl");
    st.write("A1", &Active { shapes: vec![rect()], expires_at_ms: 2_000 }).expect("write");
    let mut w = Watcher::new(st.clone(), "A1");
    assert_eq!(w.shapes(1_999).len(), 1);
    assert!(w.shapes(2_000).is_empty(), "gone at its end");
    assert!(st.file("A1").expect("file").exists(), "only the API's read removes it");
    // A bad device name or a corrupt file draws nothing and never panics.
    assert!(Watcher::new(st.clone(), "../x").shapes(0).is_empty());
    std::fs::write(st.file("A1").expect("file"), b"{").expect("corrupt");
    assert!(Watcher::new(st, "A1").shapes(0).is_empty());
}

#[test]
fn draw_blends_live_shapes_over_the_canvas() {
    let (_dir, st) = temp("draw");
    st.write("A1", &Active { shapes: vec![rect()], expires_at_ms: 500 }).expect("write");
    let mut w = Watcher::new(st, "A1");
    let mut px = Vec::new();
    assert!(w.draw(&mut canvas(&mut px), 0, None));
    assert!(px.chunks(4).any(|p| p[0] > 200 && p[3] > 200), "red edge drawn");
    assert!(!w.draw(&mut canvas(&mut px), 500, None), "ended");
    assert!(px.iter().all(|&b| b == 0), "nothing drawn after the end");
}

#[test]
fn a_watcher_says_when_its_shapes_end() {
    let (_dir, st) = temp("expiry");
    let mut w = Watcher::new(st.clone(), "A1");
    assert_eq!(w.expires_in_ms(0), None, "nothing shows");
    st.write("A1", &Active { shapes: vec![rect()], expires_at_ms: 2_000 }).expect("write");
    assert_eq!(w.shapes(500).len(), 1);
    assert_eq!(w.expires_in_ms(500), Some(1_500));
    assert!(w.shapes(2_000).is_empty());
    assert_eq!(w.expires_in_ms(2_000), None, "ended");
}

#[test]
fn the_ttl_a_highlight_was_set_with_is_kept_beside_its_shapes() {
    let (_dir, st) = temp("keptttl");
    assert_eq!(st.ttl_ms("A1"), None, "no file");
    st.write("A1", &Active { shapes: vec![rect()], expires_at_ms: 10_000 }).expect("write");
    assert_eq!(st.ttl_ms("A1"), None, "a plain write keeps none");
    st.write_with_ttl("A1", &Active { shapes: vec![rect()], expires_at_ms: 10_000 }, Some(60_000)).expect("write");
    assert_eq!(st.ttl_ms("A1"), Some(60_000));
    assert_eq!(st.read("A1", 0).expect("read").shapes.len(), 1, "the shapes read as before");
}
