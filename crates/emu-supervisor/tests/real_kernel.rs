#![cfg(target_os = "linux")]
#![allow(unsafe_code)]
//! The supervisor against the real kernel, without Android: this program again, as root of a user
//! namespace of its own, makes the calls Android makes. It needs `unshare` and a kernel that lets
//! this user have user namespaces, and returns at once unless `SIMEE_E2E_CONTAINER=1`.

use std::ffi::{CString, c_long, c_void};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::Command;

use rustix::mount::{MountFlags, UnmountFlags, mount, mount_bind_recursive, unmount};

const ROLE: &str = "SIMEE_SUPERVISOR_TEST";

fn role(name: &str) -> bool {
    std::env::var(ROLE).is_ok_and(|r| r == name)
}

fn this_test_as(command: &mut Command, role: &str, test: &str) {
    command.args([test, "--exact", "--nocapture", "--test-threads=1"]).env(ROLE, role);
}

#[test]
fn android_gets_its_answers_from_a_real_kernel() {
    if std::env::var_os("SIMEE_E2E_CONTAINER").is_none() || std::env::var_os(ROLE).is_some() {
        return;
    }
    let mut c = Command::new("unshare");
    c.args(["--user", "--map-root-user", "--mount", "--net", "--"]).arg(std::env::current_exe().expect("this program"));
    this_test_as(&mut c, "launcher", "launcher");
    let out = c.output().expect("unshare");
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && text.contains("EVERY ANSWER CHECKED"), "{text}");
}

/// Starts the supervisor, then becomes the program whose calls it answers, as the helper does.
#[test]
fn launcher() {
    if !role("launcher") {
        return;
    }
    let args = ["supervisor", "--exact", "--nocapture", "--test-threads=1"].map(String::from);
    let (name, socket) = simee_emu_supervisor::start(&args).expect("a supervisor");
    let mut c = Command::new("/proc/self/exe");
    this_test_as(&mut c, "container", "container");
    panic!("{}", c.env(name, socket).exec());
}

#[test]
fn supervisor() {
    // Started by `launcher`, whose role it inherits.
    if role("launcher") {
        simee_emu_supervisor::supervise().expect("answered to the end");
    }
}

fn ok(what: &str, rc: c_long) -> c_long {
    assert!(rc >= 0, "{what}: {}", io::Error::last_os_error());
    rc
}

