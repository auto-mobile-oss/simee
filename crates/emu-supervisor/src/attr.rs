//! `bpf()`'s arguments (`union bpf_attr`) and the answers it writes, by their offsets, which are the
//! kernel's ABI. A caller's shorter one reads as zeros past its end, as the kernel takes it.

use crate::table::MapSpec;

pub const MAP_CREATE: u32 = 0;
pub const MAP_LOOKUP: u32 = 1;
pub const MAP_UPDATE: u32 = 2;
pub const MAP_DELETE: u32 = 3;
pub const MAP_NEXT_KEY: u32 = 4;
pub const PROG_LOAD: u32 = 5;
pub const OBJ_PIN: u32 = 6;
pub const OBJ_GET: u32 = 7;
pub const PROG_ATTACH: u32 = 8;
pub const PROG_DETACH: u32 = 9;
pub const PROG_TEST_RUN: u32 = 10;
pub const OBJ_INFO: u32 = 15;
pub const PROG_QUERY: u32 = 16;
pub const BTF_LOAD: u32 = 18;

/// As much of `union bpf_attr` as any command here reads.
pub const LEN: usize = 128;

/// Where `PROG_QUERY`'s count and `OBJ_INFO`'s length are written back.
pub const QUERY_COUNT: u64 = 24;
pub const INFO_LEN: u64 = 4;

pub struct Attr(pub [u8; LEN]);

impl Attr {
    fn u32(&self, at: usize) -> u32 {
        u32::from_ne_bytes(std::array::from_fn(|i| self.0[at + i]))
    }

    fn u64(&self, at: usize) -> u64 {
        u64::from_ne_bytes(std::array::from_fn(|i| self.0[at + i]))
    }

    fn name(&self, at: usize) -> [u8; 16] {
        std::array::from_fn(|i| self.0[at + i])
    }

    /// `MAP_CREATE`: the map and its name.
    pub fn map(&self) -> (MapSpec, [u8; 16]) {
        (MapSpec { kind: self.u32(0), key: self.u32(4), value: self.u32(8), max: self.u32(12), flags: self.u32(16) }, self.name(28))
    }

    /// `PROG_LOAD`: the program's type and name.
    pub fn program(&self) -> (u32, [u8; 16]) {
        (self.u32(0), self.name(48))
    }

    /// The element commands: the map's descriptor, the addresses of the key and of the value (or
    /// the next key), and the flags.
    pub fn element(&self) -> (i32, u64, u64, u64) {
        (self.u32(0) as i32, self.u64(8), self.u64(16), self.u64(24))
    }

    /// `OBJ_PIN` and `OBJ_GET`: the path's address, the descriptor and the flags.
    pub fn pin(&self) -> (u64, i32, u32) {
        (self.u64(0), self.u32(8) as i32, self.u32(12))
    }

    /// `PROG_ATTACH` and `PROG_DETACH`: the program's descriptor and where.
    pub fn attach(&self) -> (i32, u32) {
        (self.u32(4) as i32, self.u32(8))
    }

    /// `PROG_QUERY`: where, the address for the programs' ids and how many fit.
    pub fn query(&self) -> (u32, u64, u32) {
        (self.u32(4), self.u64(16), self.u32(24))
    }

    /// `OBJ_INFO`: the descriptor, how much the caller takes, and its address.
    pub fn info(&self) -> (i32, u32, u64) {
        (self.u32(0) as i32, self.u32(4), self.u64(8))
    }
}

/// `struct bpf_map_info` of the map `id`.
pub fn map_info(id: u32, spec: &MapSpec, name: &[u8; 16]) -> Vec<u8> {
    let mut out = vec![0; 88];
    for (at, v) in [spec.kind, id, spec.key, spec.value, spec.max, spec.flags].into_iter().enumerate() {
        out[at * 4..][..4].copy_from_slice(&v.to_ne_bytes());
    }
    out[24..40].copy_from_slice(name);
    out
}

/// `struct bpf_prog_info` of the program `id`.
pub fn program_info(id: u32, kind: u32, name: &[u8; 16]) -> Vec<u8> {
    let mut out = vec![0; 232];
    out[..4].copy_from_slice(&kind.to_ne_bytes());
    out[4..8].copy_from_slice(&id.to_ne_bytes());
    out[64..80].copy_from_slice(name);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An attribute whose 32-bit word `n` is `n + 1`.
    fn counted() -> Attr {
        Attr(std::array::from_fn(|i| (i as u32 / 4 + 1).to_ne_bytes()[i % 4]))
    }

    fn wide(low: u64) -> u64 {
        low | (low + 1) << 32
    }

    #[test]
    fn each_command_reads_the_kernels_fields() {
        let a = counted();
        assert_eq!(a.map().0, MapSpec { kind: 1, key: 2, value: 3, max: 4, flags: 5 });
        assert_eq!((a.map().1[0], a.program().0, a.program().1[0]), (8, 1, 13));
        assert_eq!(a.element(), (1, wide(3), wide(5), wide(7)));
        assert_eq!(a.pin(), (wide(1), 3, 4));
        assert_eq!(a.attach(), (2, 3));
        assert_eq!(a.query(), (2, wide(5), 7));
        assert_eq!(a.info(), (1, 2, wide(3)));
    }

    #[test]
    fn what_a_map_and_a_program_say_of_themselves() {
        let word = |b: &[u8], n: usize| u32::from_ne_bytes(b[n * 4..][..4].try_into().expect("a word"));
        let m = map_info(7, &MapSpec { kind: 1, key: 4, value: 8, max: 100, flags: 2 }, b"uid_owner_map\0\0\0");
        assert_eq!((0..6).map(|n| word(&m, n)).collect::<Vec<_>>(), [1, 7, 4, 8, 100, 2]);
        assert_eq!(&m[24..33], b"uid_owner");
        let p = program_info(9, 8, b"schedcls_ingress");
        assert_eq!((word(&p, 0), word(&p, 1), &p[64..80]), (8, 9, &b"schedcls_ingress"[..]));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_longest_field_read_is_inside() {
        let a = Attr([0xff; LEN]);
        assert_eq!(a.program().1, [0xff; 16]);
    }
}
