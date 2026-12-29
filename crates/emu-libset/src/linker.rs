//! What bionic's linker keeps (`bionic/linker/linker.cpp`, `linker_soinfo.cpp`): the libraries, what each needs, the
//! order in which they are linked and initialized, and the one lock all of that is under.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::{Answer, Bug, LibId, LoaderId, ThreadId};

/// Which file it is, whatever its name: `st_dev`, `st_ino` and the offset of a library inside an APK
/// (`find_loaded_library_by_inode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileId {
    pub dev: u64,
    pub ino: u64,
    pub offset: u64,
}

/// What a library's file says about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    pub file: FileId,
    /// `DT_SONAME`. A library without one is never found by name.
    pub soname: Option<String>,
    /// `DT_NEEDED`, in its order.
    pub needed: Vec<String>,
    /// `DF_1_GLOBAL`: its symbols come before every other library's.
    pub global: bool,
    /// `DT_SYMBOLIC`: it looks in itself first.
    pub symbolic: bool,
}

/// Where a library was mapped: the start and end of each segment. An address between two segments is nobody's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    pub segments: Vec<(u64, u64)>,
}

/// What the thread that opens a library has to do next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Find this file and read it, then call `read`.
    Read { name: String, needed_by: Option<LibId> },
    /// Map it, then call `mapped`.
    Map(LibId),
    /// Relocate it with the symbols of `scope`, then call `linked`.
    Link(LibId),
    /// Run its initializers, then call `initialized`. They may load libraries themselves.
    Init(LibId),
    /// It is open. The thread no longer has the linker's lock on its account.
    Open(LibId),
}

/// Why a library couldn't be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// There is no such file, or it is no library for this host.
    NotFound {
        name: String,
        needed_by: Option<String>,
    },
    NotMapped(String),
    /// A symbol is missing, say.
    NotLinked(String),
    /// `JNI_OnLoad` answered with a version that Android doesn't have, `JNI_ERR` for one.
    BadVersion(String),
    /// Another thread is opening a library: wait for it, or don't if it waits for this one.
    Busy(Answer),
    /// Not what this thread was asked to do: a mistake of the caller's. Nothing was changed.
    OutOfStep,
}

/// A load that ended. Nothing it brought is left here, and `unmap` is what the caller has to take away.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    pub why: Why,
    pub unmap: Vec<Placed>,
}

#[derive(Debug)]
struct Lib {
    /// Whose it is. `None` for one this process provides, which every loader sees.
    loader: Option<LoaderId>,
    /// The name it was opened by.
    name: String,
    facts: Facts,
    /// What it needs, in order. A name that is there twice is here twice.
    children: Vec<LibId>,
    placed: Option<Placed>,
    linked: bool,
    init_begun: bool,
}

#[derive(Debug)]
struct Task {
    name: String,
    needed_by: Option<LibId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Reading,
    /// The next of `order` to map, or to link.
    Mapping(usize),
    Linking(usize),
    Initializing,
}

/// One `dlopen`. A library's initializers may begin another inside it.
#[derive(Debug)]
struct Opening {
    loader: LoaderId,
    root: Option<LibId>,
    tasks: VecDeque<Task>,
    /// The libraries it brought, and then the order to link them in.
    order: Vec<LibId>,
    scope: Vec<LibId>,
    phase: Phase,
    /// The libraries whose initializers are under way, each with how many of its children were looked at.
    init: Vec<(LibId, usize)>,
}

#[derive(Debug, Default)]
pub struct Linker {
    libs: BTreeMap<LibId, Lib>,
    next: u32,
    /// `(start, end, whose)` of every segment of the linked libraries, sorted.
    areas: Vec<(u64, u64, LibId)>,
    /// How many were ever linked: `dlpi_adds`, by which an unwinder knows its cache is old.
    adds: u64,
    /// Who has the linker's lock (`g_dl_mutex` in `dlfcn.cpp`), from the start of a `dlopen` to the end of its
    /// initializers. It is recursive: the openings are one thread's, innermost last.
    holder: Option<ThreadId>,
    openings: Vec<Opening>,
    pub(crate) bug: Option<Bug>,
}

