//! The adb wire protocol's host side, as pure logic (#2237): what `sim-android`'s native adb
//! transport sends and reads, with no socket in sight, so every byte is tested here.
//!
//! - Messages: a 24-byte little-endian header (command, two arguments, payload length, payload
//!   checksum, the command's complement) and a payload ([`Message`], [`Decoder`]).
//! - The connection's handshake: `CNXN`, then `AUTH` with the host's RSA key when the device asks
//!   (the device's token signed; if it refuses that, the public key offered, which a device shows
//!   the user), then the device's `CNXN` with its banner ([`Handshake`]).
//! - One stream on a connection: `OPEN`, `OKAY`, `WRTE` (one unacknowledged write each way),
//!   `CLSE` ([`Stream`]).
//! - The services' own framing inside a stream: `shell,v2` packets ([`ShellPacket`]) and the
//!   `sync:` file protocol ([`sync`]).
//! - The public key line `~/.android/adbkey.pub` holds ([`public_key_line`]): Android's
//!   `RSAPublicKey` structure in base64, which needs a little arbitrary-precision arithmetic.
//!
//! emu's device side (`emu-vmm`'s `pipe/adb.rs`) forwards these bytes to the guest's adbd
//! without reading them, so there is no device-side framing to share.

pub const A_SYNC: u32 = 0x434e_5953;
pub const A_CNXN: u32 = 0x4e58_4e43;
pub const A_OPEN: u32 = 0x4e45_504f;
pub const A_OKAY: u32 = 0x5941_4b4f;
pub const A_CLSE: u32 = 0x4553_4c43;
pub const A_WRTE: u32 = 0x4554_5257;
pub const A_AUTH: u32 = 0x4854_5541;
pub const A_STLS: u32 = 0x534c_5453;

/// The protocol version simee speaks: the one that lets either side skip payload checksums.
pub const VERSION: u32 = 0x0100_0001;
/// Versions below this one need every payload's checksum checked.
pub const VERSION_SKIP_CHECKSUM: u32 = 0x0100_0001;
/// The largest payload adb has, since 2016: the most simee's decoder accepts.
pub const MAX_PAYLOAD: u32 = 1024 * 1024;
/// The payload a host may offer in its `CNXN`, in place of [`MAX_PAYLOAD`], for replies that must
/// survive a guest short of memory (#4276); adbd then sends and takes no more than this on that
/// connection. adbd writes each payload to its vsock in one call, which the guest kernel copies
/// into buffers of up to 64 KiB of contiguous memory. While a framework restarts those allocations
/// fail (`ENOMEM`), and adbd answers a failed write by hanging up the whole connection, with every
/// reply on it. This much, with the packet's own headers, fits the largest allocation the kernel
/// keeps retrying (order 3, 32 KiB) rather than failing. Bulk transfers are faster without it.
pub const SMALL_PAYLOAD: u32 = 31 * 1024;
/// The largest payload any version must accept: what is sent before the device's `CNXN` says more.
pub const MAX_PAYLOAD_V1: u32 = 4 * 1024;

/// `AUTH`'s first argument.
pub const AUTH_TOKEN: u32 = 1;
pub const AUTH_SIGNATURE: u32 = 2;
pub const AUTH_RSAPUBLICKEY: u32 = 3;
/// The token a device sends is this long; it is signed as a SHA-1 digest.
pub const TOKEN_SIZE: usize = 20;

/// The features simee's host banner claims: only what this module speaks.
pub const HOST_FEATURES: &[&str] = &["shell_v2", "cmd", "stat_v2"];

const HEADER: usize = 24;

