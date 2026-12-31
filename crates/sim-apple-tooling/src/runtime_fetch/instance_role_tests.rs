//! `instance_role`'s tests, against a local stand-in: none asks the address of the real service.

use super::*;

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

#[test]
fn this_host_asks_the_link_local_address_and_no_other() {
    assert_eq!(HOST.address, "http://169.254.169.254");
    assert!(HOST.request <= Duration::from_secs(2) && HOST.whole <= Duration::from_secs(5));
}

#[test]
fn a_roles_name_is_one_part_of_an_address() {
    for ok in ["farm", "Farm_Role-1", "a+b=c,d.e@f", &"r".repeat(64)] {
        assert!(role_ok(ok), "{ok}");
    }
    for bad in ["", ".", "..", "a/b", "../token", "a b", "a\nb", "a?b", "a#b", "a%2Fb", "a\"b", "é", &"r".repeat(65)] {
        assert!(!role_ok(bad), "{bad:?}");
    }
}

#[test]
fn the_answer_is_read_strictly_and_never_quoted() {
    let t = read(&crate::fake_metadata::credentials(1, at(1_800_000_000))).expect("credentials");
    assert_eq!(t.credentials, Credentials::new("ROLEKEY1", "r0lesecret1", Some("r0letoken1")).expect("credentials"));
    assert_eq!(t.expires, at(1_800_000_000));
    assert!(!format!("{t:?}").contains("r0le"));
    let with = |id: &str, secret: &str, token: &str, expires: &str| {
        format!(r#"{{"Code":"Success","AccessKeyId":{id},"SecretAccessKey":{secret},"Token":{token},"Expiration":{expires}}}"#)
    };
    let ends = r#""2027-01-15T08:00:00Z""#;
    read(&with(r#""ID""#, r#""s3cret""#, r#""t""#, ends)).expect("the shortest answer");
    for bad in [
        "s3cret".to_owned(),
        String::new(),
        r#"{"AccessKeyId":"ID","SecretAccessKey":"s3cret"}"#.into(),
        with("null", r#""s3cret""#, r#""t""#, ends),
        with(r#""""#, r#""s3cret""#, r#""t""#, ends),
        with(r#""ID""#, "7", r#""t""#, ends),
        with(r#""ID""#, r#""s3cret""#, "null", ends),
        with(r#""ID""#, r#""s3cret""#, r#""s3cret\r\nx: y""#, ends),
        with(r#""ID""#, r#""s3cret""#, r#""t""#, "null"),
        with(r#""ID""#, r#""s3cret""#, r#""t""#, r#""s3cret""#),
        with(r#""ID""#, r#""s3cret""#, r#""t""#, r#""2027-01-15T08:00:00+9223372036854775807""#),
        format!("{} s3cret", with(r#""ID""#, r#""s3cret""#, r#""t""#, ends)),
        // Which of the two is meant?
        with(r#""ID""#, r#""s3cret""#, r#""t""#, ends).replace("{\"Code\"", "{\"AccessKeyId\":\"s3cret\",\"Code\""),
    ] {
        let err = read(&bad).expect_err(&bad);
        assert!(!err.contains("s3cret"), "{err}");
    }
    let err = read(r#"{"Code":"AssumeRoleUnauthorizedAccess","Message":"s3cret"}"#).expect_err("refused");
    assert!(err.contains("role was refused") && err.contains("trust policy") && !err.contains("s3cret"), "{err}");
}

#[test]
fn credentials_end_soon_four_minutes_before_their_end() {
    assert!(!ends_soon(at(1000), at(759)));
    assert!(ends_soon(at(1000), at(760)));
    assert!(ends_soon(at(1000), at(2000)));
}

/// Against the stand-in, with the system's curl.
mod over_http {
    use super::*;
    use crate::fake_metadata::{HIDDEN, Metadata, REGION, ROLE, ROLES, TOKEN, key};
    use crate::runtime_fetch::Curl;
    use std::path::PathBuf;
    use std::sync::Barrier;

    /// When the first credentials are asked for, and when they end.
    const START: u64 = 1_800_000_000;
    const END: u64 = START + 6 * 3600;

    fn never() -> bool {
        false
    }

    fn curl() -> PathBuf {
        Curl::default().program
    }

    fn role(srv: &Metadata) -> InstanceRole {
        InstanceRole::at(&srv.base, Duration::from_secs(20))
    }

    fn key_of(got: Result<Temporary, String>) -> String {
        got.expect("credentials").credentials.access_key
    }

    /// The error of a call, which names the setting and nothing the service said.
    fn refused(role: &InstanceRole) -> String {
        let err = role.credentials(&curl(), at(START), None, &never).expect_err("none");
        assert!(err.contains("SIMEE_RUNTIME_CACHE_CREDENTIALS=instance"), "{err}");
        for hidden in HIDDEN.into_iter().chain(["s3cret"]) {
            assert!(!err.contains(hidden), "{err}");
        }
        err
    }

    #[test]
    fn a_token_comes_first_then_the_role_then_its_credentials() {
        let srv = Metadata::start(&[(1, at(END))]);
        let role = role(&srv);
        let got = role.credentials(&curl(), at(START), None, &never).expect("credentials");
        assert_eq!(got.credentials, Credentials::new("ROLEKEY1", "r0lesecret1", Some("r0letoken1")).expect("credentials"));
        assert_eq!(got.expires, at(END));
        assert_eq!(srv.log(), [format!("PUT {TOKEN}"), format!("GET {ROLES}"), format!("GET {ROLE}")]);
    }

    #[test]
    fn credentials_are_kept_until_shortly_before_their_end_or_a_refusal() {
        let srv = Metadata::start(&[(1, at(END)), (2, at(END + 3600)), (3, at(END + 7200))]);
        let role = role(&srv);
        let ask = |now, refused: Option<&Credentials>| role.credentials(&curl(), at(now), refused, &never);
        let first = ask(START, None).expect("credentials").credentials;
        assert_eq!(key_of(ask(END - 241, None)), key(1));
        assert_eq!(srv.asked(), 1);
        assert_eq!(key_of(ask(END - 240, None)), key(2));
        // Refused, but no longer the ones kept.
        let second = ask(END - 240, Some(&first)).expect("credentials").credentials;
        assert_eq!((second.access_key.clone(), srv.asked()), (key(2), 2));
        assert_eq!(key_of(ask(END - 240, Some(&second))), key(3));
        assert_eq!(srv.asked(), 3);
    }

    #[test]
    fn several_calls_at_once_make_one_refresh() {
        let srv = Metadata::start(&[(1, at(END)), (2, at(END + 3600)), (3, at(END + 7200))]);
        let role = role(&srv);
        let first = role.credentials(&curl(), at(START), None, &never).expect("credentials").credentials;
        srv.wait(TOKEN, Duration::from_millis(300));
        let gate = Barrier::new(8);
        std::thread::scope(|s| {
            let calls: Vec<_> = (0..8)
                .map(|n| {
                    let (role, first, gate) = (&role, &first, &gate);
                    s.spawn(move || {
                        gate.wait();
                        // Half have been refused, for the others the credentials end soon.
                        let (now, refused) = if n % 2 == 0 { (START, Some(first)) } else { (END - 60, None) };
                        key_of(role.credentials(&curl(), at(now), refused, &never))
                    })
                })
                .collect();
            for call in calls {
                assert_eq!(call.join().expect("call"), key(2));
            }
        });
        assert_eq!(srv.asked(), 2);
    }

    #[test]
    fn a_refresh_that_fails_leaves_credentials_that_are_still_good() {
        let srv = Metadata::start(&[(1, at(END))]);
        let role = role(&srv);
        let first = role.credentials(&curl(), at(START), None, &never).expect("credentials").credentials;
        srv.say(TOKEN, 503, &[], "");
        assert_eq!(key_of(role.credentials(&curl(), at(END - 60), None, &never)), key(1));
        // Not for the call whose store refused them; the others go on with them until they end.
        for refused in [Some(&first), None, Some(&first), None] {
            let got = role.credentials(&curl(), at(START + 60), refused, &never);
            assert_eq!(got.is_ok(), refused.is_none(), "{got:?}");
        }
        // Neither near their end, nor when they have ended.
        for (now, refused) in [(END - 60, Some(&first)), (END, None)] {
            let err = role.credentials(&curl(), at(now), refused, &never).expect_err("none");
            assert!(err.contains("no token (HTTP 503)"), "{err}");
        }
    }

    #[test]
    fn each_step_that_fails_is_named() {
        type Said<'a> = (&'a str, u16, &'a str, &'a str);
        let refusal = r#"{"Code":"AssumeRoleUnauthorizedAccess","Message":"s3cret"}"#;
        let large = "s3cret".repeat(20_000);
        let cases: [Said<'_>; 13] = [
            // A service that knows version 1 only.
            (TOKEN, 404, "s3cret", "no token (HTTP 404)"),
            (TOKEN, 405, "", "IMDSv2 only"),
            (TOKEN, 200, "s3cret\r\nx: y", "something else than a token"),
            (TOKEN, 200, "", "something else than a token"),
            (ROLES, 404, "s3cret", "no role is attached"),
            (ROLES, 200, "", "no role is attached"),
            (ROLES, 401, "s3cret", "didn't name the instance's role (HTTP 401)"),
            (ROLES, 200, "../s3cret", "something else than a role's name"),
            (ROLES, 200, "a\ns3cret", "something else than a role's name"),
            (ROLE, 404, "s3cret", "no credentials for the instance's role (HTTP 404)"),
            (ROLE, 200, refusal, "the instance's role was refused"),
            (ROLE, 200, "<html>s3cret</html>", "didn't answer with a role's credentials"),
            (ROLE, 200, &large, "sent more than allowed"),
        ];
        for (path, status, body, says) in cases {
            let srv = Metadata::start(&[(1, at(END))]);
            srv.say(path, status, &[], body);
            let err = refused(&role(&srv));
            assert!(err.contains(says), "{says}: {err}");
            // Nothing is asked for after the step that failed; without a token, nothing at all.
            assert!(srv.log().last().is_some_and(|l| l.ends_with(&format!(" {path}"))), "{:?}", srv.log());
        }
    }

    #[test]
    fn a_host_without_the_service_fails_fast_and_says_so() {
        // A port nobody listens on: port 1, which no other test is given. A port just given up can be another's server by the
        // time curl asks, and curl then exits 1 on what that one says.
        let err = refused(&InstanceRole::at("http://127.0.0.1:1", Duration::from_secs(20)));
        assert!(err.contains("no instance metadata service answered") && err.contains("isn't an EC2 instance"), "{err}");
        // One that takes the connection and says nothing.
        let srv = Metadata::start(&[(1, at(END))]);
        srv.wait(TOKEN, Duration::from_secs(60));
        let began = Instant::now();
        let err = refused(&InstanceRole::at(&srv.base, Duration::from_millis(300)));
        assert!(err.contains("no instance metadata service answered") && began.elapsed() < Duration::from_secs(20), "{err}");
    }

    #[test]
    fn a_redirect_is_not_followed() {
        let (srv, other) = (Metadata::start(&[(1, at(END))]), Metadata::start(&[(2, at(END))]));
        for path in [TOKEN, ROLES, ROLE] {
            srv.say(path, 307, &[("Location", &format!("{}{path}", other.base))], "");
            assert!(refused(&role(&srv)).contains("HTTP 307"));
        }
        assert_eq!(other.log(), [""; 0]);
    }

    #[test]
    fn a_canceled_call_ends_and_its_answer_is_not_kept() {
        let srv = Metadata::start(&[(1, at(END))]);
        let role = role(&srv);
        srv.wait(TOKEN, Duration::from_secs(5));
        let asks = || !srv.log().is_empty();
        assert_eq!(role.credentials(&curl(), at(START), None, &asks).expect_err("canceled"), "canceled");
        // One that waits for another call can be canceled too.
        let held = role.known(&never).expect("free");
        assert_eq!(role.credentials(&curl(), at(START), None, &|| true).expect_err("canceled"), "canceled");
        drop(held);
        srv.wait(TOKEN, Duration::ZERO);
        assert_eq!(key_of(role.credentials(&curl(), at(START), None, &never)), key(1));
    }

    #[test]
    fn the_region_is_asked_for_once_and_checked() {
        let srv = Metadata::start(&[]);
        let here = role(&srv);
        for _ in 0..2 {
            assert_eq!(here.region(&curl(), &never), Ok("ap-south-1".into()));
        }
        assert_eq!(srv.log(), [format!("PUT {TOKEN}"), format!("GET {REGION}")]);
        for (status, body) in [(200, "s3cret.example/x"), (404, "s3cret")] {
            srv.say(REGION, status, &[], body);
            let err = role(&srv).region(&curl(), &never).expect_err("no region");
            assert!(err.contains("AWS_REGION") && err.contains("SIMEE_RUNTIME_CACHE_CREDENTIALS") && !err.contains("s3cret"), "{err}");
        }
    }

    /// curl, with a proxy in its environment, writes down how it was called.
    #[cfg(unix)]
    #[test]
    fn no_proxy_is_used_and_no_secret_is_in_curls_arguments() {
        let srv = Metadata::start(&[(1, at(END))]);
        let proxy = crate::fake_http::Server::start(Vec::new());
        let d = sim_core::scratch::Scratch::new("simee-instance-role-args");
        let (program, args) = (d.join("curl"), d.join("args"));
        let script = format!(
            "export http_proxy='{0}' HTTP_PROXY='{0}' ALL_PROXY='{0}'\nprintf '%s\\n' \"$*\" >> '{1}'\nexec '{2}' \"$@\"\n",
            proxy.base,
            args.display(),
            curl().display()
        );
        sim_core::script::write_script(&program, &script);
        let role = role(&srv);
        assert_eq!(key_of(role.credentials(&program, at(START), None, &never)), key(1));
        role.region(&program, &never).expect("region");
        assert_eq!((srv.log().len(), proxy.requests()), (5, Vec::<String>::new()));
        let args = std::fs::read_to_string(args).expect("args");
        assert_eq!(args.lines().count(), 5);
        for line in args.lines() {
            assert!(line.starts_with("-q --noproxy * --proto =http ") && line.contains(" --connect-timeout 1 --max-time "), "{line}");
            assert!(line.contains(" --max-filesize 65536 ") && !line.contains("--location"), "{line}");
            for hidden in HIDDEN.into_iter().chain(["farm-role", "token", "127.0.0.1"]) {
                assert!(!line.contains(hidden), "{line}");
            }
        }
        let left: Vec<_> = std::fs::read_dir(&*d).expect("dir").flatten().map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 2, "no file has an answer: {left:?}");
    }

    #[test]
    fn a_call_that_waits_for_a_refused_one_keeps_what_is_good() {
        let srv = Metadata::start(&[(1, at(END))]);
        let role = role(&srv);
        let first = role.credentials(&curl(), at(START), None, &never).expect("credentials").credentials;
        srv.say(TOKEN, 503, &[], "");
        srv.wait(TOKEN, Duration::from_secs(2));
        let before = srv.log().len();
        std::thread::scope(|s| {
            let asks = s.spawn(|| role.credentials(&curl(), at(START), Some(&first), &never).expect_err("no token"));
            while srv.log().len() == before {
                std::thread::sleep(Duration::from_millis(5));
            }
            let refused_too = s.spawn(|| role.credentials(&curl(), at(START), Some(&first), &never).expect_err("no token"));
            // One near the end of the credentials waits, fails with the first and still has them.
            assert_eq!(key_of(role.credentials(&curl(), at(END - 60), None, &never)), key(1));
            assert_eq!(key_of(role.credentials(&curl(), at(START), None, &never)), key(1));
            assert_eq!(refused_too.join().expect("call"), asks.join().expect("call"));
        });
        assert_eq!(srv.log().len(), before + 1);
    }

    #[test]
    fn a_call_that_waits_gets_the_answer_of_the_one_that_asked() {
        let srv = Metadata::start(&[(1, at(END))]);
        srv.say(TOKEN, 503, &[], "");
        srv.wait(TOKEN, Duration::from_secs(2));
        let role = role(&srv);
        std::thread::scope(|s| {
            let asks = s.spawn(|| role.credentials(&curl(), at(START), None, &never).expect_err("no token"));
            while srv.log().is_empty() {
                std::thread::sleep(Duration::from_millis(5));
            }
            // The first call has the lock.
            let told = role.credentials(&curl(), at(START), None, &never);
            assert_eq!(told.expect_err("the same"), asks.join().expect("call"));
        });
        assert_eq!(srv.log().len(), 1);
    }
}
