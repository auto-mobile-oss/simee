//! The web page over the shared spec corpus: every valid spec makes a page within its limits that holds
//! the spec whole, the document is stable (golden files in `testdata/web-golden`, with `{{SCRIPT}}` where
//! the script goes; `SIMEE_UPDATE_GOLDEN=1` rewrites them), and no spec text becomes markup. What a
//! browser draws from it is `sim-whep-tests`' `prototype_page` test.

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use simee_prototype::web_page::{MAX_PAGE_BYTES, PageImage, SCRIPT, frame_ids, render_page};
use std::path::{Path, PathBuf};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x30\0\0\0\x20";

fn testdata() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata")
}

fn read(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The page's JSON block, as a browser reads it.
fn data(html: &str) -> Value {
    let (_, rest) = html.split_once("<script data-prototype-page=\"\" type=\"application/json\">").expect("a data block");
    serde_json::from_str(rest.split_once("</script>").expect("its end").0).expect("JSON")
}

fn spec(root: Value) -> Value {
    json!({"id": "home", "window": {"placement": {"type": "fullscreen"}}, "root": root})
}

#[test]
fn every_valid_spec_makes_a_page_that_loads_nothing() {
    let mut count = 0;
    for entry in std::fs::read_dir(testdata().join("prototype-spec/valid")).expect("corpus") {
        let path = entry.expect("entry").path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let spec = read(&path);
        let name = path.display();
        let page = render_page(&spec, None, &[]).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(page.html.len() <= MAX_PAGE_BYTES, "{name}");
        assert_eq!(data(&page.html)["revisions"][0]["spec"], spec, "{name}: the spec is carried whole");
        let around = page.html.replace(SCRIPT, "");
        assert_eq!(around.matches("<script").count(), 2, "{name}");
        assert_eq!(around.matches("</script").count(), 2, "{name}");
        assert!(!around.contains("<!--"), "{name}");
        let head = around.split("<body").next().expect("a head");
        assert!(!head.contains("http:") && !head.contains("https:") && !head.contains("@import"), "{name}");
        assert_eq!(page, render_page(&spec, None, &[]).expect("again"), "{name}: deterministic");
        count += 1;
    }
    assert!(count > 400, "the corpus is read");
}

#[test]
fn golden_pages() {
    for (name, frame) in [("component-gallery", "iphone-16"), ("stack-navigation", "pixel-fold")] {
        let page = render_page(&read(&testdata().join(format!("prototype-spec/valid/{name}.json"))), Some(frame), &[]).expect("a page");
        let html = page.html.replace(SCRIPT, "{{SCRIPT}}");
        let path = testdata().join(format!("web-golden/{name}.page.txt"));
        if std::env::var_os("SIMEE_UPDATE_GOLDEN").is_some() {
            std::fs::create_dir_all(testdata().join("web-golden")).expect("golden directory");
            std::fs::write(&path, &html).expect("golden file");
        }
        assert_eq!(html, std::fs::read_to_string(&path).unwrap_or_default(), "{name}: SIMEE_UPDATE_GOLDEN=1 rewrites it");
    }
}

/// The policy names the script by its hash, and the script is AutoMobile's build unchanged (NOTICE.md).
#[test]
fn the_policy_allows_the_script_and_nothing_else() {
    use base64::Engine as _;
    let digest = Sha256::digest(SCRIPT);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, "52de7d05bc2d7cd2f3bfadb562b23905a62798a14390a3dc4e1cec7666dce50e");
    let hash = base64::engine::general_purpose::STANDARD.encode(digest);
    let html = render_page(&spec(json!({"type": "text", "text": "Hi"})), None, &[]).expect("a page").html;
    let policy =
        format!("content=\"default-src 'none'; script-src 'sha256-{hash}'; style-src 'unsafe-inline'; img-src data:; font-src data:\"");
    assert!(html.contains(&policy));
    assert!(html.contains(&format!("<script>{SCRIPT}</script>")));
}

#[test]
fn spec_text_never_becomes_markup() {
    let hostile = "\"></title></style></script><!--<script>alert(1)</script><img src=x onerror=alert(1)>\u{2028}&amp;";
    let mut spec = spec(json!({"type": "column", "children": [
        {"type": "text", "text": hostile, "id": hostile, "testTag": hostile},
        {"type": "image", "asset": hostile, "contentDescription": hostile},
    ]}));
    spec["id"] = json!(hostile);
    let page = render_page(&spec, None, &[PageImage { id: hostile, mime: "image/png", bytes: PNG }]).expect("a page");
    let around = page.html.replace(SCRIPT, "");
    for tag in ["<img", "<!--", "<script>alert"] {
        assert!(!around.contains(tag), "{tag}");
    }
    assert_eq!((around.matches("<script").count(), around.matches("</script").count()), (2, 2));
    assert_eq!((around.matches("</style").count(), around.matches("</title").count()), (1, 1));
    // In the title and the attribute it is text, in the block a string.
    let escaped = hostile.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    assert!(around.contains(&format!("<title>{escaped}</title>")) && around.contains(&format!("<body data-variant=\"{escaped}\" ")));
    let data = data(&page.html);
    assert_eq!(data["revisions"][0]["spec"], spec);
    assert_eq!((&data["revisions"][0]["variant"], &data["imageSlots"]), (&json!(hostile), &json!([hostile])));
}