/// What went wrong reading the wire. Any of these ends the connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireError {
    /// The header's magic isn't the complement of its command: not adb, or out of step.
    BadMagic {
        command: u32,
        magic: u32,
    },
    /// A payload longer than the agreed maximum.
    TooLong {
        len: u32,
        max: u32,
    },
    BadChecksum {
        want: u32,
        got: u32,
    },
    /// A message that has no place at this point of the protocol.
    Unexpected(String),
    /// The device refused the connection (`AUTH` with every key rejected, `STLS` simee can't speak).
    Refused(String),
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::BadMagic { command, magic } => write!(f, "adb: bad header magic {magic:#010x} for command {command:#010x}"),
            WireError::TooLong { len, max } => write!(f, "adb: a {len}-byte payload is over the {max}-byte maximum"),
            WireError::BadChecksum { want, got } => write!(f, "adb: payload checksum {got:#x}, header says {want:#x}"),
            WireError::Unexpected(m) | WireError::Refused(m) => write!(f, "adb: {m}"),
        }
    }
}

impl std::error::Error for WireError {}

/// A command's four letters, for messages (`CNXN`).
pub fn command_name(command: u32) -> String {
    command.to_le_bytes().iter().map(|&b| if b.is_ascii_graphic() { b as char } else { '?' }).collect()
}

/// adb's payload checksum: the sum of its bytes.
pub fn checksum(payload: &[u8]) -> u32 {
    payload.iter().fold(0u32, |sum, &b| emu_adbframe::sum_byte(sum, b))
}

/// One adb message.
#[derive(Clone, PartialEq, Eq)]
pub struct Message {
    pub command: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub payload: Vec<u8>,
}

impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}({:#x}, {:#x}, {} bytes)", command_name(self.command), self.arg0, self.arg1, self.payload.len())
    }
}

impl Message {
    pub fn new(command: u32, arg0: u32, arg1: u32, payload: impl Into<Vec<u8>>) -> Message {
        Message { command, arg0, arg1, payload: payload.into() }
    }

    /// The header and payload as sent. The checksum is always filled in: a device on the current
    /// version ignores it, an older one needs it.
    pub fn encode(&self) -> Vec<u8> {
        let len = u32::try_from(self.payload.len()).unwrap_or(u32::MAX);
        let mut out = Vec::with_capacity(HEADER + self.payload.len());
        for word in [self.command, self.arg0, self.arg1, len, checksum(&self.payload), self.command ^ 0xffff_ffff] {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out.extend_from_slice(&self.payload);
        out
    }
}

/// Bytes in, messages out: buffers what arrived until a whole message has.
#[derive(Debug)]
pub struct Decoder {
    buf: Vec<u8>,
    /// Payloads longer than this are refused.
    pub max_payload: u32,
    /// Whether payload checksums are checked (a peer below [`VERSION_SKIP_CHECKSUM`]).
    pub check: bool,
}

impl Default for Decoder {
    fn default() -> Self {
        Decoder { buf: Vec::new(), max_payload: MAX_PAYLOAD, check: false }
    }
}

impl Decoder {
    pub fn feed(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole message, `None` until one has arrived.
    pub fn message(&mut self) -> Result<Option<Message>, WireError> {
        if self.buf.len() < HEADER {
            return Ok(None);
        }
        let word = |i: usize| u32::from_le_bytes([self.buf[i * 4], self.buf[i * 4 + 1], self.buf[i * 4 + 2], self.buf[i * 4 + 3]]);
        let (command, arg0, arg1, len, sum, magic) = (word(0), word(1), word(2), word(3), word(4), word(5));
        if !emu_adbframe::magic_ok(command, magic) {
            return Err(WireError::BadMagic { command, magic });
        }
        let end = match emu_adbframe::framed(self.buf.len() as u64, emu_adbframe::HEADER, len, self.max_payload) {
            emu_adbframe::Framing::Refused => return Err(WireError::TooLong { len, max: self.max_payload }),
            emu_adbframe::Framing::Partial => return Ok(None),
            emu_adbframe::Framing::Complete { end } => end as usize,
        };
        let payload = self.buf[HEADER..end].to_vec();
        self.buf.drain(..end);
        let got = if self.check { checksum(&payload) } else { sum };
        if !emu_adbframe::checksum_ok(self.check, sum, got) {
            return Err(WireError::BadChecksum { want: sum, got });
        }
        Ok(Some(Message { command, arg0, arg1, payload }))
    }
}

/// What the device said about itself in its `CNXN`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub version: u32,
    pub max_payload: u32,
    /// The banner as sent: `device::ro.product.name=...;features=shell_v2,...`.
    pub banner: String,
}

impl Device {
    /// The features the banner lists.
    pub fn features(&self) -> Vec<&str> {
        let props = self.banner.split_once("::").map_or("", |(_, p)| p);
        props
            .split(';')
            .find_map(|kv| kv.strip_prefix("features="))
            .map(|f| f.split(',').filter(|s| !s.is_empty()).collect())
            .unwrap_or_default()
    }

