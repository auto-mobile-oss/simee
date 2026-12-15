//! The machine: builds the board, its devices and vCPUs, and runs the guest (Apple silicon only).
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use emu_hvf::GuestRam;

use crate::bus::Bus;
use crate::disk::{DiskMode, DiskSpec};
use crate::hv::Hypervisor;
use crate::irq::IrqLine;
use crate::layout::*;
use crate::vcpu::Cpus;
pub use crate::vcpu::StopReason;
use crate::virtio::Interrupt;
use crate::virtio::input::Inputs;
use crate::virtio::mmio::MmioTransport;
use crate::{board, boot, devices, disk, pipe, telephony, virtio};

/// Host GPU rendering through gfxstream.
pub struct GpuSpec {
    /// The renderer's `lib64` (holds `libgfxstream_backend.dylib`): the SDK's `emulator/lib64`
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
    /// `-gpu metal`: posted frames are also copied on the GPU into shared IOSurfaces for clients
    /// that take them (`emu_gfxstream::metal`, issue #356), besides being read back.
    pub metal_present: bool,
    /// The guest composer's vsync rate (`hw.lcd.vsync`): a Vulkan-only renderer's post notices
    /// expect a post once per frame of it.
    pub vsync_hz: u32,
}

#[cfg(target_os = "macos")]
static RENDERER: std::sync::OnceLock<Arc<emu_gfxstream::Renderer>> = std::sync::OnceLock::new();

/// A Vulkan-only renderer's post notices (see `init_renderer`).
#[cfg(target_os = "macos")]
static TICKER: std::sync::OnceLock<Arc<crate::display::PostTicker>> = std::sync::OnceLock::new();

/// Post notices of a Vulkan-only renderer ([`crate::display::PostTicker`]): one per post while
/// the renderer signals fences, and for 50 ms (three frames) after; at most one per guest frame
/// (`GpuSpec::vsync_hz`) while the last post can't be read.
#[cfg(target_os = "macos")]
const POST_NOTICE_TAIL: std::time::Duration = std::time::Duration::from_millis(50);
/// How often the ticker asks the renderer for a new post while fences come: a notice follows its
/// post within this, instead of the fence before it (issue #201).
#[cfg(target_os = "macos")]
const POST_PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1);

#[cfg(target_os = "macos")]
type RendererInit = std::sync::mpsc::Receiver<Result<Arc<emu_gfxstream::Renderer>>>;

/// An initialization [`start_renderer`] began, not yet claimed by [`run`].
#[cfg(target_os = "macos")]
static PENDING: std::sync::Mutex<Option<RendererInit>> = std::sync::Mutex::new(None);

/// Loads and initializes the renderer on its own thread, so the dlopen chain and EGL/GLES/Vulkan
/// setup (hundreds of ms) overlap the rest of the launch; [`run`] waits for it before it creates
/// the GPU device, and an init failure surfaces there as before. Call after the renderer's
/// environment is configured (`emu_gfxstream::configure_environment`). The thread stays parked
/// after init, like the main thread that initialized it before: thread-local EGL state made
/// during init never sees its thread exit.
#[cfg(target_os = "macos")]
pub fn start_renderer(spec: GpuSpec) {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if RENDERER.get().is_some() || pending.is_some() {
        return;
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new().name("renderer-init".into()).spawn(move || {
        let t = Instant::now();
        let r = init_renderer(&spec);
        if spec.verbose {
            eprintln!("emu: renderer initialized in {} ms (off the boot path)", t.elapsed().as_millis());
            crate::launch::mark("renderer initialized");
        }
        let _ = tx.send(r);
        loop {
            std::thread::park();
        }
    });
    if spawned.is_ok() {
        *pending = Some(rx);
    }
}

/// The renderer is process-wide: loaded and initialized once, reused across guest reboots.
/// Claims an init [`start_renderer`] began, or initializes it here.
#[cfg(target_os = "macos")]
fn renderer(spec: &GpuSpec) -> Result<Arc<emu_gfxstream::Renderer>> {
    if let Some(r) = RENDERER.get() {
        return Ok(r.clone());
    }
    let pending = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
    match pending {
        Some(rx) => rx.recv().unwrap_or_else(|_| Err(anyhow::anyhow!("the renderer init thread died"))),
        None => init_renderer(spec),
    }
}

/// Initializes the renderer in `lib64` exactly as a boot would for a guest of that kind (no GL
/// backend with `vulkan_only`, VulkanVirtualQueue with `virtual_queue`), with no guest, and
/// returns how long it took. What the init compiles (ANGLE's Metal shader library, the
/// compositor's pipelines) lands in Metal's shader cache, so the next process's init finds it
/// there (`emu -provision-renderer` warms it this way, in a child per kind). Once per process,
/// like any renderer init; call after `emu_gfxstream::configure_environment`.
#[cfg(target_os = "macos")]
pub fn warm_renderer(lib64: PathBuf, vulkan_only: bool, virtual_queue: bool) -> Result<Duration> {
    let t = Instant::now();
    let spec = GpuSpec {
        lib64,
        width: 720,
        height: 1280,
        verbose: false,
        display: Arc::new(crate::display::FrameStore::default()),
        vulkan_only,
        virtual_queue,
        // Warming is for the virtio-gpu guests (API 33 and newer), not the GLES-pipe ones.
        pipe_gles: false,
        image_features: Vec::new(),
        metal_present: false,
        vsync_hz: 60,
    };
    renderer(&spec)?;
    Ok(t.elapsed())
}

/// Waits out an init [`start_renderer`] began that no boot claimed (a launch that fails before
/// it reaches the GPU), so the process never exits while the renderer is inside dlopen or EGL
/// init. The result is dropped: the launch is failing anyway.
#[cfg(target_os = "macos")]
fn settle_renderer() {
    let pending = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(rx) = pending {
        let _ = rx.recv();
    }
}

/// No renderer exists on this host yet (Linux renderer loading is #55's): nothing to start, so
/// nothing is ever pending.
#[cfg(not(target_os = "macos"))]
pub fn start_renderer(spec: GpuSpec) {
    drop(spec);
}

#[cfg(not(target_os = "macos"))]
fn settle_renderer() {}

/// The renderer features emu turns on (see [`init_renderer`]), with VulkanVirtualQueue when
/// `virtual_queue` ([`GpuSpec::virtual_queue`]), without the virtio-gpu extensions for a
/// [`GpuSpec::pipe_gles`] guest, the guest's Vulkan capped at stock's 1.3.0
/// ([`emu_gfxstream::features::GUEST_VULKAN_MAX_API_VERSION`]), each of `image`'s features
/// ([`GpuSpec::image_features`]), then `extra` overrides.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn renderer_features(virtual_queue: bool, pipe_gles: bool, image: &[&str], extra: Option<&str>) -> String {
    let mut features = String::from("RefCountPipe:enabled,GlDirectMem:enabled,");
    features.push_str(emu_gfxstream::features::GUEST_VULKAN_MAX_API_VERSION);
    if virtual_queue {
        features.push_str(",VulkanVirtualQueue:enabled");
    }
    if pipe_gles {
        // Advertised, these send the guest's gralloc to virtio-gpu blobs
        // (`ANDROID_EMU_virtio_gpu_next`) and its EGL to virtio-gpu fences
        // (`ANDROID_EMU_virtio_gpu_native_sync`), and a pipe guest has no virtio-gpu.
        features.push_str(",VirtioGpuNext:disabled,VirtioGpuNativeSync:disabled");
    } else {
        // API 29's gralloc takes shared slots for its DMA color buffer updates and fails on
        // large ones ("lockAndWriteDma: ERROR: No DMA context bound!"), leaving system_server
        // drawing into buffers that never post until the watchdog kills it. Stock doesn't
        // offer shared slots to these images either; their CPU reads go through the pipe.
        features.push_str(",HasSharedSlotsHostMemoryAllocator:enabled");
    }
    for name in image {
        features.push(',');
        features.push_str(name);
        features.push_str(":enabled");
    }
    if let Some(extra) = extra {
        features.push(',');
        features.push_str(extra);
    }
    features
}

