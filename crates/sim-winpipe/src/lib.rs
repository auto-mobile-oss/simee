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
//! - [`cancel_io`]: wakes a blocked read, behind [`pipe::Stream::shutdown`]. [`cancel_socket_io`] does it for a
//!   socket, whose own `shutdown` leaves a blocked read waiting.
//! - [`pipe`]: the safe blocking `Stream` and `Listener` over interprocess's named pipes.
//! - [`dacl`]: a pipe's discretionary access list, from its handle with `GetSecurityInfo`: what
//!   the kernel checks the next caller against. [`path_dacl`] reads a file's or a directory's.
//! - [`create_dir_with_sddl`]: a directory made with its own access list from the start, what a
//!   unix `mkdir` with mode 0700 becomes (`sim_core::hostfs::PRIVATE_DIR_SDDL`).
//!
//! - [`ctrl_break`]: Ctrl+Break to a child started with `CREATE_NEW_PROCESS_GROUP`, the clean stop
//!   before it advertises a console.
//! - [`Job`]: a child and everything it starts in a Job Object, killed whole by
//!   [`Job::terminate`] or when the job is dropped: a unix process group's stand-in for a tool's
//!   deadline.
//!
//! Every function returns an `io::Error` built from the failing call's last error.

#[cfg(feature = "pipe")]
pub mod pipe;

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, AsRawSocket, BorrowedHandle, BorrowedSocket, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_PIPE_BUSY, ERROR_SEM_TIMEOUT, ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION, GetAce, GetAclInformation,
    GetSecurityDescriptorControl, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::IO::CancelIoEx;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeServerProcessId, WaitNamedPipeW};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, GetCurrentProcess, OpenProcess, OpenProcessToken, OpenThread, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, ResumeThread, THREAD_SUSPEND_RESUME,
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

/// Cancels the reads and writes other threads have waiting on `handle` (`CancelIoEx`, all of
/// them): each returns `ERROR_OPERATION_ABORTED`. `ERROR_NOT_FOUND` when nothing was waiting.
pub fn cancel_io(handle: BorrowedHandle<'_>) -> io::Result<()> {
    // SAFETY: the handle is open for the borrow; a null `OVERLAPPED` cancels every request.
    if unsafe { CancelIoEx(handle.as_raw_handle(), null()) } == 0 { Err(last_error()) } else { Ok(()) }
}

/// [`cancel_io`] for a socket, through any of its clones: a blocked `recv` or `send` in another
/// thread fails with `WSAEINTR`. `shutdown` alone doesn't wake them on Windows, so a thread reading
/// a connection waits until the peer closes. Shut the socket first, so that no later read waits.
pub fn cancel_socket_io(socket: BorrowedSocket<'_>) -> io::Result<()> {
    // SAFETY: a socket is a kernel handle, open for the borrow; a null `OVERLAPPED` cancels every request.
    if unsafe { CancelIoEx(socket.as_raw_socket() as HANDLE, null()) } == 0 { Err(last_error()) } else { Ok(()) }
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

/// One entry of an access list.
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

/// A pipe's, a file's or a directory's discretionary access list.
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
    // SAFETY: on success `GetSecurityInfo` returned that descriptor and the list in it.
    unsafe { read_dacl(status, acl, descriptor) }
}

/// The access list of the file or directory at `path`, read by name (`GetNamedSecurityInfoW`), so
/// a directory needs no handle of its own. What a check of [`create_dir_with_sddl`] reads back.
pub fn path_dacl(path: &Path) -> io::Result<Dacl> {
    let name = wide_path(path);
    let mut acl: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `name` is NUL-terminated and outlives the call; the out pointers are valid; on
    // success `descriptor` is a LocalAlloc'd block that owns the memory `acl` points into.
    let status = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        )
    };
    // SAFETY: on success `GetNamedSecurityInfoW` returned that descriptor and the list in it.
    unsafe { read_dacl(status, acl, descriptor) }
}

