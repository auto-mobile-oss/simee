//! A device that answers from fixed frames, for this module's tests and the table's.

#![allow(clippy::unwrap_used)]

use super::*;
use serde_json::{Value, json};
use sim_a11y::wire::ObserveFrame;
use sim_core::frame::Frame;

#[derive(Default)]
/// Answers from fixed frames and says what was asked.
pub struct Fake {
    pub shot: Option<Frame>,
    pub frame: Option<Value>,
    pub asked: Vec<(&'static str, Option<String>)>,
    pub look: (Option<f64>, Option<String>),
}

impl Capture for Fake {
    fn shot(&mut self, device: Option<&str>) -> Result<Frame, String> {
        self.asked.push(("screenshot", device.map(str::to_owned)));
        self.shot.clone().ok_or_else(|| "no device".to_owned())
    }

    fn observe(&mut self, device: Option<&str>) -> Result<ObserveFrame, String> {
        self.asked.push(("observe", device.map(str::to_owned)));
        ObserveFrame::from_value(self.frame.as_ref().ok_or("no device")?)
    }

    fn look(&mut self, _: Option<&str>) -> (Option<f64>, Option<String>) {
        self.look.clone()
    }
}

pub const WHITE: [u8; 4] = [255, 255, 255, 255];

pub const BLACK: [u8; 4] = [0, 0, 0, 255];

pub const BLUE: [u8; 4] = [30, 100, 220, 255];

pub const GRAY: [u8; 4] = [120, 120, 120, 255];

pub fn fill(f: &mut Frame, x: u32, y: u32, w: u32, h: u32, c: [u8; 4]) {
    for yy in y..y + h {
        for xx in x..x + w {
            let i = ((yy * f.width + xx) * 4) as usize;
            f.rgba[i..i + 4].copy_from_slice(&c);
        }
    }
}

/// The screen: `edge` is the gray of every third row's anti-aliased glyph edge, `button_x` where the
/// button is, `panel` the panel's color.
pub fn screen_image(edge: u8, button_x: u32, panel: [u8; 4]) -> Frame {
    let mut f = Frame { width: 64, height: 64, rgba: WHITE.iter().copied().cycle().take(64 * 64 * 4).collect() };
    for y in 0..24 {
        fill(&mut f, 0, y, 8 + y / 3, 1, BLACK);
        let shade = if y % 3 == 0 { edge } else { 128 };
        fill(&mut f, 8 + y / 3, y, 1, 1, [shade, shade, shade, 255]);
    }
    for y in (28..36).step_by(4) {
        fill(&mut f, 0, y, 64, 2, BLACK);
    }
    fill(&mut f, button_x, 44, 16, 12, BLUE);
    fill(&mut f, 44, 44, 16, 16, panel);
    f
}

pub const API36: &str = include_str!("../../sim-core/testdata/observe/android-settings-api36.json");

// An observe frame at the size of the fixture images: a status bar over the glyph block and a node
// where the panel is.
pub fn small_frame() -> Value {
    let mut v: Value = serde_json::from_str(API36).unwrap();
    let mut bar = v["windows"][0].clone();
    bar["kind"] = json!("status_bar");
    bar["id"] = json!(90);
    bar["focused"] = json!(false);
    bar["bounds"] = json!({"x": 0, "y": 0, "width": 64, "height": 26});
    bar["root"] = Value::Null;
    v["windows"][0]["bounds"] = json!({"x": 0, "y": 0, "width": 64, "height": 64});
    // Only the root is on screen, and the panel is the list: the deepest node that holds the panel.
    for_each_node(&mut v["windows"][0]["root"], &mut |n| {
        n["bounds"] = json!({"x": -100, "y": -100, "width": 1, "height": 1});
    });
    v["windows"][0]["root"]["bounds"] = json!({"x": 0, "y": 0, "width": 64, "height": 64});
    for_each_node(&mut v["windows"][0]["root"], &mut |n| {
        if n["identifier"] == "com.android.settings:id/recycler_view" {
            n["bounds"] = json!({"x": 44, "y": 44, "width": 16, "height": 16});
            for c in n["children"].as_array_mut().unwrap() {
                for_each_node(c, &mut |d| d["bounds"] = json!({"x": -100, "y": -100, "width": 1, "height": 1}));
            }
        }
    });
    v["windows"].as_array_mut().unwrap().push(bar);
    v
}

pub fn for_each_node(n: &mut Value, f: &mut impl FnMut(&mut Value)) {
    f(n);
    if let Some(cs) = n["children"].as_array_mut() {
        for c in cs {
            for_each_node(c, f);
        }
    }
}
