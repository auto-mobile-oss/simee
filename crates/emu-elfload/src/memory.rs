//! The image of a library, and pages of code written at run time.
//!
//! The one place where a number of the file becomes an address that is written, protected or given out to be called.
//! Each such step first gets a value from the image's own [`Layout`], and uses nothing but that value: `emu-elfmath`'s
//! proofs say what each one can be. What remains to be trusted here is in the `SAFETY` comments: that an [`Area`] is as
//! large as it says, and that the value is used as its type says.

#[cfg(target_arch = "aarch64")]
use emu_elfmath::Function;
use emu_elfmath::{Fill, Item, Layout, PAGE, Pages, Room, SegmentKind, Slot, Template};
#[cfg(target_arch = "aarch64")]
use emu_elfmath::{Foreign, Site, Words, branch, foreign};
#[cfg(target_arch = "x86_64")]
use emu_elfmath::{Segment, mapped_entry};

use crate::plan::{Headers, bytes};
use crate::sys;
use crate::thunk::{EACH, Unit};

/// Pages of this process that nobody else knows, given back when it is dropped.
#[derive(Debug)]
pub struct Area {
    at: *mut u8,
    size: usize,
}

impl Area {
    /// `size` bytes, whole pages, zero, to be written.
    fn new(size: usize) -> Option<Area> {
        if size == 0 || !size.is_multiple_of(PAGE as usize) {
            return None;
        }
        #[cfg(not(test))]
        let at = sys::map(size, sys::READ | sys::WRITE)?;
        #[cfg(test)]
        let at = crate::tests::guard::map(size)?;
        Some(Area { at, size })
    }

    /// Changes what the `size` bytes at `from` may be used for.
    fn protect(&self, from: usize, size: usize, protection: std::ffi::c_int) -> Result<(), String> {
        assert!(from <= self.size && size <= self.size - from, "pages of another area");
        // SAFETY: inside this area, which only this value and code that was given its addresses know. Nothing in Rust
        // holds a reference into it: `room` and `words` borrow it for as long as theirs live.
        let done = unsafe { sys::mprotect(self.at.add(from).cast(), size, protection) };
        if done != 0 {
            return Err("mprotect failed".into());
        }
        if protection & sys::EXECUTE != 0 {
            // SAFETY: the same bytes, mapped and readable.
            unsafe { sys::sys_icache_invalidate(self.at.add(from).cast(), size) };
        }
        Ok(())
    }

    /// Gives `pages` the use their segment has.
    fn give(&self, pages: Pages) -> Result<(), String> {
        let use_for = match pages.kind() {
            SegmentKind::Constant => sys::READ,
            SegmentKind::Variable => sys::READ | sys::WRITE,
            SegmentKind::Code => sys::READ | sys::EXECUTE,
        };
        self.protect(pages.start() as usize, pages.size() as usize, use_for)
    }

    /// The units of code (words, or bytes) from `from` on.
    fn words(&mut self, from: usize) -> &mut [Unit] {
        assert!(from <= self.size && from.is_multiple_of(size_of::<Unit>()), "words of another area");
        // SAFETY: inside this area, aligned as pages are, initialized as new pages are, and borrowed with the area.
        // Only an `Image` or `Thunks` that can still be written has one, so no protection was changed yet.
        unsafe { std::slice::from_raw_parts_mut(self.at.add(from).cast(), (self.size - from) / size_of::<Unit>()) }
    }

    pub fn address(&self) -> u64 {
        self.at as u64
    }
}

impl Drop for Area {
    fn drop(&mut self) {
        #[cfg(test)]
        crate::tests::guard::unmap(self.at, self.size);
        #[cfg(not(test))]
        // SAFETY: this area's own pages. It is dropped only while nothing has its addresses: before a library's code
        // ran, or after a resolver that ran in a library that is refused, which keeps none, and never after, as a loaded
        // library is leaked.
        unsafe {
            sys::munmap(self.at.cast(), self.size);
        }
    }
}

/// An address in a library's segment of code: something that can be called, if the library is right about what is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry(usize);

impl Entry {
    pub fn address(self) -> usize {
        self.0
    }

