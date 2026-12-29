//! The pages around what a test maps, which nobody may touch, and how many areas this thread has.

use std::cell::Cell;

use crate::sys;
const PAGE: usize = 16384;
thread_local!(pub static AREAS: Cell<isize> = const { Cell::new(0) });

pub fn map(size: usize) -> Option<*mut u8> {
    let all = sys::map(size + 2 * PAGE, sys::NONE)?;
    AREAS.set(AREAS.get() + 1);
    // SAFETY: inside the pages that were just made.
    unsafe {
        let at = all.add(PAGE);
        assert_eq!(sys::mprotect(at.cast(), size, sys::READ | sys::WRITE), 0);
        Some(at)
    }
}

pub fn unmap(at: *mut u8, size: usize) {
    AREAS.set(AREAS.get() - 1);
    // SAFETY: `at` is one `map` answered for this size.
    assert_eq!(unsafe { sys::munmap(at.sub(PAGE).cast(), size + 2 * PAGE) }, 0);
}
