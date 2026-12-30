//! Loop devices that are only a table: `apexd` puts an APEX's file on one and mounts it, and gets
//! the directory that file was unpacked to.

use crate::errno::{Errno, Result};

/// How many there are. `apexd` takes one for each APEX, some sixty.
pub const COUNT: usize = 128;

pub const SET_FD: u32 = 0x4c00;
pub const CLR_FD: u32 = 0x4c01;
pub const GET_STATUS64: u32 = 0x4c05;
pub const CONFIGURE: u32 = 0x4c0a;
pub const CTL_ADD: u32 = 0x4c80;
pub const CTL_GET_FREE: u32 = 0x4c82;

pub const CONTROL: &str = "/dev/loop-control";

/// The devices, each with the file on it.
#[derive(Debug)]
pub struct Loops([Option<String>; COUNT]);

impl Default for Loops {
    fn default() -> Loops {
        Loops([const { None }; COUNT])
    }
}

/// The device a path names: `/dev/block/loop7` or `/dev/loop7`.
pub fn slot(path: &str) -> Option<usize> {
    let n = path.strip_prefix("/dev/block/loop").or_else(|| path.strip_prefix("/dev/loop"))?;
    n.parse().ok().filter(|s: &usize| *s < COUNT && n == s.to_string())
}

impl Loops {
    pub fn free(&self) -> Result<usize> {
        self.0.iter().position(Option::is_none).ok_or(Errno::NOSPC)
    }

    pub fn set(&mut self, slot: usize, file: String) -> Result<()> {
        match self.0.get_mut(slot) {
            Some(s @ None) => *s = Some(file),
            Some(Some(_)) => return Err(Errno::BUSY),
            None => return Err(Errno::NXIO),
        }
        Ok(())
    }

    pub fn clear(&mut self, slot: usize) -> Result<()> {
        self.0.get_mut(slot).and_then(Option::take).map(|_| ()).ok_or(Errno::NXIO)
    }

    pub fn file(&self, slot: usize) -> Result<&str> {
        self.0.get(slot).and_then(Option::as_deref).ok_or(Errno::NXIO)
    }
}

/// `struct loop_info64` of a device in use: `lo_crypt_name` is where `apexd` keeps its own mark and
/// looks for it when it cleans up.
pub fn status() -> [u8; 232] {
    let mut out = [0; 232];
    out[120..125].copy_from_slice(b"apex:");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_names_a_device_only_when_it_is_one() {
        assert_eq!((slot("/dev/block/loop0"), slot("/dev/loop127")), (Some(0), Some(127)));
        for other in [
            "/dev/loop-control",
            "/dev/block/loop128",
            "/dev/block/loop",
            "/dev/block/loop7p1",
            "/dev/block/loop+7",
            "/dev/loop07",
            "loop7",
        ] {
            assert_eq!(slot(other), None, "{other}");
        }
    }

    #[test]
    fn a_device_holds_one_file_at_a_time() {
        let mut l = Loops::default();
        assert_eq!(l.file(0), Err(Errno::NXIO));
        for n in 0..COUNT {
            assert_eq!(l.free(), Ok(n));
            l.set(n, format!("/system/apex/{n}.apex")).expect("free");
        }
        assert_eq!(l.free(), Err(Errno::NOSPC));
        assert_eq!(l.set(3, "/other".into()), Err(Errno::BUSY));
        l.clear(3).expect("in use");
        assert_eq!((l.free(), l.clear(3)), (Ok(3), Err(Errno::NXIO)));
        l.set(3, "/other".into()).expect("free again");
        assert_eq!(l.file(3), Ok("/other"));
        assert_eq!(l.set(COUNT, "/x".into()), Err(Errno::NXIO));
    }
}
