//! The supervisor's loop: one waiting call at a time.

use std::io::Read;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::{MemfdFlags, Mode, OFlags};

use crate::attr::{self, Attr};
use crate::caller::Caller;
use crate::errno::{Errno, Result};
use crate::filter::{CLOCK_REALTIME_ALARM, HEAP_ALLOC, HOST, SO_RCVBUFFORCE};
use crate::loops::{self, Loops};
use crate::table::{Object, Table};
use crate::traffic::Traffic;
use crate::{mounts, sys, usage};

/// What the supervisor needs of the host, taken before the container's `pivot_root`, which moves this
/// process to the container's root as well.
pub struct Host {
    proc: OwnedFd,
    cpus: usize,
}

impl Host {
    pub fn open() -> Result<Host> {
        let proc = rustix::fs::open("/proc", OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
        Ok(Host { proc, cpus: configured_cpus() })
    }
}

struct Supervisor {
    host: Host,
    listener: OwnedFd,
    loops: Loops,
    table: Table,
    traffic: Traffic,
    /// The file each object's descriptors open, by id from 1. Its name carries the id.
    files: Vec<OwnedFd>,
}

/// Answers `listener`'s calls until the last process under its filter has ended.
pub fn serve(host: Host, listener: OwnedFd) -> std::result::Result<(), String> {
    let table = Table::new(host.cpus);
    let mut s = Supervisor { host, listener, loops: Loops::default(), table, traffic: Traffic::new(), files: Vec::new() };
    loop {
        let mut fds = [PollFd::new(&s.listener, PollFlags::IN)];
        match poll(&mut fds, None) {
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(format!("waiting for the container's calls: {e}")),
            Ok(_) => {}
        }
        if fds[0].revents().intersects(PollFlags::HUP | PollFlags::ERR) {
            return Ok(());
        }
        // A caller that was killed takes its call back.
        let Ok(call) = sys::receive(s.listener.as_fd()) else { continue };
        let answer = Caller::of(&s.host.proc, s.listener.as_fd(), &call).and_then(|c| s.on_call(&c, &call));
        let _ = sys::answer(s.listener.as_fd(), call.id, answer.map_err(|e| e.0).transpose());
    }
}

/// How many CPUs the host may ever have, which is how many values the kernel keeps for each.
fn configured_cpus() -> usize {
    let last = std::fs::read_to_string("/sys/devices/system/cpu/possible").ok();
    last.and_then(|s| s.trim().rsplit(['-', ',']).next()?.parse::<usize>().ok()).map_or(1, |n| n + 1)
}

impl Supervisor {
    fn listener(&self) -> BorrowedFd<'_> {
        self.listener.as_fd()
    }

    /// `None` leaves the call to the kernel.
    fn on_call(&mut self, caller: &Caller, call: &sys::Call) -> Result<Option<i64>> {
        let (nr, a) = (call.nr as u32, &call.args);
        if nr == HOST.mount {
            mounts::on_mount(caller, &self.loops, a)
        } else if nr == HOST.ioctl && a[1] as u32 == HEAP_ALLOC {
            self.on_heap(caller, call.id, a[0] as i32, a[2])
        } else if nr == HOST.ioctl {
            self.on_loop(caller, a[0] as i32, a[1] as u32, a[2])
        } else if nr == HOST.bpf {
            self.on_bpf(caller, call.id, a[0] as u32, a[1], a[2] as u32).map(Some)
        } else if nr == HOST.setpriority {
            on_priority(caller, a[0] as u32, a[1] as i32, a[2] as i32);
            Ok(Some(0))
        } else if nr == HOST.sched_setscheduler {
            // Real time (`SCHED_FIFO`, `SCHED_RR`) is the host's to give: the thread stays as it is.
            Ok(matches!(a[1] & 0xff, 1 | 2).then_some(0))
        } else if nr == HOST.setrlimit {
            on_limit(caller, a[0] as u32, a[1]).map(Some)
        } else if nr == HOST.prlimit64 && a[0] as i32 == 0 && a[3] == 0 {
            on_limit(caller, a[1] as u32, a[2]).map(Some)
        } else if nr == HOST.setsockopt {
            on_buffer(caller, a[0] as i32, a[2] as u32, a[3]).map(Some)
        } else if nr == HOST.timerfd_create {
            self.on_timer(call.id, a[0] as u32, a[1] as u32).map(Some)
        } else {
            Ok(None)
        }
    }

