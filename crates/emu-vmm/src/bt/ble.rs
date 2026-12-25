//! The simulated BLE peripheral in a device's radio range (#2524), as emu's console drives it
//! (`ble start|set|status|stop`, [`sim_core::ble_console`]).
//!
//! It joins the netsimd the guest's `bluetooth` port is bridged to ([`super::netsim`]) as a device of
//! its own, so the guest finds it by scanning, and so does every other device in the netsim group:
//! netsimd has no radio that only one device hears. With the built-in controller there is no radio to
//! share, and a start is refused. One runs at a time. It outlives a guest reboot, and ends with
//! `stop` or with this process, whose connection netsimd sees close however it exits.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sim_core::ble_console::{Command, Status};
use sim_core::ble_peripheral::{Peripheral, Uuid};
use sim_core::netsim::{DeviceInfo, format_address, init_frame, parse_address};

use super::netsim::Link;
use super::peripheral::{Running, State};

/// How long a start waits for the controller to advertise: seven commands over loopback.
const START: Duration = Duration::from_secs(5);

const NO_RADIO: &str = "this device's Bluetooth has the built-in controller, which has no peers: boot it in a netsim group \
     (`emu -bt-netsim GROUP`, or SIMEE_BT_NETSIM=GROUP in the environment of what boots it)";
const NONE: &str = "no BLE peripheral runs on this device: start one first";

/// The netsimd the guest's Bluetooth joined.
pub struct Radio {
    /// Its packet stream.
    pub addr: SocketAddr,
    pub group: String,
    /// The guest's own device in it.
    pub device: DeviceInfo,
}

/// The device's peripheral, when one runs.
#[derive(Default)]
pub struct Ble {
    /// `None`: the guest has the built-in controller.
    radio: Option<Radio>,
    running: Mutex<Option<Arc<Running>>>,
}

impl Ble {
    pub fn new(radio: Option<Radio>) -> Ble {
        Ble { radio, running: Mutex::default() }
    }

    /// Runs a console command and says how the peripheral is after it.
    pub fn run(&self, command: Command) -> Result<Status, String> {
        // Held through a start, so two can't both pass the check.
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        match command {
            Command::Start(p) => {
                if running.is_some() {
                    return Err("a BLE peripheral runs on this device already: stop it first".into());
                }
                *running = Some(start(self.radio.as_ref().ok_or(NO_RADIO)?, &p)?);
            }
            Command::Set { characteristic, value } => set(running.as_deref().ok_or(NONE)?, characteristic, &value)?,
            Command::Status => {}
            Command::Stop => {
                if let Some(r) = running.take() {
                    r.stop();
                }
            }
        }
        let Some(r) = running.as_ref() else { return Ok(Status::default()) };
        Ok(Status { group: self.radio.as_ref().map(|r| r.group.clone()), ..r.status() })
    }
}

fn set(r: &Running, characteristic: Uuid, value: &[u8]) -> Result<(), String> {
    let handle =
        r.value_handle(&characteristic.to_string()).ok_or_else(|| format!("the peripheral has no characteristic {characteristic}"))?;
    if r.set_value(handle, value) { Ok(()) } else { Err(format!("characteristic {characteristic} didn't take the value")) }
}

