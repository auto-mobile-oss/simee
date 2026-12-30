use super::*;
use crate::runtime_fetch::MAX_IMAGE_BYTES;

fn entry(name: &str, bytes: &[u8]) -> Entry {
    Entry { name: name.into(), bytes: bytes.len() as u64, sha256: hash_bytes(bytes) }
}

#[test]
fn the_largest_image_fits_in_the_parts_s3_takes() {
    const { assert!(PART_BYTES >= 5 * 1024 * 1024 && PART_BYTES <= 5_000_000_000) };
    const { assert!(MAX_IMAGE_BYTES / PART_BYTES < 10_000) };
}

#[test]
fn an_images_name_has_its_digest() {
    let name = |n: &str, bytes: &[u8]| object_name(&entry(n, bytes));
    assert_eq!(name("a_27.2.dmg", b"").as_deref(), Ok("a_27.2-e3b0c44298fc1c14.dmg"));
    assert_eq!(name("a_27.2-e3b0c44298fc1c14.dmg", b"").as_deref(), Ok("a_27.2-e3b0c44298fc1c14.dmg"), "from another bucket");
    assert_ne!(name("a.dmg", b"1"), name("a.dmg", b"2"));
    assert!(name("../a.dmg", b"1").is_err() && name(&format!("{}.dmg", "a".repeat(190)), b"1").is_err());
}

#[test]
fn the_last_answers_headers_are_read() {
    let all = "HTTP/1.1 100 Continue\r\nETag: \"no\"\r\n\r\nHTTP/1.1 200 OK\r\nETag: \"yes\"\r\nX: HTTP/2\r\n\r\n";
    let answer = Answer { headers: last_headers(all).to_owned(), body: String::new() };
    assert_eq!((answer.header("etag"), answer.header("x"), answer.header("y")), (Some("\"yes\""), Some("HTTP/2"), None));
    assert_eq!(last_headers(""), "");
}

#[test]
fn what_the_store_says_is_checked_before_it_is_used() {
    assert_eq!(upload_id("<R xmlns=\"x\"><UploadId>a/b=</UploadId></R>").as_deref(), Some("a/b="));
    for bad in ["", "<html>", "<R><UploadId></UploadId></R>", "<R/>"] {
        assert_eq!(upload_id(bad), None, "{bad}");
    }
    assert!(tag_ok("\"0a-1\"") && !tag_ok("") && !tag_ok("</ETag>") && !tag_ok("a b"));
    assert!(completion(&["\"x\"".into(), "\"y\"".into()]).contains(
        ">\
         <Part><PartNumber>1</PartNumber><ETag>\"x\"</ETag></Part><Part><PartNumber>2</PartNumber><ETag>\"y\"</ETag></Part></"
    ));
    let said = refusal("s3://farm/a", 403, Some("AccessDenied"));
    assert_eq!(said, "storing s3://farm/a: these credentials may not write there (s3:PutObject) (HTTP 403, AccessDenied)");
}

#[test]
fn the_grace_starts_with_the_cancel() {
    let canceled = Cell::new(false);
    let ask = || canceled.get();
    let (at_once, later) = (after(&ask, Duration::ZERO), after(&ask, Duration::from_secs(3600)));
    assert!(!at_once() && !later());
    canceled.set(true);
    assert!(at_once() && !later());
    let short = after(&ask, Duration::from_millis(20));
    assert!(!short());
    std::thread::sleep(Duration::from_millis(30));
    assert!(short());
}

/// Against the local store, with the system's curl.
mod over_http {
    use super::super::*;
    use super::entry;
    use crate::fake_metadata::{HIDDEN, Metadata, key};
    use crate::fake_s3::{Fault, Store};
    use crate::runtime_fetch::Curl;
    use crate::runtime_fetch::aws_credentials::{CREDENTIALS_ENV, Source, Var};
    use crate::runtime_fetch::instance_role::InstanceRole;
    use std::cell::{Cell, RefCell};
    use std::ffi::OsString;
    use std::time::{Duration, SystemTime};

