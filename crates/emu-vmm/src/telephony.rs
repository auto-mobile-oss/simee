//! The modem behind the guest's `modem` virtio-console port (or, on API 30 and older images, its
//! `qemud:gsm` pipe), shared with the console's `sms` and `gsm` commands. Each guest boot gets a
//! fresh modem (the radio HAL re-initializes it); host events produce unsolicited bytes that go
//! out through whichever of the two the guest's radio opened last.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::modem::{Modem, ModemError, RegState};
use crate::pipe::{HostMsg, PipeCtx};
use crate::virtio::console::{PortBackend, PortHandle};

/// What every guest boot's modem starts with (`-phone-number`, `-no-sim`, `-timezone`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModemSetup {
    /// The SIM's own number; None is the modem's default.
    pub number: Option<String>,
    /// No SIM card in the slot.
    pub no_sim: bool,
    /// The zone the network reports (NITZ), a zoneinfo name. API 30's framework takes its zone
    /// from here on a first boot, not from the boot properties.
    pub zone: Option<String>,
}

impl ModemSetup {
    fn modem(&self) -> Modem {
        let mut m = Modem::new();
        if let Some(n) = &self.number {
            m.set_phone_number(n);
        }
        if self.no_sim {
            m.remove_sim();
        }
        if let Some(zone) = &self.zone {
            // The framework takes the named zone and leaves the offset, so none is worked out.
            m.set_timezone(0, false, zone);
        }
        m
    }
}

#[derive(Default)]
pub struct Telephony {
    setup: ModemSetup,
    modem: Mutex<Modem>,
    port: Mutex<Option<Out>>,
    /// Set while `gsm data` is neither home nor roaming: the cellular NAT (eth0's) drops the
    /// guest's IP packets both ways, as stock's `android_net_disable` does. The AIDL radio HAL
    /// (API 31+) reports data registration from `+CREG` alone, so this is the only way a data
    /// state change alone reaches the guest there. Wi-Fi's NAT never reads it.
    data_off: Arc<AtomicBool>,
}

/// Where unsolicited modem bytes go.
enum Out {
    Console(PortHandle),
    Pipe(PipeCtx),
}

