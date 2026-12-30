//! `prototype_run`'s screen: the web page (`sim_prototype::web_page`) of the running prototype in
//! an installed Chromium (`browser`, #4061), for `{screenshot}` and `{tap: {x, y}}`. The browser
//! starts at the first step that needs it and ends with the call.
//!
//! A point is a pixel of the screenshot, which is the device frame's screen at one pixel a point.
//! The page is given to the browser as a document, so nothing is served and no file is written; its
//! own policy allows no network, and the browser is started with none either.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_prototype::runtime::{Drawing, Runtime};
use sim_prototype::web_page::render_page;

use crate::browser::{Browser, Page};

/// What keeps the browser off the network: the page needs none. Its proxy is a closed port, also
/// for loopback, no name resolves, and the services that call home by themselves are off.
const FLAGS: &[&str] = &[
    "--proxy-server=127.0.0.1:1",
    "--proxy-bypass-list=<-loopback>",
    "--host-resolver-rules=MAP * ~NOTFOUND",
    "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-default-apps",
    "--disable-domain-reliability",
    "--disable-extensions",
    "--disable-sync",
    "--disable-breakpad",
    "--no-pings",
    "--mute-audio",
    "--hide-scrollbars",
    "--force-color-profile=srgb",
];

/// How long the page's script has to draw.
const DRAW: Duration = Duration::from_secs(10);

/// The device's screen on the page: the view shown, not the ones of other stack screens.
const SCREEN: &str = r#"document.querySelector('[data-view]:not([hidden]) [data-chrome="screen"]')"#;

struct Shown {
    page: Page,
    html: String,
    width: u32,
    height: u32,
}

/// The screen as a `screenshot` step takes it.
pub(super) struct Shot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The images the page drew as empty boxes.
    pub images_missing: Vec<String>,
}

pub(super) struct View {
    bin: PathBuf,
    frame: Option<String>,
    browser: Option<Browser>,
    shown: Option<Shown>,
}

impl View {
    pub(super) fn new(bin: PathBuf, frame: Option<String>) -> Self {
        View { bin, frame, browser: None, shown: None }
    }

    /// The browser's own name and version, once it has started.
    pub(super) fn browser(&self) -> Option<&str> {
        self.browser.as_ref().map(Browser::version)
    }

    fn start(&mut self) -> Result<&Browser, String> {
        if self.browser.is_none() {
            let browser = Browser::launch(&self.bin, FLAGS).or_else(|why| {
                // Root, a container and some Linux policies give Chromium no sandbox. The page is
                // simee's own script, under a policy that runs no other.
                if why.to_ascii_lowercase().contains("sandbox") {
                    Browser::launch(&self.bin, &[FLAGS, &["--no-sandbox"]].concat())
                } else {
                    Err(why)
                }
            })?;
            self.browser = Some(browser);
        }
        self.browser.as_ref().ok_or_else(|| "no browser".to_owned())
    }

    /// Draws the prototype as it stands, unless the page on screen is that already.
    fn draw(&mut self, runtime: &Runtime) -> Result<(Drawing, &Shown, Vec<String>), String> {
        let drawing = runtime.drawing().map_err(|e| e.to_string())?;
        let rendered = render_page(&drawing.spec, self.frame.as_deref(), &[]).map_err(|e| e.to_string())?;
        if self.shown.as_ref().is_none_or(|s| s.html != rendered.html) {
            if let Some(old) = self.shown.take() {
                let _ = old.page.close();
            }
            let page = self.start()?.new_page("about:blank").map_err(|e| e.to_string())?;
            let (width, height) = load(&page, &rendered.html)?;
            self.shown = Some(Shown { page, html: rendered.html, width, height });
        }
        let shown = self.shown.as_ref().ok_or("nothing is drawn")?;
        Ok((drawing, shown, rendered.images_missing))
    }

