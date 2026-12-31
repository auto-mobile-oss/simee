//! The container's `eth0` as a TAP device in the launcher's hands, and connections to the guest's own
//! loopback, both from a process of ours inside the container's namespaces.
//!
//! The launcher has threads and may not enter a user namespace itself. So it starts the helper
//! (`crate::helper`'s `netns`), which enters the container's user and network namespaces, makes `eth0`
//! and sends its descriptor back over a socket: whoever reads and writes it is the network
//! (`emu_vmm::net`, in `emu`). Then the helper answers each byte on that socket with a connection to
//! the guest's adbd over the guest's loopback. adb so never crosses `eth0`, and the network a test
//! slows down or cuts off doesn't take adb with it. It ends when the launcher's end of the socket does.

use std::net::{Ipv4Addr, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use crate::launch::{Error, Helper, Result};
use crate::net::GUEST_IFNAME;

/// The guest's side of the network, as `emu_vmm::net::Config`'s defaults have it (and the stock emulator).
pub const GUEST: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
pub const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
pub const RESOLVER: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
const PREFIX: u8 = 24;
/// The stock emulator's address for its first network card.
const MAC: &str = "52:54:00:12:34:56";
/// How long the helper may take to make the device, or a connection.
const DEADLINE: Duration = Duration::from_secs(10);

/// What makes `eth0` a working interface, run inside the namespaces.
pub fn setup() -> Vec<Vec<String>> {
    [
        format!("ip link set {GUEST_IFNAME} address {MAC}"),
        format!("ip addr add {GUEST}/{PREFIX} dev {GUEST_IFNAME}"),
        format!("ip link set {GUEST_IFNAME} up"),
        format!("ip route add default via {GATEWAY} dev {GUEST_IFNAME}"),
    ]
    .map(|c| c.split(' ').map(String::from).collect())
    .to_vec()
}

/// The launcher's end of the helper: asks for connections to the guest's adbd.
pub struct Guest(Mutex<UnixStream>);

impl Guest {
    /// Starts the helper for the container whose namespaces process `pid` holds. Returns its process, this end and
    /// the TAP device; its errors go to `log`.
    pub fn start(helper: &Helper, pid: u32, log: &Path) -> Result<(Child, Guest, OwnedFd)> {
        let net = |what: &str| {
            let what = what.to_owned();
            move |e: std::io::Error| Error::Net(format!("{what}: {e}"))
        };
        let (ours, theirs) = UnixStream::pair().map_err(net("the network helper's socket"))?;
        ours.set_read_timeout(Some(DEADLINE)).map_err(net("the network helper's socket"))?;
        let errors = std::fs::OpenOptions::new().create(true).append(true).open(log).map_err(net("opening the network's log"))?;
        let argv = helper.argv(&["netns".into(), pid.to_string()]);
        let mut child = Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir("/")
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            .stderr(errors)
            .spawn()
            .map_err(net("starting the network helper"))?;
        match receive(&ours) {
            Ok(tap) => Ok((child, Guest(Mutex::new(ours)), tap)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(Error::Net(format!("the container got no network device: {e}: {}", crate::net::log_tail(log))))
            }
        }
    }

    /// A connection to the guest's adbd.
    pub fn connect(&self) -> std::io::Result<TcpStream> {
        use std::io::Write as _;
        let socket = self.0.lock().unwrap_or_else(|e| e.into_inner());
        (&*socket).write_all(&[1])?;
        receive(&socket).map(TcpStream::from)
    }
}

/// The descriptor the helper answered with.
fn receive(socket: &UnixStream) -> std::io::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    return emu_supervisor::receive(socket)?.ok_or_else(|| std::io::ErrorKind::ConnectionRefused.into());
    #[cfg(not(target_os = "linux"))]
    {
        let _ = socket;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// The helper: enters the namespaces of process `pid`, whose user this process is or may become, and serves the
/// socket on its stdin.
#[cfg(target_os = "linux")]
pub fn serve(pid: u32) -> std::result::Result<(), String> {
    use rustix::process::{Gid, Uid};
    use rustix::thread::{LinkNameSpaceType, move_into_link_name_space, set_thread_groups, set_thread_res_gid, set_thread_res_uid};
    use std::io::{Read as _, Write as _};
    use std::os::fd::AsFd as _;

    let at = |what: &'static str| move |e: rustix::io::Errno| format!("{what}: {e}");
    let open = |ns: &str| std::fs::File::open(format!("/proc/{pid}/ns/{ns}")).map_err(|e| format!("the container's {ns} namespace: {e}"));
    let (user, net) = (open("user")?, open("net")?);
    move_into_link_name_space(user.as_fd(), Some(LinkNameSpaceType::User)).map_err(at("entering the container's user namespace"))?;
    move_into_link_name_space(net.as_fd(), Some(LinkNameSpaceType::Network)).map_err(at("entering the container's network namespace"))?;
    // Its root, so that the commands below keep the capabilities this process has now.
    set_thread_groups(&[]).map_err(at("clearing the supplementary groups"))?;
    set_thread_res_gid(Gid::ROOT, Gid::ROOT, Gid::ROOT).map_err(at("becoming gid 0"))?;
    set_thread_res_uid(Uid::ROOT, Uid::ROOT, Uid::ROOT).map_err(at("becoming uid 0"))?;

    let tap = emu_supervisor::tap(GUEST_IFNAME).map_err(|e| format!("making {GUEST_IFNAME} with /dev/net/tun: {e}"))?;
    for argv in setup() {
        let out = Command::new(&argv[0]).args(&argv[1..]).stdin(Stdio::null()).output().map_err(|e| format!("running {}: {e}", argv[0]))?;
        if !out.status.success() {
            return Err(format!("`{}` failed: {}", argv.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
        }
    }
    let mut socket = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned().map_err(|e| format!("the launcher's socket: {e}"))?);
    let sent = |e: rustix::io::Errno| format!("answering the launcher: {e}");
    emu_supervisor::send(&socket, &tap).map_err(sent)?;
    drop(tap);
    let adbd = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, crate::net::GUEST_ADB_PORT));
    while let Ok(1) = socket.read(&mut [0]) {
        match TcpStream::connect_timeout(&adbd, Duration::from_secs(2)) {
            Ok(adb) => emu_supervisor::send(&socket, &OwnedFd::from(adb)).map_err(sent)?,
            // A byte without a descriptor: adbd isn't listening (yet).
            Err(_) => socket.write_all(&[0]).map_err(|e| format!("answering the launcher: {e}"))?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guests_interface_is_the_stock_emulators() {
        let lines: Vec<String> = setup().iter().map(|c| c.join(" ")).collect();
        assert_eq!(
            lines,
            [
                "ip link set eth0 address 52:54:00:12:34:56",
                "ip addr add 10.0.2.15/24 dev eth0",
                "ip link set eth0 up",
                "ip route add default via 10.0.2.2 dev eth0",
            ]
        );
    }

    #[test]
    fn a_helper_that_fails_is_reported_with_what_it_said() {
        let log = std::env::temp_dir().join(format!("emu-tap-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&log);
        let helper = Helper { program: "/bin/sh".into(), prefix: vec!["-c".into(), "echo no such luck >&2".into()] };
        let e = Guest::start(&helper, 1, &log).err().expect("no device").to_string();
        assert!(e.contains("no network device"), "{e}");
        // Elsewhere nothing waits for it, so it may not have said it yet.
        assert!(!cfg!(target_os = "linux") || e.contains("no such luck"), "{e}");
        std::fs::remove_file(&log).expect("cleanup");
    }
}
