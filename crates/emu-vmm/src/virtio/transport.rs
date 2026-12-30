//! What every virtio transport keeps the same way (virtio 1.x, section 3.1): feature
//! negotiation, device status, the queues' registers and activation at DRIVER_OK. The MMIO and
//! PCI transports differ only in where the driver finds these registers.
use std::sync::Arc;

use emu_hvf::GuestRam;

use super::queue::QueueConfig;
use super::{Activation, Interrupt, VirtioDevice, queue_bit};

pub const STATUS_ACKNOWLEDGE: u32 = 1;
pub const STATUS_DRIVER: u32 = 2;
pub const STATUS_DRIVER_OK: u32 = 4;
pub const STATUS_FEATURES_OK: u32 = 8;
pub const STATUS_FAILED: u32 = 0x80;

/// VIRTIO_F_VERSION_1: every transport here is modern, so it's always offered and required.
pub const F_VERSION_1: u64 = 1 << 32;

#[derive(Clone, Copy, Default)]
pub struct QueueRegs {
    pub num: u32,
    pub ready: bool,
    pub desc: u64,
    pub driver: u64,
    pub device: u64,
}

/// One device's transport-independent state, behind its transport's lock.
pub struct Core {
    pub dev: Option<Box<dyn VirtioDevice>>,
    pub driver_features: u64,
    pub queues: Vec<QueueRegs>,
    pub status: u32,
    pub activated: bool,
    /// The driver reset a device that answers [`VirtioDevice::keep`] while it ran: the features and queues
    /// it had. The device itself hasn't been told yet.
    kept: Option<(u64, Vec<QueueRegs>)>,
}

impl Core {
    pub fn new(dev: Option<Box<dyn VirtioDevice>>) -> Core {
        let nq = dev.as_ref().map_or(0, |d| d.num_queues());
        Core { dev, driver_features: 0, queues: vec![QueueRegs::default(); nq], status: 0, activated: false, kept: None }
    }

    /// The features offered: the device's and VERSION_1; none for an empty slot.
    pub fn offered(&self) -> u64 {
        self.dev.as_ref().map_or(0, |d| d.features() | F_VERSION_1)
    }

    /// Word `sel` (0: bits 0-31, 1: bits 32-63) of the offered features.
    pub fn offered_word(&self, sel: u32) -> u32 {
        match sel {
            0 => self.offered() as u32,
            1 => (self.offered() >> 32) as u32,
            _ => 0,
        }
    }

    /// The driver's write of feature word `sel`; what the device never offered is dropped.
    pub fn write_driver_features(&mut self, sel: u32, v: u32) {
        match sel {
            0 => self.driver_features = (self.driver_features & !0xffff_ffff) | u64::from(v),
            1 => self.driver_features = (self.driver_features & 0xffff_ffff) | (u64::from(v) << 32),
            _ => {}
        }
        self.driver_features &= self.offered();
    }

    pub fn queue_max_size(&self) -> u16 {
        self.dev.as_ref().map_or(0, |d| d.queue_max_size())
    }

    /// A driver's status write other than a reset (0, which the caller handles with
    /// [`Core::reset`]). Drivers must not clear bits; FEATURES_OK sticks only if we accept the
    /// features. Activates the device at DRIVER_OK.
    pub fn write_status(&mut self, v: u32, mem: &Arc<GuestRam>, irq: &Arc<Interrupt>) {
        let mut new = v;
        if new & STATUS_FEATURES_OK != 0 && self.driver_features & F_VERSION_1 == 0 {
            new &= !STATUS_FEATURES_OK;
        }
        self.status = new | (self.status & (STATUS_ACKNOWLEDGE | STATUS_DRIVER));
        if self.status & STATUS_FAILED != 0 {
            self.forget();
        }
        self.try_activate(mem, irq);
    }

