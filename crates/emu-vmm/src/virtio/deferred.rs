//! A virtio device the guest can find before it exists: its identity (ID, features, queues, shared
//! memory) is known up front, and the device itself is built elsewhere and handed over on a channel. The
//! first call that needs it (the driver's probe reading its config, as a rule) waits for it; a
//! reset before then (the transport's probe resets every device) doesn't.
//!
//! The GPU uses it on a first boot: its renderer takes about 0.3 s to initialize, and the guest
//! first reads the GPU's config about 0.25 s after its vCPUs start, so the vCPUs start without
//! waiting for the renderer (docs/android.md "Launch and warm-boot breakdown").
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, PoisonError};

use super::{Activation, Doorbell, VirtioDevice};

/// What a [`Deferred`] waits for: the device, or why it couldn't be built.
pub type Built = Result<Box<dyn VirtioDevice>, String>;

/// Hooks around a [`Deferred`]'s one wait: `waiting` before it blocks, `ready` once the device (or
/// its error) came. The machine's launch timeline marks them.
#[derive(Default)]
pub struct Hooks {
    pub waiting: Option<Box<dyn FnOnce() + Send>>,
    pub ready: Option<Box<dyn FnOnce() + Send>>,
}

enum State {
    Waiting(Receiver<Built>, Hooks),
    Built(Built),
}

pub struct Deferred {
    id: u32,
    features: u64,
    queues: usize,
    queue_max: u16,
    /// Its shared memory regions: (ID, base, size). A PCI function's BARs need them before the guest runs.
    shm: Vec<(u8, u64, u64)>,
    /// What its worker sleeps on. A hypervisor that rings it needs it before the guest runs.
    bell: Option<Arc<Doorbell>>,
    state: Mutex<Option<State>>,
}

impl Deferred {
    /// A device whose identity is `id`, `features`, `queues` queues of up to `queue_max`
    /// entries, built when `rx` delivers it. A device that comes with another identity is
    /// refused: the guest has already been told this one.
    pub fn new(id: u32, features: u64, queues: usize, queue_max: u16, rx: Receiver<Built>, hooks: Hooks) -> Deferred {
        Deferred { id, features, queues, queue_max, shm: Vec::new(), bell: None, state: Mutex::new(Some(State::Waiting(rx, hooks))) }
    }

    /// The same device with shared memory region `id` at (base, size), part of its identity.
    pub fn with_shm(mut self, id: u8, (base, size): (u64, u64)) -> Deferred {
        self.shm.push((id, base, size));
        self
    }

    /// The same device with `bell` the doorbell of every queue ([`VirtioDevice::doorbell`]), part of
    /// its identity. What rings it before the device comes is still there when its worker starts.
    pub fn with_bell(mut self, bell: Arc<Doorbell>) -> Deferred {
        self.bell = Some(bell);
        self
    }

    /// Whether `dev`'s queues ring the bell the machine was told of.
    fn same_bell(&self, dev: &dyn VirtioDevice) -> bool {
        (0..self.queues as u16).all(|q| match (dev.doorbell(q), &self.bell) {
            (Some(theirs), Some(ours)) => Arc::ptr_eq(&theirs, ours),
            (_, None) => true,
            (None, Some(_)) => false,
        })
    }

    fn shm(&self, id: u8) -> Option<(u64, u64)> {
        self.shm.iter().find(|r| r.0 == id).map(|&(_, base, size)| (base, size))
    }

    /// Whether the device came (or failed to): a call no longer waits for it.
    fn built(&self) -> bool {
        matches!(&*self.state.lock().unwrap_or_else(PoisonError::into_inner), Some(State::Built(_)))
    }

    /// Runs `f` on the device, waiting for it first if it hasn't come; `None` when it couldn't
    /// be built (the error is `Deferred::error`'s).
    fn with<T>(&self, f: impl FnOnce(&mut dyn VirtioDevice) -> T) -> Result<T, String> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(State::Waiting(..)) = &*state
            && let Some(State::Waiting(rx, hooks)) = state.take()
        {
            if let Some(w) = hooks.waiting {
                w();
            }
            let built = rx.recv().unwrap_or_else(|_| Err("its builder stopped without building it".into())).and_then(|dev| {
                let same_shm = (0..=u8::MAX).all(|id| dev.shm_region(id) == self.shm(id));
                if same_shm
                    && self.same_bell(dev.as_ref())
                    && (dev.device_id(), dev.features(), dev.num_queues()) == (self.id, self.features, self.queues)
                {
                    Ok(dev)
                } else {
                    Err(format!(
                        "built as device {} with other features, queues, doorbell or shared memory than the guest was told",
                        dev.device_id()
                    ))
                }
            });
            if let Some(r) = hooks.ready {
                r();
            }
            *state = Some(State::Built(built));
        }
        match state.as_mut() {
            Some(State::Built(Ok(dev))) => Ok(f(dev.as_mut())),
            Some(State::Built(Err(e))) => Err(e.clone()),
            _ => Err("not built".into()),
        }
    }
}