    const BUILD: &str = "24K122";
    const MANIFEST: &str = "/farm/rt/tvos-24K122/manifest.json";
    const PART: u64 = 40_000;

    fn never() -> bool {
        false
    }

    /// Three parts, the last one smaller.
    fn image() -> Vec<u8> {
        (0..100_000u32).map(|i| (i % 251) as u8).collect()
    }

    fn fixed(key: &str) -> Option<OsString> {
        match key {
            "AWS_ACCESS_KEY_ID" => Some("IDVALUE".into()),
            "AWS_SECRET_ACCESS_KEY" => Some("s3cret".into()),
            "AWS_SESSION_TOKEN" => Some("t0ken".into()),
            _ => None,
        }
    }

    /// A host with an image to store.
    struct Host {
        dir: sim_core::scratch::Scratch,
        curl: Curl,
        entry: Entry,
    }

    impl Host {
        fn new(bytes: &[u8]) -> Host {
            let dir = sim_core::scratch::Scratch::new("simee-s3-write");
            std::fs::write(dir.join("tv.dmg"), bytes).expect("image");
            let curl = Curl { longest_wait: Duration::ZERO, part_bytes: PART, ..Curl::default() };
            Host { dir, curl, entry: entry("tv.dmg", bytes) }
        }

        fn object(&self) -> String {
            format!("/farm/rt/tvos-{BUILD}/{}", object_name(&self.entry).expect("name"))
        }

        fn store_with(&self, store: &Store, var: Var<'_>, canceled: &dyn Fn() -> bool, progress: &dyn Fn(u64)) -> Result<Stored, String> {
            let source = Source::new(var, self.dir.join("no-aws"), Duration::from_secs(20));
            self.store_from(store, source, &SystemTime::now, canceled, progress)
        }

        fn store_from(
            &self,
            store: &Store,
            source: Source<'_>,
            now: &dyn Fn() -> SystemTime,
            canceled: &dyn Fn() -> bool,
            progress: &dyn Fn(u64),
        ) -> Result<Stored, String> {
            let cache = Cache::S3 {
                bucket: "farm".into(),
                prefix: "rt".into(),
                endpoint: Some(store.base.clone()),
                region: Some("eu-west-1".into()),
            };
            let image = self.dir.join("tv.dmg");
            let fill = Fill { os: "tvos", build: BUILD, image: &image, entry: &self.entry, scratch: &self.dir };
            let got = S3Fetch { curl: &self.curl, source, now }.store(&cache, &fill, canceled, progress);
            let left: Vec<_> = std::fs::read_dir(&*self.dir).expect("dir").flatten().map(|e| e.file_name()).collect();
            assert_eq!(left, ["tv.dmg"], "nothing else stays");
            if let Err(e) = &got {
                for hidden in ["IDVALUE", "s3cret", "t0ken", "Signature", "uploadId", "up/"].into_iter().chain(HIDDEN) {
                    assert!(!e.contains(hidden), "{e}");
                }
            }
            got
        }

        fn store(&self, store: &Store) -> Result<Stored, String> {
            self.store_with(store, &fixed, &never, &|_| {})
        }
    }

    fn methods(store: &Store) -> Vec<String> {
        store.log().iter().map(|l| l.split(' ').next().unwrap_or_default().to_owned()).collect()
    }

    /// The bucket has the host's image and a manifest that names it, and nothing unfinished.
    fn whole(store: &Store, host: &Host) {
        let entry =
            parse_entry(&String::from_utf8(store.object(MANIFEST).expect("manifest")).expect("text"), "tvos", BUILD).expect("entry");
        assert_eq!((entry.bytes, &entry.sha256), (host.entry.bytes, &host.entry.sha256));
        let image = store.object(&format!("/farm/rt/tvos-{BUILD}/{}", entry.name)).expect("the image it names");
        assert_eq!(hash_bytes(&image), entry.sha256);
        assert_eq!(store.unfinished(), 0);
    }

