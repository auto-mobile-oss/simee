//! WHIP over TLS against a server whose certificate comes from a CA of the tests' own, which only
//! the client of a build with the `testing` feature can be told of. `fixtures/tls` is that CA, and a
//! certificate of it for `localhost` and 127.0.0.1 (made with openssl; the CA's key was not kept).

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use common::{BASELINE, FakeServer, Reply, whip_handler};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use simee_rtc::{Error, ProfileLevelId, Publisher, PublisherConfig, PublisherEvent, Sent, WhipClient, WhipOptions};

const WAIT: Duration = Duration::from_secs(10);
const ANSWER: &str = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n";

/// A client that trusts the tests' CA and nothing else.
fn trusting() -> WhipOptions {
    let ca = CertificateDer::from_pem_slice(include_bytes!("fixtures/tls/ca.pem")).expect("the CA");
    WhipOptions { bearer_token: Some("tok".into()), timeout: WAIT, test_ca: Some(ca.to_vec()), ..WhipOptions::default() }
}

fn publish(url: &str, options: WhipOptions) -> Result<simee_rtc::WhipSession, Error> {
    WhipClient::new(url, options).expect("client").publish("v=0\r\n")
}

#[test]
fn publishes_frames_over_https_and_deletes_the_resource() {
    if !simee_rtc::crypto_available() {
        eprintln!("SKIP: no DTLS backend in this build (Linux needs --features rust-crypto)");
        return;
    }
    let (handler, viewers) = whip_handler();
    let server = FakeServer::start_tls(handler);
    let (tx, events) = std::sync::mpsc::channel();
    let config = PublisherConfig {
        profile: ProfileLevelId::CONSTRAINED_BASELINE_3_1,
        whip: trusting(),
        ..PublisherConfig::new(server.url("/live/sim/whip"))
    };
    let mut publisher = Publisher::connect(config, move |e| {
        let _ = tx.send(e);
    })
    .expect("connect");
    assert_eq!(publisher.resource().to_string(), server.url("/whip/session/1"));
    let viewer = viewers.recv_timeout(WAIT).expect("viewer");
    let end = Instant::now() + WAIT;
    while events.recv_timeout(end.saturating_duration_since(Instant::now())).expect("connected") != PublisherEvent::Connected {}
    let units = simee_rtc::h264::access_units(BASELINE);
    for (i, au) in units.iter().enumerate() {
        let au: Vec<u8> = au.iter().flat_map(|n| [&[0, 0, 0, 1][..], n].concat()).collect();
        let sent = publisher.send(&au, Duration::from_millis(100 * i as u64)).expect("send");
        assert!(matches!(sent, Sent::Queued { .. }), "{i}: {sent:?}");
    }
    for i in 0..units.len() {
        viewer.frames.recv_timeout(WAIT).unwrap_or_else(|e| panic!("frame {i}: {e}"));
    }
    publisher.close().expect("close");
    let delete = server.wait_for("DELETE", WAIT).expect("DELETE");
    assert_eq!((delete.path.as_str(), delete.header("authorization")), ("/whip/session/1", Some("Bearer tok")));
}

#[test]
fn a_certificate_nobody_vouches_for_or_of_another_name_gets_no_request() {
    let server = FakeServer::start_tls(|_| Reply::new(201).header("Location", "/s/1").body(ANSWER));
    publish(&server.url("/whip"), trusting()).expect("the CA is trusted");
    assert_eq!(server.requests().len(), 1);
    // Without the tests' CA it is an unknown authority's.
    let public = publish(&server.url("/whip"), WhipOptions { test_ca: None, ..trusting() }).expect_err("unknown authority");
    assert!(matches!(&public, Error::Tls(why) if why.contains("UnknownIssuer") && why.contains("public authority")), "{public}");
    let named = format!("https://other.localhost:{}/whip", server.addr.port());
    let named = publish(&named, trusting()).expect_err("another name");
    assert!(matches!(&named, Error::Tls(why) if why.contains("not valid for name")), "{named}");
    // A server that speaks no TLS, and waits for the end of a request that never comes.
    let plain = FakeServer::start(|_| Reply::new(201));
    let spoken = publish(&plain.url("/whip").replace("http:", "https:"), WhipOptions { timeout: Duration::from_secs(1), ..trusting() });
    assert!(spoken.is_err(), "{spoken:?}");
    assert_eq!((server.requests().len(), plain.requests().len()), (1, 0), "the token was sent to none of them");
}

#[test]
fn https_never_falls_to_plaintext_elsewhere() {
    let server = FakeServer::start_tls(|req| match req.path.as_str() {
        "/away" => Reply::new(307).header("Location", "http://192.0.2.1/whip"),
        _ => Reply::new(201).header("Location", "http://192.0.2.1/s/1").body(ANSWER),
    });
    for path in ["/away", "/elsewhere"] {
        // Not even for a caller that allows plaintext: it has a token.
        for options in [trusting(), WhipOptions { allow_plaintext: true, ..trusting() }] {
            let e = publish(&server.url(path), options).expect_err(path);
            assert!(matches!(e, Error::Insecure(_)), "{path}: {e}");
        }
    }
    assert_eq!(server.requests().len(), 4);
}

/// A server that sends a byte of a TLS record at a time can't hold a request past its deadline.
#[test]
fn a_dripping_handshake_ends_at_the_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().expect("accept");
        let _ = conn.read(&mut [0; 4096]);
        // A handshake record of 16 KB, never finished.
        for byte in [22, 3, 3, 0x40, 0].into_iter().chain(std::iter::repeat(0)) {
            if conn.write_all(&[byte]).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    let started = Instant::now();
    let e = publish(&format!("https://{addr}/whip"), WhipOptions { timeout: Duration::from_millis(600), ..trusting() });
    assert!(matches!(e, Err(Error::Timeout(_))), "{e:?}");
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
}
