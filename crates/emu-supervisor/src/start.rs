//! Starting the supervisor beside the container, and handing it the container's calls.

use std::mem::MaybeUninit;
use std::os::fd::{AsFd, IntoRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

use rustix::io::{FdFlags, IoSlice, IoSliceMut, fcntl_setfd};
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags,
    SocketType, recvmsg, sendmsg, socketpair,
};

use crate::{filter, serve, sys};

/// The variable that names the descriptor of the supervisor's socket on the way to [`hand_over`].
const SOCKET: &str = "SIMEE_SUPERVISOR";

/// Starts this executable with `args`, which must lead to [`supervise`]. Call it as root of the
/// container's user namespace, before the container has a pid namespace. The programs this process
/// becomes keep the supervisor's socket, which the returned variable names: they need it in their
/// environment. When they are gone, so is the supervisor.
pub fn start(args: &[String]) -> Result<(&'static str, String), String> {
    let at = |what: &'static str| move |e: rustix::io::Errno| format!("{what}: {e}");
    let (ours, theirs) =
        socketpair(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC, None).map_err(at("the supervisor's socket"))?;
    Command::new("/proc/self/exe")
        .arg0("simee-supervisor")
        .args(args)
        .stdin(Stdio::from(theirs))
        .spawn()
        .map_err(|e| format!("starting the supervisor: {e}"))?;
    // It has what it needs of the host once it answers: the container's root replaces it soon.
    if rustix::io::read(&ours, &mut [0]).map_err(at("waiting for the supervisor"))? == 0 {
        return Err("the supervisor didn't start; its message is in the log".into());
    }
    fcntl_setfd(&ours, FdFlags::empty()).map_err(at("keeping the supervisor's socket"))?;
    // It outlives this program on purpose: `hand_over` closes it.
    Ok((SOCKET, ours.into_raw_fd().to_string()))
}

/// The supervisor itself: takes the listener from its stdin and answers until the container is gone.
pub fn supervise() -> Result<(), String> {
    // The process that started it becomes the container's `unshare`, which lives as long as it.
    rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL)).map_err(|e| format!("PR_SET_PDEATHSIG: {e}"))?;
    let host = serve::Host::open().map_err(|e| format!("opening /proc: errno {}", e.0))?;
    rustix::io::write(std::io::stdin(), &[1]).map_err(|e| format!("telling the launcher: {e}"))?;
    match receive(std::io::stdin()).map_err(|e| format!("taking over the container's calls: {e}"))? {
        Some(listener) => serve::serve(host, listener),
        // The launch failed before there was a container.
        None => Ok(()),
    }
}

/// Gives the supervisor [`start`] left the calls of this process and all it starts, and marks every
/// descriptor but stdin, stdout and stderr to close: zygote aborts over one it doesn't know. Nothing
/// to do where there is no supervisor.
pub fn hand_over() -> Result<(), String> {
    let Some(number) = std::env::var(SOCKET).ok() else { return Ok(()) };
    let number = number.parse().map_err(|_| format!("{SOCKET}={number}: not a descriptor"))?;
    let socket = sys::inherited(number).map_err(|e| format!("the supervisor's socket: {e}"))?;
    let listener = sys::install(&filter::program(&filter::HOST))
        .map_err(|e| format!("the system call filter (seccomp with user notification, Linux 5.11): {e}"))?;
    send(&socket, &listener).map_err(|e| format!("handing the container's calls to the supervisor: {e}"))?;
    sys::keep_only_stdio().map_err(|e| format!("close_range: {e}"))
}

/// Sends a byte with `fd` over a Unix socket.
pub fn send(socket: impl AsFd, fd: &OwnedFd) -> rustix::io::Result<()> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let fds = [fd.as_fd()];
    control.push(SendAncillaryMessage::ScmRights(&fds));
    sendmsg(socket, &[IoSlice::new(&[1])], &mut control, SendFlags::NOSIGNAL)?;
    Ok(())
}

/// Takes a byte and the descriptor that came with it; none when it came alone or the other end is gone.
pub fn receive(socket: impl AsFd) -> rustix::io::Result<Option<OwnedFd>> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut byte = [0];
    recvmsg(socket, &mut [IoSliceMut::new(&mut byte)], &mut control, RecvFlags::CMSG_CLOEXEC)?;
    Ok(control.drain().find_map(|m| match m {
        RecvAncillaryMessage::ScmRights(mut fds) => fds.next(),
        _ => None,
    }))
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;

    use super::*;

    #[test]
    fn a_descriptor_crosses_the_socket_and_a_closed_one_brings_none() {
        let pair = || socketpair(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC, None).expect("a pair");
        let (a, b) = pair();
        let file: OwnedFd = std::fs::File::open("/proc/self/status").expect("a file").into();
        send(&a, &file).expect("sent");
        let got = receive(&b).expect("received").expect("a descriptor");
        assert_ne!(got.as_raw_fd(), file.as_raw_fd());
        assert!(std::io::read_to_string(std::fs::File::from(got)).expect("readable").contains("Tgid:"));
        let (a, b) = pair();
        drop(a);
        assert!(receive(&b).expect("no error").is_none());
    }
}