/// Whether the environment asks for a renderer with GL even for a guest on ANGLE:
/// `EMU_GL_COMPOSITION`, `EMU_RENDERER_GL=1` or `EMU_READBACK=gl`. Any of them also switches that
/// guest to GL composition ([`gl_composes`]: a renderer with GL composes with GL unless
/// `EMU_VULKAN_COMPOSITION=1`), so `EMU_RENDERER_GL=1` and `EMU_READBACK=gl` no longer only keep
/// GL beside Vulkan composition.
#[cfg(target_os = "macos")]
fn gl_requested() -> bool {
    std::env::var_os("EMU_GL_COMPOSITION").is_some()
        || std::env::var_os("EMU_RENDERER_GL").is_some()
        // The direct Vulkan readback is turned off, so frames go through GL (see
        // `emu_gfxstream`'s `VkRead::symbols`): the renderer keeps GL, and host ANGLE must too.
        || std::env::var("EMU_READBACK").is_ok_and(|v| v == "gl")
}

/// Whether GL composes the host frames (gfxstream's `VulkanNativeSwapchain` off), as stock does
/// whenever the renderer has GL (guests on the GLES encoder: API 33 and older, API 34 without
/// `GuestAngle`, glasses). Under Vulkan composition the compositor samples each color buffer's
/// Vulkan image, and a YUV buffer the guest uploaded through GL reaches it only by reading the
/// GL planes back with `glGetTexImage`, which the renderer's host ANGLE doesn't offer
/// (`GL_ANGLE_get_image` absent; the read fails with GL_INVALID_OPERATION and leaves zeros): every
/// video frame showed as solid green (0,136,0) on the host while the guest's own composition
/// showed it (#1542). `EMU_VULKAN_COMPOSITION=1` keeps Vulkan composition; a renderer without GL
/// always composes with Vulkan.
///
/// GL composition also needs the renderer's UI-thread tasks run inline
/// ([`emu_gfxstream::Renderer::run_ui_tasks_inline`], tried only when GL would compose): without
/// that the first `rcCompose` waits forever, so a failed install composes with Vulkan instead,
/// and `Err` carries why for the log.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn gl_composes<E: std::fmt::Display>(
    vulkan_only: bool,
    vulkan_asked: bool,
    run_ui_tasks_inline: impl FnOnce() -> std::result::Result<(), E>,
) -> std::result::Result<bool, String> {
    if vulkan_only || vulkan_asked {
        return Ok(false);
    }
    run_ui_tasks_inline().map(|()| true).map_err(|e| e.to_string())
}

/// Whether the renderer in `lib64` will run without GL for a guest on ANGLE (`vulkan_only`, as
/// [`GpuSpec::vulkan_only`]), known before it loads: what `init_renderer` decides, with the
/// renderer's file read in place of the loaded image ([`emu_gfxstream::has_vulkan_readback`]).
/// Nothing draws with the host's GLES then, so a launcher can pick its ANGLE backend for init
/// cost alone while the process is still single-threaded.
#[cfg(target_os = "macos")]
pub fn runs_without_gl(vulkan_only: bool, lib64: &std::path::Path) -> bool {
    vulkan_only && !gl_requested() && emu_gfxstream::has_vulkan_readback(lib64)
}

#[cfg(target_os = "macos")]
fn init_renderer(spec: &GpuSpec) -> Result<Arc<emu_gfxstream::Renderer>> {
    let r = emu_gfxstream::Renderer::load(&spec.lib64).context("loading the gfxstream renderer")?;
    // With a GL backend, every color buffer has a GL texture beside its Vulkan image, and each
    // guest queue submit copies the image into it on the CPU (a Vulkan readback, then
    // glTexSubImage2D, which Apple's driver retiles on the CPU): two full-frame copies per frame,
    // 16 MB each on a 2560x1600 tablet. Guests on ANGLE never read the GL side, so the renderer
    // runs without GL (gfxstream's GuestVulkanOnly). A Pixel Tablet swiping through the app
    // drawer went from 37% janky frames (p90 53 ms) to none (p90 5 ms), and emu from 163% to 62%
    // of a core; see docs/benchmarks.md. Host frames are then read only through the direct
    // Vulkan readback, so a renderer build without it keeps GL. EMU_RENDERER_GL=1 keeps GL anyway.
    let vulkan_only = spec.vulkan_only && !gl_requested() && r.can_read_vulkan_directly();
    let gl_composition = gl_composes(vulkan_only, std::env::var_os("EMU_VULKAN_COMPOSITION").is_some(), || r.run_ui_tasks_inline())
        .unwrap_or_else(|why| {
            eprintln!("emu: composing with Vulkan: GL composition needs the renderer's UI-thread tasks run inline, and {why}");
            false
        });
    let mut flags = emu_gfxstream::flags::USE_EGL | emu_gfxstream::flags::USE_VK;
    if !vulkan_only {
        flags |= emu_gfxstream::flags::USE_GLES;
    }
    if !gl_composition {
        flags |= emu_gfxstream::flags::VULKAN_NATIVE_SWAPCHAIN;
    }
    // What the ranchu gralloc expects of the host:
    // - color buffer lifetimes follow its `refcount` pipes (RefCountPipe); otherwise the
    //   allocator's own release frees buffers SurfaceFlinger and apps are still using;
    // - CPU reads of color buffers (screencap, software readers) by DMA into shared-slot host
    //   memory (`ANDROID_EMU_read_color_buffer_dma` = GlDirectMem + shared slots), resolved
    //   through the DMA translator `run` installs.
    // - for images that advertise it, a graphics queue family with more than one queue
    //   (VulkanVirtualQueue): HWUI on Vulkan (`skiavk`, what those guests draw their UI with on
    //   ANGLE) asserts it and aborts without;
    // - the YUV cache, for images that list `YUVCache` (`GpuSpec::image_features`): the mapper
    //   reads YUV buffers back only through it and aborts without (#1519).
    // EMU_RENDERER_FEATURES adds overrides, e.g. "HostComposition:disabled".
    let features =
        renderer_features(spec.virtual_queue, spec.pipe_gles, &spec.image_features, std::env::var("EMU_RENDERER_FEATURES").ok().as_deref());
    // Without GL there's no post callback: fences wake the ticker, and it notices each change of
    // the posted color buffer (a plain load in the renderer). Host composition cycles through
    // three targets, so each post changes it: on API 36, 888 of 889 frames SurfaceFlinger
    // composited over swipes were noticed, and a tap's changed frame came after 1.4 unchanged
    // readbacks with 8.9 ms of host time (median; p90 24.7) before, none and 6.4 ms (p90 7.9)
    // after (issue #201's tap-to-frame benchmark).
    // Its notices are all at the display's size: each post the probe tells apart is noted at it.
    let (pw, ph) = (spec.width, spec.height);
    let probe: crate::display::PostProbe = Arc::new(move || RENDERER.get().and_then(|r| r.note_post(pw, ph).ok()));
    let ticker = vulkan_only.then(|| {
        let (w, h) = (spec.width, spec.height);
        let probe = Some((probe, POST_PROBE_INTERVAL));
        let frame = std::time::Duration::from_secs_f64(1.0 / f64::from(spec.vsync_hz.max(1)));
        crate::display::PostTicker::start_probed(spec.display.clone(), w, h, frame, POST_NOTICE_TAIL, probe)
    });
    let fences = virtio::gpu::fence_handler();
    if let Some(t) = &ticker {
        let _ = TICKER.set(t.clone());
    }
    let fences: Arc<dyn Fn(emu_gfxstream::Fence) + Send + Sync> = match ticker {
        Some(t) => Arc::new(move |f| {
            fences(f);
            t.poke();
        }),
        None => fences,
    };
    r.init_with_features(spec.width, spec.height, flags, Some(&features), spec.verbose, fences)
        .context("initializing the gfxstream renderer")?;
    // Host composition posts frames to the renderer's display. A post is only a notice: the
    // callback's pixels come from the renderer's GL readback, which is stale under Vulkan
    // composition (and unfilled with async readback), so they're copied only when the renderer
    // can't be read directly. Otherwise the post records the frame's size, and its pixels are
    // read back from the renderer when a stream or screenshot wants them, once per frame.
    let display = spec.display.clone();
    let direct = r.can_read_last_posted();
    if direct {
        display.set_readback(Box::new(|w, h, buf| RENDERER.get().is_some_and(|r| r.read_last_posted_to(w, h, buf).is_ok())));
    }
    if spec.metal_present {
        // Decided before any frame: a GPU that can't alias the renderer's heaps (a VM's
        // paravirtual one) never runs the copy.
        // Under GL composition no Vulkan image holds the composed frame.
        match (direct && !r.gl_composed() && r.can_present_metal(), emu_gfxstream::metal::system_gate()) {
            (true, Ok(())) => display.set_surface_readback(Box::new(|w, h| {
                let s = RENDERER.get()?.last_posted_surface(w, h).ok()??;
                Some(s as Arc<dyn crate::display::SharedSurface>)
            })),
            (true, Err(why)) => eprintln!("emu: -gpu metal: {why}; frames are read back"),
            (false, _) if r.gl_composed() => eprintln!(
                "emu: -gpu metal: GL composition is on; Metal presentation needs Vulkan composition (EMU_VULKAN_COMPOSITION=1); frames are read back"
            ),
            (false, _) => eprintln!("emu: -gpu metal: this renderer has no Metal handle for its color buffers; frames are read back"),
        }
    }
    if vulkan_only {
        return Ok(RENDERER.get_or_init(|| Arc::new(r)).clone());
    }
    let primary = std::sync::atomic::AtomicU32::new(u32::MAX);
    let posted = r.set_post_callback(Box::new(move |f| {
        // The first display that posts is the primary one.
        let _ = primary.compare_exchange(u32::MAX, f.display, std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed);
        if f.display != primary.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        if direct {
            // The buffer this callback is for is still the last posted one (posts are one at a
            // time): noted with its size before the display hears of it.
            if let Some(r) = RENDERER.get() {
                let _ = r.note_post(f.width, f.height);
            }
            display.posted(f.width, f.height);
            return;
        }
        // 0x80E1 = GL_BGRA → virtio-gpu B8G8R8A8 (1); GL_RGBA → R8G8B8A8 (67).
        let format = if f.gl_format == 0x80e1 { 1 } else { 67 };
        if f.top_down {
            display.present(f.width, f.height, f.width * 4, format, f.pixels);
        } else {
            display.present_bottom_up(f.width, f.height, format, f.pixels);
        }
    }));
    if let Err(e) = posted {
        eprintln!("emu: no host frame readback ({e}); screenshots come from the guest only");
    }
    Ok(RENDERER.get_or_init(|| Arc::new(r)).clone())
}

