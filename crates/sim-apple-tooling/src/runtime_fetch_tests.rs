use super::*;
use crate::fake_http::{Server, Slow};

fn never() -> bool {
    false
}

fn dir(tag: &str) -> sim_core::scratch::Scratch {
    sim_core::scratch::Scratch::new(&format!("simee-fetch-{tag}"))
}

#[test]
fn sources_parse_and_say_what_they_use() {
    assert_eq!(Source::parse("auto"), Ok(Source::Auto));
    assert!(Source::parse("curl").is_err());
    assert!(Source::Auto.uses_cache() && Source::Auto.uses_catalog() && Source::Auto.uses_xcodebuild());
    assert!(!Source::Catalog.uses_xcodebuild() && !Source::Catalog.uses_cache());
    assert!(Source::Cache.uses_cache() && !Source::Cache.uses_catalog());
}

#[test]
fn a_cache_is_a_directory_or_an_https_mirror() {
    // Absolute on every host: `/mnt/rt` has no drive on Windows.
    let abs = std::env::temp_dir().join("rt");
    assert_eq!(Cache::parse(&abs.display().to_string()), Ok(Cache::Dir(abs)));
    assert_eq!(Cache::parse("https://mirror.example/rt/"), Ok(Cache::Url { base: "https://mirror.example/rt".into(), query: None }));
    assert!(Cache::parse("http://mirror.example/rt").is_err());
    assert!(Cache::parse("  ").is_err());
    assert!(Cache::parse("rtcache").expect_err("relative").contains("absolute"));
}

#[test]
fn a_mirrors_query_is_kept_for_requests_and_never_echoed() {
    let c = Cache::parse("https://mirror.example/rt/?token=s3cret").expect("cache");
    assert_eq!(c.describe(), "https://mirror.example/rt");
    assert_eq!(c.url_of("ios-22G86/manifest.json").as_deref(), Some("https://mirror.example/rt/ios-22G86/manifest.json?token=s3cret"));
    assert_eq!(Cache::parse("https://m.example/rt").expect("cache").url_of("a").as_deref(), Some("https://m.example/rt/a"));
    assert!(Cache::parse("https://m.example/rt#frag").is_err());
    assert!(!format!("{c:?}").contains("s3cret"));
}

#[test]
fn a_failed_fetch_does_not_echo_the_query() {
    let srv = Server::start(Vec::new());
    let d = dir("redact");
    let err = Curl::default().get(&srv.url("/nope?token=s3cret"), &d.join("x.part"), 10, &never, &|_| {}).expect_err("404");
    assert!(!err.contains("s3cret"), "{err}");
    for bad in ["https://m.example/a b?token=s3cret", "https://user:s3cret@m.example/x", "ftp://m.example/x?token=s3cret"] {
        let err = url_allowed(bad).expect_err("refused");
        assert!(err.contains("m.example") && !err.contains("s3cret"), "{err}");
    }
    let err = Cache::parse("m.example/rt?token=s3cret").expect_err("relative");
    assert!(!err.contains("s3cret"), "{err}");
    let said = "curl: (3) bad https://m.example/x?token=s3cret or token=s3cret";
    assert_eq!(said_of(said, "https://m.example/x?token=s3cret"), "curl: (3) bad https://m.example/x or ...");
}

#[test]
fn a_mirrors_redirect_is_followed_only_to_https() {
    let srv = Server::start(vec![("/b".into(), b"body".to_vec())]);
    srv.answer("/a", 302, &[("Location", &srv.url("/b"))], "");
    let d = dir("redirect");
    Curl::default().get(&srv.url("/a"), &d.join("a.part"), 10, &never, &|_| {}).expect_err("plain http");
    assert_eq!(srv.requests(), ["/a"]);
}

