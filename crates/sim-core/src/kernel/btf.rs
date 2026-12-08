//! BTF, the kernel's compact type information ([kernel docs](https://docs.kernel.org/bpf/btf.html)):
//! a header, a type section and a string section. A reader asks for a struct member's byte offset by
//! path (`task_struct.se.sum_exec_runtime`), which is all a host-side walk of a guest's structures
//! needs. Little-endian only, like every kernel the SDK ships.

use std::collections::HashMap;
use std::ops::Range;

use super::{find_bytes, u16_at, u32_at};

const MAGIC: u16 = 0xeb9f;
const HEADER_LEN: usize = 24;

const KIND_PTR: u8 = 2;
const KIND_STRUCT: u8 = 4;
const KIND_UNION: u8 = 5;
const KIND_TYPEDEF: u8 = 8;
const KIND_VOLATILE: u8 = 9;
const KIND_CONST: u8 = 10;
const KIND_RESTRICT: u8 = 11;
const KIND_TYPE_TAG: u8 = 18;

/// Anonymous members nest this deep at most (real structs nest two or three).
const MAX_NEST: u8 = 8;
/// Members one lookup may visit: a blob whose anonymous members point back at their parent would
/// otherwise take vlen^8 steps. A real `task_struct` is a few hundred.
const MAX_VISITS: u32 = 100_000;

#[derive(Clone, Copy, Debug)]
struct Ty {
    name_off: u32,
    kind: u8,
    kind_flag: bool,
    /// A struct's size, or the type a modifier points at.
    size_or_type: u32,
    members: (u32, u32),
}

#[derive(Clone, Copy, Debug)]
struct Member {
    name_off: u32,
    ty: u32,
    /// Bit offset, or with the type's `kind_flag` the bit offset in 24 bits and a bitfield size in 8.
    offset: u32,
}

/// A parsed BTF blob.
#[derive(Debug)]
pub struct Btf<'a> {
    strings: &'a [u8],
    types: Vec<Ty>,
    members: Vec<Member>,
    structs: HashMap<&'a str, u32>,
}

/// A member found by path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    /// Bits from the start of the outermost struct.
    pub bit_offset: u64,
    /// Nonzero for a bitfield.
    pub bit_size: u32,
    /// The member's type id, as written (not stripped of typedefs).
    pub ty: u32,
}

impl Field {
    /// The byte offset, when the field starts on a byte and is no bitfield.
    pub fn byte_offset(&self) -> Option<u64> {
        (self.bit_size == 0 && self.bit_offset.is_multiple_of(8)).then_some(self.bit_offset / 8)
    }
}

/// The byte range of a BTF blob inside `image`, found by its header: magic, version 1, a 24-byte
/// header, types then strings with nothing between. `kallsyms_image` gives the exact bounds
/// (`__start_BTF`..`__stop_BTF`); this is the scan for an image whose symbols can't be read.
pub fn locate(image: &[u8]) -> Option<Range<usize>> {
    let mut from = 0;
    while let Some(at) = find_bytes(image, &[0x9f, 0xeb, 1], from) {
        from = at + 1;
        if let Some(len) = blob_len(&image[at..]) {
            // The blob must parse, and must be a kernel's (a struct of the name below), or any
            // stray header-shaped bytes would stop the scan.
            let range = at..at + len;
            if Btf::parse(&image[range.clone()]).is_ok_and(|b| b.struct_size("task_struct").is_some()) {
                return Some(range);
            }
        }
    }
    None
}

/// The size a header at the start of `blob` claims, when it is sane.
fn blob_len(blob: &[u8]) -> Option<usize> {
    if u16_at(blob, 0)? != MAGIC || *blob.get(2)? != 1 || u32_at(blob, 4)? as usize != HEADER_LEN {
        return None;
    }
    let (type_off, type_len, str_off, str_len) =
        (u32_at(blob, 8)? as usize, u32_at(blob, 12)? as usize, u32_at(blob, 16)? as usize, u32_at(blob, 20)? as usize);
    if type_off != 0 || type_len % 4 != 0 || str_off != type_len || str_len == 0 {
        return None;
    }
    let total = HEADER_LEN.checked_add(str_off)?.checked_add(str_len)?;
    (total <= blob.len()).then_some(total)
}

