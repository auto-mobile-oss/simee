use super::*;
use sim_core::highlight_store::Active;

fn rect_shape(x: i32, y: i32, w: u32, h: u32) -> Shape {
    Shape::Rect { bounds: Bounds::new(x, y, w, h), color: None, stroke_width: Some(8.0) }
}

fn store(name: &str) -> (sim_core::scratch::Scratch, Store) {
    let dir = sim_core::scratch::Scratch::new(&format!("simee-desktop-highlights-{name}"));
    let store = Store::at(dir.path().to_path_buf());
    (dir, store)
}

fn stage(rect: Rect, rotation: Rotation) -> Stage {
    Stage { rect, panel: (1080, 2400), rotation }
}

#[test]
fn a_rect_maps_into_the_stage_at_a_quarter_scale() {
    let (_d, st) = store("scale");
    st.write("A1", &Active { shapes: vec![rect_shape(10, 20, 100, 50)], expires_at_ms: 10_000 }).expect("write");
    let mut h = Highlights::new(st, "A1");
    let stage = stage(Rect { x: 100.0, y: 40.0, w: 270.0, h: 600.0 }, Rotation::Deg0);
    let f = h.frame(1_000, &stage);
    assert_eq!(f.ops.len(), 1);
    let op = &f.ops[0];
    assert_eq!(op.kind, Kind::Rect);
    assert_eq!(op.rect, Rect { x: 102.5, y: 45.0, w: 25.0, h: 12.5 });
    assert_eq!(op.stroke_width, Some(2.0));
    assert_eq!(op.color, [255, 0, 0, 255], "red by default");
}

#[test]
fn a_rect_maps_to_the_rotated_rect_on_a_landscape_stage() {
    let (_d, st) = store("rotate");
    st.write("A1", &Active { shapes: vec![rect_shape(10, 20, 100, 50)], expires_at_ms: 10_000 }).expect("write");
    let mut h = Highlights::new(st, "A1");
    // A quarter turn clockwise: the panel's top edge is the picture's right edge.
    let landscape = Rect { x: 0.0, y: 0.0, w: 600.0, h: 270.0 };
    let op = h.frame(0, &stage(landscape, Rotation::Deg90)).ops.remove(0);
    assert_eq!(op.rect, Rect { x: 600.0 - (20.0 + 50.0) * 0.25, y: 10.0 * 0.25, w: 12.5, h: 25.0 });
    let op = h.frame(0, &stage(Rect { x: 0.0, y: 0.0, w: 600.0, h: 270.0 }, Rotation::Deg270)).ops.remove(0);
    assert_eq!(op.rect, Rect { x: 20.0 * 0.25, y: 270.0 - 110.0 * 0.25, w: 12.5, h: 25.0 });
    let op = h.frame(0, &stage(Rect { x: 0.0, y: 0.0, w: 270.0, h: 600.0 }, Rotation::Deg180)).ops.remove(0);
    assert_eq!(op.rect, Rect { x: 270.0 - 110.0 * 0.25, y: 600.0 - 70.0 * 0.25, w: 25.0, h: 12.5 });
}

#[test]
fn a_box_measured_on_another_frame_scales_to_the_panel() {
    let (_d, st) = store("source");
    let mut b = Bounds::new(10, 20, 100, 50);
    b.source_width = Some(540);
    b.source_height = Some(1200);
    let shape = Shape::Circle { bounds: b, color: None, stroke_width: None };
    st.write("A1", &Active { shapes: vec![shape], expires_at_ms: 10_000 }).expect("write");
    let mut h = Highlights::new(st, "A1");
    let op = h.frame(0, &stage(Rect { x: 0.0, y: 0.0, w: 270.0, h: 600.0 }, Rotation::Deg0)).ops.remove(0);
    assert_eq!(op.kind, Kind::Circle);
    assert_eq!(op.rect, Rect { x: 5.0, y: 10.0, w: 50.0, h: 25.0 });
    assert_eq!(op.stroke_width, Some(2.0), "the default stroke, scaled");
}

#[test]
fn a_label_carries_its_text_and_no_stroke() {
    let (_d, st) = store("label");
    let shape = Shape::Label { bounds: Bounds::new(0, 0, 400, 80), text: "Sign in".into(), color: None };
    st.write("A1", &Active { shapes: vec![shape], expires_at_ms: 10_000 }).expect("write");
    let op = Highlights::new(st, "A1").frame(0, &stage(Rect { x: 0.0, y: 0.0, w: 270.0, h: 600.0 }, Rotation::Deg0)).ops.remove(0);
    assert_eq!((op.kind, op.label.as_deref(), op.stroke_width), (Kind::Label, Some("Sign in"), None));
}

#[test]
fn shapes_expire_and_the_next_wake_is_the_expiry() {
    let (_d, st) = store("ttl");
    let mut h = Highlights::new(st.clone(), "A1");
    let s = stage(Rect { x: 0.0, y: 0.0, w: 270.0, h: 600.0 }, Rotation::Deg0);
    assert_eq!(h.frame(0, &s), Frame::default(), "nothing stored");
    st.write("A1", &Active { shapes: vec![rect_shape(0, 0, 10, 10), rect_shape(5, 5, 10, 10)], expires_at_ms: 4_000 }).expect("write");
    let f = h.frame(1_000, &s);
    assert_eq!((f.ops.len(), f.next_wake_ms), (2, Some(4_000)));
    let f = h.frame(4_000, &s);
    assert_eq!(f, Frame::default(), "gone at its end");
}

#[test]
fn a_corrupt_file_or_a_bad_device_shows_nothing() {
    let (_d, st) = store("corrupt");
    std::fs::write(st.file("A1").expect("file"), b"{not json").expect("write");
    let s = stage(Rect { x: 0.0, y: 0.0, w: 270.0, h: 600.0 }, Rotation::Deg0);
    assert_eq!(Highlights::new(st.clone(), "A1").frame(0, &s), Frame::default());
    assert_eq!(Highlights::new(st, "../x").frame(0, &s), Frame::default());
}

#[test]
fn the_store_is_the_state_directory_the_test_names() {
    let (d, _) = store("state");
    let _g = crate::state_dir::for_test(d.path());
    assert!(Highlights::for_device("A1").is_some());
}
