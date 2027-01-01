//! Android's userspace in a container on the host's kernel (#210), for Linux hosts that have
//! binder: the third of emu's backends after KVM and before software mode (simee's own CPU).
//!
//! - [`probe`]: what the host kernel offers (binderfs, memfd, cgroups v2, user namespaces,
//!   overlayfs), each missing piece with the fix, over an injectable `/proc` and `/sys` view.
//! - [`select`]: which backend runs a guest, in the owner's order (KVM, container, software mode) with
//!   `-backend` to override. [`choose`] is the one function `apps/emu` calls.
//! - [`image`]: the official Redroid image, pinned by SHA-256, downloaded only on request.
//! - [`apex`]: the image's APEX packages, unpacked with it because a container can't mount them.
//! - [`cgroup`]: a control group of the container's own, from systemd.
//! - [`launch`]: the namespaces, mounts and `/init` arguments as data, and the runner.
//!
//! Safe Rust throughout: namespaces and mounts go through `unshare(1)` and `mount(8)`.
//!
//! Unix only (the host kernel is Linux; the logic builds and tests on macOS too); the crate is
//! empty on Windows.
#![cfg(unix)]

pub mod apex;
pub mod cgroup;
pub mod helper;
pub mod image;
pub mod launch;
pub mod net;
pub mod probe;
pub mod reach;
pub mod select;
pub mod tap;

pub use select::{Availability, Backend, Facts, Selection, choose};

use std::path::Path;
use std::process::{Command, Stdio};

/// What [`ensure_image`] needs to know.
#[derive(Debug, Clone)]
pub struct ImageRequest<'a> {
    /// The directory images live under.
    pub cache: &'a Path,
    /// The Android version (its major number).
    pub android: u32,
    /// The host architecture (`std::env::consts::ARCH`).
    pub arch: &'a str,
    pub fetch: image::Fetch,
    pub idmap: &'a launch::IdMap,
    /// Supervises the unpack so it dies with this process.
    pub helper: &'a launch::Helper,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Image(#[from] image::Error),
    #[error(transparent)]
    Launch(#[from] launch::Error),
    #[error("`{command}` failed ({status}){detail}")]
    Command { command: String, status: std::process::ExitStatus, detail: String },
    #[error("running `{command}`: {err} (is it installed?)")]
    Spawn { command: String, err: std::io::Error },
}

pub type Result<T> = std::result::Result<T, Error>;

fn run(argv: &[String]) -> Result<()> {
    let out = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .output()
        .map_err(|err| Error::Spawn { command: argv[0].clone(), err })?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let detail = if stderr.trim().is_empty() { String::new() } else { format!(": {}", stderr.trim()) };
    Err(Error::Command { command: argv.join(" "), status: out.status, detail })
}

/// The unpack's script for `/bin/sh` (each argument a command line): wait for the id maps, then `gunzip | tar`, then the APEX
/// packages in what it wrote. A pipeline's status is its last command's, so the script keeps gunzip's own: a helper that dies
/// between two of the layer's members leaves `tar` a clean end of input, and the rootfs would pass for unpacked. The status
/// travels through file descriptor 3 into the command substitution, which any POSIX shell runs (`pipefail` is not POSIX).
fn unpack_script(gunzip: &str, tar: &str, apexes: &str) -> String {
    format!(
        "set -eu\nread -r _go\nexec 4>&1\n\
         status=$( {{ {{ {gunzip} && echo 0 >&3 || echo \"$?\" >&3; }} | {tar} >&4; }} 3>&1 )\n\
         [ \"$status\" = 0 ] || {{ echo \"the layer's gunzip ended with status $status\" >&2; exit 1; }}\n\
         exec {apexes}\n"
    )
}

/// Makes sure the pinned image is unpacked under `req.cache` and returns where. A download
/// happens only when `req.fetch` allows it; what is on disk is verified against the pin before it
/// is unpacked, so a bad download or a swapped file stops here.
pub fn ensure_image(req: &ImageRequest) -> Result<image::Paths> {
    let (img, pin) =
        image::pinned(req.android, req.arch).ok_or_else(|| image::Error::NoPin { android: req.android, arch: req.arch.to_string() })?;
    ensure_pinned(img, pin, req, Some(req.helper))
}