/// The [`Dacl`] in `descriptor`, which it then frees; `status` is the call's that filled both.
///
/// # Safety
/// When `status` is `ERROR_SUCCESS`, `descriptor` is a LocalAlloc'd security descriptor nothing
/// else frees and `acl` is null or points to the list inside it.
unsafe fn read_dacl(status: u32, acl: *mut ACL, descriptor: PSECURITY_DESCRIPTOR) -> io::Result<Dacl> {
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let read = || -> io::Result<Dacl> {
        let mut control = 0u16;
        let mut revision = 0u32;
        // SAFETY: `descriptor` is the valid descriptor the caller's call returned.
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
    // SAFETY: `descriptor` came from the caller's call, to be freed with `LocalFree`; nothing uses it after.
    unsafe { LocalFree(descriptor) };
    result
}

/// Makes the directory `path` (not its parents) with the security descriptor `sddl` from the
/// start, so there is no moment when it has the access list it would inherit from its parent.
/// What a unix `mkdir` with mode 0700 is on Windows: give it `sim_core::hostfs::PRIVATE_DIR_SDDL`.
/// An existing `path` is an `AlreadyExists` error and is left as it is, as `std::fs::create_dir`.
pub fn create_dir_with_sddl(path: &Path, sddl: &str) -> io::Result<()> {
    let text = wide(sddl);
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `text` is NUL-terminated and outlives the call; `descriptor` receives a LocalAlloc'd
    // block on success; the size out pointer may be null.
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), SDDL_REVISION_1, &mut descriptor, null_mut()) } == 0 {
        return Err(last_error());
    }
    let attributes =
        SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor, bInheritHandle: 0 };
    let name = wide_path(path);
    // SAFETY: `name` is NUL-terminated; `attributes` and the descriptor it points to are valid for the call.
    let made = unsafe { CreateDirectoryW(name.as_ptr(), &attributes) };
    let result = if made == 0 { Err(last_error()) } else { Ok(()) };
    // SAFETY: the descriptor came from `ConvertStringSecurityDescriptorToSecurityDescriptorW`, to be
    // freed with `LocalFree`; nothing uses it after.
    unsafe { LocalFree(descriptor) };
    result
}

/// `path` as a NUL-terminated wide string.
fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Sends Ctrl+Break to the console process group whose id is `group`: a child this process
/// started with `CREATE_NEW_PROCESS_GROUP` (its group id is its PID) and that shares this
/// process's console. Its control handler runs; nothing else is touched. Fails when there is
/// no shared console (a detached or windowless parent) or the group is gone.
pub fn ctrl_break(group: u32) -> io::Result<()> {
    // SAFETY: plain integer arguments; the call sends an event and touches no memory of ours.
    if unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, group) } == 0 { Err(last_error()) } else { Ok(()) }
}

/// A Job Object holding one child and everything it starts: Windows' stand-in for a unix process
/// group that a deadline or a shutdown kills whole. The job kills what is left in it when it is
/// dropped (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), so a child's helpers never outlive this handle,
/// even when this process dies without cleaning up.
#[derive(Debug)]
pub struct Job(OwnedHandle);

