//! What ART keeps above the linker (`JavaVMExt::LoadNativeLibrary` and `SharedLibrary` in
//! `art/runtime/jni/java_vm_ext.cc`): the libraries `System.loadLibrary` was called for, by path, each with its class
//! loader and how its `JNI_OnLoad` went.

use std::collections::BTreeMap;

use crate::linker::{Facts, Failed, Linker, Placed, Step, Why};
use crate::{Bug, LibId, LoaderId, ThreadId};

/// What there is to do for a library that somebody wants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Open it.
    Open,
    /// It is loaded, or this thread is loading it: go on.
    Loaded,
    /// This thread has to finish first. Ask again when something has.
    Wait(ThreadId),
    /// This one would wait for itself, through others.
    Deadlock(ThreadId),
    /// Another class loader has it, and a library belongs to one ("already opened by ClassLoader ...").
    OtherLoader(LoaderId),
    /// Its `JNI_OnLoad` failed before ("JNI_OnLoad failed on a previous attempt"). It is never run again.
    FailedBefore,
}

/// What comes after a library is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OnLoad {
    /// Call its `JNI_OnLoad`, if it has one, and then `finished`.
    Run,
    /// Another load of the same path came first. Not `Answer::Open`.
    Not(Answer),
}

/// Who asks for a class by name (`GetClassLoader` in `art/runtime/jni/jni_internal.cc`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// A native method, of a class of this loader. This holds inside a `JNI_OnLoad` that called Java, too.
    By(LoaderId),
    /// `JNI_OnLoad`, or an initializer.
    WhileLoading,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// `JNI_OnLoad` runs in this thread.
    Pending(ThreadId),
    Failed,
    Loaded,
}

#[derive(Debug)]
struct Entry {
    loader: LoaderId,
    lib: LibId,
    state: State,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Waits {
    Linker,
    OnLoad(String),
}

/// The libraries of a process. One lock of the caller's goes round it, held for each call and never while code of a
/// library runs or while a thread waits.
#[derive(Debug, Default)]
pub struct Libraries {
    linker: Linker,
    /// By path, in the order of their names: the order ART looks through them for a native method.
    entries: BTreeMap<String, Entry>,
    waits: BTreeMap<ThreadId, Waits>,
    /// The class loader each thread's `JNI_OnLoad` runs for (`SetClassLoaderOverride`), innermost last.
    loading: BTreeMap<ThreadId, Vec<(String, LoaderId)>>,
    current: Option<LoaderId>,
}

impl Libraries {
    pub fn new() -> Self {
        Self::default()
    }

    /// The same with a mistake in it.
    #[cfg(any(test, feature = "tear"))]
    pub fn with(bug: Option<Bug>) -> Self {
        let mut it = Self::default();
        it.linker.bug = bug;
        it
    }

    /// The linker's part: scopes, addresses and the libraries this process provides.
    pub fn linker(&self) -> &Linker {
        &self.linker
    }

    pub fn provide(&mut self, soname: &str) -> LibId {
        self.linker.provide(soname)
    }

    /// `thread` wants the library at `path` for a class of `loader`. ART compares the path as it is spelled: two
    /// spellings of one file are two entries over one library of the linker's, and its `JNI_OnLoad` runs for each.
    pub fn request(&mut self, thread: ThreadId, path: &str, loader: LoaderId) -> Answer {
        self.waits.remove(&thread);
        let Some(e) = self.entries.get(path) else { return Answer::Open };
        if e.loader != loader && !self.linker.has(Bug::AnyLoader) {
            return Answer::OtherLoader(e.loader);
        }
        match e.state {
            State::Loaded if self.linker.has(Bug::SecondCopy) => {
                self.entries.remove(path);
                Answer::Open
            }
            State::Loaded => Answer::Loaded,
            State::Failed if self.linker.has(Bug::OnLoadAgain) => {
                self.entries.remove(path);
                Answer::Open
            }
            State::Failed => Answer::FailedBefore,
            State::Pending(_) if self.linker.has(Bug::NoWait) => Answer::Loaded,
            // `CheckOnLoadResult`: "Check this so we don't end up waiting for ourselves."
            State::Pending(t) if t == thread && !self.linker.has(Bug::WaitForSelf) => Answer::Loaded,
            State::Pending(t) => self.wait(thread, t, Waits::OnLoad(path.to_owned())),
        }
    }

    fn wait(&mut self, thread: ThreadId, holder: ThreadId, what: Waits) -> Answer {
        // Who the holder waits for, and so on. The chain has no cycle without this thread: each wait in it was
        // looked at like this one.
        let mut at = holder;
        loop {
            if at == thread {
                return Answer::Deadlock(holder);
            }
            let next = match self.waits.get(&at) {
                Some(Waits::Linker) => self.linker.holder(),
                Some(Waits::OnLoad(path)) => match self.entries.get(path).map(|e| e.state) {
                    Some(State::Pending(t)) => Some(t),
                    _ => None,
                },
                None => None,
            };
            match next {
                Some(t) => at = t,
                None => break,
            }
        }
        self.waits.insert(thread, what);
        Answer::Wait(holder)
    }