    /// The entry at an address that `Image::function` answered with one: what `Exports::runs` kept of a resolver.
    pub fn kept(address: usize) -> Entry {
        Entry(address)
    }

    /// Calls it as the resolver of a function chosen at load time, which takes nothing (x86-64's: bionic's
    /// `__bionic_call_ifunc_resolver`), and answers what it answers.
    #[cfg(target_arch = "x86_64")]
    pub fn choose(self) -> u64 {
        // SAFETY: an address in a segment of code of a library whose pages can run (`Image::function` found it there,
        // after `Image::execute`), called as bionic calls a resolver on x86-64: no arguments, the answer in `rax`.
        unsafe { std::mem::transmute::<usize, extern "C" fn() -> u64>(self.0)() }
    }

    /// No relocation of arm64 asks for one, and `dlsym` of such a symbol ends the process before it gets here.
    #[cfg(target_arch = "aarch64")]
    pub fn choose(self) -> u64 {
        crate::bionic::unsupported("a function chosen at load time", "on", self.0 as i64)
    }
}

/// A library's image while it is written.
pub struct Image<'a> {
    area: Area,
    layout: Layout<'a>,
    /// How far the library is moved up in it ([`Headers::shift`]).
    shift: u64,
    room: Room,
    /// The instructions that can't stay.
    #[cfg(target_arch = "aarch64")]
    sites: Vec<(Site, Foreign)>,
    /// The segments of the file, which say which bytes may be called: an x86-64 instruction starts at any byte.
    #[cfg(target_arch = "x86_64")]
    segments: Vec<Segment>,
}

#[cfg(target_arch = "aarch64")]
/// The instructions that can't stay, in the code of `file`: in its sections of code, as constants may lie beside them
/// in the same segment, and one of those can look like an instruction. Without section headers, in all the file has of
/// each segment that runs.
fn sites(layout: Layout<'_>, file: &[u8], headers: &Headers) -> Result<Vec<(Site, Foreign)>, String> {
    let whole: Option<Vec<Words>> = headers.code().map(|(at, size)| layout.words(at, size)).collect();
    let whole = whole.ok_or("its code is misaligned")?;
    let sections: Vec<Words> = headers.sections.iter().filter_map(|&(at, size)| layout.words(at, size)).collect();
    let mut found = Vec::new();
    for words in if sections.is_empty() { whole } else { sections } {
        for (n, word) in bytes(file, words.part()).as_chunks::<4>().0.iter().enumerate() {
            let Some(what) = foreign(u32::from_le_bytes([word[0], word[1], word[2], word[3]])) else { continue };
            found.extend(words.site(n as u64).map(|site| (site, what)));
        }
    }
    Ok(found)
}