    fn no_manifest_and_nothing_unfinished(store: &Store) {
        assert_eq!((store.object(MANIFEST), store.unfinished()), (None, 0), "{:?}", store.log());
    }

    #[test]
    fn a_large_image_goes_in_parts_and_the_manifest_comes_last() {
        let (store, host) = (Store::start(), Host::new(&image()));
        let steps = RefCell::new(Vec::new());
        let got = host.store_with(&store, &fixed, &never, &|n| steps.borrow_mut().push(n)).expect("stored");
        assert_eq!(got, Stored { object: format!("s3:/{}", host.object()), was_there: false });
        whole(&store, &host);
        assert_eq!(methods(&store), ["GET", "HEAD", "POST", "PUT", "PUT", "PUT", "POST", "PUT"]);
        assert_eq!(store.log().last(), Some(&format!("PUT {MANIFEST}")));
        assert_eq!(*steps.borrow(), [40_000, 80_000, 100_000, 100_000]);
        // Another host with the same image writes nothing.
        let before = store.log().len();
        assert!(host.store(&store).expect("there").was_there);
        assert_eq!(methods(&store)[before..], ["GET", "HEAD"]);
    }

    #[test]
    fn an_image_of_one_part_goes_in_one_request() {
        let (store, host) = (Store::start(), Host::new(&image()[..PART as usize]));
        host.store(&store).expect("stored");
        whole(&store, &host);
        assert_eq!(methods(&store), ["GET", "HEAD", "PUT", "PUT"]);
    }

    #[test]
    fn an_image_over_one_megabyte_waits_for_the_stores_go_ahead() {
        let bytes: Vec<u8> = (0..1_500_000u32).map(|i| (i % 249) as u8).collect();
        let store = Store::start();
        let mut host = Host::new(&bytes);
        host.curl.part_bytes = 2_000_000;
        host.store(&store).expect("stored");
        whole(&store, &host);
    }

    #[test]
    fn a_canceled_upload_leaves_no_manifest_and_no_parts() {
        let host = Host::new(&image());
        for at in ["uploads=", "partNumber=1", "partNumber=2", "partNumber=3"] {
            let store = Store::start();
            // Its answer comes well after the cancel is seen, which must not lose the id in it.
            store.fault("uploads=", Fault::AnswerAfter(Duration::from_millis(300)));
            let canceled = || store.log().iter().any(|l| l.contains(at));
            let err = host.store_with(&store, &fixed, &canceled, &|_| {}).expect_err("canceled");
            assert_eq!(err, "canceled", "{at}");
            no_manifest_and_nothing_unfinished(&store);
            assert!(store.objects().is_empty());
            assert!(store.log().last().is_some_and(|l| l.starts_with("DELETE ")), "{:?}", store.log());
        }
    }

    #[test]
    fn an_upload_that_may_have_started_is_reported_and_not_started_twice() {
        let host = Host::new(&image());
        for cancels in [false, true] {
            let store = Store::start();
            store.fault("uploads=", Fault::LoseAnswer);
            let canceled = || cancels && store.log().iter().any(|l| l.contains("uploads="));
            let err = host.store_with(&store, &fixed, &canceled, &|_| {}).expect_err("no id");
            assert!(err.contains("the connection was dropped"), "{err}");
            assert!(err.contains("may have started an upload of s3://farm/rt/tvos-24K122/tv-") && err.contains("lifecycle"), "{err}");
            assert_eq!(store.log().iter().filter(|l| l.contains("uploads=")).count(), 1);
            assert_eq!((store.object(MANIFEST), store.unfinished()), (None, 1));
        }
        // A refusal started nothing.
        let store = Store::start();
        store.fault("uploads=", Fault::Refuse(503, "SlowDown"));
        host.store(&store).expect("the second try");
        whole(&store, &host);
    }

