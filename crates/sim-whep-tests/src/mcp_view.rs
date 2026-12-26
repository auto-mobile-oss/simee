//! The MCP App device view's live stream (#1175) in a Chromium tab, with no media server: a
//! synthetic device through the host's H.264 encoder (a `sim_encode::hub`, what
//! `sim_api::video` subscribes to), served by `simee-mcp`'s HTTP transport at `/stream.avcc`
//! under a ticket `device_view` gave, and played by the view's own page (`app.html`) in a frame
//! under a fake MCP Apps host that answers its protocol and its `screenshot` calls.
//!
//! The host page serves from loopback (a secure context, which WebCodecs needs) and frames the
//! view with `sandbox="allow-scripts allow-same-origin"` so the test can read the view's state
//! (`document.body.dataset`) and sample its canvas. A real host frames it from an origin of its
//! own; the stream answers any origin.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_encode::EncoderConfig;
use sim_encode::hub::{Hub, RecvError, SubscriberConfig, Subscription};
use sim_mcp::backend::{Backend, Video};
use sim_mcp::http::{Config, Running};
use sim_mcp::rpc::{META_CLIENT_CAPS, META_VERSION, MODERN};

use crate::chrome::{Chrome, Page};
use crate::publish::host_encoder;
use crate::{Artifacts, REQUIRE_CHROME, SERIAL, chrome, skip};
use sim_android::synthetic_display::{BLUE, FakeDisplay};

/// A 1×1 PNG: the fake host's answer to `screenshot`.
const PIXEL_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

/// The view's frame in the host page, in CSS pixels.
const FRAME: (u32, u32) = (420, 680);

/// What the view looks like to the test, read through the host page.
#[derive(Clone, Debug)]
pub struct Look {
    pub raw: Value,
}

impl Look {
    /// `stream` once a frame was drawn from the stream, `poll` while it shows screenshots.
    pub fn mode(&self) -> &str {
        self.raw["mode"].as_str().unwrap_or("")
    }

    /// Frames drawn from the stream, over every connection.
    pub fn frames(&self) -> u64 {
        self.raw["frames"].as_str().and_then(|n| n.parse().ok()).unwrap_or(0)
    }

    /// From the page's fetch to its first drawn frame, as the page measured it.
    pub fn first_frame_ms(&self) -> Option<f64> {
        self.raw["firstFrameMs"].as_str().and_then(|n| n.parse().ok())
    }

    pub fn codec(&self) -> &str {
        self.raw["codec"].as_str().unwrap_or("")
    }

    pub fn error(&self) -> &str {
        self.raw["error"].as_str().unwrap_or("")
    }

    /// The canvas's size.
    pub fn size(&self) -> (u64, u64) {
        (self.raw["width"].as_u64().unwrap_or(0), self.raw["height"].as_u64().unwrap_or(0))
    }

    /// The canvas's mean color.
    pub fn mean(&self) -> [f64; 3] {
        let at = |i: usize| self.raw["mean"][i].as_f64().unwrap_or(-1.0);
        [at(0), at(1), at(2)]
    }

    /// The status line, and what it says on hover.
    pub fn status(&self) -> (&str, &str) {
        (self.raw["status"].as_str().unwrap_or(""), self.raw["statusTitle"].as_str().unwrap_or(""))
    }

    /// `screenshot` calls the host answered.
    pub fn screenshots(&self) -> u64 {
        self.raw["screenshots"].as_u64().unwrap_or(0)
    }
}

/// A synthetic device, its encoder hub, the MCP HTTP server streaming it, and Chromium.
pub struct ViewRig {
    pub chrome: Chrome,
    pub display: FakeDisplay,
    pub server: Running,
    pub artifacts: Artifacts,
    pages: Pages,
    _serial: std::sync::MutexGuard<'static, ()>,
}

