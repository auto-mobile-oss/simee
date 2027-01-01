//! Graphics in this process, for both boards: the gfxstream renderer (one per process, kept
//! across guest reboots, its init off the boot path), the virtio-gpu device on it, its DMA into
//! guest memory, and the notices of frames it posts.
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use emu_hvf::GuestRam;

use crate::config::{GpuSpec, VulkanMaps};
use crate::devices::goldfish_as::{Blocks, dma_addr};
use crate::layout::slots;
use crate::pipe;
use crate::vcpu::Cpus;
use crate::virtio;

static RENDERER: std::sync::OnceLock<Arc<emu_gfxstream::Renderer>> = std::sync::OnceLock::new();

/// A Vulkan-only renderer's post notices (see `init_renderer`).
static TICKER: std::sync::OnceLock<Arc<crate::display::PostTicker>> = std::sync::OnceLock::new();

/// Post notices of a Vulkan-only renderer ([`crate::display::PostTicker`]): one per post while
/// the renderer signals fences, and for 50 ms (three frames) after; at most one per guest frame
/// (`GpuSpec::vsync_hz`) while the last post can't be read.
const POST_NOTICE_TAIL: std::time::Duration = std::time::Duration::from_millis(50);
/// How often the ticker asks the renderer for a new post while fences come: a notice follows its
/// post within this, instead of the fence before it (issue #201).
const POST_PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1);

type RendererInit = std::sync::mpsc::Receiver<Result<Arc<emu_gfxstream::Renderer>>>;

/// An initialization [`start_renderer`] began, not yet claimed by a boot.
static PENDING: Mutex<Option<RendererInit>> = Mutex::new(None);

/// Loads and initializes the renderer on its own thread, so the dlopen chain and EGL/GLES/Vulkan
/// setup (hundreds of ms) overlap the rest of the launch; the boot waits for it before it creates
/// the GPU device, and an init failure surfaces there as before. Call after the renderer's
/// environment is configured (`emu_gfxstream::configure_environment`). The thread stays parked
/// after init, like the main thread that initialized it before: thread-local EGL state made
/// during init never sees its thread exit.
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
        features_off: Vec::new(),
        pinned_features: None,
        vulkan_maps: Default::default(),
        metal_present: false,
        vsync_hz: 60,
        pages: Default::default(),
    };
    renderer(&spec)?;
    Ok(t.elapsed())
}

/// Waits out an init [`start_renderer`] began that no boot claimed (a launch that fails before
/// it reaches the GPU), so the process never exits while the renderer is inside dlopen or EGL
/// init. The result is dropped: the launch is failing anyway.
fn settle_renderer() {
    let pending = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(rx) = pending {
        let _ = rx.recv();
    }
}

/// The features added last, where the last entry for a name counts: the project's, then the environment's.
fn with_pinned(pinned: Option<&str>, env: Option<String>) -> Option<String> {
    let all: Vec<&str> = [pinned, env.as_deref()].into_iter().flatten().filter(|f| !f.is_empty()).collect();
    (!all.is_empty()).then(|| all.join(","))
}

