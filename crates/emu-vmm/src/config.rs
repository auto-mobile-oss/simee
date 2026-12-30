//! What a machine boots and gets ([`MachineConfig`]), whichever board it is.
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::disk::DiskSpec;
use crate::virtio::input::Inputs;
use crate::{devices, pipe, telephony, virtio};

/// Host GPU rendering through gfxstream.
pub struct GpuSpec {
    /// The renderer's `lib64` (holds the backend, `emu_gfxstream::BACKEND`): the SDK's `emulator/lib64`
    /// or `<sdk>/simee/renderer/<revision>/lib64`.
    pub lib64: PathBuf,
    pub width: u32,
    pub height: u32,
    pub verbose: bool,
    pub display: Arc<dyn crate::display::DisplaySink>,
    /// The guest's GLES is ANGLE on its Vulkan, so the renderer can run without a GL backend
    /// (see `init_renderer`).
    pub vulkan_only: bool,
    /// Offer a graphics queue family with more than one queue (gfxstream's VulkanVirtualQueue),
    /// which HWUI on Vulkan asserts: for ANGLE guests on images that advertise the feature (the
    /// ones emu gives `skiavk`).
    pub virtual_queue: bool,
    /// The guest's GLES encoder talks over the goldfish `opengles` pipe (API 29 to 32 images,
    /// `gltransport=pipe`): the board has no virtio-gpu (API 29–30 kernels' driver oopses on
    /// it, API 31–32's codec service may not open it, and stock gives none of them one), each
    /// pipe gets a render channel of its own, and the renderer offers none of the
    /// virtio-gpu-only extensions.
    pub pipe_gles: bool,
    /// Renderer features the image's own feature list asks for, by gfxstream name (`YuvCache`;
    /// `sim_core::image_features::renderer_features`), each turned on as stock does.
    pub image_features: Vec<&'static str>,
    /// Renderer features to turn off because the image's list leaves them out
    /// (`sim_core::image_features::renderer_features_off`).
    pub features_off: Vec<&'static str>,
    /// Renderer features the project pins (`VulkanExternalMemoryMode:DmaBuf`), over the ones above; `EMU_RENDERER_FEATURES` wins.
    pub pinned_features: Option<String>,
    /// How the guest maps Vulkan memory.
    pub vulkan_maps: VulkanMaps,
    /// `-gpu metal`: posted frames are also copied on the GPU into shared IOSurfaces for clients
    /// that take them (`emu_gfxstream::metal`, issue #356), besides being read back. macOS only.
    pub metal_present: bool,
    /// The guest composer's vsync rate (`hw.lcd.vsync`): a Vulkan-only renderer's post notices
    /// expect a post once per frame of it.
    pub vsync_hz: u32,
    /// The pages the guest maps the renderer's memory in.
    pub pages: emu_gfxstream::capset::GuestPages,
}

/// How a guest's Vulkan driver gets at host-visible memory: through a block of the goldfish address
/// space, where the renderer has to put its pages (`GlDirectMem`), or through a virtio-gpu blob.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VulkanMaps {
    /// Blobs, whatever the renderer offers: API 35 and newer.
    #[default]
    Blobs,
    /// A block when the renderer offers `GlDirectMem`, else blobs: API 34.
    BlocksOrBlobs,
    /// A block when the renderer offers `GlDirectMem`, else a blob whose size the guest asks the
    /// renderer for: API 33. Google's 37.3.10 and older fork releases leave that size at 0, and the
    /// guest's `vkAllocateMemory` then aborts the app (#5317), so with them it stays with blocks.
    BlocksOrSizedBlobs,
    /// Blocks: API 32 and older.
    Blocks,
}

impl VulkanMaps {
    /// Of an image's API level; one that says none is taken as new.
    pub fn of_api(api: Option<u32>) -> VulkanMaps {
        match api {
            Some(..=32) => VulkanMaps::Blocks,
            Some(33) => VulkanMaps::BlocksOrSizedBlobs,
            Some(34) => VulkanMaps::BlocksOrBlobs,
            _ => VulkanMaps::Blobs,
        }
    }
}