/// A frame the `-gpu metal` path copied into an IOSurface, as the display store holds it.
#[cfg(target_os = "macos")]
impl crate::display::SharedSurface for emu_gfxstream::metal::MetalSurface {
    fn size(&self) -> (u32, u32) {
        emu_gfxstream::metal::MetalSurface::size(self)
    }

    fn mach_port(&self) -> Option<u32> {
        emu_gfxstream::metal::MetalSurface::mach_port(self)
    }
}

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
    /// fsync persistent disks when the guest flushes (`-disk-cache fsync`); default off.
    pub disk_fsync: bool,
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
    /// When the process started; set, `run` prints launch timings (kernel load, renderer wait,
    /// first vCPU start) on stderr (`-verbose`).
    pub launched: Option<Instant>,
}

pub struct Outcome {
    pub reason: StopReason,
    pub uptime: Duration,
    /// Per-vCPU exit counters: (name, count).
    pub exits: Vec<Vec<(&'static str, u64)>>,
    /// virtio QueueNotify stores the hypervisor completed in the kernel (ioeventfd), which never
    /// show up as exits: 0 on Hypervisor.framework, which has no such path.
    pub kernel_notifies: u64,
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    let _ = sim_core::entropy::fill(&mut b);
    b
}

/// The running machine's vCPUs, so [`request_stop`] reaches its stop loop directly instead of
/// the loop polling the flag. One machine per process (Hypervisor.framework allows one VM).
static RUNNING: Mutex<Option<Weak<Cpus>>> = Mutex::new(None);

/// Asks the machine [`run`] is running (or the next one it starts) to stop: sets `stop`, the flag
/// passed to `run`, and wakes the running machine's stop loop. Callable from any thread,
/// including a signal-watching one.
pub fn request_stop(stop: &AtomicBool) {
    stop.store(true, Ordering::SeqCst);
    // The lock is held throughout: the upgraded reference must not outlive the machine's own, or
    // this thread could end up dropping its devices after the VM and RAM. (`Cpus::request_stop`
    // never takes `RUNNING`.)
    let running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(cpus) = running.as_ref().and_then(Weak::upgrade) {
        cpus.request_stop(StopReason::Requested);
    }
}

/// The exit counters of the machine running (or the last one that ran), readable while it tears
/// down: a stop that overruns still reports them ([`exit_counts`]).
static EXIT_STATS: Mutex<Option<Arc<[crate::vcpu::ExitStats]>>> = Mutex::new(None);

/// Per-vCPU exit counters (name, count) of the running or last machine; `None` before any ran.
pub fn exit_counts() -> Option<Vec<Vec<(&'static str, u64)>>> {
    let stats = EXIT_STATS.lock().unwrap_or_else(PoisonError::into_inner).clone()?;
    Some(stats.iter().map(|s| s.snapshot().to_vec()).collect())
}

/// What the teardown is doing and since when ([`teardown_step`]).
static TEARDOWN: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// The last step `boot_and_run` marks: what runs after the machine is released and before
/// the caller takes over, the drops of what the function still holds (the outcome's inputs, the
/// renderer's handles). The caller's next [`teardown_step`] ends it, so a stop that stalls here
/// is named, not reported as "no step".
pub const RETURNING_STEP: &str = "dropping the machine's remaining state";

/// A teardown step that takes longer than this is printed (`-verbose`).
pub const SLOW_TEARDOWN_STEP: Duration = Duration::from_millis(250);

/// Marks the start of teardown step `what` (and so the end of the one before; `None` ends the
/// last). With `verbose`, a step that took over [`SLOW_TEARDOWN_STEP`] is printed.
pub fn teardown_step(what: Option<&str>, verbose: bool) {
    let mut t = TEARDOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((prev, since)) = t.take()
        && verbose
        && since.elapsed() > SLOW_TEARDOWN_STEP
    {
        eprintln!("emu: teardown: {prev} took {} ms", since.elapsed().as_millis());
    }
    *t = what.map(|w| (w.to_owned(), Instant::now()));
}

/// The teardown step under way and how long it has run, if one is.
pub fn teardown_status() -> Option<(String, Duration)> {
    TEARDOWN.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|(w, since)| (w.clone(), since.elapsed()))
}

/// How often the stop loop wakes on its own to look at the flag: a stop set without
/// [`request_stop`] costs at most this long, not a hang.
const STOP_BACKSTOP: Duration = Duration::from_secs(1);

/// Blocks until `cpus` stop: they power off, reset or fault, or a stop is requested.
/// [`request_stop`] wakes it at once; a bare `stop.store(true)` is seen within
/// [`STOP_BACKSTOP`]. Returns the reason and how many times the thread woke (for tests).
fn wait_for_stop(cpus: &Arc<Cpus>, stop: &AtomicBool) -> (StopReason, u32) {
    *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::downgrade(cpus));
    // A request made before the machine was published set the flag without reaching it. (The
    // mutex orders the two: either this sees the flag or `request_stop` saw the machine.)
    if stop.load(Ordering::SeqCst) {
        cpus.request_stop(StopReason::Requested);
    }
    let mut wakes = 0;
    let reason = loop {
        wakes += 1;
        if let Some(r) = cpus.wait_stop(STOP_BACKSTOP) {
            break r;
        }
        if stop.load(Ordering::SeqCst) {
            cpus.request_stop(StopReason::Requested);
        }
    };
    *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = None;
    (reason, wakes)
}

/// Boots the machine and blocks until it powers off, resets, faults, or a stop is requested.
/// Stop it with [`request_stop`]`(&stop)`; setting `stop` alone takes up to `STOP_BACKSTOP`.
/// On an error, an early renderer init ([`start_renderer`]) has finished before this returns.
pub fn run(cfg: MachineConfig, stop: Arc<AtomicBool>) -> Result<Outcome> {
    settled(boot_and_run(cfg, stop))
}

/// `result`, once no renderer init is left mid-flight when it is an error.
fn settled<T>(result: Result<T>) -> Result<T> {
    if result.is_err() {
        settle_renderer();
    }
    result
}

