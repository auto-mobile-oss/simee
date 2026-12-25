//! Which vCPUs are in translated code, and how to wait until they aren't. Written by piece 6.

use std::marker::PhantomData;

/// Which vCPUs are in translated code.
///
/// Not built yet: there is no way to tell, so every method but [`Grace::new`] panics.
#[derive(Debug)]
pub struct Grace {
    _private: (),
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

    /// False when an exclusive step is waiting: call `leave` and `park`.
    pub fn enter(&self, _cpu: usize) -> bool {
        unimplemented!("grace")
    }

    pub fn leave(&self, _cpu: usize) {
        unimplemented!("grace")
    }

    /// A poll was taken.
    pub fn point(&self, _cpu: usize) {
        unimplemented!("grace")
    }

    /// Waits until the exclusive step is over.
    pub fn park(&self, _cpu: usize) {
        unimplemented!("grace")
    }

    /// Returns when every other vCPU has been outside, or polled, since the call. `poke` sets a vCPU's request word.
    /// `cpu` is the caller's, or `None` on a thread that isn't one.
    pub fn wait(&self, _cpu: Option<usize>, _poke: &dyn Fn(usize)) {
        unimplemented!("grace")
    }

    pub fn exclusive(&self, _cpu: Option<usize>, _poke: &dyn Fn(usize)) -> Exclusive<'_> {
        unimplemented!("grace")
    }
}
