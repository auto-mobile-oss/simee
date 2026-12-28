//! The native client against a fake adbd on a loopback port: the device side of the handshake
//! (the token's signature checked with the test key), `shell,v2`, `exec:` and `sync:`, written
//! from adbd's protocol rather than from the client, with `emu_proto::adb_wire`'s framing.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use emu_proto::adb_wire::{self as wire, Decoder, Message, ShellPacket, shell_id};
use rsa::pkcs8::DecodePrivateKey;

use super::*;

const PEM: &str = include_str!("../../testdata/adb-testkey.pem");
const LIMIT: Duration = Duration::from_secs(10);

/// A loopback port that refuses every connection for as long as the returned sockets live: its
/// listener is gone and a connection that used it stays open. No socket listens on it, so a connect
/// is reset on every OS, and while the connection holds the number a `bind(0)` in another test or
/// process is never given it (a port freed by dropping a listener could be, #4534). Hold the sockets
/// to the end of the test. It returns once a connect to the port has been refused. (A socket bound and never listening isn't one: macOS drops the SYN, so
/// a connect times out.)
fn refusing_port() -> ((TcpStream, TcpStream), u16) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
    let (server, _) = listener.accept().expect("accept");
    drop(listener);
    // Tests that are threads of one process fork children (a fake adb binary, say), and a child holds
    // a copy of the listener until it execs: a connect in that gap succeeds. Wait for a refusal.
    let give_up = Instant::now() + Duration::from_secs(10);
    loop {
        let tried = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_secs(3));
        match tried {
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => break,
            other => assert!(Instant::now() < give_up, "port {port} wasn't refused 10 s after its listener was dropped: {other:?}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    ((client, server), port)
}

#[derive(Clone, Copy, Default)]
struct Opts {
    /// Payloads the fake takes, which the client must split its writes to.
    max_payload: u32,
    /// Closes the connection after every stream, as a restarting adbd does.
    one_stream_per_connection: bool,
    /// Refuses every signature (a key the device doesn't know).
    refuse_key: bool,
    /// Lists no `shell_v2`: the old `shell:` service.
    no_shell_v2: bool,
    /// Answers every `SEND` with a `FAIL` (a full data partition).
    fail_send: bool,
    /// Drops the connection in the middle of a `SEND`.
    drop_send: bool,
    /// Stops reading from the host at the first `SEND`, for good.
    stall_send: bool,
    /// Answers `CNXN` with `CNXN`, as an adbd with `ro.adb.secure=0`: no `AUTH`.
    no_auth: bool,
    /// Runs every shell command with the host's `/bin/sh`, as the guest's shell would (for the
    /// lines [`crate::apps::Adb::exec`] builds).
    host_shell: bool,
    /// Ends a `shell,v2` stream with no `EXIT` packet, as an adbd that died mid-command.
    no_exit: bool,
    /// Lists no `cmd` (Android 6 and older): an install pushes the APK instead of streaming it.
    no_cmd: bool,
    /// Lists `abb_exec` (Android 11 and later): `cmd package` without starting `cmd`.
    abb_exec: bool,
    /// Hangs up the whole connection after taking the first guest-socket request, as adbd does
    /// when a write to its transport fails (#4276); later ones are answered.
    drop_first_abstract: bool,
    /// Opens a live logcat, then says nothing more, the host's close included.
    hang_logcat: bool,
    /// Takes one write to a guest socket or a kept shell and never acknowledges it: a guest that hung there.
    hang_write: bool,
}

#[derive(Default)]
struct State {
    files: HashMap<String, (u32, Vec<u8>)>,
    connections: usize,
    services: Vec<String>,
    offered_key: bool,
    /// The APKs streamed into `cmd package install` and accepted.
    installed: Vec<Vec<u8>>,
    /// The payload each connection's `CNXN` offered.
    offered: Vec<u32>,
    /// Guest-socket requests taken, answered or not.
    abstract_requests: usize,
}

struct FakeAdbd {
    port: u16,
    state: Arc<Mutex<State>>,
}

impl FakeAdbd {
    fn start(opts: Opts) -> FakeAdbd {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let state = Arc::new(Mutex::new(State::default()));
        let st = state.clone();
        let public = rsa::PrivateKey::from_pkcs8_pem(PEM).expect("key").to_public_key();
        std::thread::spawn(move || {
            for tcp in listener.incoming() {
                let Ok(tcp) = tcp else { return };
                st.lock().expect("state").connections += 1;
                let (st, public) = (st.clone(), public.clone());
                std::thread::spawn(move || {
                    let _ = Dev { tcp, dec: Decoder::default(), opts, st, next: 100, host_max: wire::MAX_PAYLOAD }.serve(&public);
                });
            }
        });
        FakeAdbd { port, state }
    }

    fn client(&self) -> NativeAdb {
        NativeAdb { key: Some(Arc::new(AdbKey::from_pem(PEM).expect("key"))), ..NativeAdb::new(self.port, "emulator-test", true) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("state")
    }
}

struct Dev {
    tcp: TcpStream,
    dec: Decoder,
    opts: Opts,
    st: Arc<Mutex<State>>,
    next: u32,
    /// The payload the host's `CNXN` offered, which adbd never sends or takes more than.
    host_max: u32,
}

type Io<T> = Result<T, String>;

impl Dev {
    fn recv(&mut self) -> Io<Message> {
        let mut buf = [0u8; 8192];
        loop {
            if let Some(m) = self.dec.message().map_err(|e| e.to_string())? {
                // adbd hangs up on a payload over the smaller of the two `CNXN`s'.
                if m.command == wire::A_WRTE && m.payload.len() > self.max() {
                    return Err(format!("a payload of {} bytes, over {}", m.payload.len(), self.max()));
                }
                return Ok(m);
            }
            let n = self.tcp.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("eof".into());
            }
            self.dec.feed(&buf[..n]);
        }
    }

    fn send(&mut self, m: Message) -> Io<()> {
        self.tcp.write_all(&m.encode()).map_err(|e| e.to_string())
    }

    fn max(&self) -> usize {
        let own = if self.opts.max_payload == 0 { wire::MAX_PAYLOAD } else { self.opts.max_payload };
        own.min(self.host_max) as usize
    }

    fn serve(mut self, public: &rsa::PublicKey) -> Io<()> {
        let cnxn = self.recv()?;
        assert_eq!(cnxn.command, wire::A_CNXN);
        self.host_max = cnxn.arg1;
        self.st.lock().expect("state").offered.push(cnxn.arg1);
        let token: Vec<u8> = (0..wire::TOKEN_SIZE as u8).map(|b| b.wrapping_mul(7)).collect();
        if !self.opts.no_auth {
            self.send(Message::new(wire::A_AUTH, wire::AUTH_TOKEN, 0, token.clone()))?;
        }
        while !self.opts.no_auth {
            let auth = self.recv()?;
            assert_eq!(auth.command, wire::A_AUTH);
            match auth.arg0 {
                wire::AUTH_SIGNATURE => {
                    let scheme = rsa::Pkcs1v15Sign { hash_len: Some(20), prefix: wire::SHA1_DIGEST_INFO.into() };
                    if !self.opts.refuse_key && public.verify(scheme, &token, &auth.payload).is_ok() {
                        break;
                    }
                    self.send(Message::new(wire::A_AUTH, wire::AUTH_TOKEN, 0, token.clone()))?;
                }
                wire::AUTH_RSAPUBLICKEY => {
                    // A device would prompt its user now; this one never answers.
                    self.st.lock().expect("state").offered_key = true;
                    return Ok(());
                }
                other => panic!("AUTH {other}"),
            }
        }
        let mut features = vec![if self.opts.no_shell_v2 { "" } else { "shell_v2" }, "stat_v2"];
        features.extend(self.opts.abb_exec.then_some("abb_exec"));
        features.extend((!self.opts.no_cmd).then_some("cmd"));
        let features = features.into_iter().filter(|f| !f.is_empty()).collect::<Vec<_>>().join(",");
        let banner = format!("device::ro.product.name=fake;features={features}");
        let max = self.max() as u32;
        self.send(Message::new(wire::A_CNXN, wire::VERSION, max, banner))?;
        loop {
            let open = self.recv()?;
            match open.command {
                wire::A_OPEN => {}
                // Closes of streams this side already closed, and acks of nothing.
                wire::A_CLSE | wire::A_OKAY => continue,
                other => panic!("{} before OPEN", wire::command_name(other)),
            }
            let service = String::from_utf8_lossy(&open.payload).trim_end_matches('\0').to_owned();
            self.st.lock().expect("state").services.push(service.clone());
            let (local, remote) = (self.next, open.arg0);
            self.next += 1;
            if service.starts_with("nosuch") {
                self.send(Message::new(wire::A_CLSE, 0, remote, Vec::new()))?;
                continue;
            }
            self.send(Message::new(wire::A_OKAY, local, remote, Vec::new()))?;
            let mut s = Svc { dev: &mut self, local, remote, inbox: Vec::new(), host_closed: false };
            if s.dev.opts.hang_logcat && service.starts_with("exec:'logcat'") {
                // A guest that stopped (paused, or hung): it neither answers nor hangs up.
                std::thread::sleep(Duration::from_secs(60));
                return Ok(());
            } else if s.dev.opts.hang_write && (service == "exec:sh" || service.starts_with("localabstract:")) {
                assert_eq!(s.dev.recv()?.command, wire::A_WRTE);
                // Still connected; the host is the one to hang up.
                while s.dev.recv().is_ok() {}
                return Ok(());
            } else if let Some(cmd) = service.strip_prefix("shell,v2,raw:") {
                s.shell_v2(cmd)?;
            } else if let Some(cmd) = service.strip_prefix("shell:") {
                let (out, _, _) = s.dev.run(cmd);
                s.write(&out)?;
            } else if let Some(args) = service.strip_prefix("exec:cmd package ") {
                s.package(args.split(' ').collect())?;
            } else if let Some(args) = service.strip_prefix("abb_exec:package\0") {
                s.package(args.split('\0').collect())?;
            } else if service == "exec:sh" {
                s.shell_loop()?;
            } else if let Some(path) = service.strip_prefix("exec:cat > ") {
                // What `exec-in` runs: its input until the host closes.
                while s.need(s.inbox.len() + 1)? {}
                let bytes = std::mem::take(&mut s.inbox);
                s.dev.st.lock().expect("state").files.insert(path.to_owned(), (0o600, bytes));
                // As adbd does for a stream the host closed.
                self.send(Message::new(wire::A_CLSE, 0, remote, Vec::new()))?;
                continue;
            } else if let Some(cmd) = service.strip_prefix("exec:") {
                let (out, _, _) = s.dev.run(cmd);
                s.write(&out)?;
            } else if service == "sync:" {
                s.sync()?;
            } else if service == "localabstract:simee-ui" {
                // The UI server: every request frame is answered with a `pong`, until the host closes.
                // A request may come before the ack of the last answer: `write` then took it already (#5022).
                while !s.inbox.is_empty() || s.need(1)? {
                    s.inbox.clear();
                    s.write(&sim_a11y::wire::encode_frame(br#"{"t":"pong","up":7}"#)?)?;
                }
            } else if service.starts_with("localabstract:") {
                // A one-line agent: it reads a line and answers it upper-cased.
                while !s.inbox.contains(&b'\n') && s.need(s.inbox.len() + 1)? {}
                let first = {
                    let mut st = s.dev.st.lock().expect("state");
                    st.abstract_requests += 1;
                    st.abstract_requests == 1
                };
                if s.dev.opts.drop_first_abstract && first {
                    return Err("hung up".into());
                }
                // `@json-agent` answers as the settings agent does: one line of its JSON.
                let answer = if service == "localabstract:json-agent" {
                    "{\"ok\":true,\"value\":\"1\"}\n".to_owned()
                } else {
                    String::from_utf8_lossy(&s.inbox).to_uppercase()
                };
                s.write(answer.as_bytes())?;
            }
            if !s.host_closed {
                self.send(Message::new(wire::A_CLSE, local, remote, Vec::new()))?;
            }
            if self.opts.one_stream_per_connection {
                return Ok(());
            }
        }
    }

    /// The fake device's commands: stdout, stderr, exit status. `sleep` never answers.
    fn run(&self, cmd: &str) -> (Vec<u8>, Vec<u8>, u8) {
        if self.opts.host_shell {
            let out = std::process::Command::new("/bin/sh").args(["-c", cmd]).output().expect("sh");
            return (out.stdout, out.stderr, out.status.code().map_or(255, |c| c as u8));
        }
        let mut st = self.st.lock().expect("state");
        if let Some(rest) = cmd.strip_prefix("echo ") {
            return (format!("{rest}\n").into_bytes(), Vec::new(), 0);
        }
        if let Some(path) = cmd.strip_prefix("pm install -r ") {
            return match st.files.get(path) {
                Some((_, apk)) if apk.starts_with(b"PK") => (b"Success\n".to_vec(), Vec::new(), 0),
                _ => (b"Failure [INSTALL_FAILED_INVALID_APK]\n".to_vec(), Vec::new(), 1),
            };
        }
        if let Some(path) = cmd.strip_prefix("rm -f ") {
            st.files.remove(path);
            return (Vec::new(), Vec::new(), 0);
        }
        if cmd == "sleep" {
            drop(st);
            std::thread::sleep(Duration::from_secs(30));
        }
        (Vec::new(), format!("{cmd}: not found\n").into_bytes(), 127)
    }
}

/// One open stream on the fake.
struct Svc<'a> {
    dev: &'a mut Dev,
    local: u32,
    remote: u32,
    /// Host bytes not yet consumed.
    inbox: Vec<u8>,
    host_closed: bool,
}

impl Svc<'_> {
    /// `sh` reading its input: each line run by the host's shell, until the host closes.
    fn shell_loop(&mut self) -> Io<()> {
        loop {
            while !self.inbox.contains(&b'\n') {
                if !self.need(self.inbox.len() + 1)? {
                    return Ok(());
                }
            }
            let end = self.inbox.iter().position(|b| *b == b'\n').unwrap_or_default();
            let line: Vec<u8> = self.inbox.drain(..=end).collect();
            let (out, _, _) = self.dev.run(String::from_utf8_lossy(&line).trim());
            self.write(&out)?;
        }
    }

    /// Device bytes in the payload size, each after the host's `OKAY` for the last.
    fn write(&mut self, bytes: &[u8]) -> Io<()> {
        for chunk in bytes.chunks(self.dev.max()) {
            self.dev.send(Message::new(wire::A_WRTE, self.local, self.remote, chunk.to_vec()))?;
            loop {
                let m = self.dev.recv()?;
                match m.command {
                    wire::A_OKAY if m.arg1 == self.local => break,
                    wire::A_WRTE => self.take(m)?,
                    other => panic!("{} while writing", wire::command_name(other)),
                }
            }
        }
        Ok(())
    }

    fn take(&mut self, m: Message) -> Io<()> {
        assert_eq!((m.arg0, m.arg1), (self.remote, self.local), "a write for this stream");
        assert!(m.payload.len() <= self.dev.max(), "a write over the device's max payload");
        self.inbox.extend_from_slice(&m.payload);
        self.dev.send(Message::new(wire::A_OKAY, self.local, self.remote, Vec::new()))
    }

    /// At least `n` bytes from the host in `inbox`; false when it closed first.
    fn need(&mut self, n: usize) -> Io<bool> {
        while self.inbox.len() < n {
            let m = self.dev.recv()?;
            match m.command {
                wire::A_WRTE => self.take(m)?,
                wire::A_CLSE => {
                    self.host_closed = true;
                    return Ok(false);
                }
                other => panic!("{} while reading", wire::command_name(other)),
            }
        }
        Ok(true)
    }

    /// `cmd package install ... -S <n>`: `n` bytes of APK from the host, then pm's answer.
    fn package(&mut self, args: Vec<&str>) -> Io<()> {
        assert_eq!(args.first(), Some(&"install"), "{args:?}");
        let size: usize = args.iter().skip_while(|a| **a != "-S").nth(1).expect("-S").parse().expect("size");
        assert!(self.need(size)?, "the whole APK");
        let apk: Vec<u8> = self.inbox.drain(..size).collect();
        let answer: &[u8] = if apk.starts_with(b"PK") {
            self.dev.st.lock().expect("state").installed.push(apk);
            b"Success\n"
        } else {
            b"Failure [INSTALL_FAILED_INVALID_APK: Failed to parse]\n"
        };
        self.write(answer)
    }

    fn shell_v2(&mut self, cmd: &str) -> Io<()> {
        // The client closes stdin first.
        assert!(self.need(5)?, "close-stdin");
        assert_eq!(self.inbox.drain(..5).collect::<Vec<_>>(), ShellPacket::encode(shell_id::CLOSE_STDIN, &[]));
        let (out, err, code) = self.dev.run(cmd);
        let mut bytes = ShellPacket::encode(shell_id::STDOUT, &out);
        bytes.extend(ShellPacket::encode(shell_id::STDERR, &err));
        if !self.dev.opts.no_exit {
            bytes.extend(ShellPacket::encode(shell_id::EXIT, &[code]));
        }
        self.write(&bytes)
    }

    fn word(&mut self) -> Io<Option<([u8; 4], u32)>> {
        if !self.need(8)? {
            return Ok(None);
        }
        let head: Vec<u8> = self.inbox.drain(..8).collect();
        Ok(Some(([head[0], head[1], head[2], head[3]], u32::from_le_bytes([head[4], head[5], head[6], head[7]]))))
    }

    fn data(&mut self, len: u32) -> Io<Vec<u8>> {
        assert!(self.need(len as usize)?, "request data");
        Ok(self.inbox.drain(..len as usize).collect())
    }

    fn sync(&mut self) -> Io<()> {
        while let Some((id, len)) = self.word()? {
            match &id {
                b"QUIT" => return Ok(()),
                b"STAT" => {
                    let path = String::from_utf8(self.data(len)?).expect("path");
                    let (mode, size) = {
                        let st = self.dev.st.lock().expect("state");
                        match st.files.get(&path) {
                            Some((mode, bytes)) => (*mode, bytes.len() as u32),
                            None if path == "/sdcard" || path == "/data/local/tmp" => (0o040_771, 4096),
                            None => (0, 0),
                        }
                    };
                    let mut r = b"STAT".to_vec();
                    for w in [mode, size, 1_700_000_000] {
                        r.extend_from_slice(&w.to_le_bytes());
                    }
                    self.write(&r)?;
                }
                b"SEND" => {
                    let spec = String::from_utf8(self.data(len)?).expect("spec");
                    let (path, mode) = spec.rsplit_once(',').expect("path,mode");
                    if self.dev.opts.stall_send {
                        std::thread::sleep(Duration::from_secs(30));
                    }
                    if self.dev.opts.drop_send {
                        return Err("dropped".into());
                    }
                    let mut bytes = Vec::new();
                    loop {
                        let (id, len) = self.word()?.expect("DATA or DONE");
                        match &id {
                            b"DATA" => {
                                assert!(len as usize <= wire::sync::DATA_MAX);
                                bytes.extend(self.data(len)?);
                            }
                            b"DONE" => break,
                            other => panic!("{other:?} in SEND"),
                        }
                    }
                    if path.starts_with("/system/") || self.dev.opts.fail_send {
                        let msg = b"Read-only file system";
                        let mut r = b"FAIL".to_vec();
                        r.extend_from_slice(&(msg.len() as u32).to_le_bytes());
                        r.extend_from_slice(msg);
                        self.write(&r)?;
                    } else {
                        self.dev.st.lock().expect("state").files.insert(path.into(), (mode.parse().expect("mode"), bytes));
                        self.write(b"OKAY\0\0\0\0")?;
                    }
                }
                b"RECV" => {
                    let path = String::from_utf8(self.data(len)?).expect("path");
                    let file = self.dev.st.lock().expect("state").files.get(&path).map(|f| f.1.clone());
                    let mut r = Vec::new();
                    match file {
                        Some(bytes) => {
                            for c in bytes.chunks(wire::sync::DATA_MAX) {
                                r.extend(wire::sync::data(c));
                            }
                            r.extend_from_slice(b"DONE\0\0\0\0");
                        }
                        None => {
                            r.extend_from_slice(b"FAIL\x07\0\0\0no file");
                        }
                    }
                    self.write(&r)?;
                }
                other => panic!("sync {other:?}"),
            }
        }
        Ok(())
    }
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("simee-native-adb-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    dir
}

#[test]
fn shell_v2_returns_both_streams_and_the_exit_status_on_one_kept_connection() {
    let adbd = FakeAdbd::start(Opts::default());
    let adb = adbd.client();
    let out = adb.shell_output("echo hello", LIMIT).expect("shell");
    assert_eq!((out.stdout.as_slice(), out.stderr.as_slice(), out.exit), (&b"hello\n"[..], &b""[..], Some(0)));
    let out = adb.shell_output("nope", LIMIT).expect("shell");
    assert_eq!((out.stderr.as_slice(), out.exit), (&b"nope: not found\n"[..], Some(127)));
    assert_eq!(adb.shell("echo x", LIMIT), Ok(Ran { ok: true, text: "x\n".into() }));
    assert_eq!(adbd.state().connections, 1, "one handshake for three commands");
    assert_eq!(adbd.state().services[0], "shell,v2,raw:echo hello");
}

#[test]
fn a_device_without_shell_v2_gets_the_old_shell_service() {
    let adbd = FakeAdbd::start(Opts { no_shell_v2: true, ..Opts::default() });
    let out = adbd.client().shell_output("echo old", LIMIT).expect("shell");
    assert_eq!((out.stdout.as_slice(), out.exit), (&b"old\n"[..], Some(0)));
    assert_eq!(adbd.state().services, ["shell:echo old"]);
}

#[test]
fn exec_returns_raw_output() {
    let adbd = FakeAdbd::start(Opts::default());
    assert_eq!(adbd.client().exec_out("echo raw", 64, LIMIT).expect("exec"), b"raw\n");
    let e = adbd.client().exec_out("echo raw", 2, LIMIT).expect_err("over its cap");
    assert!(matches!(&e, OpError::Failed(m) if m.contains("more than the 2 bytes")), "{}", e.message());
}

#[test]
fn push_and_pull_round_trip_a_file_split_to_a_small_max_payload() {
    let adbd = FakeAdbd::start(Opts { max_payload: 4096, ..Opts::default() });
    let adb = adbd.client();
    let dir = scratch("roundtrip");
    let local = dir.join("blob.bin");
    let bytes: Vec<u8> = (0..300_000u32).map(|i| (i * 31 % 251) as u8).collect();
    std::fs::write(&local, &bytes).expect("write");

    let pushed = adb.push(&local, "/data/local/tmp/blob.bin", LIMIT).expect("push");
    assert!(pushed.ok, "{pushed:?}");
    assert!(pushed.text.contains("1 file pushed, 300000 bytes"), "{}", pushed.text);
    let (mode, stored) = adbd.state().files.get("/data/local/tmp/blob.bin").cloned().expect("on the device");
    assert_eq!(stored, bytes);
    assert_eq!(mode & wire::sync::S_IFMT, wire::sync::S_IFREG, "a regular file's mode");

    let back = dir.join("back.bin");
    let pulled = adb.pull("/data/local/tmp/blob.bin", &back, LIMIT).expect("pull");
    assert!(pulled.ok, "{pulled:?}");
    assert_eq!(std::fs::read(&back).expect("read"), bytes);
    assert_eq!(adbd.state().connections, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn push_into_a_directory_and_pull_into_one_use_the_file_name() {
    let adbd = FakeAdbd::start(Opts::default());
    let adb = adbd.client();
    let dir = scratch("dirs");
    std::fs::write(dir.join("note.txt"), b"hi").expect("write");
    assert!(adb.push(&dir.join("note.txt"), "/sdcard", LIMIT).expect("push").ok);
    assert_eq!(adbd.state().files.get("/sdcard/note.txt").map(|f| f.1.clone()), Some(b"hi".to_vec()));
    let into = dir.join("into");
    std::fs::create_dir_all(&into).expect("dir");
    assert!(adb.pull("/sdcard/note.txt", &into, LIMIT).expect("pull").ok);
    assert_eq!(std::fs::read(into.join("note.txt")).expect("pulled"), b"hi");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_copies_say_why_and_leave_no_partial_file() {
    let adbd = FakeAdbd::start(Opts::default());
    let adb = adbd.client();
    let dir = scratch("fail");
    std::fs::write(dir.join("a"), b"x").expect("write");
    let refused = adb.push(&dir.join("a"), "/system/a", LIMIT).expect("ran");
    assert!(!refused.ok && refused.text.contains("Read-only file system"), "{refused:?}");
    let missing = adb.pull("/sdcard/none", &dir.join("none"), LIMIT).expect("ran");
    assert!(!missing.ok && missing.text.contains("does not exist"), "{missing:?}");
    assert!(!dir.join("none").exists());
    // The connection is still good after both.
    assert_eq!(adb.shell("echo ok", LIMIT).map(|r| r.text), Ok("ok\n".into()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_directory_push_or_pull_is_left_to_the_binary() {
    let adbd = FakeAdbd::start(Opts::default());
    let adb = adbd.client();
    let dir = scratch("dirpush");
    assert!(matches!(adb.push(&dir, "/sdcard", LIMIT), Err(OpError::NotRun(_))));
    assert!(matches!(adb.pull("/sdcard", &dir, LIMIT), Err(OpError::NotRun(_))));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn install_pushes_runs_pm_and_removes_the_copy() {
    let adbd = FakeAdbd::start(Opts { no_cmd: true, ..Opts::default() });
    let adb = adbd.client();
    let dir = scratch("install");
    std::fs::write(dir.join("app.apk"), b"PK\x03\x04 an apk").expect("write");
    let ran = adb.install(&dir.join("app.apk"), LIMIT).expect("install");
    assert_eq!(ran, Ran { ok: true, text: "Success\n".into() });
    assert!(adbd.state().files.is_empty(), "the pushed copy is removed");
    let services = adbd.state().services.clone();
    assert!(services.iter().any(|s| s.starts_with("shell,v2,raw:pm install -r /data/local/tmp/simee-install-")), "{services:?}");
    std::fs::write(dir.join("bad.apk"), b"not a zip").expect("write");
    let bad = adb.install(&dir.join("bad.apk"), LIMIT).expect("ran");
    assert!(!bad.ok && bad.text.contains("INSTALL_FAILED_INVALID_APK"), "{bad:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_dead_kept_connection_is_replaced_without_running_twice() {
    let adbd = FakeAdbd::start(Opts { one_stream_per_connection: true, ..Opts::default() });
    let adb = adbd.client();
    for i in 0..3 {
        assert_eq!(adb.shell(&format!("echo {i}"), LIMIT).map(|r| r.text), Ok(format!("{i}\n")));
    }
    assert_eq!(adbd.state().services.len(), 3, "each command ran once");
    assert_eq!(adbd.state().connections, 3);
}

fn apk(dir: &std::path::Path, name: &str, bytes: &[u8]) -> PathBuf {
    std::fs::write(dir.join(name), bytes).expect("write");
    dir.join(name)
}

fn removed(adbd: &FakeAdbd) -> bool {
    adbd.state().services.iter().any(|s| s.starts_with("shell,v2,raw:rm -f /data/local/tmp/simee-install-"))
}

#[test]
fn install_removes_the_copy_after_a_failed_push_a_dropped_one_and_a_failed_pm() {
    let dir = scratch("install-cleanup");
    let adbd = FakeAdbd::start(Opts { fail_send: true, no_cmd: true, ..Opts::default() });
    let ran = adbd.client().install(&apk(&dir, "a.apk", b"PK\x03\x04"), LIMIT).expect("ran");
    assert!(!ran.ok && ran.text.contains("failed to copy"), "{ran:?}");
    assert!(removed(&adbd), "rm after a refused push");

    let adbd = FakeAdbd::start(Opts { drop_send: true, no_cmd: true, ..Opts::default() });
    let err = adbd.client().install(&dir.join("a.apk"), LIMIT).expect_err("dropped");
    assert!(matches!(err, OpError::Failed(_)), "{err:?}");
    assert!(removed(&adbd), "rm after a push that died halfway");

    let adbd = FakeAdbd::start(Opts { no_cmd: true, ..Opts::default() });
    let bad = adbd.client().install(&apk(&dir, "bad.apk", b"nope"), LIMIT).expect("ran");
    assert!(!bad.ok);
    assert!(removed(&adbd), "rm after a failed pm install");
    assert!(adbd.state().files.is_empty());

    // Nothing left the host: no rm.
    let adbd = FakeAdbd::start(Opts::default());
    assert!(matches!(adbd.client().install(&dir.join("missing.apk"), LIMIT), Err(OpError::NotRun(_))));
    assert!(!removed(&adbd));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn install_streams_into_cmd_package_with_no_copy_on_the_device() {
    let dir = scratch("install-stream");
    // An APK past one payload, so the stream takes several writes in the device's size.
    let mut bytes = b"PK\x03\x04".to_vec();
    bytes.resize(3 * 4096 + 17, 7);
    for (opts, service) in [
        (Opts { max_payload: 4096, ..Opts::default() }, format!("exec:cmd package install -r -S {}", bytes.len())),
        (Opts { max_payload: 4096, abb_exec: true, ..Opts::default() }, format!("abb_exec:package\0install\0-r\0-S\0{}", bytes.len())),
    ] {
        let adbd = FakeAdbd::start(opts);
        let ran = adbd.client().install(&apk(&dir, "big.apk", &bytes), LIMIT).expect("install");
        assert_eq!(ran, Ran { ok: true, text: "Success\n".into() });
        assert_eq!(adbd.state().installed, [bytes.clone()], "every byte, once");
        assert_eq!(adbd.state().services.last(), Some(&service));
        assert!(adbd.state().files.is_empty() && !removed(&adbd), "nothing pushed, nothing to remove");

        let bad = adbd.client().install(&apk(&dir, "bad.apk", b"nope"), LIMIT).expect("ran");
        assert!(!bad.ok && bad.text.contains("INSTALL_FAILED_INVALID_APK"), "{bad:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_session_streams_through_the_client() {
    let dir = scratch("session-stream");
    let adbd = FakeAdbd::start(Opts::default());
    let adb = adbd.client();
    let file = apk(&dir, "a.apk", b"PK\x03\x04 an apk").to_string_lossy().into_owned();
    let options = sim_core::android_install::Options { downgrade: true, ..Default::default() };
    assert_eq!(crate::install::install_session(&adb, &[file], &options, LIMIT), Ok(()));
    assert_eq!(adbd.state().services, ["exec:cmd package install -r -d -S 11"]);
    assert_eq!(adbd.state().installed.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Handshaken connections to `adbd` that are dead on our side, put in the pool.
fn pool_dead(adb: &NativeAdb, n: usize) {
    for _ in 0..n {
        let conn = adb.connect(Kind::Calls, Instant::now() + LIMIT).expect("connect");
        let _ = conn.tcp.shutdown(Shutdown::Both);
        adb.give_back(conn);
    }
}

#[test]
fn the_retry_after_a_dead_kept_connection_is_on_a_new_one() {
    let adbd = FakeAdbd::start(Opts::default());
    let adb = adbd.client();
    pool_dead(&adb, 2);
    assert_eq!(adb.shell("echo fresh", LIMIT).map(|r| r.text), Ok("fresh\n".into()));
    assert_eq!(adbd.state().services.len(), 1, "ran once");
    assert_eq!(adbd.state().connections, 3, "two dead ones and a new one");
    let kept = POOL.lock().expect("pool").as_ref().and_then(|p| p.get(&(adb.addr, Kind::Calls)).map(Vec::len)).unwrap_or(0);
    assert_eq!(kept, 1, "the dead ones are gone, the new one kept");
}

// Windows' loopback takes the whole 64 MiB write into its buffers, so the stall needs a peer whose
// window really fills; the push test below covers the deadline there through the fake adbd.
#[test]
#[cfg(not(windows))]
fn a_write_to_a_peer_that_stopped_reading_times_out_at_the_deadline() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let tcp = TcpStream::connect(listener.local_addr().expect("addr")).expect("connect");
    let (_peer, _) = listener.accept().expect("accept");
    let mut conn = Conn { tcp, kind: Kind::Calls, dec: Decoder::default(), device: placeholder() };
    // More than the kernel's buffers hold, and no more: an unoptimized build with coverage takes seconds
    // to encode 64 MiB, so the deadline had passed before the first write.
    let msg = Message::new(wire::A_WRTE, 1, 2, vec![0u8; 16 << 20]);
    let t = Instant::now();
    assert!(msg.encode().len() > 16 << 20);
    let encode = t.elapsed() * 2;
    let t = Instant::now();
    let err = conn.send(&msg, t + encode + Duration::from_millis(300)).expect_err("stalled");
    assert!(matches!(err, IoStop::Timeout), "{}", err.text());
    assert!(t.elapsed() < encode + Duration::from_secs(5), "{:?}, {encode:?} of it to encode twice", t.elapsed());
}

#[test]
fn a_push_to_a_device_that_stops_reading_fails_within_its_deadline() {
    let adbd = FakeAdbd::start(Opts { stall_send: true, ..Opts::default() });
    let dir = scratch("stall");
    let local = apk(&dir, "big.bin", &vec![7u8; 8 << 20]);
    let t = Instant::now();
    let err = adbd.client().push(&local, "/data/local/tmp/big.bin", Duration::from_millis(500)).expect_err("stalled");
    assert!(matches!(&err, OpError::Failed(m) if m.contains("timed out")), "{err:?}");
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unknown_key_is_not_run_and_is_offered_only_without_a_fallback() {
    let adbd = FakeAdbd::start(Opts { refuse_key: true, ..Opts::default() });
    let with_fallback = adbd.client();
    assert!(matches!(with_fallback.shell("echo x", LIMIT), Err(OpError::NotRun(m)) if m.contains("adbkey")));
    assert!(!adbd.state().offered_key, "no prompt on the device when the binary can take over");

    let alone = NativeAdb { fallback: false, ..adbd.client() };
    assert!(matches!(alone.shell("echo x", Duration::from_secs(2)), Err(OpError::NotRun(_))));
    assert!(adbd.state().offered_key, "offered, as adb does");
    assert!(adbd.state().services.is_empty());
}

#[test]
fn a_device_that_asks_for_no_signature_never_reads_or_makes_the_host_key() {
    let adbd = FakeAdbd::start(Opts { no_auth: true, ..Opts::default() });
    let home = scratch("no-auth");
    let android = home.join(".android");
    let adb = NativeAdb { key_dir: Some(android.clone()), ..NativeAdb::new(adbd.port, "emulator-test", true) };
    assert_eq!(adb.shell_output("echo hi", LIMIT).expect("shell").stdout, b"hi\n");
    assert!(!android.exists(), "no key read or made");

    let (_held, port) = refusing_port();
    let nobody = NativeAdb { key_dir: Some(android.clone()), ..NativeAdb::new(port, "emulator-x", true) };
    assert!(matches!(nobody.shell("echo x", LIMIT), Err(OpError::NotRun(_))));
    assert!(!android.exists(), "a refused connect touches no key either");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn an_auth_request_is_signed_with_the_key_in_the_host_key_directory() {
    let adbd = FakeAdbd::start(Opts::default());
    let home = scratch("host-key");
    let android = home.join(".android");
    std::fs::create_dir_all(&android).expect("dir");
    std::fs::write(android.join("adbkey"), PEM).expect("key");
    let adb = NativeAdb { key_dir: Some(android), ..NativeAdb::new(adbd.port, "emulator-test", true) };
    assert_eq!(adb.shell_output("echo hi", LIMIT).expect("signed with the host key").stdout, b"hi\n");
    assert!(!adbd.state().offered_key);
    let _ = std::fs::remove_dir_all(&home);
}

/// What the tests that need "nobody listens" rely on (#4534): a connect to the port is refused at
/// once (not dropped until a timeout, as a bound socket that never listens is on macOS), and no
/// `bind(0)` listener is given the held number.
#[test]
fn a_refusing_port_refuses_at_once_and_is_never_handed_out() {
    let (_held, port) = refusing_port();
    let started = Instant::now();
    let refused = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), LIMIT).expect_err("refused");
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused, "{refused}");
    // Windows retries a refused connect for about two seconds.
    let bound = if cfg!(windows) { Duration::from_secs(5) } else { Duration::from_millis(500) };
    assert!(started.elapsed() < bound, "refused after {:?}", started.elapsed());
    // One at a time: a held listener is a descriptor, and a default macOS shell allows 256.
    for _ in 0..2000 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        assert_ne!(listener.local_addr().expect("addr").port(), port, "handed the held port");
    }
}

#[test]
fn nothing_listening_is_not_run_and_a_refused_service_too() {
    let (_held, port) = refusing_port();
    let nobody = NativeAdb { key: Some(Arc::new(AdbKey::from_pem(PEM).expect("key"))), ..NativeAdb::new(port, "emulator-x", true) };
    assert!(matches!(nobody.shell("echo x", LIMIT), Err(OpError::NotRun(_))));

    let adbd = FakeAdbd::start(Opts::default());
    let refused = adbd.client().open(Kind::Calls, &|_: &Device| "nosuch:".into(), Instant::now() + LIMIT, "nosuch");
    assert!(matches!(refused, Err(OpError::NotRun(_))));
}

#[test]
fn an_exchange_writes_the_request_and_reads_to_the_close_and_nobody_listening_is_none() {
    let adbd = FakeAdbd::start(Opts::default());
    let adb = adbd.client();
    let got = adb.exchange("localabstract:simee-settings", b"{\"op\":\"ping\"}\n", LIMIT).expect("exchange");
    assert_eq!(got.as_deref(), Some(&b"{\"OP\":\"PING\"}\n"[..]));
    assert_eq!(adb.exchange("nosuch:simee-settings", b"x\n", LIMIT).expect("refused"), None, "nothing listens");
    assert_eq!(adbd.state().services, ["localabstract:simee-settings", "nosuch:simee-settings"]);
    assert_eq!(adb.exchange("localabstract:again", b"y\n", LIMIT).expect("again").as_deref(), Some(&b"Y\n"[..]), "the connection was kept");
}

/// #4749: the UI server is reached over simee's own client, with no adb binary at all, and stays
/// connected from one request to the next.
#[test]
fn the_ui_server_is_reached_without_the_adb_binary() {
    let adbd = FakeAdbd::start(Opts::default());
    let native = NativeAdb { fallback: false, ..adbd.client() };
    let adb = crate::apps::Adb { native: Some(native), ..crate::apps::Adb::bound(PathBuf::new(), "emulator-test".into()) };
    let mut ui = adb.ui_connect().expect("connected");
    assert_eq!(ui.device, "emulator-test");
    assert_eq!(ui.ping(), Ok(7));
    assert_eq!(ui.ping(), Ok(7), "one connection, kept");
    assert_eq!(adbd.state().services, ["localabstract:simee-ui"]);
}

/// #4749: so is a screen's dump, whose `exec-out` went to the binary however the device was reached.
#[test]
fn an_exec_out_read_needs_no_adb_binary() {
    let adbd = FakeAdbd::start(Opts::default());
    let native = NativeAdb { fallback: false, ..adbd.client() };
    let adb = crate::apps::Adb { native: Some(native), ..crate::apps::Adb::bound(PathBuf::new(), "emulator-test".into()) };
    assert_eq!(adb.run(&["exec-out", "echo hi"], LIMIT), Ok((true, "hi\n".to_owned())));
    assert_eq!(adbd.state().services, ["exec:echo hi"]);
}

/// #2511: a file written into an app's container went through `adb exec-in`. The device gets every
/// byte, split to its payload size, and the connection is kept for the next command.
#[test]
fn an_exec_in_write_needs_no_adb_binary_and_keeps_its_connection() {
    let adbd = FakeAdbd::start(Opts { max_payload: 4096, ..Opts::default() });
    let native = adbd.client();
    for bytes in [(0..10_000u32).map(|i| i as u8).collect::<Vec<_>>(), Vec::new()] {
        native.exec_in("cat > /data/f", &bytes, LIMIT).expect("exec-in");
        assert_eq!(adbd.state().files["/data/f"].1, bytes);
    }
    assert_eq!(native.exec_out("echo hi", 64, LIMIT).expect("exec"), b"hi\n");
    assert_eq!(adbd.state().connections, 1);
    let ((_, _), port) = refusing_port();
    assert!(matches!(NativeAdb::new(port, "emulator-test", true).exec_in("cat > /x", b"x", LIMIT), Err(OpError::NotRun(_))));
}

/// #4749: a recording's log tap and its clock reads ran `adb logcat` and `adb shell`. Over simee's
/// own client the guest runs them, and stopping one ends its stream.
#[cfg(unix)] // the fake runs commands in the host's `/bin/sh`
#[test]
fn a_live_logcat_and_a_kept_shell_need_no_adb_binary() {
    use crate::guest_clock::{PersistentShell, ShellRunner};
    let adbd = FakeAdbd::start(Opts { host_shell: true, ..Opts::default() });
    let native = NativeAdb { fallback: false, ..adbd.client() };
    let adb = crate::apps::Adb { native: Some(native), ..crate::apps::Adb::bound(PathBuf::new(), "emulator-test".into()) };
    let mut logcat = adb.logcat_stream().expect("logcat");
    logcat.handle.stop();
    logcat.reader.read_to_end(&mut Vec::new()).expect("stopped");
    let mut shell = PersistentShell::start(&adb).expect("shell");
    assert_eq!(shell.run("echo one; echo two"), Ok("one\ntwo\n".to_owned()));
    assert_eq!(shell.run("echo three"), Ok("three\n".to_owned()), "the same shell");
    let services = adbd.state().services.clone();
    assert_eq!(services, ["exec:'logcat' '-v' 'threadtime' '-T' '500' '*:I'", "exec:sh"]);
}

/// Stopping a live logcat ends its reader at once, whether or not the guest answers the close (#5045).
#[test]
fn stopping_a_logcat_ends_its_reader_when_the_guest_hangs() {
    let adbd = FakeAdbd::start(Opts { hang_logcat: true, ..Opts::default() });
    let native = NativeAdb { fallback: false, ..adbd.client() };
    let adb = crate::apps::Adb { native: Some(native), ..crate::apps::Adb::bound(PathBuf::new(), "emulator-test".into()) };
    let crate::logcat::LogcatStream { mut reader, handle } = adb.logcat_stream().expect("logcat");
    let reading = std::thread::spawn(move || reader.read_to_end(&mut Vec::new()).map_err(|e| e.to_string()));
    std::thread::sleep(Duration::from_millis(200));
    assert!(!reading.is_finished(), "the logcat runs until it is stopped");
    handle.stop();
    let stopped = Instant::now();
    while !reading.is_finished() {
        assert!(stopped.elapsed() < Duration::from_secs(5), "the reader outlives the logcat");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Whether every thread of a tunnel ends within `limit`: which of [in, out] did.
fn ended(threads: &[std::thread::JoinHandle<()>; 2], limit: Duration) -> [bool; 2] {
    let until = Instant::now() + limit;
    loop {
        let now = threads.each_ref().map(std::thread::JoinHandle::is_finished);
        if now == [true, true] || Instant::now() >= until {
            return now;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A guest that hangs with a write unacknowledged keeps the tunnel's threads only for the time a
/// write may take, though the caller left bytes behind when it dropped its end (#5061).
#[test]
fn a_tunnel_whose_guest_hangs_on_a_write_ends() {
    let adbd = FakeAdbd::start(Opts { hang_write: true, ..Opts::default() });
    let taken = Duration::from_secs(3);
    let (mut stream, threads) = adbd.client().tunnel_threads("exec:sh", LIMIT, taken).expect("tunnel").expect("listening");
    stream.write_all(b"true").expect("the write the guest hangs on");
    std::thread::sleep(Duration::from_millis(100));
    stream.write_all(b"\necho end\n").expect("the write that waits for it");
    assert_eq!(ended(&threads, Duration::from_millis(100)), [false, false], "a slow guest keeps its tunnel");
    drop(stream);
    assert_eq!(ended(&threads, taken + Duration::from_secs(7)), [true, true], "[in, out] outlive the caller");
}

/// Both threads end when the guest closes first, though the caller still holds its end (#5061).
#[test]
fn a_tunnel_the_guest_closed_ends_while_the_caller_keeps_its_end() {
    let adbd = FakeAdbd::start(Opts::default());
    let (mut stream, threads) = adbd.client().tunnel_threads("localabstract:echo", LIMIT, LIMIT).expect("tunnel").expect("listening");
    stream.write_all(b"hi\n").expect("write");
    let mut back = String::new();
    stream.read_to_string(&mut back).expect("the guest's close ends the read");
    assert_eq!(back, "HI\n");
    assert_eq!(ended(&threads, Duration::from_secs(5)), [true, true], "[in, out] outlive the guest's close");
    drop(stream);
}

#[test]
fn a_tunnel_carries_both_ways_ends_with_the_guest_and_is_none_when_nobody_listens() {
    let adbd = FakeAdbd::start(Opts { max_payload: wire::MAX_PAYLOAD_V1, ..Opts::default() });
    let adb = adbd.client();
    let mut stream = adb.tunnel("localabstract:echo", LIMIT).expect("tunnel").expect("listening");
    let long = format!("{}\n", "x".repeat(100_000));
    stream.write_all(long.as_bytes()).expect("write");
    let mut back = String::new();
    stream.read_to_string(&mut back).expect("the guest's close ends the read");
    assert_eq!(back, long.to_uppercase(), "split to the device's payload, not cut");
    assert!(adb.tunnel("nosuch:echo", LIMIT).expect("refused").is_none());
}

/// #4276: a guest short of memory fails adbd's large writes, and adbd hangs up the connection.
/// Commands and guest sockets run on connections whose payloads stay small; files keep the large
/// ones, on connections of their own.
#[test]
fn commands_and_guest_sockets_offer_small_payloads_and_files_large_ones() {
    let adbd = FakeAdbd::start(Opts::default());
    let adb = adbd.client();
    let long = "x".repeat(100_000);
    let request = format!("{long}\n");
    let reply = adb.exchange("localabstract:simee-settings", request.as_bytes(), LIMIT).expect("answered").expect("listening");
    assert_eq!(reply.len(), request.len(), "a request and a reply over the payload are split, not cut");
    assert_eq!(adb.shell("echo hi", LIMIT).map(|r| r.text), Ok("hi\n".into()));
    assert_eq!(adbd.state().offered, [wire::SMALL_PAYLOAD], "one connection, kept for both");
    let dir = scratch("payloads");
    std::fs::write(dir.join("f"), long).expect("write");
    assert!(adb.push(&dir.join("f"), "/data/local/tmp/f", LIMIT).expect("push").ok);
    assert_eq!(adbd.state().offered, [wire::SMALL_PAYLOAD, wire::MAX_PAYLOAD]);
}

/// #4276: adbd hangs up the whole connection after the agent took the request. The client says
/// the connection dropped (not a timeout, and not that nothing ran); the settings agent's client
/// sends a request that is safe to run twice once more, on a new connection, and gets its answer,
/// and never sends one that isn't (a notification post) again.
#[test]
fn a_connection_dropped_after_the_agent_took_the_request_is_retried_only_when_repeatable() {
    use crate::settings_agent::exchange;
    let read = sim_core::app_ops::Command::DumpNotification.agent_request();
    let post = sim_core::app_ops::Command::Post { tag: "t".into(), title: None, text: "x".into(), picture: None }.agent_request();
    for (request, repeatable) in [(read, true), (post, false)] {
        assert_eq!(sim_core::settings_provider::agent_repeatable(&request), repeatable, "{request}");
        let adbd = FakeAdbd::start(Opts { drop_first_abstract: true, ..Opts::default() });
        let adb = crate::apps::Adb { native: Some(adbd.client()), ..crate::apps::Adb::bound(PathBuf::new(), "emulator-test".into()) };
        let line = format!("{request}\n");
        let mut sends = 0;
        let out = exchange(
            &mut || {
                sends += 1;
                adb.abstract_exchange("json-agent", line.as_bytes(), LIMIT)
            },
            &mut || panic!("the agent serves: no start"),
            &mut || panic!("the agent serves: no stop"),
            repeatable,
        );
        assert_eq!(adbd.state().abstract_requests, sends, "every send reached the agent");
        if repeatable {
            assert_eq!(out.expect("answered on the second connection")["value"], "1");
            assert_eq!((sends, adbd.state().connections), (2, 2), "once more, on a new connection");
        } else {
            let e = out.expect_err("a post is not sent again");
            assert!(e.contains(DROPPED) && e.contains("localabstract:json-agent"), "{e}");
            assert!(!crate::settings_agent::nothing_ran(&e), "it may have run: stock must not run it either");
            assert_eq!(sends, 1);
        }
    }
}

#[test]
fn a_command_past_its_limit_fails_and_its_connection_is_dropped() {
    let adbd = FakeAdbd::start(Opts::default());
    let adb = adbd.client();
    let err = adb.shell("sleep", Duration::from_millis(300)).expect_err("timeout");
    assert!(matches!(&err, OpError::Failed(m) if m.contains("timed out")), "{err:?}");
    assert_eq!(adb.shell("echo after", LIMIT).map(|r| r.text), Ok("after\n".into()));
    assert_eq!(adbd.state().connections, 2, "the timed-out connection wasn't reused");
}

#[test]
fn shell_capture_keeps_each_stream_to_its_cap_and_stops_past_its_time() {
    let adbd = FakeAdbd::start(Opts::default());
    let adb = adbd.client();
    let ran = adb.shell_capture("echo hello", [64, 64], LIMIT, "w").expect("ran");
    assert_eq!((ran.stdout.as_slice(), ran.code, ran.truncated, ran.stopped), (&b"hello\n"[..], Some(0), false, false));
    let ran = adb.shell_capture("nope", [64, 64], LIMIT, "w").expect("ran");
    assert_eq!((ran.stderr.as_slice(), ran.code), (&b"nope: not found\n"[..], Some(127)));
    let ran = adb.shell_capture("echo abcdef", [3, 64], LIMIT, "w").expect("cut");
    assert_eq!((ran.stdout.as_slice(), ran.code, ran.truncated, ran.stopped), (&b"abc"[..], None, true, true));
    let ran = adb.shell_capture("sleep", [64, 64], Duration::from_millis(300), "w").expect("stopped");
    assert!(ran.timed_out && ran.stopped && ran.code.is_none(), "{ran:?}");
    assert_eq!(adb.shell("echo after", LIMIT).map(|r| r.text), Ok("after\n".into()), "a new connection after the dropped ones");
}

#[test]
fn shell_capture_without_an_exit_status_over_shell_v2_is_an_error() {
    let adbd = FakeAdbd::start(Opts { no_exit: true, ..Opts::default() });
    let err = adbd.client().shell_capture("echo hello", [64, 64], LIMIT, "adb shell x").expect_err("died");
    assert!(matches!(&err, OpError::Failed(m) if m.contains("adb shell x") && m.contains("without an exit status")), "{err:?}");
}

#[cfg(unix)]
mod via {
    use super::*;
    use crate::apps::Adb;

    /// A fake `adb` binary that answers `shell` with `binary:` and its command.
    fn fake_binary(dir: &std::path::Path) -> PathBuf {
        let path = dir.join("adb");
        crate::testing::write_script(&path, "shift 2\n[ \"$1\" = shell ] && { echo \"binary: $2\"; exit 0; }\nexit 9\n");
        path
    }

    #[test]
    fn adb_runs_shell_natively_and_falls_back_to_the_binary_only_when_nothing_ran() {
        let dir = scratch("via");
        let adbd = FakeAdbd::start(Opts::default());
        let native = Adb { native: Some(adbd.client()), ..Adb::bound(fake_binary(&dir), "emulator-test".into()) };
        assert_eq!(native.run(&["shell", "echo native"], LIMIT), Ok((true, "native\n".into())));

        let (_held, port) = refusing_port();
        let dead = NativeAdb { key: Some(Arc::new(AdbKey::from_pem(PEM).expect("key"))), ..NativeAdb::new(port, "emulator-test", true) };
        let fallback = Adb { native: Some(dead.clone()), ..Adb::bound(fake_binary(&dir), "emulator-test".into()) };
        assert_eq!(fallback.run(&["shell", "echo x"], LIMIT), Ok((true, "binary: echo x\n".into())));

        let alone = Adb { native: Some(NativeAdb { fallback: false, ..dead }), ..Adb::bound(fake_binary(&dir), "emulator-test".into()) };
        assert!(alone.run(&["shell", "echo x"], LIMIT).is_err(), "SIMEE_ADB=native: no binary");

        // A call phase 1 doesn't move runs the binary even with a native client.
        assert_eq!(native.run(&["get-state"], LIMIT).map(|r| r.0), Ok(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fake `adb` binary that answers `exec-out` with `binary:` and its command, and logs the call.
    fn fake_exec_binary(dir: &std::path::Path) -> PathBuf {
        let path = dir.join("adb-exec");
        let log = dir.join("exec-calls");
        let body =
            format!("echo \"$@\" >> '{}'\nshift 2\n[ \"$1\" = exec-out ] && {{ echo \"binary: $2\"; exit 0; }}\nexit 9\n", log.display());
        crate::testing::write_script(&path, &body);
        path
    }

    #[test]
    fn exec_out_runs_natively_falls_back_only_when_nothing_ran_and_never_after_the_read_started() {
        let dir = scratch("execout");
        let calls = dir.join("exec-calls");
        let adbd = FakeAdbd::start(Opts::default());
        let native = Adb { native: Some(adbd.client()), ..Adb::bound(fake_exec_binary(&dir), "emulator-test".into()) };
        assert_eq!(native.exec_out("echo raw", 64), Ok(b"raw\n".to_vec()));
        assert!(!calls.exists(), "the binary wasn't run when the native client succeeded");

        // Past its cap after the read started: an error from the native client, no second try.
        let err = native.exec_out("echo raw", 2).expect_err("over its cap");
        assert!(err.contains("more than the 2 bytes"), "{err}");
        assert!(!calls.exists(), "no binary after the read started");

        // Nothing listening: the command never ran, so the binary does.
        let (_held, port) = refusing_port();
        let dead = NativeAdb { key: Some(Arc::new(AdbKey::from_pem(PEM).expect("key"))), ..NativeAdb::new(port, "emulator-test", true) };
        let fallback = Adb { native: Some(dead.clone()), ..Adb::bound(fake_exec_binary(&dir), "emulator-test".into()) };
        assert_eq!(fallback.exec_out("cat x", 64), Ok(b"binary: cat x\n".to_vec()));
        assert!(std::fs::read_to_string(&calls).expect("log").contains("exec-out cat x"));

        // SIMEE_ADB=native: no fallback, so the connect failure is the answer.
        let _ = std::fs::remove_file(&calls);
        let alone =
            Adb { native: Some(NativeAdb { fallback: false, ..dead }), ..Adb::bound(fake_exec_binary(&dir), "emulator-test".into()) };
        assert!(alone.exec_out("cat x", 64).is_err());
        assert!(!calls.exists(), "no binary when fallback is off");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fake `adb` binary that logs every call and fails it.
    fn fake_logging_binary(dir: &std::path::Path) -> PathBuf {
        let path = dir.join("adb-log");
        crate::testing::write_script(&path, &format!("echo \"$@\" >> '{}'\nexit 9\n", dir.join("calls").display()));
        path
    }

    #[test]
    fn exec_runs_over_the_native_client_alone_with_no_adb_binary() {
        // `Device::adb_native`'s shape (#2945): the native client, no fallback, no binary.
        let adbd = FakeAdbd::start(Opts { host_shell: true, ..Opts::default() });
        let native =
            Adb { native: Some(NativeAdb { fallback: false, ..adbd.client() }), ..Adb::bound(PathBuf::new(), "emulator-test".into()) };
        let args = ["-c", "printf '%s|' \"$@\"; echo err >&2; exit 3", "sh", "a b", "it's"].map(str::to_owned);
        let out = native.exec("sh", &args, &[], crate::procs::ExecLimits::default()).expect("exec");
        assert_eq!((out.stdout.as_str(), out.stderr.as_str(), out.exit_code), ("a b|it's|", "err\n", Some(3)));
        assert!(out.pid.is_some_and(|p| p > 0) && !out.truncated, "{out:?}");
        assert!(adbd.state().services.iter().any(|s| s.starts_with("shell,v2,raw:")), "it ran over the native client");
    }

    #[test]
    fn exec_with_the_native_client_unreachable_runs_the_binary_only_when_it_may_fall_back() {
        let dir = scratch("execbin");
        let calls = dir.join("calls");
        let (_held, port) = refusing_port();
        let dead = NativeAdb { key: Some(Arc::new(AdbKey::from_pem(PEM).expect("key"))), ..NativeAdb::new(port, "emulator-test", true) };
        let limits = crate::procs::ExecLimits::default();
        let alone = Adb {
            native: Some(NativeAdb { fallback: false, ..dead.clone() }),
            ..Adb::bound(fake_logging_binary(&dir), "emulator-test".into())
        };
        assert!(alone.exec("true", &[], &[], limits).is_err());
        assert!(!calls.exists(), "no binary when fallback is off");
        let fallback = Adb { native: Some(dead), ..Adb::bound(fake_logging_binary(&dir), "emulator-test".into()) };
        assert!(fallback.exec("true", &[], &[], limits).is_err(), "the fake binary fails it");
        assert!(std::fs::read_to_string(&calls).expect("log").contains("-s emulator-test shell"), "nothing ran natively: the binary did");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exec_whose_shell_ended_with_no_exit_status_is_an_error_that_is_never_re_run_or_quotes_env() {
        let dir = scratch("execdied");
        let calls = dir.join("calls");
        let adbd = FakeAdbd::start(Opts { host_shell: true, no_exit: true, ..Opts::default() });
        // fallback is on: a native run that started and failed must still not reach the binary.
        let adb = Adb { native: Some(adbd.client()), ..Adb::bound(fake_logging_binary(&dir), "emulator-test".into()) };
        let env = [("TOKEN".to_owned(), "s3cr3t-value".to_owned())];
        let err = adb.exec("true", &["argsecret".to_owned()], &env, crate::procs::ExecLimits::default()).expect_err("no exit status");
        assert!(err.contains("without an exit status"), "{err}");
        assert!(!err.contains("s3cr3t-value") && !err.contains("argsecret"), "names the program only: {err}");
        assert!(err.contains("shell true"), "{err}");
        assert!(!calls.exists(), "the binary never re-ran a native run that started");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failure_after_the_command_started_is_not_retried_through_the_binary() {
        let dir = scratch("noretry");
        let adbd = FakeAdbd::start(Opts::default());
        let adb = Adb { native: Some(adbd.client()), ..Adb::bound(fake_binary(&dir), "emulator-test".into()) };
        let err = adb.run(&["shell", "sleep"], Duration::from_millis(300)).expect_err("timeout");
        assert!(err.contains("timed out") && !err.contains("binary"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn kept_connections_are_capped_per_port() {
    let adbd = FakeAdbd::start(Opts::default());
    let adb = adbd.client();
    let ran = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for i in 0..8 {
            let (adb, ran) = (&adb, &ran);
            s.spawn(move || {
                assert_eq!(adb.shell(&format!("echo {i}"), LIMIT).map(|r| r.text), Ok(format!("{i}\n")));
                ran.fetch_add(1, Ordering::Relaxed);
            });
        }
    });
    assert_eq!(ran.load(Ordering::Relaxed), 8);
    let kept = POOL.lock().expect("pool").as_ref().and_then(|p| p.get(&(adb.addr, Kind::Calls)).map(Vec::len)).unwrap_or(0);
    assert!(kept <= POOLED, "{kept} kept");
}

/// Against a running emulator: `SIMEE_E2E_ADB_PORT=5721 SIMEE_E2E_ADB_SERIAL=emulator-5720 cargo
/// test -p simee-android --lib adb::native::tests::device -- --ignored --nocapture`. A 10 MiB push
/// and pull round trip with the user's key, then the median of 20 `shell echo`s three ways (kept
/// connection, a new connection each, the `adb` binary when `SIMEE_E2E_ADB` names one). Informal:
/// not a published number.
#[test]
#[ignore = "needs a running emulator"]
fn device() {
    let port: u16 = std::env::var("SIMEE_E2E_ADB_PORT").expect("SIMEE_E2E_ADB_PORT").parse().expect("port");
    let serial = std::env::var("SIMEE_E2E_ADB_SERIAL").unwrap_or_else(|_| format!("emulator-{}", port - 1));
    let adb = NativeAdb::new(port, &serial, false);
    assert_eq!(adb.shell("echo hello", LIMIT).map(|r| r.text), Ok("hello\n".into()));
    let out = adb.shell_output("echo out; echo err >&2; exit 3", LIMIT).expect("shell");
    assert_eq!((out.stdout.as_slice(), out.stderr.as_slice(), out.exit), (&b"out\n"[..], &b"err\n"[..], Some(3)));

    let dir = scratch("device");
    let bytes: Vec<u8> = (0..10u32 << 20).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    std::fs::write(dir.join("ten.bin"), &bytes).expect("write");
    let t = Instant::now();
    let pushed = adb.push(&dir.join("ten.bin"), "/data/local/tmp/l2237-ten.bin", LIMIT).expect("push");
    let push_ms = t.elapsed().as_secs_f64() * 1e3;
    assert!(pushed.ok, "{pushed:?}");
    let t = Instant::now();
    let pulled = adb.pull("/data/local/tmp/l2237-ten.bin", &dir.join("back.bin"), LIMIT).expect("pull");
    let pull_ms = t.elapsed().as_secs_f64() * 1e3;
    assert!(pulled.ok, "{pulled:?}");
    assert_eq!(std::fs::read(dir.join("back.bin")).expect("read"), bytes, "10 MiB round trip");
    assert_eq!(adb.shell("rm /data/local/tmp/l2237-ten.bin && echo gone", LIMIT).map(|r| r.text), Ok("gone\n".into()));
    let _ = std::fs::remove_dir_all(&dir);
    println!("native: 10 MiB push {push_ms:.0} ms, pull {pull_ms:.0} ms");

    let median = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let time = |f: &dyn Fn()| {
        median(
            (0..20)
                .map(|_| {
                    let t = Instant::now();
                    f();
                    t.elapsed().as_secs_f64() * 1e3
                })
                .collect(),
        )
    };
    let kept = time(&|| assert!(adb.shell("echo x", LIMIT).expect("shell").ok));
    let fresh = time(&|| {
        POOL.lock().expect("pool").as_mut().map(|p| p.remove(&(adb.addr, Kind::Calls)));
        assert!(adb.shell("echo x", LIMIT).expect("shell").ok);
    });
    println!("native shell echo: kept connection {kept:.2} ms, new connection {fresh:.2} ms (median of 20)");
    if let Ok(bin) = std::env::var("SIMEE_E2E_ADB") {
        let binary = time(&|| {
            let out = std::process::Command::new(&bin).args(["-s", &serial, "shell", "echo", "x"]).output().expect("adb");
            assert!(out.status.success());
        });
        println!("adb binary shell echo: {binary:.2} ms (median of 20)");
    }
}
