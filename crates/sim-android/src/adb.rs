//! The ways simee runs an adb operation on a device (#2237): [`AdbOps`], with two transports.
//!
//! - [`native::NativeAdb`]: simee's own adb client, straight to the guest's adbd over emu's adb
//!   port. No `adb` binary, no adb server, no process per step.
//! - [`Binary`]: the `adb` binary (the SDK's platform-tools or the PATH), through the adb server,
//!   as before; for devices the stock emulator runs and as the fallback.
//!
//! `SIMEE_ADB` picks: `auto` (the default) uses the native transport for devices simee's emu runs
//! and falls back to the binary when it can't reach adbd (nothing ran yet); `native` uses it for
//! every emulator and never falls back; `binary` never uses it. Phase 1 moves `shell`, `push`,
//! `pull` and `install` of an APK; every other adb call still runs the binary.

pub mod key;
pub mod native;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use emu_proto::adb_wire::ShellOutput;

/// `Mode::pin`'s mode: 0 is none.
static PINNED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(any(test, feature = "testing"))]
thread_local! {
    /// `Mode::pin_thread`'s mode for this thread.
    static THREAD_PIN: std::cell::Cell<Option<Mode>> = const { std::cell::Cell::new(None) };
}

/// Which transport `SIMEE_ADB` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Native for simee's emu, falling back to the binary when adbd can't be reached.
    Auto,
    /// Native for every emulator, no fallback.
    Native,
    /// The adb binary only.
    Binary,
}

impl Mode {
    /// `SIMEE_ADB`'s value; anything unrecognized is [`Mode::Auto`].
    pub fn parse(value: Option<&str>) -> Mode {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("native") => Mode::Native,
            Some("binary") => Mode::Binary,
            _ => Mode::Auto,
        }
    }

    pub fn from_env() -> Mode {
        Mode::parse(std::env::var("SIMEE_ADB").ok().as_deref())
    }

    /// The mode in use: `SIMEE_ADB`, unless the test fixtures pinned one (`Mode::pin`).
    pub fn current() -> Mode {
        #[cfg(any(test, feature = "testing"))]
        if let Some(mode) = THREAD_PIN.with(std::cell::Cell::get) {
            return mode;
        }
        match PINNED.load(std::sync::atomic::Ordering::Relaxed) {
            1 => Mode::Auto,
            2 => Mode::Native,
            3 => Mode::Binary,
            _ => Mode::from_env(),
        }
    }

    /// Pins this process's mode over `SIMEE_ADB`: the fake emulators advertise simee's emu but
    /// run no adbd, so their tests use the binary (a fake) and never reach for the host's key.
    #[cfg(any(test, feature = "testing"))]
    pub fn pin(mode: Mode) {
        let n = match mode {
            Mode::Auto => 1,
            Mode::Native => 2,
            Mode::Binary => 3,
        };
        PINNED.store(n, std::sync::atomic::Ordering::Relaxed);
    }

    /// Pins this thread's mode over [`Mode::pin`]'s, for a test that needs a mode other tests in
    /// the same process pin differently (Bazel runs a crate's tests as threads of one process).
    #[cfg(any(test, feature = "testing"))]
    pub fn pin_thread(mode: Mode) {
        THREAD_PIN.with(|pin| pin.set(Some(mode)));
    }

    /// The native transport for a device on adb port `adb_port`, if this mode uses one there:
    /// `simee` is whether simee's emu runs the device.
    pub fn native(self, adb_port: u16, serial: &str, simee: bool) -> Option<native::NativeAdb> {
        match self {
            Mode::Auto if simee => Some(native::NativeAdb::new(adb_port, serial, true)),
            Mode::Native => Some(native::NativeAdb::new(adb_port, serial, false)),
            Mode::Auto | Mode::Binary => None,
        }
    }
}

/// What an operation printed and whether it succeeded, as `adb` would report it: `text` is its
/// output and errors together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    pub ok: bool,
    pub text: String,
}

impl Ran {
    /// A shell command's outcome: success is exit status 0.
    pub fn from_shell(out: &ShellOutput) -> Ran {
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        Ran { ok: out.exit == Some(0), text }
    }
}