/// Joins `radio` as `p` and waits until it advertises; nothing is left running when it doesn't.
fn start(radio: &Radio, p: &Peripheral) -> Result<Arc<Running>, String> {
    let address = match &p.address {
        Some(a) => parse_address(a)?,
        // The same at every start on this device, and another on every other.
        None => super::address_for(&[&radio.device.address[..], b"ble"].concat()),
    };
    if address == radio.device.address {
        return Err(format!("{} is this device's own Bluetooth address: give the peripheral another", format_address(address)));
    }
    let p = Peripheral { address: Some(format_address(address)), ..p.clone() };
    // A name of its own: netsimd takes chips of one name for one device.
    let info = DeviceInfo { name: format!("{} BLE peripheral", radio.device.name), address, ..radio.device.clone() };
    let link = Link::connect(radio.addr, init_frame(&info)).map_err(|e| format!("netsimd at {} doesn't answer: {e}", radio.addr))?;
    let running = Running::start(&link, &p)?;
    let deadline = Instant::now() + START;
    let why = loop {
        match running.state() {
            State::Ready => return Ok(running),
            State::Failed(status) => break format!("the controller refused the peripheral (HCI status {status:#04x})"),
            _ if Instant::now() >= deadline => {
                break format!("netsimd at {} didn't bring the peripheral up within {} s", radio.addr, START.as_secs());
            }
            _ => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    running.stop();
    Err(why)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc::{Receiver, channel};

    use sim_core::ble_console;
    use sim_core::ble_peripheral::{Characteristic, Service};
    use sim_core::netsim::{Deframer, frame};

    use super::super::hci::op;
    use super::*;

    fn lock() -> Peripheral {
        Peripheral {
            name: "Lock".into(),
            services: vec![Service {
                uuid: "180F".into(),
                characteristics: vec![Characteristic {
                    uuid: "2A19".into(),
                    properties: vec!["read".into(), "notify".into()],
                    value: "5a".into(),
                }],
            }],
            ..Default::default()
        }
    }

    fn device() -> DeviceInfo {
        DeviceInfo { name: "pixel".into(), address: [0xBB, 0xBB, 0xBB, 1, 2, 3], ..Default::default() }
    }

    /// Reads `s` as netsimd does: the init frame, then a Command Complete with `status` for each
    /// command. Passes on the init frame, the command that starts advertising and, when the
    /// connection ends, an empty one.
    fn serve(mut s: TcpStream, status: u8, seen: &std::sync::mpsc::Sender<Vec<u8>>) {
        let (mut d, mut buf, mut first) = (Deframer::default(), [0u8; 512], true);
        while let Ok(n @ 1..) = s.read(&mut buf) {
            for f in d.push(&buf[..n]).expect("frames") {
                let init = std::mem::take(&mut first);
                if !init {
                    let _ = s.write_all(&frame(&[4, 0x0e, 4, 1, f[1], f[2], status]));
                }
                if init || f[1..3] == op::LE_SET_ADVERTISING_ENABLE.to_le_bytes() {
                    let _ = seen.send(f);
                }
            }
        }
        let _ = seen.send(Vec::new());
    }

    /// A netsimd whose controller answers with `status`, what [`serve`] passes on, and its connections.
    fn netsimd(status: u8) -> (Ble, Receiver<Vec<u8>>, Receiver<TcpStream>) {
        let server = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = server.local_addr().expect("addr");
        let ((tx, rx), (streams, held)) = (channel(), channel());
        std::thread::spawn(move || {
            for s in server.incoming().flatten() {
                let _ = streams.send(s.try_clone().expect("clone"));
                let tx = tx.clone();
                std::thread::spawn(move || serve(s, status, &tx));
            }
        });
        (Ble::new(Some(Radio { addr, group: "g".into(), device: device() })), rx, held)
    }

    const WAIT: Duration = Duration::from_secs(10);

    /// LE Set Advertising Enable, on.
    const ADVERTISE: [u8; 5] = [1, 0x0a, 0x20, 1, 1];

    #[test]
    fn a_peripheral_joins_the_guests_netsimd_changes_and_leaves() {
        let (ble, seen, _held) = netsimd(0);
        assert_eq!(ble.run(Command::Status), Ok(Status::default()));
        let on = ble.run(Command::Start(lock())).expect("start");
        assert_eq!((on.state, on.name.as_deref(), on.group.as_deref()), (ble_console::State::Advertising, Some("Lock"), Some("g")));
        let address = on.address.clone().expect("address");
        assert!(address.starts_with("BB:BB:BB:") && address != "BB:BB:BB:01:02:03", "its own: {address}");
        let init = String::from_utf8(seen.recv_timeout(WAIT).expect("joined")).expect("json");
        let mine = sim_core::netsim::wire_address(parse_address(&address).expect("address"));
        assert!(init.contains("pixel BLE peripheral") && init.contains(&mine), "{init}");
        assert_eq!(seen.recv_timeout(WAIT).expect("advertises"), ADVERTISE);
        assert!(ble.run(Command::Start(lock())).expect_err("one at a time").contains("already"));
        let set = ble.run(Command::set("2A19", "10").expect("set")).expect("set");
        assert_eq!(set.services[0].characteristics[0].value, "10");
        assert!(ble.run(Command::set("2A1A", "10").expect("set")).expect_err("no such").contains("no characteristic 2a1a"));
        assert_eq!(ble.run(Command::Stop), Ok(Status::default()));
        assert_eq!(seen.recv_timeout(WAIT).expect("hung up"), Vec::<u8>::new(), "netsimd sees it leave");
        assert_eq!(ble.run(Command::Stop), Ok(Status::default()), "stopping nothing is fine");
        // The next one can start, at the address it asks for.
        let p = Peripheral { address: Some("f0:f1:f2:f3:f4:f5".into()), ..lock() };
        assert_eq!(ble.run(Command::Start(p)).expect("again").address.as_deref(), Some("F0:F1:F2:F3:F4:F5"));
        ble.run(Command::Stop).expect("stop");
    }

    #[test]
    fn it_starts_over_on_a_netsimd_that_dropped_it() {
        let (ble, seen, held) = netsimd(0);
        ble.run(Command::Start(lock())).expect("start");
        ble.run(Command::set("2A19", "10").expect("set")).expect("set");
        let init = seen.recv_timeout(WAIT).expect("joined");
        assert_eq!(seen.recv_timeout(WAIT).expect("advertises"), ADVERTISE);
        held.recv_timeout(WAIT).expect("its connection").shutdown(std::net::Shutdown::Both).expect("drop");
        assert_eq!(seen.recv_timeout(WAIT).expect("dropped"), Vec::<u8>::new());
        assert_eq!(seen.recv_timeout(WAIT).expect("joined again"), init, "the same device");
        assert_eq!(seen.recv_timeout(WAIT).expect("advertises again"), ADVERTISE);
        let back = ble.run(Command::Status).expect("status");
        assert_eq!(back.services[0].characteristics[0].value, "10", "with the value it had");
        ble.run(Command::Stop).expect("stop");
    }

    #[test]
    fn a_start_that_fails_says_why_and_leaves_nothing() {
        let (ble, seen, _held) = netsimd(0x0c);
        assert!(ble.run(Command::Start(lock())).expect_err("refused").contains("0x0c"));
        seen.recv_timeout(WAIT).expect("joined");
        assert_eq!(seen.recv_timeout(WAIT).expect("hung up"), Vec::<u8>::new());
        assert_eq!(ble.run(Command::Status), Ok(Status::default()));
        let own = Peripheral { address: Some("BB:BB:BB:01:02:03".into()), ..lock() };
        assert!(ble.run(Command::Start(own)).expect_err("the guest's").contains("own Bluetooth address"));
        // No netsim group: no radio to join, and nothing to change.
        let alone = Ble::default();
        assert!(alone.run(Command::Start(lock())).expect_err("no radio").contains("-bt-netsim"));
        assert!(alone.run(Command::set("2A19", "10").expect("set")).expect_err("none").contains("start one first"));
        assert_eq!(alone.run(Command::Status), Ok(Status::default()));
    }
}