    fn on_loop(&mut self, caller: &Caller, fd: i32, request: u32, arg: u64) -> Result<Option<i64>> {
        let path = caller.path_of(fd)?;
        if path == loops::CONTROL {
            return match request {
                loops::CTL_GET_FREE => Ok(Some(self.loops.free()? as i64)),
                // Every device is there already. `apexd` takes an answer of 0 for a failure.
                loops::CTL_ADD => Ok(Some(i64::from(arg as u32 as i32) + 1)),
                _ => Err(Errno::NOTTY),
            };
        }
        let Some(slot) = loops::slot(&path) else { return Ok(None) };
        match request {
            loops::SET_FD => self.loops.set(slot, caller.path_of(arg as i32)?)?,
            loops::CONFIGURE => {
                let mut file = [0; 4];
                caller.read(arg, &mut file)?;
                self.loops.set(slot, caller.path_of(i32::from_ne_bytes(file))?)?;
            }
            loops::CLR_FD => self.loops.clear(slot)?,
            loops::GET_STATUS64 => {
                self.loops.file(slot)?;
                caller.write(arg, &loops::status())?;
            }
            // Block sizes, direct I/O and the like: there is no device to set them on.
            _ => {}
        }
        Ok(Some(0))
    }

    /// A buffer from the stand-in for the host's DMA-BUF heap, which only host root may open: shared memory, all that
    /// programs which draw and encode on the CPU ask of one. A real heap's answer is the kernel's.
    fn on_heap(&self, caller: &Caller, id: u64, fd: i32, at: u64) -> Result<Option<i64>> {
        let heap = rustix::fs::fstat(caller.descriptor(fd)?)?;
        if !rustix::fs::FileType::from_raw_mode(heap.st_mode).is_file() || !caller.path_of(fd)?.starts_with("/dev/dma_heap/") {
            return Ok(None);
        }
        // `struct dma_heap_allocation_data`: the length, then the descriptor and its flags.
        let mut request = [0; 16];
        caller.read(at, &mut request)?;
        let len = u64::from_ne_bytes(std::array::from_fn(|i| request[i]));
        let flags = OFlags::from_bits_retain(u32::from_ne_bytes(std::array::from_fn(|i| request[12 + i])) as _);
        if len == 0 || i64::try_from(len).is_err() {
            return Err(Errno::INVAL);
        }
        let buffer = rustix::fs::memfd_create("simee-buffer", MemfdFlags::CLOEXEC)?;
        rustix::fs::ftruncate(&buffer, len)?;
        let theirs = sys::give(self.listener(), id, buffer.as_fd(), flags.contains(OFlags::CLOEXEC))?;
        caller.write(at + 8, &(theirs as u32).to_ne_bytes())?;
        Ok(Some(0))
    }

    /// Clocks that wake a sleeping host take host root: the same ones without that.
    fn on_timer(&self, id: u64, clock: u32, flags: u32) -> Result<i64> {
        use rustix::time::{TimerfdClockId, TimerfdFlags, timerfd_create};
        let clock = if clock == CLOCK_REALTIME_ALARM { TimerfdClockId::Realtime } else { TimerfdClockId::Boottime };
        let mode = TimerfdFlags::from_bits_truncate(flags) & TimerfdFlags::NONBLOCK;
        let fd = timerfd_create(clock, mode | TimerfdFlags::CLOEXEC)?;
        Ok(sys::give(self.listener(), id, fd.as_fd(), flags & TimerfdFlags::CLOEXEC.bits() != 0)?)
    }

