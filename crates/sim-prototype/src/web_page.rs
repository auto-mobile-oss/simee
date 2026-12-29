//! The web page (`render_page`): a prototype spec as one HTML file that a browser opens from disk and
//! that loads nothing. AutoMobile's renderer draws it: `web_page/page.js` is the minified script its
//! server puts in the same page (`prototypeWebPageBundle.generated.ts`), carried unchanged, and what is
//! written here is the document around it (`webPage.ts`): the toolbar, the frame's facts, the spec as
//! JSON and the images. NOTICE.md names the commit and says how to take a newer script.
//!
//! A spec is untrusted. Its text reaches the document in three places: the title and one attribute,
//! escaped, and the JSON block, where every `<` is escaped so that nothing in it can end the block. The
//! page's own policy (a `Content-Security-Policy` meta element) runs that one script, by its hash, and
//! allows no network.
//!
//! AutoMobile's server also draws the first view into the document; here the script draws all of them,
//! so a browser with scripts off shows a sentence instead.

use std::fmt::Write as _;
use std::sync::LazyLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::bundle::image_references;
use crate::embed_export::glyph_keys;
use crate::web_export::ExportError;

/// The ids of the images a spec names, in its order.
pub fn image_ids(spec: &Value) -> Vec<String> {
    image_references(spec)
}

/// The page's script.
pub const SCRIPT: &str = include_str!("web_page/page.js");
/// The most bytes a page takes, its script and images included.
pub const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_FRAME: &str = "pixel-9";
/// The revision a page of one spec shows.
const REVISION: u32 = 1;
/// Node types the script has no drawing of: it draws a box with the type's name.
const UNDRAWN: [&str; 4] = ["contextMenu", "loadingIndicator", "popover", "webView"];

/// An image the spec names, and its file.
#[derive(Clone, Copy, Debug)]
pub struct PageImage<'a> {
    pub id: &'a str,
    /// `image/png`, `image/jpeg` or `image/webp`.
    pub mime: &'static str,
    pub bytes: &'a [u8],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedPage {
    pub html: String,
    /// The device frame drawn.
    pub frame: &'static str,
    /// Icons (`<variant>/<name>`) the page draws as the first letter of their name.
    pub icons_missing: Vec<String>,
    /// Images the spec names that the page draws as an empty box.
    pub images_missing: Vec<String>,
    pub warnings: Vec<String>,
}

/// What the document says about a frame; the script holds the rest of the same table.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Frame {
    id: String,
    platform: String,
    form_factor: Option<String>,
    screen: Screen,
    hinge: Option<Hinge>,
    #[serde(default)]
    postures: Vec<Posture>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Screen {
    width_dp: f64,
    height_dp: f64,
}

/// Every hinge in the table folds the inner panel, whose size is the frame's `screen`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hinge {
    axis: String,
    position_dp: f64,
    width_dp: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Posture {
    posture: String,
    panel: String,
    hinge_degrees: i32,
}

#[derive(Deserialize)]
struct Frames {
    frames: Vec<Frame>,
}

static FRAMES: LazyLock<Vec<Frame>> =
    LazyLock::new(|| serde_json::from_str::<Frames>(include_str!("web_page/device_frames.json")).expect("the frame table parses").frames);

static HEAD: LazyLock<String> = LazyLock::new(|| {
    let hash = STANDARD.encode(Sha256::digest(SCRIPT));
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" \
         content=\"default-src 'none'; script-src 'sha256-{hash}'; style-src 'unsafe-inline'; img-src data:; font-src data:\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><link rel=\"icon\" href=\"data:,\">"
    )
});

/// The device frames a page can draw, `pixel-9` (the default) first.
pub fn frame_ids() -> impl Iterator<Item = &'static str> {
    FRAMES.iter().map(|f| f.id.as_str())
}

impl Frame {
    /// The posture shown first.
    fn posture(&self) -> Option<&str> {
        let open = self.postures.iter().find(|p| p.posture == "opened").or(self.postures.first());
        open.map(|p| p.posture.as_str())
    }

