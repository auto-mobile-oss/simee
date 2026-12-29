//! The preview server over real loopback sockets, showing on the fake CtrlProxy.

use std::io::Read as _;
use std::net::TcpStream;

use super::*;

/// A request's whole answer, from a client that names the server as a browser does.
fn get(url: &str) -> String {
    let (host, path) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let mut stream = TcpStream::connect(host).unwrap();
    write!(stream, "GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

/// The next revision an event stream says, past its comments.
fn next(events: &mut impl BufRead) -> String {
    loop {
        let mut line = String::new();
        assert_ne!(events.read_line(&mut line).unwrap(), 0, "the stream ended");
        if let Some(revision) = line.strip_prefix("data: ") {
            return revision.trim().to_owned();
        }
    }
}

#[test]
fn a_preview_follows_the_prototype_until_it_is_stopped() {
    const DEVICE: &str = "emulator-2533";
    let (client, seen) = fake(vec![], answering());
    let shared = device_state(DEVICE);
    lock(&shared).adopt(DEVICE, client);
    let on = |p: Value| run(&mut lock(&shared), DEVICE, parse(&p)?, || Err("nothing to connect to".into()), 1);

    let served = on(json!({"action": "serve", "id": "home"})).unwrap();
    let (url, page_url) = (served["preview"]["url"].as_str().unwrap(), served["preview"]["page_url"].as_str().unwrap());
    assert!(url.starts_with("http://127.0.0.1:"), "{served}");
    assert_eq!(on(json!({"action": "serve"})).unwrap()["preview"]["url"], url, "one server a device");
    assert!(get(url).contains("No prototype shown yet"));
    assert!(get(&page_url.replace("/p?", "/page?")).starts_with("HTTP/1.1 404 "));

    let (host, _) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let mut stream = TcpStream::connect(host).unwrap();
    let path = page_url.split_once(host).unwrap().1.replace("/p?", "/events?");
    write!(stream, "GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    let mut events = BufReader::new(stream);
    assert_eq!(next(&mut events), "0", "not shown yet");
    on(json!({"action": "show", "spec": spec("First words")})).unwrap();
    assert_eq!(next(&mut events), "1");
    assert!(get(url).contains("<a href=\"p?id=home\">home</a>"));
    assert!(get(page_url).contains("data-page=\"page?id=home\""));
    let page = get(&page_url.replace("/p?", "/page?"));
    assert!(page.starts_with("HTTP/1.1 200 ") && page.contains("First words") && page.contains("\"frame\":\"pixel-9\""));
    assert!(get(&page_url.replace("/p?", "/page?frame=none&")).starts_with("HTTP/1.1 400 "));
    on(json!({"action": "patch", "id": "home", "patch": [{"op": "replace", "path": "/data/title", "value": "Changed"}]})).unwrap();
    assert_eq!(next(&mut events), "2");
    assert!(get(&page_url.replace("/p?", "/page?")).contains("Changed"));

    // Without the token there is nothing, and another site's name for this address isn't answered.
    assert!(get(&format!("http://{host}/")).starts_with("HTTP/1.1 404 "));
    let mut rebound = TcpStream::connect(host).unwrap();
    write!(rebound, "GET {path} HTTP/1.1\r\nHost: evil.example\r\n\r\n").unwrap();
    let mut answer = String::new();
    rebound.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 421 ") && !answer.contains("home"), "{answer}");

    assert_eq!(on(json!({"action": "stop"})).unwrap(), json!({"preview": {"running": false}}));
    let mut rest = String::new();
    events.read_to_string(&mut rest).expect("the stream ends");
    let closed = Instant::now();
    while TcpStream::connect(host).is_ok() {
        assert!(closed.elapsed() < Duration::from_secs(10), "the port is still open");
        std::thread::sleep(Duration::from_millis(10));
    }
    let again = on(json!({"action": "serve"})).unwrap();
    assert_ne!(again["preview"]["url"], url, "a new server has a new token");
    on(json!({"action": "stop"})).unwrap();
    lock(&shared).clients.clear();
    seen.join().unwrap();
}

#[test]
fn a_preview_with_an_open_page_outlasts_its_idle_time_and_then_ends() {
    let mut state = State::default();
    let site = crate::prototype::preview::start(&mut state, "emulator-2534", Duration::from_millis(200)).unwrap();
    let host = format!("127.0.0.1:{}", site.port);
    let mut page = TcpStream::connect(&host).unwrap();
    write!(page, "GET /{}/events?id=home HTTP/1.1\r\nHost: {host}\r\n\r\n", site.token).unwrap();
    let mut events = BufReader::new(page);
    assert_eq!(next(&mut events), "0");
    std::thread::sleep(Duration::from_millis(500));
    assert!(get(&site.url(None)).starts_with("HTTP/1.1 200 "), "a page is open");
    drop(events);
    // The server finds the page gone when it next writes to it.
    let left = Instant::now();
    while TcpStream::connect(&host).is_ok() {
        assert!(left.elapsed() < Duration::from_secs(20), "still running");
        if let Some(preview) = state.preview.as_ref() {
            preview.changed();
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}