impl<'a> Btf<'a> {
    /// Parses `blob` (header first; trailing bytes are ignored). Types it can't read are an error.
    pub fn parse(blob: &'a [u8]) -> Result<Btf<'a>, String> {
        let total = blob_len(blob).ok_or("not a BTF blob (header, magic or bounds)")?;
        let type_len = u32_at(blob, 12).unwrap_or(0) as usize;
        let (types, strings) = (&blob[HEADER_LEN..HEADER_LEN + type_len], &blob[HEADER_LEN + type_len..total]);
        let mut btf = Btf {
            strings,
            types: vec![Ty { name_off: 0, kind: 0, kind_flag: false, size_or_type: 0, members: (0, 0) }],
            members: Vec::new(),
            structs: HashMap::new(),
        };
        let mut at = 0;
        while at < types.len() {
            let (id, here) = (btf.types.len(), at);
            let cut = move || format!("BTF type {id} is cut at byte {here}");
            let (name_off, info, size_or_type) =
                (u32_at(types, at).ok_or_else(cut)?, u32_at(types, at + 4).ok_or_else(cut)?, u32_at(types, at + 8).ok_or_else(cut)?);
            at += 12;
            let (vlen, kind, kind_flag) = ((info & 0xffff) as usize, ((info >> 24) & 0x1f) as u8, info >> 31 != 0);
            let mut ty = Ty { name_off, kind, kind_flag, size_or_type, members: (0, 0) };
            let extra = match kind {
                // INT, VAR, DECL_TAG: one word.
                1 | 14 | 17 => 4,
                // ARRAY: element type, index type, count.
                3 => 12,
                // STRUCT, UNION, DATASEC, ENUM64: three words each.
                4 | 5 | 15 | 19 => vlen * 12,
                // ENUM, FUNC_PROTO: two words each.
                6 | 13 => vlen * 8,
                // PTR, FWD, TYPEDEF, VOLATILE, CONST, RESTRICT, FUNC, FLOAT, TYPE_TAG.
                2 | 7 | 8..=12 | 16 | 18 => 0,
                _ => return Err(format!("BTF type {} has unknown kind {kind}", btf.types.len())),
            };
            if matches!(kind, KIND_STRUCT | KIND_UNION) {
                let first = btf.members.len() as u32;
                for i in 0..vlen {
                    let m = at + i * 12;
                    btf.members.push(Member {
                        name_off: u32_at(types, m).ok_or_else(cut)?,
                        ty: u32_at(types, m + 4).ok_or_else(cut)?,
                        offset: u32_at(types, m + 8).ok_or_else(cut)?,
                    });
                }
                ty.members = (first, first + vlen as u32);
            }
            if at + extra > types.len() {
                return Err(cut());
            }
            at += extra;
            btf.types.push(ty);
        }
        for id in 1..btf.types.len() as u32 {
            let t = btf.types[id as usize];
            // A forward declaration has no members; the first full definition wins.
            if matches!(t.kind, KIND_STRUCT | KIND_UNION)
                && t.members.1 > t.members.0
                && let Some(name) = btf.name(t.name_off).filter(|n| !n.is_empty())
            {
                btf.structs.entry(name).or_insert(id);
            }
        }
        Ok(btf)
    }

    /// Number of types (void excluded).
    pub fn type_count(&self) -> usize {
        self.types.len() - 1
    }

    fn name(&self, off: u32) -> Option<&'a str> {
        let rest = self.strings.get(off as usize..)?;
        std::str::from_utf8(&rest[..rest.iter().position(|&b| b == 0)?]).ok()
    }

    /// `ty` with typedefs and qualifiers followed.
    fn strip(&self, mut ty: u32) -> Option<u32> {
        for _ in 0..32 {
            let t = self.types.get(ty as usize).filter(|_| ty != 0)?;
            if !matches!(t.kind, KIND_TYPEDEF | KIND_VOLATILE | KIND_CONST | KIND_RESTRICT | KIND_TYPE_TAG) {
                return Some(ty);
            }
            ty = t.size_or_type;
        }
        None
    }