#[test]
fn curls_settings_are_quoted_by_its_rules() {
    assert_eq!(setting("url", r#"https://m.example/a"b\c"#), Ok("url = \"https://m.example/a\\\"b\\\\c\"\n".into()));
    for bad in ["a\nb", "a\rb", "a\0b", "a\tb"] {
        assert!(setting("header", bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_mirror_and_a_fake_are_read_through_get_from() {
    let srv = Server::start(vec![("/rt/ios-1/manifest.json".into(), b"{}".to_vec())]);
    let d = dir("from");
    let cache = Cache::parse(&format!("{}/rt?token=t", srv.base)).expect("cache");
    assert_eq!(fetch_text_from(&Curl::default(), &cache, "ios-1/manifest.json", &d.join("t"), 100, &never), Ok("{}".to_owned()));
    assert_eq!(srv.requests(), ["/rt/ios-1/manifest.json?token=t"]);
    struct Plain;
    impl Fetch for Plain {
        fn get(&self, url: &str, _: &Path, _: u64, _: &dyn Fn() -> bool, _: &dyn Fn(u64)) -> Result<(), String> {
            Err(url.to_owned())
        }
    }
    assert_eq!(Plain.get_from(&cache, "a", &d.join("t"), 1, &never, &|_| {}), Err(srv.url("/rt/a?token=t")));
    let bucket = Cache::parse_with("s3://farm-cache/rt", &|_| None).expect("bucket");
    assert!(Plain.get_from(&bucket, "a", &d.join("t"), 1, &never, &|_| {}).expect_err("no signer").contains("s3://farm-cache/rt"));
}

#[test]
fn urls_must_be_https_or_this_host() {
    assert!(url_allowed("https://devimages-cdn.apple.com/x.dmg").is_ok());
    assert!(url_allowed("http://127.0.0.1:8080/x.dmg").is_ok());
    for bad in ["http://example.com/x", "ftp://a/b", "https://user:pw@a.com/x", "https:///x", "https://a.com/a b", "file:///etc/passwd"] {
        assert!(url_allowed(bad).is_err(), "{bad}");
    }
}

#[test]
fn names_that_leave_the_destination_are_refused() {
    assert_eq!(safe_name("iphonesimulator_18.6_22G86.dmg"), Ok("iphonesimulator_18.6_22G86.dmg"));
    for bad in ["", ".", "..", "../x.dmg", "a/b.dmg", "a\\b.dmg", ".hidden.dmg", "a b.dmg", "x\0.dmg", "%2e%2e.dmg"] {
        assert!(safe_name(bad).is_err(), "{bad:?}");
    }
    assert_eq!(image_name("https://h/a/b/ios.dmg?x=1"), Ok("ios.dmg".to_owned()));
    assert!(image_name("https://h/a/ios.pkg").is_err());
    assert!(image_name("https://h/a/..").is_err());
}

#[test]
fn an_entry_manifest_names_the_runtime_and_a_safe_image() {
    let e = Entry { name: "ios.dmg".into(), bytes: 10, sha256: "a".repeat(64) };
    let text = entry_manifest("ios", "22G86", &e);
    assert_eq!(parse_entry(&text, "ios", "22G86"), Ok(e.clone()));
    assert!(parse_entry(&text, "ios", "22G87").is_err(), "another build");
    assert!(parse_entry(&text, "tvos", "22G86").is_err(), "another OS");
    let evil = text.replace("ios.dmg", "../ios.dmg");
    assert!(parse_entry(&evil, "ios", "22G86").is_err());
    let no_sha = text.replace(&"a".repeat(64), "short");
    assert!(parse_entry(&no_sha, "ios", "22G86").is_err());
    let huge = text.replace("\"bytes\":10", &format!("\"bytes\":{}", MAX_IMAGE_BYTES + 1));
    assert!(parse_entry(&huge, "ios", "22G86").is_err());
}

#[test]
fn verify_checks_size_before_digest() {
    let d = dir("verify");
    let f = d.join("x.dmg");
    std::fs::write(&f, b"hello").expect("write");
    let sha = hash_file(&f, &never).expect("hash").1;
    assert_eq!(sha, "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824");
    assert_eq!(verify(&f, 5, Some(&sha), &never), Ok(sha.clone()));
    assert_eq!(verify(&f, 5, None, &never), Ok(sha));
    assert!(verify(&f, 6, None, &never).expect_err("an error").contains("5 bytes, not the 6"));
    assert!(verify(&f, 5, Some(&"0".repeat(64)), &never).expect_err("an error").contains("SHA-256"));
    assert_eq!(hash_file(&f, &|| true), Err("canceled".into()));
}

#[test]
fn store_writes_the_image_then_the_manifest_and_is_idempotent() {
    let d = dir("store");
    let img = d.join("src.dmg");
    std::fs::write(&img, b"image bytes").expect("write");
    let (bytes, sha256) = hash_file(&img, &never).expect("hash");
    let e = Entry { name: "ios.dmg".into(), bytes, sha256 };
    let cache = d.join("cache");
    store(&cache, "ios", "22G86", &img, &e).expect("store");
    let at = cache.join("ios-22G86");
    let text = read_bounded(&at.join(ENTRY_MANIFEST), MAX_MANIFEST_BYTES).expect("manifest");
    assert_eq!(parse_entry(&text, "ios", "22G86"), Ok(e.clone()));
    assert_eq!(std::fs::read(at.join("ios.dmg")).expect("image"), b"image bytes");
    store(&cache, "ios", "22G86", &img, &e).expect("again");
    assert!(std::fs::read_dir(&at).expect("dir").flatten().all(|f| !f.file_name().to_string_lossy().contains("part")));
    let evil = Entry { name: "../escape.dmg".into(), ..e };
    assert!(store(&cache, "ios", "22G87", &img, &evil).is_err());
    assert!(!cache.join("escape.dmg").exists());
}

#[test]
fn curl_downloads_from_a_local_server_and_bounds_the_size() {
    let body = vec![7u8; 200_000];
    let srv = Server::start(vec![("/big.dmg".into(), body.clone())]);
    let d = dir("curl");
    let curl = Curl::default();
    let dest = d.join("big.part");
    curl.get(&srv.url("/big.dmg"), &dest, 200_000, &never, &|_| {}).expect("get");
    assert_eq!(std::fs::read(&dest).expect("read"), body);
    // A limit under the file's size refuses it and leaves nothing.
    let small = d.join("small.part");
    let err = curl.get(&srv.url("/big.dmg"), &small, 1000, &never, &|_| {}).expect_err("an error");
    assert!(!err.is_empty());
    assert!(!small.exists() || std::fs::metadata(&small).expect("meta").len() <= 1000);
    // A missing file is an error, not an empty download.
    assert!(curl.get(&srv.url("/nope"), &d.join("n.part"), 10, &never, &|_| {}).is_err());
    // Plain http to another host is refused before curl runs.
    assert!(curl.get("http://example.com/x", &d.join("e.part"), 10, &never, &|_| {}).is_err());
}

#[test]
fn curl_resumes_a_partial_file() {
    let body: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let srv = Server::start(vec![("/r.dmg".into(), body.clone())]);
    let d = dir("resume");
    let dest = d.join("r.part");
    std::fs::write(&dest, &body[..40_000]).expect("partial");
    Curl::default().get(&srv.url("/r.dmg"), &dest, 100_000, &never, &|_| {}).expect("resume");
    assert_eq!(std::fs::read(&dest).expect("read"), body);
}

#[test]
fn a_stalled_transfer_is_tried_again_and_resumed() {
    let body: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let srv = Server::start(vec![("/r.dmg".into(), body.clone())]);
    srv.slow("/r.dmg", Slow::StopsAfter(500));
    let d = dir("stalled");
    let dest = d.join("r.part");
    let curl = Curl { stall_secs: 3, longest_wait: Duration::ZERO, ..Curl::default() };
    curl.get(&srv.url("/r.dmg"), &dest, 100_000, &never, &|_| {}).expect("the second try");
    assert_eq!(std::fs::read(&dest).expect("read"), body);
    assert_eq!(srv.seen()[1].header("range"), Some("bytes=500-"));
}

/// It takes longer than the stall's time, and never stops.
#[test]
fn a_slow_transfer_that_moves_is_not_ended() {
    let body = vec![7u8; 24_000];
    let srv = Server::start(vec![("/s.dmg".into(), body.clone())]);
    srv.slow("/s.dmg", Slow::Trickles { piece: 2000, every: Duration::from_millis(300) });
    let d = dir("trickle");
    let dest = d.join("s.part");
    let curl = Curl { stall_secs: 3, longest_wait: Duration::ZERO, ..Curl::default() };
    curl.get(&srv.url("/s.dmg"), &dest, 24_000, &never, &|_| {}).expect("slow, but whole");
    assert_eq!(std::fs::read(&dest).expect("read"), body);
    assert_eq!(srv.requests().len(), 1);
}

#[test]
fn a_try_that_brought_enough_has_the_retries_counted_anew() {
    let body: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let d = dir("anew");
    // Six breaks, 10,000 bytes apart: more than three retries.
    for (enough, tries) in [(10_000, 7), (10_001, 4)] {
        let srv = Server::start(vec![("/r.dmg".into(), body.clone())]);
        for _ in 0..6 {
            srv.cut("/r.dmg", 10_000);
        }
        let dest = d.join(format!("{enough}.part"));
        let curl = Curl { longest_wait: Duration::ZERO, progress_bytes: enough, ..Curl::default() };
        let got = curl.get(&srv.url("/r.dmg"), &dest, 100_000, &never, &|_| {});
        assert_eq!((got.is_ok(), srv.requests().len()), (tries == 7, tries), "{enough}: {got:?}");
        assert_eq!(std::fs::read(&dest).expect("read"), if tries == 7 { &body[..] } else { &body[..40_000] });
    }
}

#[test]
fn a_dropped_connection_is_tried_again_and_resumed() {
    let body: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let srv = Server::start(vec![("/r.dmg".into(), body.clone())]);
    srv.cut("/r.dmg", 40_000);
    let d = dir("dropped");
    let dest = d.join("r.part");
    Curl::default().get(&srv.url("/r.dmg"), &dest, 100_000, &never, &|_| {}).expect("the second try");
    assert_eq!(std::fs::read(&dest).expect("read"), body);
    assert_eq!(srv.requests().len(), 2);
    // What no other try changes is asked for once.
    Curl::default().get(&srv.url("/nope"), &d.join("n.part"), 10, &never, &|_| {}).expect_err("404");
    assert_eq!(srv.requests().len(), 3);
}

#[test]
fn a_server_that_ignores_ranges_is_read_from_the_start_once() {
    let body: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let d = dir("no-ranges");
    // Broken off once, and again after the new start.
    for (cuts, whole) in [(&[40_000][..], true), (&[40_000, 100_000, 50_000][..], false)] {
        let srv = Server::start(vec![("/r.dmg".into(), body.clone())]);
        srv.no_ranges();
        for cut in cuts {
            srv.cut("/r.dmg", *cut);
        }
        let dest = d.join(format!("{whole}.part"));
        let curl = Curl { longest_wait: Duration::ZERO, ..Curl::default() };
        let got = curl.get(&srv.url("/r.dmg"), &dest, 100_000, &never, &|_| {});
        assert_eq!(got.is_ok(), whole, "{got:?}");
        assert_eq!(std::fs::read(&dest).expect("read"), if whole { &body[..] } else { &body[..50_000] });
        let ranges: Vec<_> = srv.seen().iter().map(|s| s.header("range").map(str::to_owned)).collect();
        let want = [None, Some("bytes=40000-".to_owned()), None, Some("bytes=50000-".to_owned())];
        assert_eq!(ranges, want[..if whole { 3 } else { 4 }]);
    }
}

/// The curl of macOS 27.3.1 with `--retry` exits 0 after a failed download (#5645).
#[cfg(unix)]
#[test]
fn a_curl_that_only_says_it_is_done_is_an_error() {
    let d = dir("lying");
    let args = d.join("args");
    let curl = Curl { program: d.join("curl"), ..Curl::default() };
    sim_core::script::write_script(&curl.program, &format!("echo \"$@\" >> '{0}'\ncat >> '{0}'\nexit 0\n", args.display()));
    let err = curl.get("https://x/r.dmg?part=1", &d.join("r.part"), 10, &never, &|_| {}).expect_err("nothing was saved");
    assert!(err.contains("saved nothing") && !err.contains("part=1"), "{err}");
    let args = std::fs::read_to_string(&args).expect("args");
    let (line, input) = args.split_once('\n').expect("a line and the input");
    assert!(!line.contains("-q ") && !line.contains("--retry") && !line.contains("https://"), "{line}");
    assert_eq!(input, "url = \"https://x/r.dmg?part=1\"\n");
}

#[test]
fn fetch_text_reads_a_bounded_document() {
    let srv = Server::start(vec![("/m.json".into(), b"{\"a\":1}".to_vec())]);
    let d = dir("text");
    let curl = Curl::default();
    assert_eq!(fetch_text(&curl, &srv.url("/m.json"), &d.join("t"), 100, &never), Ok("{\"a\":1}".to_owned()));
    assert!(fetch_text(&curl, &srv.url("/m.json"), &d.join("t"), 3, &never).is_err());
    assert!(!d.join("t").exists());
}

#[test]
fn temp_names_differ_across_hosts_with_the_same_pid_and_counter() {
    let p = Path::new("/cache/ios-22G86/ios.dmg");
    assert_ne!(sibling_name(p, "part", 4242, 1, 0), sibling_name(p, "part", 4242, 2, 0), "another host's nonce");
    assert_ne!(sibling_name(p, "part", 4242, 1, 0), sibling_name(p, "part", 4242, 1, 1), "the counter");
    assert_eq!(sibling_name(p, "part", 7, 255, 3).file_name().and_then(|n| n.to_str()), Some("ios.dmg.7-00000000000000ff-3.part"));
    assert_ne!(unique_sibling(p, "part"), unique_sibling(p, "part"));
}
