//! The kinds of host simee runs on, as `doctor`'s recommended settings and a project file's pins name them (#6174): an
//! operating system and a CPU. What a class decides by itself is here, so that every class is tested on any host.

use serde::{Serialize, Serializer};

/// An operating system and a CPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HostClass {
    LinuxX86_64,
    LinuxArm64,
    MacosArm64,
    MacosX86_64,
    WindowsX86_64,
    WindowsArm64,
}

impl HostClass {
    pub const ALL: [HostClass; 6] = [
        HostClass::LinuxX86_64,
        HostClass::LinuxArm64,
        HostClass::MacosArm64,
        HostClass::MacosX86_64,
        HostClass::WindowsX86_64,
        HostClass::WindowsArm64,
    ];

    /// The class this program was built for. Unix systems other than macOS count as Linux, as in [`sim_core::support::HostOs`].
    pub const HOST: HostClass = match (cfg!(target_os = "macos"), cfg!(windows), cfg!(target_arch = "aarch64")) {
        (true, _, true) => HostClass::MacosArm64,
        (true, _, false) => HostClass::MacosX86_64,
        (_, true, true) => HostClass::WindowsArm64,
        (_, true, false) => HostClass::WindowsX86_64,
        (_, _, true) => HostClass::LinuxArm64,
        (_, _, false) => HostClass::LinuxX86_64,
    };

    /// `linux-x86_64`, `macos-arm64`, ...
    pub const fn as_str(self) -> &'static str {
        match self {
            HostClass::LinuxX86_64 => "linux-x86_64",
            HostClass::LinuxArm64 => "linux-arm64",
            HostClass::MacosArm64 => "macos-arm64",
            HostClass::MacosX86_64 => "macos-x86_64",
            HostClass::WindowsX86_64 => "windows-x86_64",
            HostClass::WindowsArm64 => "windows-arm64",
        }
    }

    pub const fn is_linux(self) -> bool {
        matches!(self, HostClass::LinuxX86_64 | HostClass::LinuxArm64)
    }

    pub const fn is_macos(self) -> bool {
        matches!(self, HostClass::MacosArm64 | HostClass::MacosX86_64)
    }

    /// Whether `emu` is built to boot guests there (its `boots`).
    pub const fn boots_guests(self) -> bool {
        matches!(self, HostClass::LinuxX86_64 | HostClass::LinuxArm64 | HostClass::MacosArm64)
    }

    /// Whether simee's own renderer is the one to load there when nothing says: on Linux, whose lavapipe draws much faster there than
    /// Google's SwiftShader (#4160), on Apple silicon Macs, for its fixes (#2102), and on arm64 Windows, where Google publishes
    /// none. Google's prebuilt elsewhere (Intel Macs and x86_64 Windows; emu boots no guest there).
    pub const fn prefers_own_renderer(self) -> bool {
        matches!(self, HostClass::LinuxX86_64 | HostClass::LinuxArm64 | HostClass::MacosArm64 | HostClass::WindowsArm64)
    }

    /// The ABI of the system images its guests run.
    pub const fn guest_abi(self) -> &'static str {
        match self {
            HostClass::LinuxX86_64 | HostClass::MacosX86_64 | HostClass::WindowsX86_64 => "x86_64",
            _ => "arm64-v8a",
        }
    }
}

impl std::fmt::Display for HostClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for HostClass {
    type Err = String;

    fn from_str(s: &str) -> Result<HostClass, String> {
        HostClass::ALL
            .into_iter()
            .find(|c| c.as_str() == s)
            .ok_or_else(|| format!("unknown host class `{s}` (known: {})", HostClass::ALL.map(HostClass::as_str).join(", ")))
    }
}

impl Serialize for HostClass {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_class_has_one_name_and_an_unknown_one_lists_them() {
        for c in HostClass::ALL {
            assert_eq!(c.as_str().parse(), Ok(c));
        }
        let why = "linux".parse::<HostClass>().expect_err("no CPU");
        assert!(why.contains("`linux`") && why.contains("linux-x86_64") && why.contains("windows-arm64"), "{why}");
    }

    #[test]
    fn this_hosts_class_is_what_it_was_built_for() {
        let name = HostClass::HOST.as_str();
        assert_eq!(name.ends_with("arm64"), cfg!(target_arch = "aarch64"), "{name}");
        assert_eq!((HostClass::HOST.is_macos(), name.starts_with("windows")), (cfg!(target_os = "macos"), cfg!(windows)), "{name}");
    }
}
