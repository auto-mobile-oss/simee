use super::*;
use std::ffi::OsString;

fn vars(set: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
    move |k| set.iter().find(|(n, _)| *n == k).map(|(_, v)| OsString::from(v))
}

fn parse_bare(text: &str) -> Result<Cache, String> {
    Cache::parse_with(text, &|_| None)
}

fn bucket(name: &str, prefix: &str) -> Cache {
    Cache::S3 { bucket: name.into(), prefix: prefix.into(), endpoint: None, region: None }
}

#[test]
fn a_location_is_a_bucket_and_a_prefix() {
    assert_eq!(parse_bare("s3://farm-cache/rt/ios/"), Ok(bucket("farm-cache", "rt/ios")));
    assert_eq!(parse_bare(" s3://farm-cache "), Ok(bucket("farm-cache", "")));
    assert_eq!(bucket("farm-cache", "rt").describe(), "s3://farm-cache/rt");
    assert_eq!(bucket("farm-cache", "").describe(), "s3://farm-cache");
    assert_eq!(bucket("farm-cache", "rt").url_of("a"), None);
    let v = vars(&[("AWS_REGION", "eu-west-1"), (ENDPOINT_ENV, "https://Store.example:443/")]);
    let want = Cache::S3 {
        bucket: "abc".into(),
        prefix: "p+1=x".into(),
        endpoint: Some("https://store.example".into()),
        region: Some("eu-west-1".into()),
    };
    assert_eq!(Cache::parse_with("s3://abc/p+1=x", &v), Ok(want));
}

#[test]
fn a_bad_location_is_refused_and_shown_without_its_query() {
    for bad in [
        "s3://",
        "s3://ab",
        "s3://Farm",
        "s3://-farm",
        "s3://farm-",
        "s3://fa..rm",
        "s3://192.168.1.1",
        "s3://fa_rm",
        "s3://farm--x-s3",
        "s3://farm/a//b",
        "s3://farm//a",
        "s3://farm/./b",
        "s3://farm/../b",
        "s3://farm/a b",
        "s3://farm/a%2fb",
        "s3://farm/a?token=s3cret",
        "s3://farm/a#s3cret",
        "s3://id:s3cret@farm/a",
        "s3://id:s3/s3cret@farm/a",
    ] {
        let err = parse_bare(bad).expect_err(bad);
        assert!(!err.contains("s3cret"), "{err}");
    }
    assert!(parse_bare(&format!("s3://{}", "a".repeat(64))).is_err());
    assert!(parse_bare(&format!("s3://farm/{}", "a".repeat(MAX_KEY + 1))).is_err());
    assert!(Cache::parse_with("s3://farm", &vars(&[("AWS_REGION", "a/b")])).is_err());
}

#[test]
fn an_endpoint_is_https_or_this_host() {
    for (text, want) in [
        ("https://store.example", "https://store.example"),
        ("https://STORE.example:9000/", "https://store.example:9000"),
        ("http://127.0.0.1:9000", "http://127.0.0.1:9000"),
        ("http://localhost:80", "http://localhost"),
        ("http://[::1]:9000", "http://[::1]:9000"),
        ("https://[2001:DB8:0::1]", "https://[2001:db8::1]"),
        ("https://10.0.0.7", "https://10.0.0.7"),
    ] {
        assert_eq!(endpoint(text).as_deref(), Ok(want), "{text}");
    }
    for bad in [
        "store.example",
        "http://store.example",
        "https://",
        "https://store.example/path",
        "https://store.example?x=s3cret",
        "https://id:s3cret@store.example",
        "https://store.example:0",
        "https://store.example:70000",
        "https://store.example:",
        "https://store..example",
        "https://store.example.",
        "https://169.254.169.254",
        "https://[fe80::1]",
        "https://[::ffff:169.254.169.254]",
        "https://[::169.254.169.254]",
        "https://[fd00:ec2::254]",
        "https://[fe80::1%25en0]",
        "https://0xa9fea9fe",
        "https://2852039166",
        "https://169.254.43518",
        "https://0251.0376.0251.0376",
    ] {
        let err = endpoint(bad).expect_err(bad);
        assert!(err.contains(ENDPOINT_ENV) && !err.contains("s3cret"), "{err}");
    }
}