/// A machine to boot: the kernel, the disks and what every device is connected to.
pub struct MachineConfig {
    pub cpus: u32,
    /// The image's Android API level; sets whether the guest sees BTI (`None` hides it).
    pub api_level: Option<u32>,
    pub ram_bytes: u64,
    pub kernel: PathBuf,
    /// Where an inflated gzip kernel is cached between launches (none: inflate every launch).
    pub kernel_cache: Option<PathBuf>,
    /// Initrd bytes, bootconfig already appended.
    pub initrd: Option<Vec<u8>>,
    pub cmdline: String,
    pub disks: Vec<DiskSpec>,
    /// Whether the guest's flushes of persistent disks reach the drive (`-disk-cache`), now: it may change while it runs.
    pub disk_fsync: Arc<std::sync::atomic::AtomicBool>,
    /// The disks whose writes wait for space on the host (console `disk status`).
    pub disk_waits: Arc<crate::virtio::blk::Waits>,
    pub rng: bool,
    /// virtio-balloon with free page reporting (`-balloon`; not on the stock board), and the
    /// host's handle on it.
    pub balloon: Option<Arc<virtio::balloon::Control>>,
    /// Host `madvise` hints for guest RAM (`-thp`, `-ksm`; Linux KVM only).
    pub ram_advice: emu_hvf::RamAdvice,
    /// The host TCP port bridged to the guest's adbd (stock: console port + 1), bound by the
    /// caller once and kept across guest resets.
    pub adb: Option<Arc<pipe::adb::AdbListener>>,
    pub gpu: Option<GpuSpec>,
    /// Served to the guest's `qemu-props` over the `qemud:boot-properties` pipe.
    pub boot_props: Vec<(String, String)>,
    /// Guest notifications over `QemuMiscPipe` (`bootcomplete`, `heartbeat`).
    pub on_guest_event: Option<pipe::misc::GuestEvent>,
    /// Live sensor values (served over `qemud:sensors`, changed by the console).
    pub sensors: Arc<pipe::sensors::Sensors>,
    /// Shared clipboard (served over the `clipboard` pipe).
    pub clipboard: Arc<pipe::clipboard::Clipboard>,
    /// Fingerprint sensor events (console `finger touch|remove`).
    pub fingerprint: Arc<pipe::fingerprint::Fingerprint>,
    /// GNSS position (console `geo fix`), streamed over `qemud:gps`.
    pub gps: Arc<pipe::gps::Gps>,
    /// Battery and AC state (console `power`).
    pub battery: Arc<devices::goldfish_battery::Battery>,
    /// The guest's clock (console `clock`), bound to this boot's vCPUs where the backend
    /// drives it (`Hypervisor::use_clock`), and read by the RTC.
    pub clock: Arc<crate::clock::GuestClock>,
    /// The whole-system profiler (console `profile`), bound to this boot's vCPUs where the
    /// backend samples them (`Hypervisor::use_profiler`).
    pub profiler: Arc<crate::profile::hub::Hub>,
    /// The modem on the `modem` vport (console `sms`, `gsm`).
    pub telephony: Arc<telephony::Telephony>,
    /// The `bluetooth` port's bridge to a netsimd (#435); `None` for the built-in controller.
    pub bt_netsim: Option<Arc<crate::bt::netsim::Link>>,
    /// The `uwb` port is a plain named port, not a console (images whose HAL opens `/dev/uwb0`,
    /// `emu_avd::uwb_serial_port`); false: hvc2, as through API 37.
    pub uwb_serial: bool,
    /// The console's network conditions: the guest's NAT shapes its traffic by them, live.
    pub network: Arc<Mutex<sim_core::network::Conditions>>,
    /// When each TCP connection through the guest's NATs started: the console's `network flows`.
    pub nat_flows: Arc<Mutex<sim_core::network::NatFlows>>,
    /// The console's `redir` table: host ports eth0's NAT forwards to the guest (#3149).
    pub redirects: Arc<crate::net::redirect::Redirects>,
    /// The Unix socket eth0's NAT sends the guest's `10.0.2.2:41000` to ([`crate::net::Config::sdk_socket`]).
    pub sdk_socket: Option<std::path::PathBuf>,
    /// `net-segment` (#539): a second NIC, `eth1`, on a link subnet whose frames are relayed to
    /// the other members' emu processes. `None`: the guest has the NAT's `eth0` alone.
    pub net_segment: Option<emu_proto::segment::SegmentSpec>,
    /// eth0 and its NAT; false (`-no-ethernet`): the guest has Wi-Fi alone.
    pub ethernet: bool,
    /// Wi-Fi (#836): a mac80211_hwsim radio whose `wlan0` associates with an access point,
    /// "AndroidWifi", in front of a second NAT.
    pub wifi: bool,
    /// The vehicle HAL channel (`qemud:car`, console `car`). Like stock, only for car images;
    /// other guests asking for the pipe are refused.
    pub car: Option<Arc<pipe::car::Car>>,
    /// The virtio-snd card (ALSA card 0) and what it may do on the host.
    pub sound: Option<crate::audio::Options>,
    /// Intel HDA instead (API 29 to 31, which don't enable `VirtioSndCard`; #2269, #2094), on the
    /// PCIe host where stock has it, and what it may do on the host. Shares the tap and injection.
    pub hda: Option<crate::audio::Options>,
    /// The tap on the card's playback (console `audio capture`).
    pub sound_tap: Arc<crate::audio::tap::Tap>,
    /// Audio injected into the card's capture (gRPC `injectAudio`).
    pub sound_inject: Arc<crate::audio::inject::Inject>,
    /// Touchscreen size; enables the virtio-input touchscreen, keyboard and rotary devices.
    pub input: Option<(u32, u32)>,
    /// With `input`: a multi-touch screen (false for `hw.screen=no-touch`, TV's).
    pub touch_screen: bool,
    /// With `input`: a touchpad of this many units (`hw.touchpad0`).
    pub touchpad: Option<(u32, u32)>,
    /// With `input`: a stylus device (`hw.stylus`).
    pub stylus: bool,
    /// With `input`: the dual-mode mouse (Android XR headsets' `VirtioDualModeMouse`).
    pub dual_mode_mouse: bool,
    /// Android XR: the `qemud:xr_service` link (console `xr`).
    pub xr: Option<Arc<pipe::xr::Xr>>,
    /// Receives the input handles of this run (they change when the guest reboots).
    pub on_input: Option<Arc<dyn Fn(Inputs) + Send + Sync>>,
    /// Where guest console (PL011) output goes.
    pub console: Box<dyn Write + Send>,
    /// `-shell`: host input for the guest console (arm64's PL011; x86 boards don't read it).
    pub console_in: Option<Arc<devices::pl011::ConsoleIn>>,
    /// Where the guest's `goldfish-logcat` stream (`/dev/hvc1`) goes; None discards it, as
    /// stock's null chardev does without `-logcat`. A spool, so a slow destination drops output
    /// rather than stalling the console worker (which also serves `modem`).
    pub logcat: Option<virtio::console::Spool>,
    /// The number of the plain port the guest's log service writes to (`emu_avd::log_port`), feeding `logcat` as `/dev/hvc1`
    /// does, which the service falls back to. None: it writes to `/dev/hvc1`.
    pub log_port: Option<u32>,
    /// When the process started; set, `run` prints launch timings (kernel load, renderer wait,
    /// first vCPU start) on stderr (`-verbose`).
    pub launched: Option<Instant>,
}
