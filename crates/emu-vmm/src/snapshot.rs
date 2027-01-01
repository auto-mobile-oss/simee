//! The state file of a VM snapshot (#173, docs/design/vm-snapshots.md): named, versioned
//! sections, one for each part of the machine, and the [`Compat`] section a load checks before
//! it creates anything. A state file is data from a disk: decoding checks every length against
//! the bytes that are there and answers an [`Error`], never a panic.

use std::collections::BTreeMap;

const MAGIC: &[u8; 8] = b"SIMEESNP";
/// The layout of the file around its sections. A section's own layout has its own version.
const FORMAT: u32 = 1;
const COMPAT_NAME: &str = "compat";
const COMPAT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("the snapshot's state is cut short")]
    Truncated,
    #[error("not a snapshot's state file")]
    Magic,
    #[error("the snapshot's state has format {0}; this emu reads format {FORMAT}")]
    Format(u32),
    #[error("the snapshot's state is damaged: {0}")]
    Invalid(&'static str),
    #[error("the snapshot has no `{0}` section")]
    Missing(String),
    #[error("the snapshot's `{name}` section has version {found}; this emu reads version {read}")]
    Version { name: String, found: u32, read: u32 },
}

/// Writes a section's bytes. Numbers are little-endian; bytes and strings carry their length.
#[derive(Debug, Default)]
pub struct Writer(Vec<u8>);

impl Writer {
    pub fn u8(&mut self, v: u8) {
        self.0.push(v);
    }

    pub fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    pub fn bool(&mut self, v: bool) {
        self.u8(v.into());
    }

    pub fn bytes(&mut self, v: &[u8]) {
        self.u64(v.len() as u64);
        self.0.extend_from_slice(v);
    }

    pub fn str(&mut self, v: &str) {
        self.bytes(v.as_bytes());
    }

    /// The number of items of a list that follows.
    pub fn count(&mut self, n: usize) {
        self.u64(n as u64);
    }

    pub fn finish(self) -> Vec<u8> {
        self.0
    }
}

/// Reads what a [`Writer`] wrote.
#[derive(Debug)]
pub struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Reader(data)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(Error::Truncated)?;
        self.0 = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        self.take(N)?.try_into().map_err(|_| Error::Truncated)
    }

    pub fn u8(&mut self) -> Result<u8, Error> {
        Ok(u8::from_le_bytes(self.array()?))
    }

    pub fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    pub fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    pub fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    pub fn bool(&mut self) -> Result<bool, Error> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::Invalid("a flag that is neither 0 nor 1")),
        }
    }

    pub fn bytes(&mut self) -> Result<&'a [u8], Error> {
        let n = usize::try_from(self.u64()?).map_err(|_| Error::Truncated)?;
        self.take(n)
    }

    pub fn str(&mut self) -> Result<&'a str, Error> {
        std::str::from_utf8(self.bytes()?).map_err(|_| Error::Invalid("a string that isn't UTF-8"))
    }

    /// The number of items of a list whose items take at least `item_len` bytes each: a count
    /// that the remaining bytes can't hold is refused, so it is safe to allocate for.
    pub fn count(&mut self, item_len: usize) -> Result<usize, Error> {
        let n = usize::try_from(self.u64()?).map_err(|_| Error::Truncated)?;
        match n.checked_mul(item_len.max(1)) {
            Some(len) if len <= self.0.len() => Ok(n),
            _ => Err(Error::Truncated),
        }
    }

    /// Fails unless every byte was read.
    pub fn end(self) -> Result<(), Error> {
        if self.0.is_empty() { Ok(()) } else { Err(Error::Invalid("bytes after the end")) }
    }
}

/// A state file: its sections by name.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct State {
    sections: BTreeMap<String, (u32, Vec<u8>)>,
}

impl State {
    /// Adds a section, in place of one of the same name.
    pub fn insert(&mut self, name: impl Into<String>, version: u32, data: Writer) {
        self.sections.insert(name.into(), (version, data.finish()));
    }

