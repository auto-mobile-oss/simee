//! One library, from its file to its functions: a [`File`] is read, a [`Part`] is mapped, a [`Library`] may run.

use std::ffi::{CStr, CString};
use std::sync::Arc;

use emu_elfmath::{Layout, RelrWalk, Template, u64_at};

use crate::exports::{Block, Exports};
use crate::memory::{Area, Entry, Image, Thunks};
use crate::plan::{Headers, Place, Symbol, Tables, Target, refused, relocations, unpacked};
use crate::thread::{self, Variables};
use crate::{android, bionic};

type Load<T> = Result<T, String>;

/// A library's file, and what it says of itself and others.
#[derive(Debug)]
pub struct File {
    path: CString,
    bytes: Vec<u8>,
    headers: Headers,
    pub needed: Vec<String>,
    pub soname: Option<String>,
    pub global: bool,
    pub symbolic: bool,
}

/// A library in its place, with nothing in it relocated.
pub struct Part<'a> {
    file: &'a File,
    tables: Tables<'a>,
    image: Image<'a>,
    variables: Option<Template>,
    pub exports: Arc<Exports>,
    /// The start and end of each segment.
    pub segments: Vec<(u64, u64)>,
}

/// A library that is mapped, relocated and may run.
#[derive(Debug)]
pub struct Library {
    pub path: CString,
    pub name: CString,
    /// Where it is. Its code and what replaced some of it is here.
    #[cfg_attr(
        not(all(target_os = "macos", target_arch = "aarch64")),
        allow(dead_code, reason = "held so that the pages stay; the Mac's handler of signals reads it")
    )]
    pub image: Area,
    pub exports: Arc<Exports>,
    /// Its program headers, as in the file.
    pub headers: Box<[[u64; 7]]>,
    /// What each thread's copy of its thread-local variables is made from, until `thread` has it.
    pub variables: Option<Variables>,
    /// What stands in for each function the host doesn't have.
    _stubs: Option<Area>,
    /// What its thread-local variables' descriptors lead to.
    #[allow(clippy::vec_box, reason = "the descriptors hold their addresses")]
    _places: Vec<Box<[u64; 2]>>,
    /// The places in the strings of the functions the host doesn't have.
    missing: Vec<u32>,
    pub init: Vec<Entry>,
    pub on_load: Option<Entry>,
    /// The functions named as Java's native methods are, `Java_package_Class_method`.
    pub natives: Vec<(CString, Entry)>,
    pub needed: usize,
    pub relocations: usize,
    pub bound: usize,
    pub reads: usize,
}

/// Where a name is looked for.
#[derive(Clone, Debug)]
pub enum Source {
    /// What this loader has of Android's own libraries.
    System,
    Library(Arc<Exports>),
}

/// A function that a resolver chooses when the library is linked: the symbol of this library or of another.
#[derive(Clone, Copy)]
enum Chosen<'a> {
    Own(Symbol),
    Other(&'a Exports, Symbol),
}

/// What a symbol is, for a relocation.
#[derive(Clone, Copy)]
enum Bound<'a> {
    Address(u64),
    Chosen(Chosen<'a>),
}

/// What waits until the library's code can run.
enum Waiting<'a> {
    /// R_X86_64_IRELATIVE: the function at this place, whose answer is written.
    Resolver(u64),
    Symbol(Chosen<'a>),
}

/// A relocation that waits, with where it writes and its addend.
struct Late<'a> {
    at: u64,
    addend: u64,
    what: Waiting<'a>,
}

/// What a name was found to be.
enum Found<'a> {
    System(u64),
    Shared(&'a Exports, Symbol),
}

/// The first of `scope` that has it (`soinfo_do_lookup`).
fn look<'a>(scope: &'a [Source], name: &CStr) -> Option<Found<'a>> {
    scope.iter().find_map(|s| match s {
        Source::System => bionic::find(name).map(Found::System),
        Source::Library(e) => e.find(name).map(|s| Found::Shared(e, s)),
    })
}