    #[test]
    fn a_failed_upload_leaves_no_manifest_and_no_parts() {
        let host = Host::new(&image());
        for (at, status, code, says) in [
            ("partNumber=2", 403, "AccessDenied", "may not write there"),
            ("partNumber=2", 403, "s3cret", "(HTTP 403)"),
            ("POST /farm/rt/tvos-24K122/tv-", 403, "AccessDenied", "s3:PutObject"),
            ("?uploadId=", 400, "InvalidPart", "InvalidPart"),
        ] {
            let store = Store::start();
            store.fault(at, Fault::Refuse(status, code));
            let err = host.store(&store).expect_err("failed");
            assert!(err.contains(says) && err.contains("s3://farm/rt/tvos-24K122/tv-"), "{err}");
            no_manifest_and_nothing_unfinished(&store);
            assert!(store.objects().is_empty());
        }
    }

    #[test]
    fn an_upload_that_cant_be_removed_is_reported() {
        let (store, host) = (Store::start(), Host::new(&image()));
        store.fault("partNumber=1", Fault::Refuse(403, "AccessDenied"));
        store.fault("DELETE", Fault::Refuse(403, "AccessDenied"));
        let err = host.store(&store).expect_err("failed");
        assert!(err.contains("couldn't be removed") && err.contains("s3:AbortMultipartUpload") && err.contains("lifecycle"), "{err}");
        assert_eq!(store.unfinished(), 1);
    }

    #[test]
    fn a_request_that_fails_in_passing_is_sent_again() {
        let (store, host) = (Store::start(), Host::new(&image()));
        store.fault("partNumber=2", Fault::Refuse(503, "SlowDown"));
        store.fault("partNumber=3", Fault::LoseAnswer);
        // S3 can answer the end of an upload with 200 and an error.
        store.fault("POST /farm/rt/tvos-24K122/tv-", Fault::Refuse(500, "InternalError"));
        store.fault("?uploadId=", Fault::Refuse(200, "InternalError"));
        host.store(&store).expect("stored");
        whole(&store, &host);
        assert_eq!(store.log().iter().filter(|l| l.contains("partNumber=")).count(), 5);
        assert_eq!(store.log().iter().filter(|l| l.contains("?uploadId=")).count(), 2);
    }

    #[test]
    fn an_upload_whose_end_was_done_but_not_answered_counts() {
        let (store, host) = (Store::start(), Host::new(&image()));
        store.fault("?uploadId=", Fault::LoseAnswer);
        host.store(&store).expect("stored");
        whole(&store, &host);
        assert!(!methods(&store).contains(&"DELETE".to_owned()), "{:?}", store.log());
    }

    #[test]
    fn a_manifest_that_isnt_taken_leaves_the_image_for_the_next_call() {
        let (store, host) = (Store::start(), Host::new(&image()));
        store.fault(&format!("PUT {MANIFEST}"), Fault::Refuse(403, "AccessDenied"));
        let err = host.store(&store).expect_err("no manifest");
        assert!(err.contains("manifest.json") && err.contains("the image is in the bucket as s3://farm/rt/tvos-24K122/tv-"), "{err}");
        no_manifest_and_nothing_unfinished(&store);
        let before = store.log().len();
        assert!(!host.store(&store).expect("stored").was_there);
        whole(&store, &host);
        assert_eq!(methods(&store)[before..], ["GET", "HEAD", "PUT"], "the image isn't sent again");
    }

    #[test]
    fn two_hosts_that_store_the_same_build_at_once_leave_one_good_entry() {
        let store = Store::start();
        let (a, b) = (Host::new(&image()), Host::new(&image()));
        std::thread::scope(|s| {
            let other = s.spawn(|| b.store(&store).expect("b"));
            a.store(&store).expect("a");
            other.join().expect("joined");
        });
        whole(&store, &a);
        assert_eq!(store.objects().len(), 2);
    }

