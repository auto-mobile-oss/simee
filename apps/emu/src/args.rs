//! The SDK emulator's command line: single-dash long flags, some taking a value.
use anyhow::{Context, Result, bail};
use emu_vmm::pipe::camera::{Facing, SourceSpec};
use sim_core::emu_flags::{self as stock_flags, Class};
use sim_core::guest_flags::{self, GuestFlags};

use crate::first_boot::DiskCache;

pub const USAGE: &str = "\
usage: emu -avd NAME [options]
       emu @NAME [options]
       emu -avd NAME -dry-run   (print the boot plan without booting; any host)
       emu -list-avds | -version | -accel-check
       emu -create-avd NAME -sysdir system-images/android-36/google_apis/arm64-v8a [-lcd 720x1280@320] [-cores N] [-memory MB] [-profile software-lite]
                  (-create-avd boots the first AVD of an image to settle it and keeps its settled user data to
                   start the image's later AVDs from; -no-golden skips that for a pristine first boot)
       emu -create-avd NAME -backend container [-lcd WxH@DPI]   (Linux: an AVD for a container; no system image needed)
       emu -clone-avd NAME -from GOLDEN   (copy-on-write clone of a stopped AVD's settled simee disks)
       emu -delete-avd NAME               (refused while any emulator, simee or stock, runs it)
       emu -provision API [-tag google_apis] [-abi arm64-v8a] [-no-renderer] [-dry-run] [-create-avd NAME [-lcd WxH@DPI] [-cores N] [-memory MB] [-profile software-lite]]
       emu -provision-renderer [-dry-run]
       emu -provision-package PACKAGE [-dry-run]
       emu -provision-dhu [-dhu-beta] [-accept-licenses] [-dry-run]
       emu -provision-tracing VERSION [-dry-run]
       emu -list-images [-tag TAG] [-abi arm64-v8a]

provisioning (no Java or sdkmanager; SDK at $ANDROID_HOME, default ~/Library/Android/sdk):
  -provision API    install platform-tools, system-images;android-API;TAG;ABI (API: 36, 36.1, ...)
                    and the gfxstream renderer: Google's, unless the SDK already has one, and
                    simee's own where that is the default (see -provision-renderer)
  -provision-package PACKAGE
                    install one package: platform-tools, build-tools;36.0.0, platforms;android-36
  -channel CHANNEL  with -provision and -list-images: also take images from beta, dev or canary
  -provision-renderer
                    install or update just the renderer: lib64 of the emulator package, into
                    $ANDROID_HOME/simee/renderer/<revision>, and the pinned gfxstream fork
                    release over it, into simee/renderer-fork/<tag> (SHA-256 checked); the
                    fork's loads on Linux and Apple silicon and Google's elsewhere, unless
                    SIMEE_RENDERER_SOURCE=prebuilt or fork says (a boot then runs that one or
                    fails); both then initialize the renderer once, so its Metal shaders are cached
                    before the first boot
  -provision-dhu    install Google's Android Auto Desktop Head Unit (extras;google;auto) into
                    $ANDROID_HOME/extras/google/auto, only when asked; it is under the SDK license,
                    which -accept-licenses accepts (simee never bundles it). -dhu-beta picks the
                    beta (r2.1) over the stable release (r2.0)
  -provision-tracing VERSION
                    fetch libtracing_perfetto.so VERSION (androidx.tracing:tracing-perfetto-binary,
                    Apache-2.0) from Google's Maven into $ANDROID_HOME/simee/tracing-perfetto/VERSION,
                    only when asked: its SHA-256 is pinned. ui_updates {source: trace} pushes it to
                    an app that bundles Compose's runtime-tracing without it; the app's answer names
                    the version (requiredVersion)
  -no-renderer      with -provision: skip the renderer (Android then stops short of boot_completed);
                    with -avd: skip the renderer check and boot even when there is none, a boot
                    that stops short (refused otherwise)
  -renderer DIR     load the gfxstream renderer from DIR (a lib64 with libgfxstream_backend); also
                    SIMEE_RENDERER=DIR. Wins over the SDK's and simee's own; a DIR without the
                    library, or built for another architecture, is an error, not a fallback
  -project-file FILE  take the settings a project pins for this kind of host ([android.host.CLASS] in
                    FILE; docs/host-settings.md). Without it, those of the simee.toml or
                    .simee/android.toml at or above the working directory (EMU_PROJECT_LOOKUP=off: none).
                    A flag wins over a pin; memory and cores are for phones, tablets and foldables
  -profile NAME     software-lite: a phone whose frames are drawn on the CPU (x86_64 Linux), 540x960
                    at 240 dpi and a 30 Hz display (hw.lcd.vsync=30), for a quieter host
                    (docs/android.md, Software mode). With -create-avd it makes such an AVD (an
                    explicit -lcd wins). At boot on x86_64 Linux, with KVM or without, it is
                    already the default when headless (-no-window, CI set, or no display), unless
                    the AVD sets its own hw.lcd.vsync or screen; the AVD's files are never changed.
                    -profile software-lite forces it on a phone (other form factors keep their
                    screens), -profile full keeps the AVD's own display. A boot on Apple silicon or
                    arm64 Linux uses the AVD's own display and refuses -profile software-lite
  -no-golden        with -create-avd: don't boot the image once to keep a settled golden user data
                    (the new AVD first-boots fresh, as stock's does)
  -require-golden   with -create-avd: exit non-zero when the golden user data can't be built or started
                    from (an image this host can't boot, a failed boot), instead of warning; the
                    command `tooling_apply` prints for a golden rebuild passes it
  -tag TAG          default, google_apis (default), google_apis_playstore, android-wear, ...
  -abi ABI          default arm64-v8a
  -dry-run          resolve and print URL, size and sha1 without downloading; with -avd, print
                    the boot plan (cmdline, bootconfig, boot props, disks, devices) instead of booting
  -refresh          with -provision and -list-images: fetch the repository manifests again, not
                    the copies cached for 24 hours
  -list-images      system images available for this host (all tags unless -tag)

options:
  -cores N          vCPUs (default: hw.cpu.ncore); in a container, how many processors' time it may
                    use (default: no limit)
  -memory MB        guest RAM (default: hw.ramSize); in a container, the most it may use (default:
                    no limit)
  -port N           console port; adb uses N+1
  -ports C,A        console port C and adb port A, independent of each other (the later of -port and -ports wins)
  -id NAME          the instance id discovery files (avd.id) and the console's `avd id` show
  -android-serialno S
                    the guest's ro.serialno (default EMULATOR0EMURS0)
  -report-console S send the bound console port to S before the guest starts, as stock does:
                    tcp:<port>[,server][,max=<seconds>][,ipv6] or unix:<path>[,server][,max=<seconds>]
                    (the port as decimal text, then the connection closes; a client tries once a
                    second, 10 times by default; any failure ends the launch)
  -quit-after-boot T
                    exit 0 as soon as the guest reports boot completed (T, a positive number of
                    seconds, is checked; as in stock, it never ends a boot early)
  -delay-adb        hold adb clients (the device shows offline) until the guest reports boot
                    completed, as stock's help says (stock 37.2.13 doesn't hold vsock adbd)
  -shell            the guest console on this terminal: stdin goes to it, its output to stdout,
                    and init is asked to start its console shell there (androidboot.console).
                    On x86_64 Linux only the output is shown: stdin isn't sent to the guest
  -shell-serial stdio
                    the same as -shell; stock's other devices (tcp:..., fdpair:...) are refused
  -read-only        keep every disk write in memory (several instances per AVD)
  -kernel F, -ramdisk F, -system F (or -image F), -vendor F
                    boot these image files instead of the AVD's system image's (only read)
  -data F           user data disk F instead of the AVD's own (created as an empty ext4
                    filesystem of disk.dataPartition.size when missing; written in place by
                    one instance at a time, reset by -wipe-data; with -read-only kept in memory
                    and never created). Stock's files are refused: anything in the SDK, the
                    AVD directory's own files, a file under a .qcow2 overlay
  -partition-size MB
                    how large a new user data disk is made, instead of the AVD's
                    disk.dataPartition.size; one that exists keeps its size (-wipe-data)
  -cache F          cache disk F instead of the AVD's own, made when missing, with -data's rules
  -cache-size MB    how large a new cache disk is made (66)
  -encryption-key F the disk that holds user data's encryption key instead of the AVD's own, a
                    copy of the system image's when missing, with -data's rules
  -sdcard F         SD card image F (mksdcard makes one) for an AVD with hw.sdCard=yes, with -data's
                    rules, but never created or wiped; ignored with a warning when hw.sdCard=no
  -writable-system  system and vendor writes persist, as stock's: `adb root` and `adb remount`
                    make /system writable, in the AVD's own copy (<avd>/simee/system.img,
                    copied from -system F when given, and vendor.img from -vendor F);
                    with -read-only the writes stay in memory, but a missing copy is still
                    made, without the instance lock
  -wipe-data        reset user data before booting
  -show-kernel      print the guest console, every kernel and init message (without it the
                    console, <avd>/simee/console.log, gets only critical ones and panics, like
                    stock; EMU_CONSOLE=full logs everything there without printing it)
  -logcat TAGS      stream the guest's logcat (filter TAGS, e.g. '*:I') to stdout
  -logcat-output F  stream it to file F instead (all of it unless -logcat; F rolls over to F.1
                    at 4 MiB)
  -verbose          diagnostics, including vCPU exit counts at shutdown
  -no-boot-anim     skip the boot animation
  -debug-boot       this boot only, make a user-build (Play Store) image debuggable so `adb root`
                    works: appends a debug ramdisk with the userdebug SELinux policy of the
                    google_apis image of the same API level (emu -provision API -tag google_apis)
                    and reports the boot as unlocked (verifiedbootstate orange). The next boot
                    without it is a normal user build again
  -unmodified-image boot the Android image exactly as shipped. By default emu changes a few things of
                    it in memory, never in its files, to boot faster or past known faults
                    (docs/android.md, \"What emu changes in the Android image\"). For every boot of
                    one AVD: simee.image=unmodified in its config.ini. Refused together with
                    -debug-boot, -balloon and whatever else changes the image
  -allow-suspend    let Android sleep (suspend to RAM) while its screen is off, as a phone does; adb
                    drops for as long. A console `clock step` of 5 minutes or more then passes as
                    sleep: the clock moves, uptime doesn't. Not for arm64 images on Linux yet. For every
                    boot of one AVD: simee.suspend=allow in its config.ini. -prop qemu.allowsuspend=1 is
                    the same
  -accel MODE       x86_64 Linux: auto (default: the guest runs on KVM when /dev/kvm is usable,
                    else on simee's own x86-64 CPU, several times slower), on (KVM or fail), off
                    (simee's own CPU); -no-accel is -accel off
  -backend MODE     auto (default: a virtual machine) or container (Linux, experimental): Android 15's
                    own programs on the host's kernel, with no virtual machine. For an API 35 AVD of
                    the host's architecture; it runs simee's pinned container image, not the AVD's
                    system image, which needn't be installed (docs/android.md, \"Container backend\"). With -accel-check: what
                    this host lacks for it
  -container-pull   with -backend container: download that image if it isn't there (about 730 MB),
                    and with -gpu lavapipe its driver (about 21 MB)
  -disk-cache MODE  auto (default: what the guest flushes is on the drive, once the device's
                    first boot is over; a power cut before that starts it over), fsync
                    (from the start) or unsafe (never: the disks sync once when the machine
                    stops); SIMEE_DISK_CACHE sets it for a boot without the flag
  -gpu MODE         rendering mode, default auto (host GPU through MoltenVK):
                      auto, host     host GPU through MoltenVK, software if that fails
                      lavapipe, swangle, angle_indirect
                                     software Vulkan (lavapipe): no GPU, CI, headless
                      swiftshader, swiftshader_indirect
                                     software Vulkan (SwiftShader)
                      software, guest
                                     lavapipe, with stock's notice: SDK images have no
                                     in-guest renderer, so guest rendering isn't possible
                      off, none      no renderer, no graphics
                      metal          host, and posted frames also go to simee as IOSurfaces
                                     copied on the GPU (experimental, macOS; issue #356)
                    An AVD's hw.gpu.mode (guest, software, lavapipe, ...) applies when -gpu
                    isn't given; the flag wins.
                    On Linux hosts every mode but swiftshader runs simee's lavapipe, where its
                    renderer is installed (-provision-renderer) and the host has the X11
                    libraries it links; otherwise SwiftShader. In a container (-backend container)
                    lavapipe, swangle and angle_indirect run simee's lavapipe for Android; every
                    other mode, auto included, is the image's SwiftShader.
  -gpu-driver FILE  x86_64 Linux: the Vulkan driver gfxstream loads, by its manifest (for example
                    /usr/share/vulkan/icd.d/radeon_icd.json), instead of the mode's;
                    ANDROID_EMU_VK_SELECT_GPU picks a device on it
  -no-audio         the sound card stays silent and no host audio device is opened (-audio none)
  -grpc <port>      serve the gRPC service (audio only) on <port>; off without it, unless
                    SIMEE_EMU_GRPC=1 (the first free port from 8554) or =<port>
  -allow-host-audio the guest records from the host's default microphone (otherwise silence)
  -netspeed S       initial network speed: gsm, hscsd, gprs, umts, edge, hsdpa, lte, evdo, 5g,
                    full (default), <kbps> or <up>:<down>; `network status` reports it, traffic
                    isn't shaped yet
  -netdelay D       initial network latency: gsm, gprs, edge, umts, ..., none (default), <ms> or
                    <min>:<max>; reported the same way
  -net-segment SPEC join a link segment (#539): a second NIC, eth1, on a link subnet whose frames
                    go to the other members' emu processes, multicast included, so mDNS reaches them.
                    SPEC is dir=PATH,subnet=N,member=K (one directory per segment, created if
                    missing and kept private to you; emu refuses a path that another user owns
                    or can write to, parents included; member 0..15; the link adapter will plan
                    these, #535); the NAT and eth0 are unchanged. Apple silicon,
                    and x86_64 Linux
  -bt-netsim GROUP  bridge Bluetooth to GROUP's netsimd (#435): devices in one group discover and
                    pair with each other, as stock emulators on one host do. emu joins the group's
                    netsimd or starts the SDK's (emulator/netsimd); it stops itself 15 s after its
                    last device leaves. Also SIMEE_BT_NETSIM=GROUP, and a bt-netsim link names its
                    own. Without a group (the default) Bluetooth is a controller with no peers
  -balloon          add a virtio-balloon (not on the stock board): the guest reports pages that
                    stay free and emu gives them back to the host, so an idle device shrinks.
                    Its driver loads at first stage from the image's own system_dlkm (no root);
                    the console's `memory target <MiB>` inflates it
  -thp on|off|auto  transparent huge pages for guest RAM on Linux KVM (madvise): fewer stage-2
                    faults and TLB misses. auto (the default) is on, and off with -balloon,
                    whose fine-grained discard huge pages work against
  -ksm              advise guest RAM mergeable so the host's KSM can share identical pages between
                    devices (Linux KVM; needs /sys/kernel/mm/ksm/run = 1). Saves memory, but on
                    some hosts idle devices then keep nearly every CPU busy; measure yours
  -camera-back S    the back camera's source: emulated (the test card), webcam0 (the host's first
                    camera; webcam1, ...), none, or a simee source id (pattern:testcard, qr:TEXT,
                    text:TEXT, image:PATH, solid:COLOR, webcam:NAME, or an id -webcam-list
                    prints); default hw.camera.back
  -camera-front S   the same for the front camera (default hw.camera.front)
  -webcam-list      print the host's cameras and exit
  -camera-hq-edge   leave the guest camera HAL's high quality edge processing on (off by default)
  -screen MODE      touch or multi-touch (the guest gets a touch screen) or no-touch (it gets
                    none), instead of hw.screen
  -vsync-rate HZ    the display's refresh rate, 1 to 240, instead of hw.lcd.vsync
  -prop NAME=VALUE  a boot property for the guest's qemu-props, as stock's (repeatable; after the
                    AVD's boot.prop, and a repeated NAME replaces the earlier value). Recent images'
                    qemu-props set most names as vendor.NAME and SELinux decides which it may set,
                    so the image's own properties (debug.sf.*, ro.surface_flinger.*) can't be
                    changed this way (docs/research/idle-vsync.md). In a container
                    (-backend container), ro.* and androidboot.* names go to init's arguments and
                    the rest are set by an init script before anything starts
  -timezone ZONE    the guest's time zone, a zoneinfo name such as Europe/Paris (default: the
                    host's)
  -change-locale L  the guest's locale, such as fr-FR; also -change-language fr and
                    -change-country CA. Set once the guest has booted, then the framework restarts
  -selinux MODE     permissive (or disabled, which is permissive too)
  -lowram           a low-memory device: no memory added to hw.ramSize, a heap to match, and
                    ro.config.low_ram with 512 MB or less
  -append-userspace-opt KEY=VALUE
                    a bootconfig entry for the guest's init, such as androidboot.foo=1 (repeatable)
  -bootchart N      ask init to chart the boot for N seconds (1 to 900)
  -dalvik-vm-checkjni
                    check JNI calls in the guest (dalvik.vm.checkjni)
  -phone-number N   the SIM's own number, up to 15 digits
  -no-sim           no SIM card in the phone (and so no mobile data)
  -feature F        turn an image feature on (Name) or off (-Name), several joined by commas:
                    DeviceSkinOverlay, DeviceStateOnBoot, GuestAngle, VirtioDualModeMouse,
                    VirtioSndCard, VirtioWifi, VulkanVirtualQueue, YUV420888toNV21, YUVCache; also
                    ANDROID_EMULATOR_FEATURES. Any other name is ignored with a warning
  -code-cache-mb N  MiB of translated code to keep where simee's own x86-64 CPU runs the guest, 64 to
                    1024 (512): fewer take less memory, and apps open slower. It wins over
                    EMU_X86_CODE_CACHE_MB, and changes nothing on KVM
  -sensors-on-change
                    send a sensor's value once when the guest enables it and then only when it
                    changes (console `sensor set`, rotation, the hinge), at most once per the
                    guest's set-delay, instead of every enabled sensor every tick as stock does:
                    an idle device's sensor feed then costs no host wakeups (#204). Needs API 31+,
                    whose sensors HAL replays continuous sensors (accelerometer, gyroscope,
                    magnetometer) at the app's rate from the last value and already drops
                    repeated on-change values, so apps see little difference; on older images
                    emu prints a notice and keeps stock's feed
  -strict-flags     refuse any SDK emulator flag emu doesn't implement, instead of ignoring it
                    with a warning on stderr
  -simee-lenient-flags
                    ignore the flags that change what boots (-fuchsia) with a
                    warning on stderr, instead of refusing them
A flag that changes what boots and that emu doesn't implement (-fuchsia) is refused by name: ignoring it
boots another device than the script asked for. Other SDK emulator flags are ignored with a warning on stderr naming them
(the table: docs/android.md, SDK emulator flags).
A flag stock doesn't have either is refused, as stock refuses it.
";

/// Whether this build boots x86_64 guests on Linux, the only ones `-accel` chooses a CPU for: on a Mac the
/// hypervisor is the only accelerator, so there `-accel` is listed as not implemented.
const SOFTWARE_MODE: bool = cfg!(soft);

#[derive(Debug, Default)]
pub struct Opts {
    pub avd: Option<String>,
    pub list_avds: bool,
    /// `-webcam-list`: the host's cameras, as stock prints them.
    pub webcam_list: bool,
    /// `-screen` and `-vsync-rate`: `config.ini` keys this launch replaces ([`Opts::load`]).
    pub hw: Vec<(&'static str, String)>,
    pub version: bool,
    pub help: bool,
    pub accel_check: bool,
    /// `-accel on|off|auto`, `-no-accel`: None is auto. x86_64 Linux only: on a Mac the
    /// hypervisor is the only accelerator.
    pub accel: Option<bool>,
    /// `-accel` or `-no-accel` was given, `auto` too: a project's pin doesn't count ([`crate::pins`]).
    pub accel_named: bool,
    /// `-thp` was given, `auto` too.
    pub thp_named: bool,
    /// `-project-file`: where the pins are read from.
    pub project_file: Option<std::path::PathBuf>,
    /// The file whose pins this boot has, a full path (`crate::pins`).
    pub pinned_in: Option<std::path::PathBuf>,
    /// The renderer source a project pins.
    pub renderer_source: Option<emu_sdk::fork::Preference>,
    /// The renderer features a project's pins ask for (`VulkanExternalMemoryMode:DmaBuf`).
    pub renderer_features: Option<String>,
    pub cores: Option<u32>,
    pub memory_mb: Option<u64>,
    pub port: Option<u16>,
    pub read_only: bool,
    /// `-writable-system` (#3593): the system and vendor disks are the AVD's own copies, written.
    pub writable_system: bool,
    pub wipe_data: bool,
    pub show_kernel: bool,
    /// `-logcat TAGS`: the guest's logcat filter, streamed to stdout.
    pub logcat: Option<String>,
    /// `-logcat-output FILE`: the stream goes to FILE.
    pub logcat_output: Option<String>,
    pub verbose: bool,
    pub no_boot_anim: bool,
    /// `-camera-hq-edge`: the guest's camera HAL keeps its high quality edge processing.
    pub camera_hq_edge: bool,
    /// `-debug-boot`: this boot appends `emu_avd::debug_boot`'s ramdisk (a user image made
    /// debuggable for one boot).
    pub debug_boot: bool,
    /// `-unmodified-image`: nothing of the Android image is changed in memory (`emu_avd::unmodified`).
    pub unmodified_image: bool,
    /// `-allow-suspend`: Android may sleep (`emu_avd::suspend`).
    pub allow_suspend: bool,
    pub no_window: bool,
    /// `-no-audio` (or `-audio none`): the sound card neither plays nor records on the host.
    pub no_audio: bool,
    /// `-allow-host-audio`: the sound card records from the host's microphone.
    pub allow_host_audio: bool,
    /// `-grpc PORT`: the gRPC service's port (else the first free one from 8554).
    pub grpc: Option<u16>,
    /// `-gpu MODE`: `off`/`none` disables host rendering; anything else uses gfxstream.
    pub gpu: Option<String>,
    /// `-gpu-driver MANIFEST`: the Vulkan driver gfxstream loads, by its loader manifest (Linux).
    pub gpu_driver: Option<std::path::PathBuf>,
    /// `-gpu metal`: the host renderer (`gpu` is `host`), with the Metal present path on.
    pub metal_present: bool,
    /// `-netspeed`, `-netdelay` (`-netfast`: both unlimited, the default).
    pub network: sim_core::network::Conditions,
    /// `-dns-server NAME|IP[,...]`: up to four, in the order the guest's resolver aliases take.
    pub dns_servers: Vec<String>,
    /// `-tcpdump FILE`: the guest's packets, in libpcap's format, from the first.
    pub tcpdump: Option<std::path::PathBuf>,
    /// `-http-proxy [http://][USER:PASSWORD@]HOST:PORT`: else the `http_proxy` variable, as stock.
    pub http_proxy: Option<String>,
    /// `-no-ethernet`: no eth0, on an Android TV device that has Wi-Fi; nothing elsewhere, as stock.
    pub no_ethernet: bool,
    /// `-net-segment dir=PATH,subnet=N,member=K`: the segment NIC (#539), checked.
    pub net_segment: Option<emu_proto::segment::SegmentSpec>,
    /// `-bt-netsim GROUP`: the netsim group the `bluetooth` port joins (#435).
    pub bt_netsim: Option<String>,
    /// `-balloon`: a virtio-balloon whose free page reporting gives idle guest memory back.
    pub balloon: bool,
    /// `-thp on|off`: transparent huge pages for guest RAM (Linux KVM); none is auto, on unless `-balloon`.
    pub thp: Option<bool>,
    /// `-ksm`: let the host kernel merge identical guest RAM pages across devices (Linux KVM).
    pub ksm: bool,
    /// `-disk-cache auto|fsync|unsafe`: when guest disk flushes reach the drive.
    pub disk_cache: DiskCache,
    pub create_avd: Option<String>,
    /// `-profile NAME`: with `-create-avd` one of `emu_avd::PROFILES`, what it makes; at boot that or
    /// `full`, the display a software-mode boot gives the guest (`profile.rs`).
    pub profile: Option<String>,
    /// `-clone-avd NAME -from GOLDEN`.
    pub clone_avd: Option<String>,
    pub from: Option<String>,
    pub delete_avd: Option<String>,
    pub sysdir: Option<String>,
    /// WxH@DPI
    pub lcd: Option<(u32, u32, u32)>,
    /// `-provision API`: install platform-tools, a system image and the renderer.
    pub provision: Option<String>,
    /// `-provision-renderer`: install or update only the gfxstream renderer.
    pub provision_renderer: bool,
    /// `-provision-package NAME`: install one package from Google's repository (`platform-tools`,
    /// `build-tools;36.0.0`, `platforms;android-36`).
    pub provision_package: Option<String>,
    /// `-channel stable|beta|dev|canary`: the newest channel a system image may come from.
    pub channel: Option<String>,
    /// `-provision-dhu`: install the Android Auto Desktop Head Unit.
    pub provision_dhu: bool,
    /// `-provision-tracing VERSION`: fetch that version of `libtracing_perfetto.so`.
    pub provision_tracing: Option<String>,
    /// `-dhu-beta`: with `-provision-dhu`, the beta channel's release.
    pub dhu_beta: bool,
    /// `-accept-licenses`: the user accepts the SDK license of what is being installed.
    pub accept_licenses: bool,
    /// `-no-renderer`: `-provision` without the renderer; a boot without one, on purpose.
    pub no_renderer: bool,
    /// `-renderer DIR`: the `lib64` to load the renderer from.
    pub renderer: Option<String>,
    /// `-no-golden`: `-create-avd` neither builds nor clones the image's golden user data.
    pub no_golden: bool,
    /// `-require-golden`: `-create-avd` fails when it was asked to build a golden and couldn't.
    pub require_golden: bool,
    pub list_images: bool,
    pub tag: Option<String>,
    pub abi: Option<String>,
    pub dry_run: bool,
    /// `-refresh`: fetch the SDK manifests again whatever the age of the cached copies.
    pub refresh: bool,
    /// `-camera-back`, `-camera-front`: the stock camera value or a simee source id, checked.
    pub camera_back: Option<String>,
    pub camera_front: Option<String>,
    /// `-prop NAME=VALUE`, in order: boot properties handed to the guest's `qemu-props`.
    pub props: Vec<(String, String)>,
    /// `-code-cache-mb N`: MiB of translated code that simee's own x86-64 CPU keeps.
    pub code_cache_mb: Option<u32>,
    /// `-sensors-on-change`: the sensor feed sends on enable and change, not every tick.
    pub sensors_on_change: bool,
    /// `-ports <console>,<adb>`: the adb port; `port` holds the console one.
    pub adb_port: Option<u16>,
    /// `-backend container` (#210): Android in a container on the host's kernel.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub container: bool,
    /// `-container-pull`: the container's image may be downloaded.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub container_pull: bool,
    /// `-id <name>`: the instance id the running-instance advertisement shows.
    pub instance_id: Option<String>,
    /// `-android-serialno <serial>`: the guest's `ro.serialno`.
    pub serialno: Option<String>,
    /// `-report-console <socket>`: where the bound console port is sent before the guest starts.
    pub report_console: Option<emu_proto::report_console::Spec>,
    /// `-quit-after-boot <timeout>`: exit 0 once the guest has booted (`quit_after_boot.rs`; the
    /// timeout is checked, and, as in stock, never ends a boot early).
    pub quit_after_boot: Option<u32>,
    /// `-delay-adb`: adb clients wait until the guest reports boot completed.
    pub delay_adb: bool,
    /// `-shell`, `-shell-serial stdio`: the guest console on this terminal.
    pub shell: bool,
    /// `-kernel`, `-ramdisk`, `-system`/`-image`, `-vendor`, `-data` (#3592): images and disks
    /// that replace the AVD's own.
    pub images: Images,
    /// The flags that configure the guest (#3595): `-timezone`, `-change-locale`,
    /// `-change-language`, `-change-country`, `-selinux`, `-lowram`, `-append-userspace-opt`,
    /// `-bootchart`, `-dalvik-vm-checkjni`, `-phone-number`, `-no-sim`.
    pub guest: GuestFlags,
    /// `-feature`: the features emu acts on, on or off, in order; the others are in `ignored`.
    pub features: Vec<(String, bool)>,
    /// What a flag's value means other than it says, told when the guest boots.
    pub notices: Vec<String>,
    /// Flags accepted for compatibility but not implemented.
    pub ignored: Vec<String>,
    /// `-strict-flags`: any ignored flag is an error.
    pub strict_flags: bool,
    /// `-simee-lenient-flags`: the boot-changing flags emu doesn't implement are ignored with a
    /// warning, not refused.
    pub lenient_flags: bool,
}

/// The stock flags that boot another image or disk than the AVD's (#3592), each an absolute path
/// (stock takes a relative one from the working directory). A flag wins over the AVD's `sysdir`
/// image and its `<avd>/simee/` disk, as stock's does; the images (`-system`, `-vendor`, `-kernel`,
/// `-ramdisk`) are only read, and `-data` is the user data disk itself (created as an empty ext4
/// filesystem of `disk.dataPartition.size` when the file is missing, as stock does).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Images {
    pub kernel: Option<std::path::PathBuf>,
    pub ramdisk: Option<std::path::PathBuf>,
    pub system: Option<std::path::PathBuf>,
    pub vendor: Option<std::path::PathBuf>,
    pub data: Option<std::path::PathBuf>,
    pub cache: Option<std::path::PathBuf>,
    pub encryption_key: Option<std::path::PathBuf>,
    pub sdcard: Option<std::path::PathBuf>,
    /// `-partition-size` and `-cache-size`, in bytes: how large a user data or cache disk is made.
    pub data_bytes: Option<u64>,
    pub cache_bytes: Option<u64>,
}

impl Images {
    /// The slot `-flag` fills, for the flags this implements.
    fn slot(&mut self, flag: &str) -> Option<&mut Option<std::path::PathBuf>> {
        Some(match flag {
            "kernel" => &mut self.kernel,
            "ramdisk" => &mut self.ramdisk,
            // `-image` is stock's old name of `-system`.
            "system" | "image" => &mut self.system,
            "vendor" => &mut self.vendor,
            "data" => &mut self.data,
            "cache" => &mut self.cache,
            "encryption-key" => &mut self.encryption_key,
            "sdcard" => &mut self.sdcard,
            _ => return None,
        })
    }
}

/// `v` as an absolute path: relative to the working directory, as stock reads it.
fn image_path(flag: &str, v: &str) -> Result<std::path::PathBuf> {
    if v.is_empty() {
        bail!("-{flag} needs a file");
    }
    std::path::absolute(v).map_err(|e| anyhow::anyhow!("-{flag} {v}: {e}"))
}

/// Whether the host has a camera with this id.
fn host_camera(id: &str) -> bool {
    emu_vmm::pipe::camera::host_cameras().is_ok_and(|all| all.iter().any(|c| c.id == id))
}

/// A `-camera-back` or `-camera-front` value as a source. The bare id `-webcam-list` prints, which
/// stock takes, is a webcam by itself unless it holds a `:`, which reads as a kind of source: that
/// one becomes `webcam:<id>`. `known` says whether the host has a camera with that id.
fn camera_value(v: String, known: impl Fn(&str) -> bool) -> String {
    if emu_vmm::pipe::camera::parse_link(&v).is_err() && known(&v) { format!("webcam:{v}") } else { v }
}

/// `-webcam-list`'s output, stock 37.2.13's lines.
pub fn webcam_list(cameras: &[emu_vmm::pipe::camera::HostCamera]) -> String {
    let mut out = String::from("List of web cameras connected to the computer:\n");
    for (i, c) in cameras.iter().enumerate() {
        let format = match c.formats.first().map(|f| f.pixel_format.as_str()) {
            Some("420v" | "420f") => "NV12",
            Some("2vuy") => "UYVY",
            Some("yuvs") => "YUYV",
            Some(other) => other,
            None => "unknown",
        };
        out += &format!(
            " Camera '{}' can be specified by label as 'webcam{i}' or by id as '{}' and will use pixel format '{format}'\n",
            c.name, c.id
        );
    }
    out
}

/// `-partition-size`'s MB as bytes, refused in stock's words.
fn partition_bytes(v: &str) -> Result<u64> {
    const MB: std::ops::RangeInclusive<u64> = 10..=8_796_093_022_207;
    let mb: u64 = v.parse().map_err(|_| anyhow::anyhow!("-partition-size must be followed by a positive integer"))?;
    if !MB.contains(&mb) {
        bail!("partition-size ({mb}) must be between {}MB and {}MB", MB.start(), MB.end());
    }
    Ok(mb << 20)
}

/// A flag neither emu nor stock knows, as given: refused with stock's own words and exit status
/// (`emu_flags::unknown_option`), so `main` prints it without emu's error prefix.
#[derive(Debug)]
pub struct UnknownOption(pub String);

impl std::fmt::Display for UnknownOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&stock_flags::unknown_option(&self.0))
    }
}

impl std::error::Error for UnknownOption {}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Opts> {
    let mut o = Opts::default();
    if let Some(v) = std::env::var(DISK_CACHE_VAR).ok().filter(|v| !v.is_empty()) {
        o.disk_cache = disk_cache(DISK_CACHE_VAR, &v)?;
    }
    let mut it = args.into_iter();
    // A stray argument goes to the last flag when that one was ignored.
    let mut tail = false;
    while let Some(arg) = it.next() {
        if let Some(name) = arg.strip_prefix('@') {
            tail = false;
            o.avd = Some(name.to_string());
            continue;
        }
        let Some(flag) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')) else {
            // The value of an ignored flag whose arity the table has wrong: it belongs to that flag,
            // which is what gets named.
            match o.ignored.last_mut() {
                Some(last) if tail => last.push_str(&format!(" {arg}")),
                _ => bail!("unexpected argument '{arg}'"),
            }
            continue;
        };
        tail = false;
        let mut value = |flag: &str| it.next().ok_or_else(|| anyhow::anyhow!("-{flag} needs a value"));
        match flag {
            "avd" => o.avd = Some(value(flag)?),
            "list-avds" => o.list_avds = true,
            "webcam-list" => o.webcam_list = true,
            "screen" => {
                let v = value(flag)?;
                if !matches!(v.as_str(), "touch" | "multi-touch" | "no-touch") {
                    bail!("Invalid value for -screen <mode> parameter: {v}\nValid values are: touch, multi-touch, or no-touch");
                }
                o.hw.push(("hw.screen", v));
            }
            "vsync-rate" => {
                let v = value(flag)?;
                if !v.parse().is_ok_and(|hz: u32| emu_avd::VSYNC_HZ.contains(&hz)) {
                    bail!("-vsync-rate {v}: a rate in Hz, {} to {}", emu_avd::VSYNC_HZ.start(), emu_avd::VSYNC_HZ.end());
                }
                o.hw.push(("hw.lcd.vsync", v));
            }
            "version" => o.version = true,
            "help" | "h" => o.help = true,
            "accel-check" => o.accel_check = true,
            "accel" => {
                let v = value(flag)?;
                o.accel_named = true;
                o.accel = match v.as_str() {
                    "auto" => None,
                    "on" => Some(true),
                    "off" => Some(false),
                    v => bail!("-accel {v}: expected on, off or auto"),
                };
                if !SOFTWARE_MODE {
                    o.ignored.push(format!("-accel {v}"));
                }
            }
            "backend" => {
                o.container = match value(flag)?.as_str() {
                    "auto" => false,
                    "container" if cfg!(target_os = "linux") => true,
                    "container" => bail!("-backend container: Android in a container needs a Linux host"),
                    v => bail!("-backend {v}: expected auto or container (-accel picks between KVM and simee's own CPU)"),
                }
            }
            "container-pull" => o.container_pull = true,
            "no-accel" => {
                o.accel_named = true;
                o.accel = Some(false);
                if !SOFTWARE_MODE {
                    o.ignored.push("-no-accel".into());
                }
            }
            "cores" => o.cores = Some(value(flag)?.parse()?),
            "memory" => o.memory_mb = Some(value(flag)?.parse()?),
            "port" => {
                o.port = Some(value(flag)?.parse()?);
                o.adb_port = None;
            }
            "ports" => {
                let (c, a) = stock_flags::parse_ports(&value(flag)?).map_err(anyhow::Error::msg)?;
                (o.port, o.adb_port) = (Some(c), Some(a));
            }
            "id" => o.instance_id = Some(stock_flags::parse_instance_id(&value(flag)?).map_err(anyhow::Error::msg)?),
            "android-serialno" => o.serialno = Some(stock_flags::parse_serialno(&value(flag)?).map_err(anyhow::Error::msg)?),
            // As stock: a zone it can't take is said, and the host's is used.
            "timezone" => match guest_flags::parse_timezone(&value(flag)?) {
                Ok(zone) => o.guest.timezone = Some(zone),
                Err(why) => o.notices.push(why),
            },
            "change-language" | "change-country" | "change-locale" => {
                let v = guest_flags::parse_locale_part(flag, &value(flag)?).map_err(anyhow::Error::msg)?;
                let locale = &mut o.guest.locale;
                *match flag {
                    "change-language" => &mut locale.language,
                    "change-country" => &mut locale.country,
                    _ => &mut locale.locale,
                } = Some(v);
            }
            "selinux" => {
                if guest_flags::parse_selinux(&value(flag)?).map_err(anyhow::Error::msg)? {
                    o.notices.push(guest_flags::SELINUX_DISABLED.into());
                }
                o.guest.selinux_permissive = true;
            }
            "lowram" => o.guest.low_ram = true,
            "append-userspace-opt" => {
                let (name, v) = guest_flags::parse_userspace_opt(&value(flag)?).map_err(anyhow::Error::msg)?;
                o.allow_suspend |= emu_avd::suspend::is_asked_by(&name, &v);
                o.guest.userspace_opts.push((name, v));
            }
            "bootchart" => o.guest.bootchart = guest_flags::parse_bootchart(&value(flag)?).map_err(anyhow::Error::msg)?,
            "dalvik-vm-checkjni" => o.guest.check_jni = true,
            "phone-number" => o.guest.phone_number = Some(guest_flags::parse_phone_number(&value(flag)?).map_err(anyhow::Error::msg)?),
            "no-sim" => o.guest.no_sim = true,
            "feature" => {
                let (ours, others) = guest_flags::split_features(guest_flags::parse_features(&value(flag)?));
                o.features.extend(ours);
                o.ignored.extend(others.iter().map(|f| format!("-feature {}", guest_flags::feature_word(f))));
            }
            "delay-adb" => o.delay_adb = true,
            "shell" => o.shell = true,
            "shell-serial" => o.shell = stock_flags::parse_shell_serial(&value(flag)?).map_err(anyhow::Error::msg)?,
            "read-only" => o.read_only = true,
            "writable-system" => o.writable_system = true,
            "wipe-data" => o.wipe_data = true,
            "show-kernel" => o.show_kernel = true,
            "logcat" => o.logcat = Some(value(flag)?),
            "logcat-output" => o.logcat_output = Some(value(flag)?),
            "verbose" | "debug-init" => o.verbose = true,
            "no-boot-anim" => o.no_boot_anim = true,
            "camera-hq-edge" => o.camera_hq_edge = true,
            "debug-boot" => o.debug_boot = true,
            "unmodified-image" => o.unmodified_image = true,
            "allow-suspend" => o.allow_suspend = true,
            "no-window" => o.no_window = true,
            "code-cache-mb" => {
                let v = value(flag)?;
                o.code_cache_mb = Some(v.parse().with_context(|| format!("-code-cache-mb {v}: expected a number of MiB"))?);
                if !SOFTWARE_MODE {
                    o.ignored.push(format!("-code-cache-mb {v}"));
                }
            }
            "sensors-on-change" => o.sensors_on_change = true,
            "report-console" => {
                o.report_console = Some(emu_proto::report_console::parse(&value(flag)?).map_err(anyhow::Error::msg)?);
            }
            "quit-after-boot" => o.quit_after_boot = Some(crate::quit_after_boot::parse(&value(flag)?).map_err(anyhow::Error::msg)?),
            "no-audio" | "noaudio" => o.no_audio = true,
            "allow-host-audio" => o.allow_host_audio = true,
            "grpc" => o.grpc = Some(value(flag)?.parse()?),
            // `-audio BACKEND`: QEMU's audio driver; only `none` means anything here.
            "audio" => o.no_audio |= value(flag)? == "none",
            "gpu" => {
                let mode = value(flag)?;
                // Not a stock mode: the host renderer, plus the present path.
                o.metal_present = mode == "metal";
                let mode = if o.metal_present { "host".to_owned() } else { mode };
                emu_avd::gpu::parse_flag(&mode).map_err(|e| anyhow::anyhow!(e))?;
                o.gpu = Some(mode);
            }
            "gpu-driver" => o.gpu_driver = Some(gpu_driver(&value(flag)?, cfg!(soft))?),
            "netspeed" => {
                let v = value(flag)?;
                if !o.network.set_speed(&v) {
                    bail!("invalid -netspeed parameter '{v}'");
                }
            }
            "netdelay" => {
                let v = value(flag)?;
                if !o.network.set_latency(&v) {
                    bail!("invalid -netdelay parameter '{v}'");
                }
            }
            "dns-server" => {
                let (servers, note) = stock_flags::parse_dns_servers(&value(flag)?).map_err(anyhow::Error::msg)?;
                o.dns_servers = servers;
                o.notices.extend(note);
            }
            "tcpdump" => o.tcpdump = Some(value(flag)?.into()),
            "http-proxy" => o.http_proxy = Some(value(flag)?),
            "no-ethernet" => o.no_ethernet = true,
            "netfast" => o.network = Default::default(),
            "balloon" => o.balloon = true,
            "ksm" => o.ksm = true,
            "thp" => {
                o.thp_named = true;
                o.thp = match value(flag)?.as_str() {
                    "on" => Some(true),
                    "off" => Some(false),
                    "auto" => None,
                    other => bail!("-thp takes on, off or auto, not '{other}'"),
                }
            }
            "bt-netsim" => {
                let v = value(flag)?;
                sim_core::netsim::check_group(&v).map_err(|e| anyhow::anyhow!("invalid -bt-netsim value: {e}"))?;
                o.bt_netsim = Some(v);
            }
            "net-segment" => {
                let v = value(flag)?;
                o.net_segment = Some(v.parse().map_err(|e| anyhow::anyhow!("invalid -net-segment value '{v}': {e}"))?);
            }
            "disk-cache" => {
                o.disk_cache = disk_cache("-disk-cache", &value(flag)?)?;
            }
            "create-avd" => o.create_avd = Some(value(flag)?),
            "profile" => {
                let name = value(flag)?;
                if name != crate::profile::FULL && !emu_avd::PROFILES.contains(&name.as_str()) {
                    bail!("-profile takes {} or {}, not '{name}'", emu_avd::PROFILES.join(" or "), crate::profile::FULL);
                }
                o.profile = Some(name);
            }
            "clone-avd" => o.clone_avd = Some(value(flag)?),
            "from" => o.from = Some(value(flag)?),
            "delete-avd" => o.delete_avd = Some(value(flag)?),
            "sysdir" => o.sysdir = Some(value(flag)?),
            "lcd" => o.lcd = Some(parse_lcd(&value(flag)?)?),
            "provision" => o.provision = Some(value(flag)?),
            "provision-renderer" => o.provision_renderer = true,
            "provision-package" => o.provision_package = Some(value(flag)?),
            "channel" => {
                let v = value(flag)?;
                if emu_sdk::channels_up_to(&v).is_none() {
                    bail!("-channel takes {}, not '{v}'", emu_sdk::CHANNELS.join(", "));
                }
                o.channel = Some(v);
            }
            "provision-dhu" => o.provision_dhu = true,
            "provision-tracing" => o.provision_tracing = Some(value(flag)?),
            "dhu-beta" => o.dhu_beta = true,
            "accept-licenses" => o.accept_licenses = true,
            "no-renderer" => o.no_renderer = true,
            "renderer" => o.renderer = Some(value(flag)?),
            "project-file" => o.project_file = Some(value(flag)?.into()),
            "no-golden" => o.no_golden = true,
            "require-golden" => o.require_golden = true,
            "list-images" => o.list_images = true,
            "tag" => o.tag = Some(value(flag)?),
            "abi" => o.abi = Some(value(flag)?),
            "dry-run" => o.dry_run = true,
            "refresh" => o.refresh = true,
            "prop" => {
                let (name, v) = parse_prop(&value(flag)?)?;
                o.allow_suspend |= emu_avd::suspend::is_asked_by(&name, &v);
                o.props.push((name, v));
            }
            "camera-back" | "camera-front" => {
                let v = camera_value(value(flag)?, host_camera);
                if let Err(e) = emu_vmm::pipe::camera::parse_link(&v) {
                    bail!("invalid -{flag} value '{v}': {e}");
                }
                *if flag == "camera-back" { &mut o.camera_back } else { &mut o.camera_front } = Some(v);
            }
            // Everything after -qemu belongs to QEMU, which we aren't.
            "qemu" => {
                let rest: Vec<String> = it.by_ref().collect();
                o.ignored.push(format!("-qemu {}", rest.join(" ")));
            }
            "partition-size" => o.images.data_bytes = Some(partition_bytes(&value(flag)?)?),
            "cache-size" => {
                let v = value(flag)?;
                let mb = v.parse::<u64>().ok().filter(|mb| (1..=1 << 20).contains(mb));
                o.images.cache_bytes = Some(mb.ok_or_else(|| anyhow::anyhow!("-cache-size {v}: a size in MB"))? << 20);
            }
            "kernel" | "ramdisk" | "system" | "image" | "vendor" | "data" | "cache" | "encryption-key" | "sdcard" => {
                let path = image_path(flag, &value(flag)?)?;
                if let Some(slot) = o.images.slot(flag) {
                    *slot = Some(path);
                }
            }
            "strict-flags" => o.strict_flags = true,
            "simee-lenient-flags" => o.lenient_flags = true,
            f => match stock_flags::lookup(f) {
                Some(s) if s.takes_value => {
                    let v = value(f)?;
                    o.ignored.push(format!("-{f} {v}"));
                }
                Some(_) => {
                    o.ignored.push(format!("-{f}"));
                    tail = true;
                }
                // Stock stops at the first flag it doesn't know; so does emu, in stock's words.
                None => return Err(UnknownOption(arg.clone()).into()),
            },
        }
    }
    o.check_ignored()?;
    if o.require_golden && o.no_golden {
        bail!("-require-golden and -no-golden contradict each other");
    }
    if o.profile.as_deref() == Some(crate::profile::FULL) && o.create_avd.is_some() {
        bail!("-profile full chooses a boot's display; -create-avd makes a full-screen AVD without -profile");
    }
    Ok(o)
}

/// The variable that sets `-disk-cache` for a boot without the flag, such as every one `simee boot` starts (#5618).
const DISK_CACHE_VAR: &str = "SIMEE_DISK_CACHE";

/// The disk cache mode `v`, given by `from`.
fn disk_cache(from: &str, v: &str) -> Result<DiskCache> {
    match v {
        "auto" => Ok(DiskCache::AfterFirstBoot),
        "fsync" | "writethrough" | "safe" => Ok(DiskCache::Always),
        "unsafe" | "writeback" | "none" => Ok(DiskCache::Never),
        other => bail!("{from} takes auto, fsync or unsafe, not '{other}'"),
    }
}

/// Stock's variable for `-feature`'s names.
const FEATURES_VAR: &str = "ANDROID_EMULATOR_FEATURES";

/// The features [`FEATURES_VAR`] asks for.
fn env_features() -> Vec<(String, bool)> {
    std::env::var(FEATURES_VAR).map(|v| guest_flags::parse_features(&v)).unwrap_or_default()
}

/// `-gpu-driver FILE`: an existing manifest, made absolute. Only the software board (x86_64
/// Linux) loads it; elsewhere it is refused rather than ignored.
fn gpu_driver(arg: &str, supported: bool) -> Result<std::path::PathBuf> {
    if !supported {
        bail!("-gpu-driver {arg}: only x86_64 Linux hosts load a named Vulkan driver");
    }
    let path = std::path::absolute(arg).with_context(|| format!("-gpu-driver {arg}"))?;
    if !path.is_file() {
        bail!(
            "-gpu-driver {}: not a file (name a Vulkan driver manifest, such as /usr/share/vulkan/icd.d/radeon_icd.json)",
            path.display()
        );
    }
    Ok(path)
}

impl Opts {
    /// With `-strict-flags`, refuses every flag emu doesn't act on, naming each, so a script's
    /// whole line is fixed in one go. Without `-simee-lenient-flags`, refuses the ones that change what
    /// boots.
    fn check_ignored(&self) -> Result<()> {
        if self.strict_flags && !self.ignored.is_empty() {
            let all: Vec<&str> = self.ignored.iter().map(String::as_str).collect();
            bail!(
                "-strict-flags: emu doesn't implement {} (docs/android.md, SDK emulator flags; without -strict-flags it is ignored with a warning)",
                all.join(" ")
            );
        }
        if !self.lenient_flags
            && let Some(m) = stock_flags::boot_refusal(&self.ignored)
        {
            bail!("{m}");
        }
        Ok(())
    }

    /// Tells the user what was ignored, one stderr line per class, without `-verbose`: a script
    /// that relies on a flag emu doesn't implement must not find out from its results.
    #[cfg_attr(not(boots), allow(dead_code))]
    pub fn warn_ignored(&self) {
        for notice in &self.notices {
            eprintln!("emu: warning: {notice}");
        }
        let (_, others) = guest_flags::split_features(env_features());
        if !others.is_empty() {
            let names: Vec<String> = others.iter().map(guest_flags::feature_word).collect();
            eprintln!("emu: not implemented, ignored: {FEATURES_VAR}={}", names.join(","));
        }
        let of = |class| {
            self.ignored.iter().filter(move |e| stock_flags::class_of_entry(e) == class).map(String::as_str).collect::<Vec<_>>().join(" ")
        };
        let lines = [
            (of(Class::Unsupported), "emu: not implemented, ignored:"),
            (of(Class::Boot), "emu: not implemented, ignored (stock boots something else with it):"),
            (of(Class::Harmless), "emu: no effect here, ignored:"),
        ];
        for (flags, what) in lines {
            if !flags.is_empty() {
                eprintln!("{what} {flags}{}", if what.contains("no effect") { "" } else { " (-strict-flags refuses them)" });
            }
        }
    }

    /// The AVD `name` with this launch's image features: `ANDROID_EMULATOR_FEATURES`'s, then
    /// `-feature`'s, and the `config.ini` values its flags replace (in memory only).
    pub fn load(&self, env: &emu_avd::Env, name: &str) -> Result<emu_avd::Avd> {
        Ok(self.flagged(env.load(name)?))
    }

    /// [`Opts::load`] whether or not the AVD's system image is installed ([`emu_avd::Env::load_imageless`]).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn load_imageless(&self, env: &emu_avd::Env, name: &str) -> Result<emu_avd::Avd> {
        Ok(self.flagged(env.load_imageless(name)?))
    }

    fn flagged(&self, avd: emu_avd::Avd) -> emu_avd::Avd {
        let (named, _) = guest_flags::split_features(env_features());
        let mut avd = avd.with_features(named.into_iter().chain(self.features.iter().cloned()));
        if !self.hw.is_empty() {
            std::sync::Arc::make_mut(&mut avd.config).extend(self.hw.iter().map(|(k, v)| ((*k).to_owned(), v.clone())));
        }
        avd
    }

    /// What each camera links to at start: its flag, else `hw.camera.back` / `hw.camera.front`
    /// from config.ini (`config`), else stock's defaults (`emulated` back, `none` front). A config value that isn't a source is reported and
    /// skipped; flags were checked when parsed.
    #[cfg_attr(not(boots), allow(dead_code))]
    pub fn camera_links(&self, config: impl Fn(&str) -> Option<String>) -> Vec<(Facing, Option<SourceSpec>)> {
        [(Facing::Back, &self.camera_back), (Facing::Front, &self.camera_front)]
            .into_iter()
            .map(|(facing, flag)| {
                let key = format!("hw.camera.{}", facing.dir());
                let parsed = match flag {
                    Some(value) => (value.clone(), emu_vmm::pipe::camera::parse_link(value)),
                    None => {
                        // A missing key takes stock's default (emulator/lib/hardware-properties.ini):
                        // `emulated` for the back camera, `none` for the front.
                        let default = if facing == Facing::Back { "emulated" } else { "none" };
                        let value = config(&key).unwrap_or_else(|| default.to_string());
                        let link = config_link(&key, &value);
                        (value, link)
                    }
                };
                let (value, link) = parsed;
                let link = link.unwrap_or_else(|e| {
                    eprintln!("emu: {key}={value} isn't a camera source ({e}); the {} camera is off", facing.dir());
                    None
                });
                (facing, link)
            })
            .collect()
    }
}

/// A `hw.camera.*` value from an AVD's config.ini as a link. A real host camera is never opened
/// implicitly from a config file (that triggers the camera permission and light): `emulated`,
/// `virtualscene`, `videoplayback`, `webcam0`, `webcamN` and any other bare word are the test
/// card, and only an explicit choice (a `-camera-*` flag, the console's `camera link`, or a simee
/// source id such as `webcam:obs` in the file) links a host camera.
#[cfg_attr(not(boots), allow(dead_code))]
fn config_link(key: &str, value: &str) -> Result<Option<SourceSpec>, String> {
    let v = value.trim();
    if matches!(v, "" | "none" | "emulated" | "virtualscene") || v.contains(':') {
        return emu_vmm::pipe::camera::parse_link(v);
    }
    eprintln!(
        "emu: {key}={v} in config.ini isn't opened implicitly; using the test card (use -camera-back/-camera-front {v} or `camera link` for a host camera)"
    );
    emu_vmm::pipe::camera::parse_link("pattern:testcard")
}

fn parse_lcd(v: &str) -> Result<(u32, u32, u32)> {
    let (size, dpi) = v.split_once('@').unwrap_or((v, "320"));
    let (w, h) = size.split_once('x').ok_or_else(|| anyhow::anyhow!("-lcd wants WxH@DPI, got '{v}'"))?;
    Ok((w.parse()?, h.parse()?, dpi.parse()?))
}

/// `-prop NAME=VALUE`: split at the first `=`. The name can't be empty or hold whitespace or
/// another `=` (qemu-props reads `NAME=VALUE` lines); the value may be empty.
fn parse_prop(v: &str) -> Result<(String, String)> {
    match v.split_once('=') {
        Some((name, value)) if !name.is_empty() && !name.contains(char::is_whitespace) => Ok((name.to_string(), value.to_string())),
        _ => bail!("-prop wants NAME=VALUE, got '{v}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_disk_cache_is_a_mode_by_name_and_an_error_says_where_it_came_from() {
        assert_eq!(disk_cache("-disk-cache", "fsync").expect("fsync"), DiskCache::Always);
        assert_eq!(disk_cache(DISK_CACHE_VAR, "unsafe").expect("unsafe"), DiskCache::Never);
        assert_eq!(disk_cache(DISK_CACHE_VAR, "auto").expect("auto"), DiskCache::default());
        let err = disk_cache(DISK_CACHE_VAR, "sometimes").expect_err("no such mode").to_string();
        assert!(err.contains("SIMEE_DISK_CACHE") && err.contains("sometimes"), "{err}");
    }

    #[test]
    fn props_are_name_value_pairs_in_order() {
        let o = p("-avd x -prop ro.surface_flinger.set_idle_timer_ms=500 -prop debug.sf.x=a=b -prop empty= -port 5570");
        let props: Vec<(&str, &str)> = o.props.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(props, [("ro.surface_flinger.set_idle_timer_ms", "500"), ("debug.sf.x", "a=b"), ("empty", "")]);
        assert_eq!(o.port, Some(5570));
        assert!(o.ignored.is_empty(), "-prop is acted on, not ignored: {:?}", o.ignored);
        for bad in ["-prop novalue", "-prop =1", "-prop"] {
            assert!(parse(bad.split_whitespace().map(String::from)).is_err(), "{bad}");
        }
        assert!(p("-avd x").props.is_empty());
    }

    #[test]
    fn the_golden_rebuild_command_is_two_emu_invocations_that_parse() {
        // `tooling_apply` hands this command to a farm: its `emu` arguments must be ones emu accepts.
        let plan = sim_apple_tooling::tooling_apply::GoldenPlan::new(
            "system-images;android-36;google_apis;arm64-v8a",
            "3",
            &[("g".into(), Some("2".into()))],
            0,
        )
        .expect("plan");
        let name = format!("{}-ab12", sim_apple_tooling::tooling_apply::REBUILD_AVD);
        let command = plan.command("/avd", "/sdk", &name).expect("rebuild");
        // The delete runs whether or not the create succeeded, and the create's status is kept.
        let [create, status, delete, exit] = command.split("; ").collect::<Vec<_>>()[..] else { panic!("four parts: {command}") };
        assert_eq!((status, exit), ("s=$?", "exit $s"), "{command}");
        // The AVD home and SDK are environment prefixes, which emu reads itself.
        let args = |step: &str| {
            let (env, rest) = step.split_once(" emu ").expect("an emu command");
            assert_eq!(env, "ANDROID_AVD_HOME=/avd ANDROID_HOME=/sdk ANDROID_SDK_ROOT=/sdk");
            rest.split_whitespace().map(String::from).collect::<Vec<_>>()
        };
        let c = parse(args(create)).expect("create parses");
        assert_eq!(c.create_avd.as_deref(), Some(name.as_str()));
        assert_eq!(c.sysdir.as_deref(), Some("system-images/android-36/google_apis/arm64-v8a"));
        assert!(!c.no_golden && !c.dry_run, "the golden step must run");
        assert!(c.require_golden, "a rebuild that builds no golden must fail");
        assert_eq!(parse(args(delete)).expect("delete parses").delete_avd.as_deref(), Some(name.as_str()));
    }

    fn p(s: &str) -> Opts {
        parse(s.split_whitespace().map(String::from)).expect("parse")
    }

    #[test]
    fn writable_system_is_implemented_not_refused() {
        let o = p("-avd x -writable-system -port 5570");
        assert!(o.writable_system && o.ignored.is_empty(), "{:?}", o.ignored);
        assert!(!p("-avd x").writable_system);
    }

    #[test]
    fn gpu_driver_names_an_existing_manifest_made_absolute() {
        let dir = std::env::temp_dir().join(format!("emu-gpu-driver-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("radeon_icd.json");
        std::fs::write(&file, "{}").expect("file");
        assert_eq!(gpu_driver(file.to_str().expect("utf8"), true).expect("ok"), file);
        let abs = gpu_driver("Cargo.toml", true).expect("relative");
        assert!(abs.is_absolute() && abs.ends_with("Cargo.toml"), "{abs:?}");
        let missing = dir.join("nope.json");
        let e = gpu_driver(missing.to_str().expect("utf8"), true).expect_err("missing").to_string();
        assert!(e.contains("-gpu-driver") && e.contains("nope.json"), "{e}");
        assert!(gpu_driver(dir.to_str().expect("utf8"), true).is_err(), "a directory isn't a manifest");
        let e = gpu_driver(file.to_str().expect("utf8"), false).expect_err("unsupported").to_string();
        assert!(e.contains("-gpu-driver") && e.contains("x86_64 Linux"), "{e}");
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(p("-avd x").gpu_driver, None);
    }

    #[test]
    fn gpu_modes_are_validated() {
        for m in ["guest", "software", "swangle", "off"] {
            assert_eq!(p(&format!("-gpu {m}")).gpu.as_deref(), Some(m));
        }
        assert!(parse("-gpu bogus".split_whitespace().map(String::from)).is_err());
        assert_eq!(p("-avd x").gpu, None);
        // `metal` is the host renderer with the present path; nothing else turns that on.
        let metal = p("-gpu metal");
        assert_eq!((metal.gpu.as_deref(), metal.metal_present), (Some("host"), true));
        assert!(!p("-gpu host").metal_present && !p("-avd x").metal_present);
        assert!(!p("-gpu metal -gpu host").metal_present, "the last -gpu wins");
    }

    #[test]
    fn a_container_is_asked_for_by_name_and_only_on_linux() {
        assert!(!p("-avd x").container && !p("-avd x -backend auto").container);
        let asked = parse("-avd x -backend container -container-pull".split_whitespace().map(String::from));
        match asked {
            Ok(o) => assert!(cfg!(target_os = "linux") && o.container && o.container_pull && o.ignored.is_empty()),
            Err(e) => assert!(!cfg!(target_os = "linux") && e.to_string().contains("needs a Linux host"), "{e}"),
        }
        let e = parse("-avd x -backend kvm".split_whitespace().map(String::from)).expect_err("unknown").to_string();
        assert!(e.contains("auto or container") && e.contains("-accel"), "{e}");
    }

    #[test]
    fn accel_modes_are_stocks() {
        assert_eq!(p("-avd x").accel, None);
        assert_eq!(p("-avd x -accel auto").accel, None);
        assert_eq!(p("-avd x -accel on").accel, Some(true));
        assert_eq!(p("-avd x -accel off").accel, Some(false));
        assert_eq!(p("-avd x -no-accel -port 5570").accel, Some(false));
        assert_eq!(p("-avd x -no-accel -port 5570").port, Some(5570), "-no-accel takes no value");
        // Acted on on x86_64 Linux; elsewhere `-verbose` lists it as not implemented.
        let ignored = if SOFTWARE_MODE { vec![] } else { vec!["-accel on".to_string()] };
        assert_eq!(p("-avd x -accel on").ignored, ignored);
        assert_eq!(p("-avd x -no-accel").ignored.is_empty(), SOFTWARE_MODE);
        assert!(parse("-avd x -accel hvf".split_whitespace().map(String::from)).is_err());
    }

    #[test]
    fn the_translated_code_kept_is_a_number_of_mib() {
        assert_eq!(p("-avd x").code_cache_mb, None);
        let o = p("-avd x -code-cache-mb 256 -port 5570");
        assert_eq!((o.code_cache_mb, o.port, o.ignored.is_empty()), (Some(256), Some(5570), SOFTWARE_MODE));
        assert!(parse("-avd x -code-cache-mb some".split_whitespace().map(String::from)).is_err());
        assert!(USAGE.contains("-code-cache-mb"));
    }

    #[test]
    fn the_sensor_feed_is_stocks_unless_asked() {
        assert!(!p("-avd x").sensors_on_change, "stock's every-tick feed by default");
        let o = p("-avd x -sensors-on-change -port 5570");
        assert!(o.sensors_on_change && o.ignored.is_empty());
        assert_eq!(o.port, Some(5570), "-sensors-on-change takes no value");
        assert!(USAGE.contains("-sensors-on-change"));
    }

    #[test]
    fn harness_launch_line() {
        let o = p("-avd pixel -no-window -no-audio -no-snapshot-save -gpu swiftshader_indirect -grpc 8554 -port 5570 -no-boot-anim");
        assert_eq!(o.avd.as_deref(), Some("pixel"));
        assert_eq!(o.port, Some(5570));
        assert!(o.no_window && o.no_boot_anim && o.no_audio);
        assert!(!o.debug_boot, "off unless asked");
        let d = p("-avd pixel -debug-boot -port 5570");
        assert!(d.debug_boot && d.ignored.is_empty());
        assert_eq!(d.port, Some(5570), "-debug-boot takes no value");
        assert!(!o.unmodified_image, "the fastest boot unless asked");
        let shipped = p("-avd pixel -unmodified-image -port 5570");
        assert!(shipped.unmodified_image && shipped.ignored.is_empty());
        assert_eq!(shipped.port, Some(5570), "-unmodified-image takes no value");
        assert!(!o.allow_suspend && p("-avd pixel -allow-suspend -port 5570").allow_suspend);
        assert!(p("-avd pixel -prop qemu.allowsuspend=1").allow_suspend);
        assert!(p("-avd pixel -append-userspace-opt androidboot.qemu.allowsuspend=1").allow_suspend);
        assert!(!p("-avd pixel -prop qemu.allowsuspend=0").allow_suspend);
        assert_eq!(o.gpu.as_deref(), Some("swiftshader_indirect"));
        assert_eq!(o.grpc, Some(8554));
        assert!(!o.ignored.iter().any(|i| i.starts_with("-grpc")), "{:?}", o.ignored);
    }

    #[test]
    fn audio_flags() {
        let o = p("-avd pixel -allow-host-audio -port 5570");
        assert!(o.allow_host_audio && !o.no_audio);
        assert_eq!(o.port, Some(5570), "-allow-host-audio takes no value");
        assert!(p("-avd pixel -audio none").no_audio);
        assert!(!p("-avd pixel -audio coreaudio").no_audio);
        assert!(!p("-avd pixel").no_audio && !p("-avd pixel").allow_host_audio);
        assert!(!p("-avd pixel").balloon, "off by default: the stock board has no balloon");
        let o = p("-avd pixel -balloon -port 5570");
        assert!(o.balloon && o.ignored.is_empty());
        assert_eq!(o.port, Some(5570), "-balloon takes no value");
        assert_eq!((p("-avd pixel").thp, p("-avd pixel").ksm), (None, false));
        let o = p("-avd pixel -thp off -ksm");
        assert_eq!((o.thp, o.ksm, o.ignored.is_empty()), (Some(false), true, true));
        assert_eq!(p("-avd pixel -thp on").thp, Some(true));
        assert_eq!(p("-avd pixel -thp auto").thp, None);
    }

    /// Every backticked `{prog} …` command inside a string literal of the workspace's Rust sources
    /// (comments skipped), with the file it came from.
    fn backticked_commands(prog: &str) -> Vec<(String, String)> {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    if !matches!(p.file_name().and_then(|n| n.to_str()), Some("target" | "tests" | "node_modules")) {
                        walk(&p, out);
                    }
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        for d in ["crates", "apps"] {
            walk(&root.join(d), &mut files);
        }
        let needle = format!("`{prog} ");
        let mut found = Vec::new();
        for f in files {
            let Ok(text) = std::fs::read_to_string(&f) else { continue };
            // Test modules quote bad commands on purpose; the shipped code is what's checked.
            let shipped = text.split("#[cfg(test)]").next().unwrap_or("");
            for line in shipped.lines().filter(|l| !l.trim_start().starts_with("//") && l.contains('"')) {
                let mut rest = line;
                while let Some(i) = rest.find(&needle) {
                    let after = &rest[i + 1..];
                    let Some(end) = after.find('`') else { break };
                    found.push((after[..end].to_string(), f.display().to_string()));
                    rest = &after[end..];
                }
            }
        }
        found
    }

    #[test]
    fn every_emu_command_in_an_error_parses() {
        let cmds = backticked_commands("emu");
        assert!(cmds.len() >= 3, "found {cmds:?}");
        for (cmd, file) in cmds {
            // Alternatives (`a|b`) and format holes (`{}`) are patterns, not commands.
            if cmd.contains(['|', '{', '[', '…']) {
                continue;
            }
            // A `<name>` is a usage template: it stands for one argument.
            let mut inside = false;
            let cmd: String = cmd
                .chars()
                .filter_map(|c| match c {
                    '<' => {
                        inside = true;
                        None
                    }
                    '>' => {
                        inside = false;
                        None
                    }
                    ' ' if inside => Some('_'),
                    c => Some(c),
                })
                .collect();
            let o = parse(cmd.split_whitespace().skip(1).map(String::from)).unwrap_or_else(|e| panic!("{file}: `{cmd}`: {e}"));
            // Only x86_64 Linux acts on `-accel`, and only its messages name it.
            let unknown: Vec<_> = o.ignored.iter().filter(|f| SOFTWARE_MODE || !f.starts_with("-accel ")).collect();
            assert!(unknown.is_empty(), "{file}: `{cmd}` has flags emu doesn't know: {unknown:?}");
        }
    }

    #[test]
    fn provision_package_and_channel() {
        assert_eq!(p("-provision-package build-tools;36.0.0").provision_package.as_deref(), Some("build-tools;36.0.0"));
        assert_eq!(p("-provision 37 -channel canary").channel.as_deref(), Some("canary"));
        assert!(parse("-channel nightly".split(' ').map(String::from)).is_err());
    }

    #[test]
    fn at_name_and_qemu_tail() {
        let o = p("@pixel -cores 2 -qemu -m 2048 -smp 2");
        assert_eq!(o.avd.as_deref(), Some("pixel"));
        assert_eq!(o.cores, Some(2));
        assert_eq!(o.ignored, vec!["-qemu -m 2048 -smp 2".to_string()]);
    }

    #[test]
    fn create_avd_flags() {
        let o = p("-create-avd small -sysdir system-images/android-36/google_apis/arm64-v8a -lcd 480x800@240 -cores 2");
        assert_eq!(o.create_avd.as_deref(), Some("small"));
        assert_eq!(o.lcd, Some((480, 800, 240)));
        assert!(parse_lcd("480").is_err());
        let o = p("-clone-avd farm-1 -from golden");
        assert_eq!((o.clone_avd.as_deref(), o.from.as_deref()), (Some("farm-1"), Some("golden")));
        assert_eq!(p("-delete-avd farm-1").delete_avd.as_deref(), Some("farm-1"));
        assert!(!o.no_golden && p("-create-avd small -sysdir x -no-golden").no_golden);
        assert!(parse("-create-avd s -sysdir x -require-golden -no-golden".split_whitespace().map(String::from)).is_err());
        assert!(
            !o.require_golden && p("-create-avd small -sysdir x -require-golden").require_golden,
            "plain -create-avd doesn't require one"
        );
        assert!(p("-provision 36 -create-avd small -no-golden").no_golden);
    }

    #[test]
    fn profile_flag() {
        assert_eq!(p("-create-avd lite -sysdir x -profile software-lite").profile.as_deref(), Some("software-lite"));
        assert_eq!(p("-provision 36 -create-avd lite -profile software-lite").profile.as_deref(), Some("software-lite"));
        assert_eq!(p("-create-avd plain -sysdir x").profile, None);
        // At boot it names the display a software-mode boot gives the guest.
        assert_eq!(p("-avd pixel -profile software-lite").profile.as_deref(), Some("software-lite"));
        assert_eq!(p("-avd pixel -profile full").profile.as_deref(), Some("full"));
        let err = parse("-create-avd x -profile full".split(' ').map(String::from)).expect_err("full at create").to_string();
        assert!(err.contains("full"), "{err}");
        let err = parse("-create-avd lite -profile fast".split(' ').map(String::from)).expect_err("unknown profile").to_string();
        assert!(err.contains("software-lite") && err.contains("full") && err.contains("fast"), "{err}");
    }

    #[test]
    fn provision_flags() {
        let o =
            p("-provision 36 -tag google_apis_playstore -abi arm64-v8a -create-avd play36 -lcd 480x800@240 -cores 2 -memory 1536 -dry-run");
        assert_eq!(o.provision.as_deref(), Some("36"));
        assert_eq!(o.tag.as_deref(), Some("google_apis_playstore"));
        assert_eq!(o.abi.as_deref(), Some("arm64-v8a"));
        assert_eq!(o.create_avd.as_deref(), Some("play36"));
        assert_eq!((o.lcd, o.cores, o.memory_mb), (Some((480, 800, 240)), Some(2), Some(1536)));
        assert!(o.dry_run && !o.list_images && o.ignored.is_empty());
        assert!(!o.no_renderer && !o.provision_renderer);

        assert_eq!(p("-avd x -renderer /r/lib64").renderer.as_deref(), Some("/r/lib64"));
        let o = p("-provision 36 -no-renderer");
        assert!(o.no_renderer && !o.provision_renderer && o.ignored.is_empty());
        let o = p("-provision-renderer -dry-run");
        assert!(o.provision_renderer && o.dry_run && o.provision.is_none() && o.ignored.is_empty());

        let o = p("-provision-dhu -dhu-beta -accept-licenses -dry-run");
        assert!(o.provision_dhu && o.dhu_beta && o.accept_licenses && o.dry_run && o.ignored.is_empty());
        let o = p("-provision-tracing 1.0.1 -dry-run");
        assert_eq!(o.provision_tracing.as_deref(), Some("1.0.1"));
        assert!(o.dry_run && !o.provision_dhu && o.provision.is_none() && o.ignored.is_empty());
        assert!(crate::args::parse(["-provision-tracing".to_owned()]).is_err());
        let o = p("-provision-dhu");
        assert!(o.provision_dhu && !o.dhu_beta && !o.accept_licenses);

        let o = p("-list-images -tag android-tv");
        assert!(o.list_images && o.provision.is_none());
        assert_eq!(o.tag.as_deref(), Some("android-tv"));
        assert!(parse(["-provision".to_string()]).is_err());
        assert!(parse(["-list-images".to_string(), "-tag".to_string()]).is_err());
    }

    #[test]
    fn network_flags_set_the_initial_conditions() {
        let o = p("-avd pixel -netspeed edge -netdelay 20:80 -port 5570");
        assert_eq!((o.network.upload_bps, o.network.download_bps), (473600.0, 473600.0));
        assert_eq!((o.network.min_latency_ms, o.network.max_latency_ms), (20, 80));
        assert!(o.ignored.is_empty());
        assert!(!p("-avd pixel -netspeed edge -netfast").network.is_shaped());
        assert!(!p("-avd pixel").network.is_shaped());
        assert!(parse(["-netspeed".to_string(), "warp".to_string()]).is_err());
        assert!(parse(["-netdelay".to_string(), "slow".to_string()]).is_err());
    }

    #[test]
    fn bt_netsim_names_a_group() {
        assert_eq!(p("-avd pixel -bt-netsim lnk-0011aabb").bt_netsim.as_deref(), Some("lnk-0011aabb"));
        assert!(p("-avd pixel").bt_netsim.is_none(), "the built-in controller by default");
        let err = parse(["-bt-netsim".to_string(), "a b".to_string()]).expect_err("bad name").to_string();
        assert!(err.contains("invalid -bt-netsim value"), "{err}");
    }

    #[test]
    fn net_segment_names_the_directory_subnet_and_member() {
        let o = p("-avd pixel -net-segment dir=/tmp/seg/pair,subnet=3,member=1");
        let spec = o.net_segment.expect("segment");
        assert_eq!((spec.dir.to_str(), spec.subnet, spec.member), (Some("/tmp/seg/pair"), 3, 1));
        assert!(p("-avd pixel").net_segment.is_none(), "unlinked devices get no second NIC");
        for bad in ["dir=/x,subnet=3", "dir=/x,subnet=0,member=0", "dir=/x,subnet=3,member=16", "/tmp/seg"] {
            let err = parse(["-net-segment".to_string(), bad.to_string()]).expect_err(bad).to_string();
            assert!(err.contains("invalid -net-segment value"), "{err}");
        }
        assert!(parse(["-net-segment".to_string()]).is_err(), "a value is required");
    }

    #[test]
    fn camera_flags_link_sources() {
        let o = p("-avd pixel -camera-back emulated -camera-front qr:hello -port 5570");
        assert_eq!((o.camera_back.as_deref(), o.camera_front.as_deref()), (Some("emulated"), Some("qr:hello")));
        assert!(o.ignored.is_empty() && o.port == Some(5570));
        let config = |k: &str| (k == "hw.camera.front").then(|| "none".to_string());
        let links = o.camera_links(config);
        assert_eq!(links[0], (Facing::Back, Some(SourceSpec::parse("pattern:testcard").expect("card"))));
        assert_eq!(links[1], (Facing::Front, Some(SourceSpec::Qr("hello".into()))), "the flag wins over config.ini");

        // No flags: config.ini's stock values; one that isn't a source is off.
        let config = |k: &str| Some(if k == "hw.camera.back" { "virtualscene" } else { "bogus:x" }.to_string());
        let links = p("-avd pixel").camera_links(config);
        assert!(links[0].1.is_some() && links[1].1.is_none());
        // No keys at all (what `-create-avd` writes): stock's defaults, a back test card and no front.
        let card = Some(SourceSpec::parse("pattern:testcard").expect("card"));
        assert_eq!(p("-avd pixel").camera_links(|_| None), vec![(Facing::Back, card), (Facing::Front, None)]);
        // An explicit `none` still turns a camera off, whichever key is missing.
        let off = |k: &str| (k == "hw.camera.back").then(|| "none".to_string());
        assert_eq!(p("-avd pixel").camera_links(off), vec![(Facing::Back, None), (Facing::Front, None)]);
        assert!(p("-camera-back webcam0").camera_back.is_some(), "a host camera, resolved when the guest opens it");
        assert!(parse(["-camera-back".to_string(), "bogus:x".to_string()]).is_err());
    }

    #[test]
    fn config_ini_never_opens_a_host_camera() {
        let card = Some(SourceSpec::parse("pattern:testcard").expect("card"));
        let cfg = |v: &'static str| move |_: &str| Some(v.to_string());
        for v in ["emulated", "virtualscene", "webcam0", "webcam3", "videoplayback", "somename"] {
            let links = p("-avd pixel").camera_links(cfg(v));
            assert_eq!((links[0].1.clone(), links[1].1.clone()), (card.clone(), card.clone()), "{v}");
        }
        assert_eq!(p("-avd pixel").camera_links(cfg("none")), vec![(Facing::Back, None), (Facing::Front, None)]);
        // A simee source id in config.ini is explicit.
        let links = p("-avd pixel").camera_links(cfg("webcam:obs"));
        assert_eq!(links[0].1, Some(SourceSpec::Webcam("obs".into())));
        // So is a flag, for its own camera only.
        let links = p("-avd pixel -camera-back webcam0").camera_links(cfg("webcam1"));
        assert_eq!(links[0].1, Some(SourceSpec::Webcam("webcam0".into())));
        assert_eq!(links[1].1, card, "the front camera's config.ini value stays the test card");
    }

    #[test]
    fn grpc_token_flags_take_no_value_as_in_stock() {
        // Android Studio's launch line: `-grpc-use-token` is a switch, so 300 is the timeout's.
        let o = p("-avd pixel -netdelay none -netspeed full -qt-hide-window -grpc-use-token -idle-grpc-timeout 300 -grpc-use-jwt");
        assert_eq!(o.avd.as_deref(), Some("pixel"));
        assert_eq!(o.ignored, ["-qt-hide-window", "-grpc-use-token", "-idle-grpc-timeout 300", "-grpc-use-jwt"]);
    }

    fn err(s: &str) -> String {
        parse(s.split_whitespace().map(String::from)).expect_err("refused").to_string()
    }

    #[test]
    fn flags_that_change_what_boots_are_ignored_and_classed() {
        let o = p("-avd x -simee-lenient-flags -fuchsia -port 5570");
        assert_eq!(o.ignored, ["-fuchsia"]);
        assert_eq!(stock_flags::class_of_entry(&o.ignored[0]), Class::Boot);
        assert_eq!(o.port, Some(5570));
    }

    fn unknown(s: &str) -> Option<String> {
        let e = parse(s.split_whitespace().map(String::from)).expect_err("refused");
        e.downcast_ref::<UnknownOption>().map(|u| u.0.clone())
    }

    #[test]
    fn an_unknown_flag_is_refused_as_stock_refuses_it() {
        // Stock (SDK emulator 37.2.13) names the first unknown flag as given and exits 1.
        assert_eq!(unknown("-avd x -bogus-flag").as_deref(), Some("-bogus-flag"));
        assert_eq!(unknown("-avd x --bogus-flag").as_deref(), Some("--bogus-flag"));
        assert_eq!(unknown("-avd x -frobnicate 3 -port 5570 -nope").as_deref(), Some("-frobnicate"));
        assert_eq!(unknown("-bogus-flag -avd x").as_deref(), Some("-bogus-flag"));
        // Even after an ignored flag, whose value it isn't.
        assert_eq!(unknown("-avd x -no-skin -bogus-flag").as_deref(), Some("-bogus-flag"));
        assert_eq!(err("-avd x -bogus-flag"), "unknown option: -bogus-flag\nplease use -help for a list of valid options");
        // A known flag's own error isn't an unknown option.
        assert_eq!(unknown("-avd x -gpu bogus"), None);
    }

    #[test]
    fn a_stray_argument_is_an_error() {
        // A stray argument with no flag before it is an error.
        assert!(parse("-avd x stray".split(' ').map(String::from)).is_err());
        assert!(parse("-avd x -port 5570 stray".split(' ').map(String::from)).is_err());
    }

    #[test]
    fn unsupported_and_harmless_flags_are_ignored_with_their_value() {
        let o = p("-avd x -snapshot snap -radio r -feature -HVF -no-skin -port 5570");
        assert_eq!(o.ignored, ["-snapshot snap", "-radio r", "-feature -HVF", "-no-skin"]);
        assert_eq!(o.port, Some(5570), "a switch takes no value");
        // A value the table doesn't expect stays with its flag.
        assert_eq!(p("-avd x -no-skin tty0").ignored, ["-no-skin tty0"]);
        // The stock flags emu acts on are never ignored.
        let o = p("-avd x -noaudio -studio-params /tmp/x -is-restart");
        assert!(o.no_audio);
        assert_eq!(o.ignored, ["-studio-params /tmp/x", "-is-restart"]);
    }

    #[test]
    fn network_flags_are_acted_on() {
        let o = p("-avd x -dns-server 1.1.1.1,dns.test -tcpdump /tmp/out.pcap -http-proxy h:1 -no-ethernet -strict-flags");
        assert_eq!(o.http_proxy.as_deref(), Some("h:1"));
        assert_eq!(o.dns_servers, ["1.1.1.1", "dns.test"]);
        assert_eq!(o.tcpdump.as_deref(), Some(std::path::Path::new("/tmp/out.pcap")));
        assert!(o.no_ethernet && o.ignored.is_empty() && o.notices.is_empty());
        assert_eq!(p("-avd x -dns-server 1.1.1.1,2.2.2.2,3.3.3.3,4.4.4.4,5.5.5.5").notices.len(), 1);
        assert!(err("-avd x -dns-server ,").contains("-dns-server takes"));
    }

    #[test]
    fn default_mode_warns_about_harmless_and_unsupported_flags_and_refuses_boot_flags() {
        assert!(parse("-avd x -no-skin -radio r".split(' ').map(String::from)).is_ok());
        let e = err("-avd x -no-skin -fuchsia -port 5570");
        assert!(e.contains("-fuchsia") && e.contains("-simee-lenient-flags") && !e.contains("-no-skin"), "{e}");
        assert!(unknown("-avd x -fuchsia").is_none(), "refused, not unknown");
    }

    #[test]
    fn lenient_flags_restores_the_warning_for_boot_flags() {
        let o = p("-avd x -simee-lenient-flags -fuchsia -port 5570");
        assert!(o.lenient_flags && o.port == Some(5570));
        assert_eq!(o.ignored, ["-fuchsia"]);
        // The flag's position doesn't matter, and -strict-flags still refuses everything.
        assert_eq!(p("-avd x -fuchsia -simee-lenient-flags").ignored, ["-fuchsia"]);
        assert!(err("-avd x -strict-flags -simee-lenient-flags -fuchsia").contains("-strict-flags"));
    }

    #[test]
    fn strict_flags_refuses_every_ignored_flag_by_name() {
        let e = err("-avd x -strict-flags -radio r -no-skin -initdata /d -fuchsia");
        for f in ["-radio r", "-no-skin", "-initdata /d", "-fuchsia"] {
            assert!(e.contains(f), "{f}: {e}");
        }
        let o = p("-avd x -strict-flags -port 5570");
        assert!(o.strict_flags && o.ignored.is_empty());
    }

    #[test]
    fn screen_and_vsync_rate_replace_the_avds_values() {
        let o = p("-avd x -screen no-touch -vsync-rate 30 -camera-hq-edge -strict-flags");
        assert!(o.camera_hq_edge);
        assert_eq!(o.hw, [("hw.screen", "no-touch".to_string()), ("hw.lcd.vsync", "30".to_string())]);
        assert!(err("-avd x -screen bogus").starts_with("Invalid value for -screen <mode> parameter: bogus"));
        for bad in ["0", "241", "fast"] {
            assert!(err(&format!("-avd x -vsync-rate {bad}")).contains(&format!("-vsync-rate {bad}")));
        }
    }

    #[test]
    fn webcam_list_prints_stocks_lines_and_a_listed_id_is_a_camera() {
        use emu_vmm::pipe::camera::{CameraKind, Format, HostCamera};
        assert!(p("-webcam-list").webcam_list);
        assert_eq!(webcam_list(&[]), "List of web cameras connected to the computer:\n");
        let cam = |name: &str, id: &str, pixel_format: &str| HostCamera {
            id: id.into(),
            name: name.into(),
            kind: CameraKind::BuiltIn,
            is_virtual: false,
            manufacturer: None,
            model: None,
            transport: None,
            path: None,
            formats: vec![Format { width: 640, height: 480, pixel_format: pixel_format.into(), max_fps: None }],
        };
        let two = webcam_list(&[cam("Built-in", "1F06-D5", "420v"), cam("USB", "usb-1", "MJPG")]);
        assert_eq!(
            two.lines().skip(1).collect::<Vec<_>>(),
            [
                " Camera 'Built-in' can be specified by label as 'webcam0' or by id as '1F06-D5' and will use pixel format 'NV12'",
                " Camera 'USB' can be specified by label as 'webcam1' or by id as 'usb-1' and will use pixel format 'MJPG'",
            ]
        );
        assert_eq!(camera_value("1F06-D5".into(), |_| true), "1F06-D5", "a webcam's id by itself");
        assert_eq!(camera_value("usb-1:1.0".into(), |id| id == "usb-1:1.0"), "webcam:usb-1:1.0");
        assert_eq!(camera_value("usb-1:1.0".into(), |_| false), "usb-1:1.0", "unknown: parsing refuses it");
        assert_eq!(camera_value("webcam0".into(), |_| true), "webcam0", "a source already");
    }

    #[test]
    fn disk_flags_name_files_and_sizes() {
        let o = p("-avd x -cache /c.img -encryption-key /k.img -sdcard /s.img -partition-size 4096 -cache-size 128 -strict-flags");
        assert_eq!(o.images.cache.as_deref(), Some(std::path::absolute("/c.img").expect("path").as_path()));
        assert!(o.images.sdcard.is_some() && o.images.encryption_key.is_some());
        assert_eq!((o.images.data_bytes, o.images.cache_bytes), (Some(4 << 30), Some(128 << 20)));
        // Stock 37.2.13's own words.
        assert_eq!(err("-avd x -partition-size 1"), "partition-size (1) must be between 10MB and 8796093022207MB");
        assert_eq!(err("-avd x -partition-size 4G"), "-partition-size must be followed by a positive integer");
        assert!(err("-avd x -cache-size 0").contains("-cache-size 0"));
        // Stock 37.2.13 opens the AVD's own files with these too.
        for f in ["-datadir /d", "-initdata /i", "-init-data /i"] {
            let o = p(&format!("-avd x {f}"));
            assert_eq!((o.ignored.as_slice(), stock_flags::class_of_entry(f)), (&[f.to_string()][..], Class::Harmless));
        }
    }

    #[test]
    fn every_table_flag_is_ignored_not_acted_on() {
        // A flag in a table must reach the ignored list: an arm of `parse` above it would win.
        let tables = [
            (stock_flags::HARMLESS_VALUE, true),
            (stock_flags::HARMLESS_SWITCH, false),
            (stock_flags::UNSUPPORTED_VALUE, true),
            (stock_flags::UNSUPPORTED_SWITCH, false),
            (stock_flags::BOOT_SWITCH, false),
        ];
        for (names, value) in tables {
            for name in names.iter().filter(|n| !matches!(**n, "accel" | "no-accel")) {
                let mut args = vec!["-simee-lenient-flags".to_string(), format!("-{name}")];
                if value {
                    args.push("v".into());
                }
                let o = parse(args).expect("parse");
                assert_eq!(o.ignored.len(), 1, "-{name} is acted on, so it doesn't belong in a table of ignored flags");
            }
        }
    }

    /// The names `emulator -help-all` (SDK emulator 37.2.13) prints, one per line. The help cuts
    /// a long name short (`-grpc-tls-cer`) and prints a family as its prefix (`-debug-`).
    const HELP_ALL: &str = include_str!("../testdata/help-all-37.2.13.txt");

    #[test]
    fn every_flag_of_help_all_is_implemented_or_classed() {
        let mut classed = 0;
        for line in HELP_ALL.lines().filter(|l| !l.is_empty()) {
            let name = line.trim_start_matches('-');
            let name = match name {
                n if n.ends_with('-') => format!("{n}x"),
                "grpc-tls-cer" => "grpc-tls-cert".to_string(),
                n if n.ends_with("-filte") => format!("{n}r"),
                n => n.to_string(),
            };
            // `-qemu` takes the rest of the line; every other flag gets one value to take or leave.
            // A flag emu implements may refuse that value ("-cores v"): it has an arm, so it's classed.
            let o = match parse(vec!["-simee-lenient-flags".to_string(), format!("-{name}"), "v".to_string()]) {
                Ok(o) => o,
                Err(e) if e.downcast_ref::<UnknownOption>().is_some() => {
                    panic!("{line}: help-all prints it, but it is in no table: classify it in sim-core's emu_flags.rs")
                }
                Err(_) => continue,
            };
            classed += usize::from(!o.ignored.is_empty());
        }
        assert!(classed > 100, "{classed} flags reached the ignored list");
        assert!(HELP_ALL.lines().count() > 200);
    }

    #[test]
    fn the_docs_install_every_library_lavapipe_needs() {
        let docs = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/android.md")).expect("the docs file");
        let names: Vec<String> = emu_avd::pick::LAVAPIPE_LIBRARIES.iter().map(|(l, _)| (*l).to_owned()).collect();
        let all = emu_avd::pick::install_libraries(&names).expect("each has a package");
        assert!(docs.contains(&all), "docs/android.md \"Rendering modes\" lacks `{all}`");
    }

    #[test]
    fn the_docs_table_names_every_flag_of_the_tables() {
        // Read at run time, not include_str!ed: an include would make a docs edit scope CI's jobs.
        let docs = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/android.md")).expect("the docs file");
        let section = docs.split("## SDK emulator flags").nth(1).and_then(|s| s.split("\n## ").next()).expect("section");
        for names in [
            stock_flags::HARMLESS_VALUE,
            stock_flags::HARMLESS_SWITCH,
            stock_flags::UNSUPPORTED_VALUE,
            stock_flags::UNSUPPORTED_SWITCH,
            stock_flags::BOOT_SWITCH,
        ] {
            for name in names {
                assert!(section.contains(&format!("`-{name}`")), "docs/android.md's SDK emulator flags table lacks `-{name}`");
            }
        }
    }

    /// The flags that configure the guest are acted on (#3595), and a value stock refuses is
    /// refused in its words.
    #[test]
    fn guest_flags_are_acted_on() {
        let o = p("-avd x -timezone Europe/Paris -change-language fr -change-country CA -change-locale fr-FR -selinux permissive -lowram \
                   -append-userspace-opt a.b=c -append-userspace-opt d=e -bootchart 10 -dalvik-vm-checkjni -phone-number 5551234567 -no-sim");
        assert!(o.ignored.is_empty() && o.notices.is_empty(), "{o:?}");
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(
            o.guest,
            GuestFlags {
                timezone: some("Europe/Paris"),
                locale: guest_flags::LocaleChange { language: some("fr"), country: some("CA"), locale: some("fr-FR") },
                selinux_permissive: true,
                low_ram: true,
                userspace_opts: vec![("a.b".into(), "c".into()), ("d".into(), "e".into())],
                bootchart: Some(10),
                check_jni: true,
                phone_number: some("5551234567"),
                no_sim: true,
            }
        );
        // Stock goes on without these two, and says so.
        let o = p("-avd x -timezone CET -selinux disabled");
        assert_eq!((o.guest.timezone, o.guest.selinux_permissive, o.notices.len()), (None, true, 2));
        assert!(err("-avd x -selinux enforcing").contains("\"disabled\" or \"permissive\""));
        assert!(err("-avd x -bootchart 901").contains("between 1 and 900"));
        assert!(err("-avd x -phone-number abc").contains("all decimal digits"));
        assert!(err("-avd x -change-locale fr;id").contains("-change-locale"));
        assert!(err("-avd x -append-userspace-opt =1").contains("KEY=VALUE"));
    }

    #[test]
    fn features_emu_lacks_are_ignored_by_name() {
        let o = p("-avd x -feature -VirtioSndCard,-Vulkan -feature GuestAngle,Bogus -port 5570");
        assert_eq!(o.features, [("VirtioSndCard".to_owned(), false), ("GuestAngle".to_owned(), true)]);
        assert_eq!(o.ignored, ["-feature -Vulkan", "-feature Bogus"]);
        assert_eq!(stock_flags::class_of_entry(&o.ignored[0]), Class::Unsupported);
        assert!(p("-avd x -strict-flags -feature -VirtioSndCard").ignored.is_empty());
        assert!(err("-avd x -strict-flags -feature -Vulkan").contains("-feature -Vulkan"));
    }

    /// `-delay-adb`, `-shell` and `-shell-serial stdio` are acted on (#3594); another
    /// `-shell-serial` device is refused.
    #[test]
    fn delay_adb_and_the_shell_flags_are_acted_on() {
        let o = p("-avd x -delay-adb -shell");
        assert!(o.delay_adb && o.shell && o.ignored.is_empty(), "{o:?}");
        let o = p("-avd x -shell-serial stdio");
        assert!(o.shell && o.ignored.is_empty(), "{o:?}");
        assert!(err("-avd x -shell-serial tcp::4444,server,nowait").contains("-shell-serial"));
    }

    /// `-ports`, `-id` and `-android-serialno` are acted on (#3594), and bad values are refused.
    #[test]
    fn ports_id_and_serialno_are_parsed() {
        let o = p("-avd x -ports 5600,5701 -id farm-1 -android-serialno SER123");
        assert_eq!((o.port, o.adb_port), (Some(5600), Some(5701)));
        assert_eq!(o.instance_id.as_deref(), Some("farm-1"));
        assert_eq!(o.serialno.as_deref(), Some("SER123"));
        assert!(o.ignored.is_empty(), "{:?}", o.ignored);
        assert_eq!(p("-avd x -port 5570").adb_port, None);
        assert!(err("-avd x -ports 5600").contains("-ports"));
        assert!(err("-avd x -id a=b").contains("-id"));
        assert!(err("-avd x -android-serialno a/b\"c").contains("-android-serialno"));
    }

    /// `-report-console` and `-quit-after-boot` are acted on (#3594), not ignored, and a bad value
    /// is refused with stock's own text.
    #[test]
    fn the_lifecycle_flags_are_implemented_with_stocks_checks() {
        use emu_proto::report_console::{BAD_SCHEME, Target};
        let o = p("-avd x -report-console tcp:5000,max=3 -quit-after-boot 120");
        assert!(o.ignored.is_empty(), "{:?}", o.ignored);
        let spec = o.report_console.expect("report-console");
        assert_eq!((spec.target, spec.tries), (Target::Tcp(5000), 3));
        assert_eq!(o.quit_after_boot, Some(120));
        assert_eq!(err("-avd x -report-console bogus:1"), BAD_SCHEME);
        assert_eq!(err("-avd x -quit-after-boot 0"), crate::quit_after_boot::BAD_VALUE);
        assert!(p("-avd x -strict-flags -quit-after-boot 5").ignored.is_empty(), "-strict-flags has nothing to refuse");
    }

    /// `-kernel`, `-ramdisk`, `-system` (and its old name `-image`), `-vendor` and `-data` are
    /// acted on (#3592): absolute paths, a relative one taken from the working directory as stock
    /// does, and the later of `-system` and `-image` wins.
    #[test]
    fn image_flags_are_acted_on_as_absolute_paths() {
        let o = p("-avd x -kernel /k/kernel-ranchu -ramdisk /k/ramdisk.img -system /s.img -vendor /v.img -data /d.img");
        assert!(o.ignored.is_empty(), "{:?}", o.ignored);
        // Built with the function the parser uses: on Windows `/k/kernel-ranchu` is `C:\k\kernel-ranchu`.
        let abs = |s: &str| Some(std::path::absolute(s).expect("absolute"));
        assert!(abs("/k/kernel-ranchu").expect("path").is_absolute());
        assert_eq!(
            o.images,
            Images {
                kernel: abs("/k/kernel-ranchu"),
                ramdisk: abs("/k/ramdisk.img"),
                system: abs("/s.img"),
                vendor: abs("/v.img"),
                data: abs("/d.img"),
                ..Images::default()
            }
        );
        assert_eq!(p("-avd x -system /a.img -image /b.img").images.system, abs("/b.img"));
        assert_eq!(p("-avd x -image /b.img").images.system, abs("/b.img"));
        let rel = p("-avd x -data mine/userdata.img").images.data.expect("data");
        assert_eq!(rel, std::env::current_dir().expect("cwd").join("mine/userdata.img"));
        // -strict-flags has nothing to refuse, and a missing value is an error.
        assert!(p("-avd x -strict-flags -kernel /k").ignored.is_empty());
        assert!(err("-avd x -kernel").contains("-kernel needs a value"));
    }

    #[test]
    fn missing_value_is_an_error() {
        assert!(parse(["-port".to_string()]).is_err());
        assert!(parse(["stray".to_string()]).is_err());
    }
}
