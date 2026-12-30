//! The web page `prototype_export {format: web}` writes, opened from disk in headless Chromium (#2533):
//! its script draws the spec, spec text stays text, and it asks the network for nothing. And the live page
//! of `prototype {action: serve}` around it, which loads it again when the revision changes. Chromium only.
#![cfg(unix)]

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_prototype::web_page::{PageImage, render_page};
use sim_prototype::web_preview::{Route, Site, events_head, live, page, revision_event};
use simee_whep_tests::chrome::{self, Chrome, Page};
use simee_whep_tests::{REQUIRE_CHROME, skip};

/// A 1 by 1 PNG.
const DOT: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89\0\0\0\rIDATx\x9cc\xf8\xcf\xc0\xf0\x1f\0\x05\0\x01\xff\x89\x99=\x1d\0\0\0\0IEND\xaeB`\x82";
const HOSTILE: &str = "\"></script><img src=x onerror=\"document.title='run'\"><script>document.title='run'</script>";

/// Waits until `expression` gives `want`: the page draws on load.
fn wait(page: &Page, expression: &str, want: &Value) {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let got = page.eval(expression).unwrap_or_else(|e| panic!("{expression}: {e}"));
        if got == *want {
            return;
        }
        assert!(Instant::now() < end, "{expression} is {got}, not {want}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_page_draws_its_spec_and_nothing_a_spec_says_runs() {
    let Some(bin) = chrome::find() else {
        return skip(&[REQUIRE_CHROME], "no Chromium (set CHROME_BIN, or put chrome or chromium on PATH)");
    };
    let screen = |text: &str| {
        json!({"type": "column", "children": [
            {"type": "text", "text": text, "testTag": HOSTILE},
            {"type": "image", "asset": "dot", "contentDescription": HOSTILE},
        ]})
    };
    let spec = json!({"id": HOSTILE, "window": {"placement": {"type": "fullscreen"}},
        "root": {"type": "stack", "id": "nav", "start": "home", "screens": {"home": screen(HOSTILE), "more": screen("Second")}}});
    let images = [PageImage { id: "dot", mime: "image/png", bytes: DOT }];
    let page = render_page(&spec, None, &images).expect("a page");
    let file = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("prototype-page-{}.html", std::process::id()));
    std::fs::write(&file, page.html).expect("the page's file");
    let chrome = Chrome::launch(&bin).unwrap_or_else(|e| panic!("Chromium: {e}"));
    let tab = chrome.new_page(&format!("file://{}", file.display())).expect("a tab");

    let shown = "document.querySelector('[data-view]:not([hidden]) [data-node=text]')?.textContent ?? null";
    wait(&tab, shown, &json!(HOSTILE));
    let eval = |js: &str| tab.eval(js).unwrap_or_else(|e| panic!("{js}: {e}"));
    assert_eq!(eval("document.title"), json!(HOSTILE), "no script but the page's own ran");
    assert_eq!(eval("document.querySelectorAll('img, [onerror]').length"), json!(0));
    assert_eq!(eval("document.querySelector('[data-view] [data-node=image]').getAttribute('aria-label')"), json!(HOSTILE));
    // The image is in its slot, not the placeholder.
    let image = "getComputedStyle(document.querySelector('[data-view] [data-image]')).backgroundImage.slice(0, 27)";
    assert_eq!(eval(image), json!("url(\"data:image/png;base64,"));
    // The policy lets no inline handler or added script run.
    eval(
        "document.body.insertAdjacentHTML('beforeend', '<i onclick=\"document.title=1\" id=probe></i>'); document.getElementById('probe').click()",
    );
    assert_eq!(eval("document.title"), json!(HOSTILE));

    let screens = "[...document.querySelectorAll('[data-control=screen] option')].map((o) => o.value)";
    assert_eq!(eval(screens), json!(["home", "more"]));
    eval(
        "(() => { const s = document.querySelector('[data-control=screen]'); s.value = 'more'; s.dispatchEvent(new Event('change')); })()",
    );
    wait(&tab, shown, &json!("Second"));
    eval("document.querySelector('[data-control=rotate]').click()");
    wait(&tab, "document.querySelector('[data-view]:not([hidden])')?.dataset.orientation ?? null", &json!("landscape"));

    assert_eq!(eval("performance.getEntriesByType('resource').filter((e) => !e.name.startsWith('data:')).length"), json!(0));
    assert_eq!(chrome.console().iter().filter(|l| l.starts_with("uncaught")).count(), 0, "{:?}", chrome.console());
    std::fs::remove_file(&file).ok();
}

/// The revision the server below is at.
static REVISION: AtomicU64 = AtomicU64::new(1);

/// Answers one request as simee's preview server does, with a spec that says the revision.
fn serve(site: &Site, mut stream: TcpStream) -> std::io::Result<()> {
    let mut head = [0; 16 * 1024];
    let n = stream.read(&mut head)?;
    let answer = match site.route(&String::from_utf8_lossy(&head[..n])) {
        Err(refused) => refused,
        Ok(Route::Page { frame, .. }) => {
            let text = format!("Revision {}", REVISION.load(Ordering::SeqCst));
            let spec = json!({"id": HOSTILE, "window": {"placement": {"type": "fullscreen"}}, "root": {"type": "text", "text": text}});
            page(&render_page(&spec, frame.as_deref(), &[]).expect("a page").html)
        }
        Ok(Route::Events { .. }) => {
            stream.write_all(events_head().as_bytes())?;
            loop {
                stream.write_all(revision_event(REVISION.load(Ordering::SeqCst)).as_bytes())?;
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Ok(Route::Live { id, frame }) => live(&id, frame.as_deref()),
        Ok(Route::Index) => sim_prototype::web_preview::index([HOSTILE].into_iter()),
    };
    stream.write_all(answer.0.as_bytes())
}

#[test]
fn a_live_page_loads_its_prototype_again_on_a_change() {
    let Some(bin) = chrome::find() else {
        return skip(&[REQUIRE_CHROME], "no Chromium (set CHROME_BIN, or put chrome or chromium on PATH)");
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let site = Site { port: listener.local_addr().expect("an address").port(), token: "0a1b".into() };
    let url = site.url(Some(HOSTILE));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let site = site.clone();
            std::thread::spawn(move || serve(&site, stream));
        }
    });
    let chrome = Chrome::launch(&bin).unwrap_or_else(|e| panic!("Chromium: {e}"));
    let tab = chrome.new_page(&format!("{url}&frame=iphone-16")).expect("a tab");
    let inside = "document.querySelector('iframe')?.contentDocument";
    let shown = format!("{inside}?.querySelector('[data-view]:not([hidden]) [data-node=text]')?.textContent ?? null");
    wait(&tab, &shown, &json!("Revision 1"));
    assert_eq!(tab.eval(&format!("{inside}.body.dataset.platform")).expect("the platform"), json!("ios"));
    assert_eq!(tab.eval("document.title").expect("the title"), json!(HOSTILE), "the id stays text");
    REVISION.store(2, Ordering::SeqCst);
    wait(&tab, &shown, &json!("Revision 2"));
    assert_eq!(tab.eval("document.querySelector('[data-status]').textContent").expect("the status"), json!("Live"));
}