    fn orientation(&self) -> &'static str {
        if matches!(self.form_factor.as_deref(), Some("tv" | "automotive")) { "landscape" } else { "portrait" }
    }

    fn rotates(&self) -> bool {
        !matches!(self.form_factor.as_deref(), Some("watch" | "tv" | "automotive"))
    }

    /// The attributes of `body` the script starts from.
    fn body_attributes(&self) -> String {
        let mut out = format!(" data-platform=\"{}\" data-orientation=\"{}\"", self.platform, self.orientation());
        if let Some(posture) = self.posture() {
            write!(out, " data-posture=\"{posture}\"").ok();
        }
        if let Some(hinge) = &self.hinge {
            let extent = if hinge.axis == "vertical" { self.screen.width_dp } else { self.screen.height_dp };
            let at = ((hinge.position_dp + hinge.width_dp / 2.0) / extent * 10_000.0).round() / 10_000.0;
            write!(out, " data-hinge-axis=\"{}\" data-hinge-at=\"{at}\"", hinge.axis).ok();
            if let Some(cover) = self.postures.iter().find(|p| p.panel == "cover") {
                write!(out, " data-cover-posture=\"{}\"", cover.posture).ok();
            }
        }
        out
    }

    fn toolbar(&self) -> String {
        let mut out = String::from("<div aria-label=\"Prototype view\" data-toolbar=\"\" role=\"toolbar\">");
        let button = |out: &mut String, control: &str, label: &str, text: &str| {
            write!(out, "<button aria-label=\"{label}\" data-control=\"{control}\" type=\"button\">{text}</button>").ok();
        };
        if self.rotates() {
            button(&mut out, "rotate", "Rotate device", "Rotate");
        }
        if self.postures.len() > 1 {
            out.push_str("<select aria-label=\"Layout posture\" data-control=\"layout-posture\">");
            for Posture { posture: p, .. } in &self.postures {
                let selected = if self.posture() == Some(p.as_str()) { " selected=\"\"" } else { "" };
                write!(out, "<option{selected} value=\"{p}\">{}</option>", p.replace('_', " ")).ok();
            }
            out.push_str("</select>");
        }
        button(&mut out, "zoom-out", "Zoom out", "−");
        out.push_str("<span aria-live=\"polite\" data-control=\"zoom-level\">100%</span>");
        button(&mut out, "zoom-in", "Zoom in", "+");
        button(&mut out, "zoom-fit", "Fit to window", "Fit");
        // The script lists the shown stack's screens here, and shows it when there are two or more.
        out.push_str("<select aria-label=\"Screen\" data-control=\"screen\" hidden=\"\"></select>");
        // Hidden until the script finds that the browser draws 3D.
        out.push_str(
            "<button aria-label=\"3D view\" aria-pressed=\"false\" data-3d-control=\"\" data-control=\"3d\" hidden=\"\" type=\"button\">3D</button>",
        );
        if self.hinge.is_some() {
            out.push_str("<select aria-label=\"Posture\" data-3d-control=\"\" data-control=\"posture\" hidden=\"\">");
            for Posture { posture: p, hinge_degrees, .. } in &self.postures {
                let selected = if *hinge_degrees == 180 { " selected=\"\"" } else { "" };
                write!(out, "<option data-hinge=\"{hinge_degrees}\"{selected} value=\"{p}\">{p}</option>").ok();
            }
            out.push_str(
                "</select><label data-3d-control=\"\" hidden=\"\">Hinge <input data-control=\"hinge\" max=\"360\" min=\"0\" step=\"5\" \
                 type=\"range\" value=\"180\"></label><span data-3d-control=\"\" data-control=\"status3d\" role=\"status\"></span>",
            );
        }
        out.push_str("<span data-note=\"\">Still preview: taps do nothing.</span></div>");
        out
    }
}