    /// What `host` gets when another host's `manifest` arrives just before its own.
    fn raced(store: &Store, host: &Host, theirs: &Entry) -> Result<Stored, String> {
        let manifest = entry_manifest("tvos", BUILD, theirs).into_bytes();
        store.fault(&format!("PUT {MANIFEST}"), Fault::After(MANIFEST.into(), manifest));
        host.store(store)
    }

    #[test]
    fn the_host_that_comes_second_finds_the_entry_or_says_that_it_differs() {
        let (store, host) = (Store::start(), Host::new(&image()));
        let ours = Entry { name: object_name(&host.entry).expect("name"), ..host.entry.clone() };
        assert!(raced(&store, &host, &ours).expect("theirs is ours").was_there);
        whole(&store, &host);

        let store = Store::start();
        let theirs = entry("other.dmg", b"another image");
        let err = raced(&store, &host, &theirs).expect_err("another");
        assert!(err.contains("another image") && err.contains(&theirs.sha256) && err.contains(&host.entry.sha256), "{err}");
        let there = String::from_utf8(store.object(MANIFEST).expect("manifest")).expect("text");
        assert_eq!(parse_entry(&there, "tvos", BUILD), Ok(theirs), "it is left alone");
        assert_eq!(store.unfinished(), 0);
    }

    #[test]
    fn an_entry_that_is_there_is_never_replaced() {
        let host = Host::new(&image());
        let same_image_gone = entry_manifest("tvos", BUILD, &Entry { name: "gone.dmg".into(), ..host.entry.clone() });
        for (manifest, says) in [
            (entry_manifest("tvos", BUILD, &entry("other.dmg", b"another image")), "doesn't replace"),
            (same_image_gone, "gone.dmg isn't there"),
            ("not a manifest".to_owned(), "something else"),
        ] {
            let store = Store::start();
            store.set(MANIFEST, manifest.clone().into_bytes());
            let err = host.store(&store).expect_err("there is one");
            assert!(err.contains(says) && err.contains("s3://farm/rt/tvos-24K122"), "{err}");
            assert_eq!((store.object(MANIFEST), store.objects().len()), (Some(manifest.into_bytes()), 1));
            assert!(methods(&store).iter().all(|m| m == "GET" || m == "HEAD"), "{:?}", store.log());
        }
    }

    #[test]
    fn a_role_that_cant_tell_whether_there_is_an_entry_doesnt_replace_one() {
        // S3 answers 403 for an object that isn't there when the role may not list the bucket.
        let (store, host) = (Store::start(), Host::new(&image()));
        store.fault(&format!("GET {MANIFEST}"), Fault::Refuse(403, "AccessDenied"));
        host.store(&store).expect("there was none");
        whole(&store, &host);

        for no_conditions in [false, true] {
            let store = Store::start();
            store.set(MANIFEST, b"another".to_vec());
            if no_conditions {
                store.knows_no_conditions();
            }
            store.fault(&format!("GET {MANIFEST}"), Fault::Refuse(403, "AccessDenied"));
            store.fault(&format!("GET {MANIFEST}"), Fault::Refuse(403, "AccessDenied"));
            let err = host.store(&store).expect_err("there is one");
            assert!(err.contains("s3:GetObject"), "{err}");
            assert_eq!(store.object(MANIFEST), Some(b"another".to_vec()));
        }
    }

    #[test]
    fn a_store_without_conditions_gets_the_manifest_when_it_has_none() {
        let (store, host) = (Store::start(), Host::new(&image()));
        store.knows_no_conditions();
        host.store(&store).expect("stored");
        whole(&store, &host);
    }

    #[test]
    fn a_conflict_is_tried_again_and_then_reported() {
        let (store, host) = (Store::start(), Host::new(&image()));
        let conflict = || store.fault(&format!("PUT {MANIFEST}"), Fault::Refuse(409, "ConditionalRequestConflict"));
        (0..MANIFEST_TRIES).for_each(|_| conflict());
        let err = host.store(&store).expect_err("always a conflict");
        assert!(err.contains("HTTP 409, ConditionalRequestConflict"), "{err}");
        conflict();
        host.store(&store).expect("the second try");
        whole(&store, &host);
    }