/// The address `dlsym` answers: for a function chosen at load time, the one its resolver chooses and not the resolver. A
/// resolver that can't be called gives none.
pub fn address(scope: &[Source], name: &CStr) -> Option<u64> {
    match look(scope, name)? {
        Found::System(at) => Some(at),
        Found::Shared(_, s) if s.kind == 6 || (s.kind == 10 && !cfg!(target_arch = "x86_64")) => {
            bionic::unsupported("dlsym", "a symbol of kind", s.kind.into())
        }
        Found::Shared(e, s) if s.kind == 10 => e.resolver(s).ok().map(|r| Entry::kept(r).choose()),
        Found::Shared(e, s) => Some(e.base + s.value),
    }
}

impl File {
    pub fn read(path: &CStr, bytes: Vec<u8>) -> Load<File> {
        let headers = Headers::read(&bytes, crate::arch::MACHINE)?;
        let mut it = File { path: path.into(), bytes, headers, needed: Vec::new(), soname: None, global: false, symbolic: false };
        let tables = Tables::read(&it.bytes, &it.headers, it.layout()?)?;
        let text = |n: u32| tables.name(n).map(|s| s.to_string_lossy().into_owned());
        let needed: Option<Vec<String>> = tables.needed.iter().map(|&n| text(n)).collect();
        let (soname, global, symbolic) = (tables.soname.and_then(text), tables.global, tables.symbolic);
        (it.needed, it.soname, it.global, it.symbolic) = (needed.ok_or("a name is out of bounds")?, soname, global, symbolic);
        Ok(it)
    }

    fn layout(&self) -> Load<Layout<'_>> {
        let refused = "its segments can't be mapped: one is out of bounds or out of order, or two share one of this host's pages, or it is larger than 1 GB";
        Ok(Layout::new(&self.headers.segments, self.bytes.len() as u64).ok_or(refused)?)
    }

    /// Maps it. Its thread-local variables, if it has any, are block `slot` of each thread.
    pub fn map(&self, slot: usize) -> Load<Part<'_>> {
        let layout = self.layout()?;
        let tables = Tables::read(&self.bytes, &self.headers, layout)?;
        let variables = match self.headers.variables {
            None => None,
            Some(_) if slot >= thread::BLOCKS => return Err(format!("more than {} libraries have thread-local variables", thread::BLOCKS)),
            Some([at, filled, size, align]) => {
                Some(layout.template(at, filled, size, align).ok_or("its thread-local variables are out of bounds")?)
            }
        };
        let image = Image::new(layout, &self.bytes, &self.headers)?;
        let base = image.base();

        let block = variables.map(|t| Block { slot, size: t.size() });
        let exports = Arc::new(Exports::new(&tables, base, image.span(), block));
        // The headers' places are the image's.
        let start = base - self.headers.shift;
        for (at, size) in self.headers.code() {
            crate::bionic::signals::is_code(start + at, start + at + size);
        }
        let segments = self.headers.segments.iter().map(|s| (start + s.vaddr, start + s.vaddr + s.memsz)).collect();
        Ok(Part { file: self, tables, image, variables, exports, segments })
    }
}

impl Part<'_> {
    /// Relocates it with the symbols of `scope`. Nothing of it runs yet.
    pub fn link(self, scope: &[Source]) -> Load<Library> {
        let Part { file, tables, mut image, variables, exports, segments: _ } = self;
        let name = CString::new(file.path.to_bytes().rsplit(|&b| b == b'/').next().unwrap_or_default()).unwrap_or_default();
        let (missing, places) = (Vec::new(), Vec::new());
        let mut done = Relocating {
            tables: &tables,
            x86: file.headers.x86,
            name: &name,
            exports: &exports,
            scope,
            missing,
            places,
            bound: 0,
            relocations: 0,
            late: Vec::new(),
        };
        let stubs = done.relocate(&mut image)?;

        let reads = rewrite(&mut image, &name)?;
        // Every relocation that needs no code is written. From here the code can run, and what is written is data: the
        // functions that resolvers choose are called and written now, as the last of the relocations.
        image.execute()?;
        let stubs = stubs.map(Thunks::finish).transpose()?;
        exports.runs(|at| image.function(at).map(Entry::address));
        done.choose(&mut image)?;
        let (missing, places, bound, relocations) = (done.missing, done.places, done.bound, done.relocations);
        let (at, size) = tables.init;
        let init = if size == 0 { Vec::new() } else { image.words(at, size).ok_or("a table is out of bounds")? };
        let first = (tables.first != 0).then(|| image.function(tables.first));
        let init: Option<Vec<Entry>> = first.into_iter().chain(init.into_iter().map(|f| image.function_at(f))).collect();
        let init = init.ok_or("an initializer is not in its code")?;
        let mut on_load = None;
        let mut natives = Vec::new();
        for s in tables.symbols.each().filter(|s| s.place != Place::Absent) {
            if is(tables.strings, s.name, b"JNI_OnLoad\0") {
                on_load = Some(image.function(s.value).ok_or("JNI_OnLoad is not in its code")?);
            } else if is(tables.strings, s.name, b"Java_") {
                natives.extend(tables.name(s.name).map(CStr::to_owned).zip(image.function(s.value)));
            }
        }
        let variables = match variables {
            None => None,
            Some(t) => Some(
                Variables::new(image.first_values(t), t.size() as usize, t.align() as usize)
                    .ok_or("its thread-local variables are out of bounds")?,
            ),
        };
        let image = image.finish(&file.headers.relro)?;
        Ok(Library {
            image,
            _stubs: stubs,
            _places: places,
            path: file.path.clone(),
            name,
            exports,
            headers: file.headers.raw.clone().into(),
            variables,
            missing,
            init,
            on_load,
            natives,
            needed: file.needed.len(),
            relocations,
            bound,
            reads,
        })
    }
}

