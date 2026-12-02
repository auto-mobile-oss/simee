#![cfg(windows)]
//! The Win32 calls behind simee's named-pipe transport (#246), so `sim-api` itself stays free of
//! `unsafe`: who an account or a pipe's server is, a client open an impersonating server can't
//! use, and a pipe's access list read back.
//!
//! - [`current_user_sid`] and [`server_user_sid`]: the SID of the account this process runs as,
//!   and of the account that runs the process serving a pipe. A client compares them before it
//!   sends anything, so a squatter on the pipe's name (pipe names are global) is refused.
//! - [`owner_sid`]: the SID that owns a pipe, from its handle. A client compares it with its own
//!   too: whoever created the pipe object owns it, whatever process the server reports.
//! - [`connect`]: opens a pipe's client end at `SECURITY_IDENTIFICATION`, so a server can learn
//!   who the client is but can't act as it (`ImpersonateNamedPipeClient` yields a token that
//!   can't open objects). Without the flags `CreateFile` allows full impersonation.
//! - [`dacl`]: a pipe's discretionary access list, from its handle with `GetSecurityInfo`: what
//!   the kernel checks the next caller against.
//!
//! - [`ctrl_break`]: Ctrl+Break to a child started with `CREATE_NEW_PROCESS_GROUP`, the clean stop
//!   before it advertises a console.
//!
//! Every function returns an `io::Error` built from the failing call's last error.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_PIPE_BUSY, ERROR_SEM_TIMEOUT, ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION, GetAce, GetAclInformation,
    GetSecurityDescriptorControl, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
use windows_sys::Win32::System::Pipes::{GetNamedPipeServerProcessId, WaitNamedPipeW};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// `ACE_HEADER.AceType` of an allow entry and a deny entry.
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;
/// `ACE_HEADER.AceFlags`: the entry came from the parent object.
const INHERITED_ACE: u8 = 0x10;

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

/// An owned handle from a call that returns one, or the call's error when it returns null.
///
/// # Safety
/// `raw` must be a handle the caller owns (nothing else closes it).
unsafe fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(last_error());
    }
    // SAFETY: the caller owns `raw`, a valid handle (checked above).
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// A wide string with its terminating nul.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// The string form of `sid` (`S-1-5-21-…`).
///
/// # Safety
/// `sid` must point to a valid SID.
unsafe fn sid_string(sid: *mut c_void) -> io::Result<String> {
    let mut text: *mut u16 = null_mut();
    // SAFETY: `sid` is valid (caller); on success `text` receives a LocalAlloc'd nul-terminated string.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(last_error());
    }
    // SAFETY: `text` is nul-terminated, so reading up to the nul stays inside its allocation.
    let units = unsafe {
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(text, len)
    };
    let string = String::from_utf16_lossy(units);
    // SAFETY: `text` came from `ConvertSidToStringSidW`, which says to free it with `LocalFree`.
    unsafe { LocalFree(text.cast()) };
    Ok(string)
}

/// The user SID of the token `token` (opened with `TOKEN_QUERY`).
fn token_user_sid(token: &OwnedHandle) -> io::Result<String> {
    let mut needed = 0u32;
    // SAFETY: asking for the size: a null buffer of length 0 is how the call reports it.
    unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut needed) };
    // A u64 buffer, so the `TOKEN_USER` read below is aligned.
    let mut buf = vec![0u64; (needed as usize).div_ceil(8).max(1)];
    // SAFETY: `buf` has `needed` bytes (rounded up) and `token` is a valid token handle.
    let ok = unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, buf.as_mut_ptr().cast(), needed, &mut needed) };
    if ok == 0 {
        return Err(last_error());
    }
    // SAFETY: the call filled `buf` with a `TOKEN_USER` whose SID points into the same buffer.
    unsafe { sid_string((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
}

/// The SID of the account this process runs as.
pub fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: the current-process pseudo handle is always valid; `token` receives an owned handle.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(last_error());
    }
    // SAFETY: `OpenProcessToken` succeeded, so `token` is a handle we own.
    token_user_sid(&unsafe { owned(token) }?)
}

/// The SID of the account that runs the process serving the pipe `pipe` is the client end of. An
/// error when that process can't be inspected (it belongs to an account this one can't open).
pub fn server_user_sid(pipe: BorrowedHandle<'_>) -> io::Result<String> {
    let mut pid = 0u32;
    // SAFETY: `pipe` is a valid handle for the duration of the call; `pid` is a plain out value.
    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0 {
        return Err(last_error());
    }
    // Full query rights where they are granted, the limited ones (enough for the token) otherwise.
    // SAFETY: plain calls; the handle either is null (an error) or ours.
    let process = unsafe {
        owned(OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid)).or_else(|_| owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)))
    }?;
    let mut token: HANDLE = null_mut();
    // SAFETY: `process` is a valid process handle; `token` receives an owned handle.
    if unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(last_error());
    }
    // SAFETY: `OpenProcessToken` succeeded, so `token` is a handle we own.
    token_user_sid(&unsafe { owned(token) }?)
}

