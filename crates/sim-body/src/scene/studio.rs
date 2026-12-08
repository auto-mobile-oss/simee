//! The studio that lights a device body in the 3D view (#2157): the key, fill and rim lights'
//! strengths and where the key sits. The shader's own constants are the defaults (all 1, no turn),
//! so a scene that never sets a studio draws as it always did. The scene keeps one [`Studio`]; a
//! change moves it like the camera (`duration_ms`, `ease`), and the desktop packs it into the frame
//! uniform ([`Studio::uniform`]).

use serde_json::{Value, json};

/// The strongest a light's multiplier goes.
pub const LIGHT_MAX: f32 = 4.0;
/// The farthest the key turns about the camera's vertical axis, degrees either way.
pub const KEY_YAW_LIMIT: f32 = 180.0;
/// The farthest the key tilts up or down from its default height, degrees either way.
pub const KEY_PITCH_LIMIT: f32 = 60.0;

/// The key's default direction toward the light in the camera's frame (x right, y up, z toward the
/// viewer): up and to the left of the camera. Not normalized.
const KEY_DEFAULT: [f32; 3] = [-0.50, 0.62, 0.60];

/// The studio's settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Studio {
    /// Multipliers on the default strength of each light: 0 off, 1 as always, up to [`LIGHT_MAX`].
    pub key: f32,
    pub fill: f32,
    pub rim: f32,
    /// The key turned about the camera's vertical axis (positive toward the right) and tilted
    /// (positive up), degrees from where it sits by default.
    pub key_yaw: f32,
    pub key_pitch: f32,
}

impl Default for Studio {
    fn default() -> Studio {
        Studio { key: 1.0, fill: 1.0, rim: 1.0, key_yaw: 0.0, key_pitch: 0.0 }
    }
}

/// A change of the studio: what isn't given stays.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StudioEdit {
    pub key: Option<f32>,
    pub fill: Option<f32>,
    pub rim: Option<f32>,
    pub key_yaw: Option<f32>,
    pub key_pitch: Option<f32>,
}

impl StudioEdit {
    /// The names a studio object takes.
    pub const FIELDS: [&'static str; 5] = ["key", "fill", "rim", "key_yaw", "key_pitch"];

    pub fn is_empty(&self) -> bool {
        *self == StudioEdit::default()
    }

    /// An edit from a JSON object, saying what is wrong with it. Values past a limit are refused,
    /// not clamped, so a script's typo shows.
    pub fn parse(v: &Value) -> Result<StudioEdit, String> {
        let o = v.as_object().ok_or("`studio` is an object: {key?, fill?, rim?, key_yaw?, key_pitch?}")?;
        if let Some(k) = o.keys().find(|k| !Self::FIELDS.contains(&k.as_str())) {
            return Err(format!("`studio` has no `{k}`; it takes {}", Self::FIELDS.join(", ")));
        }
        let num = |k: &str, lo: f32, hi: f32| -> Result<Option<f32>, String> {
            match o.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_f64()
                    .map(|n| n as f32)
                    .filter(|n| n.is_finite() && (lo..=hi).contains(n))
                    .map(Some)
                    .ok_or_else(|| format!("`studio.{k}` is a number from {lo} to {hi}, not {v}")),
            }
        };
        Ok(StudioEdit {
            key: num("key", 0.0, LIGHT_MAX)?,
            fill: num("fill", 0.0, LIGHT_MAX)?,
            rim: num("rim", 0.0, LIGHT_MAX)?,
            key_yaw: num("key_yaw", -KEY_YAW_LIMIT, KEY_YAW_LIMIT)?,
            key_pitch: num("key_pitch", -KEY_PITCH_LIMIT, KEY_PITCH_LIMIT)?,
        })
    }
}

impl Studio {
    /// `self` with `e` applied.
    pub fn with(self, e: &StudioEdit) -> Studio {
        Studio {
            key: e.key.unwrap_or(self.key),
            fill: e.fill.unwrap_or(self.fill),
            rim: e.rim.unwrap_or(self.rim),
            key_yaw: e.key_yaw.unwrap_or(self.key_yaw),
            key_pitch: e.key_pitch.unwrap_or(self.key_pitch),
        }
    }

