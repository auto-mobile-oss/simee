//! The devices a guest gets from a [`MachineConfig`], for either board: its virtio devices by
//! [`slots`] number, and the services on its pipes. A board decides where each goes and builds only
//! the devices that are its own (interrupt controller, serial port, clocks, PCI host).
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use emu_hvf::GuestRam;

use crate::config::MachineConfig;
use crate::disk::DiskMode;
use crate::guest_kernel::{Release, vsock_window};
use crate::layout::{VIRTIO_MMIO_SLOTS, slots};
use crate::virtio::input::Inputs;
use crate::{devices, disk, pipe, virtio};

/// A virtio device or none for each [`slots`] number.
pub(crate) type Slots = Vec<Option<Box<dyn virtio::VirtioDevice>>>;

pub(crate) fn empty() -> Slots {
    (0..VIRTIO_MMIO_SLOTS).map(|_| None).collect()
}

/// Everything but the GPU, which waits for the renderer, the [`input`] devices and vsock ([`pipes`]).
pub(crate) fn virtio(cfg: &MachineConfig, slots: &mut Slots) -> Result<()> {
    for d in &cfg.disks {
        let disk = match d.mode {
            DiskMode::Persistent => disk::Disk::persistent(d.file()).and_then(|mut disk| {
                disk.set_fsync(cfg.disk_fsync.clone());
                // `-writable-system`'s copy (#3593): the patch reads over it, never written to it.
                for (offset, data) in d.patch.iter().flat_map(|p| p.iter()) {
                    disk.shadow(*offset, data)?;
                }
                Ok(disk)
            }),
            DiskMode::Ephemeral => disk::Disk::ephemeral(d.file()).and_then(|mut disk| {
                for (offset, data) in d.patch.iter().flat_map(|p| p.iter()) {
                    disk.preload(*offset, data)?;
                }
                Ok(disk)
            }),
        }
        .with_context(|| format!("opening {}", d.path.display()))?;
        let slot = slots.get_mut(d.slot as usize).with_context(|| format!("virtio slot {} out of range", d.slot))?;
        *slot = Some(Box::new(virtio::blk::Blk::new(disk, d.serial.clone()).report(&d.path, cfg.disk_waits.clone())));
    }
    crate::launch::mark("disks opened");
    {
        // Port 0 is the console port (hvc0); named ports follow (qemu-props publishes them as
        // vendor.qemu.vport.<name>); the unnamed port 2 becomes hvc1, logcat's (init.ranchu.rc's
        // goldfish-logcat runs `logcat -f /dev/hvc1` and restarted every ~5 s without it).
        use virtio::console::{Console, LogPort, PortBackend, PortSpec, Sink, Writer};
        let logcat: Box<dyn PortBackend> = match cfg.logcat.clone() {
            Some(w) => Box::new(Writer(w)),
            None => Box::new(Sink),
        };
        let ports = vec![
            PortSpec { name: String::new(), backend: Box::new(Sink) },
            PortSpec { name: "modem".into(), backend: cfg.telephony.backend() },
            PortSpec { name: String::new(), backend: logcat },
            // A named console port, so the guest's third console (hvc2), where the UWB HAL looks;
            // a plain named port for images whose HAL opens `/dev/uwb0` (the port's vport).
            PortSpec { name: "uwb".into(), backend: Box::new(crate::bt::UwbPort::new(cfg.uwb_serial)) },
            // Stable per AVD: its disks' paths. Bridged to netsimd when the device joined one.
            PortSpec {
                name: "bluetooth".into(),
                backend: crate::bt::bluetooth_backend(
                    cfg.bt_netsim.as_ref(),
                    crate::bt::address_for_disks(cfg.disks.iter().map(|d| d.path.as_path())),
                ),
            },
        ];
        let log = cfg.log_port.zip(cfg.logcat.clone()).map(|(number, out)| (number, LogPort(out)));
        let (vcon, handles) = Console::with_log_port(ports, log);
        if let Some(h) = handles.get(1) {
            cfg.telephony.attach(h.clone());
        }
        if let (Some(link), Some(h)) = (&cfg.bt_netsim, handles.get(4)) {
            link.attach(Arc::new(h.clone()));
        }
        slots[slots::VPORTS as usize] = Some(Box::new(vcon));
    }
    if cfg.rng {
        slots[slots::RNG as usize] = Some(Box::new(virtio::rng::Rng::new()));
    }
    if let Some(control) = &cfg.balloon {
        slots[slots::BALLOON as usize] = Some(Box::new(virtio::balloon::Balloon::new(control.clone())));
    }
    // eth0, which the radio HAL configures from the modem's data-call reply, behind the
    // user-mode NAT (10.0.2.2 the host's loopback, 10.0.2.3 its resolver). `EMU_NET=link`: the
    // link alone, to measure what the NAT costs (scripts/net-bench.sh).
    let net: Box<dyn virtio::net::Backend> = if std::env::var("EMU_NET").is_ok_and(|v| v == "link") {
        cfg.redirects.no_nat();
        Box::new(virtio::net::LinkOnly)
    } else {
        nat(
            &cfg.network,
            &cfg.nat_flows,
            crate::net::Config {
                data_off: Some(cfg.telephony.data_gate()),
                redirects: Some(cfg.redirects.clone()),
                sdk_socket: cfg.sdk_socket.clone(),
                ..Default::default()
            },
            cfg.wifi,
            "net",
            "the network is link only",
        )
    };
    if cfg.ethernet {
        slots[slots::NET as usize] = Some(Box::new(virtio::net::Net::new(net)));
    } else {
        cfg.redirects.no_nat();
    }
    // Wi-Fi: the radio, its access point and the AP's own NAT, which gets the Wi-Fi network's
    // address (10.0.2.16, from the AP's DHCP) on the same 10.0.2.0/24 as eth0's.
    if cfg.wifi {
        slots[slots::WIFI as usize] = Some(Box::new(virtio::wifi::Wifi::new(nat(
            &cfg.network,
            &cfg.nat_flows,
            crate::net::Config { sdk_socket: cfg.sdk_socket.clone(), dhcp: None, ..Default::default() },
            true,
            "wifi",
            "wlan0 associates but reaches nothing",
        ))));
    }
    // The segment's NIC, a second virtio-net: no NAT, no gateway, only the other members.
    if let Some(spec) = &cfg.net_segment {
        match crate::net::segment::SegmentPort::open(spec) {
            Ok(port) => {
                slots[slots::SEGMENT as usize] = Some(Box::new(virtio::net::Net::with_mac(spec.mac(), Box::new(port))));
                eprintln!("emu: net-segment: member {} of {} at {}", spec.member, spec.dir.display(), spec.ip());
            }
            Err(e) => eprintln!("emu: net-segment: not joined ({e}); the guest has no second NIC"),
        }
    }
    if let Some(opts) = cfg.sound {
        slots[slots::SOUND as usize] =
            Some(Box::new(virtio::snd::Snd::with_tap(opts, cfg.sound_tap.clone()).with_inject(cfg.sound_inject.clone())));
    }
    Ok(())
}