    pub fn has(&self, feature: &str) -> bool {
        self.features().contains(&feature)
    }

    /// Whether payloads from this device must have their checksums checked.
    pub fn checks_sums(&self) -> bool {
        self.version < VERSION_SKIP_CHECKSUM
    }
}

/// The host's `CNXN`, offering payloads of up to `max_payload`.
pub fn host_connect(max_payload: u32) -> Message {
    Message::new(A_CNXN, VERSION, max_payload, format!("host::features={}", HOST_FEATURES.join(",")))
}

/// The handshake's state, from the host's `CNXN` to the device's.
#[derive(Debug)]
pub struct Handshake {
    /// The payload the host's `CNXN` offers.
    max_payload: u32,
    /// What the host has sent in answer to tokens so far.
    signed: bool,
    offered_key: bool,
}

/// What the handshake needs next.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Send this and read on.
    Send(Message),
    /// Connected.
    Online(Device),
}

impl Default for Handshake {
    fn default() -> Handshake {
        Handshake::offering(MAX_PAYLOAD)
    }
}

impl Handshake {
    /// A handshake whose `CNXN` offers payloads of up to `max_payload` ([`SMALL_PAYLOAD`], say).
    pub fn offering(max_payload: u32) -> Handshake {
        Handshake { max_payload, signed: false, offered_key: false }
    }

    /// The handshake's first message, the host's `CNXN`.
    pub fn start(&mut self) -> Message {
        host_connect(self.max_payload)
    }

    /// The device's next message. `sign` signs a token with the host's key (PKCS#1 v1.5 over the
    /// token as a SHA-1 digest); `public_key` is the key's `adbkey.pub` line, offered when the
    /// signature is refused. `offer_key` false refuses at that point instead: offering it shows
    /// the device's user a prompt, and a caller with another way to the device may prefer that.
    pub fn on(
        &mut self,
        msg: Message,
        sign: &mut dyn FnMut(&[u8]) -> Vec<u8>,
        public_key: &str,
        offer_key: bool,
    ) -> Result<Step, WireError> {
        match msg.command {
            A_CNXN => Ok(Step::Online(Device {
                version: msg.arg0,
                max_payload: msg.arg1,
                banner: String::from_utf8_lossy(&msg.payload).trim_end_matches('\0').to_owned(),
            })),
            A_AUTH if msg.arg0 == AUTH_TOKEN => {
                if msg.payload.len() != TOKEN_SIZE {
                    return Err(WireError::Unexpected(format!("an AUTH token of {} bytes, not {TOKEN_SIZE}", msg.payload.len())));
                }
                if !self.signed {
                    self.signed = true;
                    return Ok(Step::Send(Message::new(A_AUTH, AUTH_SIGNATURE, 0, sign(&msg.payload))));
                }
                if self.offered_key || !offer_key {
                    return Err(WireError::Refused("the device didn't accept this host's adb key (~/.android/adbkey)".into()));
                }
                self.offered_key = true;
                let mut key = public_key.as_bytes().to_vec();
                key.push(0);
                Ok(Step::Send(Message::new(A_AUTH, AUTH_RSAPUBLICKEY, 0, key)))
            }
            A_STLS => Err(WireError::Refused("the device asks for TLS (wireless debugging), which simee's adb doesn't speak".into())),
            other => Err(WireError::Unexpected(format!("{} during the handshake", command_name(other)))),
        }
    }
}