impl Library {
    /// The functions the host doesn't have. A library that calls one ends the process.
    pub fn missing(&self) -> impl Iterator<Item = &CStr> {
        self.missing.iter().map(|&n| self.exports.text(n))
    }
}

/// Whether the string at `n` is `name`, which has its end.
fn is(strings: &[u8], n: u32, name: &[u8]) -> bool {
    strings.get(n as usize..).is_some_and(|s| s.starts_with(name))
}

/// Replaces the instructions of an arm64 library that can't stay. Answers how many read the thread pointer.
#[cfg(target_arch = "aarch64")]
fn rewrite(image: &mut Image<'_>, name: &CStr) -> Load<usize> {
    image.replace(thread::key(), thread::slow(), || {
        android::stop(name, c"the instruction", c"msr TPIDR_EL0 (a write of the thread pointer)")
    })
}

/// Nothing of an x86-64 library's code is replaced: `Image::new` looked through it and refused what it may not do.
#[cfg(target_arch = "x86_64")]
fn rewrite(_image: &mut Image<'_>, _name: &CStr) -> Load<usize> {
    Ok(0)
}

struct Relocating<'a> {
    tables: &'a Tables<'a>,
    /// The library is an x86-64 one.
    x86: bool,
    name: &'a CStr,
    /// The library's own.
    exports: &'a Exports,
    scope: &'a [Source],
    missing: Vec<u32>,
    #[allow(clippy::vec_box, reason = "the descriptors hold their addresses")]
    places: Vec<Box<[u64; 2]>>,
    bound: usize,
    relocations: usize,
    /// Those that call a resolver, in the order of the tables.
    late: Vec<Late<'a>>,
}