    /// `a` at `t` 0, `b` at 1.
    pub fn lerp(a: Studio, b: Studio, t: f32) -> Studio {
        let mix = |x: f32, y: f32| x + (y - x) * t;
        Studio {
            key: mix(a.key, b.key),
            fill: mix(a.fill, b.fill),
            rim: mix(a.rim, b.rim),
            key_yaw: mix(a.key_yaw, b.key_yaw),
            key_pitch: mix(a.key_pitch, b.key_pitch),
        }
    }

    /// The unit direction toward the key in the camera's frame.
    pub fn key_direction(&self) -> [f32; 3] {
        let [x, y, z] = KEY_DEFAULT;
        let n = (x * x + y * y + z * z).sqrt();
        let (x, y, z) = (x / n, y / n, z / n);
        // Tilt about the camera's x axis, then turn about its y axis.
        let (sp, cp) = self.key_pitch.to_radians().sin_cos();
        let (y, z) = (y * cp + z * sp, z * cp - y * sp);
        let (sy, cy) = self.key_yaw.to_radians().sin_cos();
        let (x, z) = (x * cy + z * sy, z * cy - x * sy);
        let n = (x * x + y * y + z * z).sqrt();
        [x / n, y / n, z / n]
    }

    /// The two vec4s the frame uniform carries: the lights' multipliers, then the key's direction.
    pub fn uniform(&self) -> [f32; 8] {
        let [x, y, z] = self.key_direction();
        [self.key, self.fill, self.rim, 0.0, x, y, z, 0.0]
    }

    pub fn to_json(&self) -> Value {
        json!({"key": self.key, "fill": self.fill, "rim": self.rim, "key_yaw": self.key_yaw, "key_pitch": self.key_pitch})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_studio_is_the_shaders_own() {
        let u = Studio::default().uniform();
        assert_eq!(&u[..3], &[1.0, 1.0, 1.0]);
        let n = (0.5f32 * 0.5 + 0.62 * 0.62 + 0.6 * 0.6).sqrt();
        for (got, want) in u[4..7].iter().zip([-0.50, 0.62, 0.60]) {
            assert!((got - want / n).abs() < 1e-6, "{u:?}");
        }
    }

    #[test]
    fn the_key_turns_and_stays_a_unit_vector() {
        for (yaw, pitch) in [(0.0, 0.0), (90.0, 0.0), (-180.0, 30.0), (45.0, -60.0)] {
            let [x, y, z] = Studio { key_yaw: yaw, key_pitch: pitch, ..Studio::default() }.key_direction();
            assert!((x * x + y * y + z * z - 1.0).abs() < 1e-5);
        }
        let right = Studio { key_yaw: 90.0, ..Studio::default() }.key_direction();
        let left = Studio::default().key_direction();
        assert!(right[0] > left[0], "a positive yaw moves the key toward the right: {right:?} {left:?}");
        let up = Studio { key_pitch: 30.0, ..Studio::default() }.key_direction();
        assert!(up[1] > left[1], "a positive pitch lifts it");
    }

    #[test]
    fn an_edit_changes_what_it_names() {
        let e = StudioEdit::parse(&json!({"key": 2.5, "key_yaw": -30})).expect("parses");
        let s = Studio::default().with(&e);
        assert_eq!((s.key, s.fill, s.rim, s.key_yaw), (2.5, 1.0, 1.0, -30.0));
        assert!(StudioEdit::parse(&json!({})).expect("empty").is_empty());
    }

    #[test]
    fn a_bad_studio_says_what_is_wrong() {
        assert!(StudioEdit::parse(&json!(3)).expect_err("refused").contains("object"));
        assert!(StudioEdit::parse(&json!({"glow": 1})).expect_err("refused").contains("no `glow`"));
        assert!(StudioEdit::parse(&json!({"rim": 9})).expect_err("refused").contains("studio.rim"));
        assert!(StudioEdit::parse(&json!({"fill": "a"})).expect_err("refused").contains("studio.fill"));
        assert!(StudioEdit::parse(&json!({"key_pitch": 61})).is_err());
    }

    #[test]
    fn lerp_runs_between() {
        let a = Studio::default();
        let b = Studio { key: 3.0, rim: 0.0, key_yaw: 60.0, ..a };
        let m = Studio::lerp(a, b, 0.5);
        assert_eq!((m.key, m.rim, m.key_yaw, m.fill), (2.0, 0.5, 30.0, 1.0));
        assert_eq!(Studio::lerp(a, b, 1.0), b);
    }
}