impl ViewRig {
    /// Starts everything, or prints why the test can't run here: no encoder in this build, or no
    /// Chromium. The device is `size` at `fps`, showing [`BLUE`].
    pub fn start(artifacts: &str, test: &str, size: (u32, u32), fps: u32) -> Option<ViewRig> {
        if !sim_encode::available() {
            skip(&[REQUIRE_CHROME], "no H.264 encoder in this build (Linux needs --features openh264)");
            return None;
        }
        let Some(chrome_bin) = chrome::find() else {
            skip(
                &[REQUIRE_CHROME],
                "no Chromium (set CHROME_BIN, or put chrome or chromium on PATH; scripts/chrome-fetch.sh fetches the pinned build)",
            );
            return None;
        };
        let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let display = FakeDisplay::start(size.0, size.1, fps, BLUE);
        let config = EncoderConfig { fps, keyframe_interval: Duration::from_secs(2), bitrate_bps: 1_500_000, ..EncoderConfig::default() };
        let dir = display.dir().to_owned();
        // A still screen re-encoded every 500 ms, as `sim-api`'s streams and recordings run it.
        let hub = Hub::open(
            "view",
            config,
            Some(Duration::from_millis(500)),
            move |_| sim_encode::AndroidSource::connect(&dir, 0),
            |c: &EncoderConfig| host_encoder(c.clone()),
        );
        let backend = Arc::new(DisplayBackend { hub, size });
        let mut config = Config::new("127.0.0.1:0".parse().expect("addr"));
        config.no_auth = true;
        let server = sim_mcp::http::start(backend, config).unwrap_or_else(|e| panic!("the MCP server: {e}"));
        let chrome = Chrome::launch(&chrome_bin).unwrap_or_else(|e| panic!("Chromium: {e}"));
        eprintln!("{} against simee-mcp on {}", chrome.version(), server.addr());
        let root = std::env::var_os("SIMEE_WHEP_ARTIFACTS").map_or_else(|| artifacts.into(), std::path::PathBuf::from);
        let pages = Pages::start();
        Some(ViewRig { chrome, display, server, artifacts: Artifacts { dir: root.join(test) }, pages, _serial: serial })
    }

    /// The stream URL `device_view` gives a client over HTTP.
    pub fn view_url(&self) -> String {
        let response = post_mcp(self.server.addr(), "device_view", json!({"device": "phone"}));
        response
            .pointer("/result/structuredContent/stream/url")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("device_view gave no stream url: {response}"))
            .to_owned()
    }

    /// Opens the view in a fake host (with the host's `theme`, `light` or `dark`) that hands it
    /// `stream_url` in `device_view`'s result.
    pub fn open(&self, stream_url: &str, theme: &str) -> View {
        let size = self.display.size();
        self.pages.set(host_page(stream_url, size, theme));
        let page = self.chrome.new_page(&format!("http://{}/", self.pages.addr)).unwrap_or_else(|e| panic!("a tab: {e}"));
        View { page, opened: Instant::now() }
    }
}

/// The view in its tab.
pub struct View {
    page: Page,
    /// When the tab was asked for.
    pub opened: Instant,
}

impl View {
    pub fn look(&self) -> Result<Look, String> {
        let raw = self.page.eval("window.look ? window.look() : null").map_err(|e| e.to_string())?;
        Ok(Look { raw })
    }

    /// Looks until `done`, every 10 ms, for at most `timeout`.
    pub fn wait_until(&self, timeout: Duration, what: &str, mut done: impl FnMut(&Look) -> bool) -> Result<Look, String> {
        let deadline = Instant::now() + timeout;
        let mut last = None;
        loop {
            if let Ok(look) = self.look() {
                if done(&look) {
                    return Ok(look);
                }
                last = Some(look);
            }
            if Instant::now() >= deadline {
                return Err(format!("no {what} within {timeout:?}; the view last showed {:?}", last.map(|l| l.raw)));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The view's frame as it shows now, as PNG.
    pub fn screenshot(&self) -> Vec<u8> {
        self.page.screenshot(FRAME.0, FRAME.1).unwrap_or_else(|e| panic!("a screenshot: {e}"))
    }

    pub fn close(self) {
        let _ = self.page.close();
    }
}

/// The device behind the server: its screen's size, and its video from the hub.
struct DisplayBackend {
    hub: Hub,
    size: (u32, u32),
}

impl Backend for DisplayBackend {
    fn call(&self, method: &str, _: &Value) -> Result<Value, String> {
        match method {
            "screen" => Ok(json!({"width": self.size.0, "height": self.size.1})),
            other => Err(format!("unsupported here: {other}")),
        }
    }

    fn video(&self, _: &str) -> Result<Box<dyn Video>, String> {
        let config = SubscriberConfig { queue: sim_api::video::VIEWER_QUEUE, ..SubscriberConfig::default() };
        let sub = self.hub.subscribe(config).map_err(|e| e.to_string())?;
        Ok(Box::new(HubVideo { sub, dropped: 0 }))
    }
}

struct HubVideo {
    sub: Subscription,
    dropped: u64,
}

impl Video for HubVideo {
    fn next(&mut self, wait: Duration) -> sim_api::video::Next {
        match self.sub.recv_timeout(wait) {
            Ok(unit) => sim_api::video::Next::Unit(unit),
            Err(RecvError::Timeout) => sim_api::video::Next::Idle,
            Err(RecvError::Ended(why)) => sim_api::video::Next::Ended(why),
        }
    }

    fn lost(&mut self) -> bool {
        let now = self.sub.dropped();
        let lost = now > self.dropped;
        self.dropped = now;
        lost
    }

    fn request_keyframe(&self) {
        self.sub.request_keyframe();
    }
}

/// A `tools/call` on the server's MCP endpoint, at the current revision: its JSON-RPC response.
fn post_mcp(addr: SocketAddr, tool: &str, arguments: Value) -> Value {
    let meta = json!({META_VERSION: MODERN, META_CLIENT_CAPS: {}});
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments, "_meta": meta}})
        .to_string();
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(30))).expect("timeout");
    write!(
        stream,
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAccept: application/json, text/event-stream\r\nContent-Type: application/json\r\n\
         MCP-Protocol-Version: {MODERN}\r\nMcp-Method: tools/call\r\nMcp-Name: {tool}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .expect("request");
    let mut reply = String::new();
    stream.read_to_string(&mut reply).expect("reply");
    let json = reply.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    serde_json::from_str(json).unwrap_or_else(|e| panic!("{e}: {reply}"))
}

