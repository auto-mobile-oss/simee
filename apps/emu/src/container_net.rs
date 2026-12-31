//! The network of a device in a container: the NAT emu's virtual machines have (`emu_vmm::net`) on the TAP device
//! that is the container's `eth0`, so the console's `network`, `proxy` and `redir` do there what they do for one.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;

use crate::console;

/// What the console changes and the NAT reads.
#[derive(Default)]
pub struct Net {
    conditions: Arc<Mutex<sim_core::network::Conditions>>,
    flows: Arc<Mutex<sim_core::network::NatFlows>>,
    redirects: Arc<emu_vmm::net::redirect::Redirects>,
    /// The modem of the guest's radio, whose data gate the NAT reads.
    telephony: Arc<emu_vmm::telephony::Telephony>,
    /// Another program carries the frames, so nothing here changes them.
    absent: AtomicBool,
}

impl Net {
    /// What the command line asks for (`-netspeed`, `-netdelay`, `-dns-server`, `-http-proxy`, `-tcpdump`).
    pub fn new(opts: &crate::args::Opts) -> Result<Net> {
        let flows = crate::instance::nat_flows(opts)?;
        let telephony = Arc::new(emu_vmm::telephony::Telephony::with_setup(crate::instance::modem_setup(opts)));
        Ok(Net { conditions: Arc::new(Mutex::new(opts.network)), flows: Arc::new(Mutex::new(flows)), telephony, ..Net::default() })
    }

    pub fn telephony(&self) -> &Arc<emu_vmm::telephony::Telephony> {
        &self.telephony
    }

    /// The console's commands about the network; none for any other, or without a NAT to do them.
    pub fn command(&self, words: &[&str]) -> Option<String> {
        if self.absent.load(Ordering::Relaxed) {
            return None;
        }
        if let ["gsm", "data", state] = words {
            return Some(console::gsm_state(&self.telephony, "data", state));
        }
        console::net_command(&console::NetState { network: &self.conditions, nat_flows: &self.flows, redirects: &self.redirects }, words)
    }

    /// No NAT serves the container: another program carries its frames.
    pub fn absent(&self) {
        self.absent.store(true, Ordering::Relaxed);
    }

    /// Carries `tap`'s frames on a thread, until emu ends.
    #[cfg(target_os = "linux")]
    pub fn serve(&self, tap: std::os::fd::OwnedFd) -> Result<()> {
        let nat = emu_vmm::net::Nat::new(emu_vmm::net::Config {
            network: self.conditions.clone(),
            flows: self.flows.clone(),
            data_off: Some(self.telephony.data_gate()),
            redirects: Some(self.redirects.clone()),
            ..Default::default()
        })?;
        std::thread::Builder::new().name("container-net".into()).spawn(move || {
            if let Err(e) = carry(&tap, nat) {
                eprintln!("emu: the container's network stopped: {e}");
            }
        })?;
        Ok(())
    }
}

/// Moves frames between `tap` and `net` until the device is gone.
#[cfg(target_os = "linux")]
fn carry(tap: &std::os::fd::OwnedFd, mut net: impl emu_vmm::virtio::net::Backend) -> std::io::Result<()> {
    use rustix::event::{PollFd, PollFlags, poll};
    use rustix::io::Errno;
    /// Frames one way before the other gets its turn.
    const TURN: usize = 64;

    let bell = Arc::new(emu_vmm::virtio::Doorbell::default());
    net.attach(emu_vmm::virtio::net::RxReady::new(bell.clone()));
    let rung = bell.kernel_fd().ok_or_else(|| std::io::Error::other("no eventfd"))?;
    let mut frame = vec![0; 1 << 16];
    loop {
        let mut fds = [PollFd::new(tap, PollFlags::IN), PollFd::new(&rung, PollFlags::IN)];
        match poll(&mut fds, None) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
        // Taken before the frames it announced, so a ring for later ones isn't lost.
        if !fds[1].revents().is_empty() {
            bell.wait_timeout(std::time::Duration::ZERO);
        }
        loop {
            let mut idle = true;
            for _ in 0..TURN {
                match rustix::io::read(tap, &mut frame) {
                    Ok(n) => net.transmit(&frame[..n]),
                    Err(Errno::AGAIN) => break,
                    Err(Errno::INTR) => {}
                    Err(e) => return Err(e.into()),
                }
                idle = false;
            }
            for _ in 0..TURN {
                let Some(f) = net.receive() else { break };
                // The guest may have taken the interface down: the frame is lost, as on a cable.
                let _ = rustix::io::write(tap, &f);
                idle = false;
            }
            if idle {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_console_sets_what_the_nat_reads() {
        let net = Net::new(&crate::args::Opts::default()).expect("net");
        let run = |line: &str| net.command(&line.split(' ').collect::<Vec<_>>());
        assert_eq!(run("network speed gsm").as_deref(), Some("OK"));
        assert_eq!(run("network delay 100").as_deref(), Some("OK"));
        let status = run("network status").expect("an answer");
        assert!(status.contains("14400 bits") && status.contains("100 ms"), "{status}");
        assert_eq!(run("gsm data off").as_deref(), Some("OK"));
        assert!(net.telephony.data_gate().load(Ordering::Relaxed), "offline");
        assert_eq!(run("gsm data on").as_deref(), Some("OK"));
        assert!(!net.telephony.data_gate().load(Ordering::Relaxed));
        assert!(run("gsm data sideways").expect("an answer").starts_with("KO: bad state"));
        assert_eq!(run("proxy clear").as_deref(), Some("OK"));
        assert_eq!(run("redir list").as_deref(), Some("no active redirections\r\nOK"));
        // Not the network's.
        for other in ["gsm call 5551234", "gsm status", "sensor status"] {
            assert_eq!(run(other), None, "{other}");
        }
        net.absent();
        assert_eq!(run("network delay 100"), None, "never a false OK");
    }

    /// A pair of sockets that keep each datagram whole stands in for the device.
    #[cfg(target_os = "linux")]
    #[test]
    fn frames_go_both_ways_and_the_nat_answers_for_the_gateway() {
        use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};
        let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
        let (tap, guest) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, flags, None).expect("pair");
        Net::default().serve(tap).expect("serve");
        // Who has 10.0.2.2? Tell 10.0.2.15.
        let mut ask = [0u8; 42];
        ask[..6].fill(0xff);
        ask[6..12].copy_from_slice(&emu_vmm::virtio::net::DEFAULT_MAC);
        ask[12..22].copy_from_slice(&[8, 6, 0, 1, 8, 0, 6, 4, 0, 1]);
        ask[22..28].copy_from_slice(&emu_vmm::virtio::net::DEFAULT_MAC);
        ask[28..32].copy_from_slice(&[10, 0, 2, 15]);
        ask[38..42].copy_from_slice(&[10, 0, 2, 2]);
        rustix::io::write(&guest, &ask).expect("ask");
        let mut answer = [0u8; 1600];
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let n = loop {
            match rustix::io::read(&guest, &mut answer) {
                Ok(n) if answer[12..14] == [8, 6] => break n,
                Ok(_) => {}
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
            assert!(std::time::Instant::now() < until, "no answer");
        };
        assert!(n >= 42, "{n}");
        assert_eq!((&answer[20..22], &answer[28..32]), (&[0, 2][..], &[10, 0, 2, 2][..]), "a reply, from the gateway");
        assert_eq!(answer[22..28], emu_vmm::net::GATEWAY_MAC);
    }
}