/// Why an operation didn't finish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpError {
    /// Nothing ran on the device and nothing changed on the host (adbd unreachable, the key
    /// refused, a directory this transport doesn't copy): another transport may try it.
    NotRun(String),
    /// It started and then failed (timed out, the connection dropped): trying again elsewhere
    /// could run it twice.
    Failed(String),
}

impl OpError {
    pub fn message(self) -> String {
        match self {
            OpError::NotRun(m) | OpError::Failed(m) => m,
        }
    }
}

/// One adb operation on one device.
pub trait AdbOps {
    /// `adb shell <command>`.
    fn shell(&self, command: &str, limit: Duration) -> Result<Ran, OpError>;
    /// `adb push <local> <remote>`.
    fn push(&self, local: &Path, remote: &str, limit: Duration) -> Result<Ran, OpError>;
    /// `adb pull <remote> <local>`.
    fn pull(&self, remote: &str, local: &Path, limit: Duration) -> Result<Ran, OpError>;
    /// `adb install -r <apk>`.
    fn install(&self, apk: &Path, limit: Duration) -> Result<Ran, OpError>;
    /// `cmd package <args>` with `local`'s bytes on its input, as `adb install` streams an APK
    /// (#4387): the command's output, or `None` where this transport or device can't stream, and
    /// the caller pushes the file instead. The arguments need no shell quoting.
    fn package_stream(&self, args: &[String], local: &Path, limit: Duration) -> Result<Option<Ran>, OpError> {
        let _ = (args, local, limit);
        Ok(None)
    }
}

/// The `adb` binary bound to a device.
pub struct Binary<'a> {
    pub adb: &'a Path,
    pub serial: &'a str,
}

impl Binary<'_> {
    fn run(&self, args: &[&std::ffi::OsStr], limit: Duration) -> Result<Ran, OpError> {
        let shown: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
        let what = format!("adb -s {} {}", self.serial, shown.join(" "));
        let (ok, mut text, stderr) = crate::apps::output_within(Command::new(self.adb).args(["-s", self.serial]).args(args), limit, &what)
            .map_err(OpError::Failed)?;
        text.push_str(&stderr);
        Ok(Ran { ok, text })
    }
}

impl AdbOps for Binary<'_> {
    fn shell(&self, command: &str, limit: Duration) -> Result<Ran, OpError> {
        self.run(&["shell".as_ref(), command.as_ref()], limit)
    }

    fn push(&self, local: &Path, remote: &str, limit: Duration) -> Result<Ran, OpError> {
        self.run(&["push".as_ref(), local.as_os_str(), remote.as_ref()], limit)
    }

    fn pull(&self, remote: &str, local: &Path, limit: Duration) -> Result<Ran, OpError> {
        self.run(&["pull".as_ref(), remote.as_ref(), local.as_os_str()], limit)
    }

    fn install(&self, apk: &Path, limit: Duration) -> Result<Ran, OpError> {
        self.run(&["install".as_ref(), "-r".as_ref(), apk.as_os_str()], limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_picks_native_for_simees_emu_by_default() {
        assert_eq!(Mode::parse(None), Mode::Auto);
        assert_eq!(Mode::parse(Some(" Native ")), Mode::Native);
        assert_eq!(Mode::parse(Some("binary")), Mode::Binary);
        assert_eq!(Mode::parse(Some("whatever")), Mode::Auto);

        let auto = Mode::Auto.native(5555, "emulator-5554", true).expect("simee's emu");
        assert!(auto.fallback && auto.addr.port() == 5555 && auto.addr.ip().is_loopback());
        assert!(Mode::Auto.native(5555, "emulator-5554", false).is_none(), "the stock emulator keeps the binary");
        assert!(!Mode::Native.native(5555, "emulator-5554", false).expect("any emulator").fallback);
        assert!(Mode::Binary.native(5555, "emulator-5554", true).is_none());
    }

    #[test]
    fn a_shell_succeeds_on_exit_status_zero_only() {
        let out = ShellOutput { stdout: b"a\n".to_vec(), stderr: b"b\n".to_vec(), exit: Some(0) };
        assert_eq!(Ran::from_shell(&out), Ran { ok: true, text: "a\nb\n".into() });
        assert!(!Ran::from_shell(&ShellOutput { exit: Some(1), ..out.clone() }).ok);
        assert!(!Ran::from_shell(&ShellOutput { exit: None, ..out }).ok, "no status: it didn't finish");
    }
}