    #[test]
    fn without_write_access_nothing_is_sent_and_the_reason_is_given() {
        for bytes in [&image()[..], &image()[..10]] {
            let (store, host) = (Store::start(), Host::new(bytes));
            store.read_only();
            let err = host.store(&store).expect_err("read only");
            assert!(err.contains("may not write there (s3:PutObject) (HTTP 403, AccessDenied)"), "{err}");
            assert!(store.objects().is_empty());
            let err = host.store_with(&store, &|_| None, &never, &|_| {}).expect_err("no credentials");
            assert!(err.contains("no AWS credentials"), "{err}");
        }
    }

    #[test]
    fn credentials_that_expire_on_the_way_are_asked_for_again_each_time() {
        let (store, host) = (Store::start(), Host::new(&image()));
        let asked = Cell::new(0u32);
        let var = |key: &str| match key {
            "AWS_ACCESS_KEY_ID" => {
                asked.set(asked.get() + 1);
                Some(format!("ID{}", asked.get()).into())
            }
            "AWS_SECRET_ACCESS_KEY" => Some("s3cret".into()),
            _ => None,
        };
        for part in ["partNumber=1", "partNumber=3"] {
            store.fault(part, Fault::Refuse(400, "ExpiredToken"));
        }
        host.store_with(&store, &var, &never, &|_| {}).expect("stored");
        whole(&store, &host);
        assert!(asked.get() >= 3, "{}", asked.get());
    }

    #[test]
    fn a_roles_credentials_are_renewed_between_the_parts() {
        let began = SystemTime::now();
        let ends = |hours: u64| began + Duration::from_secs(hours * 3600);
        let service = Metadata::start(&[(1, ends(6)), (2, ends(12)), (3, ends(18))]);
        let role = InstanceRole::at(&service.base, Duration::from_secs(20));
        let (store, host) = (Store::start(), Host::new(&image()));
        // After the first part they end soon by the clock, and the store refuses the next ones at the third.
        store.fault("partNumber=3", Fault::Refuse(400, "ExpiredToken"));
        let now = || if store.log().iter().any(|l| l.contains("partNumber=1")) { ends(6) - Duration::from_secs(60) } else { began };
        let by_role = |k: &str| (k == CREDENTIALS_ENV).then(|| "instance".into());
        let source = |var| Source::new(var, host.dir.join("no-aws"), Duration::from_secs(20)).with_role(&role);
        host.store_from(&store, source(&by_role), &now, &never, &|_| {}).expect("stored");
        whole(&store, &host);
        assert_eq!(methods(&store), ["GET", "HEAD", "POST", "PUT", "PUT", "PUT", "PUT", "POST", "PUT"]);
        assert_eq!(store.keys(), [1, 1, 1, 1, 2, 2, 3, 3, 3].map(key));
        assert_eq!(service.asked(), 3);

        // Without the setting an upload asks the service nothing.
        let before = service.log().len();
        for var in [&fixed as Var<'_>, &|_| None] {
            let _ = host.store_from(&store, source(var), &now, &never, &|_| {});
        }
        assert_eq!(service.log().len(), before);
    }

    #[test]
    fn an_image_that_changed_is_not_stored() {
        let mut changed = image();
        changed[50_000] ^= 0xff;
        for bytes in [&changed[..], &image()[..90_000]] {
            let (store, host) = (Store::start(), Host::new(&image()));
            std::fs::write(host.dir.join("tv.dmg"), bytes).expect("changed");
            let err = host.store(&store).expect_err("changed");
            assert!(err.contains("changed while it was uploaded"), "{err}");
            no_manifest_and_nothing_unfinished(&store);
            assert!(store.objects().is_empty());
        }
    }
}