    /// The type id of the struct or union called `name`.
    pub fn find_struct(&self, name: &str) -> Option<u32> {
        self.structs.get(name).copied()
    }

    /// `sizeof(struct name)`.
    pub fn struct_size(&self, name: &str) -> Option<u64> {
        Some(u64::from(self.types[self.find_struct(name)? as usize].size_or_type))
    }

    /// The type a pointer member points at, stripped: for `task_struct.real_cred`, `cred`'s id.
    pub fn pointee(&self, ty: u32) -> Option<u32> {
        let t = self.types.get(self.strip(ty)? as usize)?;
        (t.kind == KIND_PTR).then(|| self.strip(t.size_or_type)).flatten()
    }

    /// The name of type `id` (a struct's, typedef's...).
    pub fn type_name(&self, id: u32) -> Option<&'a str> {
        self.name(self.types.get(id as usize)?.name_off).filter(|n| !n.is_empty())
    }

    fn member_of(&self, sid: u32, name: &str, depth: u8, budget: &mut u32) -> Option<Field> {
        let t = self.types.get(sid as usize)?;
        for m in &self.members[t.members.0 as usize..t.members.1 as usize] {
            *budget = budget.checked_sub(1)?;
            let (bit_offset, bit_size) =
                if t.kind_flag { (u64::from(m.offset & 0xff_ffff), m.offset >> 24) } else { (u64::from(m.offset), 0) };
            if self.name(m.name_off) == Some(name) && m.name_off != 0 {
                return Some(Field { bit_offset, bit_size, ty: m.ty });
            }
            // An anonymous struct or union's members belong to its parent.
            if m.name_off == 0 && depth < MAX_NEST {
                let inner = self.strip(m.ty)?;
                if matches!(self.types[inner as usize].kind, KIND_STRUCT | KIND_UNION)
                    && let Some(f) = self.member_of(inner, name, depth + 1, budget)
                {
                    return Some(Field { bit_offset: bit_offset + f.bit_offset, ..f });
                }
            }
        }
        None
    }

    /// Looks a path such as `task_struct.se.sum_exec_runtime` up: a struct, then members, each
    /// the next one's struct (embedded, not through a pointer). Offsets add up along the way.
    pub fn field(&self, path: &str) -> Option<Field> {
        let mut parts = path.split('.');
        let mut sid = self.find_struct(parts.next()?)?;
        let mut bits = 0;
        let mut field = None;
        let mut budget = MAX_VISITS;
        for part in parts {
            let f = self.member_of(sid, part, 0, &mut budget)?;
            bits += f.bit_offset;
            field = Some(Field { bit_offset: bits, ..f });
            sid = self.strip(f.ty).unwrap_or(0);
        }
        field
    }

    /// The byte offset of the member at `path`; `None` for a missing path or a bitfield.
    pub fn offset_of(&self, path: &str) -> Option<u64> {
        self.field(path)?.byte_offset()
    }
}

/// Builds BTF blobs for tests, here and in `layout`.
pub mod testing {
    use std::collections::HashMap;

    /// A BTF writer: types get ids from 1 in the order they are added.
    #[derive(Default)]
    pub struct Writer {
        types: Vec<u8>,
        strings: Vec<u8>,
        interned: HashMap<String, u32>,
        count: u32,
    }

    impl Writer {
        pub fn new() -> Writer {
            Writer { strings: vec![0], ..Writer::default() }
        }

        fn intern(&mut self, s: &str) -> u32 {
            if s.is_empty() {
                return 0;
            }
            if let Some(&o) = self.interned.get(s) {
                return o;
            }
            let o = self.strings.len() as u32;
            self.strings.extend(s.as_bytes());
            self.strings.push(0);
            self.interned.insert(s.to_owned(), o);
            o
        }

