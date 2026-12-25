//! The head unit against a fake phone in the same process: the phone's side is written here from
//! the protocol's description (a TLS *server* that requires a client certificate chaining to its
//! own anchor, like the real app), over an in-memory stream. No device, no network, no Google key
//! material: the test's authority is generated per run.

#![cfg(all(feature = "tls", not(any(simee_no_apple_sdk, simee_no_cross_c))))]
#![allow(clippy::unwrap_used)]
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair};
use rustls::RootCertStore;
use rustls::ServerConnection;
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use simee_aap::Error;
use simee_aap::control::{self, Control, Event, id};
use simee_aap::credentials::{CERT_VAR, KEY_VAR, Source};
use simee_aap::discovery::{Identity, ServiceDiscovery, channel as ch};
use simee_aap::frame::{Assembler, CONTROL, ENCRYPTED, Frame, FrameReader, Message, split};
use simee_aap::proto::{self, Reader, Value, Writer};
use simee_aap::session::Connection;
use simee_aap::tls::Credentials;

// ---- an in-memory duplex stream -------------------------------------------------------------

struct Pipe {
    tx: Sender<Vec<u8>>,
    rx: Receiver<Vec<u8>>,
    pending: Vec<u8>,
}

fn pipe() -> (Pipe, Pipe) {
    let (a_tx, b_rx) = channel();
    let (b_tx, a_rx) = channel();
    (Pipe { tx: a_tx, rx: a_rx, pending: vec![] }, Pipe { tx: b_tx, rx: b_rx, pending: vec![] })
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.pending.is_empty() {
            match self.rx.recv_timeout(Duration::from_secs(20)) {
                Ok(v) => self.pending = v,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(0),
                Err(_) => return Err(std::io::ErrorKind::TimedOut.into()),
            }
        }
        let n = buf.len().min(self.pending.len());
        buf[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.tx.send(buf.to_vec()).map_err(|_| std::io::ErrorKind::BrokenPipe)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// ---- certificates: the phone's anchor and what chains to it -----------------------------------

struct Pki {
    anchor: CertificateDer<'static>,
    anchor_issuer: (CertificateParams, KeyPair),
}

fn named(cn: &str) -> CertificateParams {
    let mut p = CertificateParams::new(vec![]).unwrap();
    p.distinguished_name = DistinguishedName::new();
    p.distinguished_name.push(DnType::CommonName, cn);
    p
}

impl Pki {
    fn new() -> Self {
        let mut params = named("test anchor");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let anchor = params.self_signed(&key).unwrap().der().clone();
        Self { anchor, anchor_issuer: (params, key) }
    }

    /// A head unit certificate the anchor signed, as PEM.
    fn issue(&self) -> Credentials {
        let key = KeyPair::generate().unwrap();
        let issuer = Issuer::from_params(&self.anchor_issuer.0, &self.anchor_issuer.1);
        let cert = named("head unit").signed_by(&key, &issuer).unwrap();
        Credentials::from_pem(cert.pem().as_bytes(), key.serialize_pem().as_bytes()).unwrap()
    }
}

/// A self-signed head unit certificate: what a project that isn't trusted would have.
fn self_signed() -> Credentials {
    let key = KeyPair::generate().unwrap();
    let cert = named("untrusted head unit").self_signed(&key).unwrap();
    Credentials::from_pem(cert.pem().as_bytes(), key.serialize_pem().as_bytes()).unwrap()
}

// ---- the fake phone -----------------------------------------------------------------------------

struct Phone {
    io: Pipe,
    frames: FrameReader,
    asm: Assembler,
    tls: ServerConnection,
}

impl Phone {
    fn new(io: Pipe, pki: &Pki) -> Self {
        let provider = Arc::new(aws_lc_rs::default_provider());
        let mut roots = RootCertStore::empty();
        roots.add(pki.anchor.clone()).unwrap();
        let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone()).build().unwrap();
        let key = KeyPair::generate().unwrap();
        let cert = named("phone").self_signed(&key).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![cert.der().clone()], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())))
            .unwrap();
        Self { io, frames: FrameReader::default(), asm: Assembler::default(), tls: ServerConnection::new(Arc::new(config)).unwrap() }
    }

    fn frame(&mut self) -> Option<Frame> {
        loop {
            if let Some(f) = self.frames.next_frame().unwrap() {
                return Some(f);
            }
            let mut buf = [0u8; 8192];
            match self.io.read(&mut buf).unwrap() {
                0 => return None,
                n => self.frames.push(&buf[..n]),
            }
        }
    }

    fn plain(&mut self) -> Message {
        loop {
            let f = self.frame().expect("the head unit hung up");
            assert!(!f.encrypted(), "a plain message was expected");
            if let Some(m) = self.asm.push(f).unwrap() {
                return m;
            }
        }
    }

    fn send_plain(&mut self, m: &Message) {
        for f in split(m) {
            self.io.write_all(&f.encode()).unwrap();
        }
    }

    fn flush_tls(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while self.tls.wants_write() {
            self.tls.write_tls(&mut out).unwrap();
        }
        out
    }

    /// Version exchange and TLS handshake as the phone sees them; `Err` when the TLS layer refuses
    /// the head unit (the phone then hangs up, as the real app does).
    fn accept(&mut self, version_status: u16) -> Result<(), String> {
        let request = self.plain();
        assert_eq!(request.id().unwrap(), id::VERSION_REQUEST);
        assert_eq!(request.body(), [0, 1, 0, 1], "version 1.1 is offered first");
        let mut body = vec![0, 1, 0, 1];
        body.extend_from_slice(&version_status.to_be_bytes());
        self.send_plain(&Message::new(0, 0, id::VERSION_RESPONSE, &body));
        if version_status != 0 {
            return Ok(());
        }
        while self.tls.is_handshaking() {
            let m = self.plain();
            assert_eq!(m.id().unwrap(), id::SSL_HANDSHAKE);
            let mut body = m.body();
            while !body.is_empty() {
                self.tls.read_tls(&mut body).unwrap();
                if let Err(e) = self.tls.process_new_packets() {
                    // Send the alert, then hang up.
                    let alert = self.flush_tls();
                    if !alert.is_empty() {
                        self.send_plain(&control::ssl_handshake(&alert));
                    }
                    return Err(e.to_string());
                }
            }
            let flight = self.flush_tls();
            if !flight.is_empty() {
                self.send_plain(&control::ssl_handshake(&flight));
            }
        }
        let tail = self.flush_tls();
        if !tail.is_empty() {
            self.send_plain(&control::ssl_handshake(&tail));
        }
        let auth = self.plain();
        assert_eq!(auth.id().unwrap(), id::AUTH_COMPLETE);
        assert_eq!(auth.body(), [0x08, 0], "the head unit reports success");
        Ok(())
    }

    fn send(&mut self, m: &Message) {
        for mut f in split(m) {
            if f.encrypted() {
                self.tls.writer().write_all(&f.payload).unwrap();
                f.payload = self.flush_tls();
            }
            self.io.write_all(&f.encode()).unwrap();
        }
    }

    /// One frame as given: encrypted when it says so, with whatever header the test wants.
    fn send_frame(&mut self, mut f: Frame) {
        if f.encrypted() {
            self.tls.writer().write_all(&f.payload).unwrap();
            f.payload = self.flush_tls();
        }
        self.io.write_all(&f.encode()).unwrap();
    }

    fn recv(&mut self) -> Message {
        loop {
            let mut f = self.frame().expect("the head unit hung up");
            if f.encrypted() {
                let mut rest = f.payload.as_slice();
                while !rest.is_empty() {
                    self.tls.read_tls(&mut rest).unwrap();
                    self.tls.process_new_packets().unwrap();
                }
                let mut plain = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    match self.tls.reader().read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => plain.extend_from_slice(&buf[..n]),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) => panic!("{e}"),
                    }
                }
                f.payload = plain;
            }
            if let Some(m) = self.asm.push(f).unwrap() {
                return m;
            }
        }
    }
}