fn image<'a>(id: &'a str, bytes: &'a [u8]) -> PageImage<'a> {
    PageImage { id, mime: "image/png", bytes }
}

#[test]
fn images_go_in_while_they_fit() {
    let spec = spec(json!({"type": "column", "children": [
        {"type": "image", "asset": "small"}, {"type": "image", "asset": "big"}, {"type": "image", "asset": "last"},
        {"type": "image", "asset": "absent"},
    ]}));
    let mut big = PNG.to_vec();
    big.resize(MAX_PAGE_BYTES, 0);
    let page = render_page(&spec, None, &[image("small", PNG), image("big", &big), image("last", PNG)]).expect("a page");
    assert!(page.html.contains("--pa-0:url(data:image/png;base64,iVBOR") && page.html.contains("--pa-0-ar:48/32;--pa-0-w:48px;"));
    assert_eq!(data(&page.html)["imageSlots"], json!(["small", "last"]));
    assert_eq!(page.images_missing, ["big", "absent"]);
    assert!(page.warnings.iter().any(|w| w.contains("`big`") && w.contains("doesn't fit")), "{:?}", page.warnings);
    // The largest image that fits fills the page to its limit, near enough.
    let room = MAX_PAGE_BYTES - render_page(&spec, None, &[]).expect("a page").html.len();
    let page = render_page(&spec, None, &[image("big", &big[..room / 4 * 3 - 200])]).expect("a page");
    assert!(page.html.len() <= MAX_PAGE_BYTES && page.html.len() > MAX_PAGE_BYTES - 1000, "{}", page.html.len());
    assert_eq!(render_page(&spec, None, &[image("big", &big[..room / 4 * 3])]).expect("a page").images_missing.len(), 4);
    let bad = render_page(&spec, None, &[image("small", b"\x89PNG")]).expect("a page");
    assert!(bad.warnings.iter().any(|w| w.contains("size")) && bad.images_missing.len() == 4, "{:?}", bad.warnings);
}

#[test]
fn a_page_says_what_it_leaves_out() {
    let menu = read(&testdata().join("prototype-spec/valid/context-menu-popover.json"));
    let page = render_page(&menu, None, &[]).expect("a page");
    assert!(page.warnings.iter().any(|w| w.starts_with("contextMenu")) && page.warnings.iter().any(|w| w.starts_with("popover")));
    assert!(page.icons_missing.contains(&"filled/share".to_owned()), "{:?}", page.icons_missing);
    let plain = render_page(&spec(json!({"type": "text", "text": "Hi"})), None, &[]).expect("a page");
    assert!(plain.warnings.is_empty() && plain.icons_missing.is_empty() && plain.images_missing.is_empty(), "{:?}", plain.warnings);
    let huge = spec(json!({"type": "text", "text": "x".repeat(MAX_PAGE_BYTES)}));
    assert!(render_page(&huge, None, &[]).expect_err("too large").0.contains("over the limit"));
}

#[test]
fn a_frame_decides_the_controls() {
    let spec = spec(json!({"type": "text", "text": "Hi"}));
    let html = |frame: &str| render_page(&spec, Some(frame), &[]).expect("a page").html.replace(SCRIPT, "");
    for frame in frame_ids() {
        assert!(html(frame).contains(&format!("\"frame\":\"{frame}\"")), "{frame}");
    }
    assert_eq!(render_page(&spec, None, &[]).expect("a page").frame, "pixel-9");
    assert!(html("iphone-16").contains("data-platform=\"ios\" data-orientation=\"portrait\""));
    let tv = html("apple-tv");
    assert!(tv.contains("data-orientation=\"landscape\"") && !tv.contains("data-control=\"rotate\""));
    let fold = html("pixel-fold");
    assert!(fold.contains("data-posture=\"opened\" data-hinge-axis=\"vertical\" data-hinge-at=\"0.5\" data-cover-posture=\"closed\""));
    assert!(fold.contains("data-control=\"layout-posture\"") && fold.contains("data-control=\"hinge\""));
    let e = render_page(&spec, Some("<b>"), &[]).expect_err("unknown").0;
    assert!(e.contains("no device frame `<b>`") && e.contains("pixel-9, "), "{e}");
}