/// [`ensure_image`] for a given pin.
fn ensure_pinned(img: &image::Pinned, pin: &image::ArchPin, req: &ImageRequest, helper: Option<&launch::Helper>) -> Result<image::Paths> {
    let paths = image::paths(req.cache, img, pin);
    let mut step = image::next_step(&paths, pin, req.fetch)?;
    // `SIMEE_IMAGE_TIMING=1`: what each part of preparing the image took, on stderr (docs/research/arm64-speed/container.md).
    let timing = std::env::var_os("SIMEE_IMAGE_TIMING").is_some();
    let mut lap = std::time::Instant::now();
    let mut took = |what: &str| {
        if timing {
            eprintln!("emu: image: {what} {:.2}s", lap.elapsed().as_secs_f64());
        }
        lap = std::time::Instant::now();
    };
    if step == image::Step::Pull {
        std::fs::create_dir_all(paths.layout.parent().unwrap_or(req.cache)).map_err(|e| image::Error::Io(paths.layout.clone(), e))?;
        run(&image::pull_command(img, pin, &paths.layout))?;
        took("pulled");
        step = image::Step::Unpack;
    }
    if step == image::Step::Unpack {
        let layer = image::verify_layout(&paths.layout, pin)?;
        took("verified");
        // Container root must be able to read the layer and run the helper (root-run: it is
        // another user).
        launch::check_searchable(req.idmap, &layer)?;
        launch::check_searchable(req.idmap, &req.helper.program)?;
        // A half-unpacked rootfs from a failed run is not a rootfs: start clean. Its files belong to
        // the container's ids, so a user removes them from inside the namespace; failing to is an
        // error, not something to skip.
        launch::remove_tree(req.idmap, helper, &paths.rootfs)?;
        launch::prepare_dir(req.idmap, &paths.rootfs)?;
        // Unpack inside the container's user namespace, so file owners land as the container sees
        // them (script: wait for the id maps, then tar, then the APEX packages in what it wrote).
        let words = |argv: Vec<String>| argv.iter().map(|a| launch::quote(a)).collect::<Vec<_>>().join(" ");
        let gunzip = words(req.helper.argv(&["gunzip".into(), layer.display().to_string()]));
        let tar = words(image::unpack_command(&paths.rootfs));
        let apexes = words(req.helper.argv(&["unpack-apexes".into(), paths.rootfs.display().to_string()]));
        let script = unpack_script(&gunzip, &tar, &apexes);
        let reach = [layer.as_path(), &paths.rootfs, &req.helper.program];
        took("prepared");
        let child = launch::spawn_isolated(req.idmap, &script, helper, &reach, Stdio::null(), Stdio::piped())?;
        let out = child.wait_with_output().map_err(|err| Error::Spawn { command: "unshare tar".into(), err })?;
        if !out.status.success() {
            launch::remove_tree(req.idmap, helper, &paths.rootfs)?;
            return Err(Error::Command {
                command: format!("unshare … tar into {}", paths.rootfs.display()),
                status: out.status,
                detail: format!(": {}", String::from_utf8_lossy(&out.stderr).trim()),
            });
        }
        took("unpacked (tar, then the APEX packages)");
        std::fs::write(&paths.unpacked, format!("{}\n", image::unpacked_marker(pin)))
            .map_err(|e| image::Error::Io(paths.unpacked.clone(), e))?;
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::image::fixture::{HELLO, HELLO_LAYOUT, copy_dir, hello_image};
    use super::*;

    /// Tests that reach no process never run it.
    static NO_HELPER: std::sync::LazyLock<launch::Helper> =
        std::sync::LazyLock::new(|| launch::Helper { program: "/nonexistent".into(), prefix: vec![] });

    fn root_map() -> launch::IdMap {
        launch::IdMap::Root { uid: launch::DEDICATED_RANGE, gid: launch::DEDICATED_RANGE }
    }

    fn cache(tag: &str) -> image::fixture::Tmp {
        image::fixture::tmp(tag)
    }

    fn request<'a>(cache: &'a Path, fetch: image::Fetch, idmap: &'a launch::IdMap) -> ImageRequest<'a> {
        ImageRequest { cache, android: 15, arch: "x86_64", fetch, idmap, helper: &NO_HELPER }
    }

    /// Runs [`unpack_script`] with stand-ins: `gunzip` writes two members' worth and exits with `code`, `tar` is `cat`.
    #[cfg(unix)]
    fn run_unpack(shell: &str, code: i32) -> (bool, String, String) {
        use std::io::Write as _;
        let gunzip = format!("sh -c 'printf member; exit {code}'");
        let script = unpack_script(&gunzip, "cat", "echo apexes");
        let mut child = Command::new(shell)
            .args(["-c", &script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("shell");
        child.stdin.take().expect("stdin").write_all(b"go\n").expect("go");
        let out = child.wait_with_output().expect("wait");
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
    }

    #[cfg(unix)]
    #[test]
    fn a_gunzip_that_dies_fails_the_unpack_whatever_tar_made_of_its_end_of_input() {
        for shell in ["/bin/sh", "/bin/dash", "/bin/bash"].into_iter().filter(|s| Path::new(s).exists()) {
            let (ok, out, _) = run_unpack(shell, 0);
            assert!(ok && out == "memberapexes\n", "{shell}: {out:?}");
            for code in [1, 3, 137] {
                let (ok, out, err) = run_unpack(shell, code);
                assert!(!ok && !out.contains("apexes"), "{shell} {code}: the APEX step must not run: {out:?}");
                assert!(err.contains(&format!("status {code}")), "{shell} {code}: {err:?}");
            }
        }
    }

    #[test]
    fn an_unpinned_version_or_architecture_is_refused() {
        let c = cache("lib-nopin");
        let map = root_map();
        for (android, arch) in [(16, "x86_64"), (15, "riscv64")] {
            let req = ImageRequest { android, arch, ..request(&c, image::Fetch::Allowed, &map) };
            assert!(matches!(ensure_image(&req), Err(Error::Image(image::Error::NoPin { .. }))));
        }
    }

    #[test]
    fn nothing_is_downloaded_unless_asked() {
        let c = cache("lib-denied");
        let map = root_map();
        let e = ensure_image(&request(&c, image::Fetch::Denied, &map)).expect_err("not on disk");
        assert!(e.to_string().contains("-container-pull"), "{e}");
        assert!(!c.join("redroid-15-x86_64").exists(), "refusing to download leaves nothing behind");
    }

    #[test]
    fn a_layout_that_isnt_the_pinned_image_is_refused_before_unpacking() {
        let c = cache("lib-wrong");
        let map = root_map();
        // A real layout of some other image, sitting where the pinned one belongs.
        let (img, pin) = image::pinned(15, "x86_64").expect("pin");
        let paths = image::paths(&c, img, pin);
        copy_dir(Path::new(HELLO_LAYOUT), &paths.layout);
        let e = ensure_image(&request(&c, image::Fetch::Denied, &map)).expect_err("wrong image");
        assert!(matches!(e, Error::Image(image::Error::Digest { .. })), "{e}");
        assert!(!paths.rootfs.exists() && !paths.unpacked.exists(), "nothing unpacked");
    }

    /// Unpacks a real layout through a real user namespace with `tar`. Needs `unshare` and `tar`;
    /// run with `SIMEE_E2E_CONTAINER=1`.
    #[test]
    fn real_host_unpacks_a_verified_layer_with_its_owners() {
        if std::env::var_os("SIMEE_E2E_CONTAINER").is_none() {
            eprintln!("skipped: set SIMEE_E2E_CONTAINER=1 to unpack through this host's user namespaces");
            return;
        }
        let c = cache("lib-unpack");
        let idmap = launch::IdMap::for_host(&probe::FsView, rustix::process::getegid().as_raw()).expect("an id mapping for this user");
        let (img, pin) = (hello_image(), HELLO);
        copy_dir(Path::new(HELLO_LAYOUT), &image::paths(&c, &img, &pin).layout);
        // The helper binary sits next to the test executable's `deps` directory. An unprivileged
        // user's container needs it to become the namespace's root.
        let program =
            std::env::current_exe().expect("test exe").parent().and_then(Path::parent).expect("target dir").join("simee-container-helper");
        assert!(program.is_file(), "{} isn't built: run `cargo test` for the whole package", program.display());
        let helper = launch::Helper { program, prefix: vec![] };
        let req = ImageRequest { helper: &helper, ..request(&c, image::Fetch::Denied, &idmap) };
        let helper = Some(&helper);
        let paths = ensure_pinned(&img, &pin, &req, helper).expect("unpacked");
        assert!(paths.rootfs.join("hello").is_file(), "the layer's one file");
        assert_eq!(std::fs::read_to_string(&paths.unpacked).expect("marker").trim(), image::unpacked_marker(&pin));
        assert_eq!(image::next_step(&paths, &pin, image::Fetch::Denied).expect("step"), image::Step::Ready);
        // Ready means no work: a second call changes nothing.
        let again = ensure_pinned(&img, &pin, &req, helper).expect("ready");
        assert_eq!(again, paths);

        // Files the container owns as other ids (id 1 is a subordinate id for a user) can't be
        // removed from outside the namespace by a user; `remove_tree` does it from inside, and a
        // re-unpack over such a tree starts clean instead of failing silently.
        let mk = format!(
            "set -eu\nread -r _go\nmkdir -p {0}/x\ntouch {0}/x/f\nchown -R 1:1 {0}/x\n",
            launch::quote(&paths.rootfs.display().to_string())
        );
        let out = launch::spawn_isolated(&idmap, &mk, helper, &[&paths.rootfs], Stdio::null(), Stdio::piped())
            .expect("spawn")
            .wait_with_output()
            .expect("wait");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        std::fs::remove_file(&paths.unpacked).expect("forget the marker");
        let again = ensure_pinned(&img, &pin, &req, helper).expect("re-unpacked over a tree with foreign owners");
        assert!(again.rootfs.join("hello").is_file() && !again.rootfs.join("x").exists(), "the stale tree is gone");
        launch::remove_tree(&idmap, helper, &again.rootfs).expect("removed from inside the namespace");
        assert!(!again.rootfs.exists());
    }
}