#[test]
fn an_objects_address() {
    let url = |bucket, endpoint, region| Object::new(bucket, endpoint, region, "rt/ios-1/a+b=c.dmg").url();
    assert_eq!(url("farm", None, "eu-west-1"), "https://farm.s3.eu-west-1.amazonaws.com/rt/ios-1/a%2Bb%3Dc.dmg");
    assert_eq!(url("fa.rm", None, "eu-west-1"), "https://s3.eu-west-1.amazonaws.com/fa.rm/rt/ios-1/a%2Bb%3Dc.dmg");
    assert_eq!(url("farm", None, "cn-north-1"), "https://farm.s3.cn-north-1.amazonaws.com.cn/rt/ios-1/a%2Bb%3Dc.dmg");
    assert_eq!(url("farm", Some("http://127.0.0.1:9"), "x"), "http://127.0.0.1:9/farm/rt/ios-1/a%2Bb%3Dc.dmg");
}

#[test]
fn only_known_error_codes_are_repeated() {
    assert_eq!(error_code("<Error><Code>AccessDenied</Code><Message>m</Message></Error>"), Some("AccessDenied"));
    for other in ["<Code>s3cret</Code>", "<Code>AccessDenied", "", "<Code></Code>"] {
        assert_eq!(error_code(other), None, "{other}");
    }
    let said = refusal("s3://farm/a", 403, Some("AccessDenied"));
    assert!(said.contains("isn't there, or these credentials may not read it") && said.ends_with("(HTTP 403, AccessDenied)"), "{said}");
}

/// A listing with these keys and sizes, and the token of the page after it.
fn listing(objects: &[(&str, &str)], next: Option<&str>) -> String {
    let objects: String =
        objects.iter().map(|(k, size)| format!("<Contents><Key>{k}</Key><ETag>e</ETag><Size>{size}</Size></Contents>")).collect();
    let next = next.map_or_else(
        || "<IsTruncated>false</IsTruncated>".to_owned(),
        |t| format!("<IsTruncated>true</IsTruncated><NextContinuationToken>{t}</NextContinuationToken>"),
    );
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>farm</Name>{objects}{next}</ListBucketResult>"
    )
}

#[test]
fn a_listings_query_has_its_parameters_encoded_and_in_order() {
    assert_eq!(list_query("x/27+2/", None), "delimiter=%2F&list-type=2&max-keys=1000&prefix=x%2F27%2B2%2F");
    assert_eq!(list_query("", Some("a/b=")), "continuation-token=a%2Fb%3D&delimiter=%2F&list-type=2&max-keys=1000&prefix=");
}

#[test]
fn a_page_has_the_names_directly_under_the_prefix() {
    let keys = [("x/Xcode_27.2.xip", "7"), ("x/", "0"), ("x/old/Xcode_26.xip", "1"), ("y/Xcode_27.2.xip", "2"), ("x/a&amp;b", "3")];
    let named = |name: &str, bytes| Listed { name: name.into(), bytes };
    let got = page(&listing(&keys, Some("t0/ken==")), "x/");
    assert_eq!(got, Ok(Page { objects: vec![named("Xcode_27.2.xip", 7), named("a&b", 3)], next: Some("t0/ken==".into()) }));
    assert_eq!(page(&listing(&[], None), "x/"), Ok(Page { objects: Vec::new(), next: None }));
    for bad in [
        "",
        "<html><body>s3cret</body></html>",
        "<ListBucketResult><Contents><Key>x/a</Key></Contents></ListBucketResult>",
        "<ListBucketResult><Contents><Key>x/a</Key><Size>-1</Size></Contents></ListBucketResult>",
        "<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>",
    ] {
        assert_eq!(page(bad, "x/"), Err("the store's answer isn't a listing"), "{bad}");
    }
}

/// Against the local server, with the system's curl.
mod over_http {
    use super::super::*;
    use super::{listing, vars};
    use crate::fake_http::{Seen, Server};
    use crate::runtime_fetch::aws_credentials::Credentials;
    use std::cell::Cell;
    use std::ffi::OsString;
    use std::time::{Duration, UNIX_EPOCH};

    const PATH: &str = "/farm/rt/ios-1/a%2Bb.dmg";
    const REL: &str = "ios-1/a+b.dmg";
    /// 2013-05-24T00:00:00Z.
    const START: u64 = 1_369_353_600;

    fn never() -> bool {
        false
    }

    fn dir(tag: &str) -> sim_core::scratch::Scratch {
        sim_core::scratch::Scratch::new(&format!("simee-s3-{tag}"))
    }

