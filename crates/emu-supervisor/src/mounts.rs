//! The mounts of Android's init and `apexd`, made in the container's mount namespace.

use std::fs;
use std::io::ErrorKind;

use rustix::mount::{MountFlags, UnmountFlags, mount, mount_bind, mount_remount, unmount};

use crate::caller::Caller;
use crate::errno::{Errno, Result};
use crate::{APEX_ROOT, loops};

const PLAIN: MountFlags = MountFlags::NOSUID.union(MountFlags::NODEV).union(MountFlags::NOEXEC);

/// Settings under `/proc/sys/net/core` that are the host's, which Android's BPF loader insists on
/// writing. The last one stands for `kernel/unprivileged_bpf_disabled`.
const CORE: [(&str, &str); 9] = [
    ("somaxconn", "4096\n"),
    ("bpf_jit_enable", "1\n"),
    ("bpf_jit_kallsyms", "1\n"),
    ("rmem_max", "212992\n"),
    ("wmem_max", "212992\n"),
    ("rmem_default", "212992\n"),
    ("wmem_default", "212992\n"),
    ("xfrm_acq_expires", "3600\n"),
    (UNPRIVILEGED_BPF, "0\n"),
];
const UNPRIVILEGED_BPF: &str = ".unprivileged_bpf_disabled";

/// `mount()` as the caller asked for it; `None` leaves it to the kernel.
pub fn on_mount(caller: &Caller, loops: &loops::Loops, args: &[u64; 6]) -> Result<Option<i64>> {
    let flags = args[3];
    let target = caller.string(args[1])?;
    let new = flags & (libc::MS_BIND | libc::MS_REMOUNT | libc::MS_MOVE) == 0;
    let kind = if new { caller.string(args[2])? } else { String::new() };
    match (kind.as_str(), target.as_str()) {
        // The launcher's stays: a second one would show what the first one hides, and isn't allowed.
        ("proc", "/proc") => {
            let ids = caller.last_gid();
            caller.in_mounts(move || stand_ins(ids))?;
        }
        ("sysfs", "/sys") => caller.in_mounts(sysfs)?,
        ("bpf", _) => caller.in_mounts(|| Ok(mount("bpf", target.as_str(), "tmpfs", PLAIN, Some(c"mode=1777"))?))?,
        _ => {
            // A change of a mount names its device too, and is the kernel's.
            let Some(slot) = loops::slot(&caller.string(args[0])?).filter(|_| new) else { return Ok(None) };
            let from = format!("{APEX_ROOT}{}", loops.file(slot)?);
            let keep = MountFlags::RDONLY | MountFlags::NODEV | MountFlags::NOEXEC | MountFlags::NOATIME;
            let keep = MountFlags::from_bits_truncate(flags as u32) & keep;
            caller
                .in_mounts(|| bind(&from, &target, keep))
                .inspect_err(|e| eprintln!("emu: container: {from} on {target}: errno {}", e.0))?;
        }
    }
    Ok(Some(0))
}

fn bind(from: &str, to: &str, flags: MountFlags) -> Result<()> {
    mount_bind(from, to)?;
    mount_remount(to, MountFlags::BIND | flags, c"").map_err(|e| {
        let _ = unmount(to, UnmountFlags::DETACH);
        Errno::from(e)
    })
}

/// init's own `/sys`, writable for its control groups, with the loop devices' settings.
fn sysfs() -> Result<()> {
    mount("sysfs", "/sys", "sysfs", MountFlags::empty(), None)?;
    mount("tmpfs", "/sys/block", "tmpfs", PLAIN, Some(c"mode=755"))?;
    for n in 0..loops::COUNT {
        let queue = format!("/sys/block/loop{n}/queue");
        fs::create_dir_all(&queue)?;
        for (name, value) in [("read_ahead_kb", "128\n"), ("scheduler", "none\n"), ("nr_requests", "128\n")] {
            fs::write(format!("{queue}/{name}"), value)?;
        }
    }
    Ok(())
}

/// What Android expects in `/dev` and `/proc/sys` and the container's kernel doesn't give it.
fn stand_ins(last_gid: Option<u64>) -> Result<()> {
    match fs::create_dir("/dev/block") {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
        _ => {}
    }
    fs::write(loops::CONTROL, "")?;
    for n in 0..loops::COUNT {
        fs::write(format!("/dev/block/loop{n}"), "")?;
    }
    // The container's network namespace has these to itself.
    mount_bind("/proc/sys/net", "/proc/sys/net")?;
    mount_remount("/proc/sys/net", MountFlags::BIND | PLAIN, c"")?;
    // Android asks for every group there is, and the kernel takes only those the container has.
    if let Some(last) = last_gid {
        let _ = fs::write("/proc/sys/net/ipv4/ping_group_range", format!("0 {last}\n"));
    }
    mount("tmpfs", "/proc/sys/net/core", "tmpfs", PLAIN, Some(c"mode=755"))?;
    for (name, value) in CORE {
        fs::write(format!("/proc/sys/net/core/{name}"), value)?;
    }
    Ok(mount_bind(format!("/proc/sys/net/core/{UNPRIVILEGED_BPF}"), "/proc/sys/kernel/unprivileged_bpf_disabled")?)
}