impl VirtioDevice for Deferred {
    fn device_id(&self) -> u32 {
        self.id
    }
    fn features(&self) -> u64 {
        self.features
    }
    fn num_queues(&self) -> usize {
        self.queues
    }
    fn queue_max_size(&self) -> u16 {
        self.queue_max
    }
    fn read_config(&self, offset: u64, data: &mut [u8]) {
        // A device that couldn't be built reads as zeros; activating it fails with the reason.
        if self.with(|d| d.read_config(offset, data)).is_err() {
            data.fill(0);
        }
    }
    fn write_config(&mut self, offset: u64, data: &[u8]) {
        let _ = self.with(|d| d.write_config(offset, data));
    }
    fn activate(&mut self, act: Activation) -> Result<(), String> {
        self.with(|d| d.activate(act))?
    }
    fn notify(&mut self, queue: u16) {
        let _ = self.with(|d| d.notify(queue));
    }
    fn doorbell(&self, _queue: u16) -> Option<Arc<Doorbell>> {
        self.bell.clone()
    }
    fn reset(&mut self) {
        // The transport's probe resets every device early in the guest's boot. One not built yet
        // has nothing to forget (it comes fresh), so that doesn't wait for it.
        if self.built() {
            let _ = self.with(|d| d.reset());
        }
    }
    fn keep(&mut self) -> bool {
        self.built() && self.with(|d| d.keep()).unwrap_or(false)
    }
    fn taken_down(&mut self, queue: usize) {
        if self.built() {
            let _ = self.with(|d| d.taken_down(queue));
        }
    }
    fn go_on(&mut self) {
        if self.built() {
            let _ = self.with(|d| d.go_on());
        }
    }
    fn shm_region(&self, id: u8) -> Option<(u64, u64)> {
        self.shm(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc::sync_channel;
    use std::time::Duration;

    const SHM: (u64, u64) = (0x1000, 0x2000);

    /// A device with a 4-byte config holding `value`, counting its resets.
    struct Fake {
        value: u32,
        resets: Arc<AtomicU32>,
    }

    impl VirtioDevice for Fake {
        fn device_id(&self) -> u32 {
            16
        }
        fn features(&self) -> u64 {
            0b101
        }
        fn num_queues(&self) -> usize {
            2
        }
        fn read_config(&self, offset: u64, data: &mut [u8]) {
            let cfg = self.value.to_le_bytes();
            for (i, b) in data.iter_mut().enumerate() {
                *b = cfg.get(offset as usize + i).copied().unwrap_or(0);
            }
        }
        fn activate(&mut self, _: Activation) -> Result<(), String> {
            Ok(())
        }
        fn notify(&mut self, _: u16) {}
        fn reset(&mut self) {
            self.resets.fetch_add(1, Ordering::SeqCst);
        }
        fn shm_region(&self, id: u8) -> Option<(u64, u64)> {
            (id == 1).then_some(SHM)
        }
    }

    fn fake(value: u32) -> (Box<dyn VirtioDevice>, Arc<AtomicU32>) {
        let resets = Arc::new(AtomicU32::new(0));
        (Box::new(Fake { value, resets: resets.clone() }), resets)
    }

    #[test]
    fn the_identity_is_known_before_the_device_comes() {
        let (_tx, rx) = sync_channel::<Built>(1);
        let d = Deferred::new(16, 0b101, 2, 1024, rx, Hooks::default()).with_shm(1, SHM);
        assert_eq!((d.device_id(), d.features(), d.num_queues(), d.queue_max_size()), (16, 0b101, 2, 1024));
        // A PCI function asks before the guest runs, and the device may come only after.
        assert_eq!((d.shm_region(0), d.shm_region(1)), (None, Some(SHM)));
    }

    #[test]
    fn the_first_config_read_waits_for_the_device_then_reads_it() {
        let (tx, rx) = sync_channel::<Built>(1);
        let marks = Arc::new(Mutex::new(Vec::new()));
        let (m1, m2) = (marks.clone(), marks.clone());
        let hooks = Hooks {
            waiting: Some(Box::new(move || m1.lock().expect("marks").push("waiting"))),
            ready: Some(Box::new(move || m2.lock().expect("marks").push("ready"))),
        };
        let mut d = Deferred::new(16, 0b101, 2, 1024, rx, hooks).with_shm(1, SHM);
        let (dev, resets) = fake(0xAABB_CCDD);
        let builder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            tx.send(Ok(dev)).expect("send");
        });
        let mut cfg = [0u8; 4];
        d.read_config(0, &mut cfg);
        assert_eq!(u32::from_le_bytes(cfg), 0xAABB_CCDD, "read through to the device once it came");
        builder.join().expect("builder");
        d.reset();
        assert_eq!(resets.load(Ordering::SeqCst), 1, "later calls reach the same device");
        assert_eq!(d.shm_region(1), Some(SHM));
        assert_eq!(*marks.lock().expect("marks"), ["waiting", "ready"], "one wait, marked once");
    }

