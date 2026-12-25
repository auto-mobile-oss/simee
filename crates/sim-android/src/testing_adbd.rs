//! A fake adbd on a loopback port for tests of crates that drive a device through simee's own adb
//! client (`Device::adb_native`): the device side of the handshake of an adbd with
//! `ro.adb.secure=0` (no `AUTH`), `shell,v2`, `shell:`, `exec:` (with `exec:cmd package ... -S <n>`
//! reading its `n` bytes of input, as a streamed install does) and the `sync:` calls a push
//! makes. Shell lines go to a handler the test gives, so one script can stand for the guest behind
//! both this and a fake `adb` binary.
//! `native_tests.rs` holds the full-protocol one (signatures, stalls, drops) for the client's own tests.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use emu_proto::adb_wire::{self as wire, Decoder, Message, ShellPacket, shell_id};

/// What a shell line answers: stdout, stderr, exit status.
pub type Answer = (Vec<u8>, Vec<u8>, u8);

type Handler = dyn Fn(&str, &FakeAdbd) -> Answer + Send + Sync;

/// A fake adbd that runs until the process ends.
#[derive(Clone)]
pub struct FakeAdbd {
    /// The loopback port it listens on.
    pub port: u16,
    /// Every shell line it ran, in order.
    pub shells: Arc<Mutex<Vec<String>>>,
    /// Files pushed to it: path to bytes.
    pub files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    /// The input each streamed `cmd package` command read, in order.
    pub streamed: Arc<Mutex<Vec<Vec<u8>>>>,
}

/// Serves `listener` with a fake adbd that answers each shell line with `handler`.
pub(super) fn serve(listener: TcpListener, handler: impl Fn(&str, &FakeAdbd) -> Answer + Send + Sync + 'static) -> FakeAdbd {
    let adbd = FakeAdbd {
        port: listener.local_addr().expect("addr").port(),
        shells: Arc::default(),
        files: Arc::default(),
        streamed: Arc::default(),
    };
    let handler: Arc<Handler> = Arc::new(handler);
    let served = adbd.clone();
    std::thread::spawn(move || {
        for tcp in listener.incoming().flatten() {
            let (adbd, handler) = (served.clone(), handler.clone());
            std::thread::spawn(move || {
                let _ = Dev { tcp, dec: Decoder::default(), adbd, handler, next: 100 }.serve();
            });
        }
    });
    adbd
}

struct Dev {
    tcp: TcpStream,
    dec: Decoder,
    adbd: FakeAdbd,
    handler: Arc<Handler>,
    next: u32,
}

type Io<T> = Result<T, String>;

