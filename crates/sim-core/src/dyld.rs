//! A simulator launchd's `DYLD_INSERT_LIBRARIES`: one `:`-separated list that several features
//! share (the network shaper, the camera shim, the CarPlayApp shim, #1060).
//!
//! Each feature owns its own entries, which it recognizes by file name, and changes only those:
//! adding one keeps every other library where it is, and so does taking one out. Nothing replaces
//! the whole value.

/// The variable's name.
pub const VAR: &str = "DYLD_INSERT_LIBRARIES";

/// Which libraries of the list a feature owns, by file name: one fixed name (`libsimee-camera.dylib`),
/// or every build of one (`netshape-<hash>.dylib`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owned<'a> {
    /// Exactly this file name.
    Name(&'a str),
    /// A file name with this prefix and suffix.
    Build { prefix: &'a str, suffix: &'a str },
}

impl Owned<'_> {
    /// Whether `path` (one entry of the list) is one of these.
    pub fn owns(&self, path: &str) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        match *self {
            Owned::Name(n) => name == n,
            Owned::Build { prefix, suffix } => {
                name.len() > prefix.len() + suffix.len() && name.starts_with(prefix) && name.ends_with(suffix)
            }
        }
    }
}

/// The libraries of a `DYLD_INSERT_LIBRARIES` value, in order, without empty entries.
pub fn entries(value: &str) -> impl Iterator<Item = &str> {
    value.split(':').filter(|p| !p.is_empty())
}

/// `current` with `owned`'s libraries set to `path` (`None`: taken out). The others keep their
/// order. `path` takes the place of the first library `owned` names (so setting what is already
/// there changes nothing), or goes last when there is none; every other one of `owned` is dropped,
/// and so is a second copy of any library.
pub fn with(current: &str, owned: Owned<'_>, path: Option<&str>) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut placed = false;
    for entry in entries(current) {
        let entry = if owned.owns(entry) {
            match path {
                Some(p) if !placed => {
                    placed = true;
                    p
                }
                _ => continue,
            }
        } else {
            entry
        };
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    if let Some(p) = path.filter(|p| !placed && !out.contains(p)) {
        out.push(p);
    }
    out.join(":")
}

/// Whether `value` holds any of `owned`'s libraries.
pub fn holds(value: &str, owned: Owned<'_>) -> bool {
    entries(value).any(|e| owned.owns(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARPLAY: Owned = Owned::Name("libsimee-carplay.dylib");
    const CAMERA: Owned = Owned::Name("libsimee-camera.dylib");
    const SHAPER: Owned = Owned::Build { prefix: "netshape-", suffix: ".dylib" };
    const CP: &str = "/d/simee/carplay-1/libsimee-carplay.dylib";
    const CAM: &str = "/d/simee/camera-1/libsimee-camera.dylib";
    const NET: &str = "/cache/netshape-00ff.dylib";

    /// A launchd environment the three features edit in turn, as the device's would be.
    struct Launchd(String);

    impl Launchd {
        fn set(&mut self, owned: Owned<'_>, path: Option<&str>) -> &str {
            self.0 = with(&self.0, owned, path);
            &self.0
        }
    }

    #[test]
    fn adding_and_removing_one_keeps_the_others_in_order() {
        let mut env = Launchd(String::new());
        assert_eq!(env.set(CARPLAY, Some(CP)), CP);
        assert_eq!(env.set(SHAPER, Some(NET)), format!("{CP}:{NET}"));
        assert_eq!(env.set(CAMERA, Some(CAM)), format!("{CP}:{NET}:{CAM}"));
        // The shaper cleared: the shims stay, in their order.
        assert_eq!(env.set(SHAPER, None), format!("{CP}:{CAM}"));
        assert_eq!(env.set(SHAPER, Some(NET)), format!("{CP}:{CAM}:{NET}"));
        assert_eq!(env.set(CARPLAY, None), format!("{CAM}:{NET}"));
        assert_eq!(env.set(CAMERA, None), NET);
        assert_eq!(env.set(SHAPER, None), "");
        // Taking out what isn't there changes nothing.
        assert_eq!(env.set(CAMERA, None), "");
    }

    #[test]
    fn setting_what_is_there_changes_nothing_and_a_new_build_keeps_its_place() {
        let current = format!("{CP}:{NET}:{CAM}");
        for (owned, path) in [(CARPLAY, CP), (SHAPER, NET), (CAMERA, CAM)] {
            assert_eq!(with(&current, owned, Some(path)), current);
        }
        let rebuilt = "/cache/netshape-1234.dylib";
        assert_eq!(with(&current, SHAPER, Some(rebuilt)), format!("{CP}:{rebuilt}:{CAM}"));
        let restaged = "/d/simee/carplay-2/libsimee-carplay.dylib";
        assert_eq!(with(&current, CARPLAY, Some(restaged)), format!("{restaged}:{NET}:{CAM}"));
    }

    #[test]
    fn there_are_no_duplicates() {
        // Two builds of one feature, a library twice, empty entries: one of each is left.
        let messy = format!(":{NET}:{CAM}::/cache/netshape-0001.dylib:{CAM}:{NET}:");
        assert_eq!(with(&messy, SHAPER, Some(NET)), format!("{NET}:{CAM}"));
        assert_eq!(with(&messy, SHAPER, None), CAM);
        assert_eq!(with(&format!("{CP}:{CP}"), CARPLAY, Some(CP)), CP);
        assert_eq!(with(&format!("{CAM}:{CP}"), CARPLAY, Some(CAM)), CAM, "a path already there isn't added twice");
    }

    #[test]
    fn ownership_is_by_file_name() {
        assert!(CARPLAY.owns(CP) && !CARPLAY.owns("/a/x-libsimee-carplay.dylib") && !CARPLAY.owns(CAM));
        assert!(SHAPER.owns(NET) && SHAPER.owns("netshape-1.dylib"));
        assert!(!SHAPER.owns("/a/netshape-.dylib") && !SHAPER.owns("/a/netshape.dylib") && !SHAPER.owns("/a/my-netshape-1.dylib"));
        assert_eq!(with("/a/x-libsimee-carplay.dylib", CARPLAY, None), "/a/x-libsimee-carplay.dylib");
        assert!(holds(&format!("{CAM}:{NET}"), SHAPER) && !holds(CAM, SHAPER));
        assert_eq!(entries("::a::b:").collect::<Vec<_>>(), ["a", "b"]);
    }
}
