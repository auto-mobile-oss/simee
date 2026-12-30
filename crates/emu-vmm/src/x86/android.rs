//! An Android guest on the x86 board: [`run`] takes the same [`MachineConfig`] as the arm64
//! machine's and puts the same devices (`guest_devices`) behind virtio-pci functions, at the
//! slots stock's board and emu's own table give them ([`layout::x86`](crate::layout::x86)).
//!
//! With graphics (`crate::graphics`, in this process) the board also has the goldfish address
//! space, a PCI function, and the goldfish pipe, a platform device in an ACPI table. The GPU's
//! memory and the address space's area are in the PCI window above RAM ([`HighWindow`]).
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use anyhow::{Context, Result};
use emu_hvf::GuestRam;

use super::layout::{
    AS_AREA_LEN, GOLDFISH_AS_SLOT, GOLDFISH_BATTERY_BASE, GOLDFISH_BATTERY_GSI, GOLDFISH_PIPE_BASE, GOLDFISH_PIPE_GSI, GPU_SHM_LEN,
    HDA_SLOT, HighWindow, PAGE,
};
use super::machine::{Board, Host, X86Config, start_on};
use crate::acpi::{fixed_goldfish_battery_ssdt, fixed_goldfish_pipe_ssdt};
use crate::config::MachineConfig;
use crate::devices::goldfish_as::GoldfishAddressSpace;
use crate::devices::goldfish_battery::GoldfishBattery;
use crate::devices::goldfish_pipe::GoldfishPipe;
use crate::devices::intel_hda::IntelHda;
use crate::graphics::{self, GpuPlace, Renderers};
use crate::guest_devices::{self, Slots};
use crate::guest_kernel::Release;
use crate::hv::QueueNotify;
use crate::hv::x86::{Cpu, Hypervisor};
use crate::layout::x86::virtio_slot;
use crate::layout::{GOLDFISH_PIPE_SIZE, PERIPH_SIZE};
use crate::lifecycle::{Outcome, RETURNING_STEP, StopReason, join_threads, limit_teardown, publish_exits, teardown_step, wait_for_stop};
use crate::pipe::adb::AdbService;
use crate::virtio::VirtioDevice;
use crate::virtio::pci::VirtioPci;

/// Boots the machine and blocks until it powers off, resets, faults, or a stop is requested
/// ([`request_stop`](crate::lifecycle::request_stop)`(&stop)`). On an error, an early renderer init
/// ([`start_renderer`](crate::start_renderer)) has finished before this returns.
pub fn run(cfg: MachineConfig, stop: Arc<AtomicBool>) -> Result<Outcome> {
    run_on(Cpu::Kvm, cfg, stop)
}

/// [`run`], with the guest's CPU chosen by the caller.
pub fn run_on(cpu: Cpu, cfg: MachineConfig, stop: Arc<AtomicBool>) -> Result<Outcome> {
    graphics::settled(boot_and_run(cpu, cfg, stop))
}