impl Dev {
    fn recv(&mut self) -> Io<Message> {
        let mut buf = [0u8; 8192];
        loop {
            if let Some(m) = self.dec.message().map_err(|e| e.to_string())? {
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

    fn run(&self, cmd: &str) -> Answer {
        self.adbd.shells.lock().unwrap_or_else(|p| p.into_inner()).push(cmd.to_owned());
        (self.handler)(cmd, &self.adbd)
    }

    fn serve(mut self) -> Io<()> {
        let cnxn = self.recv()?;
        if cnxn.command != wire::A_CNXN {
            return Err("not a CNXN".into());
        }
        self.send(Message::new(
            wire::A_CNXN,
            wire::VERSION,
            wire::MAX_PAYLOAD,
            "device::ro.product.name=fake;features=shell_v2,cmd,stat_v2",
        ))?;
        loop {
            let open = self.recv()?;
            match open.command {
                wire::A_OPEN => {}
                wire::A_CLSE | wire::A_OKAY => continue,
                other => return Err(format!("{} before OPEN", wire::command_name(other))),
            }
            let service = String::from_utf8_lossy(&open.payload).trim_end_matches('\0').to_owned();
            let (local, remote) = (self.next, open.arg0);
            self.next += 1;
            self.send(Message::new(wire::A_OKAY, local, remote, Vec::new()))?;
            let mut s = Svc { dev: &mut self, local, remote, inbox: Vec::new(), host_closed: false };
            if let Some(cmd) = service.strip_prefix("shell,v2,raw:") {
                s.shell_v2(cmd)?;
            } else if let Some(args) = service.strip_prefix("exec:cmd package ") {
                s.package(args)?;
            } else if let Some(cmd) = service.strip_prefix("shell:").or_else(|| service.strip_prefix("exec:")) {
                let (out, _, _) = s.dev.run(cmd);
                s.write(&out)?;
            } else if service == "sync:" {
                s.sync()?;
            }
            if !s.host_closed {
                self.send(Message::new(wire::A_CLSE, local, remote, Vec::new()))?;
            }
        }
    }
}

/// One open stream.
struct Svc<'a> {
    dev: &'a mut Dev,
    local: u32,
    remote: u32,
    /// Host bytes not yet consumed.
    inbox: Vec<u8>,
    host_closed: bool,
}

impl Svc<'_> {
    fn write(&mut self, bytes: &[u8]) -> Io<()> {
        for chunk in bytes.chunks(wire::MAX_PAYLOAD as usize) {
            self.dev.send(Message::new(wire::A_WRTE, self.local, self.remote, chunk.to_vec()))?;
            loop {
                let m = self.dev.recv()?;
                match m.command {
                    wire::A_OKAY if m.arg1 == self.local => break,
                    wire::A_WRTE => self.take(m)?,
                    other => return Err(format!("{} while writing", wire::command_name(other))),
                }
            }
        }
        Ok(())
    }

    fn take(&mut self, m: Message) -> Io<()> {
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
                other => return Err(format!("{} while reading", wire::command_name(other))),
            }
        }
        Ok(true)
    }

    /// `cmd package <args>`: the `-S <n>` bytes of input it takes read first, then the handler's
    /// answer to the line `cmd package <args>`.
    fn package(&mut self, args: &str) -> Io<()> {
        let size: usize = args.split(' ').skip_while(|a| *a != "-S").nth(1).and_then(|n| n.parse().ok()).unwrap_or(0);
        if !self.need(size)? {
            return Err("closed before its input ended".into());
        }
        let input: Vec<u8> = self.inbox.drain(..size).collect();
        self.dev.adbd.streamed.lock().unwrap_or_else(|p| p.into_inner()).push(input);
        let (mut out, err, _) = self.dev.run(&format!("cmd package {args}"));
        out.extend(err);
        self.write(&out)
    }

    fn shell_v2(&mut self, cmd: &str) -> Io<()> {
        // The client closes stdin first.
        if !self.need(5)? {
            return Err("no close-stdin".into());
        }
        self.inbox.drain(..5);
        let (out, err, code) = self.dev.run(cmd);
        let mut bytes = ShellPacket::encode(shell_id::STDOUT, &out);
        bytes.extend(ShellPacket::encode(shell_id::STDERR, &err));
        bytes.extend(ShellPacket::encode(shell_id::EXIT, &[code]));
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
        if !self.need(len as usize)? {
            return Err("closed in a request".into());
        }
        Ok(self.inbox.drain(..len as usize).collect())
    }

    /// `STAT` and `SEND`, what a push does, and `RECV`, a pull's.
    fn sync(&mut self) -> Io<()> {
        while let Some((id, len)) = self.word()? {
            match &id {
                b"QUIT" => return Ok(()),
                b"STAT" => {
                    let path = String::from_utf8_lossy(&self.data(len)?).into_owned();
                    let (mode, size) = match self.dev.adbd.files.lock().unwrap_or_else(|p| p.into_inner()).get(&path) {
                        Some(bytes) => (0o100_644, bytes.len() as u32),
                        None if path == "/sdcard" || path == "/data/local/tmp" => (0o040_771, 4096),
                        None => (0, 0),
                    };
                    let mut r = b"STAT".to_vec();
                    for w in [mode, size, 1_700_000_000] {
                        r.extend_from_slice(&w.to_le_bytes());
                    }
                    self.write(&r)?;
                }
                b"SEND" => {
                    let spec = String::from_utf8_lossy(&self.data(len)?).into_owned();
                    let path = spec.rsplit_once(',').map_or(spec.as_str(), |(p, _)| p).to_owned();
                    let mut bytes = Vec::new();
                    loop {
                        let Some((id, len)) = self.word()? else { return Err("closed in a SEND".into()) };
                        match &id {
                            b"DATA" => bytes.extend(self.data(len)?),
                            b"DONE" => break,
                            other => return Err(format!("{other:?} in SEND")),
                        }
                    }
                    self.dev.adbd.files.lock().unwrap_or_else(|p| p.into_inner()).insert(path, bytes);
                    self.write(b"OKAY\0\0\0\0")?;
                }
                b"RECV" => {
                    let path = String::from_utf8_lossy(&self.data(len)?).into_owned();
                    let bytes = self.dev.adbd.files.lock().unwrap_or_else(|p| p.into_inner()).get(&path).cloned().unwrap_or_default();
                    for chunk in bytes.chunks(64 << 10) {
                        self.write(&[b"DATA", &(chunk.len() as u32).to_le_bytes()[..], chunk].concat())?;
                    }
                    self.write(b"DONE\0\0\0\0")?;
                }
                other => return Err(format!("sync {other:?}")),
            }
        }
        Ok(())
    }
}