    fn body() -> Vec<u8> {
        (0..100_000u32).map(|i| (i % 251) as u8).collect()
    }

    fn cache(srv: &Server) -> Cache {
        Cache::S3 { bucket: "farm".into(), prefix: "rt".into(), endpoint: Some(srv.base.clone()), region: Some("eu-west-1".into()) }
    }

    /// Fetches [`REL`] with the environment `var`; the clock moves a second for each signature.
    fn fetch(srv: &Server, dest: &Path, max: u64, var: Var<'_>) -> Result<(), String> {
        fetch_with(&Curl::default(), srv, dest, max, var)
    }

    fn fetch_with(curl: &Curl, srv: &Server, dest: &Path, max: u64, var: Var<'_>) -> Result<(), String> {
        let ticks = Cell::new(START);
        let now = || UNIX_EPOCH + Duration::from_secs(ticks.replace(ticks.get() + 1));
        let source = Source { var, program: std::env::temp_dir().join("simee-no-such-dir/aws"), limit: Duration::from_secs(20) };
        S3Fetch { curl, source, now: &now }.get(&cache(srv), REL, dest, max, &never, &|_| {})
    }

    const FIXED: &[(&str, &str)] = &[("AWS_ACCESS_KEY_ID", "ID"), ("AWS_SECRET_ACCESS_KEY", "s3cret"), ("AWS_SESSION_TOKEN", "t0ken")];

    /// Whether `seen` is signed by `credentials` at `at`, over the host curl sent.
    fn signed(seen: &Seen, credentials: &Credentials, at: u64) {
        let host = seen.header("host").expect("a host");
        let (path, query) = seen.path.split_once('?').unwrap_or((&seen.path, ""));
        for line in sigv4::s3_get(credentials, host, path, query, "eu-west-1", UNIX_EPOCH + Duration::from_secs(at)) {
            let (name, value) = line.split_once(": ").expect("a header");
            assert_eq!(seen.header(name), Some(value), "{name}");
        }
    }

    fn denied(code: &str) -> String {
        format!("<?xml version=\"1.0\"?><Error><Code>{code}</Code><Message>s3cret</Message></Error>")
    }

    #[test]
    fn an_object_is_fetched_with_a_signed_request() {
        let srv = Server::start(vec![(PATH.into(), body())]);
        let d = dir("get");
        fetch(&srv, &d.join("a"), 100_000, &vars(FIXED)).expect("get");
        assert_eq!(std::fs::read(d.join("a")).expect("read"), body());
        let seen = srv.seen();
        assert_eq!(srv.requests(), [PATH]);
        assert_eq!(seen[0].header("range"), None);
        signed(&seen[0], &Credentials::new("ID", "s3cret", Some("t0ken")).expect("credentials"), START);
    }

    /// Lists what is under `rt/` with the environment [`FIXED`]; the clock as in [`fetch`].
    fn list(srv: &Server, scratch: &Path) -> Result<Option<Vec<Listed>>, String> {
        let ticks = Cell::new(START);
        let now = || UNIX_EPOCH + Duration::from_secs(ticks.replace(ticks.get() + 1));
        let source =
            Source { var: &vars(FIXED), program: std::env::temp_dir().join("simee-no-such-dir/aws"), limit: Duration::from_secs(20) };
        S3Fetch { curl: &Curl::default(), source, now: &now }.list(&cache(srv), scratch, &never)
    }

    fn asks(from: Option<&str>) -> String {
        format!("/farm/?{}", list_query("rt/", from))
    }

    #[test]
    fn a_list_is_read_page_by_page_with_a_signature_each() {
        let srv = Server::start(Vec::new());
        srv.answer(&asks(None), 200, &[], &listing(&[("rt/a.xip", "5"), ("rt/ios-1/m.json", "1")], Some("t0/ken+=")));
        srv.answer(&asks(Some("t0/ken+=")), 200, &[], &listing(&[("rt/b.xip", "6")], None));
        let d = dir("list");
        let got = list(&srv, &d.join("page")).expect("a list").expect("allowed");
        assert_eq!(got.iter().map(|l| (l.name.as_str(), l.bytes)).collect::<Vec<_>>(), [("a.xip", 5), ("b.xip", 6)]);
        assert!(!d.join("page").exists());
        let (seen, credentials) = (srv.seen(), Credentials::new("ID", "s3cret", Some("t0ken")).expect("credentials"));
        assert_eq!(srv.requests(), [asks(None), asks(Some("t0/ken+="))]);
        signed(&seen[0], &credentials, START);
        signed(&seen[1], &credentials, START + 1);
    }