fn overlaps(areas: &[(u64, u64, LibId)], start: u64, end: u64) -> bool {
    let after = areas.partition_point(|a| a.1 <= start);
    areas.get(after).is_some_and(|a| a.0 < end)
}

impl Linker {
    pub(crate) fn has(&self, b: Bug) -> bool {
        self.bug == Some(b)
    }

    pub(crate) fn holder(&self) -> Option<ThreadId> {
        self.holder
    }

    /// Only [`Bug::OneLock`] has kept it.
    pub(crate) fn let_go(&mut self) {
        if self.has(Bug::OneLock) && self.openings.is_empty() {
            self.holder = None;
        }
    }

    /// A library this process stands in for (`libc.so`, `liblog.so`): found by name by every class loader, as the
    /// system's are through the links between namespaces, and with nothing to initialize.
    pub fn provide(&mut self, soname: &str) -> LibId {
        let id = LibId(self.next);
        self.next += 1;
        let facts = Facts {
            // No file has this number: `find_loaded_library_by_inode` doesn't compare zeros either.
            file: FileId { dev: 0, ino: 0, offset: 0 },
            soname: Some(soname.to_owned()),
            needed: Vec::new(),
            global: false,
            symbolic: false,
        };
        let lib = Lib { loader: None, name: soname.to_owned(), facts, children: Vec::new(), placed: None, linked: true, init_begun: true };
        self.libs.insert(id, lib);
        id
    }

    /// The caller has made sure that nobody else holds the lock.
    pub(crate) fn open(&mut self, thread: ThreadId, name: &str, loader: LoaderId) -> Result<Step, Failed> {
        // While files are read, mapped and linked no code of an app runs that could ask for another.
        if self.openings.last().is_some_and(|o| o.phase != Phase::Initializing) {
            return Err(Failed { why: Why::OutOfStep, unmap: Vec::new() });
        }
        self.holder = Some(thread);
        self.openings.push(Opening {
            loader,
            root: None,
            tasks: VecDeque::from([Task { name: name.to_owned(), needed_by: None }]),
            order: Vec::new(),
            scope: Vec::new(),
            phase: Phase::Reading,
            init: Vec::new(),
        });
        Ok(self.advance())
    }

    /// The file `Step::Read` asked for, or `None` when there is none to be used.
    pub(crate) fn read(&mut self, thread: ThreadId, facts: Option<Facts>) -> Result<Step, Failed> {
        let o = self.mine(thread, |p| p == Phase::Reading)?;
        let Some(task) = o.tasks.front() else { return Err(out_of_step()) };
        let (loader, name) = (o.loader, task.name.clone());
        let Some(facts) = facts else {
            let needed_by = task.needed_by.and_then(|l| self.libs.get(&l)).map(|l| l.name.clone());
            return Err(self.fail(Why::NotFound { name, needed_by }));
        };
        let same = |l: &&LibId| self.libs[l].loader == Some(loader) && self.libs[l].facts.file == facts.file;
        let there = if self.has(Bug::SecondCopy) { None } else { self.libs.keys().find(same).copied() };
        let id = there.unwrap_or_else(|| {
            let id = LibId(self.next);
            self.next += 1;
            let needed: Vec<Task> = facts.needed.iter().map(|n| Task { name: n.clone(), needed_by: Some(id) }).collect();
            let lib = Lib { loader: Some(loader), name, facts, children: Vec::new(), placed: None, linked: false, init_begun: false };
            self.libs.insert(id, lib);
            if let Some(o) = self.openings.last_mut() {
                o.order.push(id);
                o.tasks.extend(needed);
            }
            id
        });
        self.found(id);
        Ok(self.advance())
    }