        fn add(&mut self, name: &str, kind: u32, vlen: u32, flag: bool, size_or_type: u32, extra: &[u32]) -> u32 {
            let name = self.intern(name);
            for w in [name, (u32::from(flag) << 31) | (kind << 24) | vlen, size_or_type].iter().chain(extra) {
                self.types.extend(w.to_le_bytes());
            }
            self.count += 1;
            self.count
        }

        pub fn int(&mut self, name: &str, bytes: u32) -> u32 {
            self.add(name, 1, 0, false, bytes, &[bytes * 8])
        }

        pub fn ptr(&mut self, to: u32) -> u32 {
            self.add("", 2, 0, false, to, &[])
        }

        pub fn typedef(&mut self, name: &str, to: u32) -> u32 {
            self.add(name, 8, 0, false, to, &[])
        }

        pub fn const_(&mut self, to: u32) -> u32 {
            self.add("", 10, 0, false, to, &[])
        }

        pub fn array(&mut self, elem: u32, index: u32, n: u32) -> u32 {
            self.add("", 3, 0, false, 0, &[elem, index, n])
        }

        pub fn fwd(&mut self, name: &str) -> u32 {
            self.add(name, 7, 0, false, 0, &[])
        }

        /// A struct, or with `union` a union, of `(name, type, byte offset)` members; an empty name
        /// is an anonymous member.
        pub fn record(&mut self, name: &str, size: u32, union: bool, members: &[(&str, u32, u32)]) -> u32 {
            let words: Vec<u32> = members.iter().flat_map(|&(n, ty, off)| [self.intern(n), ty, off * 8]).collect();
            self.add(name, if union { 5 } else { 4 }, members.len() as u32, false, size, &words)
        }

        pub fn struct_(&mut self, name: &str, size: u32, members: &[(&str, u32, u32)]) -> u32 {
            self.record(name, size, false, members)
        }

        /// A struct with `kind_flag` set: `(name, type, bit offset, bit size)`.
        pub fn bitfield_struct(&mut self, name: &str, size: u32, members: &[(&str, u32, u32, u32)]) -> u32 {
            let words: Vec<u32> = members.iter().flat_map(|&(n, ty, bit, bits)| [self.intern(n), ty, (bits << 24) | bit]).collect();
            self.add(name, 4, members.len() as u32, true, size, &words)
        }

        pub fn build(&self) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend(0xeb9fu16.to_le_bytes());
            out.extend([1, 0]);
            out.extend(24u32.to_le_bytes());
            for w in [0, self.types.len() as u32, self.types.len() as u32, self.strings.len() as u32] {
                out.extend(w.to_le_bytes());
            }
            out.extend(&self.types);
            out.extend(&self.strings);
            out
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::testing::Writer;
    use super::*;

    /// `task_struct { int pid; <anon union { int a; struct sched_entity se; }> ; char comm[16];
    /// const struct cred *real_cred }` with `sched_entity { u64 load; u64 sum_exec_runtime }`.
    fn sample() -> Vec<u8> {
        let mut w = Writer::new();
        let (int, u64_) = (w.int("int", 4), w.int("u64", 8));
        let ch = w.int("char", 1);
        let comm = w.array(ch, int, 16);
        let se = w.struct_("sched_entity", 16, &[("load", u64_, 0), ("sum_exec_runtime", u64_, 8)]);
        let uid_t = w.typedef("kuid_t", int);
        let cred = w.struct_("cred", 8, &[("usage", int, 0), ("uid", uid_t, 4)]);
        let cred_const = w.const_(cred);
        let cred_ptr = w.ptr(cred_const);
        let anon = w.record("", 16, true, &[("a", int, 0), ("se", se, 0)]);
        w.struct_("task_struct", 64, &[("pid", int, 0), ("", anon, 8), ("comm", comm, 24), ("real_cred", cred_ptr, 40)]);
        w.build()
    }

    #[test]
    fn offsets_by_path_through_anonymous_unions_and_embedded_structs() {
        let blob = sample();
        let b = Btf::parse(&blob).unwrap();
        assert_eq!(b.offset_of("task_struct.pid"), Some(0));
        assert_eq!(b.offset_of("task_struct.comm"), Some(24));
        assert_eq!(b.offset_of("task_struct.a"), Some(8));
        assert_eq!(b.offset_of("task_struct.se"), Some(8));
        assert_eq!(b.offset_of("task_struct.se.sum_exec_runtime"), Some(16));
        assert_eq!(b.offset_of("cred.uid"), Some(4));
        assert_eq!(b.struct_size("task_struct"), Some(64));
        assert_eq!(b.type_count(), 11);
    }