impl Job {
    /// Starts `command` inside a new job. The child is created suspended, put in the job, then
    /// resumed, so nothing it starts can run before it is in the job (AssignProcessToJobObject
    /// after a plain spawn races a child that starts its own children at once). This sets the
    /// command's creation flags to `CREATE_SUSPENDED`, replacing any set before. Should anything
    /// fail after the spawn, the child is killed and reaped and the error returned.
    pub fn spawn(command: &mut std::process::Command) -> io::Result<(std::process::Child, Job)> {
        use std::os::windows::process::CommandExt;
        // Made first: a failure here leaves no child behind.
        let job = Job::new()?;
        let mut child = command.creation_flags(CREATE_SUSPENDED).spawn()?;
        match job.assign(&child).and_then(|()| resume(child.id())) {
            Ok(()) => Ok((child, job)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }

    fn new() -> io::Result<Job> {
        // SAFETY: no security attributes and no name: an anonymous job this process owns.
        let job = Job(unsafe { owned(CreateJobObjectW(null(), null()))? });
        // SAFETY: all-zero is a valid `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` (no limits).
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` is the structure `JobObjectExtendedLimitInformation` names, with its size.
        let set = unsafe {
            SetInformationJobObject(
                job.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if set == 0 { Err(last_error()) } else { Ok(job) }
    }

    fn assign(&self, child: &std::process::Child) -> io::Result<()> {
        // SAFETY: both handles are open for the call (std's child handle has every access right).
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) } == 0 { Err(last_error()) } else { Ok(()) }
    }

    /// Kills every process in the job; they exit with code 1. Ok also when the job is empty.
    pub fn terminate(&self) -> io::Result<()> {
        // SAFETY: the job handle is open; the call touches no memory of ours.
        if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 { Err(last_error()) } else { Ok(()) }
    }

    /// Whether process `pid` is in this job.
    pub fn contains(&self, pid: u32) -> io::Result<bool> {
        // SAFETY: plain arguments; a failure returns null, which `owned` turns into the error.
        let process = unsafe { owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid))? };
        let mut inside = 0;
        // SAFETY: both handles are open; `inside` is a valid BOOL to write.
        if unsafe { IsProcessInJob(process.as_raw_handle(), self.0.as_raw_handle(), &mut inside) } == 0 {
            return Err(last_error());
        }
        Ok(inside != 0)
    }
}

/// Resumes the threads of process `pid`, which was created suspended (it has one, its first).
/// Found through a ToolHelp snapshot, since std doesn't keep the thread handle `CreateProcess`
/// returned. An error when no thread of `pid` was resumed.
fn resume(pid: u32) -> io::Result<()> {
    // SAFETY: plain arguments; on failure the call returns INVALID_HANDLE_VALUE, which `owned` refuses.
    let snapshot = unsafe { owned(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0))? };
    // SAFETY: all-zero is a valid `THREADENTRY32`; `dwSize` is set before the first call reads it.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    let mut resumed = 0;
    // SAFETY: the snapshot is open and `entry` is a `THREADENTRY32` with its size set.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: plain arguments; a failure returns null, which `owned` turns into the error.
            let thread = unsafe { owned(OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID))? };
            // SAFETY: the thread handle is open with THREAD_SUSPEND_RESUME.
            if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                return Err(last_error());
            }
            resumed += 1;
        }
        // SAFETY: as for `Thread32First`.
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } != 0;
    }
    if resumed == 0 { Err(io::Error::other(format!("no thread of process {pid} to resume"))) } else { Ok(()) }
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

    /// Set in the children the job tests start: `parent` starts a grandchild and prints its PID,
    /// `grandchild` sleeps.
    const JOB_ENV: &str = "SIMEE_WINPIPE_JOB_CHILD";

    /// The job tests' child and grandchild. Without `JOB_ENV` it is a test that passes at once.
    #[test]
    fn job_child() {
        match std::env::var(JOB_ENV).as_deref() {
            Ok("parent") => {
                let mut grandchild = std::process::Command::new(std::env::current_exe().expect("test binary"))
                    .args(["--exact", "tests::job_child", "--nocapture", "--test-threads=1"])
                    .env(JOB_ENV, "grandchild")
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .expect("grandchild");
                println!("grandchild {}", grandchild.id());
                let _ = grandchild.wait();
            }
            Ok(_) => std::thread::sleep(Duration::from_secs(60)),
            Err(_) => {}
        }
    }

    /// Starts the job tests' child in a job; the child, its job and its grandchild's PID.
    fn job_with_grandchild() -> (std::process::Child, Job, u32) {
        use std::io::{BufRead, BufReader};
        let (mut child, job) = Job::spawn(
            std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args(["--exact", "tests::job_child", "--nocapture", "--test-threads=1"])
                .env(JOB_ENV, "parent")
                .stdout(std::process::Stdio::piped()),
        )
        .expect("spawn in a job");
        // The line comes only once the suspended child was resumed and started its own child.
        // libtest prints `test tests::job_child ... ` before the test's own output on one line, so
        // the PID follows the marker anywhere in a line, not only at its start.
        let grandchild = BufReader::new(child.stdout.take().expect("stdout"))
            .lines()
            .map(|line| line.expect("child output"))
            .find_map(|line| line.rsplit_once("grandchild ").and_then(|(_, pid)| pid.trim().parse().ok()))
            .expect("the child exited before naming its grandchild");
        (child, job, grandchild)
    }

    /// Waits up to 10 s for `child` to end; its exit code.
    fn exit_code(child: &mut std::process::Child) -> Option<i32> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait().expect("wait") {
                return status.code();
            }
            if Instant::now() >= deadline {
                child.kill().expect("kill");
                child.wait().expect("reap");
                panic!("the child outlived its job");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits up to 10 s for process `pid` to end (it can no longer be opened).
    fn wait_gone(pid: u32) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            // SAFETY: plain arguments; a failure returns null, which `owned` turns into the error.
            let Ok(process) = (unsafe { owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)) }) else { return true };
            let mut code = 0;
            // SAFETY: the handle is open; `code` is a valid u32 to write.
            let read = unsafe { windows_sys::Win32::System::Threading::GetExitCodeProcess(process.as_raw_handle(), &mut code) };
            // STILL_ACTIVE (259): running.
            if read != 0 && code != 259 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn a_job_holds_its_child_and_what_the_child_starts_and_terminate_ends_both() {
        let (mut child, job, grandchild) = job_with_grandchild();
        assert!(job.contains(child.id()).expect("child"), "the child is in the job");
        assert!(job.contains(grandchild).expect("grandchild"), "the grandchild is in the job");
        assert!(!job.contains(std::process::id()).expect("this process"), "this process is not");
        job.terminate().expect("terminate");
        assert_eq!(exit_code(&mut child), Some(1), "TerminateJobObject's exit code");
        assert!(wait_gone(grandchild), "the grandchild outlived its job");
        job.terminate().expect("terminating an empty job is fine");
    }

    #[test]
    fn dropping_a_job_ends_what_is_in_it() {
        let (mut child, job, grandchild) = job_with_grandchild();
        drop(job);
        assert!(exit_code(&mut child).is_some());
        assert!(wait_gone(grandchild), "the grandchild outlived its job");
    }

    #[test]
    fn a_job_spawn_that_fails_leaves_nothing() {
        let error = Job::spawn(&mut std::process::Command::new("simee-winpipe-no-such-program")).expect_err("no program");
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
    }

    /// `sim_core::hostfs::PRIVATE_DIR_SDDL`, spelled out: this crate doesn't link sim-core.
    const PRIVATE: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;OW)";
    /// SYSTEM, the Administrators group and Owner Rights: the trustees `PRIVATE` names.
    const TRUSTEES: [&str; 3] = ["S-1-5-18", "S-1-5-32-544", "S-1-3-4"];
    /// `FILE_ALL_ACCESS`, what `FA` grants.
    const FILE_ALL_ACCESS: u32 = 0x001F_01FF;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("simee-winpipe-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_dir_made_with_a_descriptor_has_only_its_entries_and_what_is_made_in_it_inherits_them() {
        let dir = scratch("private");
        create_dir_with_sddl(&dir, PRIVATE).expect("made");
        let made = path_dacl(&dir).expect("dir dacl");
        assert!(made.protected, "nothing inherited from the temp dir: {made:?}");
        let entries = made.entries.expect("a list");
        let sids: Vec<&str> = entries.iter().map(|e| e.sid.as_str()).collect();
        assert_eq!(sids, TRUSTEES, "{entries:?}");
        assert!(entries.iter().all(|e| e.allow && !e.inherited && e.mask == FILE_ALL_ACCESS), "{entries:?}");

        // A file and a folder made inside by std (no descriptor of their own) get the same three.
        std::fs::write(dir.join("console.log"), "x").expect("file");
        std::fs::create_dir(dir.join("disks")).expect("subdir");
        for child in [dir.join("console.log"), dir.join("disks")] {
            let inherited = path_dacl(&child).expect("child dacl").entries.expect("a list");
            let mut sids: Vec<&str> = inherited.iter().map(|e| e.sid.as_str()).collect();
            sids.sort_unstable();
            let mut want = TRUSTEES.to_vec();
            want.sort_unstable();
            assert_eq!(sids, want, "{}: {inherited:?}", child.display());
            assert!(inherited.iter().all(|e| e.allow && e.inherited), "{}: {inherited:?}", child.display());
        }
        std::fs::remove_dir_all(&dir).expect("its owner can remove it");
    }

    #[test]
    fn an_existing_dir_is_already_there_and_left_as_it_is() {
        let dir = scratch("existing");
        std::fs::create_dir(&dir).expect("plain");
        let before = path_dacl(&dir).expect("before");
        let error = create_dir_with_sddl(&dir, PRIVATE).expect_err("already there");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{error}");
        assert_eq!(path_dacl(&dir).expect("after"), before, "untouched");
        std::fs::remove_dir(&dir).expect("remove");
    }

    #[test]
    fn a_descriptor_that_is_not_sddl_makes_nothing() {
        let dir = scratch("bad-sddl");
        assert!(create_dir_with_sddl(&dir, "not sddl").is_err());
        assert!(!dir.exists());
    }

    #[test]
    fn a_pipe_nobody_serves_is_not_found_at_once() {
        let start = Instant::now();
        let error = connect(r"\\.\pipe\simee-winpipe-nobody-serves-this", Duration::from_secs(5)).expect_err("no server");
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}

/// Planted: a clippy finding and nothing else, to see both Windows lints go red.
#[must_use]
pub fn planted(v: \&Vec<u8>) -> bool {
    v.len() == 0
}