/// One stream of a connection, from `OPEN` to `CLSE`. Flow control is adb's original one: a
/// side writes again only after the other's `OKAY` for its last write.
#[derive(Debug)]
pub struct Stream {
    pub local: u32,
    pub remote: Option<u32>,
    /// A write of ours the device hasn't acknowledged yet.
    pub unacked: bool,
    pub closed: bool,
}

/// What a message did to a [`Stream`].
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// The device opened the stream.
    Opened,
    /// The device took the last write: another may go.
    Writable,
    /// Bytes from the device; `ack` must be sent before it writes more.
    Data { bytes: Vec<u8>, ack: Message },
    /// The device closed the stream (or refused to open it, when it never opened).
    Closed,
    /// For another stream (a late `CLSE` for an earlier one on this connection): ignore it.
    Other,
}

impl Stream {
    /// A stream to `service` (`shell,v2,raw:ls`, `sync:`), and its `OPEN`.
    pub fn open(local: u32, service: &str) -> (Stream, Message) {
        let mut name = service.as_bytes().to_vec();
        name.push(0);
        (Stream { local, remote: None, unacked: false, closed: false }, Message::new(A_OPEN, local, 0, name))
    }

    /// The device's message `msg`.
    pub fn on(&mut self, msg: Message) -> Result<Event, WireError> {
        if msg.command == A_SYNC || msg.command == A_CNXN || msg.command == A_AUTH {
            return Err(WireError::Unexpected(format!("{} on an open connection", command_name(msg.command))));
        }
        if msg.arg1 != self.local {
            return Ok(Event::Other);
        }
        match msg.command {
            A_OKAY if self.remote.is_none() => {
                self.remote = Some(msg.arg0);
                Ok(Event::Opened)
            }
            A_OKAY if self.unacked => {
                self.unacked = false;
                Ok(Event::Writable)
            }
            A_OKAY => Ok(Event::Other),
            A_WRTE if self.remote == Some(msg.arg0) => {
                let ack = Message::new(A_OKAY, self.local, msg.arg0, Vec::new());
                Ok(Event::Data { bytes: msg.payload, ack })
            }
            A_CLSE => {
                self.closed = true;
                Ok(Event::Closed)
            }
            other => Err(WireError::Unexpected(format!("{} for stream {}", command_name(other), self.local))),
        }
    }

    /// A write of `bytes` (at most the device's max payload), once the last one was taken.
    pub fn write(&mut self, bytes: &[u8]) -> Result<Message, WireError> {
        let remote = self.remote.ok_or_else(|| WireError::Unexpected("a write before the stream opened".into()))?;
        if self.unacked || self.closed {
            return Err(WireError::Unexpected("a write while the last one is unacknowledged or after close".into()));
        }
        self.unacked = true;
        Ok(Message::new(A_WRTE, self.local, remote, bytes))
    }

    /// Our `CLSE`.
    pub fn close(&mut self) -> Message {
        self.closed = true;
        Message::new(A_CLSE, self.local, self.remote.unwrap_or(0), Vec::new())
    }
}

/// `shell,v2` packet ids.
pub mod shell_id {
    pub const STDIN: u8 = 0;
    pub const STDOUT: u8 = 1;
    pub const STDERR: u8 = 2;
    pub const EXIT: u8 = 3;
    pub const CLOSE_STDIN: u8 = 4;
    pub const WINDOW_SIZE: u8 = 5;
}

/// One `shell,v2` packet: an id byte, a 32-bit little-endian length, the data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellPacket {
    pub id: u8,
    pub data: Vec<u8>,
}

impl ShellPacket {
    pub fn encode(id: u8, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(5 + data.len());
        out.push(id);
        out.extend_from_slice(&u32::try_from(data.len()).unwrap_or(u32::MAX).to_le_bytes());
        out.extend_from_slice(data);
        out
    }
}