    #[test]
    fn missing_paths_and_pointer_hops_are_none() {
        let blob = sample();
        let b = Btf::parse(&blob).unwrap();
        assert_eq!(b.offset_of("task_struct.nope"), None);
        assert_eq!(b.offset_of("nope.pid"), None);
        assert_eq!(b.offset_of("task_struct.pid.x"), None);
        // `real_cred` is a pointer: a path doesn't cross it, `pointee` does.
        assert_eq!(b.offset_of("task_struct.real_cred.uid"), None);
        let f = b.field("task_struct.real_cred").unwrap();
        let target = b.pointee(f.ty).unwrap();
        assert_eq!(b.type_name(target), Some("cred"));
        assert_eq!(b.offset_of(""), None);
    }

    #[test]
    fn bitfields_have_no_byte_offset() {
        let mut w = Writer::new();
        let int = w.int("unsigned int", 4);
        w.bitfield_struct("flags", 4, &[("a", int, 0, 3), ("b", int, 3, 5), ("c", int, 8, 0)]);
        let blob = w.build();
        let b = Btf::parse(&blob).unwrap();
        assert_eq!(b.offset_of("flags.a"), None);
        assert_eq!(b.field("flags.b").unwrap().bit_offset, 3);
        assert_eq!(b.field("flags.b").unwrap().bit_size, 5);
        assert_eq!(b.offset_of("flags.c"), Some(1));
    }

    #[test]
    fn self_referential_anonymous_members_end_quickly() {
        // Type 1 holds 50 anonymous members that are itself: 50^8 visits without a budget.
        let mut w = Writer::new();
        w.struct_("loop", 8, &[("", 1, 0); 50]);
        let blob = w.build();
        let b = Btf::parse(&blob).unwrap();
        let start = std::time::Instant::now();
        assert_eq!(b.field("loop.missing"), None);
        assert!(start.elapsed().as_secs() < 2, "{:?}", start.elapsed());
    }

    #[test]
    fn a_forward_declaration_does_not_hide_the_definition() {
        let mut w = Writer::new();
        let int = w.int("int", 4);
        w.fwd("s");
        w.struct_("s", 4, &[("x", int, 0)]);
        let blob = w.build();
        assert_eq!(Btf::parse(&blob).unwrap().offset_of("s.x"), Some(0));
    }

    #[test]
    fn cut_and_foreign_blobs_are_errors() {
        let blob = sample();
        assert!(Btf::parse(&blob[..10]).is_err());
        assert!(Btf::parse(&blob[..blob.len() - 1]).is_err());
        assert!(Btf::parse(b"not btf at all, not at all......").is_err());
        // A type that claims more members than the section holds.
        let mut bad = blob.clone();
        let first_struct = 24 + 3 * 12 + 4 * 2; // after the first two ints (with their extra word)
        bad[first_struct + 4] = 0xff;
        let _ = Btf::parse(&bad); // must not panic
        // An unknown kind.
        let mut w = Writer::new();
        w.int("int", 4);
        let mut unk = w.build();
        unk[24 + 7] = 30;
        assert!(Btf::parse(&unk).unwrap_err().contains("unknown kind"));
    }

    #[test]
    fn locate_finds_a_kernels_blob_in_an_image_and_skips_lookalikes() {
        let blob = sample();
        let mut image = vec![0u8; 100];
        image.extend([0x9f, 0xeb, 1, 0, 24, 0, 0, 0]); // header-shaped, not a blob
        image.extend(vec![0u8; 40]);
        let start = image.len();
        image.extend(&blob);
        image.extend(vec![0u8; 64]);
        assert_eq!(locate(&image), Some(start..start + blob.len()));
        assert_eq!(locate(&vec![0u8; 256]), None);
    }
}
