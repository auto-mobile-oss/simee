//! The host side of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 1, 2, 4 and
//! 8): the memory that holds translated code, each vCPU's area, entering and leaving translated code,
//! and the host faults that are the guest's. x86-64 Linux only; it builds on every host.
//!
//! All of the translator's `unsafe` will be here, and `repo-rules.toml` lists the crate when there is some.
//!
//! Not built yet: these are the signatures the pieces of the design's section 9 fill in, so that they
//! can be written at once. [`CodeMemory::new`] and [`Area::new`] answer [`Error::Unavailable`], and no value of
//! this crate's types can exist, so nothing else here can be called.

mod area;
mod code;
mod enter;
mod fault;
mod link;
mod ram;
mod vector;

pub use area::{Area, Remote};
pub use code::CodeMemory;
pub use enter::Left;
pub use ram::{HostPage, Memory};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}: {1}")]
    Os(&'static str, std::io::Error),
}

/// What a type that can't exist yet is made of.
#[derive(Clone, Copy, Debug)]
enum NotBuilt {}

fn not_built<T>() -> Result<T, Error> {
    Err(Error::Unavailable("simee's own x86-64 CPU isn't built yet (#4827)".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_starts_and_it_says_so() {
        assert!(matches!(CodeMemory::new(1 << 20), Err(Error::Unavailable(_))));
        assert!(matches!(Area::new(), Err(Error::Unavailable(_))));
    }
}
