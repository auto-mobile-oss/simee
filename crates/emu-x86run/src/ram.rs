//! Guest physical memory. Written by piece 4.

use crate::NotBuilt;

/// Guest physical memory as the TLB sees it: RAM, and host memory mapped since.
#[derive(Debug)]
pub struct Memory {
    _never: NotBuilt,
}

/// A page of guest memory's place in the host; only [`Memory`] makes one.
#[derive(Clone, Copy, Debug)]
pub struct HostPage {
    _never: NotBuilt,
}