fn open_request(channel: u8) -> Message {
    let mut w = Writer::new();
    w.uint(1, 0).uint(2, u64::from(channel));
    Message::new(channel, ENCRYPTED | CONTROL, id::CHANNEL_OPEN_REQUEST, &w.finish())
}

fn control_state() -> Control {
    Control::new(ServiceDiscovery::standard(Identity::simee()))
}

// ---- the tests ----------------------------------------------------------------------------------

#[test]
fn a_phone_that_trusts_the_certificate_gets_a_full_session() {
    let pki = Pki::new();
    let creds = pki.issue();
    let (head_io, phone_io) = pipe();
    let phone = std::thread::spawn(move || {
        let mut phone = Phone::new(phone_io, &pki);
        phone.accept(0).expect("the phone accepts a certificate from its anchor");

        // Service discovery.
        phone.send(&Message::new(0, ENCRYPTED, id::SERVICE_DISCOVERY_REQUEST, &[]));
        let response = phone.recv();
        assert_eq!(response.id().unwrap(), id::SERVICE_DISCOVERY_RESPONSE);
        let channels = Reader::new(response.body()).filter_map(|f| match f.unwrap() {
            (1, Value::Bytes(b)) => proto::find_uint(b, 1).unwrap(),
            _ => None,
        });
        assert_eq!(channels.collect::<Vec<_>>(), [2, 3, 1]);

        // Ping, then the channels.
        let mut ping = Writer::new();
        ping.int(1, 42);
        phone.send(&Message::new(0, ENCRYPTED, id::PING_REQUEST, &ping.finish()));
        let pong = phone.recv();
        assert_eq!((pong.id().unwrap(), proto::find_uint(pong.body(), 1).unwrap()), (id::PING_RESPONSE, Some(42)));
        phone.send(&open_request(ch::VIDEO));
        let opened = phone.recv();
        assert_eq!((opened.channel, opened.id().unwrap(), opened.body()), (ch::VIDEO, id::CHANNEL_OPEN_RESPONSE, &[0x08, 0][..]));
        phone.send(&open_request(ch::MEDIA_AUDIO));
        assert_eq!(phone.recv().body(), [0x08, 1], "a channel the head unit doesn't offer");

        // A message bigger than a frame, both ways, through the encrypted frame-by-frame path.
        let big: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        phone.send(&Message::new(ch::VIDEO, ENCRYPTED, 0x8001, &big));
        let echoed = phone.recv();
        assert_eq!((echoed.channel, echoed.id().unwrap()), (ch::VIDEO, 0x8002));
        assert_eq!(echoed.body(), big);

        phone.send(&Message::new(0, ENCRYPTED, id::SHUTDOWN_REQUEST, &[0x08, 1]));
        assert_eq!(phone.recv().id().unwrap(), id::SHUTDOWN_RESPONSE);
    });

    let mut head = Connection::connect(head_io, &creds, control::VERSION).expect("connect");
    let mut state = control_state();
    assert_eq!(head.pump(&mut state).unwrap(), Event::Discovered);
    assert_eq!(head.pump(&mut state).unwrap(), Event::ChannelOpened(ch::VIDEO));
    assert_eq!(head.pump(&mut state).unwrap(), Event::ChannelRefused(ch::MEDIA_AUDIO));
    // The big message arrives whole; send it back under another id.
    let big = head.recv().unwrap();
    assert_eq!((big.channel, big.id().unwrap(), big.body().len()), (ch::VIDEO, 0x8001, 70_000));
    head.send(&Message::new(ch::VIDEO, ENCRYPTED, 0x8002, big.body())).unwrap();
    assert_eq!(head.pump(&mut state).unwrap(), Event::Shutdown);
    phone.join().unwrap();
}