/// The fake MCP Apps host, framing the view and answering it; `window.look()` is what the test reads.
fn host_page(stream_url: &str, size: (u32, u32), theme: &str) -> String {
    let result = json!({"device": "phone", "screen": {"width": size.0, "height": size.1}, "stream": {"url": stream_url}});
    let background = if theme == "dark" { "#171717" } else { "#ffffff" };
    let (width, height) = FRAME;
    format!(
        r#"<!doctype html><meta charset="utf-8"><title>host</title>
<style>body {{ margin: 0; background: {background}; }} iframe {{ border: 0; }}</style>
<iframe id="view" src="/app.html" sandbox="allow-scripts allow-same-origin" width="{width}" height="{height}"></iframe>
<script>
'use strict';
const RESULT = {result};
const host = {{ screenshots: 0 }};
const frame = document.getElementById('view');
const send = (message) => frame.contentWindow.postMessage({{ jsonrpc: '2.0', ...message }}, '*');
window.addEventListener('message', (event) => {{
  const m = event.data;
  if (event.source !== frame.contentWindow || !m || m.jsonrpc !== '2.0' || !m.method) return;
  if (m.method === 'ui/initialize') {{
    send({{ id: m.id, result: {{ protocolVersion: '2026-01-26', hostContext: {{ theme: '{theme}' }}, hostCapabilities: {{}} }} }});
  }} else if (m.method === 'ui/notifications/initialized') {{
    send({{ method: 'ui/notifications/tool-result', params: {{ structuredContent: RESULT }} }});
  }} else if (m.method === 'tools/call' && m.params.name === 'screenshot') {{
    host.screenshots++;
    send({{ id: m.id, result: {{ content: [{{ type: 'image', mimeType: 'image/png', data: '{PIXEL_PNG}' }}],
      structuredContent: RESULT.screen }} }});
  }} else if (m.id !== undefined) {{
    send({{ id: m.id, result: {{ content: [] }} }});
  }}
}});
const probe = document.createElement('canvas');
probe.width = 8; probe.height = 8;
window.look = () => {{
  const doc = frame.contentDocument;
  if (!doc || !doc.body) return null;
  const canvas = doc.getElementById('canvas');
  const status = doc.getElementById('status');
  const out = {{ ...doc.body.dataset, screenshots: host.screenshots, width: canvas.width, height: canvas.height,
    status: status.textContent, statusTitle: status.title }};
  if (out.mode === 'stream') {{
    const ctx = probe.getContext('2d', {{ willReadFrequently: true }});
    ctx.drawImage(canvas, 0, 0, 8, 8);
    const px = ctx.getImageData(0, 0, 8, 8).data;
    const mean = [0, 0, 0];
    for (let i = 0; i < px.length; i += 4) for (let c = 0; c < 3; c++) mean[c] += px[i + c] / 64;
    out.mean = mean;
  }}
  return out;
}};
</script>"#
    )
}

/// The host page and the view's page on a loopback port: one GET a connection.
struct Pages {
    addr: SocketAddr,
    host: Arc<std::sync::Mutex<String>>,
}

impl Pages {
    fn start() -> Pages {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let host = Arc::new(std::sync::Mutex::new(String::new()));
        let page = host.clone();
        let app = sim_mcp::app::contents()["text"].as_str().expect("the view's page").to_owned();
        std::thread::spawn(move || {
            for conn in listener.incoming().map_while(Result::ok) {
                let mut reader = BufReader::new(conn);
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut header = String::new();
                while reader.read_line(&mut header).is_ok_and(|n| n > 2) {
                    header.clear();
                }
                let body = match line.split(' ').nth(1) {
                    Some("/app.html") => app.clone(),
                    Some("/") => page.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                    _ => String::new(),
                };
                let status = if body.is_empty() { "404 Not Found" } else { "200 OK" };
                let mut conn = reader.into_inner();
                let _ = write!(
                    conn,
                    "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Pages { addr, host }
    }

    fn set(&self, page: String) {
        *self.host.lock().unwrap_or_else(|e| e.into_inner()) = page;
    }
}
