//! Exceptions and interrupts through the IDT. Written by piece 8.

use emu_x86cpu::{CpuState, Event};

use crate::{Env, Shutdown};

/// Delivers `event` through the IDT, turning faults on the way into the exceptions the manual names.
///
/// Not built yet: panics.
pub fn deliver<E: Env>(_: &mut CpuState, _: &mut E, event: Event) -> Result<(), Shutdown> {
    unimplemented!("delivery of {event:?}")
}