impl<'a> Relocating<'a> {
    fn relocate(&mut self, image: &mut Image<'_>) -> Load<Option<Thunks>> {
        let mut walk = RelrWalk::start();
        for i in 0..self.tables.relr.len() as u64 / 8 {
            let word = u64_at(self.tables.relr, 8 * i).unwrap_or_default();
            if !walk.word(word) {
                let bitmap = i == 0 && word % 2 == 1;
                return Err(if bitmap { "its RELR relocations begin with a bitmap" } else { OUTSIDE }.into());
            }
            while let Some(at) = walk.address() {
                image.rebase(at)?;
            }
        }
        let symbols = self.tables.symbols;
        let absent = symbols.each().filter(|s| s.place == Place::Absent).count();
        let mut stubs = if absent == 0 { None } else { Some(Thunks::new(absent).ok_or("no memory")?) };
        // What each symbol was bound to, once it was looked for.
        let mut found: Vec<Option<Bound<'_>>> = vec![None; symbols.count as usize];
        // What only the second table names is only ever called.
        let read = unpacked(self.tables.packed, image.span() / 8, self.x86).map(|r| (r, false));
        let read = read.chain(relocations(self.tables.rela, self.x86).map(|r| (Ok(r), false)));
        for (r, called) in read.chain(relocations(self.tables.plt, self.x86).map(|r| (Ok(r), true))) {
            let r = r?;
            let value = match r.target {
                Target::Image => image.base(),
                // The symbol that stands for none.
                Target::Symbol(0) => 0,
                Target::Unknown(n) => return Err(refused(n, self.x86)),
                Target::Symbol(n) => {
                    let symbol = self.symbol(n)?;
                    let bound = match found[n as usize] {
                        Some(bound) => bound,
                        None => *found[n as usize].insert(self.value(image, symbol, called, stubs.as_mut())?),
                    };
                    match bound {
                        Bound::Address(at) => at,
                        Bound::Chosen(c) => {
                            self.late.push(Late { at: r.at, addend: r.addend, what: Waiting::Symbol(c) });
                            continue;
                        }
                    }
                }
                Target::Chosen => {
                    self.late.push(Late { at: r.at, addend: r.addend, what: Waiting::Resolver(r.addend) });
                    continue;
                }
                Target::Variable(n) => {
                    self.descriptor(image, r.at, n, r.addend)?;
                    continue;
                }
                // `__tls_get_addr`'s index: the module's number, and then the variable's place in its block.
                Target::Module(n) => {
                    let (slot, _) = self.variable(n, 0)?;
                    image.write(r.at, slot as u64 + 1)?;
                    self.relocations += 1;
                    continue;
                }
                Target::Offset(n) => {
                    image.write(r.at, self.variable(n, r.addend)?.1)?;
                    self.relocations += 1;
                    continue;
                }
            };
            image.write(r.at, value.wrapping_add(r.addend))?;
            self.relocations += 1;
        }
        Ok(stubs)
    }

    fn symbol(&self, n: u32) -> Load<Symbol> {
        let symbol = self.tables.symbols.get(n).filter(|s| (s.name as usize) < self.tables.strings.len());
        Ok(symbol.ok_or("a symbol is out of bounds")?)
    }