/// The renderer features emu turns on (see [`init_renderer`]), with VulkanVirtualQueue when
/// `virtual_queue` ([`GpuSpec::virtual_queue`]), without the virtio-gpu extensions for a
/// [`GpuSpec::pipe_gles`] guest, the guest's Vulkan capped at stock's 1.3.0
/// ([`emu_gfxstream::features::GUEST_VULKAN_MAX_API_VERSION`]), each of `image`'s features
/// ([`GpuSpec::image_features`]), without those in `off` ([`GpuSpec::features_off`]), then `extra`
/// overrides.
fn renderer_features(virtual_queue: bool, pipe_gles: bool, image: &[&str], off: &[&str], extra: Option<&str>) -> String {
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
    for name in off {
        features.push(',');
        features.push_str(name);
        features.push_str(":disabled");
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

/// Whether a blob's memory stays as long as the guest can reach it, whatever the driver does when it
/// is freed ([`virtio::blob_window`]): emu's own mapping of its descriptor does, and so do Metal's pages.
fn blobs_stay(features: &str) -> bool {
    blob_flags_here(features) & emu_gfxstream::flags::USE_EXTERNAL_BLOB != 0 || emu_gfxstream::metal_memory(features).is_ok()
}

/// Has the renderer put Vulkan memory in the blocks the guest maps it through, where it does, with
/// `enable` ([`emu_gfxstream::Renderer::enable_direct_memory`]). When that fails the renderer would
/// map nothing and call it success (#5317), so an API 33 or 34 guest gets the renderer feature to turn off
/// that sends it to blobs, as newer guests. Only where a blob's memory stays while the guest has it
/// ([`blobs_stay`]), and for API 33 only with a renderer that tells it a blob's size (`tells_size`,
/// [`emu_gfxstream::Renderer::tells_blob_size`]): otherwise the guest keeps the feature, nothing is
/// shared, and the log says what doesn't work, as for older guests, which can't do without. On Linux
/// blobs are the only way, so there is nothing to report.
fn without_direct_memory<E: std::fmt::Display>(
    maps: VulkanMaps,
    blobs_stay: bool,
    tells_size: bool,
    enable: impl FnOnce() -> std::result::Result<(), E>,
) -> Option<&'static str> {
    if maps == VulkanMaps::Blobs {
        return None;
    }
    let why = enable().err()?;
    let blobs = blobs_stay && (maps == VulkanMaps::BlocksOrBlobs || maps == VulkanMaps::BlocksOrSizedBlobs && tells_size);
    if !blobs || cfg!(target_os = "macos") {
        let then = if blobs { "the guest maps it through virtio-gpu" } else { "what apps write there never reaches the GPU" };
        eprintln!("emu: Vulkan memory can't be shared through the address space device ({why}): {then}");
    }
    blobs.then_some("GlDirectMem")
}

/// Why [`init_renderer`] fails where the renderer has no host GL to run a GL backend on.
const NEEDS_HOST_GL: &str = "this boot needs a renderer with host GL, which arm64 Linux has none of: boot an image whose GLES is \
     ANGLE (API 35 or newer), without EMU_RENDERER_GL, EMU_GL_COMPOSITION, EMU_READBACK=gl or EMU_GUEST_EGL=emulation";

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
    // arm64 Linux's renderer comes alone (no ANGLE beside it): its GL backend would call into the EGL
    // it didn't find and crash. x86_64 Linux's has ANGLE, which draws on lavapipe (#6013).
    if !vulkan_only && cfg!(not(any(target_os = "macos", all(target_os = "linux", target_arch = "x86_64")))) {
        bail!("{NEEDS_HOST_GL}");
    }
    #[cfg(not(target_os = "macos"))]
    if spec.pipe_gles {
        r.serves_gl_pipes().context(
            "this image's GLES goes over the goldfish pipe (API 29 to 32), which needs simee's own renderer: install it with \
             emu -provision-renderer",
        )?;
    }
    // Linux composes with Vulkan: the hook GL composition needs is only for builds checked on macOS.
    let vulkan_composition = cfg!(target_os = "linux") || std::env::var_os("EMU_VULKAN_COMPOSITION").is_some();
    let gl_composition = gl_composes(vulkan_only, vulkan_composition, || r.run_ui_tasks_inline()).unwrap_or_else(|why| {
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
    let extra = with_pinned(spec.pinned_features.as_deref(), std::env::var("EMU_RENDERER_FEATURES").ok());
    let features = |off: &[&str]| renderer_features(spec.virtual_queue, spec.pipe_gles, &spec.image_features, off, extra.as_deref());
    let mut off = spec.features_off.clone();
    let wanted = features(&off);
    off.extend(without_direct_memory(spec.vulkan_maps, blobs_stay(&wanted), r.tells_blob_size(), || {
        if own_cpu() {
            // Pages go under the address space device's RAM through the host's hypervisor only.
            return Err("simee's own CPU runs the guest".to_string());
        }
        r.enable_direct_memory(&wanted).map_err(|e| e.to_string())
    }));
    let features = features(&off);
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
    // A guest without a virtio-gpu maps no blobs, and only macOS boots one.
    if !spec.pipe_gles {
        flags |= blob_flags_here(&features);
    }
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
    r.init_with_features(spec.width, spec.height, flags, Some(&features), spec.verbose, fences).map_err(|e| {
        // Only for want of shared memory on macOS (`refuse_without_renderer` finds the usual case earlier).
        let old = matches!(e, emu_gfxstream::Error::Unavailable(_));
        let fix = if old { " (emu -provision-renderer installs one that can)" } else { "" };
        anyhow::Error::new(e).context(format!("initializing the gfxstream renderer{fix}"))
    })?;
    emu_gfxstream::device::announce(&features).map_err(anyhow::Error::msg)?;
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
    #[cfg(target_os = "macos")]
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

/// Where the board has the GPU's host-visible memory.
#[derive(Clone, Copy)]
pub(crate) struct GpuPlace {
    /// Its guest-physical base and size.
    pub(crate) shm: (u64, u64),
    /// The hypervisor's mapping granule there, in bytes.
    pub(crate) page: u32,
}

/// How long a render thread that missed the guest's ping sleeps on simee's own arm64 CPU
/// (`virtio/gpu.rs`, `wake_rings`): all of the guest waits for it.
const ASG_REWAKE: std::time::Duration = std::time::Duration::from_millis(100);

/// Whether simee's own arm64 CPU runs the guest (`EMU_ARM_CPU`), with no hypervisor to map into.
fn own_cpu() -> bool {
    #[cfg(hv)]
    return crate::hv::arm::cpu().is_ok_and(|cpu| cpu == crate::hv::arm::Cpu::Interpreter);
    #[cfg(not(hv))]
    false
}

/// [`blob_flags`] on this host with the driver `ANDROID_EMU_VK_ICD` names, which is set before the
/// renderer loads (`emu_gfxstream::configure_environment`), and the renderer's `features`.
fn blob_flags_here(features: &str) -> u64 {
    // simee's own CPU keeps the owner of what it maps, and Metal's pages have none: the renderer
    // shares its own memory then, as with a driver whose memory isn't Metal's.
    let metal = !own_cpu() && emu_gfxstream::metal_memory(features).is_ok();
    blob_flags(cfg!(target_os = "macos"), metal, std::env::var_os("ANDROID_EMU_VK_ICD").as_deref())
}

/// How the renderer allocates the memory the guest maps, on macOS or Linux with the driver `icd`. With
/// any flag it comes as descriptors, which hold it and which [`blob_window`] maps.
///
/// Without one the guest gets the renderer's own pages: on macOS where they are Metal's (`metal`,
/// [`emu_gfxstream::metal_memory`]), whose allocations have no descriptor and keep their pages
/// ([`virtio::blob_window`]).
///
/// On lavapipe, and on macOS with MoltenVK where its memory isn't Metal's, it is shared memory the renderer allocates and the driver imports
/// (`VK_EXT_external_memory_host`). Otherwise, where lavapipe can open `/dev/udmabuf`, the renderer
/// asks it for a dma-buf per allocation, and the kernel pins the pages of those and by default
/// refuses one over 64 MiB. Where it can't, the renderer picks shared memory by itself.
///
/// Every other driver on Linux allocates its own: the renderer doesn't check that a driver can import
/// before it follows the flag, so on one that can't, every allocation the guest maps would fail. That is
/// what should happen on macOS, where nothing says that such a driver's pages may be mapped.
fn blob_flags(macos: bool, metal: bool, icd: Option<&std::ffi::OsStr>) -> u64 {
    use emu_gfxstream::flags::{USE_EXTERNAL_BLOB, USE_SYSTEM_BLOB};
    if macos && metal {
        0
    } else if macos || icd.is_some_and(|name| name == emu_gfxstream::Icd::Lavapipe.name()) {
        USE_EXTERNAL_BLOB | USE_SYSTEM_BLOB
    } else {
        USE_EXTERNAL_BLOB
    }
}

/// The GPU's host-visible region ([`virtio::blob_window`]): each blob mapped through its own
/// descriptor where the renderer has them ([`blob_flags`]), else from the renderer's pages. `large`: in 2 MiB pages.
fn blob_window(place: GpuPlace, large: bool, renderer: &Arc<emu_gfxstream::Renderer>) -> Arc<dyn virtio::gpu::ShmWindow> {
    use virtio::blob_window::{BlobWindow, HvWindow, Slots};
    let slots = Slots {
        map: Box::new(|host, at| crate::hv::map_memory(host, at).map_err(|e| e.to_string())),
        pages: Box::new(|host, at| crate::hv::map_pages(host, at).map_err(|e| e.to_string())),
        unmap: Box::new(|at, len| crate::hv::unmap_memory(at, len).map_err(|e| e.to_string())),
    };
    let window = HvWindow::new(place.shm.0, place.page, slots);
    if !renderer.exports_blobs() {
        return Arc::new(window);
    }
    let (exporter, mapper) = (renderer.clone(), renderer.clone());
    let export = Box::new(move |id| exporter.export_blob(id).map(|(fd, _)| fd).map_err(|e| e.to_string()));
    let pages = Box::new(move |id| {
        if cfg!(target_os = "macos") {
            return Err("the renderer's own pages of it may be someone else's once it frees them".into());
        }
        mapper.map(id).map_err(|e| e.to_string())
    });
    Arc::new(BlobWindow::new(window, export, pages).in_large_pages(large).with_unmappable_hint(Box::new(unmappable_hint)))
}

/// What a blob descriptor emu can't map means, for [`virtio::blob_window::BlobWindow::with_unmappable_hint`]: the driver's opaque descriptors are memory
/// only where it makes them from dma-bufs (Mesa's do, NVIDIA's proprietary driver's may not), and the fix is to leave the GPU.
fn unmappable_hint() -> String {
    let device = emu_gfxstream::device::selected().map_or_else(|| "the Vulkan driver".to_owned(), |d| d.name);
    format!(
        "{device} gave the guest memory that emu can't map (its opaque file descriptors aren't dma-bufs): Android will draw nothing; \
         run -gpu lavapipe, or -gpu host with EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf where the driver exports dma-bufs"
    )
}

/// What [`attach_gpu`] leaves the boot.
#[derive(Default)]
pub(crate) struct Renderers {
    /// The renderer with its DMA translator installed, to remove at teardown.
    pub(crate) dma: Option<Arc<emu_gfxstream::Renderer>>,
    /// The renderer, when the boot waited for it (the GLES pipes take it).
    pub(crate) gpu: Option<Arc<emu_gfxstream::Renderer>>,
    /// A renderer init still running, which the guest's GPU waits for instead of the vCPUs:
    /// [`LateGpu::finish`] once they run.
    pub(crate) late: Option<LateGpu>,
}

/// The renderer, when the boot has a GPU, and its virtio-gpu device unless the guest draws through
/// the pipe ([`GpuSpec::pipe_gles`]). While the renderer is still initializing ([`start_renderer`])
/// and the guest has a virtio-gpu, the boot doesn't wait for it: the slot gets a
/// [`virtio::deferred::Deferred`] GPU, which [`LateGpu::finish`] completes. The init takes about
/// 0.3 s and the guest first reads the GPU's config about 0.25 s after its vCPUs start
/// (docs/android.md "Launch and warm-boot breakdown").
pub(crate) fn attach_gpu(
    spec: Option<&GpuSpec>,
    timings: bool,
    mem: &Arc<GuestRam>,
    as_area: Option<&Arc<GuestRam>>,
    place: GpuPlace,
    slots: &mut [Option<Box<dyn virtio::VirtioDevice>>],
) -> Result<Renderers> {
    let Some(spec) = spec else { return Ok(Renderers::default()) };
    let make: GpuMaker = {
        let (width, height, display, verbose, pages) = (spec.width, spec.height, spec.display.clone(), spec.verbose, spec.pages);
        Box::new(move |renderer| {
            let window = blob_window(place, pages.are_large(), &renderer);
            let rewake = own_cpu().then_some(ASG_REWAKE);
            virtio::gpu::Gpu::new(virtio::gpu::GpuConfig {
                width,
                height,
                renderer,
                shm: place.shm,
                window,
                pages,
                display,
                verbose,
                rewake,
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
            slots[slots::GPU as usize] = Some(Box::new(virtio::gpu::deferred(place.shm, rx, hooks)));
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
type GpuMaker = Box<dyn FnOnce(Arc<emu_gfxstream::Renderer>) -> virtio::gpu::Gpu + Send>;

/// Guest-physical → host for the renderer's DMA paths (gralloc CPU reads land in the goldfish
/// address-space area; direct-mapped buffers may be anywhere in RAM). Returns the renderer when
/// it took the translator, to remove at teardown.
///
/// What the renderer writes there isn't reported ([`GuestRam::wrote`]): it asks for an address without a
/// length, from its own threads, and doesn't say whether it reads or writes. So it gets none into RAM that
/// somebody listens to ([`dma_pointer`]).
fn install_dma_translator(
    r: &Arc<emu_gfxstream::Renderer>,
    ram: Arc<GuestRam>,
    area: Option<Arc<GuestRam>>,
) -> Option<Arc<emu_gfxstream::Renderer>> {
    install_direct_memory(r, area.as_ref());
    let elsewhere = OnceLock::new();
    let translate: emu_gfxstream::DmaTranslator = Box::new(move |gpa| dma_pointer(&ram, area.as_ref(), &elsewhere, gpa));
    match r.set_dma_translator(Some(translate)) {
        Ok(()) => Some(r.clone()),
        Err(e) => {
            eprintln!("emu: renderer DMA hooks unavailable ({e}); guest CPU reads of color buffers will fail");
            None
        }
    }
}

/// The blocks of this boot's address space device, for the memory the renderer puts there.
struct DirectBlocks(Blocks);

impl DirectBlocks {
    fn log(&self, what: &str, gpa: u64) {
        if virtio::gpu::trace() {
            let (n, bytes) = self.0.covered();
            eprintln!("gpu: direct memory {what} at {gpa:#x}: {n} blocks have {bytes:#x} bytes of the renderer's");
        }
    }
}

impl emu_gfxstream::DirectMemory for DirectBlocks {
    fn map(&self, gpa: u64, host: emu_hvf::HostRange) -> std::result::Result<(), String> {
        self.0.cover(gpa, host)?;
        self.log("mapped", gpa);
        Ok(())
    }

    fn unmap(&self, gpa: u64) {
        self.0.uncover(gpa);
        self.log("unmapped", gpa);
    }
}

/// Lets the renderer put memory in the blocks of `area`, until [`forget_guest`].
fn install_direct_memory(r: &Arc<emu_gfxstream::Renderer>, area: Option<&Arc<GuestRam>>) {
    let Some(blocks) = area.and_then(Blocks::of) else { return };
    let direct = Arc::new(DirectBlocks(blocks.clone()));
    // Weak: the blocks keep this.
    let (renderer, log) = (r.clone(), Arc::downgrade(&direct));
    blocks.on_uncovered(Some(Box::new(move |gpa| {
        renderer.direct_block_freed(gpa);
        if let Some(d) = log.upgrade() {
            d.log("freed", gpa);
        }
    })));
    r.set_direct_memory(Some(direct));
}

/// Takes the guest's memory away from a renderer [`install_dma_translator`] gave it to.
pub(crate) fn forget_guest(r: &emu_gfxstream::Renderer) {
    r.set_direct_memory(None);
    let _ = r.set_dma_translator(None);
}

/// How often the renderer asked for memory it may not have, since `dma_refusals` was last called.
static DMA_REFUSED: AtomicU64 = AtomicU64::new(0);

/// How often [`dma_pointer`] refused this boot's renderer.
#[cfg(any(hv_kvm_x86, test))]
pub(crate) fn dma_refusals() -> u64 {
    DMA_REFUSED.swap(0, Ordering::Relaxed)
}

/// How often the renderer looked up a place in the address-space area that is in no block, since
/// `dma_without_block` was last called.
static DMA_NO_BLOCK: AtomicU64 = AtomicU64::new(0);

/// How often this boot's renderer looked up a place in no block: its buffer was freed and no longer
/// held back, as a rule.
#[cfg(any(hv_kvm_x86, test))]
pub(crate) fn dma_without_block() -> u64 {
    DMA_NO_BLOCK.swap(0, Ordering::Relaxed)
}

/// [`dma_addr`] for the renderer to use when it likes. It gets none of the RAM whose writes somebody has to hear
/// of (a CPU translator, which may have code from there), since nobody would tell of these. The renderer uses a null pointer as
/// it is, so it gets the same place in `elsewhere`: as much memory as the RAM, empty at first and never the guest's.
fn dma_pointer(
    ram: &Arc<GuestRam>,
    area: Option<&Arc<GuestRam>>,
    elsewhere: &OnceLock<Option<GuestRam>>,
    gpa: u64,
) -> Option<emu_gfxstream::DmaAddr> {
    let in_ram = ram.host_range(gpa, 1).is_some();
    if !ram.reports_writes() || !in_ram {
        let at = dma_addr(Some(ram), area, gpa);
        if !in_ram && at.as_ref().is_some_and(|a| a.hold.is_none()) {
            DMA_NO_BLOCK.fetch_add(1, Ordering::Relaxed);
        }
        return at;
    }
    if DMA_REFUSED.fetch_add(1, Ordering::Relaxed) == 0 {
        eprintln!(
            "emu: the renderer asked for guest RAM at {gpa:#x} to use directly, which simee's own CPU can't allow; it gets empty memory instead, so that image is wrong"
        );
    }
    let host = elsewhere.get_or_init(|| GuestRam::sparse(ram.base(), ram.len()).ok()).as_ref()?.host_range(gpa, 1)?;
    Some(emu_gfxstream::DmaAddr { host, hold: None })
}

/// The GPU of a boot whose vCPUs started while its renderer was still initializing.
pub(crate) struct LateGpu {
    init: Option<RendererInit>,
    tx: std::sync::mpsc::SyncSender<virtio::deferred::Built>,
    make: Option<GpuMaker>,
    mem: Arc<GuestRam>,
    as_area: Option<Arc<GuestRam>>,
}

impl LateGpu {
    /// On a thread of its own: waits for the renderer, installs its DMA translator and hands the
    /// guest its GPU. An init that failed stops the machine with the error (the boot used to fail
    /// with it before the vCPUs started), and the GPU refuses to activate. The thread returns the
    /// renderer whose DMA translator it installed, to remove at teardown.
    pub(crate) fn finish(
        mut self,
        cpus: Weak<Cpus>,
        timings: bool,
    ) -> std::io::Result<std::thread::JoinHandle<Option<Arc<emu_gfxstream::Renderer>>>> {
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

impl Drop for LateGpu {
    /// Not finished (the boot failed before its vCPUs started): the init goes back to
    /// [`PENDING`], so [`settled`] waits it out and a later boot claims it.
    fn drop(&mut self) {
        if let Some(init) = self.init.take() {
            *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(init);
        }
    }
}

/// What a reboot does once the old machine is gone: the display goes blank, and the memory its
/// renderer threads freed goes back to the host, which their heaps would otherwise keep: about 40 MiB
/// more each reboot, to over 1 GiB (#4805).
pub(crate) fn between_boots(display: &dyn crate::display::DisplaySink, verbose: bool) {
    blank_until_next_post(display, verbose);
    let t = Instant::now();
    let bytes = emu_hvf::host::trim_heap();
    if verbose && bytes > 0 {
        eprintln!("emu: reboot: {} MiB of freed memory given back to the host in {} ms", bytes >> 20, t.elapsed().as_millis());
    }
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

/// The renderer as the `opengles` and `GLProcessPipe` pipes use it. Process cleanups run on a
/// thread of their own (they free a dead process's GL objects, and may wait on its render
/// threads), never on the pipe device's.
pub(crate) struct GlPipes {
    renderer: Arc<emu_gfxstream::Renderer>,
    dead: Mutex<Option<std::sync::mpsc::Sender<u64>>>,
}

impl GlPipes {
    pub(crate) fn new(renderer: Arc<emu_gfxstream::Renderer>) -> GlPipes {
        GlPipes { renderer, dead: Mutex::new(None) }
    }
}

struct Channel(emu_gfxstream::RenderChannel);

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

/// The `opengles` pipe's host end, for a guest whose GLES encoder goes over it ([`GpuSpec::pipe_gles`]).
pub(crate) fn gl_pipes(
    spec: Option<&GpuSpec>,
    renderer: Option<&Arc<emu_gfxstream::Renderer>>,
) -> Option<Arc<dyn pipe::opengles::GlBackend>> {
    let r = spec.filter(|s| s.pipe_gles).and(renderer)?;
    Some(Arc::new(GlPipes::new(r.clone())))
}

/// Holds the ticker's notices, then blanks: in the other order a notice between the two would
/// have readers read the last boot's post back over the black frame.
fn hold_then_blank(display: &dyn crate::display::DisplaySink, hold: Option<(&crate::display::PostTicker, crate::display::Hold)>) {
    if let Some((ticker, until)) = hold {
        ticker.hold_until(until);
    }
    display.blank();
}

/// `result`, once no renderer init is left mid-flight when it is an error.
pub(crate) fn settled<T>(result: Result<T>) -> Result<T> {
    if result.is_err() {
        settle_renderer();
    }
    result
}

/// What the goldfish pipe does when the guest's last reference to a color buffer goes. The
/// process-wide renderer is looked up then: it may still be initializing now.
pub(crate) fn release_on_last_ref() -> crate::devices::goldfish_pipe::OnLastRef {
    Arc::new(|handle| {
        if let Some(r) = RENDERER.get() {
            let _ = r.release_color_buffer(handle);
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::layout::RAM_BASE;

    fn spec(lib64: PathBuf) -> GpuSpec {
        GpuSpec {
            lib64,
            width: 720,
            height: 1280,
            verbose: true,
            display: Arc::new(crate::display::FrameStore::default()),
            // On arm64 Linux the renderer has no host GL (see `NEEDS_HOST_GL`).
            vulkan_only: cfg!(target_os = "linux"),
            virtual_queue: false,
            pipe_gles: false,
            image_features: Vec::new(),
            features_off: Vec::new(),
            pinned_features: None,
            vulkan_maps: Default::default(),
            metal_present: false,
            vsync_hz: 60,
            pages: Default::default(),
        }
    }

    #[test]
    fn the_projects_features_come_before_the_environments() {
        let all = |pinned, env: Option<&str>| with_pinned(pinned, env.map(str::to_owned));
        assert_eq!(all(Some("a:1"), Some("a:2")).as_deref(), Some("a:1,a:2"));
        assert_eq!((all(Some("a:1"), None).as_deref(), all(None, Some("a:2")).as_deref()), (Some("a:1"), Some("a:2")));
        assert_eq!((all(None, None), all(None, Some(""))), (None, None));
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
    fn the_renderer_gets_no_pointer_into_ram_that_is_listened_to() {
        let [ram, area] = [0x4000_0000, 0x8000_0000].map(|at| Arc::new(GuestRam::new(at, 0x8000).expect("ram")));
        let elsewhere = OnceLock::new();
        let at = |gpa| dma_pointer(&ram, Some(&area), &elsewhere, gpa).map(|a| a.host.as_ptr());
        let of = |ram: &GuestRam, gpa| ram.host_range(gpa, 1).map(|r| r.as_ptr());
        assert_eq!(at(0x4000_1000), of(&ram, 0x4000_1000));
        dma_refusals();
        assert_eq!(dma_without_block(), 0, "guest RAM has no blocks");
        ram.on_write(Box::new(|_, _| ())).expect("the first listener");
        let given = at(0x4000_1000);
        let empty = elsewhere.get_or_init(|| panic!("it isn't there yet"));
        assert_eq!(given, of(empty.as_ref().expect("memory"), 0x4000_1000));
        assert!(given.is_some() && given != of(&ram, 0x4000_1000), "neither null nor the guest's");
        assert_eq!(empty.as_ref().map(|e| (e.base(), e.len())), Some((ram.base(), ram.len())), "as much after it as in the RAM");
        assert_eq!(at(0x8000_1000), of(&area, 0x8000_1000), "nobody listens to the address space's area");
        assert_eq!(at(0x9000_0000), None);
        assert_eq!(dma_refusals(), 1, "an address that isn't memory isn't counted");
        assert_eq!(dma_without_block(), 1, "the one in the area");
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
        let f = renderer_features(true, false, &[], &[], None);
        for want in
            ["RefCountPipe:enabled", "GlDirectMem:enabled", "HasSharedSlotsHostMemoryAllocator:enabled", "VulkanVirtualQueue:enabled"]
        {
            assert!(has(&f, want), "{want} missing from {f}");
        }
        // An image that doesn't advertise it, or a guest on the GLES encoder: one queue.
        let one = renderer_features(false, false, &[], &[], None);
        assert!(has(&one, "RefCountPipe:enabled") && !one.contains("VulkanVirtualQueue"), "{one}");
        // Overrides come last, so they win.
        assert!(renderer_features(true, false, &[], &[], Some("VulkanVirtualQueue:disabled")).ends_with(",VulkanVirtualQueue:disabled"));
    }

    #[test]
    fn api_33_and_34_go_without_direct_memory_the_renderer_cant_share() {
        let of = VulkanMaps::of_api;
        assert_eq!([of(Some(30)), of(Some(32))], [VulkanMaps::Blocks; 2]);
        assert_eq!(of(Some(33)), VulkanMaps::BlocksOrSizedBlobs);
        assert_eq!(of(Some(34)), VulkanMaps::BlocksOrBlobs);
        assert_eq!([of(Some(35)), of(Some(37)), of(None)], [VulkanMaps::Blobs; 3]);
        for maps in [VulkanMaps::Blocks, VulkanMaps::BlocksOrSizedBlobs, VulkanMaps::BlocksOrBlobs] {
            assert_eq!(without_direct_memory(maps, true, true, || Ok::<(), &str>(())), None, "{maps:?}: shared");
        }
        let cant = || Err("an unknown build");
        let off = |maps, stay, tells_size| without_direct_memory(maps, stay, tells_size, cant);
        assert_eq!(off(VulkanMaps::Blocks, true, true), None, "its vkAllocateMemory needs the feature");
        assert_eq!(off(VulkanMaps::BlocksOrBlobs, true, false), Some("GlDirectMem"), "on every host, with every renderer");
        assert_eq!(off(VulkanMaps::BlocksOrSizedBlobs, true, true), Some("GlDirectMem"), "it learns the blob's size");
        assert_eq!(off(VulkanMaps::BlocksOrSizedBlobs, true, false), None, "a blob of size 0 would abort the app");
        for maps in [VulkanMaps::BlocksOrBlobs, VulkanMaps::BlocksOrSizedBlobs] {
            assert_eq!(off(maps, false, true), None, "blobs whose memory is reused are no better");
        }
        // Newer guests map blobs: the renderer isn't touched.
        assert_eq!(without_direct_memory(VulkanMaps::Blobs, true, true, || -> Result<(), &str> { panic!("asked") }), None);
        let f = renderer_features(false, false, &[], &["GlDirectMem"], None);
        assert!(f.rfind("GlDirectMem:disabled") > f.rfind("GlDirectMem:enabled"), "the last one wins: {f}");
    }

    /// Where the memory isn't Metal's, on any host: the renderer hands over a descriptor (#5219).
    #[test]
    fn api_34_maps_blobs_under_software_vulkan() {
        let features = "VulkanAllocateHostMemory:enabled";
        assert!(emu_gfxstream::metal_memory(features).is_err() && blobs_stay(features));
        let off = without_direct_memory(VulkanMaps::BlocksOrBlobs, blobs_stay(features), false, || Err("not Metal's"));
        assert_eq!(off, Some("GlDirectMem"));
    }

    /// Linux has no way to share a block, so API 34 maps blobs there, whichever renderer it is, and
    /// API 33 with one that tells it their size (#5317).
    #[test]
    #[cfg(target_os = "linux")]
    fn api_33_and_34_map_blobs_on_linux() {
        let r = emu_gfxstream::fake::renderer();
        let off = |api, tells| without_direct_memory(VulkanMaps::of_api(Some(api)), blobs_stay(""), tells, || r.enable_direct_memory(""));
        assert!(!r.tells_blob_size(), "an unknown renderer");
        assert_eq!([32, 33, 34, 35].map(|api| off(api, r.tells_blob_size())), [None, None, Some("GlDirectMem"), None]);
        assert_eq!(off(33, true), Some("GlDirectMem"));
    }

    #[test]
    fn every_guest_sees_vulkan_1_3_as_on_stock() {
        // Stock 37.2.13 caps every image's Vulkan at 1.3.0 (#1211); an override still wins.
        for (queue, pipe) in [(true, false), (false, false), (false, true)] {
            let f = renderer_features(queue, pipe, &[], &[], None);
            assert!(f.split(',').any(|x| x == "GuestVulkanMaxApiVersion:1.3.0"), "{f}");
        }
        let lifted = renderer_features(true, false, &[], &[], Some("GuestVulkanMaxApiVersion:1.4.0"));
        let caps: Vec<&str> = lifted.split(',').filter(|x| x.starts_with("GuestVulkanMaxApiVersion:")).collect();
        assert_eq!(caps.last(), Some(&"GuestVulkanMaxApiVersion:1.4.0"), "{lifted}");
    }

    #[test]
    fn a_software_driver_never_has_the_guest_map_its_own_memory() {
        use emu_gfxstream::flags::{USE_EXTERNAL_BLOB, USE_SYSTEM_BLOB};
        use emu_gfxstream::{Icd, named_driver_environment};
        let named = |manifest: &str| {
            let env = named_driver_environment(std::path::Path::new(manifest));
            env.into_iter().find(|(k, _)| *k == "ANDROID_EMU_VK_ICD").and_then(|(_, v)| v)
        };
        let ours = |icd: Icd| Some(std::ffi::OsString::from(icd.name()));
        for (icd, system) in [
            (ours(Icd::Lavapipe), true),
            (named("/usr/share/vulkan/icd.d/lvp_icd.x86_64.json"), true),
            (ours(Icd::SwiftShader), false),
            (named("/usr/share/vulkan/icd.d/radeon_icd.json"), false),
        ] {
            let flags = blob_flags(false, false, icd.as_deref());
            assert_ne!(flags & USE_EXTERNAL_BLOB, 0, "{icd:?}: always as descriptors");
            assert_eq!(flags & USE_SYSTEM_BLOB != 0, system, "{icd:?}");
            // On macOS too, and any driver that isn't Metal's (#5219).
            assert_eq!(blob_flags(true, false, icd.as_deref()), USE_EXTERNAL_BLOB | USE_SYSTEM_BLOB, "{icd:?}");
        }
        assert_eq!(blob_flags(true, false, None), USE_EXTERNAL_BLOB | USE_SYSTEM_BLOB);
        for icd in [Icd::MoltenVk, Icd::KosmicKrisp] {
            assert_eq!(blob_flags(true, true, ours(icd).as_deref()), 0, "{icd:?}: Metal's have no descriptor");
            let without = blob_flags(true, false, ours(icd).as_deref());
            assert_eq!(without, USE_EXTERNAL_BLOB | USE_SYSTEM_BLOB, "{icd:?}: its memory isn't Metal's");
        }
    }

    #[test]
    fn pipe_guests_get_no_virtio_gpu_extensions() {
        let has = |f: &str, want: &str| f.split(',').any(|x| x == want);
        let pipe = renderer_features(false, true, &[], &[], None);
        assert!(has(&pipe, "VirtioGpuNext:disabled") && has(&pipe, "VirtioGpuNativeSync:disabled"), "{pipe}");
        assert!(has(&pipe, "RefCountPipe:enabled") && has(&pipe, "GlDirectMem:enabled"), "{pipe}");
        assert!(!pipe.contains("HasSharedSlots"), "no shared slots for API 29-30 gralloc: {pipe}");
        assert!(!renderer_features(false, false, &[], &[], None).contains("VirtioGpu"), "virtio-gpu guests keep the defaults");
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
            let f = renderer_features(queue, pipe, &["YuvCache"], &[], None);
            assert!(has(&f, "YuvCache:enabled"), "{f}");
            assert!(!renderer_features(queue, pipe, &[], &[], None).contains("YuvCache"), "not asked for: the renderer's default");
        }
        // And one the image's list leaves out is turned off, unless the override asks for it.
        let seqno = "VulkanQueueSubmitWithCommands";
        assert!(has(&renderer_features(false, true, &[], &[seqno], None), "VulkanQueueSubmitWithCommands:disabled"));
        let on = renderer_features(false, true, &[], &[seqno], Some("VulkanQueueSubmitWithCommands:enabled"));
        assert!(on.ends_with(",VulkanQueueSubmitWithCommands:enabled"), "{on}");
        // Overrides still win.
        let off = renderer_features(true, false, &["YuvCache"], &[], Some("YuvCache:disabled"));
        assert!(off.ends_with(",YuvCache:disabled"), "{off}");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn only_a_guest_on_angle_with_a_readable_renderer_runs_without_gl() {
        let nowhere = std::env::temp_dir().join(format!("emu-vmm-no-renderer-{}", std::process::id()));
        assert!(!runs_without_gl(true, &nowhere), "no renderer file: it keeps GL");
        assert!(!runs_without_gl(false, &nowhere), "a guest on the GLES encoder keeps GL");
    }

    /// Serializes the tests that use the process-wide `PENDING` slot.
    static SLOT: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A launch that fails before it claims the renderer returns only after the init thread is
    /// done: exiting mid-dlopen or mid-EGL-init could crash or hang the process.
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
    fn late_gpu() -> (LateGpu, virtio::deferred::Deferred, std::sync::mpsc::SyncSender<Result<Arc<emu_gfxstream::Renderer>>>) {
        let (init_tx, init) = std::sync::mpsc::sync_channel(1);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let make: GpuMaker = Box::new(|_| panic!("no renderer to build a GPU on"));
        let late = LateGpu { init: Some(init), tx, make: Some(make), mem, as_area: None };
        (late, virtio::gpu::deferred((RAM_BASE, 0x10_0000), rx, virtio::deferred::Hooks::default()), init_tx)
    }

    /// A boot that fails between attaching its late GPU and starting its vCPUs leaves the renderer
    /// init pending, so `settled` waits it out and a later boot claims it.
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
    /// On Linux it needs neither `/dev/kvm` nor that path, only the fork's `lib64`, and runs
    /// on lavapipe.
    #[test]
    #[ignore = "needs a gfxstream renderer and a host GPU"]
    fn renderer_init_off_thread() {
        let _slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let lib64 = std::env::var_os("EMU_RENDERER_LIB64")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").expect("HOME")).join("Library/Android/sdk/emulator/lib64"));
        emu_gfxstream::link_beside_exe(&lib64);
        let icd = if cfg!(target_os = "linux") { emu_gfxstream::Icd::Lavapipe } else { emu_gfxstream::Icd::MoltenVk };
        emu_gfxstream::configure_environment(lib64.parent().expect("launcher dir"), icd);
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
        let translate: emu_gfxstream::DmaTranslator = Box::new(move |gpa| dma_addr(Some(&ram), None, gpa));
        assert!(r.set_dma_translator(Some(translate)).is_ok());
        let _ = r.set_dma_translator(None);
        println!("vulkan ok: {}, capsets: {caps}", emu_gfxstream::vulkan_ok());
        // Claimed once; later boots (guest reboots) reuse it.
        assert!(Arc::ptr_eq(&r, &renderer(&spec(lib64)).expect("again")));
    }
}