/// The touchscreen, keyboard and the other input devices of a guest with a display, whose host
/// handles go to [`MachineConfig::on_input`].
pub(crate) fn input(cfg: &MachineConfig, slots: &mut Slots) {
    if let Some((w, h)) = cfg.input {
        use virtio::input::{Input, Kind};
        let th = cfg.touch_screen.then(|| {
            let (touch, th) = Input::new(Kind::Touch { width: w, height: h, screen: true }, "virtio_input_multi_touch_1");
            slots[slots::TOUCH as usize] = Some(Box::new(touch));
            th.waking(&cfg.clock)
        });
        let (kbd, kh) = Input::new(Kind::Keyboard, virtio::input::KEYBOARD_NAME);
        let (rot, rh) = Input::new(Kind::Rotary, "virtio_input_rotary");
        slots[slots::KEYBOARD as usize] = Some(Box::new(kbd));
        slots[slots::ROTARY as usize] = Some(Box::new(rot));
        let mouse = cfg.dual_mode_mouse.then(|| {
            let (mouse, mh) = Input::new(Kind::DualModeMouse, virtio::input::DUAL_MODE_MOUSE_NAME);
            slots[slots::MOUSE as usize] = Some(Box::new(mouse));
            mh.waking(&cfg.clock)
        });
        let touchpad = cfg.touchpad.map(|(tw, th)| {
            let (pad, ph) = Input::new(Kind::Touch { width: tw, height: th, screen: false }, virtio::input::TOUCHPAD_NAME);
            slots[slots::TOUCHPAD as usize] = Some(Box::new(pad));
            ph.waking(&cfg.clock)
        });
        let stylus = cfg.stylus.then(|| {
            let (pen, sh) = Input::new(Kind::Stylus { width: w, height: h }, virtio::input::STYLUS_NAME);
            slots[slots::STYLUS as usize] = Some(Box::new(pen));
            sh.waking(&cfg.clock)
        });
        if let Some(cb) = &cfg.on_input {
            cb(Inputs {
                screen: (w, h),
                touch: th,
                keyboard: kh.waking(&cfg.clock),
                rotary: rh.waking(&cfg.clock),
                mouse,
                touchpad,
                stylus,
            });
        }
    }
}

