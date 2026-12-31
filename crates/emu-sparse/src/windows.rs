//! Windows's hole punch: `FSCTL_SET_SPARSE` then `FSCTL_SET_ZERO_DATA` through `DeviceIoControl`.
//! `allocated_bytes` reads the file's allocation size with `GetFileInformationByHandleEx`, and `file_id` which file it is
//! with `GetFileInformationByHandle`. This file's three `unsafe` functions are the crate's only ones on Windows.
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FILE_ZERO_DATA_INFORMATION, FSCTL_SET_SPARSE, FSCTL_SET_ZERO_DATA};

/// `ERROR_INVALID_FUNCTION` and `ERROR_NOT_SUPPORTED`: what FAT, exFAT and network shares answer
/// to a sparse control code.
pub(crate) const NO_HOLES: [i32; 2] = [1, 50];

/// Marks `file` sparse (idempotent: a sparse file stays sparse), then zeroes `len` bytes at
/// `offset`: whole clusters in the range are deallocated, the partial ends are written as zeroes.
/// The file's length is unchanged.
pub(crate) fn punch_hole(file: &File, offset: u64, len: u64) -> io::Result<()> {
    let too_big = || io::Error::new(io::ErrorKind::InvalidInput, "punch range exceeds LONGLONG");
    let start = i64::try_from(offset).map_err(|_| too_big())?;
    let end = i64::try_from(offset.saturating_add(len)).map_err(|_| too_big())?;
    if len == 0 {
        return Ok(());
    }
    let handle = file.as_raw_handle() as HANDLE;
    control(handle, FSCTL_SET_SPARSE, std::ptr::null(), 0)?;
    let info = FILE_ZERO_DATA_INFORMATION { FileOffset: start, BeyondFinalZero: end };
    let size = std::mem::size_of::<FILE_ZERO_DATA_INFORMATION>() as u32;
    control(handle, FSCTL_SET_ZERO_DATA, (&raw const info).cast(), size)
}

#[allow(unsafe_code)]
fn control(handle: HANDLE, code: u32, input: *const std::ffi::c_void, input_len: u32) -> io::Result<()> {
    let mut returned = 0u32;
    // SAFETY: `handle` is the live handle `AsRawHandle` returned for a `File` the caller borrows
    // for the whole call; `input` is null with length 0 or points at a live local of `input_len`
    // bytes; there is no output buffer and the call is synchronous (no overlapped I/O), so
    // `returned` is written before it returns.
    let ok = unsafe { DeviceIoControl(handle, code, input, input_len, std::ptr::null_mut(), 0, &mut returned, std::ptr::null_mut()) };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Bytes the filesystem allocated to `file` (`FILE_STANDARD_INFO.AllocationSize`), so a sparse
/// file counts its data only.
#[allow(unsafe_code)]
pub(crate) fn allocated_bytes(file: &File) -> io::Result<u64> {
    let handle = file.as_raw_handle() as HANDLE;
    let mut info = FILE_STANDARD_INFO { AllocationSize: 0, EndOfFile: 0, NumberOfLinks: 0, DeletePending: false, Directory: false };
    let size = std::mem::size_of::<FILE_STANDARD_INFO>() as u32;
    // SAFETY: `handle` is the live handle `AsRawHandle` returned for a `File` the caller borrows
    // for the whole call; FileStandardInfo writes one FILE_STANDARD_INFO into `info`, a live local
    // of exactly `size` bytes.
    let ok = unsafe { GetFileInformationByHandleEx(handle, FileStandardInfo, (&raw mut info).cast(), size) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(u64::try_from(info.AllocationSize).unwrap_or(0))
}

/// The serial number of the volume `file` is on, and its index there: what `st_dev` and `st_ino` are on unix.
/// On ReFS and some network drives the index may not be unique.
#[allow(unsafe_code)]
pub(crate) fn file_id(file: &File) -> io::Result<(u64, u64)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is the live one `AsRawHandle` returned for a `File` the caller borrows for the whole call, which
    // writes one BY_HANDLE_FILE_INFORMATION into `info`, a live local of that type.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &raw mut info) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(info.dwVolumeSerialNumber), (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)))
}
