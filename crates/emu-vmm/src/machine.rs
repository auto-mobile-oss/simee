//! The machine: builds the board, its devices and vCPUs, and runs the guest (Apple silicon, and arm64
//! Linux with KVM).
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use emu_hvf::GuestRam;

use crate::bus::Bus;
use crate::config::MachineConfig;
use crate::graphics::{self, GpuPlace, Renderers, attach_gpu, settled};
use crate::guest_kernel::Release;
use crate::hv::Hypervisor;
use crate::irq::IrqLine;
use crate::layout::*;
use crate::lifecycle::{Outcome, RETURNING_STEP, StopReason, join_threads, limit_teardown, publish_exits, teardown_step, wait_for_stop};
use crate::vcpu::Cpus;
use crate::virtio::Interrupt;
use crate::virtio::mmio::MmioTransport;
use crate::{board, boot, devices, guest_devices, pipe};

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    let _ = sim_core::entropy::fill(&mut b);
    b
}

/// Boots the machine and blocks until it powers off, resets, faults, or a stop is requested.
/// Stop it with [`request_stop`](crate::request_stop)`(&stop)`; setting `stop` alone takes up to `STOP_BACKSTOP`.
/// On an error, an early renderer init ([`start_renderer`](crate::start_renderer)) has finished before this returns.
pub fn run(cfg: MachineConfig, stop: Arc<AtomicBool>) -> Result<Outcome> {
    settled(boot_and_run(cfg, stop))
}