/// The pipe services and the vsock device that carries them, with adb, for a guest with this `kernel`; `None` without adb. The
/// board also puts them behind a goldfish pipe where the guest looks for one, and announces adb's
/// port once its devices are in place.
pub(crate) fn pipes(
    cfg: &MachineConfig,
    kernel: Option<Release>,
    slots: &mut Slots,
    as_area: Option<&Arc<GuestRam>>,
    on_last_ref: Option<devices::goldfish_pipe::OnLastRef>,
    gl_backend: Option<Arc<dyn pipe::opengles::GlBackend>>,
) -> Option<Arc<pipe::PipeRegistry>> {
    let adb = cfg.adb.as_ref()?;
    let (events, rx) = virtio::vsock::event_channel();
    let svc = adb.attach(events.clone());
    let mut registry = pipe::PipeRegistry::default();
    registry.register("qemud:adb", Box::new(svc));
    registry.register("qemud:boot-properties", Box::new(pipe::qemud::BootProperties { props: cfg.boot_props.clone() }));
    registry.register("refcount", Box::new(devices::goldfish_pipe::RefCount { on_last_ref }));
    registry.register("QemuMiscPipe", Box::new(pipe::misc::MiscService { on_event: cfg.on_guest_event.clone() }));
    registry
        .register("qemud:sensors", Box::new(pipe::sensors::SensorService { sensors: cfg.sensors.clone(), clock: Some(cfg.clock.clone()) }));
    registry.register("clipboard", Box::new(pipe::clipboard::ClipboardService { clipboard: cfg.clipboard.clone() }));
    registry.register("qemud:fingerprintlisten", Box::new(pipe::fingerprint::FingerprintService { fingerprint: cfg.fingerprint.clone() }));
    registry.register("qemud:gps", Box::new(pipe::gps::GpsService::new(cfg.gps.clone())));
    if let Some(xr) = &cfg.xr {
        registry.register("qemud:xr_service", Box::new(pipe::xr::XrService { xr: xr.clone() }));
    }
    if let Some(car) = &cfg.car {
        registry.register("qemud:car", Box::new(pipe::car::CarService { car: car.clone() }));
    }
    registry.register("multidisplay", Box::new(pipe::misc::Silent("multidisplay")));
    registry.register("qemud:camera", Box::new(pipe::camera::CameraService::new(as_area.cloned())));
    if let Some(backend) = &gl_backend {
        registry.register("opengles", Box::new(pipe::opengles::OpenglesService { backend: backend.clone() }));
    }
    registry.register("GLProcessPipe", Box::new(devices::goldfish_pipe::GlProcess::with_backend(gl_backend)));
    // API 30 and older: the reference RIL's modem and `logcat -Q`'s stream, which newer
    // images carry on virtio-console ports.
    registry.register("qemud:gsm", Box::new(pipe::gsm::GsmService { telephony: cfg.telephony.clone() }));
    registry.register("logcat", Box::new(pipe::logcat::LogcatService { out: cfg.logcat.clone() }));
    let registry = Arc::new(registry);
    slots[slots::VSOCK as usize] = Some(Box::new(virtio::vsock::Vsock::new(3, vsock_window(kernel), registry.clone(), events, rx)));
    Some(registry)
}

