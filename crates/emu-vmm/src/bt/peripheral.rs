//! A simulated BLE peripheral as an HCI host on netsimd's packet stream (#3580, #2524).
//!
//! The device joins a netsim group like any other controller client, but it is the *host* of its
//! own virtual controller: it sends HCI commands (H4 type 1) and receives events and ACL data, and
//! rootcanal behind netsimd does the radio. [`Host`] is a state machine over packets in and packets
//! out, with no threads, so the tests drive it directly; [`Running`] joins it to a [`Link`].
//!
//! - Start-up ([`Host::start`]) sends one command at a time, the next after the previous Command
//!   Complete: Reset, Set Event Mask (LE Meta is off by default), LE Set Event Mask, LE Set
//!   Advertising Parameters, LE Set Advertising Data, LE Set Scan Response Data, LE Set Advertising
//!   Enable. Any other status ends in [`State::Failed`].
//! - LE Connection Complete as peripheral starts a connection: the GATT table without its
//!   subscriptions (a CCCD never outlives its connection) and an empty L2CAP reassembly buffer.
//! - ACL data is reassembled into L2CAP frames; CID 0x0004 (ATT) goes to [`Gatt::handle`], and its
//!   replies and [`Gatt::notification`]s go back as L2CAP in ACL fragments.
//! - Disconnection Complete for the connection re-enables advertising.
//! - A link that joined netsimd again starts over: netsimd made a new controller.
//!
//! Not modeled: the controller's ACL buffer size and Number of Completed Packets (fragments are
//! the spec's 27-byte minimum, always accepted), and L2CAP signaling (CID 0x0005), which is dropped.
//! Layouts are the Bluetooth Core spec's.

use std::sync::{Arc, Mutex};

use sim_core::ble_console::{self, Status};
use sim_core::ble_peripheral::{Gatt, Peripheral};
use sim_core::netsim::format_address;

use super::h4::{Kind, Parser};
use super::hci::{ev, op, status};
use super::netsim::{Link, NetsimPort, Sink};
use crate::virtio::console::PortBackend;

/// L2CAP's fixed channel for ATT (Vol 3 Part A 2.1, Table 2.1).
const CID_ATT: u16 = 0x0004;
/// Largest ACL payload sent in one fragment: the LE minimum a controller must accept (Vol 4 Part E
/// 7.8.2, LE Read Buffer Size: at least 27 bytes).
const FRAGMENT: usize = 27;
/// The most an L2CAP frame may hold before it is dropped as garbage (the ATT MTU is at most 517).
const MAX_L2CAP: usize = 1024;
/// HCI event mask: the default (Vol 4 Part E 6.1) plus bit 61, LE Meta (7.3.1, Set Event Mask).
const EVENT_MASK: u64 = 0x2000_1FFF_FFFF_FFFF;
/// LE event mask: LE Connection Complete only (bit 0; 7.8.1, LE Set Event Mask).
const LE_EVENT_MASK: u64 = 1;
/// LE Meta subevent LE Connection Complete's role for the peripheral (Vol 4 Part E 7.7.65.1).
const ROLE_PERIPHERAL: u8 = 1;
/// Disconnection Complete (Vol 4 Part E 7.7.5).
const EV_DISCONNECTION_COMPLETE: u8 = 0x05;

/// Where the host is in bringing the controller up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not started.
    Idle,
    /// Commands are going out; the next waits for the Command Complete of the one in flight.
    Starting,
    /// Advertising (or connected: the controller stops advertising by itself on a connection).
    Ready,
    /// A start-up command was refused with this status.
    Failed(u8),
}

/// The peripheral's HCI host.
pub struct Host {
    peripheral: Peripheral,
    gatt: Gatt,
    /// Start-up commands still to send, in reverse (the next is last).
    pending: Vec<(u16, Vec<u8>)>,
    in_flight: Option<u16>,
    state: State,
    /// The connection handle, once connected.
    handle: Option<u16>,
    /// The last connected central's address, as the connection event had it (least significant byte first).
    central: [u8; 6],
    /// The L2CAP frame being reassembled: its bytes so far.
    l2cap: Vec<u8>,
    parser: Parser,
}

fn command(opcode: u16, params: &[u8]) -> Vec<u8> {
    let mut c = vec![Kind::Command as u8];
    c.extend(opcode.to_le_bytes());
    c.push(params.len() as u8);
    c.extend(params);
    c
}

