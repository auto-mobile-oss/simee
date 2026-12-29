//! What depends on the host's operating system: macOS is the one built so far. A module here declares its system's
//! calls and says how its error numbers map to Android's, and nothing else in the crate names a system call.

pub mod macos;