    /// Device reset: the device forgets its queues, the transport its negotiation.
    ///
    /// A running device whose driver can't suspend keeps its own state for now, because this may be the guest
    /// resuming: the kernel then negotiates again and sets DRIVER_OK without setting up a queue, and the device goes
    /// on ([`Core::try_activate`]). A driver that starts or ends touches a queue first ([`Core::queue_mut`]), which
    /// resets the device then. Either follows within microseconds.
    pub fn reset(&mut self) {
        if self.activated && self.dev.as_mut().is_some_and(|d| d.keep()) {
            self.kept = Some((self.driver_features, self.queues.clone()));
        } else if self.kept.is_none()
            && let Some(d) = self.dev.as_mut()
        {
            d.reset();
        }
        self.status = 0;
        self.driver_features = 0;
        self.activated = false;
        for q in &mut self.queues {
            *q = QueueRegs::default();
        }
    }

    /// Whether [`Core::reset`] put the device's own reset off.
    pub fn keeps(&self) -> bool {
        self.kept.is_some()
    }

    /// Resets the device now if [`Core::reset`] put that off: the driver isn't resuming. Whether it had.
    pub fn forget(&mut self) -> bool {
        let kept = self.kept.take().is_some();
        if kept && let Some(d) = self.dev.as_mut() {
            d.reset();
        }
        kept
    }

    /// Queue `sel`'s registers, for a driver that sets it up or takes it down.
    pub fn queue_mut(&mut self, sel: usize) -> Option<&mut QueueRegs> {
        self.forget();
        self.queues.get_mut(sel)
    }

    /// The driver sets whether queue `sel` is in use.
    pub fn set_ready(&mut self, sel: usize, ready: bool) {
        let running = self.activated;
        let Some(q) = self.queue_mut(sel) else { return };
        let was = std::mem::replace(&mut q.ready, ready && q.num != 0);
        if running
            && was
            && !ready
            && let Some(d) = self.dev.as_mut()
        {
            d.taken_down(sel);
        }
    }

    /// The driver's notification of `queue`; ignored before DRIVER_OK.
    pub fn notify(&mut self, queue: u32) {
        if self.activated
            && let Some(d) = self.dev.as_mut()
        {
            d.notify(queue as u16);
        }
    }

    fn try_activate(&mut self, mem: &Arc<GuestRam>, irq: &Arc<Interrupt>) {
        if self.activated || self.status & STATUS_DRIVER_OK == 0 {
            return;
        }
        if let Some((features, queues)) = self.kept.take() {
            if features == self.driver_features {
                self.queues = queues;
                self.activated = true;
                if let Some(d) = self.dev.as_mut() {
                    d.go_on();
                }
                // An interrupt from before the reset may have been acknowledged with it, and a kick lost.
                irq.raise_queues(self.queues.iter().enumerate().filter(|(_, q)| q.ready).fold(0, |b, (i, _)| b | queue_bit(i)));
                if let Some(d) = self.dev.as_mut() {
                    for i in (0..self.queues.len()).filter(|&i| self.queues[i].ready) {
                        d.notify(i as u16);
                    }
                }
                return;
            }
            if let Some(d) = self.dev.as_mut() {
                d.reset();
            }
        }
        let feats = self.driver_features;
        let configs: Vec<Option<QueueConfig>> = self
            .queues
            .iter()
            .map(|q| q.ready.then_some(QueueConfig { size: q.num as u16, desc: q.desc, avail: q.driver, used: q.device }))
            .collect();
        let ready: Vec<u16> = configs.iter().enumerate().filter_map(|(i, c)| c.is_some().then_some(i as u16)).collect();
        if let Some(d) = self.dev.as_mut() {
            match d.activate(Activation { mem: mem.clone(), irq: irq.clone(), queues: configs, features: feats }) {
                Ok(()) => {
                    self.activated = true;
                    // Drivers queue buffers and kick before DRIVER_OK (Linux's balloon stats, a
                    // console's control queue), and those kicks were dropped: serve what each
                    // ready queue holds now, once (#921).
                    for q in ready {
                        d.notify(q);
                    }
                }
                Err(e) => {
                    eprintln!("emu: virtio device {} failed to activate: {e}", d.device_id());
                    self.status |= STATUS_FAILED;
                }
            }
        }
    }
}