#[test]
fn a_phone_refuses_a_certificate_that_does_not_chain_to_its_anchor() {
    let pki = Pki::new();
    let (head_io, phone_io) = pipe();
    let phone = std::thread::spawn(move || Phone::new(phone_io, &pki).accept(0));
    let err = match Connection::connect(head_io, &self_signed(), control::VERSION) {
        Ok(_) => panic!("connected with an untrusted certificate"),
        Err(e) => e,
    };
    assert!(matches!(err, Error::Tls(_)), "{err}");
    assert!(phone.join().unwrap().is_err(), "the phone's TLS layer refused it");
}

#[test]
fn a_version_the_phone_refuses_is_reported() {
    let pki = Pki::new();
    let creds = pki.issue();
    let (head_io, phone_io) = pipe();
    let phone = std::thread::spawn(move || Phone::new(phone_io, &pki).accept(0xffff));
    let err = Connection::connect(head_io, &creds, control::VERSION).err().expect("a refusal");
    assert!(matches!(err, Error::VersionMismatch { major: 1, minor: 1 }), "{err}");
    phone.join().unwrap().unwrap();
}

#[test]
fn a_phone_that_hangs_up_mid_handshake_is_named_as_a_certificate_refusal() {
    let pki = Pki::new();
    let creds = pki.issue();
    let (head_io, mut phone_io) = pipe();
    let phone = std::thread::spawn(move || {
        let mut frames = FrameReader::default();
        let mut buf = [0u8; 64];
        let n = phone_io.read(&mut buf).unwrap();
        frames.push(&buf[..n]);
        let request = frames.next_frame().unwrap().expect("the version request");
        assert_eq!(request.payload[..2], [0, 1]);
        let response = Message::new(0, 0, id::VERSION_RESPONSE, &[0, 1, 0, 1, 0, 0]);
        phone_io.write_all(&split(&response)[0].encode()).unwrap();
        // Dropping the pipe is the hang-up.
    });
    let err = Connection::connect(head_io, &creds, control::VERSION).err().expect("an error");
    assert!(err.to_string().contains("didn't accept the certificate"), "{err}");
    phone.join().unwrap();
}