    /// A reader of section `name`, which has to have `version`.
    pub fn section(&self, name: &str, version: u32) -> Result<Reader<'_>, Error> {
        let (found, data) = self.sections.get(name).ok_or_else(|| Error::Missing(name.to_owned()))?;
        if *found != version {
            return Err(Error::Version { name: name.to_owned(), found: *found, read: version });
        }
        Ok(Reader::new(data))
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer(MAGIC.to_vec());
        w.u32(FORMAT);
        w.count(self.sections.len());
        for (name, (version, data)) in &self.sections {
            w.str(name);
            w.u32(*version);
            w.bytes(data);
        }
        w.finish()
    }

    pub fn decode(file: &[u8]) -> Result<State, Error> {
        let mut r = Reader::new(file);
        if r.take(MAGIC.len()).map_err(|_| Error::Magic)? != MAGIC {
            return Err(Error::Magic);
        }
        let format = r.u32()?;
        if format != FORMAT {
            return Err(Error::Format(format));
        }
        // A name's length, a version and the data's length.
        let count = r.count(20)?;
        let mut sections = BTreeMap::new();
        for _ in 0..count {
            let name = r.str()?.to_owned();
            let version = r.u32()?;
            let data = r.bytes()?.to_vec();
            if sections.insert(name, (version, data)).is_some() {
                return Err(Error::Invalid("a section named twice"));
            }
        }
        r.end()?;
        Ok(State { sections })
    }
}

/// What a machine has to have in common with the one that saved a snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Compat {
    /// The `emu` build that wrote the sections.
    pub emu_build: String,
    /// The hypervisor and the host's OS version.
    pub host: String,
    /// The guest-visible CPU ID registers or CPUID leaves, by name.
    pub cpu: BTreeMap<String, u64>,
    pub vcpus: u32,
    pub ram_bytes: u64,
    pub page_size: u32,
    /// The devices in the order the board places them, each with what the guest sees of its
    /// configuration.
    pub devices: Vec<String>,
    /// The system image and kernel.
    pub image: String,
}

impl Compat {
    /// Adds the `compat` section to `state`.
    pub fn save(&self, state: &mut State) {
        let mut w = Writer::default();
        w.str(&self.emu_build);
        w.str(&self.host);
        w.count(self.cpu.len());
        for (name, value) in &self.cpu {
            w.str(name);
            w.u64(*value);
        }
        w.u32(self.vcpus);
        w.u64(self.ram_bytes);
        w.u32(self.page_size);
        w.count(self.devices.len());
        for d in &self.devices {
            w.str(d);
        }
        w.str(&self.image);
        state.insert(COMPAT_NAME, COMPAT_VERSION, w);
    }

    pub fn load(state: &State) -> Result<Compat, Error> {
        let mut r = state.section(COMPAT_NAME, COMPAT_VERSION)?;
        let emu_build = r.str()?.to_owned();
        let host = r.str()?.to_owned();
        let mut cpu = BTreeMap::new();
        for _ in 0..r.count(16)? {
            let name = r.str()?.to_owned();
            cpu.insert(name, r.u64()?);
        }
        let vcpus = r.u32()?;
        let ram_bytes = r.u64()?;
        let page_size = r.u32()?;
        let devices = (0..r.count(8)?).map(|_| r.str().map(str::to_owned)).collect::<Result<_, _>>()?;
        let image = r.str()?.to_owned();
        r.end()?;
        Ok(Compat { emu_build, host, cpu, vcpus, ram_bytes, page_size, devices, image })
    }