    pub(crate) fn mapped(&mut self, thread: ThreadId, placed: Option<Placed>) -> Result<Step, Failed> {
        let o = self.mine(thread, |p| matches!(p, Phase::Mapping(_)))?;
        let Phase::Mapping(i) = o.phase else { return Err(out_of_step()) };
        let (id, before) = (o.order[i], o.order[..i].to_vec());
        let mut pending: Vec<_> = before.iter().filter_map(|l| self.libs[l].placed.as_ref()).flat_map(|p| &p.segments).copied().collect();
        // A segment that is empty, or where another already is, can't be what the caller mapped.
        let good = placed.filter(|p| {
            p.segments.iter().all(|&(start, end)| {
                let free = start < end && !overlaps(&self.areas, start, end) && !pending.iter().any(|&(s, e)| s < end && start < e);
                pending.push((start, end));
                free
            })
        });
        let Some(placed) = good else {
            let name = self.libs[&id].name.clone();
            return Err(self.fail(Why::NotMapped(name)));
        };
        if self.has(Bug::SeenEarly) {
            self.index(id, &placed);
        }
        if let Some(l) = self.libs.get_mut(&id) {
            l.placed = Some(placed);
        }
        if let Some(o) = self.openings.last_mut() {
            o.phase = Phase::Mapping(i + 1);
        }
        Ok(self.advance())
    }

    pub(crate) fn linked(&mut self, thread: ThreadId, worked: bool) -> Result<Step, Failed> {
        let o = self.mine(thread, |p| matches!(p, Phase::Linking(_)))?;
        let Phase::Linking(i) = o.phase else { return Err(out_of_step()) };
        let id = o.order[i];
        if !worked {
            let name = self.libs[&id].name.clone();
            return Err(self.fail(Why::NotLinked(name)));
        }
        if let Some(o) = self.openings.last_mut() {
            o.phase = Phase::Linking(i + 1);
        }
        Ok(self.advance())
    }

    pub(crate) fn initialized(&mut self, thread: ThreadId) -> Result<Step, Failed> {
        let o = self.mine(thread, |p| p == Phase::Initializing)?;
        let Some((id, _)) = o.init.pop() else { return Err(out_of_step()) };
        if self.has(Bug::MarkedLate)
            && let Some(l) = self.libs.get_mut(&id)
        {
            l.init_begun = true;
        }
        Ok(self.advance())
    }

    fn mine(&mut self, thread: ThreadId, phase: impl Fn(Phase) -> bool) -> Result<&mut Opening, Failed> {
        if self.holder != Some(thread) {
            return Err(out_of_step());
        }
        self.openings.last_mut().filter(|o| phase(o.phase)).ok_or_else(out_of_step)
    }

    /// The first task is this library.
    fn found(&mut self, id: LibId) {
        let Some(o) = self.openings.last_mut() else { return };
        match o.tasks.pop_front().and_then(|t| t.needed_by) {
            None => o.root = Some(id),
            Some(parent) => {
                if let Some(p) = self.libs.get_mut(&parent) {
                    p.children.push(id);
                }
            }
        }
    }