/// The SID that owns the object `handle` names (a pipe's either end), from the live object. Needs
/// `READ_CONTROL`, which a handle opened for reading has. An error when the owner has no SID.
pub fn owner_sid(handle: BorrowedHandle<'_>) -> io::Result<String> {
    let mut owner: *mut c_void = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `handle` is valid; the out pointers are valid; on success `descriptor` is a LocalAlloc'd
    // block that owns the memory `owner` points into.
    let status = unsafe {
        GetSecurityInfo(
            handle.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let result = if owner.is_null() {
        Err(io::Error::other("the object has no owner"))
    } else {
        // SAFETY: `owner` points to the valid SID inside `descriptor`, which is still allocated.
        unsafe { sid_string(owner) }
    };
    // SAFETY: `descriptor` came from `GetSecurityInfo`, to be freed with `LocalFree`; nothing uses it after.
    unsafe { LocalFree(descriptor) };
    result
}

/// Opens the client end of the pipe `path` (`\\.\pipe\<name>`) for reading and writing,
/// overlapped, at `SECURITY_IDENTIFICATION`. A pipe whose server is busy is waited for up to
/// `wait`; one nobody serves is `NotFound` at once.
pub fn connect(path: &str, wait: Duration) -> io::Result<OwnedHandle> {
    let name = wide(path);
    let deadline = Instant::now() + wait;
    loop {
        // SAFETY: `name` is nul-terminated and outlives the call; the security attributes and the
        // template file are null, which `CreateFileW` allows.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        // SAFETY: a handle `CreateFileW` returned is ours.
        let error = match unsafe { owned(handle) } {
            Ok(handle) => return Ok(handle),
            Err(e) => e,
        };
        if error.raw_os_error() != Some(ERROR_PIPE_BUSY as i32) {
            return Err(error);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        // SAFETY: `name` is nul-terminated. The wait is at least 1 ms: 0 means the pipe's default.
        let waited = unsafe { WaitNamedPipeW(name.as_ptr(), left.as_millis().clamp(1, u32::MAX as u128 - 1) as u32) };
        if waited == 0 {
            let e = last_error();
            return Err(match e.raw_os_error() {
                Some(code) if code == ERROR_SEM_TIMEOUT as i32 => io::Error::new(io::ErrorKind::TimedOut, "the pipe stayed busy"),
                _ => e,
            });
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "the pipe stayed busy"));
        }
    }
}

/// One entry of a pipe's access list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The SID the entry names.
    pub sid: String,
    /// Allow (`true`) or deny.
    pub allow: bool,
    /// The access mask.
    pub mask: u32,
    /// Whether the entry was inherited from a parent object.
    pub inherited: bool,
}

/// A pipe's discretionary access list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dacl {
    /// `SE_DACL_PROTECTED`: nothing is inherited into the list.
    pub protected: bool,
    /// The allow and deny entries in order; `None` for a null list, which allows everyone.
    pub entries: Option<Vec<Entry>>,
}

