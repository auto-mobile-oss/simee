//! [`super::native_el0`] on a host that has no stub: only arm64 Linux runs user code natively.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::Duration;

use emu_a64cpu::CpuState;
use emu_a64interp::Tlbi;
use emu_a64walk::stale::Stale;
use emu_hvf::GuestRam;

use super::native_options::Options;

#[cfg_attr(not(hv), allow(dead_code))]
pub(super) const fn available() -> bool {
    false
}

pub(super) fn counter() -> u64 {
    0
}

pub(super) fn counter_frequency() -> u64 {
    0
}

pub(super) fn kick(_pid: u32, _tid: i32) {}

pub(super) enum NativeRam {}

impl NativeRam {
    pub(super) fn new(_base: u64, _len: u64) -> anyhow::Result<(NativeRam, GuestRam)> {
        anyhow::bail!("native user code needs an arm64 Linux host")
    }
}

#[allow(dead_code)]
pub(super) enum Ran {
    Interpret(u64),
    Look,
}

pub(super) type Running = AtomicU64;

/// Ends no wait: there is none.
#[derive(Default)]
pub(super) struct Wake(());

impl Wake {
    pub(super) fn post(&self) {}
}

#[allow(dead_code)]
pub(super) struct Control<'a> {
    pub(super) running: &'a Running,
    pub(super) changed: &'a AtomicBool,
    pub(super) shot: &'a AtomicBool,
    pub(super) wake: &'a Wake,
}

pub(super) type Serve<'a> = dyn FnMut(&mut Native, &CpuState) + 'a;

pub(super) fn unpacked(_word: u64) -> Option<(u32, i32)> {
    None
}

/// Never made.
pub(super) enum Native {}

impl Native {
    pub(super) fn new(ram: Arc<NativeRam>, _mem: Arc<GuestRam>, _options: Options, _vcpus: usize) -> anyhow::Result<Native> {
        match *ram {}
    }

    pub(super) fn takes(_cpu: &CpuState) -> bool {
        false
    }

    pub(super) fn run(&mut self, _: &mut CpuState, _: &Control<'_>, _: impl Fn() -> Option<Duration>, _: &mut Serve<'_>) -> Ran {
        match *self {}
    }

    pub(super) fn settle(&mut self, _: &CpuState) {
        match *self {}
    }

    pub(super) fn invalidate(&mut self, _what: Tlbi, _broadcast: bool) {
        match *self {}
    }

    pub(super) fn note(&mut self, _new: &Stale) {
        match *self {}
    }

    pub(super) fn code_changed(&mut self, _: Option<u64>) {
        match *self {}
    }

    pub(super) fn forget(&mut self) {
        match *self {}
    }

    pub(super) fn invalidation_line(&self, _idx: usize) -> String {
        String::new()
    }

    pub(super) fn line(&self, _idx: usize) -> String {
        match *self {}
    }
}