impl<'a> Image<'a> {
    /// The segments' bytes of `file`, the one `layout` and `headers` are for, and room behind them for what replaces
    /// its instructions.
    pub fn new(layout: Layout<'a>, file: &[u8], headers: &Headers) -> Result<Image<'a>, String> {
        #[cfg(target_arch = "aarch64")]
        let sites = sites(layout, file, headers)?;
        #[cfg(target_arch = "aarch64")]
        let (count, first) = (sites.len(), sites.iter().map(|(site, _)| site.at()).min().unwrap_or(0));
        // Nothing of an x86-64 library's code is replaced, but what it may read of the thread pointer is looked at.
        #[cfg(target_arch = "x86_64")]
        let (count, first) = (0, 0);
        #[cfg(target_arch = "x86_64")]
        crate::arch::x86_64::thread_pointer::check(layout, file, headers)?;
        let far = || format!("its code is too far from what replaces {count} instructions");
        let room = layout.room(first, count as u64, EACH as u64).ok_or_else(far)?;
        let area = Area::new((layout.span() + room.size()) as usize).ok_or("no memory")?;
        let mut image = Image {
            area,
            layout,
            shift: headers.shift,
            room,
            #[cfg(target_arch = "aarch64")]
            sites,
            #[cfg(target_arch = "x86_64")]
            segments: headers.segments.clone(),
        };
        let mut i = 0;
        while let Some(fill) = layout.fill(i) {
            image.fill(fill, bytes(file, fill.part()));
            i += 1;
        }
        Ok(image)
    }

    fn fill(&mut self, fill: Fill, from: &[u8]) {
        // SAFETY: `from` is as long as `fill` says, and `fill` came from this image's layout, by which that many bytes
        // at `to` are inside the image (`fill_spec`). The file's bytes are elsewhere.
        unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), self.area.at.add(fill.to() as usize), from.len()) }
    }

    /// The address of the library's place 0.
    pub fn base(&self) -> u64 {
        self.area.address() + self.shift
    }

    /// How far it goes from there.
    pub fn span(&self) -> u64 {
        self.layout.span().saturating_sub(self.shift)
    }

    /// The place in the image of the library's place `at`. A sum that is too large is in no segment.
    fn place(&self, at: u64) -> u64 {
        at.saturating_add(self.shift)
    }

    fn slot(&mut self, slot: Slot) -> &mut u64 {
        // SAFETY: a slot of this image's layout is 8 aligned bytes inside it (`slot_spec`), initialized as new pages are.
        unsafe { &mut *self.area.at.add(slot.at() as usize).cast() }
    }

    /// Writes `value` for a relocation at `at`. None may write but in the library's data (`slot_spec`): its code was
    /// looked through already.
    pub fn write(&mut self, at: u64, value: u64) -> Result<(), String> {
        let slot = self.layout.slot(self.place(at)).ok_or_else(outside)?;
        *self.slot(slot) = value;
        Ok(())
    }

    /// Adds the image's address to the word at `at`.
    pub fn rebase(&mut self, at: u64) -> Result<(), String> {
        let (slot, base) = (self.layout.slot(self.place(at)).ok_or_else(outside)?, self.base());
        let word = self.slot(slot);
        *word = word.wrapping_add(base);
        Ok(())
    }

    /// The words of eight bytes in the `size` bytes at `at`, but for those that are 0 or -1.
    pub fn words(&self, at: u64, size: u64) -> Option<Vec<u64>> {
        let array = self.layout.array(self.place(at), size)?;
        Some((0..array.count()).filter_map(|n| array.item(n)).map(|i| self.read(i)).filter(|&w| w.wrapping_add(1) > 1).collect())
    }

    /// What every thread's copy of the thread-local variables starts with, relocated.
    pub fn first_values(&self, t: Template) -> Box<[u8]> {
        let size = t.part().size() as usize;
        // SAFETY: a template of this image's layout has that many bytes of the file at `at`, inside the image
        // (`template_spec`); they are initialized, and nothing writes them while `self` is borrowed.
        unsafe { std::slice::from_raw_parts(self.area.at.add(t.at() as usize), size) }.into()
    }

    fn read(&self, item: Item) -> u64 {
        // SAFETY: an item of an array of this image's layout is 8 aligned bytes inside it (`array_spec`, `item_spec`).
        unsafe { self.area.at.add(item.at() as usize).cast::<u64>().read() }
    }

    #[cfg(target_arch = "aarch64")]
    fn entry(&self, function: Function) -> Entry {
        Entry(self.area.at as usize + function.at() as usize)
    }

    /// The function at `at` in the image, if that is code.
    pub fn function(&self, at: u64) -> Option<Entry> {
        #[cfg(target_arch = "aarch64")]
        return self.layout.function(self.place(at)).map(|f| self.entry(f));
        // An x86-64 function starts at any byte of the code that the file has.
        #[cfg(target_arch = "x86_64")]
        return emu_elfmath::entry(&self.segments, self.place(at)).map(|e| Entry(self.area.at as usize + e.at() as usize));
    }

    /// The function at an address of this process, if that is this image's code.
    pub fn function_at(&self, address: u64) -> Option<Entry> {
        #[cfg(target_arch = "aarch64")]
        return self.layout.mapped(self.area.address(), address).map(|f| self.entry(f));
        #[cfg(target_arch = "x86_64")]
        return mapped_entry(&self.segments, self.area.address(), address).map(|e| Entry(self.area.at as usize + e.at() as usize));
    }

    /// Replaces the instructions that can't stay, each with a jump to code of its own. `stop` gives the code that ends
    /// the process and names what was called. Answers how many read the thread pointer.
    #[cfg(target_arch = "aarch64")]
    pub fn replace(&mut self, key: u64, slow: u64, stop: impl Fn() -> Vec<u32>) -> Result<usize, String> {
        let sites = std::mem::take(&mut self.sites);
        let (base, room) = (self.area.address(), self.room.at());
        for (i, &(site, what)) in sites.iter().enumerate() {
            let place = i * EACH / 4;
            let (from, to) = (base + site.at(), base + room + 4 * place as u64);
            let code = match what {
                Foreign::Read(n) => crate::thunk::read(n, key, slow, to, from),
                Foreign::Caches(n) => crate::thunk::caches(n, to, from),
                Foreign::Call => crate::thunk::kernel(crate::bionic::kernel::entry as *const () as u64, to, from),
                Foreign::Write => Some(stop()),
            };
            let (Some(code), Some(jump)) = (code, branch(from, to)) else { return Err("a branch doesn't reach".into()) };
            self.area.words(room as usize)[place..place + code.len()].copy_from_slice(&code);
            self.instruction(site, jump);
        }
        Ok(sites.iter().filter(|s| matches!(s.1, Foreign::Read(_))).count())
    }

    #[cfg(target_arch = "aarch64")]
    fn instruction(&mut self, site: Site, word: u32) {
        // SAFETY: a site of words of this image's layout is 4 aligned bytes inside it (`words_spec`, `site_spec`).
        unsafe { self.area.at.add(site.at() as usize).cast::<u32>().write(word) }
    }

    /// Gives each page the use its segment has, so that the code can run and the data can still be written. What is in no
    /// segment can't be touched.
    pub fn execute(&mut self) -> Result<(), String> {
        let Image { area, layout, room, .. } = self;
        area.protect(0, area.size, sys::NONE)?;
        let set = |pages: Pages| area.give(pages);
        // Constants first: those beside code are on a page that has to run.
        for last in [false, true] {
            let mut i = 0;
            while let Some(pages) = layout.pages(i) {
                if last != (pages.kind() == SegmentKind::Constant) {
                    set(pages)?;
                }
                i += 1;
            }
        }
        if room.size() > 0 {
            area.protect(room.at() as usize, room.size() as usize, sys::READ | sys::EXECUTE)?;
        }
        Ok(())
    }

    /// Takes the right to write back where `relro` says so, and gives out the pages. No page is both written and run, at
    /// any time: `execute` already made each what its segment is.
    pub fn finish(self, relro: &[(u64, u64)]) -> Result<Area, String> {
        let Image { area, layout, .. } = self;
        for &(at, size) in relro {
            layout.sealed(at, size).map_or(Ok(()), |pages| area.give(pages))?;
        }
        Ok(area)
    }
}

