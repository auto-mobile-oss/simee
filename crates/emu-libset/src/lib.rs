//! What a loader of Android's native libraries keeps track of (#5573): which libraries are loaded, for which class
//! loader, in what order they are initialized, whose symbols each one sees, whose code an address is, and what a
//! thread still has to do when it ends. It maps nothing and calls nothing: it says what comes next, and its caller
//! does that and says how it went.
//!
//! [`Libraries`] is the whole of it, behind one lock of the caller's. The rules are Android's, read in AOSP's
//! `android16-release` branch and cited where each is kept: `art/runtime/jni/java_vm_ext.cc` for what
//! `System.loadLibrary` does, `bionic/linker/linker.cpp` and `linker_soinfo.cpp` below it, and
//! `bionic/libc/bionic/pthread_exit.cpp` for threads.
//!
//! A load, from the thread that wants it:
//!
//! 1. [`Libraries::request`]: whether there is anything to do.
//! 2. [`Libraries::open`], then a call for each [`Step`] it answers: read a file, map it, link it, run its
//!    initializers. A step that fails takes back everything the load brought ([`Failed`]).
//! 3. [`Libraries::opened`], and if it says so `JNI_OnLoad`, and then [`Libraries::finished`].
//!
//! No lock is held while `JNI_OnLoad` runs, as in Android: it may wait for a thread that loads another library. An
//! initializer may not. The linker's lock is held around it, in Android too, and that thread waits for it.
//!
//! Where this differs from Android:
//!
//! - Nothing is ever unloaded. Android unloads a library when its class loader is collected.
//! - Two threads that wait for each other are told so ([`Answer::Deadlock`]). Android leaves them there.
//! - A question about an address never waits, and sees a library once all of its load is linked. Android's waits for
//!   the linker's lock, and shows the loading thread itself what it has mapped so far.
//! - Symbol versions are not looked at (`check_symbol_version` in `linker_soinfo.cpp`).

mod linker;
mod registry;
#[cfg(test)]
mod speed;
#[cfg(test)]
mod tests;
mod threads;

pub use linker::{Facts, Failed, FileId, Linker, Placed, Step, Why};
pub use registry::{Answer, Asked, Libraries, OnLoad};
pub use threads::{Block, Destructor, Key, Keys, Thread, ThreadEnd};

/// This crate's files, by name in `src/`.
#[cfg(feature = "source")]
pub const SOURCES: [(&str, &str); 4] = [
    ("lib.rs", include_str!("lib.rs")),
    ("linker.rs", include_str!("linker.rs")),
    ("registry.rs", include_str!("registry.rs")),
    ("threads.rs", include_str!("threads.rs")),
];

/// A thread of the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThreadId(pub u64);

/// A Java class loader. Each has libraries of its own (`libnativeloader` makes a linker namespace for each).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LoaderId(pub u32);

/// A library, numbered in the order they were loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LibId(pub u32);

/// A mistake put into the code, for the Tear model to find. Only its `tear` feature can set one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bug {
    /// The class loader is that of the library loaded last, by any thread: what the C proof of #5573 does.
    OneCurrent,
    /// One lock for a whole load, held while `JNI_OnLoad` runs: what the C proof did next.
    OneLock,
    /// A file that is loaded is loaded again: the C proof too.
    SecondCopy,
    /// A library whose `JNI_OnLoad` runs in another thread counts as loaded.
    NoWait,
    /// A library's own `JNI_OnLoad` that loads it again waits for itself.
    WaitForSelf,
    /// The class loader isn't compared.
    AnyLoader,
    /// A `JNI_OnLoad` that failed is run again.
    OnLoadAgain,
    /// A failed load leaves its libraries.
    HalfStays,
    /// Addresses are answered as soon as a library is mapped.
    SeenEarly,
    /// A library is initialized before those it needs.
    ParentsFirst,
    /// Symbols are looked for depth first.
    DepthFirst,
    /// A library counts as initialized only when its initializers are done.
    MarkedLate,
    /// Android's thread block goes when the first round of keys does: the C proof too.
    BlockIsAKey,
    /// A key keeps its value while its destructor runs.
    ValueStays,
    /// Keys set by a destructor are left.
    OneRound,
}