/// `shell,v2` packets out of a stream's bytes, which split them anywhere.
#[derive(Debug, Default)]
pub struct ShellReader {
    buf: Vec<u8>,
}

impl ShellReader {
    pub fn feed(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn packet(&mut self) -> Option<ShellPacket> {
        if self.buf.len() < 5 {
            return None;
        }
        let len = u32::from_le_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]]);
        // Counted in u64: `5 + len` overflows a 32-bit usize (the website's wasm build).
        let emu_adbframe::Framing::Complete { end } =
            emu_adbframe::framed(self.buf.len() as u64, emu_adbframe::SHELL_HEADER, len, u32::MAX)
        else {
            return None;
        };
        let end = end as usize;
        let packet = ShellPacket { id: self.buf[0], data: self.buf[5..end].to_vec() };
        self.buf.drain(..end);
        Some(packet)
    }
}

/// What one `shell` command left: its streams and exit status.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// `None` until the device sends it, and always over the old `shell:` protocol, which has none.
    pub exit: Option<u8>,
}

impl ShellOutput {
    /// Adds a packet's data where it belongs.
    pub fn take(&mut self, p: ShellPacket) {
        match p.id {
            shell_id::STDOUT => self.stdout.extend_from_slice(&p.data),
            shell_id::STDERR => self.stderr.extend_from_slice(&p.data),
            shell_id::EXIT => self.exit = p.data.first().copied(),
            _ => {}
        }
    }
}

/// The `shell` service for `command`: `shell,v2,raw:` (no pty, separate stderr, an exit status)
/// where the device speaks it, else the old `shell:`.
pub fn shell_service(command: &str, v2: bool) -> String {
    if v2 { format!("shell,v2,raw:{command}") } else { format!("shell:{command}") }
}

/// The service that runs `cmd package <args>` with raw input and output, as `adb install` streams
/// an APK: `abb_exec:` (the arguments `\0`-separated, no process started for `cmd`) where the
/// device has `abb_exec`, `exec:cmd package ...` where it has `cmd`, `None` on a device with
/// neither (Android 6 and older), which takes a pushed file instead. The arguments are passed as
/// they are: `exec:` runs them through the device's shell, so they must need no quoting.
pub fn package_service(device: &Device, args: &[String]) -> Option<String> {
    if device.has("abb_exec") {
        let mut parts = vec!["package"];
        parts.extend(args.iter().map(String::as_str));
        Some(format!("abb_exec:{}", parts.join("\0")))
    } else if device.has("cmd") {
        Some(format!("exec:cmd package {}", args.join(" ")))
    } else {
        None
    }
}

/// The `sync:` service: file transfer requests and their answers, each an id, a 32-bit
/// little-endian word and (for some) data.
pub mod sync {
    use super::WireError;

    pub const STAT: &[u8; 4] = b"STAT";
    pub const SEND: &[u8; 4] = b"SEND";
    pub const RECV: &[u8; 4] = b"RECV";
    pub const DATA: &[u8; 4] = b"DATA";
    pub const DONE: &[u8; 4] = b"DONE";
    pub const OKAY: &[u8; 4] = b"OKAY";
    pub const FAIL: &[u8; 4] = b"FAIL";
    pub const QUIT: &[u8; 4] = b"QUIT";
    /// The largest `DATA` chunk either side may send.
    pub const DATA_MAX: usize = 64 * 1024;
    /// The longest remote path a request may carry.
    pub const PATH_MAX: usize = 1024;

    /// The file-type bits of a mode, and a directory's.
    pub const S_IFMT: u32 = 0o170_000;
    pub const S_IFDIR: u32 = 0o040_000;
    pub const S_IFREG: u32 = 0o100_000;

