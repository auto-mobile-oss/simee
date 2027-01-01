//! The same names where there is nothing to run the code on: a host that isn't arm64 Linux or
//! macOS. No value of these types is ever made.

use crate::Error;

pub(crate) struct Area(core::convert::Infallible);

impl Area {
    pub(crate) fn new() -> Result<Area, Error> {
        Err(Error::Unavailable)
    }

    pub(crate) fn get(&self, _offset: u32) -> u64 {
        match self.0 {}
    }

    pub(crate) fn set(&mut self, _offset: u32, _value: u64) {
        match self.0 {}
    }
}

pub(crate) struct Code(core::convert::Infallible);

impl Code {
    pub(crate) fn new(_bytes: usize) -> Result<Code, Error> {
        Err(Error::Unavailable)
    }

    pub(crate) unsafe fn put(&self, _at: usize, _code: &[u32]) {
        match self.0 {}
    }

    pub(crate) fn word(&self, _at: usize) -> u32 {
        match self.0 {}
    }

    pub(crate) unsafe fn patch(&self, _sites: &[(usize, u32)]) {
        match self.0 {}
    }

    pub(crate) fn synchronize() {}

    pub(crate) fn ticks() -> u64 {
        0
    }

    pub(crate) fn tick_hz() -> u64 {
        1
    }

    pub(crate) fn address(&self, _entry: usize) -> u64 {
        match self.0 {}
    }

    /// # Safety
    /// There is no value to call this on.
    pub(crate) unsafe fn run(&self, _entry: usize, _area: &mut Area) {
        match self.0 {}
    }
}
