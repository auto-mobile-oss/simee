//! Android's log on its way to the host without a terminal (#2720).
//!
//! The images' `goldfish-logcat` service runs `logcat -f /dev/hvc1`. That is a terminal: its driver writes the text before
//! each tab, each tab and each line end by itself, and waits for the host at each of those writes, so a stack trace costs up to
//! four stops a line. A plain virtio port takes a log entry whole, and every process may write to one (`qemu_device`).
//!
//! The port's device is `/dev/vport<device>p<port>`, where the kernel counts the devices. The images' SELinux policy lets
//! `qemu-props` publish the paths of the ports it knows and of no other, so the service here starts from the modem's, port 1:
//! with a `1` after it, it is the path of [`PORT`]. Where there is no such property the same `1` ends `/dev/hvc1`, the terminal.
//!
//! On a production image (Play Store, TV, Wear OS 36) init may not run `logcat`, so such an image gives the stock emulator no log (#5860). Its
//! policy does let init start a shell in the `shell` domain, and lets that run `logcat`, read the log and write to a port: what
//! `adb logcat` uses. The service there is that shell, with the user and groups the image gives the service. The policy stays as it is.
//!
//! The init script is rewritten in place and in memory, as [`crate::vendor_fix`] does: the longer path takes its room from the
//! script's comments. On a Play Store image, whose vendor partition keeps the script compressed, a new file takes its place. An image whose script or vendor partition is another keeps the terminal.

use std::path::Path;

use crate::vendor_fix::{Patch, Write, rewrite};

/// The port's number: the modem's (1), then a `1`.
pub const PORT: u32 = 11;

/// `EMU_GUEST_LOG=stock` leaves the log on its way through the terminal.
pub const ENV: &str = "EMU_GUEST_LOG";

const TERMINAL: &str = "service goldfish-logcat /system/bin/logcat -f /dev/hvc1 ";
const THROUGH_PORT: &str = "service goldfish-logcat /system/bin/logcat -f ${vendor.qemu.vport.modem:-/dev/hvc}1 ";

/// The service of a production image. init makes `$0` of `$$0`; `-f` keeps the shell from taking a filter such as `*:I` for file
/// names.
const THROUGH_SHELL: &str = r#"service goldfish-logcat /system/bin/sh -fc "exec logcat -f $$0 $$@" ${vendor.qemu.vport.modem:-/dev/hvc}1 "#;
const AS_SHELL: &str = "    seclabel u:r:shell:s0\n";

/// Whether a boot sends the log through the port, `var` being [`ENV`]'s value.
pub fn wanted(var: Option<&str>) -> Result<bool, String> {
    match var {
        None | Some("" | "port") => Ok(true),
        Some("stock") => Ok(false),
        Some(other) => Err(format!("{ENV} is `port` (the default) or `stock`, not `{other}`")),
    }
}

/// The writes over `system_img`, a `production` image or not, and what is `laid` over it already, that send the log through the port. Empty when the image has no such
/// service.
pub fn patch(system_img: &Path, laid: &[Write], production: bool) -> Result<Patch, String> {
    rewrite(system_img, laid, crate::RANCHU_RC, "the log goes through a port of its own", |rc| through_port(rc, production))
}