    fn on_bpf(&mut self, caller: &Caller, id: u64, command: u32, at: u64, size: u32) -> Result<i64> {
        let mut a = Attr([0; attr::LEN]);
        let len = (size as usize).min(attr::LEN);
        caller.read(at, &mut a.0[..len])?;
        match command {
            attr::MAP_CREATE => {
                let (spec, name) = a.map();
                self.add(id, Object::map(spec, name), spec.file_len())
            }
            attr::PROG_LOAD => {
                let (kind, name) = a.program();
                self.add(id, Object::Program { kind, name }, 0)
            }
            attr::BTF_LOAD => self.add(id, Object::Types, 0),
            attr::MAP_LOOKUP | attr::MAP_UPDATE | attr::MAP_DELETE | attr::MAP_NEXT_KEY => self.on_element(caller, command, &a),
            attr::OBJ_PIN => {
                let (path, fd, _) = a.pin();
                let object = self.object(caller, fd)?;
                caller.create(&caller.string(path)?, &object.to_string())?;
                Ok(0)
            }
            attr::OBJ_GET => {
                let (path, _, flags) = a.pin();
                let mut text = String::new();
                caller.open_path(&caller.string(path)?, OFlags::RDONLY, 0)?.take(16).read_to_string(&mut text)?;
                self.descriptor(id, text.parse().map_err(|_| Errno::INVAL)?, flags)
            }
            attr::PROG_ATTACH => {
                let (program, at) = a.attach();
                let program = self.object(caller, program)?;
                self.table.attach(at, program)?;
                Ok(0)
            }
            attr::PROG_DETACH => {
                self.table.detach(a.attach().1);
                Ok(0)
            }
            attr::PROG_QUERY => {
                let (which, ids, room) = a.query();
                let program = self.table.attached(which);
                if let Some(p) = program.filter(|_| ids != 0 && room != 0) {
                    caller.write(ids, &p.to_ne_bytes())?;
                }
                caller.write(at + attr::QUERY_COUNT, &u32::from(program.is_some()).to_ne_bytes())?;
                Ok(0)
            }
            attr::OBJ_INFO => {
                let (fd, room, to) = a.info();
                let object = self.object(caller, fd)?;
                let mut info = match self.table.get(object)? {
                    Object::Map { spec, name, .. } => attr::map_info(object, spec, name),
                    Object::Program { kind, name } => attr::program_info(object, *kind, name),
                    Object::Types => return Err(Errno::INVAL),
                };
                info.truncate(room as usize);
                caller.write(to, &info)?;
                caller.write(at + attr::INFO_LEN, &(info.len() as u32).to_ne_bytes())?;
                Ok(0)
            }
            attr::PROG_TEST_RUN => Ok(0),
            _ => Err(Errno::PERM),
        }
    }

    fn on_element(&mut self, caller: &Caller, command: u32, a: &Attr) -> Result<i64> {
        let (fd, key_at, value_at, flags) = a.element();
        let map = self.object(caller, fd)?;
        let (key_len, value_len) = self.table.lengths(map)?;
        let mut key = vec![0; key_len];
        let first = command == attr::MAP_NEXT_KEY && key_at == 0;
        if !first {
            caller.read(key_at, &mut key)?;
        }
        if matches!(command, attr::MAP_LOOKUP | attr::MAP_NEXT_KEY) && usage::is_usage(&self.table, map) {
            self.traffic.count(&mut self.table, first);
        }
        match command {
            attr::MAP_LOOKUP => caller.write(value_at, &self.table.lookup(map, &key)?)?,
            attr::MAP_UPDATE => {
                let mut value = vec![0; value_len];
                caller.read(value_at, &mut value)?;
                if usage::switches(&self.table, map, &key) {
                    self.traffic.count(&mut self.table, true);
                }
                self.table.update(map, &key, &value, flags)?;
                self.traffic.apply(&mut self.table);
            }
            attr::MAP_DELETE => {
                self.table.delete(map, &key)?;
                self.traffic.apply(&mut self.table);
            }
            _ => caller.write(value_at, &self.table.next_key(map, (!first).then_some(&key[..]))?)?,
        }
        Ok(0)
    }

