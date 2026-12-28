//! A disk whose guest writes wait because the host has no space left for them (#5615): the line
//! emu's console answers `disk status` with, written there and read by `sim-android`.

use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DiskWait {
    /// The disk's serial, as `userdata`.
    pub disk: String,
    /// How many of the guest's writes wait.
    pub writes: u64,
    /// For how long, in seconds.
    pub seconds: u64,
    /// The image file there is no space for.
    pub image: String,
}

impl DiskWait {
    /// `disk=<serial> writes=<n> seconds=<n> image=<path>`: the path last, for its spaces.
    pub fn to_line(&self) -> String {
        format!("disk={} writes={} seconds={} image={}", self.disk, self.writes, self.seconds, self.image)
    }

    pub fn from_line(line: &str) -> Option<DiskWait> {
        let rest = line.trim_end().strip_prefix("disk=")?;
        let (disk, rest) = rest.split_once(" writes=")?;
        let (writes, rest) = rest.split_once(" seconds=")?;
        let (seconds, image) = rest.split_once(" image=")?;
        Some(DiskWait { disk: disk.into(), writes: writes.parse().ok()?, seconds: seconds.parse().ok()?, image: image.into() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_reads_back() {
        let w = DiskWait { disk: "userdata".into(), writes: 3, seconds: 70, image: "/Volumes/My disk/a.avd/simee/userdata.img".into() };
        assert_eq!(w.to_line(), "disk=userdata writes=3 seconds=70 image=/Volumes/My disk/a.avd/simee/userdata.img");
        assert_eq!(DiskWait::from_line(&format!("{}\r", w.to_line())), Some(w));
        assert_eq!(DiskWait::from_line("KO: unknown command"), None);
    }
}
