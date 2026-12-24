//! An Android guest on the x86 board: [`run`] takes the same [`MachineConfig`] as the arm64
//! machine's and puts the same devices ([`guest_devices`]) behind virtio-pci functions, at the
//! slots software mode's QEMU has them at ([`layout::x86`](crate::layout::x86)).
//!
//! No graphics yet (#4803), so a guest stops short of `sys.boot_completed`: its hardware composer
//! needs the renderer. Without graphics nothing uses the goldfish pipe, as on arm64: the pipe
//! services, adb among them, are on vsock.
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use anyhow::{Context, Result, bail};

use super::machine::{X86Config, start_with};
use crate::config::MachineConfig;
use crate::guest_devices::{self, Slots};
use crate::layout::x86::virtio_slot;
use crate::lifecycle::{Outcome, RETURNING_STEP, StopReason, publish_exits, teardown_step, wait_for_stop};
use crate::pipe::adb::AdbService;
use crate::virtio::VirtioDevice;

/// Boots the machine and blocks until it powers off, resets, faults, or a stop is requested
/// ([`request_stop`](crate::lifecycle::request_stop)`(&stop)`).
pub fn run(mut cfg: MachineConfig, stop: Arc<AtomicBool>) -> Result<Outcome> {
    let started = Instant::now();
    if let Some(what) = unsupported(&cfg) {
        bail!("the x86 board has no {what} yet");
    }
    crate::launch::mark("machine setup started");
    let kernel = std::fs::read(&cfg.kernel).with_context(|| format!("reading {}", cfg.kernel.display()))?;
    crate::launch::mark("kernel loaded");
    let mut slots = guest_devices::empty();
    guest_devices::virtio(&cfg, &mut slots)?;
    guest_devices::input(&cfg, &mut slots);
    let _ = guest_devices::pipes(&cfg, &mut slots, None, None, None);
    let placed = place(slots)?;
    let board = X86Config {
        kernel,
        initrd: cfg.initrd.take(),
        cmdline: std::mem::take(&mut cfg.cmdline),
        ram: cfg.ram_bytes,
        cpus: cfg.cpus,
        high_window: cfg.gpu.is_some(),
        console: std::mem::replace(&mut cfg.console, Box::new(std::io::sink())),
    };
    let verbose = cfg.launched.is_some();
    let running = start_with(board, |board, mem| {
        for (hint, err) in mem.advise(cfg.ram_advice) {
            eprintln!("emu: madvise({hint}) on guest RAM failed, continuing without it: {err}");
        }
        crate::guest_ram::register(mem);
        for (slot, dev) in placed {
            board.add_virtio_pci(slot, dev, mem.clone());
        }
    })?;
    publish_exits(running.cpus());
    crate::launch::mark("vCPUs started (first guest entry)");
    if let Some(launched) = cfg.launched {
        eprintln!(
            "emu: vCPUs started {} ms after launch ({} ms in machine setup)",
            launched.elapsed().as_millis(),
            started.elapsed().as_millis()
        );
    }
    if let Some(adb) = &cfg.adb {
        AdbService::announce_port(adb.port);
    }

    let (reason, _) = wait_for_stop(running.cpus(), &stop);
    // A reset builds a new machine, and with it a new NAT, on the same `redir` table: an `add`
    // meanwhile waits for it, before the old one goes (#3421).
    if matches!(reason, StopReason::Reset) {
        cfg.redirects.detach();
    }
    let exits = running.exits();
    let reason = running.shut_down(reason, &|step| teardown_step(Some(step), verbose));
    teardown_step(Some(RETURNING_STEP), verbose);
    Ok(Outcome { reason, uptime: started.elapsed(), exits, kernel_notifies: 0 })
}

/// What `cfg` asks for that this board doesn't have.
fn unsupported(cfg: &MachineConfig) -> Option<&'static str> {
    if cfg.gpu.is_some() {
        Some("graphics (#4803)")
    } else if cfg.hda.is_some() {
        Some("Intel HDA card")
    } else {
        None
    }
}

/// Each device with its PCI slot, in slot order.
fn place(slots: Slots) -> Result<Vec<(u8, Box<dyn VirtioDevice>)>> {
    let mut placed = Vec::new();
    for (n, dev) in slots.into_iter().enumerate() {
        let Some(dev) = dev else { continue };
        let slot = virtio_slot(n as u32).with_context(|| format!("virtio slot {n} has no place on the x86 board"))?;
        placed.push((slot, dev));
    }
    placed.sort_by_key(|(slot, _)| *slot);
    Ok(placed)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dev(u32);

    impl VirtioDevice for Dev {
        fn device_id(&self) -> u32 {
            self.0
        }
        fn features(&self) -> u64 {
            0
        }
        fn num_queues(&self) -> usize {
            1
        }
        fn read_config(&self, _: u64, _: &mut [u8]) {}
        fn activate(&mut self, _: crate::virtio::Activation) -> Result<(), String> {
            Ok(())
        }
        fn notify(&mut self, _: u16) {}
        fn reset(&mut self) {}
    }

    #[test]
    fn devices_are_placed_in_pci_order_and_one_without_a_place_is_refused() {
        use crate::layout::slots;
        let mut s = guest_devices::empty();
        for n in [slots::VSOCK, slots::VENDOR, slots::SYSTEM, slots::NET] {
            s[n as usize] = Some(Box::new(Dev(n)));
        }
        let placed: Vec<(u8, u32)> = place(s).expect("placed").iter().map(|(slot, d)| (*slot, d.device_id())).collect();
        assert_eq!(placed, [(2, slots::VSOCK), (3, slots::SYSTEM), (7, slots::VENDOR), (11, slots::NET)]);
        let mut s = guest_devices::empty();
        s[0] = Some(Box::new(Dev(0)));
        assert!(place(s).err().expect("refused").to_string().contains("virtio slot 0"));
    }
}
