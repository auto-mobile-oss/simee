//! Virtio doorbells KVM completes in the kernel (ioeventfd), for both KVM backends: the vCPU goes
//! straight back into the guest. A device whose worker sleeps on a [`Doorbell`] is woken by the
//! kernel itself (disks, networks and the GPU, which take most of them); one dispatcher thread tells the
//! others.
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use anyhow::Context;
use emu_kvm::{Notifier, Vm};
use rustix::event::{EventfdFlags, epoll, eventfd};
use rustix::fd::OwnedFd;

use super::QueueNotify;
use crate::virtio::Doorbell;

type Callback = Arc<dyn Fn() + Send + Sync>;

/// The dispatcher, its count and the doorbells it has no part in. Dropping it stops the thread.
#[derive(Default)]
pub(super) struct Doorbells {
    /// Stores the dispatcher delivered.
    delivered: Arc<AtomicU64>,
    /// The dispatcher's stop signal and thread.
    dispatcher: Mutex<Option<(OwnedFd, JoinHandle<()>)>>,
    /// The doorbells the kernel rings, one entry a device.
    direct: Mutex<Vec<Arc<Doorbell>>>,
}

impl Doorbells {
    /// Registers each of `notifies` with `vm`, and starts the dispatcher if any needs it.
    pub(super) fn serve(&self, vm: &Vm, notifies: Vec<QueueNotify>) -> anyhow::Result<()> {
        let mut registered = Vec::with_capacity(notifies.len());
        let mut direct: Vec<Arc<Doorbell>> = Vec::new();
        for n in notifies {
            if let Some(bell) = n.bell
                && let Some(fd) = bell.kernel_fd()
            {
                vm.ioeventfd_to(fd, n.addr, n.value).with_context(|| format!("ioeventfd at {:#x}", n.addr))?;
                if !direct.iter().any(|d| Arc::ptr_eq(d, &bell)) {
                    direct.push(bell.clone());
                }
                continue;
            }
            let fd = vm.ioeventfd(n.addr, n.value).with_context(|| format!("ioeventfd at {:#x}", n.addr))?;
            registered.push((fd, n.on));
        }
        *self.direct.lock().unwrap_or_else(PoisonError::into_inner) = direct;
        if registered.is_empty() {
            return Ok(());
        }
        let stop = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?;
        let stop_for_thread = stop.try_clone()?;
        let delivered = self.delivered.clone();
        let thread = std::thread::Builder::new().name("virtio-notify".into()).spawn(move || {
            crate::device_thread();
            if let Err(e) = dispatch(&registered, &stop_for_thread, &delivered) {
                eprintln!("emu: virtio notifications stopped: {e}");
            }
        })?;
        *self.dispatcher.lock().unwrap_or_else(PoisonError::into_inner) = Some((stop, thread));
        Ok(())
    }

    /// Doorbell stores delivered so far; several before the dispatcher ran count as one.
    pub(super) fn delivered(&self) -> u64 {
        let direct: u64 = self.direct.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|d| d.kernel_rings()).sum();
        self.delivered.load(Ordering::Relaxed) + direct
    }
}

impl Drop for Doorbells {
    fn drop(&mut self) {
        if let Some((stop, thread)) = self.dispatcher.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = rustix::io::write(&stop, &1u64.to_ne_bytes());
            let _ = thread.join();
        }
    }
}

/// Waits on every notifier and `stop` at once; runs a notifier's callback each time it fires.
fn dispatch(notifies: &[(Notifier, Callback)], stop: &OwnedFd, delivered: &AtomicU64) -> std::io::Result<()> {
    let ep = epoll::create(epoll::CreateFlags::CLOEXEC)?;
    let stop_key = notifies.len() as u64;
    epoll::add(&ep, stop, epoll::EventData::new_u64(stop_key), epoll::EventFlags::IN)?;
    for (i, (fd, _)) in notifies.iter().enumerate() {
        epoll::add(&ep, fd.as_fd(), epoll::EventData::new_u64(i as u64), epoll::EventFlags::IN)?;
    }
    let mut events = Vec::with_capacity(notifies.len() + 1);
    loop {
        events.clear();
        match epoll::wait(&ep, rustix::buffer::spare_capacity(&mut events), None) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(e.into()),
        }
        for ev in &events {
            let key = ev.data.u64();
            if key == stop_key {
                return Ok(());
            }
            if let Some((fd, on)) = notifies.get(key as usize)
                && fd.drain()
            {
                delivered.fetch_add(1, Ordering::Relaxed);
                on();
            }
        }
    }
}