fn boot_and_run(mut cfg: MachineConfig, stop: Arc<AtomicBool>) -> Result<Outcome> {
    let started = Instant::now();
    if cfg.cpus == 0 || cfg.cpus > 16 {
        bail!("cpus must be in 1..=16 (got {})", cfg.cpus);
    }
    crate::launch::mark("machine setup started");
    let vm = Arc::new(Hypervisor::new(cfg.cpus)?);
    vm.use_api_level(cfg.api_level);
    if cfg.launched.is_some() {
        let why = match vm.granule_kib() {
            4 => "",
            _ if cfg!(hv_hvf) => " (4 KiB needs macOS 26: hv_vm_config_set_ipa_granule)",
            _ => " (the host kernel's page size)",
        };
        eprintln!("emu: guest memory granule {} KiB{why}", vm.granule_kib());
    }
    let mem = Arc::new(GuestRam::new(RAM_BASE, cfg.ram_bytes)?);
    for (hint, err) in mem.advise(cfg.ram_advice) {
        eprintln!("emu: madvise({hint}) on guest RAM failed, continuing without it: {err}");
    }
    vm.map_ram(&mem)?;
    crate::guest_ram::register(&mem);
    crate::launch::mark("VM created, guest RAM mapped");
    let gic = vm.create_gic(GIC_DIST_BASE, GIC_REDIST_BASE)?;
    let redist_size = u64::from(cfg.cpus) * 0x2_0000;
    if gic.v2_cpu_iface.is_some() && cfg.cpus > GIC_V2_MAX_CPUS {
        bail!("a GICv2 host can give the guest at most {GIC_V2_MAX_CPUS} vCPUs, not {}", cfg.cpus);
    }
    if gic.v2_cpu_iface.is_none() && gic.redist_base + redist_size > GIC_REDIST_LIMIT || redist_size > gic.redist_region_size {
        bail!("GIC redistributors for {} vCPUs don't fit the memory map", cfg.cpus);
    }
    let max_spi = VIRTIO_MMIO_SPI_BASE + VIRTIO_MMIO_SLOTS;
    if spi_intid(0) < gic.spi_base || spi_intid(max_spi) >= gic.spi_base + gic.spi_count {
        bail!("GIC SPI range {}+{} doesn't cover the board's interrupts", gic.spi_base, gic.spi_count);
    }

    // Kernel, initrd, device tree.
    let t = Instant::now();
    let kernel = boot::load_kernel(&cfg.kernel, &mem, KERNEL_ADDR, INITRD_ADDR, cfg.kernel_cache.as_deref())?;
    let entry = kernel.entry;
    if cfg.launched.is_some() {
        eprintln!("emu: kernel {:?}, {} MiB in {} ms", kernel.source, kernel.len >> 20, t.elapsed().as_millis());
    }
    let release = Release::in_ram(&mem, kernel.entry, kernel.len);
    crate::launch::mark("kernel loaded");
    let initrd = match &cfg.initrd {
        Some(bytes) => {
            if INITRD_ADDR + bytes.len() as u64 > mem.end() {
                bail!("initrd doesn't fit in guest RAM");
            }
            mem.write(INITRD_ADDR, bytes)?;
            Some((INITRD_ADDR, INITRD_ADDR + bytes.len() as u64))
        }
        None => None,
    };
    // The second NIC (`eth1`), and the SD card (`vdf`, after the other disks).
    let card = cfg.disks.iter().map(|d| d.slot).filter(|s| *s == slots::SDCARD);
    let late_slots: Vec<u32> = cfg.net_segment.iter().map(|_| slots::SEGMENT).chain(card).collect();
    let dtb = board::build(&board::BoardInfo {
        cpus: cfg.cpus,
        ram_bytes: cfg.ram_bytes,
        gic_dist: (gic.dist_base, gic.dist_size),
        gic_redist: (gic.redist_base, redist_size),
        gic_v2_cpu: gic.v2_cpu_iface,
        cmdline: &cfg.cmdline,
        initrd,
        virtio_slots: VIRTIO_MMIO_SLOTS,
        late_slots: &late_slots,
        pci: cfg.gpu.is_some() || cfg.hda.is_some(),
        pci_intx: cfg.hda.is_some(),
        goldfish_pipe: cfg.gpu.is_some(),
        rng_seed: random_bytes(),
        kaslr_seed: u64::from_le_bytes(random_bytes()),
    })?;
    if dtb.len() as u64 > DTB_MAX {
        bail!("device tree too large");
    }
    mem.write(DTB_ADDR, &dtb)?;

    // Devices.
    let spi = |n: u32| -> Arc<dyn IrqLine> { vm.spi(spi_intid(n)) };

    let mut bus = Bus::new();
    // Goldfish address space (the ranchu gralloc's host memory) on a PCIe host, with graphics;
    // Intel HDA there too on API 29 to 31, with both where stock has them.
    let mut as_area = None;
    if cfg.gpu.is_some() || cfg.hda.is_some() {
        use devices::pci::{Bar, BarKind, PciFunction, Placed};
        let mut functions = Vec::new();
        if let Some(opts) = cfg.hda {
            use devices::intel_hda::{self, IntelHda};
            functions.push(Placed {
                dev: HDA_DEV,
                function: PciFunction {
                    vendor: intel_hda::VENDOR,
                    device: intel_hda::DEVICE,
                    class: intel_hda::CLASS,
                    bars: vec![(0, Bar { kind: BarKind::Mem32, addr: HDA_REGS, size: intel_hda::BAR_SIZE })],
                },
                irq_pin: 1,
                subsystem: Some(intel_hda::SUBSYSTEM),
            });
            let hda = IntelHda::new(mem.clone(), spi(pci_intx_spi(HDA_DEV, 1)), opts, cfg.sound_tap.clone(), cfg.sound_inject.clone())
                .context("starting the Intel HDA worker")?;
            bus.insert(HDA_REGS, intel_hda::BAR_SIZE, Arc::new(hda));
        }
        if cfg.gpu.is_some() {
            let (dev, regs) = if cfg.hda.is_some() { (GOLDFISH_AS_DEV_STOCK, GOLDFISH_AS_REGS_STOCK) } else { (1, GOLDFISH_AS_REGS) };
            let area = Arc::new(GuestRam::sparse(GOLDFISH_AS_AREA, GOLDFISH_AS_AREA_SIZE)?);
            vm.map_ram(&area)?;
            #[cfg(hv_hvf)]
            vm.use_area(&area);
            functions.push(Placed {
                dev,
                function: PciFunction {
                    vendor: devices::goldfish_as::VENDOR,
                    device: devices::goldfish_as::DEVICE,
                    class: 0x05_00_00,
                    bars: vec![
                        (0, Bar { kind: BarKind::Mem32, addr: regs, size: 0x1000 }),
                        (1, Bar { kind: BarKind::Mem64Prefetch, addr: GOLDFISH_AS_AREA, size: GOLDFISH_AS_AREA_SIZE }),
                    ],
                },
                irq_pin: 0,
                subsystem: None,
            });
            bus.insert(regs, 0x1000, Arc::new(devices::goldfish_as::GoldfishAddressSpace::new(mem.clone(), area.clone())));
            as_area = Some(area);
        }
        bus.insert(PCI_ECAM_BASE, PCI_ECAM_SIZE, devices::pci::PciHost::placed(functions));
    }
    let uart = Arc::new(devices::pl011::Pl011::new(spi(UART_SPI), std::mem::replace(&mut cfg.console, Box::new(std::io::sink()))));
    if let Some(input) = &cfg.console_in {
        input.attach(&uart);
    }
    bus.insert(UART_BASE, PERIPH_SIZE, uart);
    bus.insert(RTC_BASE, PERIPH_SIZE, devices::pl031::Pl031::new(cfg.clock.clone(), spi(RTC_SPI)));
    bus.insert(
        GOLDFISH_BATTERY_BASE,
        PERIPH_SIZE,
        Arc::new(devices::goldfish_battery::GoldfishBattery::new(cfg.battery.clone(), spi(GOLDFISH_BATTERY_SPI))),
    );
    let mut slots = guest_devices::empty();
    guest_devices::virtio(&cfg, &mut slots)?;
    let Renderers { dma: dma_renderer, gpu: gpu_renderer, late: late_gpu } = attach_gpu(
        cfg.gpu.as_ref(),
        cfg.launched.is_some(),
        &mem,
        as_area.as_ref(),
        GpuPlace { shm: (GPU_SHM_BASE, GPU_SHM_SIZE), page: vm.granule_kib() * 1024 },
        &mut slots,
    )?;
    if gpu_renderer.is_some() {
        crate::launch::mark("renderer attached");
    }
    guest_devices::input(&cfg, &mut slots);
    let on_last_ref = cfg.gpu.is_some().then(graphics::release_on_last_ref);
    // The GLES encoder's pipes on API 29–32 images, each to a render channel of its own.
    #[cfg(target_os = "macos")]
    let gl_backend = cfg
        .gpu
        .as_ref()
        .filter(|s| s.pipe_gles)
        .and(gpu_renderer.clone())
        .map(|r| Arc::new(graphics::GlPipes::new(r)) as Arc<dyn pipe::opengles::GlBackend>);
    // Render channels are read out of the macOS renderer's image; `init_renderer` refuses a
    // guest that needs one here.
    #[cfg(not(target_os = "macos"))]
    let gl_backend: Option<Arc<dyn pipe::opengles::GlBackend>> = None;
    if let Some(registry) = guest_devices::pipes(&cfg, release, &mut slots, as_area.as_ref(), on_last_ref, gl_backend) {
        // Graphics pipes never use vsock; they need the goldfish pipe device.
        if cfg.gpu.is_some() {
            let gp = devices::goldfish_pipe::GoldfishPipe::new(mem.clone(), registry, spi(GOLDFISH_PIPE_SPI));
            bus.insert(GOLDFISH_PIPE_BASE, GOLDFISH_PIPE_SIZE, gp);
        }
    }
    if let Some(adb) = &cfg.adb {
        pipe::adb::AdbService::announce_port(adb.port);
    }
    let mut notifies = Vec::new();
    for (i, dev) in slots.into_iter().enumerate() {
        let n = i as u32;
        let irq = Arc::new(Interrupt::new(spi(VIRTIO_MMIO_SPI_BASE + n)));
        let transport = Arc::new(MmioTransport::new(dev, irq, mem.clone()));
        notifies.extend(queue_notifies(&transport, virtio_slot_addr(n)));
        bus.insert(virtio_slot_addr(n), VIRTIO_MMIO_STRIDE, transport);
    }
    vm.serve_notifies(notifies)?;

    let cpus = Arc::new(Cpus::new(bus, cfg.cpus as usize, vm.clone()));
    publish_exits(&cpus);
    // Bound last, so the guest's counter starts near zero at the vCPUs' start, not at setup.
    vm.use_clock(&cfg.clock)?;
    vm.use_profiler(&cfg.profiler, &mem);
    // Unbound however this boot ends, so a failed start doesn't leave a sampler of dead vCPUs.
    let profiler_bound = crate::profile::hub::UnbindOnDrop(&cfg.profiler);
    let threads = vm.start_vcpus(&cpus, entry, DTB_ADDR)?;
    crate::launch::mark("vCPUs started (first guest entry)");
    let late_gpu = match late_gpu.map(|l| l.finish(Arc::downgrade(&cpus), cfg.launched.is_some())).transpose() {
        Ok(handle) => handle,
        Err(e) => {
            // No thread to hand the guest its GPU: stop now rather than leave the guest's driver waiting.
            cpus.request_stop(crate::vcpu::StopReason::Fault(format!("renderer-attach thread: {e}")));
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

    let (reason, _) = wait_for_stop(&cpus, &stop);
    let verbose = cfg.launched.is_some();
    let _limit = limit_teardown(&reason);
    teardown_step(Some("stopping the vCPUs"), verbose);
    cpus.request_stop(reason.clone());
    join_threads(threads, verbose);
    // Done once the renderer is (it waits for nothing else); it holds guest RAM until then.
    let late_dma = late_gpu.and_then(|h| {
        teardown_step(Some("joining renderer-attach"), verbose);
        h.join().ok().flatten()
    });
    drop(profiler_bound);
    let exits = cpus.stats.iter().map(|s| s.snapshot().to_vec()).collect();
    let kernel_notifies = vm.kernel_notifies();
    // Devices (and their worker threads) go first, then the VM, then guest RAM. One device at a
    // time, so a stop that overruns names the one it waits for.
    // A reset builds a new machine, and with it a new NAT, on the same `redir` table: an `add`
    // meanwhile waits for it, before the bus release drops the old one (#3421).
    if matches!(reason, StopReason::Reset) {
        cfg.redirects.detach();
    }
    if let Some(mut c) = Arc::into_inner(cpus) {
        std::mem::take(&mut c.bus).release_each(|name| teardown_step(Some(&format!("releasing {name}")), verbose));
        teardown_step(Some("releasing the vCPUs"), verbose);
    }
    // The renderer's threads outlive the boot: from here they get no address in guest memory, and one
    // still using an address keeps that memory until it is done.
    if let Some(r) = dma_renderer {
        graphics::forget_guest(&r);
    }
    if let Some(r) = late_dma {
        graphics::forget_guest(&r);
    }
    teardown_step(Some("destroying the VM"), verbose);
    drop(vm);
    teardown_step(Some("releasing guest RAM"), verbose);
    drop(as_area);
    drop(mem);
    teardown_step(Some(RETURNING_STEP), verbose);
    if let (StopReason::Reset, Some(spec)) = (&reason, &cfg.gpu) {
        graphics::between_boots(&*spec.display, spec.verbose);
    }
    Ok(Outcome { reason, uptime: started.elapsed(), exits, kernel_notifies })
}

/// QueueNotify for each of `transport`'s queues, at its slot `base`, for the hypervisor to
/// complete in the kernel where it can ([`Hypervisor::serve_notifies`]), but for those the device
/// serves on the vCPU. The notifier holds the
/// transport weakly: devices still go first at teardown.
fn queue_notifies(transport: &Arc<MmioTransport>, base: u64) -> Vec<crate::hv::QueueNotify> {
    (0..transport.queue_count() as u32)
        .filter(|&q| !transport.serves_inline(q as u16))
        .map(|q| {
            let t = Arc::downgrade(transport);
            crate::hv::QueueNotify {
                addr: base + crate::virtio::mmio::QUEUE_NOTIFY,
                value: Some(q),
                bell: transport.doorbell(q as u16),
                on: Arc::new(move || {
                    if let Some(t) = t.upgrade() {
                        t.queue_notify(q);
                    }
                }),
            }
        })
        .collect()
}