/// The access list of the object `handle` names (a pipe's either end), from the live object.
/// Needs `READ_CONTROL`, which a handle opened for reading has.
pub fn dacl(handle: BorrowedHandle<'_>) -> io::Result<Dacl> {
    let mut acl: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `handle` is valid; the out pointers are valid; on success `descriptor` is a LocalAlloc'd
    // block that owns the memory `acl` points into.
    let status = unsafe {
        GetSecurityInfo(
            handle.as_raw_handle(),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let read = || -> io::Result<Dacl> {
        let mut control = 0u16;
        let mut revision = 0u32;
        // SAFETY: `descriptor` is the valid descriptor `GetSecurityInfo` returned.
        if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
            return Err(last_error());
        }
        let protected = control & SE_DACL_PROTECTED != 0;
        if acl.is_null() {
            return Ok(Dacl { protected, entries: None });
        }
        let mut size = ACL_SIZE_INFORMATION { AceCount: 0, AclBytesInUse: 0, AclBytesFree: 0 };
        // SAFETY: `acl` is a valid list; `size` is a `ACL_SIZE_INFORMATION` of the length passed.
        let ok = unsafe { GetAclInformation(acl, (&raw mut size).cast(), size_of::<ACL_SIZE_INFORMATION>() as u32, AclSizeInformation) };
        if ok == 0 {
            return Err(last_error());
        }
        let mut entries = Vec::new();
        for index in 0..size.AceCount {
            let mut ace: *mut c_void = null_mut();
            // SAFETY: `index` is below the list's entry count; `ace` receives a pointer into the list.
            if unsafe { GetAce(acl, index, &mut ace) } == 0 {
                return Err(last_error());
            }
            // SAFETY: every entry starts with an `ACE_HEADER`, whose type says what follows.
            let (kind, flags) = unsafe { (*ace.cast::<u8>(), *ace.cast::<u8>().add(1)) };
            if kind != ACCESS_ALLOWED_ACE_TYPE && kind != ACCESS_DENIED_ACE_TYPE {
                return Err(io::Error::other(format!("an access list entry of type {kind}, which this doesn't read")));
            }
            // SAFETY: allow and deny entries share the `ACCESS_ALLOWED_ACE` layout: a mask, then a SID.
            let (mask, sid) = unsafe {
                let entry = ace.cast::<ACCESS_ALLOWED_ACE>();
                ((*entry).Mask, sid_string((&raw mut (*entry).SidStart).cast())?)
            };
            entries.push(Entry { sid, allow: kind == ACCESS_ALLOWED_ACE_TYPE, mask, inherited: flags & INHERITED_ACE != 0 });
        }
        Ok(Dacl { protected, entries: Some(entries) })
    };
    let result = read();
    // SAFETY: `descriptor` came from `GetSecurityInfo`, to be freed with `LocalFree`; nothing uses it after.
    unsafe { LocalFree(descriptor) };
    result
}

/// Sends Ctrl+Break to the console process group whose id is `group`: a child this process
/// started with `CREATE_NEW_PROCESS_GROUP` (its group id is its PID) and that shares this
/// process's console. Its control handler runs; nothing else is touched. Fails when there is
/// no shared console (a detached or windowless parent) or the group is gone.
pub fn ctrl_break(group: u32) -> io::Result<()> {
    // SAFETY: plain integer arguments; the call sends an event and touches no memory of ours.
    if unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, group) } == 0 { Err(last_error()) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_account_has_a_sid() {
        let sid = current_user_sid().expect("sid");
        assert!(sid.starts_with("S-1-"), "{sid}");
        assert_eq!(current_user_sid().expect("again"), sid);
    }

    /// Set in the child that `ctrl_break_stops_a_child_in_its_own_group` starts: this test binary,
    /// re-run on `ctrl_break_child` alone.
    const CHILD_ENV: &str = "SIMEE_WINPIPE_CTRL_BREAK_CHILD";

    /// The child's body. It installs no control handler, so Ctrl+Break takes the default one and
    /// ends the process. Without `CHILD_ENV` it is a test that passes at once.
    #[test]
    fn ctrl_break_child() {
        if std::env::var_os(CHILD_ENV).is_none() {
            return;
        }
        println!("{CHILD_ENV} ready");
        std::thread::sleep(Duration::from_secs(60));
    }

    #[test]
    fn ctrl_break_stops_a_child_in_its_own_group() {
        use std::io::{BufRead, BufReader};
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::Foundation::ERROR_INVALID_HANDLE;
        let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "tests::ctrl_break_child", "--nocapture", "--test-threads=1"])
            .env(CHILD_ENV, "1")
            .creation_flags(0x0000_0200) // CREATE_NEW_PROCESS_GROUP
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("test binary");
        // The event goes out only once the child is running its body.
        let lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
        let mut ready = false;
        for line in lines {
            if line.expect("child output").contains("ready") {
                ready = true;
                break;
            }
        }
        assert!(ready, "the child exited before printing ready");
        match ctrl_break(child.id()) {
            Ok(()) => {
                // Printed so the Windows CI log (tests run with `--quiet`) shows which branch ran.
                eprintln!("ctrl_break: console branch, the event was sent");
                let deadline = Instant::now() + Duration::from_secs(10);
                let status = loop {
                    if let Some(status) = child.try_wait().expect("wait") {
                        break status;
                    }
                    if Instant::now() >= deadline {
                        child.kill().expect("kill");
                        child.wait().expect("reap");
                        panic!("the child ignored Ctrl+Break");
                    }
                    std::thread::sleep(Duration::from_millis(50));
                };
                // STATUS_CONTROL_C_EXIT: the default handler ended the child.
                assert_eq!(status.code().map(|code| code as u32), Some(0xC000_013A), "{status}");
            }
            // A runner with no console has nothing to send the event through: the handle is invalid.
            Err(error) => {
                eprintln!("ctrl_break: no-console branch, {error}");
                child.kill().expect("kill");
                child.wait().expect("reap");
                assert_eq!(error.raw_os_error(), Some(ERROR_INVALID_HANDLE as i32), "no console expected, got {error}");
            }
        }
    }

    #[test]
    fn a_pipe_nobody_serves_is_not_found_at_once() {
        let start = Instant::now();
        let error = connect(r"\\.\pipe\simee-winpipe-nobody-serves-this", Duration::from_secs(5)).expect_err("no server");
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