/// `spec`, a valid one, as a page in the device frame `frame` (`pixel-9` without one). The images are
/// carried in the order given, while they fit.
///
/// # Errors
/// An [`ExportError`] for an unknown frame, and for a spec too large for [`MAX_PAGE_BYTES`].
pub fn render_page(spec: &Value, frame: Option<&str>, images: &[PageImage<'_>]) -> Result<RenderedPage, ExportError> {
    let wanted = frame.unwrap_or(DEFAULT_FRAME);
    let frame = FRAMES
        .iter()
        .find(|f| f.id == wanted)
        .ok_or_else(|| ExportError(format!("no device frame `{wanted}`; the frames are {}", frame_ids().collect::<Vec<_>>().join(", "))))?;
    let mut warnings = Vec::new();
    for kind in UNDRAWN.into_iter().filter(|k| has_type(spec, k)) {
        warnings.push(format!("{kind} nodes: the page draws a box with the type's name"));
    }
    let icons_missing = glyph_keys(spec).0;
    if !icons_missing.is_empty() {
        warnings.push("icon shapes: the page draws an icon as the first letter of its name".into());
    }
    let bare = document(spec, frame, &[], "").len();
    let mut room = MAX_PAGE_BYTES
        .checked_sub(bare)
        .ok_or_else(|| ExportError(format!("the page would be {bare} bytes, over the limit of {MAX_PAGE_BYTES}: make the spec smaller")))?;
    let (mut slots, mut rules) = (Vec::new(), String::new());
    for image in images {
        let Some(size) = image_size(image.bytes) else {
            warnings.push(format!("image `{}`: its header doesn't give a size", image.id));
            continue;
        };
        let rule = image_rule(slots.len(), image, size);
        // The rule, and the id with its comma in the JSON block.
        let cost = rule.len() + inline_json(&json!(image.id)).len() + 1;
        if cost > room {
            warnings.push(format!("image `{}`: it doesn't fit, a page takes {MAX_PAGE_BYTES} bytes with its images", image.id));
            continue;
        }
        room -= cost;
        rules.push_str(&rule);
        slots.push(image.id);
    }
    let images_missing: Vec<String> = image_references(spec).into_iter().filter(|id| !slots.contains(&id.as_str())).collect();
    if !images_missing.is_empty() {
        warnings.push("images: the page draws an empty box for each of images_missing".into());
    }
    let html = document(spec, frame, &slots, &rules);
    Ok(RenderedPage { html, frame: &frame.id, icons_missing, images_missing, warnings })
}

fn document(spec: &Value, frame: &Frame, slots: &[&str], images: &str) -> String {
    let id = escape(spec.get("id").and_then(Value::as_str).unwrap_or_default());
    let variant = spec.get("id").and_then(Value::as_str).unwrap_or_default();
    let data = inline_json(&json!({
        "frame": frame.id,
        "glyphs": {},
        "imageSlots": slots,
        "revisions": [{"variant": variant, "revision": REVISION, "spec": spec}],
    }));
    format!(
        "{}<title>{id}</title><style>{}{images}</style></head><body data-variant=\"{id}\" data-revision=\"{REVISION}\"{}>{}<div data-main=\"\">\
         <div aria-label=\"Device preview\" data-viewport=\"\"><div data-stage=\"\"></div></div></div>\
         <noscript>This page draws the prototype with the script it holds: allow scripts to see it.</noscript>\
         <script data-prototype-page=\"\" type=\"application/json\">{data}</script><script>{SCRIPT}</script></body></html>\n",
        *HEAD,
        include_str!("web_page/page.css"),
        frame.body_attributes(),
        frame.toolbar(),
    )
}

/// JSON for an inline script element: with no `<` in it, no text can close the element or open a comment.
fn inline_json(value: &Value) -> String {
    value.to_string().replace('<', "\\u003c")
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn has_type(value: &Value, kind: &str) -> bool {
    match value {
        Value::Array(items) => items.iter().any(|v| has_type(v, kind)),
        Value::Object(map) => map.get("type").and_then(Value::as_str) == Some(kind) || map.values().any(|v| has_type(v, kind)),
        _ => false,
    }
}

/// The custom properties the script's image nodes read, by slot: the file, what replaces the placeholder's
/// color, the aspect ratio, and the width an image with no size of its own takes, one point a pixel (as iOS
/// draws it, on every frame).
fn image_rule(slot: usize, image: &PageImage<'_>, (width, height): (u32, u32)) -> String {
    let data = STANDARD.encode(image.bytes);
    format!(
        ":root{{--pa-{slot}:url(data:{};base64,{data});--pa-{slot}-bg:transparent;--pa-{slot}-ar:{width}/{height};--pa-{slot}-w:{width}px;--pa-{slot}-on:1}}",
        image.mime
    )
}

/// The pixel size a PNG, JPEG or WebP file's header gives.
fn image_size(b: &[u8]) -> Option<(u32, u32)> {
    let le16 = |i: usize| Some(u32::from(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?)));
    let be16 = |i: usize| Some(u32::from(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?)));
    let size = if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        (be16(16)? << 16 | be16(18)?, be16(20)? << 16 | be16(22)?)
    } else if b.starts_with(b"RIFF") {
        match b.get(12..16)? {
            b"VP8X" => {
                let le24 = |i: usize| Some(le16(i)? | u32::from(*b.get(i + 2)?) << 16);
                (le24(24)? + 1, le24(27)? + 1)
            }
            b"VP8L" => {
                let bits = le16(21)? | le16(23)? << 16;
                ((bits & 0x3fff) + 1, (bits >> 14 & 0x3fff) + 1)
            }
            b"VP8 " => (le16(26)? & 0x3fff, le16(28)? & 0x3fff),
            _ => return None,
        }
    } else {
        let mut at = b.starts_with(b"\xff\xd8").then_some(2)?;
        loop {
            match b.get(at..at + 2)? {
                [0xff, 0xff] => at += 1,
                [0xff, 0x01 | 0xd0..=0xd8] => at += 2,
                // A start of frame: its length, a byte of precision, the height and the width.
                [0xff, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf] => break (be16(at + 7)?, be16(at + 5)?),
                [0xff, 0xda | 0xd9] => return None,
                [0xff, _] => at += 2 + usize::try_from(be16(at + 2)?).ok()?,
                _ => return None,
            }
        }
    };
    (size.0 > 0 && size.1 > 0).then_some(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_is_read_from_each_kind_of_header_and_from_nothing_else() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend([0, 1, 0, 2, 0, 0, 0, 7]);
        assert_eq!(image_size(&png), Some((65_538, 7)));
        // An application segment, a fill byte, then a progressive start of frame.
        let jpeg = b"\xff\xd8\xff\xe0\0\x04ab\xff\xff\xc2\0\x0b\x08\0\x20\0\x40";
        assert_eq!(image_size(jpeg), Some((64, 32)));
        let webp = |kind: &[u8], rest: &[u8]| [b"RIFF\0\0\0\0WEBP", kind, b"\0\0\0\0", rest].concat();
        assert_eq!(image_size(&webp(b"VP8X", &[0, 0, 0, 0, 9, 0, 0, 0, 1, 0])), Some((10, 257)));
        // 10 by 5: 9 in the low 14 bits, 4 in the next 14.
        assert_eq!(image_size(&webp(b"VP8L", &[0x2f, 9, 0, 1, 0])), Some((10, 5)));
        assert_eq!(image_size(&webp(b"VP8 ", &[0, 0, 0, 0x9d, 1, 0x2a, 0x40, 0, 0x20, 0])), Some((64, 32)));
        for whole in [png.as_slice(), jpeg] {
            for end in 0..whole.len() {
                assert_eq!(image_size(&whole[..end]), None, "cut at {end}");
            }
        }
        assert_eq!(image_size(b"\xff\xd8\xff\xd9"), None);
        assert_eq!(image_size(b"GIF89a"), None);
    }

    #[test]
    fn the_script_can_sit_in_an_inline_element() {
        let lower = SCRIPT.to_ascii_lowercase();
        assert!(!lower.contains("</script") && !lower.contains("<!--") && !SCRIPT.contains('\r'));
    }
}