    /// `thread` no longer waits, without asking again.
    pub fn gave_up(&mut self, thread: ThreadId) {
        self.waits.remove(&thread);
    }

    /// After [`Answer::Open`]. [`Why::Busy`] means that another thread has the linker, and that nothing was begun:
    /// its answer is `Wait`, and then begin again with `request`, or `Deadlock`.
    pub fn open(&mut self, thread: ThreadId, path: &str, loader: LoaderId) -> Result<Step, Failed> {
        self.waits.remove(&thread);
        match self.linker.holder() {
            Some(t) if t != thread => Err(Failed { why: Why::Busy(self.wait(thread, t, Waits::Linker)), unmap: Vec::new() }),
            _ => self.linker.open(thread, path, loader),
        }
    }

    /// The file [`Step::Read`] asked for, or `None` when there is none that can be used.
    pub fn read(&mut self, thread: ThreadId, facts: Option<Facts>) -> Result<Step, Failed> {
        self.linker.read(thread, facts)
    }

    /// Where [`Step::Map`]'s library is now, or `None` when it couldn't be mapped.
    pub fn mapped(&mut self, thread: ThreadId, placed: Option<Placed>) -> Result<Step, Failed> {
        self.linker.mapped(thread, placed)
    }

    /// Whether [`Step::Link`]'s library was relocated.
    pub fn linked(&mut self, thread: ThreadId, worked: bool) -> Result<Step, Failed> {
        self.linker.linked(thread, worked)
    }

    /// The initializers of [`Step::Init`]'s library returned.
    pub fn initialized(&mut self, thread: ThreadId) -> Result<Step, Failed> {
        self.linker.initialized(thread)
    }

    /// [`Step::Open`] came: whether this thread runs `JNI_OnLoad`. Not when an initializer of the library loaded the
    /// same path meanwhile, or another thread did.
    pub fn opened(&mut self, thread: ThreadId, path: &str, loader: LoaderId, lib: LibId) -> OnLoad {
        match self.request(thread, path, loader) {
            Answer::Open => {
                self.entries.insert(path.to_owned(), Entry { loader, lib, state: State::Pending(thread) });
                self.loading.entry(thread).or_default().push((path.to_owned(), loader));
                self.current = Some(loader);
                OnLoad::Run
            }
            other => {
                self.linker.let_go();
                OnLoad::Not(other)
            }
        }
    }

    /// `JNI_OnLoad` answered this, or there is none. The library stays where it is even when it failed: "It's unwise
    /// to call dlclose() here", since it may have registered natives.
    pub fn finished(&mut self, thread: ThreadId, path: &str, version: Option<i32>) -> Result<(), Why> {
        let own = self.loading.get_mut(&thread).filter(|l| l.last().is_some_and(|(p, _)| p == path));
        let (Some(own), Some(e)) = (own, self.entries.get_mut(path)) else { return Err(Why::OutOfStep) };
        own.pop();
        self.linker.let_go();
        if own.is_empty() {
            self.loading.remove(&thread);
        }
        let good = version.is_none_or(version_is_good);
        e.state = if good { State::Loaded } else { State::Failed };
        if good { Ok(()) } else { Err(Why::BadVersion(path.to_owned())) }
    }

    /// The class loader `FindClass` asks. `None` is the boot class loader.
    ///
    /// Android goes by the Java method that is running, never by the address of the native code that calls. While an
    /// initializer runs, that is the loader of the `JNI_OnLoad` around it, if there is one, and not the library's.
    pub fn class_loader(&self, thread: ThreadId, asked: Asked) -> Option<LoaderId> {
        match asked {
            Asked::By(loader) => Some(loader),
            Asked::WhileLoading if self.linker.has(Bug::OneCurrent) => self.loading.get(&thread).and(self.current),
            Asked::WhileLoading => self.loading.get(&thread)?.last().map(|l| l.1),
        }
    }

    /// Where to look for the function of a native method that nothing registered, in ART's order: every library its
    /// class loader's classes loaded, those whose `JNI_OnLoad` is running or failed among them.
    pub fn for_natives(&self, loader: LoaderId) -> impl Iterator<Item = LibId> + '_ {
        self.entries.values().filter(move |e| e.loader == loader).map(|e| e.lib)
    }
}

/// `IsBadJniVersion`: 1.2, 1.4 and 1.6. Not 1.1, and not those a desktop Java has since.
fn version_is_good(version: i32) -> bool {
    matches!(version, 0x0001_0002 | 0x0001_0004 | 0x0001_0006)
}
