use super::*;
use crate::fake_http::Server;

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
    assert_eq!(redact("https://m.example/x?token=s3cret#f"), "https://m.example/x");
}

#[test]
fn a_failed_fetch_does_not_echo_the_query() {
    let srv = Server::start(Vec::new());
    let d = dir("redact");
    let err = Curl::default().get(&srv.url("/nope?token=s3cret"), &d.join("x.part"), 10, &never, &|_| {}).expect_err("404");
    assert!(!err.contains("s3cret"), "{err}");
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

/// The curl of macOS 27.3.1 with `--retry` exits 0 after a failed download (#5645).
#[cfg(unix)]
#[test]
fn a_curl_that_only_says_it_is_done_is_an_error() {
    let d = dir("lying");
    let args = d.join("args");
    let curl = Curl { program: d.join("curl") };
    sim_core::script::write_script(&curl.program, &format!("echo \"$@\" >> '{}'\nexit 0\n", args.display()));
    let err = curl.get("https://x/r.dmg?token=s3cret", &d.join("r.part"), 10, &never, &|_| {}).expect_err("nothing was saved");
    assert!(err.contains("saved nothing") && !err.contains("s3cret"), "{err}");
    let args = std::fs::read_to_string(&args).expect("args");
    assert!(!args.contains("--retry"), "{args}");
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