#[test]
fn credentials_load_from_the_files_the_environment_names() {
    let dir = std::env::temp_dir().join(format!("simee-aap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = KeyPair::generate().unwrap();
    let cert = named("head unit").self_signed(&key).unwrap();
    std::fs::write(dir.join("c.pem"), cert.pem()).unwrap();
    std::fs::write(dir.join("k.pem"), key.serialize_pem()).unwrap();
    let (c, k) = (dir.join("c.pem").display().to_string(), dir.join("k.pem").display().to_string());
    let source = Source::from_env(|n| match n {
        CERT_VAR => Some(c.clone()),
        KEY_VAR => Some(k.clone()),
        _ => None,
    })
    .unwrap();
    assert!(Credentials::load(&source).is_ok());
    let missing = Source { cert: dir.join("nope.pem"), key: source.key.clone() };
    let err = Credentials::load(&missing).err().expect("an error").to_string();
    assert!(err.contains("nope.pem"), "{err}");
    std::fs::write(dir.join("empty.pem"), "").unwrap();
    assert!(Credentials::load(&Source { cert: dir.join("empty.pem"), key: source.key }).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

// ---- a hostile phone ------------------------------------------------------------------------

/// Connects a head unit to a phone that, once the session is up, runs `hostile`; returns what the
/// head unit's next `recv` said.
fn hostile_phone(hostile: impl FnOnce(&mut Phone) + Send + 'static) -> Result<Message, Error> {
    let pki = Pki::new();
    let creds = pki.issue();
    let (head_io, phone_io) = pipe();
    let phone = std::thread::spawn(move || {
        let mut phone = Phone::new(phone_io, &pki);
        phone.accept(0).unwrap();
        hostile(&mut phone);
        // Dropping the phone ends the stream, so a head unit that kept reading would see it.
    });
    let mut head = Connection::connect(head_io, &creds, control::VERSION).expect("connect");
    let got = head.recv();
    phone.join().unwrap();
    got
}

fn encrypted_frame(channel: u8, flags: u8, total: Option<u32>, payload: &[u8]) -> Frame {
    Frame { channel, flags: flags | ENCRYPTED, total, payload: payload.to_vec() }
}

#[test]
fn bytes_after_close_notify_end_the_session_instead_of_spinning() {
    let got = hostile_phone(|phone| {
        phone.tls.send_close_notify();
        let alert = phone.flush_tls();
        phone.io.write_all(&Frame { channel: 0, flags: 3 | ENCRYPTED, total: None, payload: alert }.encode()).unwrap();
        // More encrypted-looking bytes after the close.
        phone
            .io
            .write_all(&Frame { channel: 0, flags: 3 | ENCRYPTED, total: None, payload: vec![0x17, 3, 3, 0, 5, 1, 2, 3, 4, 5] }.encode())
            .unwrap();
    });
    assert!(matches!(got, Err(Error::Protocol(_))), "{got:?}");
}

#[test]
fn a_bad_record_is_a_tls_error() {
    let got = hostile_phone(|phone| {
        let garbage = vec![0x17, 3, 3, 0, 20, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9];
        phone.io.write_all(&Frame { channel: 0, flags: 3 | ENCRYPTED, total: None, payload: garbage }.encode()).unwrap();
    });
    assert!(matches!(got, Err(Error::Tls(_))), "{got:?}");
}

#[test]
fn a_message_over_the_limit_is_refused() {
    let got = hostile_phone(|phone| {
        let total = simee_aap::frame::MAX_MESSAGE as u32 + 1;
        phone.send_frame(encrypted_frame(3, 1, Some(total), &[0, 1, 2, 3]));
    });
    assert!(matches!(got, Err(Error::Protocol(_))), "{got:?}");
}

#[test]
fn a_plain_frame_after_the_handshake_is_refused() {
    let got = hostile_phone(|phone| {
        phone.io.write_all(&Frame { channel: 0, flags: 3, total: None, payload: vec![0, 0x0b, 0x08, 1] }.encode()).unwrap();
    });
    assert!(matches!(got, Err(Error::Protocol(_))), "{got:?}");
}

#[test]
fn a_plain_continuation_cannot_join_an_encrypted_message() {
    let got = hostile_phone(|phone| {
        phone.send_frame(encrypted_frame(3, 1, Some(10), &[0, 1, 2, 3]));
        // The rest arrives plain: the head unit refuses the frame itself before it gets there.
        phone.io.write_all(&Frame { channel: 3, flags: 2, total: None, payload: vec![4; 6] }.encode()).unwrap();
    });
    assert!(matches!(got, Err(Error::Protocol(_))), "{got:?}");
}