/// A NAT for one of the guest's networks, sharing the console's conditions; link only if it
/// can't start, recording its connections' starts in `flows`. With Wi-Fi there are two, each taking half the flows one would.
/// `base` carries what differs per network: `data_off`, `redirects` (the console's `redir` table,
/// which eth0's serves) and `sdk_socket` (where the guest's `10.0.2.2:41000` goes, on either).
fn nat(
    network: &Arc<Mutex<sim_core::network::Conditions>>,
    flows: &Arc<Mutex<sim_core::network::NatFlows>>,
    base: crate::net::Config,
    wifi: bool,
    what: &str,
    fallback: &str,
) -> Box<dyn virtio::net::Backend> {
    let limits = crate::net::Limits::shared(if wifi { 2 } else { 1 });
    let redirects = base.redirects.clone();
    match crate::net::Nat::new(crate::net::Config { network: network.clone(), flows: flows.clone(), limits, ..base }) {
        Ok(n) => Box::new(n),
        Err(e) => {
            eprintln!("emu: {what}: no NAT ({e}); {fallback}");
            if let Some(r) = &redirects {
                r.no_nat();
            }
            Box::new(virtio::net::LinkOnly)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::DiskSpec;

    fn config() -> MachineConfig {
        MachineConfig {
            cpus: 1,
            api_level: None,
            ram_bytes: 64 << 20,
            kernel: "kernel".into(),
            kernel_cache: None,
            initrd: None,
            cmdline: String::new(),
            disks: Vec::new(),
            disk_fsync: Default::default(),
            disk_waits: Default::default(),
            rng: false,
            balloon: None,
            ram_advice: Default::default(),
            adb: None,
            gpu: None,
            boot_props: Vec::new(),
            on_guest_event: None,
            sensors: Arc::default(),
            clipboard: Arc::default(),
            fingerprint: Arc::default(),
            gps: Arc::default(),
            battery: Arc::default(),
            clock: Arc::default(),
            profiler: Arc::default(),
            telephony: Arc::default(),
            bt_netsim: None,
            uwb_serial: false,
            network: Arc::default(),
            nat_flows: Arc::default(),
            redirects: Arc::default(),
            ethernet: true,
            sdk_socket: None,
            net_segment: None,
            wifi: false,
            car: None,
            sound: None,
            hda: None,
            sound_tap: Arc::default(),
            sound_inject: Arc::default(),
            input: None,
            touch_screen: false,
            touchpad: None,
            stylus: false,
            dual_mode_mouse: false,
            xr: None,
            on_input: None,
            console: Box::new(std::io::sink()),
            console_in: None,
            logcat: None,
            log_port: None,
            launched: None,
        }
    }

    /// (slot, virtio device ID) of every device `cfg` asks for.
    fn devices_of(cfg: &MachineConfig) -> Vec<(u32, u32)> {
        let mut slots = empty();
        virtio(cfg, &mut slots).expect("devices");
        input(cfg, &mut slots);
        assert_eq!(pipes(cfg, None, &mut slots, None, None, None).is_some(), cfg.adb.is_some());
        slots.iter().zip(0..).filter_map(|(d, n)| Some((n, d.as_ref()?.device_id()))).collect()
    }

    const NET: u32 = virtio::ID_NET;
    const BLOCK: u32 = virtio::ID_BLOCK;
    const CONSOLE: u32 = 3;
    const RNG: u32 = virtio::ID_RNG;
    const INPUT: u32 = 18;
    const VSOCK: u32 = 19;
    const WIFI: u32 = virtio::ID_WIFI;

    #[test]
    fn a_config_that_asks_for_nothing_gets_consoles_and_a_nic() {
        assert_eq!(devices_of(&config()), [(slots::VPORTS, CONSOLE), (slots::NET, NET)]);
    }

    #[test]
    fn without_ethernet_wifi_is_the_only_nic() {
        let nics = |cfg: &MachineConfig| devices_of(cfg).into_iter().filter(|(_, id)| [NET, WIFI].contains(id)).collect::<Vec<_>>();
        assert_eq!(nics(&MachineConfig { wifi: true, ethernet: false, ..config() }), [(slots::WIFI, WIFI)]);
        assert_eq!(nics(&MachineConfig { wifi: true, ..config() }), [(slots::WIFI, WIFI), (slots::NET, NET)]);
    }

    #[test]
    fn each_device_is_in_its_own_slot() {
        let image = std::env::temp_dir().join(format!("simee-guest-devices-{}.img", std::process::id()));
        std::fs::write(&image, vec![0u8; 1 << 20]).expect("image");
        let disk = |slot, serial: &str| DiskSpec {
            slot,
            path: image.clone(),
            made_at: None,
            serial: serial.into(),
            mode: DiskMode::Ephemeral,
            patch: None,
        };
        let handles = Arc::new(Mutex::new(None));
        let seen = handles.clone();
        let cfg = MachineConfig {
            disks: vec![disk(slots::SYSTEM, "system"), disk(slots::VENDOR, "vendor")],
            rng: true,
            wifi: true,
            adb: Some(Arc::new(pipe::adb::AdbListener::bind(0).expect("adb"))),
            input: Some((1080, 2400)),
            touch_screen: true,
            stylus: true,
            on_input: Some(Arc::new(move |i: Inputs| *seen.lock().expect("lock") = Some((i.screen, i.touch.is_some(), i.mouse.is_some())))),
            ..config()
        };
        let got = devices_of(&cfg);
        let _ = std::fs::remove_file(&image);
        assert_eq!(
            got,
            [
                (slots::STYLUS, INPUT),
                (slots::WIFI, WIFI),
                (slots::VPORTS, CONSOLE),
                (slots::TOUCH, INPUT),
                (slots::KEYBOARD, INPUT),
                (slots::ROTARY, INPUT),
                (slots::VSOCK, VSOCK),
                (slots::RNG, RNG),
                (slots::NET, NET),
                (slots::SYSTEM, BLOCK),
                (slots::VENDOR, BLOCK),
            ]
        );
        assert_eq!(*handles.lock().expect("lock"), Some(((1080, 2400), true, false)));
        let missing = MachineConfig { disks: vec![disk(slots::SYSTEM, "system")], ..config() };
        assert!(virtio(&missing, &mut empty()).is_err(), "the image is gone");
    }
}
