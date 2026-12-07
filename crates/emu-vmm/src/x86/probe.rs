//! The boot probe's initramfs: a `newc` cpio holding `/dev/console` and an `/init` that opens
//! `/dev/console`, writes one line, and waits forever. With COM1 described in the DSDT the 8250
//! driver registers `ttyS0` and `console=ttyS0` makes it `/dev/console`, so the line reaches the
//! UART through the tty layer from userspace; without it `/dev/console` is the kernel's built-in
//! `console=ttynull`, which drops what pid 1 writes there, and the line never appears (#2277). A
//! kernel that prints the line has decompressed, set up its memory, interrupts and timers,
//! mounted the initramfs, run a userspace program (pid 1, through the ELF loader and the
//! `open`/`write` system calls) and has a working serial console, with no Android userspace and
//! no toolchain: the `/init` is a 120-byte ELF header and 60-odd bytes of x86_64 code built
//! here. Used by the x86 first-boot check (`examples/x86_boot.rs`, #2249).

/// What the probe's `/init` prints, alone on a line, by default.
pub const PROBE_LINE: &str = "simee-x86-boot-ok";
/// What the kernel's 8250 driver logs when it registers COM1 as `ttyS0`: the DSDT's COM1 device
/// reached it (the line carries the port the DSDT names).
pub const SERIAL_LINE: &str = "serial8250: ttyS0 at I/O 0x3f8";

/// Where the `/init` ELF is linked: the classic x86_64 executable base.
const BASE: u64 = 0x40_0000;
/// The ELF header and the one program header that precede the code.
const EHDR_LEN: usize = 64;
const PHDR_LEN: usize = 56;
const CODE_AT: usize = EHDR_LEN + PHDR_LEN;
const CONSOLE: &[u8] = b"/dev/console\0";

/// `/init`'s code, for a line of `msg_len` bytes; the path and the line follow it.
///
/// ```text
///  0  mov eax, 2              ; open("/dev/console", O_WRONLY | O_NOCTTY)
///  5  lea rdi, [rip + path]
/// 12  mov esi, 0x101
/// 17  xor edx, edx
/// 19  syscall
/// 21  mov edi, eax            ; write(fd, line, len)
/// 23  mov eax, 1
/// 28  lea rsi, [rip + line]
/// 35  mov edx, len
/// 40  syscall
/// 42  mov eax, 34             ; pause(), forever: pid 1 must not exit
/// 47  syscall
/// 49  jmp 42
/// 51  path, then line
/// ```
fn code(msg_len: u32) -> Vec<u8> {
    const PATH_AT: i32 = 51;
    let line_at = PATH_AT + CONSOLE.len() as i32;
    let mut c = Vec::with_capacity(51);
    c.extend([0xb8, 2, 0, 0, 0]);
    c.extend([0x48, 0x8d, 0x3d]);
    c.extend((PATH_AT - 12).to_le_bytes());
    c.extend([0xbe, 0x01, 0x01, 0, 0]);
    c.extend([0x31, 0xd2, 0x0f, 0x05, 0x89, 0xc7]);
    c.extend([0xb8, 1, 0, 0, 0]);
    c.extend([0x48, 0x8d, 0x35]);
    c.extend((line_at - 35).to_le_bytes());
    c.push(0xba);
    c.extend(msg_len.to_le_bytes());
    c.extend([0x0f, 0x05]);
    c.extend([0xb8, 34, 0, 0, 0, 0x0f, 0x05, 0xeb, 0xf7]);
    debug_assert_eq!(c.len(), PATH_AT as usize);
    c
}

