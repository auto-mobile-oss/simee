//! Which vCPUs are in translated code, and how to wait until they aren't. Written by piece 6.

use std::marker::PhantomData;

/// Which vCPUs are in translated code.
///
/// Not built yet: there is no way to tell, so every method but [`Grace::new`] panics.
#[derive(Debug)]
pub struct Grace {
    _private: (),
}

/// A vCPU in translated code, until it is dropped.
#[derive(Debug)]
pub struct Inside<'a> {
    _grace: PhantomData<&'a Grace>,
}

/// The vCPUs that were in translated code when it was made, and haven't polled or left since.
#[derive(Debug)]
#[must_use = "nothing has waited yet"]
pub struct Waiting<'a> {
    _grace: PhantomData<&'a Grace>,
}

/// Keeps every other vCPU out of translated code until it is dropped.
#[derive(Debug)]
pub struct Exclusive<'a> {
    _grace: PhantomData<&'a Grace>,
}

impl Grace {
    pub fn new(_cpus: usize) -> Grace {
        Grace { _private: () }
    }

    /// `None` while an exclusive step waits or runs: [`Grace::park`], then try again.
    ///
    /// Once inside, the vCPU looks at its request word before it runs anything. Whoever takes bits out of
    /// that word says [`Inside::point`], or leaves, after it took them.
    pub fn enter(&self, _cpu: usize) -> Option<Inside<'_>> {
        unimplemented!("grace")
    }

    /// Waits until the exclusive step is over.
    pub fn park(&self, _cpu: usize) {
        unimplemented!("grace")
    }

    /// Notes who is in translated code now. `cpu` is the caller's, which is outside, or `None` on a thread that
    /// isn't a vCPU's.
    pub fn start(&self, _cpu: Option<usize>) -> Waiting<'_> {
        unimplemented!("grace")
    }

    /// Returns when every other vCPU has been outside, or polled, since the call. `poke` sets a vCPU's request word.
    pub fn wait(&self, cpu: Option<usize>, poke: &dyn Fn(usize)) {
        self.start(cpu).wait(poke);
    }

    /// Returns when every other vCPU is outside, and stays there.
    pub fn exclusive(&self, _cpu: Option<usize>, _poke: &dyn Fn(usize)) -> Exclusive<'_> {
        unimplemented!("grace")
    }
}

impl Inside<'_> {
    /// A poll was taken. Blocks found before it may be gone.
    pub fn point(&self) {
        unimplemented!("grace")
    }
}

impl Waiting<'_> {
    /// Whether every one of them has polled or left. Doesn't wait.
    pub fn done(&mut self) -> bool {
        unimplemented!("grace")
    }

    pub fn wait(self, _poke: &dyn Fn(usize)) {
        unimplemented!("grace")
    }
}
