//! macOS's hole punch, `fcntl(F_PUNCHHOLE)`, a file's private size, `getattrlist`
//! (`ATTR_CMNEXT_PRIVATESIZE`), its compressed flag, `fchflags`, and the system's LZFSE encoder
//! (`libcompression`): neither std nor rustix wraps them. This file's four `unsafe` blocks are the crate's
//! only ones on macOS.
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

/// `COMPRESSION_LZFSE` (`<compression.h>`).
const COMPRESSION_LZFSE: libc::c_int = 0x801;

#[allow(unsafe_code)]
#[link(name = "compression")]
unsafe extern "C" {
    fn compression_encode_buffer(
        dst: *mut u8,
        dst_size: usize,
        src: *const u8,
        src_size: usize,
        scratch: *mut libc::c_void,
        algorithm: libc::c_int,
    ) -> usize;
}

/// `src` as LZFSE in `dst`, and its length there. `None`: it doesn't fit.
#[allow(unsafe_code)]
pub(crate) fn encode(src: &[u8], dst: &mut [u8]) -> Option<usize> {
    // SAFETY: both pointers are to live slices of the lengths given, which can't overlap (one is borrowed
    // mutably); the library writes at most `dst.len()` bytes and allocates its own scratch when given none.
    let n =
        unsafe { compression_encode_buffer(dst.as_mut_ptr(), dst.len(), src.as_ptr(), src.len(), std::ptr::null_mut(), COMPRESSION_LZFSE) };
    (n != 0).then_some(n)
}

/// Adds `UF_COMPRESSED` to `file`'s flags: from then on the kernel reads it through its `com.apple.decmpfs`,
/// which says `size` bytes. The call can succeed without the kernel taking the file for a compressed one, so
/// both are read back.
#[allow(unsafe_code)]
pub(crate) fn set_compressed(file: &File, size: u64) -> io::Result<()> {
    let flags = std::os::macos::fs::MetadataExt::st_flags(&file.metadata()?) | UF_COMPRESSED;
    // SAFETY: `fchflags` takes no pointers; the descriptor is owned by `file`, which outlives the call.
    if unsafe { libc::fchflags(file.as_raw_fd(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let meta = file.metadata()?;
    if is_compressed(&meta) && meta.len() == size { Ok(()) } else { Err(io::Error::other("the file didn't become a compressed one")) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_file_without_the_attribute_does_not_pass_for_a_compressed_one() {
        let path = std::env::temp_dir().join(format!("simee-compress-flag-{}", std::process::id()));
        let file = std::fs::File::create(&path).expect("create");
        let got = super::set_compressed(&file, 5000);
        std::fs::remove_file(&path).expect("remove");
        got.expect_err("nothing says what its bytes are");
    }
}