    /// Why a snapshot that `self` describes can't be loaded into `machine`: one line for each
    /// difference, none when it can.
    pub fn differences(&self, machine: &Compat) -> Vec<String> {
        let mut out = Vec::new();
        let mut differ = |what: &str, saved: &str, here: &str| {
            if saved != here {
                out.push(format!("{what}: the snapshot has {saved}, this machine {here}"));
            }
        };
        differ("emu build", &self.emu_build, &machine.emu_build);
        differ("host", &self.host, &machine.host);
        differ("vCPUs", &self.vcpus.to_string(), &machine.vcpus.to_string());
        differ("RAM bytes", &self.ram_bytes.to_string(), &machine.ram_bytes.to_string());
        differ("page size", &self.page_size.to_string(), &machine.page_size.to_string());
        differ("image", &self.image, &machine.image);
        differ("devices", &self.devices.join(", "), &machine.devices.join(", "));
        let names: std::collections::BTreeSet<&String> = self.cpu.keys().chain(machine.cpu.keys()).collect();
        let value = |c: &Compat, name: &str| c.cpu.get(name).map_or_else(|| "none".to_owned(), |v| format!("{v:#x}"));
        for name in names {
            differ(&format!("CPU {name}"), &value(self, name), &value(machine, name));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compat() -> Compat {
        Compat {
            emu_build: "0.7.1+abc".into(),
            host: "kvm 6.8".into(),
            cpu: BTreeMap::from([("leaf1.ecx".into(), 0x8000_0000), ("leaf7.ebx".into(), 5)]),
            vcpus: 4,
            ram_bytes: 2 << 30,
            page_size: 4096,
            devices: vec!["blk".into(), "vsock".into()],
            image: "android-36 default x86_64 r2".into(),
        }
    }

    fn file() -> Vec<u8> {
        let mut state = State::default();
        compat().save(&mut state);
        let mut w = Writer::default();
        w.u8(1);
        w.u16(2);
        w.u32(3);
        w.u64(4);
        w.bool(true);
        w.bytes(b"ring");
        state.insert("virtio.0", 7, w);
        state.encode()
    }

    #[test]
    fn reads_back_what_it_wrote() {
        let state = State::decode(&file()).expect("the file");
        assert_eq!(Compat::load(&state).expect("compat"), compat());
        let mut r = state.section("virtio.0", 7).expect("virtio.0");
        assert_eq!((r.u8(), r.u16(), r.u32(), r.u64()), (Ok(1), Ok(2), Ok(3), Ok(4)));
        assert_eq!((r.bool(), r.bytes()), (Ok(true), Ok(&b"ring"[..])));
        r.end().expect("all read");
        assert_eq!(state.encode(), file());
    }

    #[test]
    fn names_a_missing_section_and_another_version() {
        let state = State::decode(&file()).expect("the file");
        assert_eq!(state.section("gic", 1).err(), Some(Error::Missing("gic".into())));
        assert_eq!(state.section("virtio.0", 8).err(), Some(Error::Version { name: "virtio.0".into(), found: 7, read: 8 }));
    }

    #[test]
    fn refuses_a_file_cut_anywhere_or_followed_by_more() {
        let file = file();
        for len in 0..file.len() {
            assert!(State::decode(&file[..len]).is_err(), "cut at {len}");
        }
        let mut longer = file.clone();
        longer.push(0);
        assert_eq!(State::decode(&longer), Err(Error::Invalid("bytes after the end")));
    }

    #[test]
    fn a_changed_byte_never_panics() {
        let file = file();
        for at in 0..file.len() {
            for value in [0, 1, 0x7f, 0xff] {
                let mut changed = file.clone();
                changed[at] = value;
                if let Ok(state) = State::decode(&changed) {
                    let _ = Compat::load(&state);
                }
            }
        }
    }

    #[test]
    fn refuses_a_count_the_bytes_cannot_hold() {
        let mut w = Writer::default();
        w.u64(u64::MAX);
        let data = w.finish();
        assert_eq!(Reader::new(&data).count(8), Err(Error::Truncated));
        assert_eq!(Reader::new(&data).bytes(), Err(Error::Truncated));
    }

    #[test]
    fn says_every_difference() {
        let saved = compat();
        assert!(saved.differences(&compat()).is_empty());
        let mut here = compat();
        here.vcpus = 2;
        here.cpu.remove("leaf7.ebx");
        assert_eq!(
            saved.differences(&here),
            ["vCPUs: the snapshot has 4, this machine 2", "CPU leaf7.ebx: the snapshot has 0x5, this machine none"]
        );
    }
}
