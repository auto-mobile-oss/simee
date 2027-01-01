//! The host's side of a container's HALs (#210): each is a program of simee's (`crates/emu-container/native/`) that the
//! guest's init starts and that talks over a Unix socket to the service a virtual machine's HAL reaches through a
//! pipe (`emu_vmm::pipe`).

use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, mpsc};

use anyhow::{Context as _, Result};
use emu_container::launch::Hal;
use emu_vmm::pipe::{PipeCtx, PipeService, WorkerEvent};

/// Serves `service`'s `pipe` to the guest's `program`: `<name>.sock` and `<name>.dex` in the AVD's state directory.
pub fn serve(state: &Path, name: &'static str, program: &[u8], pipe: &'static str, service: impl PipeService + 'static) -> Result<Hal> {
    serve_with(state, name, program, move |stream, conn| answer(stream, conn, pipe, &service))
}

/// Serves the guest's `program` with `answer`, which gets each connection and its number and must not wait on it.
pub fn serve_with(
    state: &Path,
    name: &'static str,
    program: &[u8],
    answer: impl Fn(UnixStream, u64) -> Result<()> + Send + 'static,
) -> Result<Hal> {
    let dex = state.join(format!("{name}.dex"));
    std::fs::write(&dex, program).with_context(|| format!("writing {}", dex.display()))?;
    let socket = listen_with(&state.join(format!("{name}.sock")), name, answer)?;
    Ok(Hal { socket, program: dex })
}

#[cfg(test)]
pub fn listen(path: &Path, pipe: &'static str, service: impl PipeService + 'static) -> Result<PathBuf> {
    listen_with(path, pipe, move |stream, conn| answer(stream, conn, pipe, &service))
}

fn listen_with(path: &Path, name: &'static str, answer: impl Fn(UnixStream, u64) -> Result<()> + Send + 'static) -> Result<PathBuf> {
    // Stale after a crash.
    let _ = std::fs::remove_file(path);
    let what = || format!("making the socket {}", path.display());
    let listener = UnixListener::bind(path).with_context(what)?;
    // The guest's users aren't this one, and the directory lets no other user of the host in.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666)).with_context(what)?;
    std::thread::Builder::new().name(name.into()).spawn(move || {
        for (stream, conn) in listener.incoming().flatten().zip(1..) {
            if let Err(e) = answer(stream, conn) {
                eprintln!("emu: {name}: {e:#}");
            }
        }
    })?;
    Ok(path.to_owned())
}

/// Connects one start of the guest's program to the service, until either end is gone.
fn answer(stream: UnixStream, conn: u64, pipe: &str, service: &impl PipeService) -> Result<()> {
    let (events, sent) = mpsc::channel();
    let handler = service.open(pipe, PipeCtx { conn, events }).context("no such service")?;
    let handler = Arc::new(Mutex::new(handler));
    let (mut from, own) = (stream.try_clone()?, handler.clone());
    // Both threads write, each while it holds the handler, so a message is never split by another.
    std::thread::Builder::new().name(format!("{pipe}-in")).spawn(move || {
        let mut data = [0; 1024];
        while let Ok(n @ 1..) = from.read(&mut data) {
            let mut handler = own.lock().unwrap_or_else(PoisonError::into_inner);
            let mut out = Vec::new();
            if !handler.guest_data(&data[..n], &mut out) || from.write_all(&out).is_err() {
                break;
            }
        }
        own.lock().unwrap_or_else(PoisonError::into_inner).closed();
    })?;
    std::thread::Builder::new().name(format!("{pipe}-out")).spawn(move || {
        let mut to = stream;
        while let Ok(WorkerEvent::Host { msg, .. }) = sent.recv() {
            let mut handler = handler.lock().unwrap_or_else(PoisonError::into_inner);
            let mut out = Vec::new();
            if !handler.host_msg(msg, &mut out) || to.write_all(&out).is_err() {
                break;
            }
        }
        let _ = to.shutdown(std::net::Shutdown::Both);
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_programs_are_their_sources() {
        let native = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/emu-container/native");
        let read = |name: &str| std::fs::read(native.join(name)).expect(name);
        let sum = |name: &str| format!("{}  {name}\n", sim_core::desktop_fetch::sha256_hex(read(name).as_slice()).expect("sum"));
        for class in ["SimeeSensors", "SimeeRadio", "SimeeFingerprint", "SimeeAudio"] {
            let now = sum(&format!("{class}.java")) + &sum(&format!("{class}.dex"));
            let recorded = String::from_utf8(read(&format!("{class}.sha256"))).expect("text");
            assert_eq!(recorded, now, "run crates/sim-android/native/build.sh");
        }
    }

    #[test]
    fn a_finger_on_the_console_reaches_the_guests_reader() {
        use emu_vmm::pipe::fingerprint::{Fingerprint, FingerprintService};
        let path = std::env::temp_dir().join(format!("emu-finger-{}", std::process::id()));
        let fingerprint = Arc::new(Fingerprint::default());
        let path = listen(&path, "qemud:fingerprintlisten", FingerprintService { fingerprint: fingerprint.clone() }).expect("listening");
        let mut guest = UnixStream::connect(&path).expect("connects");
        guest.set_read_timeout(Some(std::time::Duration::from_secs(20))).expect("a timeout");
        guest.write_all(b"0006listen").expect("listens");
        let heard = std::time::Instant::now();
        while !fingerprint.touch(7) {
            assert!(heard.elapsed().as_secs() < 20, "nobody listens");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(fingerprint.remove());
        let mut got = [0; 15];
        guest.read_exact(&mut got).expect("a finger");
        assert_eq!(&got, b"0004on:70003off");
        drop(guest);
        while fingerprint.remove() {
            assert!(heard.elapsed().as_secs() < 20, "it still listens");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_guests_radio_reaches_the_modem_and_hears_a_call() {
        use emu_vmm::telephony::{CallOp, Telephony};
        let path = std::env::temp_dir().join(format!("emu-radio-{}", std::process::id()));
        let telephony = Arc::new(Telephony::default());
        let path = listen(&path, "qemud:gsm", emu_vmm::pipe::gsm::GsmService { telephony: telephony.clone() }).expect("listening");
        let guest = UnixStream::connect(&path).expect("connects");
        guest.set_read_timeout(Some(std::time::Duration::from_secs(20))).expect("a timeout");
        let until = |end: &str| {
            let mut got = String::new();
            while !got.ends_with(end) {
                let mut byte = [0];
                (&guest).read_exact(&mut byte).expect("a byte");
                got.push(char::from(byte[0]));
            }
            got
        };
        let ask = |command: &str| (&guest).write_all(command.as_bytes()).expect("asks");
        ask("AT+CFUN=1\r");
        until("OK\r");
        telephony.call(CallOp::Incoming, "5551234").expect("rings");
        until("RING\r");
        ask("AT+CLCC\r");
        assert!(until("OK\r").contains("5551234"));
        let _ = std::fs::remove_file(path);
    }
}