    /// The screen as it stands.
    pub(super) fn screenshot(&mut self, runtime: &Runtime) -> Result<Shot, String> {
        let (_, shown, images_missing) = self.draw(runtime)?;
        let origin = shown.page.eval(&format!("(() => {{ const r = {SCREEN}.getBoundingClientRect(); return [r.left, r.top]; }})()"));
        let origin = origin.map_err(|e| e.to_string())?;
        let at = |i: usize| origin[i].as_f64().ok_or("the page has no screen");
        let png = shown.page.screenshot_at(at(0)?, at(1)?, shown.width, shown.height).map_err(|e| e.to_string())?;
        Ok(Shot { png, width: shown.width, height: shown.height, images_missing })
    }

    /// Taps the screenshot's pixel `x`, `y`: what the page has there decides which node's `onTap`
    /// runs.
    pub(super) fn tap(&mut self, runtime: &mut Runtime, x: u32, y: u32) -> Result<(), String> {
        let (drawing, shown, _) = self.draw(runtime)?;
        let (width, height) = (shown.width, shown.height);
        if x >= width || y >= height {
            return Err(format!("({x}, {y}) is off the screen, which is {width}x{height}"));
        }
        let hit = shown.page.eval(&format!(
            r"(() => {{
                const screen = {SCREEN}, r = screen.getBoundingClientRect();
                const ids = [];
                let disabled = false;
                for (let e = document.elementFromPoint(r.left + {x} + 0.5, r.top + {y} + 0.5); e && screen.contains(e); e = e.parentElement) {{
                    const id = e.getAttribute('data-testid');
                    if (id) ids.push(id);
                    if (e.getAttribute('aria-disabled') === 'true') disabled = true;
                }}
                return {{ ids, disabled }};
            }})()"
        ));
        let hit = hit.map_err(|e| e.to_string())?;
        if hit["disabled"] == json!(true) {
            return Err(format!("what is drawn at ({x}, {y}) is disabled"));
        }
        let ids: Vec<String> = hit["ids"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        runtime.tap_drawn(&drawing, &ids).map_err(|e| format!("at ({x}, {y}): {e}"))
    }
}

/// Puts `html` in the tab, waits for its script to draw, and sizes the window to the device's
/// screen at one pixel a point. Answers that size.
fn load(page: &Page, html: &str) -> Result<(u32, u32), String> {
    let fail = |e: crate::browser::cdp::Error| format!("drawing the page: {e}");
    let tree = page.call("Page.getFrameTree", json!({})).map_err(fail)?;
    let frame = tree.pointer("/frameTree/frame/id").and_then(Value::as_str).ok_or("the tab has no frame")?;
    page.call("Page.setDocumentContent", json!({"frameId": frame, "html": html})).map_err(fail)?;
    // The toolbar and the zoom to fit are for a person; here the screen is drawn as it is.
    let size = format!(
        r#"(() => {{
            const screen = {SCREEN};
            if (!screen) return null;
            if (!document.querySelector('style[data-simee]')) {{
                const style = document.createElement('style');
                style.setAttribute('data-simee', '');
                style.textContent = '[data-toolbar]{{display:none!important}}[data-stage]{{transform:none!important}}';
                document.head.append(style);
            }}
            return [screen.offsetWidth, screen.offsetHeight];
        }})()"#
    );
    let end = Instant::now() + DRAW;
    let (width, height) = loop {
        let got = page.eval(&size).map_err(fail)?;
        let side = |i: usize| got[i].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0);
        if let (Some(w), Some(h)) = (side(0), side(1)) {
            break (w, h);
        }
        if Instant::now() >= end {
            return Err(format!("the page drew no screen in {} s", DRAW.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // Room around the screen for the frame it sits in.
    let metrics = json!({"width": width + 100, "height": height + 100, "deviceScaleFactor": 1, "mobile": false});
    page.call("Emulation.setDeviceMetricsOverride", metrics).map_err(fail)?;
    Ok((width, height))
}