    /// What the innermost opening's thread does next.
    fn advance(&mut self) -> Step {
        loop {
            let Some(o) = self.openings.last() else { unreachable!("an opening is under way") };
            match o.phase {
                Phase::Reading => {
                    // A library and what it needs, breadth first (`find_libraries`, step 1).
                    if let Some(task) = o.tasks.front() {
                        match self.by_name(&task.name, o.loader) {
                            Some(id) => self.found(id),
                            None => return Step::Read { name: task.name.clone(), needed_by: task.needed_by },
                        }
                    } else {
                        self.phase(Phase::Mapping(0));
                    }
                }
                Phase::Mapping(i) => match o.order.get(i) {
                    Some(&id) => return Step::Map(id),
                    None => {
                        let Some(root) = o.root else { unreachable!("every task was found") };
                        let scope = self.scope_from(root, o.loader);
                        let new: BTreeSet<LibId> = o.order.iter().copied().collect();
                        // They are linked in the order they are looked through (`find_libraries`, step 6).
                        let tree = self.tree(root);
                        if let Some(o) = self.openings.last_mut() {
                            o.order = tree.into_iter().filter(|l| new.contains(l)).collect();
                            o.scope = scope;
                        }
                        self.phase(Phase::Linking(0));
                    }
                },
                Phase::Linking(i) => match o.order.get(i) {
                    Some(&id) => return Step::Link(id),
                    None => {
                        let (new, root) = (o.order.clone(), o.root);
                        for &id in &new {
                            let placed = self.libs.get_mut(&id).and_then(|l| {
                                l.linked = true;
                                l.placed.clone()
                            });
                            if let Some(p) = placed.filter(|_| !self.has(Bug::SeenEarly)) {
                                self.index(id, &p);
                            }
                            self.adds += 1;
                        }
                        self.phase(Phase::Initializing);
                        if let Some(root) = root {
                            self.begin_init(root);
                        }
                    }
                },
                Phase::Initializing => {
                    let Some(&(id, seen)) = o.init.last() else {
                        let root = o.root;
                        self.openings.pop();
                        if self.openings.is_empty() && !self.has(Bug::OneLock) {
                            self.holder = None;
                        }
                        let Some(root) = root else { unreachable!("every task was found") };
                        return Step::Open(root);
                    };
                    let parents_first = self.has(Bug::ParentsFirst);
                    match self.libs[&id].children.get(seen) {
                        Some(&child) if !parents_first => {
                            if let Some(top) = self.openings.last_mut().and_then(|o| o.init.last_mut()) {
                                top.1 += 1;
                            }
                            self.begin_init(child);
                        }
                        _ => {
                            if parents_first {
                                // The children go below it, to come after it.
                                let children = self.libs[&id].children.clone();
                                for child in children {
                                    if self.libs.get_mut(&child).is_some_and(|l| !std::mem::replace(&mut l.init_begun, true))
                                        && let Some(o) = self.openings.last_mut()
                                    {
                                        o.init.insert(0, (child, 0));
                                    }
                                }
                            }
                            return Step::Init(id);
                        }
                    }
                }
            }
        }
    }

    fn phase(&mut self, to: Phase) {
        if let Some(o) = self.openings.last_mut() {
            o.phase = to;
        }
    }

    /// `soinfo::call_constructors`: a library is marked before those it needs are initialized, and they before it.
    /// So in a cycle, and when an initializer opens a library that is under way, nothing is initialized twice, and
    /// one may run before a library it needs has finished.
    fn begin_init(&mut self, id: LibId) {
        let late = self.has(Bug::MarkedLate);
        let Some(l) = self.libs.get_mut(&id) else { return };
        if l.init_begun {
            return;
        }
        l.init_begun = !late;
        if let Some(o) = self.openings.last_mut().filter(|o| !late || !o.init.iter().any(|i| i.0 == id)) {
            o.init.push((id, 0));
        }
    }

    /// `find_loaded_library_by_soname`: a name with a slash is a path, and is found by its file alone. A loader's
    /// own libraries come before the system's.
    fn by_name(&self, name: &str, loader: LoaderId) -> Option<LibId> {
        if name.contains('/') {
            return None;
        }
        let find = |whose: Option<LoaderId>| {
            self.libs.iter().find(|(_, l)| l.loader == whose && l.facts.soname.as_deref() == Some(name)).map(|(&id, _)| id)
        };
        find(Some(loader)).or_else(|| find(None))
    }