fn boot_and_run(cpu: Cpu, mut cfg: MachineConfig, stop: Arc<AtomicBool>) -> Result<Outcome> {
    let started = Instant::now();
    crate::launch::mark("machine setup started");
    let kernel = std::fs::read(&cfg.kernel).with_context(|| format!("reading {}", cfg.kernel.display()))?;
    let release = super::boot::release(&kernel);
    crate::launch::mark("kernel loaded");
    let graphics = cfg.gpu.is_some();
    let board = X86Config {
        kernel,
        initrd: cfg.initrd.take(),
        cmdline: std::mem::take(&mut cfg.cmdline),
        ram: cfg.ram_bytes,
        cpus: cfg.cpus,
        high_window: graphics,
        acpi: std::iter::once(fixed_goldfish_battery_ssdt(GOLDFISH_BATTERY_BASE as u32, PERIPH_SIZE as u32, GOLDFISH_BATTERY_GSI))
            .chain(graphics.then(|| fixed_goldfish_pipe_ssdt(GOLDFISH_PIPE_BASE as u32, GOLDFISH_PIPE_SIZE as u32, GOLDFISH_PIPE_GSI)))
            .collect(),
        console: std::mem::replace(&mut cfg.console, Box::new(std::io::sink())),
        clock: cfg.clock.clone(),
    };
    let verbose = cfg.launched.is_some();
    let mut drawn = Drawn::default();
    // Unbound however this boot ends, a failed start included.
    let profiler_bound = crate::profile::hub::UnbindOnDrop(&cfg.profiler);
    let mut running = start_on(Hypervisor::on(cpu, cfg.cpus)?, board, |board, host| {
        for (hint, err) in host.ram.advise(cfg.ram_advice) {
            eprintln!("emu: madvise({hint}) on guest RAM failed, continuing without it: {err}");
        }
        crate::guest_ram::register(host.ram);
        host.hv.use_profiler(&cfg.profiler, cfg.cpus, host.ram);
        drawn = attach(&cfg, release, board, host)?;
        Ok(())
    })?;
    let Drawn { area, renderers } = drawn;
    publish_exits(running.cpus());
    crate::launch::mark("vCPUs started (first guest entry)");
    let late = match renderers.late.map(|l| l.finish(Arc::downgrade(running.cpus()), verbose)).transpose() {
        Ok(handle) => handle,
        Err(e) => {
            // No thread to hand the guest its GPU: stop now rather than leave the guest's driver waiting.
            running.cpus().request_stop(StopReason::Fault(format!("renderer-attach thread: {e}")));
            None
        }
    };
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
    let _limit = limit_teardown(&reason);
    teardown_step(Some("stopping the vCPUs"), verbose);
    running.stop_threads(reason.clone(), |threads| join_threads(threads, verbose));
    drop(profiler_bound);
    // Done once the renderer is; it holds guest RAM until then.
    let late_dma = late.and_then(|h| {
        teardown_step(Some("joining renderer-attach"), verbose);
        h.join().ok().flatten()
    });
    // A reset builds a new machine, and with it a new NAT, on the same `redir` table: an `add`
    // meanwhile waits for it, before the old one goes (#3421).
    if matches!(reason, StopReason::Reset) {
        cfg.redirects.detach();
    }
    let exits = running.exits();
    let kernel_notifies = running.kernel_notifies();
    if verbose && let Some(line) = running.summary() {
        eprintln!("emu: {line}");
    }
    let reason = running.release(&|step| teardown_step(Some(step), verbose));
    // The devices are gone, but the renderer's threads outlive the boot: from here they get no address
    // in guest memory, and one still using an address keeps that memory until it is done.
    for r in renderers.dma.into_iter().chain(late_dma) {
        graphics::forget_guest(&r);
    }
    let refused = graphics::dma_refusals();
    if verbose && refused > 0 {
        eprintln!("emu: the renderer asked {refused} times for guest RAM to use directly, and got empty memory");
    }
    let no_block = graphics::dma_without_block();
    if verbose && no_block > 0 {
        eprintln!("emu: the renderer looked up {no_block} places in the address space area that no buffer had (any more)");
    }
    drop(area);
    teardown_step(Some(RETURNING_STEP), verbose);
    if let (StopReason::Reset, Some(spec)) = (&reason, &cfg.gpu) {
        graphics::between_boots(&*spec.display, spec.verbose);
    }
    Ok(Outcome { reason, uptime: started.elapsed(), exits, kernel_notifies })
}

/// What graphics leaves the boot: the address space's area, which outlives the machine it is
/// mapped into, and the renderer.
#[derive(Default)]
struct Drawn {
    area: Option<Arc<GuestRam>>,
    renderers: Renderers,
}

