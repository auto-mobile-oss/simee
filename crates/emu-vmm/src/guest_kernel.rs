//! The guest kernel's release, read from its image before the boot, and what depends on it.

use emu_hvf::GuestRam;

/// A kernel's `major.minor.patch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Release(pub u16, pub u16, pub u16);

impl Release {
    /// The numbers `text` starts with: `6.6.66-android15-8-…` is 6.6.66. None when it starts otherwise.
    pub fn parse(text: &[u8]) -> Option<Release> {
        let mut numbers = [0u16; 3];
        let mut rest = text;
        for (i, n) in numbers.iter_mut().enumerate() {
            if i > 0 {
                rest = rest.strip_prefix(b".")?;
            }
            let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
            *n = std::str::from_utf8(&rest[..digits]).ok()?.parse().ok()?;
            rest = &rest[digits..];
        }
        Some(Release(numbers[0], numbers[1], numbers[2]))
    }

    /// The release in the arm64 kernel image of `len` bytes at `at`: its banner, `Linux version 6.6.66-…`.
    pub fn in_ram(mem: &GuestRam, at: u64, len: u64) -> Option<Release> {
        const BANNER: &[u8] = b"Linux version ";
        const STEP: usize = 1 << 20;
        // The longest part of a banner that is read, so that one on the border of two pieces is found.
        const MORE: usize = 64;
        let mut piece = vec![0u8; STEP + MORE];
        for from in (0..len).step_by(STEP) {
            let n = piece.len().min((len - from) as usize);
            mem.read(at + from, &mut piece[..n]).ok()?;
            // The kernel has the text with a `%s` for the release too.
            if let Some(found) = memchr::memmem::find_iter(&piece[..n], BANNER).find_map(|i| Release::parse(&piece[i + BANNER.len()..n])) {
                return Some(found);
            }
        }
        None
    }
}

/// How many bytes a guest with this kernel may have on their way on one vsock connection, and so in one packet.
///
/// Linux puts a packet of up to 64 KB in one piece of memory, which with its header takes a free block of 128 KB. A guest
/// that has none fails the `write`, adbd closes the connection, and a command's output ends early (#5894). Kernels with
/// "vsock/virtio: Allocate nonlinear SKBs for handling large transmit buffers" put a packet together from blocks of at most
/// 32 KB, which the allocator waits for. A guest without it gets a window that makes such a packet the largest it sends; guest
/// to host is slower then (docs/android.md).
#[cfg_attr(not(boots), allow(dead_code))] // Elsewhere, Windows included, no Android device is put together.
pub fn vsock_window(kernel: Option<Release>) -> u32 {
    match kernel {
        Some(k) if k >= Release(6, 17, 0) || (k >= Release(6, 12, 68) && k < Release(6, 13, 0)) => 256 * 1024,
        // Android's 6.6 branch has the change by now too, but which of its images do can't be told from their release.
        _ => 32_000,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_is_the_numbers_it_starts_with() {
        assert_eq!(Release::parse(b"6.6.66-android15-8-gb66429556fb8-ab13070261 (kleaf@build)"), Some(Release(6, 6, 66)));
        assert_eq!(Release::parse(b"6.12.81"), Some(Release(6, 12, 81)));
        for not in [&b""[..], b"%s (%s)", b"6.6", b"6.6.", b"6..1", b"99999.1.1", b"v6.6.1"] {
            assert_eq!(Release::parse(not), None, "{}", String::from_utf8_lossy(not));
        }
    }

    #[test]
    fn the_banner_is_found_wherever_the_image_has_it() {
        let mem = GuestRam::new(0, 4 << 20).expect("ram");
        assert_eq!(Release::in_ram(&mem, 0x1000, 3 << 20), None);
        let format = b"Linux version %s (%s)\0";
        mem.write(0x2000, format).expect("write");
        let banner = b"Linux version 6.6.30-android15\0";
        // In a piece, over the border of two (they start at 0x1000), and as the image's last bytes.
        for at in [0x3000, 0x10_1000 - 5, 0x10_1000 + 60, 0x30_1000 - banner.len() as u64] {
            mem.write(at, banner).expect("write");
            assert_eq!(Release::in_ram(&mem, 0x1000, 3 << 20), Some(Release(6, 6, 30)), "at {at:#x}");
            mem.write(at, &vec![0; banner.len()]).expect("write");
        }
        mem.write(0x30_1000, banner).expect("write");
        assert_eq!(Release::in_ram(&mem, 0x1000, 3 << 20), None, "past the image");
    }

    #[test]
    fn only_kernels_that_split_a_large_packet_get_the_large_window() {
        let window = |a, b, c| vsock_window(Some(Release(a, b, c)));
        for (a, b, c) in [(6, 12, 68), (6, 12, 81), (6, 17, 0), (6, 18, 3), (7, 0, 0)] {
            assert_eq!(window(a, b, c), 256 * 1024, "{a}.{b}.{c}");
        }
        for (a, b, c) in [(5, 10, 300), (6, 1, 23), (6, 6, 66), (6, 6, 166), (6, 12, 67), (6, 13, 0), (6, 16, 12)] {
            assert_eq!(window(a, b, c), 32_000, "{a}.{b}.{c}");
        }
        assert_eq!(vsock_window(None), 32_000, "a kernel that doesn't say");
    }
}