/// `data` as the 32 bytes of LE Set Advertising Data / Scan Response Data: its length, then the
/// data padded with zeros to 31 (Vol 4 Part E 7.8.7, 7.8.8).
fn ad_params(data: &[u8]) -> Vec<u8> {
    let mut p = vec![data.len() as u8];
    p.extend(data);
    p.resize(32, 0);
    p
}

/// A connection's ACL packet (Vol 4 Part E 5.4.2): handle with PB flag in bits 12 to 13.
fn acl(handle: u16, pb: u16, data: &[u8]) -> Vec<u8> {
    let mut p = vec![Kind::Acl as u8];
    p.extend((handle | pb << 12).to_le_bytes());
    p.extend((data.len() as u16).to_le_bytes());
    p.extend(data);
    p
}

fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

impl Host {
    /// A host for `p`; the error says why its advertisement or table is invalid.
    pub fn new(p: &Peripheral) -> Result<Host, String> {
        Ok(Host {
            gatt: Gatt::new(p)?,
            peripheral: p.clone(),
            pending: Vec::new(),
            in_flight: None,
            state: State::Idle,
            handle: None,
            central: [0; 6],
            l2cap: Vec::new(),
            parser: Parser::default(),
        })
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// Whether a central is connected.
    pub fn connected(&self) -> bool {
        self.handle.is_some()
    }

    /// The start-up sequence's first command, as H4 bytes. The rest follow from [`Host::input`].
    pub fn start(&mut self) -> Result<Vec<Vec<u8>>, String> {
        let a = &self.peripheral.advertise;
        // Intervals are in 0.625 ms units (Vol 4 Part E 7.8.5).
        let units = (a.interval_ms * 8 / 5) as u16;
        let mut params = Vec::new();
        params.extend(units.to_le_bytes());
        params.extend(units.to_le_bytes());
        // ADV_IND when connectable, else ADV_SCAN_IND so the scan response is still served.
        params.push(if a.connectable { 0x00 } else { 0x02 });
        // Own address public, peer address type and address unused, all three channels, no filter.
        params.extend([0, 0, 0, 0, 0, 0, 0, 0, 0x07, 0]);
        let mut cmds = vec![
            (op::RESET, vec![]),
            (op::SET_EVENT_MASK, EVENT_MASK.to_le_bytes().to_vec()),
            (op::LE_SET_EVENT_MASK, LE_EVENT_MASK.to_le_bytes().to_vec()),
            (op::LE_SET_ADVERTISING_PARAMETERS, params),
            (op::LE_SET_ADVERTISING_DATA, ad_params(&self.peripheral.advertising_data()?)),
            (op::LE_SET_SCAN_RESPONSE_DATA, ad_params(&self.peripheral.scan_response()?)),
            (op::LE_SET_ADVERTISING_ENABLE, vec![1]),
        ];
        cmds.reverse();
        self.pending = cmds;
        self.state = State::Starting;
        self.handle = None;
        self.l2cap.clear();
        self.parser.clear();
        Ok(self.next_command())
    }

    fn next_command(&mut self) -> Vec<Vec<u8>> {
        match self.pending.pop() {
            Some((opcode, params)) => {
                self.in_flight = Some(opcode);
                vec![command(opcode, &params)]
            }
            None => {
                self.in_flight = None;
                self.state = State::Ready;
                Vec::new()
            }
        }
    }

    /// Sets a characteristic's value (kept across connections); false for a handle that isn't one.
    pub fn set_value(&mut self, handle: u16, value: &[u8]) -> bool {
        self.gatt.set_value(handle, value)
    }

    /// The handle of the first characteristic with `uuid`.
    pub fn value_handle(&self, uuid: &str) -> Option<u16> {
        self.gatt.value_handle(uuid)
    }

    /// The notification or indication for `handle`, as ACL; empty when no central is connected or
    /// it didn't subscribe.
    pub fn notify(&mut self, handle: u16) -> Vec<Vec<u8>> {
        match (self.handle, self.gatt.notification(handle)) {
            (Some(conn), Some(pdu)) => att_frames(conn, &pdu),
            _ => Vec::new(),
        }
    }

    /// Bytes from the controller (any split, any join of H4 packets); the packets to send back.
    pub fn input(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for p in self.parser.push(data) {
            match p.kind {
                Kind::Event => out.extend(self.event(&p.bytes)),
                Kind::Acl => out.extend(self.acl(&p.bytes)),
                _ => {}
            }
        }
        out
    }

    /// One event: code, length, parameters (Vol 4 Part E 5.4.4).
    fn event(&mut self, e: &[u8]) -> Vec<Vec<u8>> {
        let (code, params) = (e[0], &e[2..]);
        match code {
            ev::COMMAND_COMPLETE if params.len() >= 4 => {
                // Num_HCI_Command_Packets, Command_Opcode, then the return parameters (7.7.14).
                if self.in_flight != Some(le16(&params[1..])) {
                    return Vec::new();
                }
                match params[3] {
                    status::SUCCESS => self.next_command(),
                    s => {
                        self.pending.clear();
                        self.in_flight = None;
                        self.state = State::Failed(s);
                        Vec::new()
                    }
                }
            }
            // LE Connection Complete: subevent, status, handle, role, peer address type, peer address, ... (7.7.65.1).
            ev::LE_META if params.len() >= 12 && params[0] == ev::LE_CONNECTION_COMPLETE => {
                if params[1] == status::SUCCESS && params[4] == ROLE_PERIPHERAL && self.handle.is_none() {
                    self.central.copy_from_slice(&params[6..12]);
                    self.connect(le16(&params[2..]) & 0x0fff);
                }
                Vec::new()
            }
            // Disconnection Complete: status, handle, reason (7.7.5).
            EV_DISCONNECTION_COMPLETE if params.len() >= 4 => {
                if params[0] == status::SUCCESS && self.handle == Some(le16(&params[1..]) & 0x0fff) {
                    self.handle = None;
                    self.l2cap.clear();
                    // The controller stopped advertising when the connection came up (7.8.9).
                    return vec![command(op::LE_SET_ADVERTISING_ENABLE, &[1])];
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn connect(&mut self, handle: u16) {
        self.handle = Some(handle);
        self.l2cap.clear();
        self.gatt.new_connection();
    }

    /// What it is doing, for the console; the link and the group are its owner's to add.
    pub fn status(&self) -> Status {
        let connected = self.connected();
        let mut central = self.central;
        central.reverse();
        Status {
            state: match self.state {
                State::Idle | State::Starting => ble_console::State::Starting,
                State::Ready if connected => ble_console::State::Connected,
                State::Ready => ble_console::State::Advertising,
                State::Failed(_) => ble_console::State::Failed,
            },
            name: Some(self.peripheral.name.clone()),
            address: self.peripheral.address.clone(),
            group: None,
            central: connected.then(|| format_address(central)),
            subscribed: if connected { self.gatt.subscribed() } else { Vec::new() },
            services: self.gatt.services(&self.peripheral),
        }
    }

    /// One ACL packet from the controller: handle and flags, length, data (Vol 4 Part E 5.4.2).
    fn acl(&mut self, p: &[u8]) -> Vec<Vec<u8>> {
        let (hf, data) = (le16(p), &p[4..]);
        if self.handle != Some(hf & 0x0fff) {
            return Vec::new();
        }
        match hf >> 12 & 3 {
            // A first fragment (host to controller 0b00, controller to host 0b10) restarts reassembly.
            0 | 2 => {
                self.l2cap.clear();
                self.l2cap.extend(data);
            }
            // A continuation.
            1 if !self.l2cap.is_empty() => self.l2cap.extend(data),
            _ => return Vec::new(),
        }
        let mut out = Vec::new();
        // Basic L2CAP header: payload length, channel (Vol 3 Part A 3.1).
        while self.l2cap.len() >= 4 {
            let len = usize::from(le16(&self.l2cap));
            if len > MAX_L2CAP {
                self.l2cap.clear();
                break;
            }
            if self.l2cap.len() < 4 + len {
                break;
            }
            let frame: Vec<u8> = self.l2cap.drain(..4 + len).collect();
            if le16(&frame[2..]) == CID_ATT {
                let reply = self.gatt.handle(&frame[4..]);
                if !reply.is_empty() {
                    out.extend(att_frames(self.handle.unwrap_or(0), &reply));
                }
            }
        }
        out
    }
}

/// `pdu` as an ATT L2CAP frame in ACL fragments for connection `handle`.
fn att_frames(handle: u16, pdu: &[u8]) -> Vec<Vec<u8>> {
    let mut frame = (pdu.len() as u16).to_le_bytes().to_vec();
    frame.extend(CID_ATT.to_le_bytes());
    frame.extend(pdu);
    frame
        .chunks(FRAGMENT)
        .enumerate()
        // PB 0b00 starts a frame, 0b01 continues it (Vol 4 Part E 5.4.2).
        .map(|(i, c)| acl(handle, u16::from(i > 0), c))
        .collect()
}

/// A [`Host`] attached to a netsim [`Link`]: netsimd's packets in, the host's out.
pub struct Running {
    link: Arc<Link>,
    host: Mutex<Host>,
    port: Mutex<NetsimPort>,
}

impl Sink for Running {
    fn send(&self, data: Vec<u8>) {
        let out = self.host.lock().unwrap_or_else(|e| e.into_inner()).input(&data);
        self.write(out);
    }

    fn rejoined(&self) {
        // `start` built these commands once already, so it can't fail now.
        let first = self.host.lock().unwrap_or_else(|e| e.into_inner()).start().unwrap_or_default();
        self.write(first);
    }
}

impl Running {
    /// Attaches a host for `p` to `link` and starts it.
    pub fn start(link: &Arc<Link>, p: &Peripheral) -> Result<Arc<Running>, String> {
        let mut host = Host::new(p)?;
        let first = host.start()?;
        let running = Arc::new(Running { link: link.clone(), host: Mutex::new(host), port: Mutex::new(link.port()) });
        link.attach(running.clone());
        running.write(first);
        Ok(running)
    }

    /// Sets a characteristic's value and notifies a subscribed central; false for a bad handle.
    pub fn set_value(&self, handle: u16, value: &[u8]) -> bool {
        let mut host = self.host.lock().unwrap_or_else(|e| e.into_inner());
        let ok = host.set_value(handle, value);
        let out = if ok { host.notify(handle) } else { Vec::new() };
        drop(host);
        self.write(out);
        ok
    }

    /// The handle of the characteristic with `uuid`.
    pub fn value_handle(&self, uuid: &str) -> Option<u16> {
        self.host.lock().unwrap_or_else(|e| e.into_inner()).value_handle(uuid)
    }

    pub fn state(&self) -> State {
        self.host.lock().unwrap_or_else(|e| e.into_inner()).state()
    }

    /// [`Host::status`], or `rejoining` while netsimd is away (nobody is connected then).
    pub fn status(&self) -> Status {
        let mut s = self.host.lock().unwrap_or_else(|e| e.into_inner()).status();
        if !self.link.connected() {
            (s.state, s.central) = (ble_console::State::Rejoining, None);
            s.subscribed.clear();
        }
        s
    }

    /// Leaves netsimd, which deletes the device: a connected central loses it.
    pub fn stop(&self) {
        self.link.close();
    }

    fn write(&self, packets: Vec<Vec<u8>>) {
        let mut port = self.port.lock().unwrap_or_else(|e| e.into_inner());
        for p in packets {
            port.guest_data(&p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::ble_peripheral::{Characteristic, Service};

    fn sample() -> Peripheral {
        Peripheral {
            name: "simee".into(),
            address: Some("F0:F1:F2:F3:F4:F5".into()),
            services: vec![Service {
                uuid: "180F".into(),
                characteristics: vec![
                    Characteristic { uuid: "2A19".into(), properties: vec!["read".into(), "notify".into()], value: "5a".into() },
                    Characteristic { uuid: "2A1A".into(), properties: vec!["write".into()], value: String::new() },
                ],
            }],
            advertise: Default::default(),
        }
    }

    fn complete(opcode: u16) -> Vec<u8> {
        let mut e = vec![4, ev::COMMAND_COMPLETE, 4, 1];
        e.extend(opcode.to_le_bytes());
        e.push(0);
        e
    }

    fn opcode_of(c: &[u8]) -> u16 {
        le16(&c[1..])
    }

    /// Drives the start-up sequence to the end, answering each command; returns the commands.
    fn bring_up(h: &mut Host) -> Vec<Vec<u8>> {
        let mut sent = h.start().expect("start");
        while h.state() == State::Starting {
            let last = sent.last().expect("a command in flight").clone();
            sent.extend(h.input(&complete(opcode_of(&last))));
        }
        sent
    }

    fn le_connection(handle: u16, role: u8) -> Vec<u8> {
        let mut p = vec![4, ev::LE_META, 19, ev::LE_CONNECTION_COMPLETE, 0];
        p.extend(handle.to_le_bytes());
        p.push(role);
        // Peer address type and address (least significant byte first), interval, latency, timeout, clock.
        p.extend([0, 1, 2, 3, 4, 5, 6, 0x18, 0, 0, 0, 0x48, 0, 0]);
        p
    }

    fn disconnection(handle: u16) -> Vec<u8> {
        let mut p = vec![4, EV_DISCONNECTION_COMPLETE, 4, 0];
        p.extend(handle.to_le_bytes());
        p.push(0x13);
        p
    }

    /// The central's ATT PDU as ACL, one packet (host to controller: PB 0b00).
    fn central(handle: u16, pdu: &[u8]) -> Vec<u8> {
        let mut l = (pdu.len() as u16).to_le_bytes().to_vec();
        l.extend(CID_ATT.to_le_bytes());
        l.extend(pdu);
        acl(handle, 0, &l)
    }

    /// The ATT PDU in the ACL packets `out` (one frame, fragments joined).
    fn att(out: &[Vec<u8>]) -> Vec<u8> {
        let mut l2cap = Vec::new();
        for (i, p) in out.iter().enumerate() {
            assert_eq!(p[0], Kind::Acl as u8);
            assert_eq!(le16(&p[1..]) >> 12 & 3, u16::from(i > 0), "PB flag of fragment {i}");
            assert_eq!(usize::from(le16(&p[3..])), p.len() - 5);
            assert!(p.len() - 5 <= FRAGMENT);
            l2cap.extend(&p[5..]);
        }
        assert_eq!(usize::from(le16(&l2cap)), l2cap.len() - 4);
        assert_eq!(le16(&l2cap[2..]), CID_ATT);
        l2cap[4..].to_vec()
    }

    fn ask(h: &mut Host, handle: u16, pdu: &[u8]) -> Vec<u8> {
        att(&h.input(&central(handle, pdu)))
    }

    #[test]
    fn start_up_is_reset_masks_advertising_parameters_data_and_enable() {
        let mut h = Host::new(&sample()).expect("host");
        let sent = bring_up(&mut h);
        let adv = sample().advertising_data().expect("adv");
        let rsp = sample().scan_response().expect("rsp");
        let pad = |d: &[u8]| {
            let mut v = vec![d.len() as u8];
            v.extend(d);
            v.resize(32, 0);
            v
        };
        let mut want: Vec<Vec<u8>> = vec![
            vec![1, 0x03, 0x0c, 0],
            vec![1, 0x01, 0x0c, 8, 0xff, 0xff, 0xff, 0xff, 0xff, 0x1f, 0x00, 0x20],
            vec![1, 0x01, 0x20, 8, 1, 0, 0, 0, 0, 0, 0, 0],
            // 100 ms is 160 units (0xa0); ADV_IND; public; channels 37, 38 and 39; no filter.
            vec![1, 0x06, 0x20, 15, 0xa0, 0, 0xa0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7, 0],
        ];
        for (opcode, d) in [(0x2008u16, pad(&adv)), (0x2009, pad(&rsp))] {
            let mut c = vec![1];
            c.extend(opcode.to_le_bytes());
            c.push(32);
            c.extend(d);
            want.push(c);
        }
        want.push(vec![1, 0x0a, 0x20, 1, 1]);
        assert_eq!(sent, want);
        assert_eq!(h.state(), State::Ready);
    }

    #[test]
    fn a_non_connectable_peripheral_advertises_scannable_undirected() {
        let mut p = sample();
        p.advertise.connectable = false;
        p.advertise.interval_ms = 20;
        let mut h = Host::new(&p).expect("host");
        let sent = bring_up(&mut h);
        assert_eq!(&sent[3][4..9], [32, 0, 32, 0, 0x02], "20 ms is 32 units");
    }

    #[test]
    fn a_refused_command_fails_the_start_and_unrelated_completes_are_ignored() {
        let mut h = Host::new(&sample()).expect("host");
        h.start().expect("start");
        assert!(h.input(&complete(op::LE_RAND)).is_empty(), "not the command in flight");
        assert_eq!(h.state(), State::Starting);
        let mut e = complete(op::RESET);
        *e.last_mut().expect("status") = status::COMMAND_DISALLOWED;
        assert!(h.input(&e).is_empty());
        assert_eq!(h.state(), State::Failed(status::COMMAND_DISALLOWED));
    }

    #[test]
    fn a_central_connects_discovers_reads_subscribes_is_notified_and_disconnects() {
        let mut h = Host::new(&sample()).expect("host");
        bring_up(&mut h);
        // A connection as central (role 0) is not ours.
        h.input(&le_connection(0x40, 0));
        assert!(!h.connected());
        h.input(&le_connection(0x40, ROLE_PERIPHERAL));
        assert!(h.connected());
        // MTU exchange, then the primary services (Read By Group Type, 0x2800).
        assert_eq!(ask(&mut h, 0x40, &[0x02, 0xf7, 0x00]), [0x03, 0xf7, 0x00]);
        let r = ask(&mut h, 0x40, &[0x10, 1, 0, 0xff, 0xff, 0x00, 0x28]);
        assert_eq!(r[..2], [0x11, 6], "one 16-bit service: handle, end, uuid");
        assert_eq!(r[2..], [1, 0, 6, 0, 0x0f, 0x18]);
        // Characteristics (0x2803): the battery level's value handle is 3.
        let r = ask(&mut h, 0x40, &[0x08, 1, 0, 0xff, 0xff, 0x03, 0x28]);
        assert_eq!(r[0], 0x09);
        assert_eq!(r[2..9], [2, 0, 0x12, 3, 0, 0x19, 0x2a]);
        // Read it.
        assert_eq!(ask(&mut h, 0x40, &[0x0a, 3, 0]), [0x0b, 0x5a]);
        // No notification before the central subscribes.
        let handle = h.value_handle("2A19").expect("handle");
        assert_eq!(handle, 3);
        assert!(h.set_value(handle, &[0x5b]));
        assert!(h.notify(handle).is_empty());
        // Enable notifications on the CCCD (handle 4), then one arrives.
        assert_eq!(ask(&mut h, 0x40, &[0x12, 4, 0, 1, 0]), [0x13]);
        assert_eq!(att(&h.notify(handle)), [0x1b, 3, 0, 0x5b]);
        let s = h.status();
        assert_eq!((s.state, s.central.as_deref()), (ble_console::State::Connected, Some("06:05:04:03:02:01")));
        assert_eq!((s.subscribed, s.services[0].characteristics[0].value.as_str()), (vec!["2a19".to_owned()], "5b"));
        // The central writes the other one, which a status shows.
        assert_eq!(ask(&mut h, 0x40, &[0x12, 6, 0, 0xab]), [0x13]);
        assert_eq!(h.status().services[0].characteristics[1].value, "ab");
        // Disconnect: advertising is enabled again, and the table starts over.
        assert_eq!(h.input(&disconnection(0x40)), [[1, 0x0a, 0x20, 1, 1]]);
        assert!(!h.connected());
        assert!(h.notify(handle).is_empty());
        let s = h.status();
        assert_eq!((s.state, s.central, s.subscribed.len()), (ble_console::State::Advertising, None, 0));
        h.input(&le_connection(0x41, ROLE_PERIPHERAL));
        assert!(h.notify(handle).is_empty(), "the CCCD did not outlive the connection");
        assert_eq!(ask(&mut h, 0x41, &[0x0a, 3, 0]), [0x0b, 0x5b], "the set value did");
    }

    #[test]
    fn a_fragmented_acl_write_is_reassembled() {
        let mut h = Host::new(&sample()).expect("host");
        bring_up(&mut h);
        h.input(&le_connection(0x40, ROLE_PERIPHERAL));
        // A Write Request to handle 6 (the writable characteristic's value) of 40 bytes.
        let value: Vec<u8> = (0..40).collect();
        let mut pdu = vec![0x12, 6, 0];
        pdu.extend(&value);
        let mut l2cap = (pdu.len() as u16).to_le_bytes().to_vec();
        l2cap.extend(CID_ATT.to_le_bytes());
        l2cap.extend(&pdu);
        let (a, rest) = l2cap.split_at(10);
        let (b, c) = rest.split_at(20);
        // The first fragment alone, even cut inside the L2CAP header, answers nothing.
        assert!(h.input(&acl(0x40, 0, &a[..3])).is_empty());
        assert!(h.input(&acl(0x40, 1, &a[3..])).is_empty());
        assert!(h.input(&acl(0x40, 1, b)).is_empty());
        // A fragment for another connection is ignored.
        assert!(h.input(&acl(0x99, 1, c)).is_empty());
        assert_eq!(att(&h.input(&acl(0x40, 1, c))), [0x13]);
        // Two frames in one packet are both answered.
        let mut two = Vec::new();
        for _ in 0..2 {
            two.extend([3, 0, 4, 0, 0x0a, 3, 0]);
        }
        assert_eq!(h.input(&acl(0x40, 0, &two)).len(), 2);
        // Controller-to-host packets flag a first fragment 0b10, and other channels are dropped.
        assert_eq!(h.input(&acl(0x40, 2, &[3, 0, 4, 0, 0x0a, 3, 0])).len(), 1);
        assert!(h.input(&acl(0x40, 0, &[1, 0, 5, 0, 0])).is_empty());
    }

    #[test]
    fn a_long_reply_goes_out_in_ordered_fragments() {
        let mut p = sample();
        p.services[0].characteristics[1].properties = vec!["read".into(), "write".into()];
        let mut h = Host::new(&p).expect("host");
        bring_up(&mut h);
        h.input(&le_connection(0x40, ROLE_PERIPHERAL));
        ask(&mut h, 0x40, &[0x02, 0xf7, 0x00]);
        assert!(h.set_value(6, &[7; 100]));
        let out = h.input(&central(0x40, &[0x0a, 6, 0]));
        assert_eq!(out.len(), 4, "4 header bytes and 101 ATT bytes in 27-byte pieces");
        let r = att(&out);
        assert_eq!((r[0], r.len()), (0x0b, 101));
    }

    #[test]
    fn netsimd_loopback_brings_the_peripheral_up_and_serves_a_central() {
        use sim_core::netsim::{Deframer, frame};
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::time::Duration;

        let server = TcpListener::bind("127.0.0.1:0").expect("test");
        let link = Link::connect(server.local_addr().expect("test"), frame(b"init")).expect("test");
        let (mut peer, _) = server.accept().expect("test");
        peer.set_read_timeout(Some(Duration::from_secs(5))).expect("test");
        let running = Running::start(&link, &sample()).expect("start");
        let mut d = Deframer::default();
        let mut queued = std::collections::VecDeque::new();
        let mut next = |peer: &mut std::net::TcpStream| -> Vec<u8> {
            let mut buf = [0u8; 512];
            while queued.is_empty() {
                let k = peer.read(&mut buf).expect("netsimd read");
                assert!(k > 0, "closed");
                queued.extend(d.push(&buf[..k]).expect("deframe"));
            }
            queued.pop_front().expect("a frame")
        };
        assert_eq!(next(&mut peer), b"init");
        // The fake controller answers each command in turn.
        let mut opcodes = Vec::new();
        loop {
            let c = next(&mut peer);
            assert_eq!(c[0], 1);
            opcodes.push(opcode_of(&c));
            let done = opcode_of(&c) == op::LE_SET_ADVERTISING_ENABLE;
            peer.write_all(&frame(&complete(opcode_of(&c)))).expect("test");
            if done {
                break;
            }
        }
        assert_eq!(opcodes, [0x0c03, 0x0c01, 0x2001, 0x2006, 0x2008, 0x2009, 0x200a]);
        // A central connects and reads the battery level.
        peer.write_all(&frame(&le_connection(0x40, ROLE_PERIPHERAL))).expect("test");
        peer.write_all(&frame(&central(0x40, &[0x0a, 3, 0]))).expect("test");
        let reply = next(&mut peer);
        assert_eq!(att(&[reply]), [0x0b, 0x5a]);
        assert_eq!(running.status().state, ble_console::State::Connected);
        link.close();
        assert_eq!(running.status().state, ble_console::State::Rejoining, "no link, no radio");
    }
}