fn outside() -> String {
    "a relocation is not in the library's data".into()
}

/// Pieces of code, one after the other, while they are written.
#[derive(Debug)]
pub struct Thunks {
    area: Area,
    used: usize,
}

impl Thunks {
    /// Room for `count` pieces.
    pub fn new(count: usize) -> Option<Thunks> {
        let size = count.checked_mul(EACH)?.checked_next_multiple_of(PAGE as usize)?;
        Some(Thunks { area: Area::new(size)?, used: 0 })
    }

    /// Room for these pieces, whatever their sizes.
    pub fn for_all(pieces: &[Vec<Unit>]) -> Option<Thunks> {
        let words = pieces.iter().try_fold(0usize, |n, p| n.checked_add(p.len()))?;
        Thunks::new(words.div_ceil(EACH / size_of::<Unit>()).max(1))
    }

    /// Where `code` is now, or `None` when there is no more room.
    pub fn push(&mut self, code: &[Unit]) -> Option<u64> {
        let at = self.used;
        self.area.words(0).get_mut(at..at + code.len())?.copy_from_slice(code);
        self.used += code.len();
        Some(self.area.address() + (size_of::<Unit>() * at) as u64)
    }

    /// From here on it can be run, and no longer written.
    pub fn finish(self) -> Result<Area, String> {
        self.area.protect(0, self.area.size, sys::READ | sys::EXECUTE)?;
        Ok(self.area)
    }
}