    #[test]
    fn a_list_that_is_denied_is_told_from_one_that_fails() {
        let d = dir("no-list");
        let srv = Server::start(Vec::new());
        srv.answer(&asks(None), 403, &[], &denied("AccessDenied"));
        assert_eq!(list(&srv, &d.join("page")), Ok(None));
        for (status, body, says) in [
            (403, denied("SignatureDoesNotMatch"), "SignatureDoesNotMatch"),
            (404, denied("NoSuchBucket"), "there is no such bucket"),
            (200, "<html>s3cret</html>".to_owned(), "isn't a listing"),
        ] {
            srv.answer(&asks(None), status, &[], &body);
            let e = list(&srv, &d.join("page")).expect_err("no list");
            assert!(e.contains(says) && e.contains("s3://farm/rt/") && !e.contains("s3cret"), "{e}");
            assert!(!d.join("page").exists());
        }
    }

    #[test]
    fn a_cut_transfer_is_resumed_with_a_new_signature() {
        let srv = Server::start(vec![(PATH.into(), body())]);
        srv.cut(PATH, 40_000);
        let d = dir("cut");
        fetch(&srv, &d.join("a"), 100_000, &vars(FIXED)).expect("the second try");
        assert_eq!(std::fs::read(d.join("a")).expect("read"), body());
        let seen = srv.seen();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].header("range"), Some("bytes=40000-"));
        let credentials = Credentials::new("ID", "s3cret", Some("t0ken")).expect("credentials");
        signed(&seen[0], &credentials, START);
        signed(&seen[1], &credentials, START + 1);
    }

    #[test]
    fn a_try_that_brought_enough_has_the_retries_counted_anew() {
        let d = dir("anew");
        for (enough, tries) in [(10_000, 7), (10_001, 4)] {
            let srv = Server::start(vec![(PATH.into(), body())]);
            for _ in 0..6 {
                srv.cut(PATH, 10_000);
            }
            let curl = Curl { longest_wait: Duration::ZERO, progress_bytes: enough, ..Curl::default() };
            let got = fetch_with(&curl, &srv, &d.join(format!("{enough}")), 100_000, &vars(FIXED));
            assert_eq!((got.is_ok(), srv.requests().len()), (tries == 7, tries), "{enough}: {got:?}");
        }
    }

    #[test]
    fn a_whole_file_is_not_asked_for_again() {
        let srv = Server::start(vec![(PATH.into(), body())]);
        let d = dir("whole");
        std::fs::write(d.join("a"), body()).expect("write");
        fetch(&srv, &d.join("a"), 100_000, &vars(&[])).expect("nothing to do");
        assert!(srv.requests().is_empty());
    }

    #[test]
    fn a_refusal_is_reported_once_and_leaves_no_file() {
        let srv = Server::start(vec![(PATH.into(), body())]);
        let d = dir("denied");
        for (status, code, says) in [
            (403, "AccessDenied", "may not read it (HTTP 403, AccessDenied)"),
            (403, "s3cret", "may not read it (HTTP 403)"),
            (403, "RequestTimeTooSkewed", "this host's clock"),
            (404, "NoSuchKey", "isn't there (HTTP 404, NoSuchKey)"),
            (400, "AuthorizationHeaderMalformed", "check the region"),
        ] {
            srv.answer(PATH, status, &[], &denied(code));
            let before = srv.requests().len();
            // A limit under the size of the refusal's body: the refusal is still what is reported.
            let err = fetch(&srv, &d.join("a"), 10, &vars(FIXED)).expect_err("refused");
            assert!(err.contains(says) && err.contains("s3://farm/rt/ios-1/a+b.dmg"), "{err}");
            for hidden in ["s3cret", "t0ken", "Signature"] {
                assert!(!err.contains(hidden), "{err}");
            }
            assert!(!d.join("a").exists());
            assert_eq!(srv.requests().len(), before + 1, "the same credentials aren't tried again");
        }
    }

    #[test]
    fn a_refused_resume_keeps_the_part() {
        let srv = Server::start(vec![(PATH.into(), body())]);
        let d = dir("part");
        std::fs::write(d.join("a"), &body()[..40_000]).expect("write");
        srv.answer(PATH, 403, &[], &denied("AccessDenied"));
        let err = fetch(&srv, &d.join("a"), 100_000, &vars(FIXED)).expect_err("refused");
        assert!(err.contains("HTTP 403"), "{err}");
        assert_eq!(std::fs::read(d.join("a")).expect("read"), &body()[..40_000]);
        srv.answer(PATH, 416, &[], &denied("InvalidRange"));
        let err = fetch(&srv, &d.join("a"), 100_000, &vars(FIXED)).expect_err("refused");
        assert!(err.contains("HTTP 416") && !d.join("a").exists(), "{err}");
    }

    #[test]
    fn a_redirect_is_not_followed() {
        let srv = Server::start(vec![("/other".into(), b"other".to_vec())]);
        srv.answer(PATH, 307, &[("Location", &srv.url("/other"))], &denied("TemporaryRedirect"));
        let d = dir("redirect");
        let err = fetch(&srv, &d.join("a"), 100, &vars(FIXED)).expect_err("a redirect");
        assert!(err.contains("doesn't follow") && err.contains("AWS_REGION"), "{err}");
        assert_eq!(srv.requests(), [PATH]);
        assert!(!d.join("a").exists());
    }

    #[test]
    fn only_200_and_206_are_an_object() {
        let srv = Server::start(Vec::new());
        srv.answer(PATH, 203, &[], "not it");
        let d = dir("status");
        let err = fetch(&srv, &d.join("a"), 100, &vars(FIXED)).expect_err("203");
        assert!(err.contains("HTTP 203") && !d.join("a").exists(), "{err}");
    }

    #[test]
    fn a_busy_store_is_tried_again() {
        let srv = Server::start(vec![(PATH.into(), body())]);
        srv.answer(PATH, 503, &[], &denied("SlowDown"));
        let d = dir("busy");
        fetch(&srv, &d.join("a"), 100_000, &vars(FIXED)).expect("the second try");
        assert_eq!(std::fs::read(d.join("a")).expect("read"), body());
        assert_eq!(srv.requests().len(), 2);
    }

    #[test]
    fn a_larger_object_is_refused() {
        let srv = Server::start(vec![(PATH.into(), body())]);
        let d = dir("large");
        // Under curl's limit for a refusal's body, and over it.
        for size in [2_000, 100_000] {
            srv.set(PATH, body()[..size].to_vec());
            fetch(&srv, &d.join("a"), 1000, &vars(FIXED)).expect_err("too large");
            assert!(std::fs::metadata(d.join("a")).map_or(0, |m| m.len()) <= 1000);
        }
    }

    #[test]
    fn without_credentials_nothing_is_asked() {
        let srv = Server::start(vec![(PATH.into(), body())]);
        let err = fetch(&srv, &dir("none").join("a"), 100_000, &vars(&[])).expect_err("no credentials");
        assert!(err.contains("AWS_ACCESS_KEY_ID"), "{err}");
        assert!(srv.requests().is_empty());
    }

    #[test]
    fn refused_credentials_are_refreshed_once() {
        let srv = Server::start(vec![(PATH.into(), body())]);
        let d = dir("refresh");
        // Each time the credentials are asked for they are new ones.
        let asked = Cell::new(0u32);
        let var = |key: &str| match key {
            "AWS_ACCESS_KEY_ID" => {
                asked.set(asked.get() + 1);
                Some(format!("ID{}", asked.get()).into())
            }
            "AWS_SECRET_ACCESS_KEY" => Some("s3cret".into()),
            _ => None,
        };
        srv.answer(PATH, 403, &[], &denied("ExpiredToken"));
        fetch(&srv, &d.join("a"), 100_000, &var).expect("the fresh ones");
        let seen = srv.seen();
        assert_eq!(seen.len(), 2);
        signed(&seen[0], &Credentials::new("ID1", "s3cret", None).expect("credentials"), START);
        signed(&seen[1], &Credentials::new("ID2", "s3cret", None).expect("credentials"), START + 1);
        // Refused again, that is the answer.
        srv.answer(PATH, 400, &[], &denied("ExpiredToken"));
        srv.answer(PATH, 403, &[], &denied("ExpiredToken"));
        let err = fetch(&srv, &d.join("b"), 100_000, &var).expect_err("refused twice");
        assert!(err.contains("HTTP 403, ExpiredToken"), "{err}");
        assert_eq!((srv.requests().len(), asked.get()), (4, 4));
    }

    /// The arguments are the same for every object; what differs is on curl's standard input.
    #[cfg(unix)]
    #[test]
    fn the_address_and_headers_go_to_curls_standard_input() {
        let d = dir("args");
        let curl = Curl { program: d.join("curl"), ..Curl::default() };
        let (args, input) = (d.join("args"), d.join("input"));
        let body = format!("echo \"$@\" > '{}'\ncat > '{}'\nprintf 403\n", args.display(), input.display());
        sim_core::script::write_script(&curl.program, &body);
        let source = Source { var: &vars(FIXED), program: d.join("no-aws"), limit: Duration::from_secs(20) };
        let cache = Cache::S3 { bucket: "farm".into(), prefix: String::new(), endpoint: None, region: Some("eu-west-1".into()) };
        let fetch = S3Fetch { curl: &curl, source, now: &|| UNIX_EPOCH + Duration::from_secs(START) };
        let err = fetch.get(&cache, "ios-1/m.json", &d.join("a"), 10, &never, &|_| {}).expect_err("403");
        assert!(err.contains("HTTP 403"), "{err}");
        let args = std::fs::read_to_string(args).expect("args");
        assert!(args.starts_with("-q ") && args.contains("--config - ") && args.contains("--proto =https "), "{args}");
        for absent in ["--location", "amazonaws", "s3cret", "t0ken", "authorization", "ios-1"] {
            assert!(!args.contains(absent), "{absent}: {args}");
        }
        let input = std::fs::read_to_string(input).expect("input");
        let mut lines = input.lines();
        assert_eq!(lines.next(), Some("url = \"https://farm.s3.eu-west-1.amazonaws.com/ios-1/m.json\""));
        assert!(lines.clone().count() == 4 && lines.all(|l| l.starts_with("header = \"")), "{input}");
        assert!(input.contains("x-amz-security-token: t0ken") && !input.contains("s3cret"));
    }

    #[test]
    fn curl_gets_none_of_the_aws_variables() {
        let request = Request { url: "https://m.example/x".into(), shown: String::new(), headers: Vec::new(), direct: true, send: None };
        let names = ["AWS_SECRET_ACCESS_KEY", "PATH", "AWS_SESSION_TOKEN", "HTTPS_PROXY", "AWS_X"].map(OsString::from);
        let command = Curl::default().command(&request, Path::new("x"), 1, false, names);
        // What a command removes, it lists without a value.
        let changed: Vec<_> = command.get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.is_none())).collect();
        assert_eq!(
            changed,
            [("AWS_SECRET_ACCESS_KEY".to_owned(), true), ("AWS_SESSION_TOKEN".to_owned(), true), ("AWS_X".to_owned(), true)]
        );
    }

    #[test]
    fn a_store_that_ignores_a_range_is_read_from_the_start_once() {
        let srv = Server::start(vec![(PATH.into(), body())]);
        let d = dir("no-range");
        std::fs::write(d.join("a"), &body()[..40_000]).expect("write");
        srv.answer(PATH, 200, &[], "the whole object");
        fetch(&srv, &d.join("a"), 100_000, &vars(FIXED)).expect("from the start");
        assert_eq!(std::fs::read(d.join("a")).expect("read"), body());
        let ranges: Vec<_> = srv.seen().iter().map(|s| s.header("range").map(str::to_owned)).collect();
        assert_eq!(ranges, [Some("bytes=40000-".to_owned()), None]);
    }

    /// A curl whose environment names a proxy for `http`.
    #[cfg(unix)]
    #[test]
    fn a_store_on_this_host_is_reached_without_a_proxy() {
        let (srv, proxy) = (Server::start(vec![(PATH.into(), body())]), Server::start(Vec::new()));
        let d = dir("proxy");
        let curl = Curl { program: d.join("curl"), ..Curl::default() };
        let script = format!("export http_proxy='{0}' ALL_PROXY='{0}'\nexec '{1}' \"$@\"\n", proxy.base, Curl::default().program.display());
        sim_core::script::write_script(&curl.program, &script);
        let source = Source { var: &vars(FIXED), program: d.join("no-aws"), limit: Duration::from_secs(20) };
        let fetch = S3Fetch { curl: &curl, source, now: &|| UNIX_EPOCH + Duration::from_secs(START) };
        fetch.get(&cache(&srv), REL, &d.join("a"), 100_000, &never, &|_| {}).expect("get");
        assert_eq!(srv.requests(), [PATH]);
        assert!(proxy.requests().is_empty(), "{:?}", proxy.requests());
    }
}
