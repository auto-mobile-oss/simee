#![allow(clippy::unwrap_used)]
use super::*;
use base64::Engine;

/// A 40x20 picture whose red channel is the column and green the row.
fn shot() -> Value {
    let (width, height) = (40u32, 20u32);
    let rgba: Vec<u8> = (0..height).flat_map(|y| (0..width).flat_map(move |x| [x as u8, y as u8, 0, 255])).collect();
    let png = sim_core::frame::encode_png(&sim_core::frame::Frame { width, height, rgba }).unwrap();
    json!({"width": width, "height": height, "png": base64::engine::general_purpose::STANDARD.encode(png), "backend_used": "native", "highlights": 1})
}

fn frame() -> Value {
    let node = |key: &str, label: &str, x: i32, children: Value| json!({"key": key, "id": key, "role": "button", "label": label, "bounds": {"x": x, "y": 2, "width": 5, "height": 4}, "children": children});
    json!({"wire": 1, "frame": "full", "platform": "ios", "device": "d", "epoch": "e", "seq": 1, "captured_ns": 1, "device_uptime_ms": 1, "source": "t", "read_ms": 1,
        "displays": [{"id": 0, "width": 20, "height": 10, "scale": 1.0}], "focus": null,
        "windows": [{"id": 4, "kind": "app", "app": "mail", "display": 0, "layer": 0, "focused": true, "active": true, "pip": false, "hash": "",
            "bounds": {"x": 0, "y": 0, "width": 20, "height": 10}, "root": node("top", "", 0, json!([node("save", "Save", 3, json!([])), node("gone", "Gone", 50, json!([]))]))}]})
}

fn crop(p: &Value) -> Result<Option<Crop>, String> {
    Crop::of(p)
}

#[test]
fn a_crop_is_a_rectangle_or_an_element() {
    assert!(crop(&json!({})).unwrap().is_none());
    assert!(matches!(
        crop(&json!({"crop": {"x": 1, "y": 2, "width": 3, "height": 4}, "padding": 5})).unwrap(),
        Some(Crop { part: Part::Rect(_), padding: 5 })
    ));
    assert!(matches!(
        crop(&json!({"crop": {"text": "Save"}, "display": "main"})).unwrap(),
        Some(Crop { part: Part::Element(_), padding: 0 })
    ));
    let bad = [
        (json!({"padding": 4}), "give `crop`"),
        (json!({"crop": "Save"}), "{x, y, width, height} or a selector"),
        (json!({"crop": {"x": 1, "y": 2}}), "`crop` is {x, y"),
        (json!({"crop": {"x": 1, "y": 2, "width": 0, "height": 4}}), "over 0"),
        (json!({"crop": {"x": 1, "y": 2, "width": 4, "height": 4, "text": "a"}}), "not both"),
        (json!({"crop": {"nope": "a"}}), "`crop`"),
        (json!({"crop": {"text": "a"}, "padding": 1.5}), "whole number"),
        (json!({"crop": {"text": "a"}, "padding": -1}), "0 to 1000"),
        (json!({"crop": {"text": "a"}, "display": "carplay"}), "main display"),
    ];
    for (p, why) in bad {
        let e = crop(&p).unwrap_err();
        assert!(e.contains(why), "{p}: {e}");
    }
}

#[test]
fn an_elements_picture_is_cut_scaled_and_says_where_it_was() {
    let target = Target::read("crop", &json!({"text": "Save"})).unwrap();
    let (part, screen, element) = locate(&frame(), &target).unwrap();
    // The picture has two pixels to each unit.
    let p = json!({"format": "raw"});
    let shape = crate::params::shot_shape(&p).unwrap();
    let out = cut(shot(), &p, &shape, (part, 1), screen, Some(element)).unwrap();
    let raw = base64::engine::general_purpose::STANDARD.decode(out["raw"].as_str().unwrap()).unwrap();
    assert_eq!((&out["width"], &out["height"], &raw[..2]), (&json!(14), &json!(12), &[4u8, 2][..]));
    let c = &out["crop"];
    assert_eq!(
        (&c["requested"], &c["pixels"]),
        (&json!({"x": 2, "y": 1, "width": 7, "height": 6}), &json!({"x": 4, "y": 2, "width": 14, "height": 12}))
    );
    assert_eq!(
        (&c["clipped"], &c["scale"], &c["element"]["key"], &c["screen"]["width"]),
        (&json!(false), &json!(2.0), &json!("save"), &json!(20))
    );
    assert_eq!((&out["highlights"], &out["backend_used"], out.get("png")), (&json!(1), &json!("native"), None));

    let gone = locate(&frame(), &Target::read("crop", &json!({"text": "Gone"})).unwrap())
        .map(|(b, screen, _)| cut(shot(), &p, &shape, (b, 0), screen, None));
    assert!(gone.is_err() || gone.is_ok_and(|r| r.unwrap_err().contains("outside")), "an element off the screen has no picture");
    assert!(locate(&frame(), &Target::read("crop", &json!({"text": "Nope"})).unwrap()).unwrap_err().contains("no element matches"));
}

#[test]
fn a_scope_is_read_then_applied_to_the_frame() {
    assert!(ScopeArgs::of(&json!({})).unwrap().is_none());
    for (scope, why) in [
        (json!({}), "keeps everything"),
        (json!("app"), "is an object"),
        (json!({"zoom": 1}), "no `zoom`"),
        (json!({"focus": "Save"}), "selector"),
        (json!({"overview": "yes"}), "true or false"),
        (json!({"region": 3}), "`scope.region` is true"),
        (json!({"region": {"x1": 0.5, "y1": 0, "x2": 0.5, "y2": 1}}), "x1 < x2"),
        (json!({"region": {"x1": 0, "y1": 0, "x2": 2, "y2": 1}}), "0 to 1"),
        (json!({"region": {"text": "a"}}), "`scope.region` is true"),
    ] {
        let e = ScopeArgs::of(&json!({"scope": scope})).unwrap_err();
        assert!(e.contains(why), "{scope}: {e}");
    }
    let apply = |scope: Value| {
        let mut f = frame();
        ScopeArgs::of(&json!({"scope": scope})).unwrap().unwrap().apply(&mut f).map(|()| f)
    };
    let save = apply(json!({"focus": {"text": "Save"}})).unwrap();
    assert_eq!((&save["windows"][0]["root"]["key"], &save["scope"]["nodes_after"]), (&json!("save"), &json!(1)));
    let left = apply(json!({"region": {"x1": 0, "y1": 0, "x2": 0.5, "y2": 1}, "overview": true})).unwrap();
    assert_eq!((&left["scope"]["applied"], &left["scope"]["nodes_after"]), (&json!(["region", "overview"]), &json!(2)));
    assert!(apply(json!({"focus": {"text": "Nope"}})).unwrap_err().contains("no element matches"));
}
