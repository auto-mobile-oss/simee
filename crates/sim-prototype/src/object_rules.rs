//! The cross-field object rules the contract walk runs after an object's fields and before its
//! generic constraints: style polish v2 (layered shadows, fade edges, image filters), motion
//! tokens (`tempo`) and keyframe tracks. Ported from AutoMobile's `prototypeStylePolishV2.ts`,
//! `prototypeMotionTokens.ts` and `prototypeKeyframes.ts`.

use crate::contract::{Rule, contract};
use crate::validate::{Failure, fail};
use serde_json::{Map, Value};

/// AutoMobile's `PROTOTYPE_TEMPO_CONFLICT`.
const TEMPO_CONFLICT: &str = "tempo cannot be combined with durationMs or easing";

/// Each keyframe track's rest value: the first and last points must hold it.
const KEYFRAME_REST: [(&str, f64); 7] =
    [("scale", 1.0), ("scaleX", 1.0), ("scaleY", 1.0), ("rotation", 0.0), ("offsetX", 0.0), ("offsetY", 0.0), ("alpha", 1.0)];

fn is_definition(rule: &Rule, name: &str) -> bool {
    contract().definition(name).is_some_and(|d| std::ptr::eq(d, rule))
}

/// `prototypeStylePolishV2ObjectError` (its glass half runs in `validate.rs`), then
/// `prototypeMotionObjectError`.
pub(crate) fn object_error(data: &Map<String, Value>, rule: &Rule, path: &str) -> Failure {
    style_polish_error(data, rule, path).or_else(|| motion_error(data, rule, path))
}

fn style_polish_error(data: &Map<String, Value>, rule: &Rule, path: &str) -> Failure {
    if is_definition(rule, "style") && data.contains_key("shadows") && (data.contains_key("elevation") || data.contains_key("shadowColor"))
    {
        return Some(fail(format!("{path}.shadows"), "shadows cannot be combined with elevation or shadowColor"));
    }
    if data.is_empty() {
        if is_definition(rule, "fadeEdges") {
            return Some(fail(path, "At least one fade edge is required"));
        }
        if is_definition(rule, "imageFilter") {
            return Some(fail(path, "At least one image filter field is required"));
        }
    }
    None
}

fn motion_error(data: &Map<String, Value>, rule: &Rule, path: &str) -> Failure {
    if is_definition(rule, "animate") {
        let conflict = data.contains_key("tempo") && ["durationMs", "easing"].iter().any(|k| data.contains_key(*k));
        return conflict.then(|| fail(format!("{path}.tempo"), TEMPO_CONFLICT));
    }
    if is_definition(rule, "keyframes") {
        return keyframe_tracks_error(data.get("tracks"), &format!("{path}.tracks"));
    }
    None
}

/// A track's `[fraction, value]` points when its structure is valid (`wellFormedPoints`).
fn well_formed_points(value: &Value) -> Option<Vec<(f64, f64)>> {
    let raw = match value {
        Value::Array(items) => items,
        Value::Object(track) => track.get("points")?.as_array()?,
        _ => return None,
    };
    if raw.len() < 2 {
        return None;
    }
    raw.iter()
        .map(|point| match point.as_array().map(Vec::as_slice) {
            Some([Value::Number(f), Value::Number(v)]) => Some((f.as_f64()?, v.as_f64()?)),
            _ => None,
        })
        .collect()
}

fn track_error(name: &str, points: &[(f64, f64)]) -> Option<String> {
    let rest = KEYFRAME_REST.iter().find(|(n, _)| *n == name).map_or(f64::NAN, |(_, rest)| *rest);
    let (first, last) = (points[0], points[points.len() - 1]);
    let fractions = first.0 != 0.0
        || last.0 != 1.0
        || points.iter().enumerate().any(|(i, p)| p.0 < 0.0 || p.0 > 1.0 || (i > 0 && p.0 <= points[i - 1].0));
    if fractions {
        return Some("Fractions must increase strictly from 0 to 1".into());
    }
    if first.1 != rest || last.1 != rest {
        return Some(format!("First and last values must equal rest value {rest}"));
    }
    let out_of_range =
        points.iter().any(|p| if name == "alpha" { p.1 < 0.0 || p.1 > 1.0 } else { name.starts_with("scale") && p.1 <= 0.0 });
    out_of_range.then(|| "alpha must be in 0..1 and scale values must be positive".into())
}

/// `prototypeKeyframeTracksError`: the cross-point invariants, tracks in name order so every host
/// reports the same first error.
fn keyframe_tracks_error(tracks: Option<&Value>, path: &str) -> Failure {
    let tracks = tracks.and_then(Value::as_object)?;
    let mut names: Vec<&String> = tracks.keys().collect();
    names.sort_by(|a, b| crate::json::cmp_utf16(a, b));
    names.into_iter().find_map(|name| {
        let points = well_formed_points(&tracks[name])?;
        track_error(name, &points).map(|message| fail(format!("{path}.{name}"), message))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn malformed_tracks_are_left_to_the_structural_rules() {
        assert!(well_formed_points(&json!([[0, 1]])).is_none());
        assert!(well_formed_points(&json!({"points": [[0, 1], [1]]})).is_none());
        assert_eq!(well_formed_points(&json!({"points": [[0, 1], [1, 1]]})), Some(vec![(0.0, 1.0), (1.0, 1.0)]));
    }

    #[test]
    fn rest_values_are_written_as_integers() {
        assert_eq!(track_error("rotation", &[(0.0, 5.0), (1.0, 0.0)]).as_deref(), Some("First and last values must equal rest value 0"));
        assert_eq!(
            track_error("scaleY", &[(0.0, 1.0), (0.5, 0.0), (1.0, 1.0)]).as_deref(),
            Some("alpha must be in 0..1 and scale values must be positive")
        );
    }
}