impl Telephony {
    /// A modem that starts as `setup` says, on every guest boot.
    pub fn with_setup(setup: ModemSetup) -> Telephony {
        Telephony { modem: Mutex::new(setup.modem()), setup, ..Telephony::default() }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Modem) -> T) -> T {
        f(&mut self.modem.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn push(&self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        match self.port.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            Some(Out::Console(p)) => p.send(bytes),
            Some(Out::Pipe(ctx)) => {
                ctx.send(HostMsg::Data(bytes));
            }
            None => {}
        }
    }

    /// A new guest boot: fresh modem state (data registered), new port.
    pub fn attach(&self, port: PortHandle) {
        self.with(|m| *m = self.setup.modem());
        self.data_off.store(false, Ordering::Relaxed);
        *self.port.lock().unwrap_or_else(|e| e.into_inner()) = Some(Out::Console(port));
    }

    /// The guest's radio opened `qemud:gsm` (API 30 and older): unsolicited bytes go there from
    /// now on. The modem keeps its state, as it does when the console port is reopened.
    pub fn attach_pipe(&self, ctx: PipeCtx) {
        // Only the legacy reference RIL opens the pipe; it reads the stock modem's answers.
        self.with(|m| m.set_reference_ril(true));
        *self.port.lock().unwrap_or_else(|e| e.into_inner()) = Some(Out::Pipe(ctx));
    }

    /// The `qemud:gsm` pipe `conn` closed: nothing to send unsolicited bytes to until it's reopened.
    pub fn detach_pipe(&self, conn: u64) {
        let mut port = self.port.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(port.as_ref(), Some(Out::Pipe(ctx)) if ctx.conn == conn) {
            *port = None;
        }
    }

    /// AT commands from the guest; returns the modem's answers.
    pub fn guest_input(&self, data: &[u8]) -> Vec<u8> {
        self.with(|m| m.input(data))
    }

    /// Delivers an SMS from `from` to the guest.
    pub fn sms_deliver(&self, from: &str, text: &str) -> Result<(), ModemError> {
        let b = self.with(|m| m.sms_deliver(from, text))?;
        self.push(b);
        Ok(())
    }

    /// Messages the guest sent, as (destination, text).
    pub fn sent_sms(&self) -> Vec<(String, String)> {
        self.with(|m| m.sent_sms().iter().map(|s| (s.to.clone(), s.text.clone())).collect())
    }

    pub fn call(&self, op: CallOp, number: &str) -> Result<(), ModemError> {
        let b = self.with(|m| match op {
            CallOp::Incoming => m.call_incoming(number),
            CallOp::Accept => m.call_accept(number),
            CallOp::Busy => m.call_busy(number),
            CallOp::Cancel => m.call_cancel(number),
            CallOp::Hold => m.call_hold(number),
        })?;
        self.push(b);
        Ok(())
    }

    pub fn list_calls(&self) -> Vec<String> {
        self.with(|m| m.list_calls())
    }

    pub fn set_voice(&self, s: RegState) {
        let b = self.with(|m| m.set_voice_state(s));
        self.push(b);
    }

    /// `gsm data <state>`: the modem's data registration, and the data gate: unless the state
    /// is home or roaming, the cellular NAT drops the guest's traffic until it is again.
    pub fn set_data(&self, s: RegState) {
        let b = self.with(|m| m.set_data_state(s));
        self.data_off.store(!s.registered(), Ordering::Relaxed);
        self.push(b);
    }

    /// The data gate the cellular NAT reads ([`crate::net::Config::data_off`]).
    pub fn data_gate(&self) -> Arc<AtomicBool> {
        self.data_off.clone()
    }

    pub fn states(&self) -> (RegState, RegState) {
        self.with(|m| (m.voice_state(), m.data_state()))
    }

    pub fn set_signal(&self, rssi: u8, ber: u8) {
        let b = self.with(|m| m.set_signal(rssi, ber));
        self.push(b);
    }

    pub fn signal(&self) -> (u8, u8) {
        self.with(|m| m.signal())
    }

    /// The port's host end.
    pub fn backend(self: &Arc<Self>) -> Box<dyn PortBackend> {
        Box::new(ModemPort(self.clone()))
    }
}

#[derive(Clone, Copy, Debug)]
pub enum CallOp {
    Incoming,
    Accept,
    Busy,
    Cancel,
    Hold,
}

struct ModemPort(Arc<Telephony>);

