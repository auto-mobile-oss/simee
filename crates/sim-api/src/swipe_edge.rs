//! `swipe {edge}` with no points (#4781): a swipe inward from a screen edge, AutoMobile's
//! `swipeOn.fromEdge`. The screen's size is read, then the call goes on in pixels; on iOS it keeps
//! `edge`, which the touch itself carries, and on Android the start point is all an edge gesture needs.

use serde_json::{Map, Value, json};
use sim_core::gesture::{self, ScreenEdge};
use sim_core::platform::Platform;

use crate::params::opt_edge;

const POINTS: [&str; 4] = ["x1", "y1", "x2", "y2"];

fn given<'a>(p: &'a Value, key: &str) -> Option<&'a Value> {
    p.get(key).filter(|v| !v.is_null())
}

/// What an edge swipe asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Edge {
    edge: ScreenEdge,
    inset: f64,
    at: f64,
}

impl Edge {
    /// The edge swipe `method` with `p` is, or `None`: another method, or a swipe between points.
    pub(crate) fn of(method: &str, p: &Value) -> Result<Option<Edge>, String> {
        if method != "swipe" {
            return Ok(None);
        }
        let own = ["inset", "at"].iter().find(|k| given(p, k).is_some());
        let point = POINTS.iter().find(|k| given(p, k).is_some());
        let Some(edge) = opt_edge(p)? else {
            return own.map_or(Ok(None), |k| Err(format!("`{k}` is about a swipe from an `edge`: give `edge` too")));
        };
        if given(p, "direction").is_some() {
            return Err("`edge` swipes inward from that edge: give it without `direction`".into());
        }
        if let Some(point) = point {
            return own.map_or(Ok(None), |k| Err(format!("`{k}` places the swipe itself: give it or pixels (`{point}`), not both")));
        }
        let number = |key: &str, default: f64, most: f64| match given(p, key) {
            None => Ok(default),
            Some(v) => {
                v.as_f64().filter(|n| (0.0..=most).contains(n)).ok_or_else(|| format!("`{key}` is a number from 0 to {most}, not {v}"))
            }
        };
        Ok(Some(Edge { edge, inset: number("inset", gesture::EDGE_INSET, gesture::MAX_EDGE_INSET)?, at: number("at", 0.5, 1.0)? }))
    }

    /// The call in pixels on a screen of `size`.
    pub(crate) fn on(&self, platform: Platform, p: &Value, size: (f64, f64)) -> Value {
        let (from, to) = gesture::edge_swipe(self.edge, size, self.inset, self.at);
        let mut call = p.as_object().cloned().unwrap_or_default();
        call.retain(|k, _| !matches!(k.as_str(), "inset" | "at") && (platform == Platform::Ios || k != "edge"));
        for (key, value) in POINTS.iter().zip([from.x, from.y, to.x, to.y]) {
            call.insert((*key).to_owned(), json!(value));
        }
        Value::Object(call)
    }

    /// The `screen` call that says how big the screen of `p` is.
    pub(crate) fn screen_of(p: &Value) -> Value {
        let keys = ["device", "platform", "set", "display", "panel"];
        Value::Object(keys.iter().filter_map(|k| given(p, k).map(|v| ((*k).to_owned(), v.clone()))).collect::<Map<_, _>>())
    }
}

/// `screen`'s answer as a size.
pub(crate) fn size(screen: &Value) -> Result<(f64, f64), String> {
    let side = |key: &str| screen[key].as_f64().filter(|n| *n >= 1.0);
    side("width").zip(side("height")).ok_or_else(|| "the screen's size couldn't be read".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edge_swipe_becomes_a_swipe_in_pixels() {
        let p = json!({"device": "d", "edge": "left", "inset": 0, "at": 0.25, "duration_ms": 200, "return": true});
        let edge = Edge::of("swipe", &p).expect("reads").expect("an edge swipe");
        let points = json!({"device": "d", "x1": 0.0, "y1": 500.0, "x2": 700.0, "y2": 500.0, "duration_ms": 200, "return": true});
        assert_eq!(edge.on(Platform::Android, &p, (1000.0, 2000.0)), points);
        assert_eq!(edge.on(Platform::Ios, &p, (1000.0, 2000.0))["edge"], "left");
        assert_eq!(size(&json!({"width": 1000, "height": 2000})), Ok((1000.0, 2000.0)));
        size(&json!({})).expect_err("no size");
        assert_eq!(Edge::screen_of(&p), json!({"device": "d"}));
    }

    #[test]
    fn only_an_edge_without_points_is_one() {
        let of = |p: Value| Edge::of("swipe", &p);
        assert_eq!(of(json!({"x1": 1, "y1": 1, "x2": 2, "y2": 2})), Ok(None));
        // iOS's drag from the bezel between given points stays as it was.
        assert_eq!(of(json!({"edge": "bottom", "x1": 1, "y1": 1, "x2": 2, "y2": 2})), Ok(None));
        assert_eq!(Edge::of("touch", &json!({"edge": "bottom"})), Ok(None));
        for (p, why) in [
            (json!({"inset": 4}), "give `edge` too"),
            (json!({"edge": "left", "x1": 3, "at": 0.5}), "not both"),
            (json!({"edge": "left", "direction": "right"}), "without `direction`"),
            (json!({"edge": "left", "inset": 51}), "0 to 50"),
            (json!({"edge": "left", "at": 1.5}), "0 to 1"),
            (json!({"edge": "middle"}), "unknown edge"),
        ] {
            let e = of(p).expect_err(why);
            assert!(e.contains(why), "{e}");
        }
    }
}