    fn request(id: &[u8; 4], word: u32, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + data.len());
        out.extend_from_slice(id);
        out.extend_from_slice(&word.to_le_bytes());
        out.extend_from_slice(data);
        out
    }

    fn path_request(id: &[u8; 4], path: &str) -> Result<Vec<u8>, WireError> {
        if path.len() > PATH_MAX {
            return Err(WireError::Unexpected(format!("a remote path of {} bytes, over {PATH_MAX}", path.len())));
        }
        Ok(request(id, path.len() as u32, path.as_bytes()))
    }

    pub fn stat(path: &str) -> Result<Vec<u8>, WireError> {
        path_request(STAT, path)
    }

    /// `SEND` of `path` with the mode it is created with (a regular file's type bits included).
    pub fn send(path: &str, mode: u32) -> Result<Vec<u8>, WireError> {
        path_request(SEND, &format!("{path},{mode}"))
    }

    pub fn recv(path: &str) -> Result<Vec<u8>, WireError> {
        path_request(RECV, path)
    }

    /// One `DATA` chunk; callers split at [`DATA_MAX`].
    pub fn data(chunk: &[u8]) -> Vec<u8> {
        request(DATA, chunk.len() as u32, chunk)
    }

    /// `DONE`, ending a `SEND`, with the file's modification time (seconds since the epoch).
    pub fn done(mtime: u32) -> Vec<u8> {
        request(DONE, mtime, &[])
    }

    pub fn quit() -> Vec<u8> {
        request(QUIT, 0, &[])
    }

    /// One answer from the device.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Reply {
        /// `STAT`'s answer; all zero when the path doesn't exist.
        Stat {
            mode: u32,
            size: u32,
            mtime: u32,
        },
        Data(Vec<u8>),
        Done,
        Okay,
        Fail(String),
    }

    /// Replies out of a stream's bytes. After a `STAT` request the next reply is the 16-byte
    /// stat answer; everything else is an id, a length and that much data.
    #[derive(Debug, Default)]
    pub struct Reader {
        buf: Vec<u8>,
    }

    impl Reader {
        pub fn feed(&mut self, bytes: &[u8]) {
            self.buf.extend_from_slice(bytes);
        }

        pub fn reply(&mut self) -> Result<Option<Reply>, WireError> {
            if self.buf.len() < 8 {
                return Ok(None);
            }
            let word = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
            let id: [u8; 4] = [self.buf[0], self.buf[1], self.buf[2], self.buf[3]];
            let (reply, used) = match &id {
                STAT => {
                    if self.buf.len() < 16 {
                        return Ok(None);
                    }
                    (Reply::Stat { mode: word(&self.buf, 4), size: word(&self.buf, 8), mtime: word(&self.buf, 12) }, 16)
                }
                DONE => (Reply::Done, 8),
                OKAY => (Reply::Okay, 8),
                DATA | FAIL => {
                    let len = word(&self.buf, 4);
                    let max = (DATA_MAX.max(PATH_MAX) * 4) as u32;
                    let end = match emu_adbframe::framed(self.buf.len() as u64, emu_adbframe::SYNC_HEADER, len, max) {
                        emu_adbframe::Framing::Refused => {
                            return Err(WireError::Unexpected(format!("a sync {} of {len} bytes", String::from_utf8_lossy(&id))));
                        }
                        emu_adbframe::Framing::Partial => return Ok(None),
                        emu_adbframe::Framing::Complete { end } => end as usize,
                    };
                    let data = self.buf[8..end].to_vec();
                    let reply = if &id == DATA { Reply::Data(data) } else { Reply::Fail(String::from_utf8_lossy(&data).into_owned()) };
                    (reply, end)
                }
                _ => return Err(WireError::Unexpected(format!("sync reply {:?}", String::from_utf8_lossy(&id)))),
            };
            self.buf.drain(..used);
            Ok(Some(reply))
        }
    }
}