impl PortBackend for ModemPort {
    fn guest_data(&mut self, data: &[u8]) -> Vec<u8> {
        self.0.guest_input(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant};

    use crate::irq::TestLine;
    use crate::pipe::WorkerEvent;
    use crate::virtio::console::{Console, PortSpec, Sink};
    use crate::virtio::queue::tests::{Driver, RAM_BASE};
    use crate::virtio::{Activation, Interrupt, VirtioDevice};
    use emu_hvf::GuestRam;

    #[test]
    fn console_commands_change_the_modem_the_guest_talks_to() {
        let t = Arc::new(Telephony::default());
        let (_console, handles) = Console::new(vec![PortSpec { name: "modem".into(), backend: Box::new(Sink) }]);
        // Before a guest boots there's no port: events still change the modem.
        t.set_signal(20, 3);
        assert_eq!(t.signal(), (20, 3));
        t.attach(handles[0].clone());
        assert_eq!(t.signal(), Modem::new().signal(), "a new boot gets a fresh modem");

        let mut port = t.backend();
        let reply = |port: &mut Box<dyn PortBackend>, at: &str| String::from_utf8_lossy(&port.guest_data(at.as_bytes())).into_owned();
        assert!(reply(&mut port, "AT\r").contains("OK"), "the guest's radio HAL gets answers");
        t.call(CallOp::Incoming, "5551234").expect_err("the radio is off until the HAL turns it on");
        assert!(reply(&mut port, "AT+CFUN=1\r").contains("OK"));

        t.set_voice(RegState::Roaming);
        let gate = t.data_gate();
        assert!(!gate.load(Ordering::Relaxed), "data is on at boot");
        t.set_data(RegState::Searching);
        assert_eq!(t.states(), (RegState::Roaming, RegState::Searching));
        assert!(gate.load(Ordering::Relaxed), "searching carries no data: the NAT drops it");
        t.set_data(RegState::Roaming);
        assert!(!gate.load(Ordering::Relaxed), "roaming carries data");
        for s in [RegState::Unregistered, RegState::Denied] {
            t.set_data(s);
            assert!(gate.load(Ordering::Relaxed), "{s:?} carries no data");
        }

        t.call(CallOp::Incoming, "5551234").expect("ring");
        assert_eq!(t.list_calls().len(), 1);
        assert!(reply(&mut port, "AT+CLCC\r").contains("5551234"), "the HAL's call poll sees it");
        t.call(CallOp::Busy, "5551234").expect_err("busy is for outgoing calls");
        t.call(CallOp::Accept, "5551234").expect("accept");
        t.call(CallOp::Hold, "5551234").expect("hold");
        t.call(CallOp::Cancel, "5551234").expect("hang up");
        assert!(t.list_calls().is_empty());
        t.call(CallOp::Busy, "5550000").expect_err("no such call");

        t.sms_deliver("5551234", "hello").expect("sms");
        assert!(t.sent_sms().is_empty(), "nothing sent by the guest yet");

        t.attach(handles[0].clone());
        assert!(!gate.load(Ordering::Relaxed), "a new boot registers data again");
        assert_eq!(t.states().1, RegState::Home);
    }

    #[test]
    fn every_boot_gets_the_modem_of_the_launch() {
        let (_console, handles) = Console::new(vec![PortSpec { name: "modem".into(), backend: Box::new(Sink) }]);
        let ask = |t: &Telephony, at: &str| String::from_utf8_lossy(&t.guest_input(at.as_bytes())).into_owned();
        let numbered = Telephony::with_setup(ModemSetup {
            number: Some("+5551234567".into()),
            zone: Some("Europe/Paris".into()),
            ..Default::default()
        });
        let bare = Telephony::with_setup(ModemSetup { no_sim: true, ..Default::default() });
        for _ in 0..2 {
            // EF_MSISDN, record 1: an international number (0x91) in swapped digits.
            assert!(ask(&numbered, "AT+CRSM=178,28480,1,4,32\r").contains("06915515325476FF"));
            assert!(ask(&numbered, "AT+CPIN?\r").contains("READY"));
            // The end of the radio's init brings the network's time, with '!' for the zone's '/'.
            assert!(ask(&numbered, "AT+CMGF=0\r").contains(":Europe!Paris"));
            assert!(ask(&bare, "AT+CPIN?\r").contains("+CME ERROR: 10"));
            numbered.attach(handles[0].clone());
            bare.attach(handles[0].clone());
        }
    }

    /// The guest end of a one-port console, enough to see what the host sends the port.
    struct Guest {
        mem: Arc<GuestRam>,
        _dev: Console,
        rx: Driver,
        seen: u16,
        handle: PortHandle,
    }

    const BUFS: u64 = RAM_BASE + 0x10_0000;

    impl Guest {
        /// A console whose port the guest has opened, with receive buffers posted.
        fn open() -> Guest {
            let mem = Arc::new(GuestRam::new(RAM_BASE, 0x40_0000).expect("ram"));
            let (mut dev, handles) = Console::new(vec![PortSpec { name: String::new(), backend: Box::new(Sink) }]);
            let mut q: Vec<Driver> = (0..4).map(|i| Driver::at(RAM_BASE + 0x1000 + i * 0x2000, 16)).collect();
            for b in 0..8u64 {
                q[0].push(&mem, &[(BUFS + b * 256, 256, true)]);
                q[2].push(&mem, &[(BUFS + 0x1000 + b * 64, 64, true)]);
            }
            let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
            let features = dev.features();
            dev.activate(Activation { mem: mem.clone(), irq, queues: q.iter().map(|d| Some(d.cfg)).collect(), features })
                .expect("activate");
            // The control message PORT_OPEN for port 0: id u32, event u16 (6), value u16 (1).
            let mut msg = 0u32.to_le_bytes().to_vec();
            msg.extend_from_slice(&6u16.to_le_bytes());
            msg.extend_from_slice(&1u16.to_le_bytes());
            let tx = RAM_BASE + 0x20_0000;
            mem.write(tx, &msg).expect("ctl");
            q[3].push(&mem, &[(tx, msg.len() as u32, false)]);
            dev.notify(3);
            let rx = q.swap_remove(0);
            Guest { mem, _dev: dev, rx, seen: 0, handle: handles[0].clone() }
        }

        fn drain(&mut self) -> Vec<u8> {
            let mut got = Vec::new();
            while self.rx.used_idx(&self.mem) != self.seen {
                let (id, len) = self.rx.used(&self.mem, self.seen);
                self.seen += 1;
                let mut b = vec![0u8; len as usize];
                self.mem.read(BUFS + u64::from(id) % 8 * 256, &mut b).expect("rx");
                got.extend(b);
            }
            String::from_utf8_lossy(&got).into_owned().into_bytes()
        }

        /// The bytes the port delivers next (waits for the first).
        fn received(&mut self) -> String {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let got = self.drain();
                if !got.is_empty() {
                    return String::from_utf8_lossy(&got).into_owned();
                }
                assert!(Instant::now() < deadline, "nothing arrived on the port");
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        /// True when nothing reaches the port in a short while.
        fn silent(&mut self) -> bool {
            std::thread::sleep(Duration::from_millis(50));
            self.drain().is_empty()
        }
    }

    fn pipe(conn: u64) -> (PipeCtx, Receiver<WorkerEvent>) {
        let (tx, rx) = channel();
        (PipeCtx { conn, events: tx }, rx)
    }

    /// The bytes queued on a pipe's channel, with the connection each was sent for.
    fn sent(rx: &Receiver<WorkerEvent>) -> Vec<(u64, String)> {
        rx.try_iter()
            .map(|e| match e {
                WorkerEvent::Host { conn, msg: HostMsg::Data(d) } => (conn, String::from_utf8_lossy(&d).into_owned()),
                _ => panic!("unexpected event"),
            })
            .collect()
    }

    fn radio_on(t: &Telephony) {
        assert!(String::from_utf8_lossy(&t.guest_input(b"AT+CFUN=1\r")).contains("OK"));
    }

    #[test]
    fn events_with_the_console_port_attached_land_on_the_port() {
        let t = Telephony::default();
        let mut guest = Guest::open();
        t.attach(guest.handle.clone());
        radio_on(&t);
        t.sms_deliver("5551234", "hello").expect("sms");
        let got = guest.received();
        assert!(got.starts_with("+CMT: "), "{got:?}");
        t.call(CallOp::Incoming, "5551234").expect("ring");
        assert!(guest.received().contains("RING\r"));
    }

    #[test]
    fn attach_pipe_moves_output_to_the_pipe_and_turns_on_the_reference_ril() {
        let t = Telephony::default();
        let mut guest = Guest::open();
        t.attach(guest.handle.clone());
        radio_on(&t);
        let before = t.guest_input(b"AT+CTEC?\r");
        let (ctx, rx) = pipe(7);
        t.attach_pipe(ctx);
        assert_ne!(t.guest_input(b"AT+CTEC?\r"), before, "the reference RIL answers as the stock modem does");

        t.sms_deliver("5551234", "hello").expect("sms");
        t.call(CallOp::Incoming, "5551234").expect("ring");
        let out = sent(&rx);
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(out.iter().all(|(conn, _)| *conn == 7), "{out:?}");
        assert!(out[0].1.starts_with("+CMT: "), "{out:?}");
        assert!(out[1].1.contains("RING\r"), "{out:?}");
        assert!(guest.silent(), "the console port hears nothing once the pipe opened");
    }

    #[test]
    fn detach_pipe_only_stops_output_for_the_current_connection() {
        let t = Telephony::default();
        radio_on(&t);
        let (first, first_rx) = pipe(1);
        let (second, second_rx) = pipe(2);
        t.attach_pipe(first);
        t.attach_pipe(second);
        t.set_signal(20, 3);
        assert!(sent(&first_rx).is_empty(), "the newest pipe wins");
        assert!(sent(&second_rx).iter().any(|(conn, d)| *conn == 2 && d.contains("+CSQ")));

        t.detach_pipe(1);
        t.set_signal(10, 1);
        assert!(!sent(&second_rx).is_empty(), "a stale connection's close leaves the current pipe attached");

        t.detach_pipe(2);
        t.set_signal(5, 0);
        assert!(sent(&second_rx).is_empty() && sent(&first_rx).is_empty(), "the current pipe's close stops output");
        assert_eq!(t.signal(), (5, 0), "the modem still changes");
    }

    #[test]
    fn events_with_no_port_change_modem_state_only() {
        let t = Telephony::default();
        radio_on(&t);
        t.set_voice(RegState::Roaming);
        t.set_signal(20, 3);
        t.sms_deliver("5551234", "hello").expect("sms");
        t.call(CallOp::Incoming, "5551234").expect("ring");
        assert_eq!(t.list_calls().len(), 1);
        assert_eq!(t.states().0, RegState::Roaming);
        assert_eq!(t.signal(), (20, 3));

        // The same after the only pipe closed.
        let (ctx, rx) = pipe(3);
        t.attach_pipe(ctx);
        t.detach_pipe(3);
        t.set_signal(7, 1);
        assert!(sent(&rx).is_empty());
        assert_eq!(t.signal(), (7, 1));
    }

    #[test]
    fn attach_after_a_pipe_returns_to_the_console_with_a_fresh_modem() {
        let t = Telephony::default();
        let (ctx, rx) = pipe(4);
        t.attach_pipe(ctx);
        t.set_signal(20, 3);
        assert!(!sent(&rx).is_empty());
        let mut guest = Guest::open();
        t.attach(guest.handle.clone());
        assert_eq!(t.signal(), Modem::new().signal(), "a new boot gets a fresh modem");
        radio_on(&t);
        let fresh = Telephony::default();
        radio_on(&fresh);
        assert_eq!(t.guest_input(b"AT+CTEC?\r"), fresh.guest_input(b"AT+CTEC?\r"), "the reference RIL is off again");

        t.sms_deliver("5551234", "hello").expect("sms");
        assert!(guest.received().starts_with("+CMT: "));
        assert!(sent(&rx).is_empty(), "the old pipe hears nothing");
    }

    #[test]
    fn the_data_gate_follows_set_data_across_a_pipe_attach() {
        let t = Telephony::default();
        let gate = t.data_gate();
        radio_on(&t);
        t.guest_input(b"AT+CGREG=2\r"); // the guest asks for registration URCs
        t.set_data(RegState::Searching);
        assert!(gate.load(Ordering::Relaxed));
        let (ctx, rx) = pipe(5);
        t.attach_pipe(ctx);
        assert!(gate.load(Ordering::Relaxed), "a pipe attach keeps the gate and the modem's state");
        assert_eq!(t.states().1, RegState::Searching);
        t.set_data(RegState::Home);
        assert!(!gate.load(Ordering::Relaxed));
        assert!(sent(&rx).iter().all(|(conn, _)| *conn == 5));
        t.set_data(RegState::Denied);
        assert!(gate.load(Ordering::Relaxed));
        assert!(!sent(&rx).is_empty(), "data registration reaches the pipe");
    }
}