    /// A library and all it needs, breadth first, each once (`walk_dependencies_tree`).
    fn tree(&self, root: LibId) -> Vec<LibId> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        let mut queue = VecDeque::from([root]);
        while let Some(id) = queue.pop_front() {
            if !seen.insert(id) {
                continue;
            }
            out.push(id);
            let Some(l) = self.libs.get(&id) else { continue };
            if self.has(Bug::DepthFirst) {
                for c in l.children.iter().rev() {
                    queue.push_front(*c);
                }
            } else {
                queue.extend(l.children.iter().copied());
            }
        }
        out
    }

    /// The global group and then the local one (`SymbolLookupList`): every library with `DF_1_GLOBAL` in the order
    /// they were loaded, then `root` and what it needs.
    fn scope_from(&self, root: LibId, loader: LoaderId) -> Vec<LibId> {
        let mut out: Vec<LibId> = self.libs.iter().filter(|(_, l)| l.loader == Some(loader) && l.facts.global).map(|(&id, _)| id).collect();
        let global: BTreeSet<LibId> = out.iter().copied().collect();
        out.extend(self.tree(root).into_iter().filter(|l| !global.contains(l)));
        out
    }

    /// Where the symbols of the library that is being linked are looked for, in order. The same for every library of
    /// one opening, and from the library that was asked for, not from the one that has the import.
    pub fn scope(&self, lib: LibId) -> impl Iterator<Item = LibId> + '_ {
        let own = self.libs.get(&lib).filter(|l| l.facts.symbolic).map(|_| lib);
        let group: &[LibId] = self.openings.last().filter(|o| matches!(o.phase, Phase::Linking(_))).map_or(&[], |o| &o.scope);
        own.into_iter().chain(group.iter().copied())
    }

    /// Where `dlsym` with this library's handle looks: in it and what it needs.
    pub fn handle_scope(&self, lib: LibId) -> Vec<LibId> {
        self.tree(lib)
    }

    fn index(&mut self, id: LibId, placed: &Placed) {
        self.areas.extend(placed.segments.iter().map(|&(s, e)| (s, e, id)));
        self.areas.sort_unstable();
    }

    /// Whose code or data is at this address (`find_containing_library`).
    pub fn owner(&self, address: u64) -> Option<LibId> {
        let after = self.areas.partition_point(|a| a.0 <= address);
        self.areas[..after].last().filter(|a| address < a.1).map(|a| a.2)
    }

    /// The linked libraries in the order they were loaded, as `dl_iterate_phdr` calls back. Not the provided ones.
    pub fn each(&self) -> impl Iterator<Item = (LibId, &str, &Placed)> {
        self.libs.iter().filter(|(_, l)| l.linked).filter_map(|(&id, l)| Some((id, l.name.as_str(), l.placed.as_ref()?)))
    }

    /// `dlpi_adds`.
    pub fn adds(&self) -> u64 {
        self.adds
    }

    /// What the library's file says.
    pub fn facts(&self, lib: LibId) -> Option<&Facts> {
        self.libs.get(&lib).map(|l| &l.facts)
    }

    /// A linked library of `loader`'s or the system's, by its name or by its file: for `RTLD_NOLOAD`, and to know a
    /// file before it is read again.
    pub fn loaded(&self, name: &str, file: Option<FileId>, loader: LoaderId) -> Option<LibId> {
        let by_file = || self.libs.iter().find(|(_, l)| l.loader == Some(loader) && Some(l.facts.file) == file).map(|(&id, _)| id);
        self.by_name(name, loader).or_else(by_file).filter(|l| self.libs[l].linked)
    }

    pub fn loader(&self, lib: LibId) -> Option<LoaderId> {
        self.libs.get(&lib)?.loader
    }

    /// Takes back all that the innermost opening brought. Nothing else can need any of it: no other opening ran
    /// while it was read, mapped and linked, and none of its code did.
    fn fail(&mut self, why: Why) -> Failed {
        let Some(o) = self.openings.pop() else { return out_of_step() };
        let unmap = o.order.iter().filter_map(|l| self.libs.get(l)?.placed.clone()).collect();
        if !self.has(Bug::HalfStays) {
            for id in &o.order {
                self.libs.remove(id);
            }
            self.areas.retain(|a| !o.order.contains(&a.2));
        }
        if self.openings.is_empty() {
            self.holder = None;
        }
        Failed { why, unmap }
    }
}

fn out_of_step() -> Failed {
    Failed { why: Why::OutOfStep, unmap: Vec::new() }
}
