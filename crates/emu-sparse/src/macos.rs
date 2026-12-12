//! macOS's hole punch, `fcntl(F_PUNCHHOLE)`, and a file's private size, `getattrlist`
//! (`ATTR_CMNEXT_PRIVATESIZE`): neither std nor rustix wraps them. This file's two `unsafe` blocks
//! are the crate's only ones.
use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// `ATTR_CMNEXT_PRIVATESIZE` (`<sys/attr.h>`): the bytes freed if the file were deleted.
const ATTR_CMNEXT_PRIVATESIZE: libc::attrgroup_t = 0x8;

/// `UF_COMPRESSED`: the data is in the resource fork, and the private size reads 0.
const UF_COMPRESSED: u32 = 0x20;

/// Whether `meta` is a decmpfs-compressed file (`UF_COMPRESSED`).
pub(crate) fn is_compressed(meta: &std::fs::Metadata) -> bool {
    std::os::macos::fs::MetadataExt::st_flags(meta) & UF_COMPRESSED != 0
}

/// The bytes deleting the file at `path` would free, without following a symlink: what no other
/// clone shares. `None` when the filesystem doesn't say (not APFS) or the call fails.
#[allow(unsafe_code)]
pub(crate) fn private_size(path: &Path) -> Option<u64> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut list = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: ATTR_CMNEXT_PRIVATESIZE,
    };
    // The reply: a u32 length, then the off_t, packed.
    let mut buf = [0u8; 16];
    // SAFETY: `c_path` is a NUL-terminated string and `list` a live attrlist, both valid for the
    // call; the kernel writes at most `buf.len()` bytes into `buf`, which is live and writable.
    let rc = unsafe {
        libc::getattrlist(
            c_path.as_ptr(),
            std::ptr::from_mut(&mut list).cast(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            libc::FSOPT_NOFOLLOW | libc::FSOPT_ATTR_CMN_EXTENDED,
        )
    };
    if rc != 0 || u32::from_ne_bytes(buf[..4].try_into().ok()?) < 12 {
        return None;
    }
    u64::from_ne_bytes(buf[4..12].try_into().ok()?).into()
}

/// `fcntl(F_PUNCHHOLE)` over `len` bytes at `offset`, retried on `EINTR`.
#[allow(unsafe_code)]
pub(crate) fn punch_hole(file: &File, offset: u64, len: u64) -> io::Result<()> {
    let too_big = |_| io::Error::new(io::ErrorKind::InvalidInput, "punch range exceeds off_t");
    let arg = libc::fpunchhole_t {
        fp_flags: 0,
        reserved: 0,
        fp_offset: libc::off_t::try_from(offset).map_err(too_big)?,
        fp_length: libc::off_t::try_from(len).map_err(too_big)?,
    };
    loop {
        // SAFETY: F_PUNCHHOLE reads one fpunchhole_t through the pointer, which references a live
        // local for the duration of the call; the descriptor is owned by `file`, which outlives it.
        let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PUNCHHOLE, &arg as *const libc::fpunchhole_t) };
        if rc != -1 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}