    fn look(&self, s: Symbol) -> Option<Found<'a>> {
        look(self.scope, self.tables.name(s.name).unwrap_or_default())
    }

    /// The address a symbol of this library stands for. By name even where it has the symbol itself: the first library
    /// of the scope that has one is everyone's.
    fn value(&mut self, image: &Image<'_>, s: Symbol, called: bool, stubs: Option<&mut Thunks>) -> Load<Bound<'a>> {
        if s.place == Place::Absolute {
            return Ok(Bound::Address(s.value));
        }
        let address = |at| Ok(Bound::Address(at));
        match if s.local { None } else { self.look(s) } {
            Some(Found::System(at)) => {
                self.bound += 1;
                address(at)
            }
            // A function chosen when the library is linked: x86-64's only.
            Some(Found::Shared(e, of)) if of.kind == 10 && self.x86 => Ok(Bound::Chosen(Chosen::Other(e, of))),
            // STT_TLS and STT_GNU_IFUNC mean something else.
            Some(Found::Shared(_, of)) if of.kind == 6 || of.kind == 10 => {
                Err(format!("symbol {}: its value or kind ({})", self.text(s), of.kind))
            }
            Some(Found::Shared(e, of)) => address(e.base + of.value),
            None if s.place == Place::Absent => self.import(s, called, stubs).map(Bound::Address),
            None if s.kind == 10 && self.x86 && s.value <= image.span() => Ok(Bound::Chosen(Chosen::Own(s))),
            None if s.value > image.span() || s.kind == 6 || s.kind == 10 => {
                Err(format!("symbol {}: its value or kind ({})", self.text(s), s.kind))
            }
            None => address(image.base() + s.value),
        }
    }

    /// Calls the resolvers of the relocations that waited, in their order, and writes what they answer. The library's code
    /// runs by now, and so does every other that its scope has linked.
    fn choose(&mut self, image: &mut Image<'_>) -> Load<()> {
        for Late { at, addend, what } in std::mem::take(&mut self.late) {
            let (value, addend) = match what {
                Waiting::Resolver(place) => {
                    let entry = image
                        .function(place)
                        .ok_or_else(|| format!("R_X86_64_IRELATIVE at {at:#x}: its resolver at {place:#x} is not in the library's code"))?;
                    (entry.choose(), 0)
                }
                Waiting::Symbol(c) => {
                    let (e, s) = match c {
                        Chosen::Own(s) => (self.exports, s),
                        Chosen::Other(e, s) => (e, s),
                    };
                    let entry = match c {
                        // Not exported, so not in its list: found by its place, as an IRELATIVE's.
                        Chosen::Own(_) if !s.shared => image.function(s.value).ok_or("it is not in the library's code"),
                        _ => e.resolver(s).map(Entry::kept),
                    };
                    let entry = entry
                        .map_err(|why| format!("relocation at {at:#x}, symbol {}: its resolver at {:#x}: {why}", self.text(s), s.value))?;
                    (entry.choose(), addend)
                }
            };
            image.write(at, value.wrapping_add(addend))?;
            self.relocations += 1;
        }
        Ok(())
    }

    /// What nothing in the scope has. A library that doesn't say it needs Android's own gets their functions all the
    /// same, where Android would refuse it.
    fn import(&mut self, s: Symbol, called: bool, stubs: Option<&mut Thunks>) -> Load<u64> {
        if let Some(function) = bionic::find(self.tables.name(s.name).unwrap_or_default()) {
            self.bound += 1;
            return Ok(function);
        }
        if s.weak {
            return Ok(0);
        }
        // Nothing can stop a read of data that isn't there, as it stops a call.
        if s.kind == 1 || s.kind == 6 {
            return Err(format!("it needs the C library's data {}, which the host doesn't have", self.text(s)));
        }
        if s.kind == 0 && !called {
            return Err(format!("it needs {}, which the host doesn't have, and doesn't say whether that is data", self.text(s)));
        }
        self.missing.push(s.name);
        // The name in the library's own copy of its strings, which lives as long as the stub.
        let code = android::stop(self.name, c"the C function", self.exports.text(s.name));
        stubs.and_then(|t| t.push(&code)).ok_or_else(|| "no room for what replaces its missing functions".into())
    }

    /// Where the thread-local variable of symbol `n` is: the number of its library's block, and its place in the block.
    fn variable(&self, n: u32, addend: u64) -> Load<(usize, u64)> {
        let none = |s: Option<Symbol>| {
            let name = s.map_or_else(|| "with no name".into(), |s| self.text(s));
            format!("the thread-local variable {name} isn't there")
        };
        let (of, value, s) = if n == 0 {
            (self.exports, 0, None)
        } else {
            let s = self.symbol(n)?;
            match if s.local { None } else { self.look(s) } {
                Some(Found::Shared(e, of)) if of.kind == 6 => (e, of.value, Some(s)),
                None if s.place == Place::Here && s.kind == 6 => (self.exports, s.value, Some(s)),
                _ => return Err(none(Some(s))),
            }
        };
        let at = value.wrapping_add(addend);
        let block = of.block.filter(|b| at <= b.size).ok_or_else(|| none(s))?;
        Ok((block.slot, at))
    }

    /// Writes the descriptor that arm64's code asks for a thread-local variable with: the code that answers, and the two
    /// words that lead to the variable's place.
    #[cfg(target_arch = "aarch64")]
    fn descriptor(&mut self, image: &mut Image<'_>, at: u64, n: u32, addend: u64) -> Load<()> {
        let (slot, place) = self.variable(n, addend)?;
        let place = Box::new([thread::slot(slot), place]);
        image.write(at, thread::variable_place())?;
        image.write(at.checked_add(8).ok_or(OUTSIDE)?, std::ptr::from_ref(&*place) as u64)?;
        self.places.push(place);
        self.relocations += 1;
        Ok(())
    }

    /// x86-64 has no descriptors: `Target::Variable` is never made for it.
    #[cfg(target_arch = "x86_64")]
    fn descriptor(&mut self, _image: &mut Image<'_>, _at: u64, _n: u32, _addend: u64) -> Load<()> {
        Err("a descriptor of a thread-local variable (an arm64 relocation)".into())
    }

    fn text(&self, s: Symbol) -> String {
        self.tables.name(s.name).unwrap_or_default().to_string_lossy().chars().take(100).collect()
    }
}

const OUTSIDE: &str = "a relocation is not in the library's data";

#[cfg(target_arch = "aarch64")]
const _: () = assert!(crate::thunk::EACH == 17 * 4);