fn boot_and_run(cfg: MachineConfig, stop: Arc<AtomicBool>) -> Result<Outcome> {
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
    let dtb = board::build(&board::BoardInfo {
        cpus: cfg.cpus,
        ram_bytes: cfg.ram_bytes,
        gic_dist: (gic.dist_base, gic.dist_size),
        gic_redist: (gic.redist_base, redist_size),
        gic_v2_cpu: gic.v2_cpu_iface,
        cmdline: &cfg.cmdline,
        initrd,
        virtio_slots: VIRTIO_MMIO_SLOTS,
        late_slot: cfg.net_segment.is_some().then_some(slots::SEGMENT),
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
            let area = Arc::new(GuestRam::new(GOLDFISH_AS_AREA, GOLDFISH_AS_AREA_SIZE)?);
            vm.map_ram(&area)?;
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
    let uart = Arc::new(devices::pl011::Pl011::new(spi(UART_SPI), cfg.console));
    if let Some(input) = &cfg.console_in {
        input.attach(&uart);
    }
    bus.insert(UART_BASE, PERIPH_SIZE, uart);
    bus.insert(RTC_BASE, PERIPH_SIZE, Arc::new(devices::pl031::Pl031::with_clock(cfg.clock.clone())));
    bus.insert(
        GOLDFISH_BATTERY_BASE,
        PERIPH_SIZE,
        Arc::new(devices::goldfish_battery::GoldfishBattery::new(cfg.battery.clone(), spi(GOLDFISH_BATTERY_SPI))),
    );
    let mut slots: Vec<Option<Box<dyn virtio::VirtioDevice>>> = (0..VIRTIO_MMIO_SLOTS).map(|_| None).collect();
    for d in &cfg.disks {
        let disk = match d.mode {
            DiskMode::Persistent => disk::Disk::persistent(&d.path).and_then(|mut disk| {
                disk.set_fsync(cfg.disk_fsync);
                // `-writable-system`'s copy (#3593): the patch reads over it, never written to it.
                for (offset, data) in d.patch.iter().flat_map(|p| p.iter()) {
                    disk.shadow(*offset, data)?;
                }
                Ok(disk)
            }),
            DiskMode::Ephemeral => disk::Disk::ephemeral(&d.path).and_then(|mut disk| {
                for (offset, data) in d.patch.iter().flat_map(|p| p.iter()) {
                    disk.preload(*offset, data)?;
                }
                Ok(disk)
            }),
        }
        .with_context(|| format!("opening {}", d.path.display()))?;
        let slot = slots.get_mut(d.slot as usize).with_context(|| format!("virtio slot {} out of range", d.slot))?;
        *slot = Some(Box::new(virtio::blk::Blk::new(disk, d.serial.clone())));
    }
    crate::launch::mark("disks opened");
    {
        // Port 0 is the console port (hvc0); named ports follow (qemu-props publishes them as
        // vendor.qemu.vport.<name>); the unnamed port 2 becomes hvc1, logcat's (init.ranchu.rc's
        // goldfish-logcat runs `logcat -f /dev/hvc1` and restarted every ~5 s without it).
        use virtio::console::{Console, PortBackend, PortSpec, Sink, Writer};
        let logcat: Box<dyn PortBackend> = match cfg.logcat.clone() {
            Some(w) => Box::new(Writer(w)),
            None => Box::new(Sink),
        };
        let (vcon, handles) = Console::new(vec![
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
        ]);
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
    slots[slots::NET as usize] = Some(Box::new(virtio::net::Net::new(net)));
    // Wi-Fi: the radio, its access point and the AP's own NAT, which gets the Wi-Fi network's
    // address (10.0.2.16, from the AP's DHCP) on the same 10.0.2.0/24 as eth0's.
    if cfg.wifi {
        slots[slots::WIFI as usize] = Some(Box::new(virtio::wifi::Wifi::new(nat(
            &cfg.network,
            &cfg.nat_flows,
            crate::net::Config { sdk_socket: cfg.sdk_socket.clone(), ..Default::default() },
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
    #[cfg(target_os = "macos")]
    let Renderers { dma: dma_renderer, gpu: gpu_renderer, late: late_gpu } =
        attach_gpu(cfg.gpu.as_ref(), cfg.launched.is_some(), &mem, as_area.as_ref(), vm.granule_kib() * 1024, &mut slots)?;
    #[cfg(target_os = "macos")]
    if gpu_renderer.is_some() {
        crate::launch::mark("renderer attached");
    }
    #[cfg(not(target_os = "macos"))]
    if cfg.gpu.is_some() {
        bail!("host GPU rendering isn't available on this host yet (the Linux gfxstream renderer is #2239)");
    }
    if let Some((w, h)) = cfg.input {
        use virtio::input::{Input, Kind};
        let th = cfg.touch_screen.then(|| {
            let (touch, th) = Input::new(Kind::Touch { width: w, height: h, screen: true }, "virtio_input_multi_touch_1");
            slots[slots::TOUCH as usize] = Some(Box::new(touch));
            th
        });
        let (kbd, kh) = Input::new(Kind::Keyboard, virtio::input::KEYBOARD_NAME);
        let (rot, rh) = Input::new(Kind::Rotary, "virtio_input_rotary");
        slots[slots::KEYBOARD as usize] = Some(Box::new(kbd));
        slots[slots::ROTARY as usize] = Some(Box::new(rot));
        let mouse = cfg.dual_mode_mouse.then(|| {
            let (mouse, mh) = Input::new(Kind::DualModeMouse, virtio::input::DUAL_MODE_MOUSE_NAME);
            slots[slots::MOUSE as usize] = Some(Box::new(mouse));
            mh
        });
        let touchpad = cfg.touchpad.map(|(tw, th)| {
            let (pad, ph) = Input::new(Kind::Touch { width: tw, height: th, screen: false }, virtio::input::TOUCHPAD_NAME);
            slots[slots::TOUCHPAD as usize] = Some(Box::new(pad));
            ph
        });
        let stylus = cfg.stylus.then(|| {
            let (pen, sh) = Input::new(Kind::Stylus { width: w, height: h }, virtio::input::STYLUS_NAME);
            slots[slots::STYLUS as usize] = Some(Box::new(pen));
            sh
        });
        if let Some(cb) = &cfg.on_input {
            cb(Inputs { screen: (w, h), touch: th, keyboard: kh, rotary: rh, mouse, touchpad, stylus });
        }
    }
    if let Some(adb) = &cfg.adb {
        let (events, rx) = virtio::vsock::event_channel();
        let (svc, port) = (adb.attach(events.clone()), adb.port);
        let mut registry = pipe::PipeRegistry::default();
        registry.register("qemud:adb", Box::new(svc));
        registry.register("qemud:boot-properties", Box::new(pipe::qemud::BootProperties { props: cfg.boot_props.clone() }));
        // The process-wide renderer, looked up when a reference goes: it may still be initializing now.
        #[cfg(target_os = "macos")]
        let on_last_ref = cfg.gpu.is_some().then(|| -> devices::goldfish_pipe::OnLastRef {
            Arc::new(|handle| {
                if let Some(r) = RENDERER.get() {
                    let _ = r.release_color_buffer(handle);
                }
            })
        });
        #[cfg(not(target_os = "macos"))]
        let on_last_ref = None;
        registry.register("refcount", Box::new(devices::goldfish_pipe::RefCount { on_last_ref }));
        registry.register("QemuMiscPipe", Box::new(pipe::misc::MiscService { on_event: cfg.on_guest_event.clone() }));
        registry.register(
            "qemud:sensors",
            Box::new(pipe::sensors::SensorService { sensors: cfg.sensors.clone(), clock: Some(cfg.clock.clone()) }),
        );
        registry.register("clipboard", Box::new(pipe::clipboard::ClipboardService { clipboard: cfg.clipboard.clone() }));
        registry
            .register("qemud:fingerprintlisten", Box::new(pipe::fingerprint::FingerprintService { fingerprint: cfg.fingerprint.clone() }));
        registry.register("qemud:gps", Box::new(pipe::gps::GpsService::new(cfg.gps.clone())));
        if let Some(xr) = &cfg.xr {
            registry.register("qemud:xr_service", Box::new(pipe::xr::XrService { xr: xr.clone() }));
        }
        if let Some(car) = &cfg.car {
            registry.register("qemud:car", Box::new(pipe::car::CarService { car: car.clone() }));
        }
        registry.register("multidisplay", Box::new(pipe::misc::Silent("multidisplay")));
        registry.register("qemud:camera", Box::new(pipe::camera::CameraService::new(as_area.clone())));
        // The GLES encoder's pipes on API 29–32 images, each to a render channel of its own.
        #[cfg(target_os = "macos")]
        let gl_backend = cfg
            .gpu
            .as_ref()
            .filter(|s| s.pipe_gles)
            .and(gpu_renderer.clone())
            .map(|r| Arc::new(GlPipes::new(r)) as Arc<dyn pipe::opengles::GlBackend>);
        #[cfg(not(target_os = "macos"))]
        let gl_backend: Option<Arc<dyn pipe::opengles::GlBackend>> = None;
        if let Some(backend) = &gl_backend {
            registry.register("opengles", Box::new(pipe::opengles::OpenglesService { backend: backend.clone() }));
        }
        registry.register("GLProcessPipe", Box::new(devices::goldfish_pipe::GlProcess::with_backend(gl_backend)));
        // API 30 and older: the reference RIL's modem and `logcat -Q`'s stream, which newer
        // images carry on virtio-console ports.
        registry.register("qemud:gsm", Box::new(pipe::gsm::GsmService { telephony: cfg.telephony.clone() }));
        registry.register("logcat", Box::new(pipe::logcat::LogcatService { out: cfg.logcat.clone() }));
        let registry = Arc::new(registry);
        // Graphics pipes never use vsock; they need the goldfish pipe device.
        if cfg.gpu.is_some() {
            let gp = devices::goldfish_pipe::GoldfishPipe::new(mem.clone(), registry.clone(), spi(GOLDFISH_PIPE_SPI));
            bus.insert(GOLDFISH_PIPE_BASE, GOLDFISH_PIPE_SIZE, gp);
        }
        slots[slots::VSOCK as usize] = Some(Box::new(virtio::vsock::Vsock::new(3, registry, events, rx)));
        pipe::adb::AdbService::announce_port(port);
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
    *EXIT_STATS.lock().unwrap_or_else(PoisonError::into_inner) = Some(cpus.stats.clone());
    // Bound last, so the guest's counter starts near zero at the vCPUs' start, not at setup.
    vm.use_clock(&cfg.clock)?;
    vm.use_profiler(&cfg.profiler, &mem);
    // Unbound however this boot ends, so a failed start doesn't leave a sampler of dead vCPUs.
    let profiler_bound = crate::profile::hub::UnbindOnDrop(&cfg.profiler);
    let threads = vm.start_vcpus(&cpus, entry, DTB_ADDR)?;
    crate::launch::mark("vCPUs started (first guest entry)");
    #[cfg(target_os = "macos")]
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
    teardown_step(Some("stopping the vCPUs"), verbose);
    cpus.request_stop(reason.clone());
    for (i, t) in threads.into_iter().enumerate() {
        teardown_step(Some(&format!("joining vcpu{i}")), verbose);
        let _ = t.join();
    }
    // Done once the renderer is (it waits for nothing else); it holds guest RAM until then.
    #[cfg(target_os = "macos")]
    let late_dma = late_gpu.and_then(|h| {
        teardown_step(Some("joining renderer-attach"), verbose);
        h.join().ok().flatten()
    });
    drop(profiler_bound);
    let exits = cpus.stats.iter().map(|s| s.snapshot().to_vec()).collect();
    let kernel_notifies = vm.kernel_notifies();
    // Devices (and their worker threads) go first, then the VM, then guest RAM. One device at a
    // time, so a stop that overruns names the one it waits for.
    let mut cpus = cpus;
    // A reset builds a new machine, and with it a new NAT, on the same `redir` table: an `add`
    // meanwhile waits for it, before the bus release drops the old one (#3421).
    if matches!(reason, StopReason::Reset) {
        cfg.redirects.detach();
    }
    if let Some(c) = Arc::get_mut(&mut cpus) {
        std::mem::take(&mut c.bus).release_each(|name| teardown_step(Some(&format!("releasing {name}")), verbose));
    }
    teardown_step(Some("releasing the vCPUs"), verbose);
    drop(cpus);
    #[cfg(target_os = "macos")]
    if let Some(r) = dma_renderer {
        let _ = r.set_dma_translator(None);
    }
    #[cfg(target_os = "macos")]
    if let Some(r) = late_dma {
        let _ = r.set_dma_translator(None);
    }
    teardown_step(Some("destroying the VM"), verbose);
    drop(vm);
    teardown_step(Some("releasing guest RAM"), verbose);
    drop(as_area);
    drop(mem);
    teardown_step(Some(RETURNING_STEP), verbose);
    if let (StopReason::Reset, Some(spec)) = (&reason, &cfg.gpu) {
        blank_until_next_post(&*spec.display, spec.verbose);
    }
    Ok(Outcome { reason, uptime: started.elapsed(), exits, kernel_notifies })
}

/// What [`attach_gpu`] leaves the boot.
#[cfg(target_os = "macos")]
#[derive(Default)]
struct Renderers {
    /// The renderer with its DMA translator installed, to remove at teardown.
    dma: Option<Arc<emu_gfxstream::Renderer>>,
    /// The renderer, when the boot waited for it (the GLES pipes take it).
    gpu: Option<Arc<emu_gfxstream::Renderer>>,
    /// A renderer init still running, which the guest's GPU waits for instead of the vCPUs:
    /// [`LateGpu::finish`] once they run.
    late: Option<LateGpu>,
}

/// The renderer, when the boot has a GPU, and its virtio-gpu device unless the guest draws through
/// the pipe ([`GpuSpec::pipe_gles`]). While the renderer is still initializing ([`start_renderer`])
/// and the guest has a virtio-gpu, the boot doesn't wait for it: the slot gets a
/// [`virtio::deferred::Deferred`] GPU, which [`LateGpu::finish`] completes. The init takes about
/// 0.3 s and the guest first reads the GPU's config about 0.25 s after its vCPUs start
/// (docs/android.md "Launch and warm-boot breakdown").
#[cfg(target_os = "macos")]
fn attach_gpu(
    spec: Option<&GpuSpec>,
    timings: bool,
    mem: &Arc<GuestRam>,
    as_area: Option<&Arc<GuestRam>>,
    granule: u32,
    slots: &mut [Option<Box<dyn virtio::VirtioDevice>>],
) -> Result<Renderers> {
    let Some(spec) = spec else { return Ok(Renderers::default()) };
    let make: GpuMaker = {
        let (width, height, display, verbose) = (spec.width, spec.height, spec.display.clone(), spec.verbose);
        Box::new(move |renderer| {
            virtio::gpu::Gpu::new(virtio::gpu::GpuConfig {
                width,
                height,
                renderer,
                shm: (GPU_SHM_BASE, GPU_SHM_SIZE),
                window: Arc::new(virtio::gpu::HvWindow { base: GPU_SHM_BASE, page: granule }),
                display,
                verbose,
            })
        })
    };
    if !spec.pipe_gles && RENDERER.get().is_none() {
        let pending = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(init) = pending {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let hooks = virtio::deferred::Hooks {
                waiting: Some(Box::new(|| crate::launch::mark("guest probed the GPU"))),
                ready: Some(Box::new(|| crate::launch::mark("GPU ready for the guest"))),
            };
            slots[slots::GPU as usize] = Some(Box::new(virtio::gpu::deferred(rx, hooks)));
            let late = LateGpu { init: Some(init), tx, make: Some(make), mem: mem.clone(), as_area: as_area.cloned() };
            return Ok(Renderers { late: Some(late), ..Renderers::default() });
        }
    }
    let t = Instant::now();
    let r = renderer(spec)?;
    if timings {
        eprintln!("emu: renderer ready (boot waited {} ms)", t.elapsed().as_millis());
    }
    let dma = install_dma_translator(&r, mem.clone(), as_area.cloned());
    if !spec.pipe_gles {
        slots[slots::GPU as usize] = Some(Box::new(make(r.clone())));
    }
    Ok(Renderers { dma, gpu: Some(r), late: None })
}

/// Builds the virtio-gpu device on a ready renderer.
#[cfg(target_os = "macos")]
type GpuMaker = Box<dyn FnOnce(Arc<emu_gfxstream::Renderer>) -> virtio::gpu::Gpu + Send>;

/// Guest-physical → host for the renderer's DMA paths (gralloc CPU reads land in the goldfish
/// address-space area; direct-mapped buffers may be anywhere in RAM). Returns the renderer when
/// it took the translator, to remove at teardown.
#[cfg(target_os = "macos")]
fn install_dma_translator(
    r: &Arc<emu_gfxstream::Renderer>,
    ram: Arc<GuestRam>,
    area: Option<Arc<GuestRam>>,
) -> Option<Arc<emu_gfxstream::Renderer>> {
    let translate: emu_gfxstream::DmaTranslator = Box::new(move |gpa| {
        ram.host_range(gpa, 1).or_else(|| area.as_ref().and_then(|a| a.host_range(gpa, 1))).map_or(std::ptr::null_mut(), |h| h.as_ptr())
    });
    match r.set_dma_translator(Some(translate)) {
        Ok(()) => Some(r.clone()),
        Err(e) => {
            eprintln!("emu: renderer DMA hooks unavailable ({e}); guest CPU reads of color buffers will fail");
            None
        }
    }
}

/// The GPU of a boot whose vCPUs started while its renderer was still initializing.
#[cfg(target_os = "macos")]
struct LateGpu {
    init: Option<RendererInit>,
    tx: std::sync::mpsc::SyncSender<virtio::deferred::Built>,
    make: Option<GpuMaker>,
    mem: Arc<GuestRam>,
    as_area: Option<Arc<GuestRam>>,
}

#[cfg(target_os = "macos")]
impl LateGpu {
    /// On a thread of its own: waits for the renderer, installs its DMA translator and hands the
    /// guest its GPU. An init that failed stops the machine with the error (the boot used to fail
    /// with it before the vCPUs started), and the GPU refuses to activate. The thread returns the
    /// renderer whose DMA translator it installed, to remove at teardown.
    fn finish(mut self, cpus: Weak<Cpus>, timings: bool) -> std::io::Result<std::thread::JoinHandle<Option<Arc<emu_gfxstream::Renderer>>>> {
        let started = Instant::now();
        std::thread::Builder::new().name("renderer-attach".into()).spawn(move || {
            let init = self.init.take()?;
            let make = self.make.take()?;
            match init.recv().unwrap_or_else(|_| Err(anyhow::anyhow!("the renderer init thread died"))) {
                Ok(r) => {
                    if timings {
                        eprintln!("emu: renderer ready {} ms after the vCPUs started (they didn't wait)", started.elapsed().as_millis());
                    }
                    let dma = install_dma_translator(&r, self.mem.clone(), self.as_area.clone());
                    let _ = self.tx.send(Ok(Box::new(make(r))));
                    dma
                }
                Err(e) => {
                    let why = format!("renderer: {e:#}");
                    let _ = self.tx.send(Err(why.clone()));
                    if let Some(cpus) = cpus.upgrade() {
                        cpus.request_stop(crate::vcpu::StopReason::Fault(why));
                    }
                    None
                }
            }
        })
    }
}

#[cfg(target_os = "macos")]
impl Drop for LateGpu {
    /// Not finished (the boot failed before its vCPUs started): the init goes back to
    /// [`PENDING`], so [`settled`] waits it out and a later boot claims it.
    fn drop(&mut self) {
        if let Some(init) = self.init.take() {
            *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(init);
        }
    }
}

/// QueueNotify for each of `transport`'s queues, at its slot `base`, for the hypervisor to
/// complete in the kernel where it can ([`Hypervisor::serve_notifies`]). The notifier holds the
/// transport weakly: devices still go first at teardown.
fn queue_notifies(transport: &Arc<MmioTransport>, base: u64) -> Vec<crate::hv::QueueNotify> {
    (0..transport.queue_count() as u32)
        .map(|q| {
            let t = Arc::downgrade(transport);
            crate::hv::QueueNotify {
                addr: base + crate::virtio::mmio::QUEUE_NOTIFY,
                value: q,
                on: Arc::new(move || {
                    if let Some(t) = t.upgrade() {
                        t.queue_notify(q);
                    }
                }),
            }
        })
        .collect()
}

/// No renderer, no post notices to hold.
#[cfg(not(target_os = "macos"))]
fn next_post_hold(_verbose: bool) -> Option<(Arc<crate::display::PostTicker>, crate::display::Hold)> {
    None
}

/// After a guest reset, the screen is black until the next boot posts, not the last boot's final
/// frame. A Vulkan-only renderer's post notices are held until then too: they come with fences,
/// which the next boot signals well before its first post, and would have readers read back the
/// last boot's final post, which the reset freed. The next boot has posted once the last post is
/// another color buffer, or the same handle on a buffer it created (handles can be resource ids,
/// which every boot allocates alike); in the second case a reader may see that buffer before its
/// first post.
fn blank_until_next_post(display: &dyn crate::display::DisplaySink, verbose: bool) {
    let hold = next_post_hold(verbose);
    hold_then_blank(display, hold.as_ref().map(|(t, h)| (&**t, h.clone())));
}

/// The Vulkan-only renderer's ticker and a hold met once the next boot posts (none for another
/// renderer).
#[cfg(target_os = "macos")]
fn next_post_hold(verbose: bool) -> Option<(Arc<crate::display::PostTicker>, crate::display::Hold)> {
    let (ticker, r) = (TICKER.get()?, RENDERER.get()?);
    let stale = r.last_posted_color_buffer().ok()?;
    virtio::gpu::watch_for_resource(stale);
    let r = r.clone();
    let hold: crate::display::Hold = Arc::new(move || {
        let Ok(cb) = r.last_posted_color_buffer() else { return false };
        let posted = cb != 0 && (cb != stale || virtio::gpu::resource_created(stale));
        if posted && verbose {
            eprintln!("emu: host frames resume: color buffer {cb} posted (the last boot's last was {stale})");
        }
        posted
    });
    Some((ticker.clone(), hold))
}

/// Holds the ticker's notices, then blanks: in the other order a notice between the two would
/// have readers read the last boot's post back over the black frame.
/// The renderer as the `opengles` and `GLProcessPipe` pipes use it. Process cleanups run on a
/// thread of their own (they free a dead process's GL objects, and may wait on its render
/// threads), never on the pipe device's.
#[cfg(target_os = "macos")]
struct GlPipes {
    renderer: Arc<emu_gfxstream::Renderer>,
    dead: Mutex<Option<std::sync::mpsc::Sender<u64>>>,
}

#[cfg(target_os = "macos")]
impl GlPipes {
    fn new(renderer: Arc<emu_gfxstream::Renderer>) -> GlPipes {
        GlPipes { renderer, dead: Mutex::new(None) }
    }
}

#[cfg(target_os = "macos")]
struct Channel(emu_gfxstream::RenderChannel);

#[cfg(target_os = "macos")]
impl pipe::opengles::GlChannel for Channel {
    fn try_write(&self, data: &[u8]) -> pipe::opengles::GlWrite {
        match self.0.try_write(data) {
            emu_gfxstream::ChannelWrite::Done => pipe::opengles::GlWrite::Done,
            emu_gfxstream::ChannelWrite::Full => pipe::opengles::GlWrite::Full,
            emu_gfxstream::ChannelWrite::Stopped => pipe::opengles::GlWrite::Stopped,
        }
    }
    fn wait_writable(&self) {
        self.0.wait_writable();
    }
    fn read(&self, timeout: Duration, out: &mut Vec<u8>) -> pipe::opengles::GlRead {
        match self.0.read(timeout, out) {
            emu_gfxstream::ChannelRead::Data(_) => pipe::opengles::GlRead::Data,
            emu_gfxstream::ChannelRead::Timeout => pipe::opengles::GlRead::Timeout,
            emu_gfxstream::ChannelRead::Closed => pipe::opengles::GlRead::Closed,
        }
    }
    fn stop(&self) {
        self.0.stop();
    }
}

#[cfg(target_os = "macos")]
impl pipe::opengles::GlBackend for GlPipes {
    fn open(&self) -> Option<Arc<dyn pipe::opengles::GlChannel>> {
        match self.renderer.open_channel() {
            Ok(c) => Some(Arc::new(Channel(c))),
            Err(e) => {
                eprintln!("emu: opengles pipe: {e}");
                None
            }
        }
    }

    fn process_created(&self, puid: u64) {
        if let Err(e) = self.renderer.graphics_process_created(puid) {
            eprintln!("emu: GL process {puid}: {e}");
        }
    }

    fn process_dead(&self, puid: u64) {
        let mut dead = self.dead.lock().unwrap_or_else(PoisonError::into_inner);
        if dead.as_ref().is_none_or(|tx| tx.send(puid).is_err()) {
            let (tx, rx) = std::sync::mpsc::channel::<u64>();
            let r = self.renderer.clone();
            let started = std::thread::Builder::new().name("gl-process-cleanup".into()).spawn(move || {
                for puid in rx {
                    if let Err(e) = r.graphics_process_dead(puid) {
                        eprintln!("emu: GL process {puid} cleanup: {e}");
                    }
                }
            });
            if started.is_ok() && tx.send(puid).is_ok() {
                *dead = Some(tx);
            }
        }
    }
}

fn hold_then_blank(display: &dyn crate::display::DisplaySink, hold: Option<(&crate::display::PostTicker, crate::display::Hold)>) {
    if let Some((ticker, until)) = hold {
        ticker.hold_until(until);
    }
    display.blank();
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

    #[test]
    fn the_gap_after_the_machine_is_a_named_step() {
        teardown_step(Some("releasing guest RAM"), false);
        teardown_step(Some(RETURNING_STEP), false);
        let (what, _) = teardown_status().expect("a step is under way");
        assert_eq!(what, RETURNING_STEP);
        teardown_step(None, false);
        assert!(teardown_status().is_none());
    }

    #[cfg(target_os = "macos")]
    fn spec(lib64: PathBuf) -> GpuSpec {
        GpuSpec {
            lib64,
            width: 720,
            height: 1280,
            verbose: true,
            display: Arc::new(crate::display::FrameStore::default()),
            vulkan_only: false,
            virtual_queue: false,
            pipe_gles: false,
            image_features: Vec::new(),
            metal_present: false,
            vsync_hz: 60,
        }
    }

    fn idle_cpus() -> Arc<Cpus> {
        Arc::new(Cpus::new(Bus::new(), 1, Arc::new(crate::vcpu::NoVcpus)))
    }

    /// A display that notes, when it is blanked, whether the ticker was already holding.
    #[derive(Default)]
    struct Blanks {
        ticker: std::sync::OnceLock<Arc<crate::display::PostTicker>>,
        held_at_blank: Mutex<Vec<bool>>,
    }

    impl crate::display::DisplaySink for Blanks {
        fn present(&self, _: u32, _: u32, _: u32, _: u32, _: &[u8]) {}
        fn blank(&self) {
            let held = self.ticker.get().is_some_and(|t| t.holding());
            self.held_at_blank.lock().unwrap_or_else(PoisonError::into_inner).push(held);
        }
    }

    #[test]
    fn a_reset_holds_post_notices_before_it_blanks() {
        let display = Arc::new(Blanks::default());
        let ticker = crate::display::PostTicker::start(display.clone(), 720, 1280, Duration::from_millis(1), Duration::from_millis(20));
        let _ = display.ticker.set(ticker.clone());
        hold_then_blank(&*display, Some((&ticker, Arc::new(|| false))));
        assert_eq!(*display.held_at_blank.lock().unwrap_or_else(PoisonError::into_inner), [true]);
        ticker.stop();
        // Without a Vulkan-only renderer there is nothing to hold; the screen still goes black.
        let other = Blanks::default();
        hold_then_blank(&other, None);
        assert_eq!(*other.held_at_blank.lock().unwrap_or_else(PoisonError::into_inner), [false]);
    }

    #[test]
    fn the_renderer_offers_the_queues_hwui_on_vulkan_needs_only_to_images_that_take_them() {
        let has = |f: &str, want: &str| f.split(',').any(|x| x == want);
        let f = renderer_features(true, false, &[], None);
        for want in
            ["RefCountPipe:enabled", "GlDirectMem:enabled", "HasSharedSlotsHostMemoryAllocator:enabled", "VulkanVirtualQueue:enabled"]
        {
            assert!(has(&f, want), "{want} missing from {f}");
        }
        // An image that doesn't advertise it, or a guest on the GLES encoder: one queue.
        let one = renderer_features(false, false, &[], None);
        assert!(has(&one, "RefCountPipe:enabled") && !one.contains("VulkanVirtualQueue"), "{one}");
        // Overrides come last, so they win.
        assert!(renderer_features(true, false, &[], Some("VulkanVirtualQueue:disabled")).ends_with(",VulkanVirtualQueue:disabled"));
    }

    #[test]
    fn every_guest_sees_vulkan_1_3_as_on_stock() {
        // Stock 37.2.13 caps every image's Vulkan at 1.3.0 (#1211); an override still wins.
        for (queue, pipe) in [(true, false), (false, false), (false, true)] {
            let f = renderer_features(queue, pipe, &[], None);
            assert!(f.split(',').any(|x| x == "GuestVulkanMaxApiVersion:1.3.0"), "{f}");
        }
        let lifted = renderer_features(true, false, &[], Some("GuestVulkanMaxApiVersion:1.4.0"));
        let caps: Vec<&str> = lifted.split(',').filter(|x| x.starts_with("GuestVulkanMaxApiVersion:")).collect();
        assert_eq!(caps.last(), Some(&"GuestVulkanMaxApiVersion:1.4.0"), "{lifted}");
    }

    #[test]
    fn pipe_guests_get_no_virtio_gpu_extensions() {
        let has = |f: &str, want: &str| f.split(',').any(|x| x == want);
        let pipe = renderer_features(false, true, &[], None);
        assert!(has(&pipe, "VirtioGpuNext:disabled") && has(&pipe, "VirtioGpuNativeSync:disabled"), "{pipe}");
        assert!(has(&pipe, "RefCountPipe:enabled") && has(&pipe, "GlDirectMem:enabled"), "{pipe}");
        assert!(!pipe.contains("HasSharedSlots"), "no shared slots for API 29-30 gralloc: {pipe}");
        assert!(!renderer_features(false, false, &[], None).contains("VirtioGpu"), "virtio-gpu guests keep the defaults");
    }

    #[test]
    fn gl_composes_whenever_the_renderer_has_gl() {
        let installed = || Ok::<(), &str>(());
        let untried = || -> Result<(), &str> { panic!("the hook is tried only for GL composition") };
        // Guests on the GLES encoder: GL composition, as stock (#1542); Vulkan only on request.
        assert_eq!(gl_composes(false, false, installed), Ok(true));
        assert_eq!(gl_composes(false, true, untried), Ok(false));
        // No GL backend: Vulkan composition, whatever is asked.
        assert_eq!(gl_composes(true, false, untried), Ok(false));
        assert_eq!(gl_composes(true, true, untried), Ok(false));
    }

    #[test]
    fn gl_composition_falls_back_to_vulkan_without_the_ui_task_hook() {
        // A renderer whose window-ops table can't be written would hang at the first rcCompose:
        // the caller composes with Vulkan and logs why.
        let refused = || Err::<(), _>("missing symbol set_gfxstream_window_operations");
        assert_eq!(gl_composes(false, false, refused), Err("missing symbol set_gfxstream_window_operations".to_string()));
    }

    #[test]
    fn the_yuv_cache_is_offered_to_images_that_ask_for_it() {
        // The ranchu mapper aborts reading a YUV buffer back without it (#1519).
        let has = |f: &str, want: &str| f.split(',').any(|x| x == want);
        for (queue, pipe) in [(true, false), (false, false), (false, true)] {
            let f = renderer_features(queue, pipe, &["YuvCache"], None);
            assert!(has(&f, "YuvCache:enabled"), "{f}");
            assert!(!renderer_features(queue, pipe, &[], None).contains("YuvCache"), "not asked for: the renderer's default");
        }
        // Overrides still win.
        let off = renderer_features(true, false, &["YuvCache"], Some("YuvCache:disabled"));
        assert!(off.ends_with(",YuvCache:disabled"), "{off}");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn only_a_guest_on_angle_with_a_readable_renderer_runs_without_gl() {
        let nowhere = std::env::temp_dir().join(format!("emu-vmm-no-renderer-{}", std::process::id()));
        assert!(!runs_without_gl(true, &nowhere), "no renderer file: it keeps GL");
        assert!(!runs_without_gl(false, &nowhere), "a guest on the GLES encoder keeps GL");
    }

    /// Serializes the tests that use the process-wide `RUNNING` slot.
    static RUNNING_SLOT: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn a_stop_request_wakes_the_idle_stop_loop() {
        let _slot = RUNNING_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let cpus = idle_cpus();
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn({
            let (cpus, stop) = (cpus.clone(), stop.clone());
            move || {
                let r = wait_for_stop(&cpus, &stop);
                tx.send(Instant::now()).expect("send");
                r
            }
        });
        // Idle for 300 ms: the old loop woke three times here; this one sleeps (its backstop is 1 s).
        std::thread::sleep(Duration::from_millis(300));
        assert!(rx.try_recv().is_err(), "still waiting");
        let asked = Instant::now();
        request_stop(&stop);
        let stopped = rx.recv_timeout(Duration::from_secs(5)).expect("stopped");
        let (reason, wakes) = waiter.join().expect("waiter");
        assert!(matches!(reason, StopReason::Requested), "{reason:?}");
        assert!(stopped.duration_since(asked) < Duration::from_millis(100), "took {:?}", stopped.duration_since(asked));
        assert_eq!(wakes, 1, "slept through the idle period");
        assert!(RUNNING.lock().expect("running").is_none(), "unpublished after stopping");
    }

    #[test]
    fn a_bare_flag_still_stops_within_the_backstop() {
        let _slot = RUNNING_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let cpus = idle_cpus();
        let stop = Arc::new(AtomicBool::new(false));
        let setter = stop.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            setter.store(true, Ordering::SeqCst);
            Instant::now()
        });
        let (reason, wakes) = wait_for_stop(&cpus, &stop);
        let took = t.join().expect("setter").elapsed();
        assert!(matches!(reason, StopReason::Requested), "{reason:?}");
        assert!(took <= STOP_BACKSTOP + Duration::from_millis(200), "took {took:?}");
        assert_eq!(wakes, 2, "one backstop wake");
    }

    #[test]
    fn stops_requested_before_the_loop_or_from_the_guest_still_end_it() {
        let _slot = RUNNING_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        // Requested before the machine was published (between resets, say): seen at the start.
        let stop = AtomicBool::new(false);
        request_stop(&stop);
        let (reason, _) = wait_for_stop(&idle_cpus(), &stop);
        assert!(matches!(reason, StopReason::Requested), "{reason:?}");
        // The guest's own reset or power-off, with no stop requested: that reason, unchanged.
        let cpus = idle_cpus();
        let guest = cpus.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            guest.request_stop(StopReason::Reset);
        });
        let (reason, _) = wait_for_stop(&cpus, &AtomicBool::new(false));
        t.join().expect("guest");
        assert!(matches!(reason, StopReason::Reset), "{reason:?}");
        // A request with no machine running only sets the flag.
        let idle = AtomicBool::new(false);
        request_stop(&idle);
        assert!(idle.load(Ordering::SeqCst));
    }

    /// Serializes the tests that use the process-wide `PENDING` slot.
    #[cfg(target_os = "macos")]
    static SLOT: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A launch that fails before it claims the renderer returns only after the init thread is
    /// done: exiting mid-dlopen or mid-EGL-init could crash or hang the process.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_launch_waits_out_the_pending_renderer_init() {
        let _slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let done = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        *PENDING.lock().expect("lock") = Some(rx);
        let init = std::thread::spawn({
            let done = done.clone();
            move || {
                // A slow init, still running when the launch fails.
                std::thread::sleep(Duration::from_millis(200));
                done.store(true, Ordering::SeqCst);
                let _ = tx.send(Err(anyhow::anyhow!("never claimed")));
            }
        });
        let err = settled::<()>(Err(anyhow::anyhow!("missing kernel-ranchu"))).expect_err("still the launch's error");
        assert_eq!(err.to_string(), "missing kernel-ranchu");
        assert!(done.load(Ordering::SeqCst), "returned while the renderer init was still running");
        assert!(PENDING.lock().expect("lock").is_none());
        init.join().expect("init thread");
        // A successful run leaves nothing to wait for and returns at once.
        assert_eq!(settled(Ok(7)).expect("ok"), 7);
    }

    /// An init started early that fails reports its error where the boot claims it.
    #[cfg(target_os = "macos")]
    #[test]
    fn early_renderer_failure_surfaces_at_claim() {
        let _slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let bad = spec(std::env::temp_dir().join(format!("emu-no-renderer-{}", std::process::id())));
        start_renderer(spec(bad.lib64.clone()));
        let err = renderer(&bad).err().expect("no renderer there");
        assert!(format!("{err:#}").contains("loading the gfxstream renderer"), "{err:#}");
        // Nothing left pending or cached: a later claim tries again.
        assert!(PENDING.lock().expect("lock").is_none() && RENDERER.get().is_none());
        assert!(renderer(&bad).is_err());
    }

    /// A GPU device that waits for a renderer init no test runs: (the late GPU, the guest's
    /// side, the init's sender).
    #[cfg(target_os = "macos")]
    fn late_gpu() -> (LateGpu, virtio::deferred::Deferred, std::sync::mpsc::SyncSender<Result<Arc<emu_gfxstream::Renderer>>>) {
        let (init_tx, init) = std::sync::mpsc::sync_channel(1);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let make: GpuMaker = Box::new(|_| panic!("no renderer to build a GPU on"));
        let late = LateGpu { init: Some(init), tx, make: Some(make), mem, as_area: None };
        (late, virtio::gpu::deferred(rx, virtio::deferred::Hooks::default()), init_tx)
    }

    /// A boot that fails between attaching its late GPU and starting its vCPUs leaves the renderer
    /// init pending, so `settled` waits it out and a later boot claims it.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_unfinished_late_gpu_gives_the_init_back() {
        let _slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let (late, _gpu, _init_tx) = late_gpu();
        assert!(PENDING.lock().expect("lock").is_none());
        drop(late);
        assert!(PENDING.lock().expect("lock").take().is_some(), "the init is pending again");
    }

    /// A renderer init that fails after the vCPUs started fails the guest's GPU with its error
    /// (and would stop the machine with it), instead of leaving the driver waiting.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_late_renderer_failure_fails_the_gpu_with_its_error() {
        use virtio::VirtioDevice as _;
        let (late, mut gpu, init_tx) = late_gpu();
        let attach = late.finish(std::sync::Weak::new(), false).expect("thread");
        init_tx.send(Err(anyhow::anyhow!("no Vulkan device"))).expect("send");
        let mut cfg = [0xFFu8; 16];
        gpu.read_config(0, &mut cfg);
        assert_eq!(cfg, [0; 16], "a GPU with no renderer reads as zeros");
        let irq = Arc::new(virtio::Interrupt::new(Arc::new(crate::irq::TestLine::default())));
        let act = virtio::Activation { mem: Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram")), irq, queues: vec![], features: 0 };
        assert_eq!(gpu.activate(act).expect_err("refused"), "renderer: no Vulkan device");
        assert!(attach.join().expect("join").is_none(), "no DMA translator to remove");
    }

    /// The renderer initialized on `start_renderer`'s thread serves the boot's threads, as one
    /// initialized on the main thread did. Needs a renderer (`EMU_RENDERER_LIB64`, else the
    /// SDK's `emulator/lib64`); no guest. The test binary lacks `emu`'s rpaths, so gfxstream's
    /// bare-name dlopen of ANGLE needs a fallback path (without it, init crashes in the renderer):
    ///     L=~/Library/Android/sdk/emulator/lib64; DYLD_FALLBACK_LIBRARY_PATH=$L:$L/gles_angle:/usr/lib \
    ///       cargo test --release -p simee-emu-vmm renderer_init_off_thread -- --ignored --nocapture
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "needs a gfxstream renderer and a host GPU"]
    fn renderer_init_off_thread() {
        let _slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let lib64 = std::env::var_os("EMU_RENDERER_LIB64")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").expect("HOME")).join("Library/Android/sdk/emulator/lib64"));
        emu_gfxstream::link_beside_exe(&lib64);
        emu_gfxstream::configure_environment(lib64.parent().expect("launcher dir"), emu_gfxstream::Icd::MoltenVk);
        let t = Instant::now();
        start_renderer(spec(lib64.clone()));
        let started = t.elapsed();
        // What `run` does meanwhile (VM, kernel, devices) happens here; then it claims.
        let r = renderer(&spec(lib64.clone())).expect("renderer");
        println!(
            "start_renderer returned in {:.2} ms; renderer ready after {:.0} ms",
            started.as_secs_f64() * 1e3,
            t.elapsed().as_secs_f64() * 1e3
        );
        // Used from threads other than the one that initialized it.
        let caps = std::thread::spawn({
            let r = r.clone();
            move || emu_gfxstream::capset::ALL.iter().filter(|&&id| r.capset_info(id).is_some()).count()
        })
        .join()
        .expect("caps thread");
        assert!(caps > 0, "no capability sets");
        let ram = Arc::new(GuestRam::new(RAM_BASE, 16 << 20).expect("ram"));
        let translate: emu_gfxstream::DmaTranslator =
            Box::new(move |gpa| ram.host_range(gpa, 1).map_or(std::ptr::null_mut(), |h| h.as_ptr()));
        assert!(r.set_dma_translator(Some(translate)).is_ok());
        let _ = r.set_dma_translator(None);
        println!("vulkan ok: {}, capsets: {caps}", emu_gfxstream::vulkan_ok());
        // Claimed once; later boots (guest reboots) reuse it.
        assert!(Arc::ptr_eq(&r, &renderer(&spec(lib64)).expect("again")));
    }
}