/// `rc`, a `production` image's or not, with the log service writing to the port, as long as it was. None when it has no such
/// service, or too few comments.
fn through_port(rc: &[u8], production: bool) -> Option<Vec<u8>> {
    let rc = std::str::from_utf8(rc).ok()?;
    let mut lines: Vec<String> = rc.split_inclusive('\n').map(str::to_owned).collect();
    let mut services = lines.iter_mut().filter(|l| l.starts_with(TERMINAL));
    let service = services.next()?;
    if services.next().is_some() {
        return None;
    }
    let old = service.len();
    service.replace_range(..TERMINAL.len(), if production { THROUGH_SHELL } else { THROUGH_PORT });
    if production {
        // The first of the service's options.
        if !service.ends_with('\n') {
            return None;
        }
        service.push_str(AS_SHELL);
    }
    let mut over = service.len() - old;
    for i in 0..lines.len() {
        // A line after one that ends in a backslash is part of it, whatever it starts with.
        let goes_on = |l: &str| l.trim_end_matches(['\n', '\r']).ends_with('\\');
        let text = lines[i].trim_end_matches(['\n', '\r']);
        if !text.trim_start().starts_with('#') || goes_on(text) || (i > 0 && goes_on(&lines[i - 1])) {
            continue;
        }
        // Whole characters, and never the `#` that makes it a comment.
        let hash = text.find('#')? + 1;
        let mut from = text.len() - over.min(text.len() - hash);
        while !text.is_char_boundary(from) {
            from += 1;
        }
        let end = text.len();
        over -= end - from;
        lines[i].replace_range(from..end, "");
        if over == 0 {
            return Some(lines.concat().into_bytes());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::vendor_image;
    use sim_core::hostfs::FileExt as _;

    /// The parts of API 36's script that matter here.
    const RC: &str = "on early-fs\n    start vold\n\n    # true if ram is <= 2G\n    setprop a b\n\n\
        # The qemu-props program is used to set various system\n# properties on boot.\nservice qemu-props /vendor/bin/qemu-props\n    user root\n\n\
        service goldfish-logcat /system/bin/logcat -f /dev/hvc1 ${ro.boot.logcat}\n    class main\n    user logd\n    group root logd\n";

    /// What init reads: the script without comments and empty lines.
    fn statements(rc: &[u8]) -> Vec<String> {
        let rc = std::str::from_utf8(rc).expect("text");
        rc.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_owned).collect()
    }

    #[test]
    fn the_service_writes_to_the_port_and_nothing_else_changes() {
        let new = through_port(RC.as_bytes(), false).expect("the service");
        assert_eq!(new.len(), RC.len(), "the file keeps its size");
        let mut want = statements(RC.as_bytes());
        let service = want.iter_mut().find(|l| l.starts_with("service goldfish")).expect("the service");
        *service = "service goldfish-logcat /system/bin/logcat -f ${vendor.qemu.vport.modem:-/dev/hvc}1 ${ro.boot.logcat}".into();
        assert_eq!(statements(&new), want);
        assert_eq!(through_port(&new, false), None, "once is enough");
    }

    /// #5860: init may start the shell but not `logcat`, and the shell gets the path and the filter as they are.
    #[test]
    fn a_production_images_service_is_a_shell_that_runs_logcat() {
        let new = through_port(RC.as_bytes(), true).expect("the service");
        assert_eq!(new.len(), RC.len(), "the file keeps its size");
        let mut want = statements(RC.as_bytes());
        let at = want.iter().position(|l| l.starts_with("service goldfish")).expect("the service");
        want[at] =
            r#"service goldfish-logcat /system/bin/sh -fc "exec logcat -f $$0 $$@" ${vendor.qemu.vport.modem:-/dev/hvc}1 ${ro.boot.logcat}"#
                .into();
        want.insert(at + 1, "seclabel u:r:shell:s0".into());
        assert_eq!(statements(&new), want);
        assert_eq!(through_port(&new, true), None, "once is enough");
        let last = RC.split("${ro.boot").next().expect("the service");
        assert_eq!(through_port(last.as_bytes(), true), None, "no line to put the option after");
    }

    /// The shell's part, run here with `echo` for `logcat`: the filters arrive one by one, and `*` stays `*`.
    #[cfg(unix)]
    #[test]
    fn the_shell_passes_the_path_and_the_filters_on() {
        let script = THROUGH_SHELL.split('"').nth(1).expect("the script").replace("$$", "$").replace("logcat", "echo");
        let run = |filter: &str| {
            let out = std::process::Command::new("/bin/sh").args(["-fc", &script, "/dev/vport7p11", filter]).current_dir("/").output();
            String::from_utf8(out.expect("a shell").stdout).expect("text")
        };
        assert_eq!(run("*:I"), "-f /dev/vport7p11 *:I\n");
        assert_eq!(run("Tag:V *:S"), "-f /dev/vport7p11 Tag:V *:S\n");
        assert_eq!(run("*"), "-f /dev/vport7p11 *\n");
    }

    /// What init makes of the path: the port's with the modem's property, the terminal without.
    #[test]
    fn the_path_is_the_ports_or_the_terminals() {
        let path = THROUGH_PORT.trim_end().rsplit(' ').next().expect("the path");
        let (property, rest) = path.strip_prefix("${").and_then(|p| p.split_once('}')).expect("a property");
        let (name, without) = property.split_once(":-").expect("a default");
        assert_eq!(name, "vendor.qemu.vport.modem");
        assert_eq!(format!("/dev/vport7p1{rest}"), format!("/dev/vport7p{PORT}"));
        assert_eq!(format!("{without}{rest}"), TERMINAL.trim_end().rsplit(' ').next().expect("the terminal"));
    }

    #[test]
    fn a_script_without_the_service_or_without_room_stays_as_it_is() {
        // API 30 and older: through a pipe of the emulator's own.
        assert_eq!(through_port(RC.replace("-f /dev/hvc1 ${ro.boot.logcat}", "-Q").as_bytes(), false), None);
        assert_eq!(through_port(format!("{RC}{RC}").as_bytes(), false), None, "two of them");
        assert_eq!(through_port(b"\xff\xfe", false), None, "not text");
        let bare = RC.lines().filter(|l| !l.trim().starts_with('#')).map(|l| format!("{l}\n")).collect::<String>();
        assert_eq!(through_port(bare.as_bytes(), false), None, "no comments");
        assert_eq!(through_port(format!("# a few\n{bare}").as_bytes(), false), None, "too few");
    }

    #[test]
    fn only_comments_give_room() {
        let service = "service goldfish-logcat /system/bin/logcat -f /dev/hvc1 x\n";
        // `#` here starts an argument of the line before, not a comment.
        let continued = format!("exec a \\\n  # {}\n{service}", "b".repeat(60));
        assert_eq!(through_port(continued.as_bytes(), false), None);
        let ends_in_backslash = format!("# {}\\\nsetprop a b\n{service}", "b".repeat(60));
        assert_eq!(through_port(ends_in_backslash.as_bytes(), false), None);
        // Characters of several bytes are cut between them.
        let wide = format!("# {}\n# {}\n{service}", "é".repeat(12), "b".repeat(60));
        let new = through_port(wide.as_bytes(), false).expect("room");
        assert_eq!(new.len(), wide.len());
        assert!(std::str::from_utf8(&new).is_ok());
    }

    #[test]
    fn an_images_script_is_rewritten_in_place() {
        let dir = std::env::temp_dir().join(format!("emu-avd-log-port-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        let img = vendor_image(&dir, crate::RANCHU_RC, RC.as_bytes());
        let before = std::fs::read(&img).expect("image");
        let p = patch(&img, &[], false).expect("patch");
        assert_eq!(p.fixed.len(), 1);
        assert_eq!(std::fs::read(&img).expect("image"), before, "the image itself is never written");
        let f = std::fs::File::options().read(true).write(true).open(&img).expect("open");
        for (off, b) in &p.writes {
            f.write_all_at(b, *off).expect("apply");
        }
        let text = crate::vendor_fix::vendor_text(&img, crate::RANCHU_RC).expect("the script");
        assert_eq!(text.as_bytes(), through_port(RC.as_bytes(), false).expect("the service"));
        assert!(patch(&img, &[], false).expect("again").is_empty());

        let other = dir.join("other");
        std::fs::create_dir_all(&other).expect("scratch");
        let other = vendor_image(&other, "/bin/hw/allocator", b"no script");
        assert_eq!(patch(&other, &[], false), Ok(Patch::default()));
        assert!(patch(&dir.join("none.img"), &[], false).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A Play Store image's vendor is EROFS, and the script is compressed there: a new file takes its place, with its label.
    #[test]
    fn a_play_store_images_script_is_replaced() {
        let dir = std::env::temp_dir().join(format!("emu-avd-log-port-erofs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        let img = crate::testing::vendor_image_erofs(&dir, crate::RANCHU_RC, RC.as_bytes(), false);
        let p = patch(&img, &[], true).expect("patch");
        assert_eq!(p.fixed.len(), 1);
        let f = std::fs::File::options().read(true).write(true).open(&img).expect("open");
        for (off, b) in &p.writes {
            let mut old = vec![0; b.len()];
            f.read_exact_at(&mut old, *off).expect("the old bytes");
            let unused = b.len() == 4096 && old.iter().all(|o| *o == 0);
            let changes = b.iter().zip(&old).all(|(new, old)| new != old);
            assert!(unused || changes, "in a block in use only bytes that change, so that another patch's stay");
            f.write_all_at(b, *off).expect("apply");
        }
        let text = crate::vendor_fix::vendor_text(&img, crate::RANCHU_RC).expect("the script");
        assert_eq!(text.as_bytes(), through_port(RC.as_bytes(), true).expect("the service"));
        assert!(patch(&img, &[], true).expect("again").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_terminal_is_kept_when_asked_for() {
        assert_eq!([None, Some(""), Some("port"), Some("stock")].map(wanted), [Ok(true), Ok(true), Ok(true), Ok(false)]);
        assert!(wanted(Some("no")).expect_err("a typo").contains(ENV));
    }
}