fn errno(rc: c_long) -> i32 {
    assert!(rc < 0, "it should have failed");
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// `bpf()` with the 32-bit words given at their offsets.
fn bpf(command: c_long, words: &[(usize, u64)]) -> c_long {
    let mut attr = [0u64; 16];
    for (at, value) in words {
        assert_eq!(at % 4, 0);
        let shift = at % 8 * 8;
        attr[at / 8] |= value << shift;
    }
    // SAFETY: `attr` is 128 bytes, and the pointers in it name live buffers of the lengths the maps have.
    unsafe { libc::syscall(libc::SYS_bpf, command, attr.as_mut_ptr(), 128) }
}

fn at<T>(value: &T) -> u64 {
    (&raw const *value).cast::<c_void>() as u64
}

fn loop_ioctl(file: &fs::File, request: u32, arg: u64) -> c_long {
    // SAFETY: `arg` is a number, or the address of a live buffer as long as the request's structure.
    unsafe { libc::ioctl(file.as_raw_fd(), request as _, arg) }.into()
}

#[test]
fn container() {
    if !role("container") {
        return;
    }
    // A root of its own that it may write to, and the old one gone, as after the launcher's pivot.
    let none = MountFlags::empty();
    let new = std::env::temp_dir();
    mount("tmpfs", &new, "tmpfs", none, None).expect("a root");
    for dir in ["proc", "sys"] {
        fs::create_dir(new.join(dir)).expect("mkdir");
        mount_bind_recursive(format!("/{dir}"), new.join(dir)).expect("bind");
    }
    for dir in ["dev", "bpf", "apex/com.android.art", "simee/apex/system/apex/art.apex/lib", "system/apex"] {
        fs::create_dir_all(new.join(dir)).expect("mkdir");
    }
    rustix::process::chdir(&new).expect("chdir");
    rustix::process::pivot_root(".", ".").expect("pivot_root");
    unmount(".", UnmountFlags::DETACH).expect("detach");
    rustix::process::chdir("/").expect("chdir");

    simee_emu_supervisor::hand_over().expect("supervised");

    mounts_and_loop_devices();
    maps_and_programs();
    limits_and_the_rest();
    buffers_from_a_heap();
    println!("EVERY ANSWER CHECKED");
}

fn mounts_and_loop_devices() {
    let none = MountFlags::empty();
    // The kernel's own answers stay.
    mount("tmpfs", "/dev", "tmpfs", none, None).expect("a mount the kernel allows");
    assert_eq!(mount("none", "/bpf", "debugfs", none, None), Err(rustix::io::Errno::PERM));

    mount("proc", "/proc", "proc", none, None).expect("init's /proc");
    assert_eq!(fs::read_to_string("/proc/sys/kernel/unprivileged_bpf_disabled").expect("readable").trim(), "0");
    fs::write("/proc/sys/net/core/bpf_jit_enable", "1").expect("the BPF loader's setting");
    // One group is mapped here.
    assert_eq!(fs::read_to_string("/proc/sys/net/ipv4/ping_group_range").expect("readable"), "0\t0\n");
    mount("sysfs", "/sys", "sysfs", none, None).expect("init's /sys");
    fs::write("/sys/block/loop7/queue/read_ahead_kb", "512").expect("a loop device's setting");

    let control = fs::File::open("/dev/loop-control").expect("the control device");
    assert!(ok("LOOP_CTL_ADD", loop_ioctl(&control, 0x4c80, 0)) > 0);
    assert_eq!(ok("LOOP_CTL_GET_FREE", loop_ioctl(&control, 0x4c82, 0)), 0);
    fs::write("/system/apex/art.apex", "an image").expect("write");
    let image = fs::File::open("/system/apex/art.apex").expect("the image");
    let device = fs::File::open("/dev/block/loop0").expect("the device");
    let mut config = [0u8; 304];
    config[..4].copy_from_slice(&image.as_raw_fd().to_ne_bytes());
    let mut info = [0u8; 232];
    assert_eq!(errno(loop_ioctl(&device, 0x4c05, at(&info))), libc::ENXIO);
    ok("LOOP_CONFIGURE", loop_ioctl(&device, 0x4c0a, at(&config)));
    assert_eq!(errno(loop_ioctl(&device, 0x4c0a, at(&config))), libc::EBUSY);
    ok("LOOP_GET_STATUS64", loop_ioctl(&device, 0x4c05, info.as_mut_ptr() as u64));
    assert_eq!(&info[120..125], b"apex:");
    assert_eq!(ok("LOOP_CTL_GET_FREE", loop_ioctl(&control, 0x4c82, 0)), 1);

    mount("/dev/block/loop0", "/apex/com.android.art", "ext4", MountFlags::RDONLY, None).expect("the unpacked image");
    assert!(fs::metadata("/apex/com.android.art/lib").expect("its content").is_dir());
    let refused = fs::write("/apex/com.android.art/new", "").expect_err("it is read-only");
    assert_eq!(refused.raw_os_error(), Some(libc::EROFS));
    ok("LOOP_CLR_FD", loop_ioctl(&device, 0x4c01, 0));
    assert_eq!(mount("/dev/block/loop0", "/apex/com.android.art", "ext4", none, None), Err(rustix::io::Errno::NXIO));
}

fn maps_and_programs() {
    mount("bpf", "/bpf", "bpf", MountFlags::empty(), None).expect("a place for pins");
    let map = ok("BPF_MAP_CREATE", bpf(0, &[(0, 1), (4, 4), (8, 8), (12, 2)])) as u64;
    let (mut key, mut value) = (7u32, 70u64);
    let put = |key: &u32, value: &u64, flags: u64| bpf(2, &[(0, map), (8, at(key)), (16, at(value)), (24, flags)]);
    ok("BPF_MAP_UPDATE_ELEM", put(&key, &value, 1));
    assert_eq!(errno(put(&key, &value, 1)), libc::EEXIST);
    ok("BPF_MAP_UPDATE_ELEM", put(&8, &80, 0));
    assert_eq!(errno(put(&9, &90, 0)), libc::E2BIG);

    // Pinned, opened again by its path for reading only, and still the same map.
    let path = CString::new("/bpf/map").expect("a path");
    ok("BPF_OBJ_PIN", bpf(6, &[(0, path.as_ptr() as u64), (8, map)]));
    fs::rename("/bpf/map", "/bpf/moved").expect("Android's loader renames its pins");
    let path = CString::new("/bpf/moved").expect("a path");
    let again = ok("BPF_OBJ_GET", bpf(7, &[(0, path.as_ptr() as u64), (12, 8)])) as u64;
    value = 0;
    ok("BPF_MAP_LOOKUP_ELEM", bpf(1, &[(0, again), (8, at(&key)), (16, (&raw mut value) as u64)]));
    assert_eq!(value, 70);
    let mut seen = vec![];
    let mut from = 0;
    while bpf(4, &[(0, again), (8, from), (16, (&raw mut key) as u64)]) == 0 {
        seen.push(key);
        from = at(&key);
    }
    assert_eq!(seen, [7, 8]);
    let mut info = [0u32; 22];
    ok("BPF_OBJ_GET_INFO_BY_FD", bpf(15, &[(0, again), (4, 88), (8, info.as_mut_ptr() as u64)]));
    assert_eq!((info[0], info[2], info[3], info[4]), (1, 4, 8, 2));
    // SAFETY: the descriptor is this function's, and `libc::close` takes any number.
    unsafe { libc::close(again as i32) };
    assert_eq!(errno(bpf(1, &[(0, again), (8, at(&key)), (16, (&raw mut value) as u64)])), libc::EBADF);

    let program = ok("BPF_PROG_LOAD", bpf(5, &[(0, 8)])) as u64;
    let (group, mut id) = (fs::File::open("/sys").expect("a directory"), 0u32);
    ok("BPF_PROG_ATTACH", bpf(8, &[(0, group.as_raw_fd() as u64), (4, program), (8, 0)]));
    ok("BPF_PROG_QUERY", bpf(16, &[(4, 0), (16, (&raw mut id) as u64), (24, 1)]));
    assert_ne!(id, 0);
    assert_eq!(errno(bpf(13, &[(0, 1)])), libc::EPERM, "a command nobody here answers");
}

fn limits_and_the_rest() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let before = getrlimit(Resource::Nofile);
    setrlimit(Resource::Nofile, Rlimit { current: Some(1 << 40), maximum: Some(1 << 40) }).expect("more than allowed");
    let after = getrlimit(Resource::Nofile);
    assert_eq!((after.current, after.maximum), (before.maximum, before.maximum));

    // SAFETY: these two take and return numbers.
    let (own, was) = unsafe { (libc::gettid(), libc::getpriority(libc::PRIO_PROCESS, 0)) };
    for (who, priority) in [(own, was + 5), (0, was - 10)] {
        // SAFETY: as above.
        ok("setpriority", unsafe { libc::setpriority(libc::PRIO_PROCESS, who as _, priority) }.into());
        // SAFETY: as above.
        assert_eq!(unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) }, was + 5, "lowered, and never raised");
    }
    let real_time = libc::sched_param { sched_priority: 1 };
    // SAFETY: `real_time` lives through the call, which only reads it.
    ok("sched_setscheduler", unsafe { libc::syscall(libc::SYS_sched_setscheduler, 0, libc::SCHED_FIFO, &raw const real_time) });

    // SAFETY: it takes numbers and returns a new descriptor.
    let timer = ok("timerfd_create", unsafe { libc::timerfd_create(libc::CLOCK_BOOTTIME_ALARM, libc::TFD_CLOEXEC) }.into());
    // SAFETY: `timer` was just made for this function.
    let timer = unsafe { OwnedFd::from_raw_fd(timer as i32) };
    assert!(rustix::io::fcntl_getfd(&timer).expect("open").contains(rustix::io::FdFlags::CLOEXEC));

    let socket = std::net::UdpSocket::bind("0.0.0.0:0").expect("a socket");
    let size = 65536i32;
    for option in [libc::SO_RCVBUFFORCE, libc::SO_SNDBUFFORCE] {
        // SAFETY: the option's value is the four bytes of `size`.
        ok("setsockopt", unsafe { libc::setsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, option, (&raw const size).cast(), 4) }.into());
    }
    assert_eq!(rustix::net::sockopt::socket_recv_buffer_size(&socket).expect("its size"), 131072, "the kernel doubles it");
}