    /// The transport's probe resets the device early in the guest's boot: no wait, and it never
    /// reaches the device built later.
    #[test]
    fn a_reset_before_the_device_comes_does_not_wait_for_it() {
        let (tx, rx) = sync_channel::<Built>(1);
        let mut d = Deferred::new(16, 0b101, 2, 1024, rx, Hooks::default()).with_shm(1, SHM);
        d.reset();
        let (dev, resets) = fake(7);
        tx.send(Ok(dev)).expect("send");
        let mut cfg = [0u8; 4];
        d.read_config(0, &mut cfg);
        assert_eq!((u32::from_le_bytes(cfg), resets.load(Ordering::SeqCst)), (7, 0));
        d.reset();
        assert_eq!(resets.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_device_that_failed_reads_as_zeros_and_refuses_activation() {
        let (tx, rx) = sync_channel::<Built>(1);
        tx.send(Err("renderer: no Vulkan".into())).expect("send");
        let mut d = Deferred::new(16, 0b101, 2, 1024, rx, Hooks::default()).with_shm(1, SHM);
        let mut cfg = [0xFFu8; 4];
        d.read_config(0, &mut cfg);
        assert_eq!(cfg, [0; 4]);
        let mem = Arc::new(emu_hvf::GuestRam::new(0x4000_0000, 0x10_0000).expect("ram"));
        let irq = Arc::new(super::super::Interrupt::new(Arc::new(crate::irq::TestLine::default())));
        let act = Activation { mem, irq, queues: vec![], features: 0 };
        assert_eq!(d.activate(act).expect_err("refused"), "renderer: no Vulkan");
    }

    #[test]
    fn a_builder_that_goes_away_or_builds_another_device_fails_the_device() {
        let (tx, rx) = sync_channel::<Built>(1);
        drop(tx);
        let d = Deferred::new(16, 0b101, 2, 1024, rx, Hooks::default()).with_shm(1, SHM);
        assert!(d.with(|_| ()).expect_err("no builder").contains("stopped"));

        let (tx, rx) = sync_channel::<Built>(1);
        tx.send(Ok(fake(1).0)).expect("send");
        let d = Deferred::new(16, 0b111, 2, 1024, rx, Hooks::default()).with_shm(1, SHM);
        assert!(d.with(|_| ()).expect_err("other identity").contains("other features"));

        // One that rings another bell, or none, would sleep through the guest's stores.
        let (tx, rx) = sync_channel::<Built>(1);
        tx.send(Ok(fake(1).0)).expect("send");
        let d = Deferred::new(16, 0b101, 2, 1024, rx, Hooks::default()).with_shm(1, SHM).with_bell(Arc::default());
        assert!(d.with(|_| ()).expect_err("no bell").contains("doorbell"));

        let (tx, rx) = sync_channel::<Built>(1);
        tx.send(Ok(fake(1).0)).expect("send");
        let d = Deferred::new(16, 0b101, 2, 1024, rx, Hooks::default()).with_shm(1, (0x1000, 0x1000));
        assert!(d.with(|_| ()).expect_err("other memory").contains("shared memory"));
    }
}