    /// Adds an object with a file of `len` bytes, and gives the caller a descriptor for it.
    fn add(&mut self, id: u64, object: Object, len: u64) -> Result<i64> {
        let n = self.files.len() + 1;
        let file = rustix::fs::memfd_create(format!("{NAME}{n}"), MemfdFlags::CLOEXEC)?;
        rustix::fs::ftruncate(&file, len)?;
        let object = self.table.add(object)?;
        self.files.push(file);
        self.descriptor(id, object, 0)
    }

    /// Gives the caller a descriptor for `object`, opened anew so that its access mode and the locks
    /// Android takes on it are its own, as with the kernel's.
    fn descriptor(&self, id: u64, object: u32, flags: u32) -> Result<i64> {
        use std::os::fd::AsRawFd;
        let file = (object as usize).checked_sub(1).and_then(|i| self.files.get(i)).ok_or(Errno::INVAL)?;
        // BPF_F_RDONLY, BPF_F_WRONLY
        let mode = if flags & 8 != 0 {
            OFlags::RDONLY
        } else if flags & 16 != 0 {
            OFlags::WRONLY
        } else {
            OFlags::RDWR
        };
        let fd = rustix::fs::openat(&self.host.proc, format!("self/fd/{}", file.as_raw_fd()), mode | OFlags::CLOEXEC, Mode::empty())?;
        Ok(sys::give(self.listener(), id, fd.as_fd(), true)?)
    }

    /// The object behind a caller's descriptor.
    fn object(&self, caller: &Caller, fd: i32) -> Result<u32> {
        let path = caller.path_of(fd)?;
        let n = path.strip_prefix("/memfd:").and_then(|p| p.strip_prefix(NAME)).and_then(|p| p.split(' ').next()?.parse().ok());
        n.filter(|n| self.table.get(*n).is_ok()).ok_or(Errno::BADF)
    }
}

/// The name of an object's file, before its id.
const NAME: &str = "simee-bpf-";

/// Lowering a priority works. Raising one, even back to normal, takes host root, and Android's Java
/// code throws when it fails: so it never does.
fn on_priority(caller: &Caller, which: u32, who: i32, priority: i32) {
    const PRIO_PROCESS: u32 = 0;
    if which == PRIO_PROCESS
        && let Some(thread) = caller.thread(who).and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::setpriority_process(Some(thread), priority);
    }
}

/// A limit goes as high as the process's own maximum.
fn on_limit(caller: &Caller, which: u32, at: u64) -> Result<i64> {
    let mut want = [0; 16];
    caller.read(at, &mut want)?;
    let half = |at: usize| u64::from_ne_bytes(std::array::from_fn(|i| want[at + i]));
    let (_, most) = sys::limit(caller.pid, which, None)?;
    let max = half(8).min(most);
    sys::limit(caller.pid, which, Some((half(0).min(max), max)))?;
    Ok(0)
}

/// `SO_RCVBUFFORCE` and `SO_SNDBUFFORCE`: as much as the plain options give.
fn on_buffer(caller: &Caller, fd: i32, option: u32, at: u64) -> Result<i64> {
    use rustix::net::sockopt::{set_socket_recv_buffer_size, set_socket_send_buffer_size};
    let mut size = [0; 4];
    caller.read(at, &mut size)?;
    let size = usize::try_from(i32::from_ne_bytes(size)).map_err(|_| Errno::INVAL)?;
    let socket = caller.descriptor(fd)?;
    if option == SO_RCVBUFFORCE {
        set_socket_recv_buffer_size(&socket, size)?
    } else {
        set_socket_send_buffer_size(&socket, size)?
    }
    Ok(0)
}