/// `DMA_HEAP_IOCTL_ALLOC` on the launcher's stand-in, a file: memory that two mappings share.
fn buffers_from_a_heap() {
    use std::os::unix::fs::FileExt;
    fs::create_dir("/dev/dma_heap").expect("mkdir");
    fs::write("/dev/dma_heap/system", "").expect("the stand-in");
    let heap = fs::File::open("/dev/dma_heap/system").expect("open");
    let flags = (libc::O_RDWR | libc::O_CLOEXEC) as u64;
    let alloc = |len: u64| {
        let mut request = [len, flags << 32, 0];
        // SAFETY: the request's argument is a `struct dma_heap_allocation_data`, 24 bytes, which `request` is.
        let rc = unsafe { libc::ioctl(heap.as_raw_fd(), 0xc018_4800u32 as _, request.as_mut_ptr()) };
        (rc.into(), request[1] as u32)
    };
    let (rc, fd) = alloc(3 << 20);
    ok("DMA_HEAP_IOCTL_ALLOC", rc);
    // SAFETY: `fd` was just made for this function.
    let buffer = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    assert!(rustix::io::fcntl_getfd(&buffer).expect("open").contains(rustix::io::FdFlags::CLOEXEC));
    let buffer = fs::File::from(buffer);
    assert_eq!(buffer.metadata().expect("its size").len(), 3 << 20);
    buffer.write_at(b"a frame", 1 << 20).expect("writable");
    let mut read = [0; 7];
    buffer.read_at(&mut read, 1 << 20).expect("readable");
    assert_eq!(&read, b"a frame");
    assert_eq!(errno(alloc(0).0), libc::EINVAL);
}
