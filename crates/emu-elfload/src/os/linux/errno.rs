//! Android's error numbers, from Linux's: the same, as both are the kernel's.

/// Android's number for one of this host's: the same, up to the last that Android has a word for.
pub fn androids(linux: i32) -> Option<i32> {
    (0..=133).contains(&linux).then_some(linux)
}