/// The 32-bit words of a big-endian unsigned number, least significant first.
fn words_le(be: &[u8]) -> Vec<u32> {
    let mut be = be;
    while let [0, rest @ ..] = be {
        be = rest;
    }
    let mut out: Vec<u32> = be.rchunks(4).map(|c| c.iter().fold(0u32, |w, &b| (w << 8) | u32::from(b))).collect();
    if out.is_empty() {
        out.push(0);
    }
    out
}

/// `x >= n`, both `len` words.
fn ge(x: &[u32], n: &[u32]) -> bool {
    for (a, b) in x.iter().rev().zip(n.iter().rev()) {
        if a != b {
            return a > b;
        }
    }
    true
}

/// `x -= n`, both `len` words, `x >= n`.
fn sub(x: &mut [u32], n: &[u32]) {
    let mut borrow = 0i64;
    for (a, &b) in x.iter_mut().zip(n) {
        let d = i64::from(*a) - i64::from(b) - borrow;
        borrow = i64::from(d < 0);
        *a = d.rem_euclid(1 << 32) as u32;
    }
}

/// `2^bits mod n`, by doubling: `n` is public, so no care for timing is needed.
fn pow2_mod(bits: usize, n: &[u32]) -> Vec<u32> {
    let mut x = vec![0u32; n.len() + 1];
    let mut wide_n = n.to_vec();
    wide_n.push(0);
    x[0] = 1;
    if ge(&x, &wide_n) {
        sub(&mut x, &wide_n);
    }
    for _ in 0..bits {
        let mut carry = 0;
        for w in x.iter_mut() {
            let next = *w >> 31;
            *w = (*w << 1) | carry;
            carry = next;
        }
        if ge(&x, &wide_n) {
            sub(&mut x, &wide_n);
        }
    }
    x.truncate(n.len());
    x
}

/// Android's `RSAPublicKey` (`libcrypto_utils`'s `android_pubkey_encode`) for a 2048-bit key:
/// word count, `-1/n[0] mod 2^32`, the modulus, `R^2 mod n` (R = 2^2048), all little-endian,
/// then the exponent. `None` for a key of another size, which adbd can't take.
pub fn android_public_key(modulus_be: &[u8], exponent: u32) -> Option<Vec<u8>> {
    const WORDS: usize = 64;
    let n = words_le(modulus_be);
    if n.len() != WORDS || n[WORDS - 1] >> 31 == 0 || n[0] & 1 == 0 {
        return None;
    }
    // Newton's iteration for n[0]'s inverse mod 2^32 (n[0] is odd): each step doubles the bits.
    let mut inv: u32 = 1;
    for _ in 0..5 {
        inv = inv.wrapping_mul(2u32.wrapping_sub(n[0].wrapping_mul(inv)));
    }
    let rr = pow2_mod(2 * 32 * WORDS, &n);
    let mut out = Vec::with_capacity(4 + 4 + 2 * 4 * WORDS + 4);
    out.extend_from_slice(&(WORDS as u32).to_le_bytes());
    out.extend_from_slice(&inv.wrapping_neg().to_le_bytes());
    for w in &n {
        out.extend_from_slice(&w.to_le_bytes());
    }
    for w in &rr {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out.extend_from_slice(&exponent.to_le_bytes());
    Some(out)
}

/// The `adbkey.pub` line for a key: the [`android_public_key`] structure in base64, a space and
/// `user@host`, as adb writes it.
pub fn public_key_line(modulus_be: &[u8], exponent: u32, user_host: &str) -> Option<String> {
    use base64::Engine;
    let key = android_public_key(modulus_be, exponent)?;
    Some(format!("{} {user_host}", base64::engine::general_purpose::STANDARD.encode(key)))
}

/// The DER `DigestInfo` prefix for SHA-1 that PKCS#1 v1.5 puts before a digest: adbd verifies the
/// token's signature as `RSA_verify(NID_sha1, token, ...)`.
pub const SHA1_DIGEST_INFO: [u8; 15] = [0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14];

#[cfg(test)]
#[path = "adb_wire_tests.rs"]
mod tests;
