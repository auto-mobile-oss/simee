//! Lets container root reach what lies under a directory only its owner may enter. A container
//! started by a user runs as another user, and a home directory lets no other user in on most
//! systems (Ubuntu makes them 0750). The helper's `become-root` is the user until it becomes the
//! namespace's root: before that it takes hold of each tree ([`take`]), and after it puts an empty
//! file system over the closed directory, in the container's own mount namespace, and the trees back
//! where they were ([`Trees::put_back`]). So every path stays what it was, nothing on the host
//! changes, and the rest of the home directory isn't there at all.

use std::path::{Path, PathBuf};

/// The outermost directory above `path` that users other than its owner and group can't pass.
pub fn closed_above(path: &Path) -> std::io::Result<Option<PathBuf>> {
    let mut above: Vec<&Path> = path.ancestors().skip(1).collect();
    above.reverse();
    for dir in above {
        let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(dir)?.permissions());
        if mode & 0o001 == 0 {
            return Ok(Some(dir.to_path_buf()));
        }
    }
    Ok(None)
}

/// The trees held by [`take`].
#[cfg(target_os = "linux")]
pub struct Trees {
    closed: Vec<PathBuf>,
    held: Vec<(PathBuf, bool, std::os::fd::OwnedFd)>,
}

/// Takes hold of each of `paths` that container root couldn't reach, as the user who can.
#[cfg(target_os = "linux")]
pub fn take(paths: &[String]) -> Result<Trees, String> {
    use rustix::mount::{OpenTreeFlags, open_tree};
    let mut trees = Trees { closed: vec![], held: vec![] };
    for path in paths.iter().map(Path::new) {
        let at = |e: std::io::Error| format!("reaching {}: {e}", path.display());
        let Some(closed) = closed_above(path).map_err(at)? else { continue };
        let dir = std::fs::metadata(path).map_err(at)?.is_dir();
        let flags = OpenTreeFlags::OPEN_TREE_CLONE | OpenTreeFlags::OPEN_TREE_CLOEXEC | OpenTreeFlags::AT_RECURSIVE;
        let fd = open_tree(rustix::fs::CWD, path, flags).map_err(|e| at(e.into()))?;
        trees.held.push((path.to_path_buf(), dir, fd));
        if !trees.closed.contains(&closed) {
            trees.closed.push(closed);
        }
    }
    // A tree inside another goes on after it.
    trees.held.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(trees)
}

#[cfg(target_os = "linux")]
impl Trees {
    /// Covers the closed directories and puts the trees back at their paths, as the namespace's root.
    pub fn put_back(self) -> Result<(), String> {
        use rustix::mount::{MountFlags, MoveMountFlags, mount, move_mount};
        for dir in &self.closed {
            mount("tmpfs", dir, "tmpfs", MountFlags::NOSUID | MountFlags::NODEV, c"mode=755")
                .map_err(|e| format!("covering {}: {e}", dir.display()))?;
        }
        for (path, dir, fd) in self.held {
            let at = |e: std::io::Error| format!("putting {} back: {e}", path.display());
            if dir {
                std::fs::create_dir_all(&path).map_err(at)?;
            } else {
                std::fs::create_dir_all(path.parent().unwrap_or(&path)).map_err(at)?;
                // Already there when it is inside a tree put back before it.
                if !path.exists() {
                    std::fs::write(&path, "").map_err(at)?;
                }
            }
            move_mount(&fd, "", rustix::fs::CWD, &path, MoveMountFlags::MOVE_MOUNT_F_EMPTY_PATH).map_err(|e| at(e.into()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_outermost_closed_directory_is_the_one_to_cover() {
        let tmp = crate::image::fixture::tmp("reach");
        // Where the temporary directory itself is closed (a Mac's is), that is the answer.
        let outside = closed_above(&tmp).expect("read");
        let inner = tmp.join("home/user/avd/simee");
        std::fs::create_dir_all(&inner).expect("mkdir");
        let chmod = |p: &str, mode| std::fs::set_permissions(tmp.join(p), std::fs::Permissions::from_mode(mode)).expect("chmod");
        for (home, avd, want) in [
            (0o755, 0o755, None),
            (0o750, 0o755, Some("home/user")),
            (0o755, 0o700, Some("home/user/avd")),
            (0o711, 0o755, None),
            (0o750, 0o700, Some("home/user")),
        ] {
            chmod("home/user/avd", 0o700);
            chmod("home/user/avd", avd);
            chmod("home/user", home);
            let want = outside.clone().or(want.map(|w| tmp.join(w)));
            assert_eq!(closed_above(&inner).expect("read"), want, "{home:o} {avd:o}");
        }
        if outside.is_none() {
            assert!(closed_above(&tmp.join("none/x")).is_err(), "a directory that isn't there");
        }
    }
}