/// A static x86_64 ELF executable that writes `line` and a newline to `/dev/console`, then
/// waits forever.
pub fn init_elf(line: &str) -> Vec<u8> {
    let mut msg = line.as_bytes().to_vec();
    msg.push(b'\n');
    let mut body = code(msg.len() as u32);
    body.extend_from_slice(CONSOLE);
    body.extend_from_slice(&msg);
    let total = (CODE_AT + body.len()) as u64;
    let mut e = Vec::with_capacity(total as usize);
    // e_ident: ELF, 64-bit, little-endian, version 1, System V.
    e.extend([0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    e.extend(2u16.to_le_bytes()); // e_type: ET_EXEC
    e.extend(0x3eu16.to_le_bytes()); // e_machine: x86_64
    e.extend(1u32.to_le_bytes()); // e_version
    e.extend((BASE + CODE_AT as u64).to_le_bytes()); // e_entry
    e.extend((EHDR_LEN as u64).to_le_bytes()); // e_phoff
    e.extend(0u64.to_le_bytes()); // e_shoff
    e.extend(0u32.to_le_bytes()); // e_flags
    e.extend((EHDR_LEN as u16).to_le_bytes());
    e.extend((PHDR_LEN as u16).to_le_bytes());
    e.extend(1u16.to_le_bytes()); // e_phnum
    e.extend([0u8; 6]); // e_shentsize, e_shnum, e_shstrndx
    // The one PT_LOAD: the whole file, read and execute, at BASE.
    e.extend(1u32.to_le_bytes());
    e.extend(5u32.to_le_bytes());
    e.extend(0u64.to_le_bytes());
    e.extend(BASE.to_le_bytes());
    e.extend(BASE.to_le_bytes());
    e.extend(total.to_le_bytes());
    e.extend(total.to_le_bytes());
    e.extend(0x1000u64.to_le_bytes());
    e.extend(body);
    e
}

/// One file in a `newc` archive: its path (no leading `/`), mode (type and permissions), the
/// device number of a device node, and its contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpioEntry {
    pub path: String,
    pub mode: u32,
    pub rdev: (u32, u32),
    pub data: Vec<u8>,
}

pub const S_IFDIR: u32 = 0o040_000;
pub const S_IFCHR: u32 = 0o020_000;
pub const S_IFREG: u32 = 0o100_000;

fn pad4(v: &mut Vec<u8>) {
    while !v.len().is_multiple_of(4) {
        v.push(0);
    }
}

/// The entries as a `newc` (`070701`) cpio archive, the format the kernel unpacks as an
/// initramfs, ending with the `TRAILER!!!` entry.
pub fn newc(entries: &[CpioEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    let trailer = CpioEntry { path: "TRAILER!!!".into(), mode: 0, rdev: (0, 0), data: Vec::new() };
    for (i, e) in entries.iter().chain(std::iter::once(&trailer)).enumerate() {
        let nlink = if e.mode & 0o170_000 == S_IFDIR { 2 } else { 1 };
        let ino = if e.path == trailer.path { 0 } else { i as u32 + 1 };
        let fields = [ino, e.mode, 0, 0, nlink, 0, e.data.len() as u32, 0, 0, e.rdev.0, e.rdev.1, e.path.len() as u32 + 1, 0];
        out.extend_from_slice(b"070701");
        for f in fields {
            out.extend_from_slice(format!("{f:08x}").as_bytes());
        }
        out.extend_from_slice(e.path.as_bytes());
        out.push(0);
        pad4(&mut out);
        out.extend_from_slice(&e.data);
        pad4(&mut out);
    }
    out
}

/// The probe's initramfs: `/dev`, `/dev/console` (character device 5:1) and `/init` printing
/// `line` to it.
pub fn initramfs(line: &str) -> Vec<u8> {
    newc(&[
        CpioEntry { path: "dev".into(), mode: S_IFDIR | 0o755, rdev: (0, 0), data: Vec::new() },
        CpioEntry { path: "dev/console".into(), mode: S_IFCHR | 0o600, rdev: (5, 1), data: Vec::new() },
        CpioEntry { path: "init".into(), mode: S_IFREG | 0o755, rdev: (0, 0), data: init_elf(line) },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u16_at(b: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([b[at], b[at + 1]])
    }
    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
    }
    fn u64_at(b: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
    }

    #[test]
    fn init_is_an_x86_64_executable_loaded_whole() {
        let e = init_elf(PROBE_LINE);
        assert_eq!(&e[..4], b"\x7fELF");
        assert_eq!((e[4], e[5]), (2, 1), "64-bit, little-endian");
        assert_eq!((u16_at(&e, 16), u16_at(&e, 18)), (2, 0x3e), "ET_EXEC, x86_64");
        assert_eq!(u64_at(&e, 24), BASE + CODE_AT as u64, "entry at the code");
        assert_eq!((u64_at(&e, 32), u16_at(&e, 54), u16_at(&e, 56)), (64, 56, 1));
        let ph = 64;
        assert_eq!((u32_at(&e, ph), u32_at(&e, ph + 4)), (1, 5), "PT_LOAD, R+X");
        assert_eq!((u64_at(&e, ph + 8), u64_at(&e, ph + 16)), (0, BASE));
        assert_eq!((u64_at(&e, ph + 32), u64_at(&e, ph + 40)), (e.len() as u64, e.len() as u64));
    }

    /// Follows the two `lea reg, [rip + disp]` to the strings the system calls get, and the
    /// length `write` is given.
    #[test]
    fn the_system_calls_get_the_console_path_and_the_line() {
        let e = init_elf("hello");
        let code = &e[CODE_AT..];
        let target = |lea_at: usize| -> &[u8] {
            assert_eq!(&code[lea_at..lea_at + 2], [0x48, 0x8d]);
            let disp = i32::from_le_bytes(code[lea_at + 3..lea_at + 7].try_into().expect("disp"));
            &code[(lea_at as i32 + 7 + disp) as usize..]
        };
        assert!(target(5).starts_with(b"/dev/console\0"));
        let len = u32_at(code, 36) as usize;
        assert_eq!(&target(28)[..len], b"hello\n");
        assert_eq!(code.len(), 51 + CONSOLE.len() + len, "nothing after the line");
        // open, write, then pause in a loop: `jmp` back to the `mov eax, 34`.
        assert_eq!((code[0], code[1], code[23], code[24], code[42], code[43]), (0xb8, 2, 0xb8, 1, 0xb8, 34));
        assert_eq!(&code[49..51], [0xeb, (42i8 - 51) as u8]);
    }

    /// Reads a `newc` archive back: (path, mode, rdev major, rdev minor, data).
    fn entries(mut a: &[u8]) -> Vec<(String, u32, u32, u32, Vec<u8>)> {
        let mut v = Vec::new();
        let total = a.len();
        loop {
            assert_eq!(&a[..6], b"070701");
            let f = |i: usize| u32::from_str_radix(std::str::from_utf8(&a[6 + 8 * i..14 + 8 * i]).expect("hex"), 16).expect("hex");
            let (mode, size, maj, min, namesize) = (f(1), f(6) as usize, f(9), f(10), f(11) as usize);
            let name = std::str::from_utf8(&a[110..110 + namesize - 1]).expect("name").to_string();
            assert_eq!(a[110 + namesize - 1], 0, "NUL-terminated name");
            let data_at = (110 + namesize).next_multiple_of(4);
            let data = a[data_at..data_at + size].to_vec();
            let next = (data_at + size).next_multiple_of(4);
            assert_eq!((total - a.len()) % 4, 0, "entries start 4-aligned");
            if name == "TRAILER!!!" {
                assert_eq!(next, a.len(), "the trailer ends the archive");
                return v;
            }
            v.push((name, mode, maj, min, data));
            a = &a[next..];
        }
    }

    #[test]
    fn the_initramfs_holds_the_device_nodes_and_init() {
        let a = initramfs(PROBE_LINE);
        let e = entries(&a);
        let names: Vec<&str> = e.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(names, ["dev", "dev/console", "init"]);
        assert_eq!(e[0].1, 0o040_755);
        assert_eq!((e[1].1, e[1].2, e[1].3), (0o020_600, 5, 1));
        assert_eq!(e[2].1, 0o100_755);
        assert_eq!(e[2].4, init_elf(PROBE_LINE));
    }
}