/// Every device of the guest, on the board.
fn attach(cfg: &MachineConfig, release: Option<Release>, board: &mut Board, host: &Host) -> Result<Drawn> {
    let area = host.high.map(|w| address_space(board, host, w)).transpose()?;
    let mut slots = guest_devices::empty();
    guest_devices::virtio(cfg, &mut slots)?;
    let gpu = host.high.map_or(0, |w| w.gpu);
    let place = GpuPlace { shm: (gpu, GPU_SHM_LEN), page: PAGE as u32 };
    let renderers = graphics::attach_gpu(cfg.gpu.as_ref(), cfg.launched.is_some(), host.ram, area.as_ref(), place, &mut slots)?;
    if renderers.gpu.is_some() {
        crate::launch::mark("renderer attached");
    }
    let battery = GoldfishBattery::new(cfg.battery.clone(), board.ioapic.gsi(GOLDFISH_BATTERY_GSI));
    board.mmio.insert(GOLDFISH_BATTERY_BASE, PERIPH_SIZE, Arc::new(battery));
    if let Some(opts) = cfg.hda {
        let card = |irq| IntelHda::new(host.ram.clone(), irq, opts, cfg.sound_tap.clone(), cfg.sound_inject.clone());
        board.add_hda(HDA_SLOT, card).context("starting the Intel HDA worker")?;
    }
    guest_devices::input(cfg, &mut slots);
    let on_last_ref = cfg.gpu.is_some().then(graphics::release_on_last_ref);
    let gl_backend = graphics::gl_pipes(cfg.gpu.as_ref(), renderers.gpu.as_ref());
    // Without graphics nothing opens the goldfish pipe: the services, adb among them, are on vsock.
    if let Some(registry) = guest_devices::pipes(cfg, release, &mut slots, area.as_ref(), on_last_ref, gl_backend)
        && cfg.gpu.is_some()
    {
        let pipe = GoldfishPipe::new(host.ram.clone(), registry, board.ioapic.gsi(GOLDFISH_PIPE_GSI));
        board.mmio.insert(GOLDFISH_PIPE_BASE, GOLDFISH_PIPE_SIZE, pipe);
    }
    let mut doorbells = Vec::new();
    for (slot, dev) in place_all(slots)? {
        doorbells.extend(queue_doorbells(&board.add_virtio_pci(slot, dev, host.ram.clone())));
    }
    host.hv.serve_notifies(doorbells)?;
    Ok(Drawn { area, renderers })
}

/// The doorbells of `f`'s that the kernel can ring itself, waking the device's own thread (disks, networks
/// and the GPU). The rest exit: handing them to a thread that then tells the device costs the host more
/// than the exit, and a boot about 2% (#4806). It holds the function weakly: devices still go first at
/// teardown.
fn queue_doorbells(f: &Arc<VirtioPci>) -> Vec<QueueNotify> {
    (0..f.queue_count() as u16)
        .filter_map(|q| {
            let bell = f.doorbell(q)?;
            let weak = Arc::downgrade(f);
            Some(QueueNotify {
                addr: f.notify_address(q),
                value: None,
                bell: Some(bell),
                on: Arc::new(move || {
                    if let Some(f) = weak.upgrade() {
                        f.queue_notify(u32::from(q));
                    }
                }),
            })
        })
        .collect()
}

/// The goldfish address space (the ranchu gralloc's host memory), its area mapped into the guest.
fn address_space(board: &mut Board, host: &Host, window: HighWindow) -> Result<Arc<GuestRam>> {
    let area = Arc::new(GuestRam::sparse(window.area, AS_AREA_LEN)?);
    host.hv.map_ram(&area).context("mapping the goldfish address space")?;
    let dev = Arc::new(GoldfishAddressSpace::new(host.ram.clone(), area.clone()));
    board.add_address_space(GOLDFISH_AS_SLOT, dev, (window.area, AS_AREA_LEN));
    Ok(area)
}

/// Each device with its PCI slot, in slot order.
fn place_all(slots: Slots) -> Result<Vec<(u8, Box<dyn VirtioDevice>)>> {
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
        let placed: Vec<(u8, u32)> = place_all(s).expect("placed").iter().map(|(slot, d)| (*slot, d.device_id())).collect();
        assert_eq!(placed, [(2, slots::VSOCK), (3, slots::SYSTEM), (7, slots::VENDOR), (11, slots::NET)]);
        let mut s = guest_devices::empty();
        s[0] = Some(Box::new(Dev(0)));
        assert!(place_all(s).err().expect("refused").to_string().contains("virtio slot 0"));
    }
}
