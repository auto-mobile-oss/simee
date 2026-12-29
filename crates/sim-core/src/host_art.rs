//! Host ART's command line (#4486, docs/research/host-art.md): which jars form the boot classpath,
//! what the runtime flags and environment are, and which Android API levels it can stand in for.
//! Pure: `emu-hostart` runs the process, `emu-sdk` fetches the files.
//!
//! Each host has its own runtime, a [`Build`]. Linux x86_64 has R8's prebuilt host ART of Android 15
//! ([`LINUX_X86_64`]), a glibc `dalvikvm64` with its libcore, ICU and boot image. An Apple silicon Mac
//! has simee's own build of Android 16's from source ([`MACOS_ARM64`], auto-mobile-oss/host-art), with
//! no boot image. Neither has `android.*`: a test that touches the framework needs a [`Framework`], the
//! boot jars of a system image plus layoutlib's host `libandroid_runtime`, all of the runtime's own
//! Android release (section 9): API 35 on Linux, API 36 on a Mac. A test that doesn't runs with the
//! runtime's own libcore alone, the `jvm` profile.
//!
//! Two things the prebuilt insists on, both written once here: the boot image loads only when
//! `-Xbootclasspath-locations` names the jars as the build recorded them
//! (`out/host/linux-x86/apex/<apex>/javalib/<jar>.jar`) while `-Xbootclasspath` points at the real
//! files; and its libraries come from `lib64/` through `LD_LIBRARY_PATH`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// One host's runtime: what an installed one holds and how a process of it starts.
#[derive(Debug, PartialEq, Eq)]
pub struct Build {
    /// The release's name: its directory once installed, and the archive's one top directory.
    pub release: &'static str,
    /// The files, relative to its root, that a run needs; [`Build::dirs`] hold the rest.
    pub files: &'static [&'static str],
    /// The directories a run reads whole.
    pub dirs: &'static [&'static str],
    /// What it takes on disk, in words.
    pub installed: &'static str,
    /// The boot jars, relative to its root, in order.
    boot_jars: &'static [&'static str],
    /// What a boot jar's recorded location has before its relative path, when a boot image was built
    /// over it under another path; else the file is its own location.
    recorded_under: Option<&'static str>,
    /// The boot image's location, as `-Ximage:` names it: ART adds the instruction set's directory
    /// (`x86_64/boot.art`) itself. Without one the runtime starts from the boot jars' dex.
    boot_image: Option<&'static str>,
    /// `ANDROID_ROOT`, `ANDROID_ART_ROOT`, `ANDROID_I18N_ROOT` and `ANDROID_TZDATA_ROOT`.
    roots: [&'static str; 4],
    /// Where its libraries are, when they don't find each other themselves.
    library_path: Option<&'static str>,
    /// simee's own framework natives, for the classes of [`ApiProfile::own_native_classes`].
    natives: Option<&'static str>,
    /// The framework it runs: a runtime takes the libcore of its own Android release only.
    pub profile: &'static ApiProfile,
}

/// R8's prebuilt host ART of Android 15: `tools/linux/host/art-15.0.0-beta2.tar.gz.sha1`. The files are
/// the `dalvikvm64` binary, the libraries it loads (the closure of `DT_NEEDED` over `libart`, the JNI
/// libraries libcore loads and `libjavacrypto`) and the boot image's main files; the directories the
/// boot image, libcore's jars, ICU and time zone data. About 92 MB of the 1.5 GB tarball.
pub static LINUX_X86_64: Build = Build {
    release: "art-15.0.0-beta2",
    files: &[
        "bin/dalvikvm64",
        "apex/art_boot_images/javalib/x86_64/boot.art",
        "apex/art_boot_images/javalib/x86_64/boot.oat",
        "apex/art_boot_images/javalib/x86_64/boot.vdex",
        "lib64/libandroidio.so",
        "lib64/libart-disassembler.so",
        "lib64/libart.so",
        "lib64/libartbase.so",
        "lib64/libartpalette.so",
        "lib64/libbase.so",
        "lib64/libc++.so",
        "lib64/libcrypto-host.so",
        "lib64/libdexfile.so",
        "lib64/libexpat-host.so",
        "lib64/libicu.so",
        "lib64/libicu_jni.so",
        "lib64/libicui18n-host.so",
        "lib64/libicuuc-host.so",
        "lib64/libjavacore.so",
        "lib64/libjavacrypto.so",
        "lib64/liblog.so",
        "lib64/liblz4.so",
        "lib64/liblzma.so",
        "lib64/libnativebridge.so",
        "lib64/libnativehelper.so",
        "lib64/libnativeloader.so",
        "lib64/libopenjdk.so",
        "lib64/libopenjdkjvm.so",
        "lib64/libprofile.so",
        "lib64/libsigchain.so",
        "lib64/libunwindstack.so",
        "lib64/libz-host.so",
        "lib64/libziparchive.so",
    ],
    dirs: &["apex", "com.android.i18n", "com.android.tzdata"],
    installed: "about 92 MB",
    boot_jars: &[
        "apex/com.android.art/javalib/core-oj.jar",
        "apex/com.android.art/javalib/core-libart.jar",
        "apex/com.android.art/javalib/okhttp.jar",
        "apex/com.android.art/javalib/bouncycastle.jar",
        "apex/com.android.art/javalib/apache-xml.jar",
        "apex/com.android.i18n/javalib/core-icu4j.jar",
        "apex/com.android.conscrypt/javalib/conscrypt.jar",
    ],
    recorded_under: Some("out/host/linux-x86/"),
    boot_image: Some("apex/art_boot_images/javalib/boot.art"),
    roots: ["", "com.android.art", "com.android.i18n", "com.android.tzdata"],
    library_path: Some("lib64"),
    natives: None,
    profile: &API_35,
};

/// simee's own host ART of Android 16 (`android-16.0.0_r4`) for Apple silicon Macs, a release of
/// auto-mobile-oss/host-art (`build/package.sh` there packs it).
/// `lib/` also holds each library's `.so` name as a link.
pub static MACOS_ARM64: Build = Build {
    release: "art-16.0.0_r4-3",
    files: &["bin/dalvikvm64", COMPILER, "framework/core-all.jar"],
    dirs: &["lib", "root", "LICENSES"],
    installed: "about 68 MB",
    boot_jars: &["framework/core-all.jar"],
    recorded_under: None,
    boot_image: None,
    roots: ["root/system", "root/art", "root/i18n", "root/tzdata"],
    library_path: None,
    natives: Some("lib/libsimee_natives.dylib"),
    profile: &API_36_MACOS,
};

/// The runtime a host runs, or why it has none.
pub fn build_for(os: &str, arch: &str) -> Result<&'static Build, String> {
    match (os, arch) {
        ("linux", "x86_64") => Ok(&LINUX_X86_64),
        ("macos", "aarch64") => Ok(&MACOS_ARM64),
        _ => Err(format!(
            "host ART runs on Linux x86_64 and Apple silicon Macs only (this host is {os} {arch}): no one publishes a runtime for this one \
             (docs/research/host-art.md section 10)"
        )),
    }
}

impl Build {
    /// The boot jars, relative to its root, that a process reads the dex of at each start: all of them
    /// with no boot image, else none. A copy of each can stand in for it ([`Input::boot_dir`]).
    pub fn jars_read_at_start(&self) -> &'static [&'static str] {
        if self.boot_image.is_none() { self.boot_jars } else { &[] }
    }

    /// Whether it comes with no boot image, so that one made on the host helps.
    pub fn starts_from_jars(&self) -> bool {
        self.boot_image.is_none()
    }

    /// The framework profile of an API level on this runtime, or why it can't stand in for it.
    pub fn api_profile(&self, api: u32) -> Result<&'static ApiProfile, String> {
        let runs = self.profile.api;
        match api {
            _ if api == runs => Ok(self.profile),
            _ if api > runs => Err(format!(
                "API {api} needs a newer host ART than this host's ({}): its framework calls libcore methods that runtime lacks \
                 (docs/research/host-art.md section 9). host_test runs API {runs} here",
                self.release
            )),
            _ => Err(format!(
                "API {api} is older than the runtime and framework host_test pairs here (API {runs}); use the stock backend or an API {runs} image"
            )),
        }
    }
}

/// What an Android API level needs in place of its device: the runtime release, and for the
/// framework profile layoutlib's native runtime release and the class lists its `JNI_OnLoad`
/// takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApiProfile {
    pub api: u32,
    /// Layoutlib's `layoutlib-runtime` version, matched to the framework's release.
    pub layoutlib: &'static str,
    /// Its library for this host, in its jar and once installed.
    pub native_lib: &'static str,
    /// The system image to take the framework from: one of the host's own architecture, as an emulator
    /// here would run. The framework itself is the same dex in any.
    pub image_abi: &'static str,
    /// `-Dcore_native_classes`: the classes `JNI_OnLoad` registers first, in order.
    pub core_native_classes: &'static [&'static str],
    /// `-Dgraphics_native_classes`: the graphics classes, `android.graphics.Graphics` last.
    pub graphics_native_classes: &'static [&'static str],
    /// The core classes whose `@CriticalNative` methods layoutlib writes with `JNIEnv*` and `jclass`,
    /// as it does every graphics class's: called without them, their arguments arrive shifted (#5040).
    /// The other core classes with such methods (`Parcel`, `Binder`, `SystemClock`) have none.
    pub plain_jni_classes: &'static [&'static str],
    /// The methods of those classes that are `@CriticalNative` off a device too.
    pub real_critical: &'static [(&'static str, &'static str)],
    /// The classes simee's own natives (`Build::natives`) register, because layoutlib's library has
    /// none for them. All plain JNI.
    pub own_native_classes: &'static [&'static str],
}

/// Android 15: layoutlib 15.0.1's `libandroid_runtime` registers 72 of the 75 class names its
/// strings hold (the rest it aborts on); found by trying each name alone, in the order they
/// accept (docs/research/host-art.md section 9, `scripts/host-art/lib.sh`'s `layoutlib-flags`).
static API_35: ApiProfile = ApiProfile {
    api: 35,
    layoutlib: "15.0.1",
    native_lib: "data/linux/lib64/libandroid_runtime.so",
    image_abi: "x86_64",
    core_native_classes: &[
        "android.animation.PropertyValuesHolder",
        "android.content.res.ApkAssets",
        "android.content.res.AssetManager",
        "android.content.res.StringBlock",
        "android.content.res.XmlBlock",
        "android.database.CursorWindow",
        "android.database.sqlite.SQLiteConnection",
        "android.database.sqlite.SQLiteDebug",
        "android.database.sqlite.SQLiteGlobal",
        "android.database.sqlite.SQLiteRawStatement",
        "android.media.ImageReader",
        "android.media.PublicFormatUtils",
        "android.os.FileObserver",
        "android.os.MessageQueue",
        "android.os.Parcel",
        "android.os.SystemClock",
        "android.os.SystemProperties",
        "android.os.Trace",
        "android.text.AndroidCharacter",
        "android.util.EventLog",
        "android.util.Log",
        "android.util.jar.StrictJarFile",
        "android.view.InputDevice",
        "android.view.KeyCharacterMap",
        "android.view.KeyEvent",
        "android.view.MotionEvent",
        "android.view.Surface",
        "android.view.VelocityTracker",
        "android.os.Binder",
    ],
    graphics_native_classes: &[
        "android.graphics.Bitmap",
        "android.graphics.BitmapFactory",
        "android.graphics.BitmapRegionDecoder",
        "android.graphics.ByteBufferStreamAdaptor",
        "android.graphics.Camera",
        "android.graphics.Canvas",
        "android.graphics.CanvasProperty",
        "android.graphics.Color",
        "android.graphics.ColorFilter",
        "android.graphics.ColorSpace",
        "android.graphics.CreateJavaOutputStreamAdaptor",
        "android.graphics.DrawFilter",
        "android.graphics.FontFamily",
        "android.graphics.Gainmap",
        "android.graphics.HardwareRenderer",
        "android.graphics.HardwareRendererObserver",
        "android.graphics.ImageDecoder",
        "android.graphics.Interpolator",
        "android.graphics.MaskFilter",
        "android.graphics.Matrix",
        "android.graphics.Mesh",
        "android.graphics.MeshSpecification",
        "android.graphics.NinePatch",
        "android.graphics.Paint",
        "android.graphics.Path",
        "android.graphics.PathEffect",
        "android.graphics.PathIterator",
        "android.graphics.PathMeasure",
        "android.graphics.Picture",
        "android.graphics.RecordingCanvas",
        "android.graphics.Region",
        "android.graphics.RenderEffect",
        "android.graphics.RenderNode",
        "android.graphics.Shader",
        "android.graphics.Typeface",
        "android.graphics.YuvImage",
        "android.graphics.animation.NativeInterpolatorFactory",
        "android.graphics.animation.RenderNodeAnimator",
        "android.graphics.drawable.AnimatedImageDrawable",
        "android.graphics.drawable.AnimatedVectorDrawable",
        "android.graphics.drawable.VectorDrawable",
        "android.graphics.fonts.Font",
        "android.graphics.fonts.FontFamily",
        "android.graphics.text.GraphemeBreak",
        "android.graphics.text.LineBreaker",
        "android.graphics.text.MeasuredText",
        "android.graphics.text.TextRunShaper",
        "android.util.PathParser",
        "android.graphics.Graphics",
    ],
    // Whose functions in `core/jni` of android-15.0.0_r1 take `CRITICAL_JNI_PARAMS`.
    plain_jni_classes: &["android.content.res.XmlBlock", "android.os.SystemProperties", "android.view.MotionEvent"],
    real_critical: &[("android.view.MotionEvent", "nativeGetSurfaceRotation")],
    own_native_classes: &[],
};

/// Android 16 on macOS arm64: layoutlib 16.0.1's library there registers 75 class names (found as
/// Android 15's were, by `scripts/host-art/framework-smoke.sh`), and simee's own natives
/// (`natives/` in auto-mobile-oss/host-art), which the runtime's archive holds, the ones it lacks. Those take
/// `JNIEnv*` and `jclass` everywhere.
static API_36_MACOS: ApiProfile = ApiProfile {
    api: 36,
    layoutlib: "16.0.1",
    native_lib: "data/mac-arm/lib64/libandroid_runtime.dylib",
    image_abi: "arm64-v8a",
    core_native_classes: &[
        "android.animation.PropertyValuesHolder",
        "android.content.res.ApkAssets",
        "android.content.res.AssetManager",
        "android.content.res.StringBlock",
        "android.content.res.XmlBlock",
        "android.database.CursorWindow",
        "android.database.sqlite.SQLiteConnection",
        "android.database.sqlite.SQLiteDebug",
        "android.database.sqlite.SQLiteGlobal",
        "android.database.sqlite.SQLiteRawStatement",
        "android.media.ImageReader",
        "android.media.PublicFormatUtils",
        "android.os.SystemClock",
        "android.os.SystemProperties",
        "android.text.AndroidCharacter",
        "android.text.Hyphenator",
        "android.util.EventLog",
        "android.util.Log",
        "android.util.jar.StrictJarFile",
        "android.view.InputDevice",
        "android.view.KeyCharacterMap",
        "android.view.KeyEvent",
        "android.view.MotionEvent",
        "android.view.Surface",
        "android.view.VelocityTracker",
    ],
    graphics_native_classes: &[
        "android.graphics.Bitmap",
        "android.graphics.BitmapFactory",
        "android.graphics.BitmapRegionDecoder",
        "android.graphics.ByteBufferStreamAdaptor",
        "android.graphics.Camera",
        "android.graphics.Canvas",
        "android.graphics.CanvasProperty",
        "android.graphics.Color",
        "android.graphics.ColorFilter",
        "android.graphics.ColorSpace",
        "android.graphics.CreateJavaOutputStreamAdaptor",
        "android.graphics.DrawFilter",
        "android.graphics.FontFamily",
        "android.graphics.Gainmap",
        "android.graphics.HardwareRenderer",
        "android.graphics.HardwareRendererObserver",
        "android.graphics.ImageDecoder",
        "android.graphics.Interpolator",
        "android.graphics.MaskFilter",
        "android.graphics.Matrix",
        "android.graphics.Mesh",
        "android.graphics.MeshSpecification",
        "android.graphics.NinePatch",
        "android.graphics.Paint",
        "android.graphics.Path",
        "android.graphics.PathEffect",
        "android.graphics.PathIterator",
        "android.graphics.PathMeasure",
        "android.graphics.Picture",
        "android.graphics.RecordingCanvas",
        "android.graphics.Region",
        "android.graphics.RenderEffect",
        "android.graphics.RenderNode",
        "android.graphics.RuntimeXfermode",
        "android.graphics.Shader",
        "android.graphics.Typeface",
        "android.graphics.YuvImage",
        "android.graphics.animation.NativeInterpolatorFactory",
        "android.graphics.animation.RenderNodeAnimator",
        "android.graphics.drawable.AnimatedImageDrawable",
        "android.graphics.drawable.AnimatedVectorDrawable",
        "android.graphics.drawable.VectorDrawable",
        "android.graphics.fonts.Font",
        "android.graphics.fonts.FontFamily",
        "android.graphics.text.GraphemeBreak",
        "android.graphics.text.LineBreaker",
        "android.graphics.text.MeasuredText",
        "android.graphics.text.TextRunShaper",
        "android.util.PathParser",
        "android.graphics.Graphics",
    ],
    plain_jni_classes: &[
        "android.content.res.ApkAssets",
        "android.content.res.XmlBlock",
        "android.os.SystemProperties",
        "android.view.MotionEvent",
    ],
    real_critical: &[],
    own_native_classes: &[
        "android.os.Binder",
        "android.os.MessageQueue",
        "android.os.Parcel",
        "android.os.PerfettoTrace$Category",
        "android.os.PerfettoTrackEventExtra",
        "android.os.Process",
        "android.os.Trace",
    ],
};

/// The system image's framework as a test sees it: the boot jars of the image (device paths and
/// where each is on this host), layoutlib's native runtime and what it reads at load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Framework {
    /// The image's boot classpath jars after the runtime's own libcore, in the image's order, as
    /// (the path on the device, the file on this host).
    pub boot_jars: Vec<(String, PathBuf)>,
    /// layoutlib's `libandroid_runtime.so`.
    pub native_lib: PathBuf,
    /// layoutlib's `data/icu/icudt*.dat`.
    pub icu_data: PathBuf,
    /// layoutlib's `data/keyboards/Generic.kcm`.
    pub keyboard: PathBuf,
    /// The image's `build.prop`, set as system properties after the library loads.
    pub build_prop: PathBuf,
    /// layoutlib's `data/fonts`, the system fonts.
    pub fonts: PathBuf,
    pub profile: ApiProfile,
}

/// Where a process runs and what it runs.
#[derive(Clone, Debug)]
pub struct Input<'a> {
    /// The runtime's root (what its [`Build`]'s paths are relative to).
    pub runtime: &'a Path,
    pub build: &'static Build,
    /// The directory with copies of [`Build::jars_read_at_start`] to use in their place, each under its file name.
    pub boot_dir: Option<&'a Path>,
    /// A boot image made on this host ([`compile_image`]), as `-Ximage:` names it, for a runtime that comes with none.
    pub image: Option<&'a Path>,
    /// More of the runtime's own options, such as [`record_profile`]'s.
    pub options: &'a [OsString],
    /// `ANDROID_DATA`: a scratch directory the runtime writes its dalvik-cache and the like in.
    pub data_dir: &'a Path,
    /// The app's classpath: the runner's dex, then the tests' and the app's dex, jar or APK files.
    pub classpath: &'a [PathBuf],
    /// The framework, or none for the `jvm` profile.
    pub framework: Option<&'a Framework>,
    /// The runner's arguments (after its class name).
    pub runner_args: &'a [String],
}

/// The command line and environment of one host ART process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(String, OsString)>,
}

/// The runner's main class.
pub const RUNNER_CLASS: &str = "SimeeRunner";

/// The boot classpath and its recorded locations, `:`-separated, for the runtime, the directory of
/// its boot jars' copies ([`Input::boot_dir`]) and an optional framework.
pub fn boot_classpath(runtime: &Path, build: &Build, boot_dir: Option<&Path>, framework: Option<&Framework>) -> (String, String) {
    let mut files = Vec::new();
    let mut locations = Vec::new();
    for jar in build.boot_jars {
        let copy = boot_dir.filter(|_| build.jars_read_at_start().contains(jar)).zip(Path::new(jar).file_name());
        let file = copy.map_or_else(|| runtime.join(jar), |(dir, name)| dir.join(name)).to_string_lossy().into_owned();
        locations.push(build.recorded_under.map_or_else(|| file.clone(), |under| format!("{under}{jar}")));
        files.push(file);
    }
    if let Some(f) = framework {
        for (_, file) in &f.boot_jars {
            let s = file.to_string_lossy().into_owned();
            files.push(s.clone());
            locations.push(s);
        }
    }
    (files.join(":"), locations.join(":"))
}

/// Conscrypt's jar for desktop JVMs (Robolectric brings it) unpacks a library built for them and loads
/// it, which ends ART with an abort as soon as OkHttp asks whether Conscrypt is there (#4720). With
/// nowhere to unpack it, Conscrypt says it isn't available, and the runtime's own is used. The path has
/// to exist and be no directory: for one it can't make, Conscrypt takes the temporary directory.
const NO_JVM_CONSCRYPT: &str = "-Dorg.conscrypt.native.workdir=/dev/null";

/// The process to start: `dalvikvm64` over the boot image, if there is one, with the boot classpath
/// above, the app classpath, and the runner. With a framework the runner also gets `--native-lib`, `--props`
/// and `--fonts` to load layoutlib's library, set the image's properties and the system fonts
/// before the first test, and the JNI class lists and data paths go in as `-D` flags.
pub fn launch(input: &Input<'_>) -> Launch {
    let (root, build) = (input.runtime, input.build);
    let (bcp, locations) = boot_classpath(root, build, input.boot_dir, input.framework);
    let mut args: Vec<OsString> = vec!["-XXlib:libart.so".into()];
    // An image runs at the address it was made for: moving it would write to most of its pages.
    match build.boot_image.map(|image| root.join(image)).or(input.image.map(Path::to_owned)) {
        Some(image) => args.extend(["-Xnorelocate".into(), format!("-Ximage:{}", image.display()).into()]),
        None => args.push("-Xnoimage-dex2oat".into()),
    }
    args.extend([
        format!("-Xbootclasspath:{bcp}").into(),
        format!("-Xbootclasspath-locations:{locations}").into(),
        "-XjdwpProvider:none".into(),
        NO_JVM_CONSCRYPT.into(),
    ]);
    args.extend(input.options.iter().cloned());
    let mut runner: Vec<String> = Vec::new();
    if let Some(f) = input.framework {
        args.push(format!("-Dicu.data.path={}", f.icu_data.display()).into());
        args.push(format!("-Dkeyboard_paths={}", f.keyboard.display()).into());
        args.push(format!("-Dcore_native_classes={}", f.profile.core_native_classes.join(",")).into());
        args.push(format!("-Dgraphics_native_classes={}", f.profile.graphics_native_classes.join(",")).into());
        runner.extend(["--native-lib".into(), f.native_lib.display().to_string()]);
        if let Some(natives) = build.natives {
            args.push(format!("-Dsimee_native_classes={}", f.profile.own_native_classes.join(",")).into());
            runner.extend(["--native-lib".into(), root.join(natives).display().to_string()]);
        }
        runner.extend(["--props".into(), f.build_prop.display().to_string()]);
        runner.extend(["--fonts".into(), f.fonts.display().to_string()]);
    }
    let cp: Vec<String> = input.classpath.iter().map(|p| p.display().to_string()).collect();
    args.push("-cp".into());
    args.push(cp.join(":").into());
    args.push(RUNNER_CLASS.into());
    args.extend(runner.into_iter().chain(input.runner_args.iter().cloned()).map(OsString::from));
    Launch { program: root.join("bin/dalvikvm64"), args, env: environment(root, build, input.data_dir) }
}

/// What the runtime's programs read of their environment.
fn environment(root: &Path, build: &Build, data_dir: &Path) -> Vec<(String, OsString)> {
    let under = |dir: &str| if dir.is_empty() { root.as_os_str().to_owned() } else { root.join(dir).into_os_string() };
    let mut env = vec![("ANDROID_DATA".to_owned(), data_dir.as_os_str().to_owned())];
    for (name, dir) in ["ANDROID_ROOT", "ANDROID_ART_ROOT", "ANDROID_I18N_ROOT", "ANDROID_TZDATA_ROOT"].iter().zip(build.roots) {
        env.push(((*name).to_owned(), under(dir)));
    }
    env.extend(build.library_path.map(|dir| ("LD_LIBRARY_PATH".to_owned(), under(dir))));
    // The runtime logs through liblog to stderr; only fatal messages (a crash's reason) stay.
    env.push(("ANDROID_LOG_TAGS".to_owned(), "*:f".into()));
    env
}

/// The runtime's compiler, relative to its root. A runtime without one starts without an image.
pub const COMPILER: &str = "bin/dex2oat";

/// What a boot image is made of.
#[derive(Clone, Copy, Debug)]
pub struct Image<'a> {
    pub runtime: &'a Path,
    pub build: &'static Build,
    /// As [`Input::boot_dir`] and [`Input::framework`] of the runs that will start from it: it is for these jars alone.
    pub boot_dir: Option<&'a Path>,
    pub framework: Option<&'a Framework>,
    /// `ANDROID_DATA`, as in [`Input`].
    pub data_dir: &'a Path,
    /// Which classes and methods a start needs, as ART recorded them. The rest stays as dex.
    pub profile: &'a Path,
    /// Where the image goes: `arm64/` in this directory, which exists.
    pub to: &'a Path,
    /// Its address in ART's heap, from [`image_address`].
    pub address: u32,
}

/// Where in the heap an image may be: ART's 4 GB of it, less the lowest part and what an app's own heap and an image
/// (18 MB, with room for more) need above.
const LOWEST: u32 = 0x5000_0000;
const PLACES: u32 = 0x2000_0000 / IMAGE_STEP;
/// Images start on this boundary, the largest page ART supports.
const IMAGE_STEP: u32 = 1 << 16;

/// The address a random number stands for, one of 8,192: enough that nobody outside knows it, while an app can find it
/// in its own memory anyway.
pub fn image_address(random: u64) -> u32 {
    LOWEST + (random % u64::from(PLACES)) as u32 * IMAGE_STEP
}

/// The compiler's command line for a boot image, on two threads: it runs beside other work.
pub fn compile_image(i: &Image<'_>) -> Launch {
    let (bcp, locations) = boot_classpath(i.runtime, i.build, i.boot_dir, i.framework);
    let mut args: Vec<OsString> = Vec::new();
    for option in
        ["-Xms64m".to_owned(), "-Xmx1024m".into(), format!("-Xbootclasspath:{bcp}"), format!("-Xbootclasspath-locations:{locations}")]
    {
        args.extend(["--runtime-arg".into(), option.into()]);
    }
    for (file, location) in bcp.split(':').zip(locations.split(':')) {
        args.extend([format!("--dex-file={file}").into(), format!("--dex-location={location}").into()]);
    }
    let to = i.to.join("arm64");
    args.extend([
        format!("--image={}", to.join("boot.art").display()).into(),
        format!("--oat-file={}", to.join("boot.oat").display()).into(),
        format!("--oat-location={}", i.to.join("boot.oat").display()).into(),
        format!("--base={:#x}", i.address).into(),
        "--instruction-set=arm64".into(),
        "--no-watch-dog".into(),
        format!("--android-root={}", i.runtime.join(i.build.roots[0]).display()).into(),
        "--compiler-filter=speed-profile".into(),
        format!("--profile-file={}", i.profile.display()).into(),
        "-j2".into(),
    ]);
    Launch { program: i.runtime.join(COMPILER), args, env: environment(i.runtime, i.build, i.data_dir) }
}

/// What an app's own compiled code is made from. It fits every APK with the same dex, whatever else is in it.
#[derive(Clone, Copy, Debug)]
pub struct AppCode<'a> {
    pub runtime: &'a Path,
    pub build: &'static Build,
    /// As [`Input::boot_dir`], [`Input::framework`] and [`Input::image`] of the runs that will use it: it is for these alone.
    pub boot_dir: Option<&'a Path>,
    pub framework: Option<&'a Framework>,
    pub image: &'a Path,
    pub data_dir: &'a Path,
    pub apk: &'a Path,
    /// Which of its classes and methods a start needs, as ART recorded them ([`record_app_profile`]). The rest stays as
    /// dex: ART here copies compiled code into each process's memory.
    pub profile: &'a Path,
    /// Where `<the APK's name>.odex` and `.vdex` go: a directory, which exists.
    pub to: &'a Path,
}

/// The compiler's command line for an app's code, on two threads as [`compile_image`]'s. None when the APK has no name.
pub fn compile_app(c: &AppCode<'_>) -> Option<Launch> {
    let (bcp, locations) = boot_classpath(c.runtime, c.build, c.boot_dir, c.framework);
    let mut args: Vec<OsString> = Vec::new();
    // An image leaves no room for a larger heap below it.
    for option in
        ["-Xms64m".to_owned(), "-Xmx512m".into(), format!("-Xbootclasspath:{bcp}"), format!("-Xbootclasspath-locations:{locations}")]
    {
        args.extend(["--runtime-arg".into(), option.into()]);
    }
    let odex = c.to.join(c.apk.file_name()?).with_extension("odex");
    args.extend([
        format!("--boot-image={}", c.image.display()).into(),
        format!("--dex-file={}", c.apk.display()).into(),
        // By name alone, so that it fits the APK wherever it is.
        format!("--dex-location={}", c.apk.file_name()?.display()).into(),
        format!("--oat-file={}", odex.display()).into(),
        format!("--oat-location={}", odex.display()).into(),
        "--class-loader-context=PCL[]".into(),
        "--instruction-set=arm64".into(),
        "--no-watch-dog".into(),
        format!("--android-root={}", c.runtime.join(c.build.roots[0]).display()).into(),
        "--compiler-filter=speed-profile".into(),
        format!("--profile-file={}", c.profile.display()).into(),
        "-j2".into(),
    ]);
    Some(Launch { program: c.runtime.join(COMPILER), args, env: environment(c.runtime, c.build, c.data_dir) })
}

/// The options that make ART record, in the file at `to` (which exists, and is empty), what of the boot classpath a run
/// uses: written 0.7 s after the start and at most every 0.3 s from then on.
pub fn record_profile(to: &Path) -> Vec<OsString> {
    let mut args = record_app_profile(to);
    args.push("-Xps-profile-boot-class-path".into());
    args
}

/// [`record_profile`]'s, for what a run uses of the files on its own class path instead.
pub fn record_app_profile(to: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-Xjitsaveprofilinginfo".into(), format!("-Xps-profile-path:{}", to.display()).into()];
    args.extend(
        ["-Xps-min-first-save-ms:700", "-Xps-min-save-period-ms:300", "-Xps-min-methods-to-save:1", "-Xps-min-classes-to-save:1"]
            .map(OsString::from),
    );
    args
}

/// What an input file is to ART.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    /// A raw `.dex` file.
    Dex,
    /// A jar or APK that holds `classes.dex` (and `classesN.dex`).
    Archive,
    /// A zip with no code of any kind: resources the tests read.
    Resources,
}

/// Whether the file called `name`, whose first bytes are `head` and whose archive entries `entries`
/// lists (called only for a zip), is something ART can load: a dex file, or a zip with dex in
/// it, or with nothing to load. A zip of Java class files is refused with the fix, since ART would find nothing in it.
pub fn classify_input(name: &str, head: &[u8], entries: impl FnOnce() -> Vec<String>) -> Result<InputKind, String> {
    if head.starts_with(b"dex\n") {
        return Ok(InputKind::Dex);
    }
    if head.starts_with(b"PK\x03\x04") {
        let entries = entries();
        let dex = |e: &String| {
            !e.contains('/')
                && e.strip_prefix("classes").and_then(|r| r.strip_suffix(".dex")).is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
        };
        if entries.iter().any(dex) {
            return Ok(InputKind::Archive);
        }
        if entries.iter().any(|e| e.ends_with(".class")) {
            return Err(format!(
                "{name} holds Java class files, not dex: ART can't load them. Run it through D8 first (d8 --min-api 35 --output out.jar {name}), \
                 which also desugars what the runtime lacks"
            ));
        }
        return Ok(InputKind::Resources);
    }
    Err(format!("{name} is neither a dex file nor a jar or APK holding classes.dex"))
}

/// The jar paths a `bootclasspath.pb` names (a protobuf: the paths are its printable strings),
/// in the order they appear: every `/system/...jar` and `/apex/...jar`. The path becomes a file on
/// this host, so one with an empty, `.` or `..` segment is not a jar path.
pub fn boot_paths(pb: &[u8]) -> Vec<String> {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-');
    let mut out = Vec::new();
    let mut i = 0;
    while i < pb.len() {
        let rest = &pb[i..];
        if !(rest.starts_with(b"/system/") || rest.starts_with(b"/apex/")) {
            i += 1;
            continue;
        }
        let run = rest.iter().take_while(|b| allowed(**b)).count();
        // The longest prefix of the run that ends in `.jar`.
        let run_bytes = &rest[..run];
        match run_bytes.windows(4).rposition(|w| w == b".jar") {
            Some(at) => {
                let path = String::from_utf8_lossy(&run_bytes[..at + 4]).into_owned();
                if path[1..].split('/').all(is_file_name) {
                    out.push(path);
                }
                i += at + 4;
            }
            None => i += run.max(1),
        }
    }
    out
}

/// The physical cores behind a Linux host's logical CPUs, from each CPU's
/// `topology/thread_siblings_list` (`0,2` or `0-1`): threads of one core list the same siblings.
pub fn physical_cores(siblings: &[String]) -> Option<usize> {
    let cores: std::collections::BTreeSet<&str> = siblings.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    (!cores.is_empty()).then_some(cores.len())
}

/// Whether an image's file or APEX name is one plain name, safe to make a file of on this host.
pub fn is_file_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'@' | b'+'))
}

/// The package name in an `apex_manifest.pb` (field 1, a string), which is the APEX's directory
/// under `/apex`: its file may be called otherwise (`com.google.android.art.apex` holds
/// `com.android.art`).
pub fn apex_name(manifest: &[u8]) -> Option<String> {
    let len = usize::from(*manifest.get(1).filter(|n| **n < 0x80)?);
    let name = std::str::from_utf8(manifest.get(2..2 + len)?).ok()?;
    (manifest[0] == 0x0a && is_file_name(name)).then(|| name.to_owned())
}

/// The image's boot classpath in the order a device uses: ART's fragment first, then the
/// system's, then each other APEX's, each path once.
pub fn image_boot_jars(art: Option<&[u8]>, system: Option<&[u8]>, apexes: &[&[u8]]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for pb in art.into_iter().chain(system).chain(apexes.iter().copied()) {
        for p in boot_paths(pb) {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// Whether the host runtime brings this boot jar itself: its own libcore (ART's APEX) and the
/// ICU and Conscrypt builds its boot image covers stay, and the image's copies are left out.
pub fn runtime_has(device_path: &str) -> bool {
    device_path.starts_with("/apex/com.android.art/") || device_path.ends_with("/core-icu4j.jar") || device_path.ends_with("/conscrypt.jar")
}

/// Where an image's boot jar `device_path` lies under the directory its files were extracted to:
/// `/system/...` stays under `system/`, `/apex/<name>/javalib/x.jar` under `apex/`.
pub fn extracted_path(root: &Path, device_path: &str) -> PathBuf {
    root.join(device_path.trim_start_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_framework() -> Framework {
        Framework {
            boot_jars: vec![
                ("/system/framework/framework.jar".into(), PathBuf::from("/fw/system/framework/framework.jar")),
                (
                    "/apex/com.android.wifi/javalib/framework-wifi.jar".into(),
                    PathBuf::from("/fw/apex/com.android.wifi/javalib/framework-wifi.jar"),
                ),
            ],
            native_lib: "/ll/data/linux/lib64/libandroid_runtime.so".into(),
            icu_data: "/ll/data/icu/icudt75l.dat".into(),
            keyboard: "/ll/data/keyboards/Generic.kcm".into(),
            build_prop: "/fw/system/build.prop".into(),
            fonts: "/ll/data/fonts".into(),
            profile: ApiProfile {
                api: 35,
                layoutlib: "15.0.1",
                native_lib: "data/linux/lib64/libandroid_runtime.so",
                image_abi: "x86_64",
                core_native_classes: &["android.os.Parcel", "android.util.Log"],
                graphics_native_classes: &["android.graphics.Graphics"],
                plain_jni_classes: &[],
                real_critical: &[],
                own_native_classes: &[],
            },
        }
    }

    fn arg(l: &Launch, prefix: &str) -> Option<String> {
        l.args.iter().filter_map(|a| a.to_str()).find(|a| a.starts_with(prefix)).map(str::to_owned)
    }

    #[test]
    fn two_hosts_have_a_runtime_and_the_others_are_told_why_not() {
        assert_eq!(build_for("linux", "x86_64"), Ok(&LINUX_X86_64));
        assert_eq!(build_for("macos", "aarch64"), Ok(&MACOS_ARM64));
        for (os, arch) in [("linux", "aarch64"), ("windows", "x86_64"), ("macos", "x86_64")] {
            let why = build_for(os, arch).expect_err("unsupported");
            assert!(why.contains("Linux x86_64 and Apple silicon Macs only") && why.contains(os) && why.contains(arch), "{why}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_runtime_with_no_boot_image_starts_from_its_boot_jar() {
        let l = launch(&Input {
            runtime: Path::new("/rt"),
            build: &MACOS_ARM64,
            boot_dir: None,
            image: None,
            options: &[],
            data_dir: Path::new("/data"),
            classpath: &[PathBuf::from("/x/t.jar")],
            framework: None,
            runner_args: &[],
        });
        assert_eq!(l.program, Path::new("/rt/bin/dalvikvm64"));
        assert_eq!(arg(&l, "-Xbootclasspath:").as_deref(), Some("-Xbootclasspath:/rt/framework/core-all.jar"));
        assert_eq!(arg(&l, "-Xbootclasspath-locations:").as_deref(), Some("-Xbootclasspath-locations:/rt/framework/core-all.jar"));
        assert!(arg(&l, "-Ximage:").is_none() && arg(&l, "-Xnoimage-dex2oat").is_some(), "{:?}", l.args);
        let get = |k: &str| l.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.to_string_lossy().into_owned());
        assert_eq!(get("ANDROID_ROOT").as_deref(), Some("/rt/root/system"));
        assert_eq!(get("ANDROID_TZDATA_ROOT").as_deref(), Some("/rt/root/tzdata"));
        assert_eq!(get("LD_LIBRARY_PATH"), None, "its libraries find each other");
    }

    #[cfg(unix)]
    #[test]
    fn an_image_made_here_is_started_from_where_it_was_made_for() {
        let l = launch(&Input {
            runtime: Path::new("/rt"),
            build: &MACOS_ARM64,
            boot_dir: Some(Path::new("/copies")),
            image: Some(Path::new("/images/k-1/boot.art")),
            options: &["-Xmore".into()],
            data_dir: Path::new("/data"),
            classpath: &[],
            framework: None,
            runner_args: &[],
        });
        assert_eq!(arg(&l, "-Ximage:").as_deref(), Some("-Ximage:/images/k-1/boot.art"));
        assert!(arg(&l, "-Xnorelocate").is_some() && arg(&l, "-Xnoimage-dex2oat").is_none(), "{:?}", l.args);
        let at = |a: &str| l.args.iter().position(|x| x == a);
        assert!(at("-Xmore").is_some() && at("-Xmore") < at("-cp"), "{:?}", l.args);
        let c = compile_image(&Image {
            runtime: Path::new("/rt"),
            build: &MACOS_ARM64,
            boot_dir: Some(Path::new("/copies")),
            framework: None,
            data_dir: Path::new("/data"),
            profile: Path::new("/work/boot.prof"),
            to: Path::new("/images/k-1"),
            address: 0x7100_0000,
        });
        assert_eq!(c.program, Path::new("/rt/bin/dex2oat"));
        // The same jars under the same names, or ART refuses the image.
        assert_eq!(arg(&c, "-Xbootclasspath:"), arg(&l, "-Xbootclasspath:"));
        assert_eq!(arg(&c, "-Xbootclasspath-locations:"), arg(&l, "-Xbootclasspath-locations:"));
        assert_eq!(arg(&c, "--dex-location=").as_deref(), Some("--dex-location=/copies/core-all.jar"));
        assert_eq!(arg(&c, "--image=").as_deref(), Some("--image=/images/k-1/arm64/boot.art"));
        assert_eq!(arg(&c, "--base=").as_deref(), Some("--base=0x71000000"));
    }

    #[test]
    fn an_image_has_a_place_with_room_on_both_sides() {
        let all: std::collections::BTreeSet<u32> =
            (0..1000u64).map(|n| image_address(n.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 7)).collect();
        assert!(all.len() > 900, "{}", all.len());
        assert!(all.iter().all(|a| (0x5000_0000..0x7000_0000).contains(a) && a % IMAGE_STEP == 0), "{all:x?}");
        assert_eq!(image_address(u64::MAX), image_address(8191));
    }

    // The runtime is Linux's, so are its paths: joined on Windows they have a backslash.
    #[cfg(unix)]
    #[test]
    fn copies_stand_in_for_the_boot_jars_a_start_reads_and_for_no_others() {
        let bcp = |build| boot_classpath(Path::new("/rt"), build, Some(Path::new("/copies")), None);
        let own = "/copies/core-all.jar".to_owned();
        assert_eq!(bcp(&MACOS_ARM64), (own.clone(), own));
        assert_eq!(bcp(&LINUX_X86_64), boot_classpath(Path::new("/rt"), &LINUX_X86_64, None, None), "its boot image names its jars");
    }

    #[cfg(unix)]
    #[test]
    fn the_jvm_profile_boots_on_the_runtimes_own_libcore_with_the_recorded_locations() {
        let l = launch(&Input {
            runtime: Path::new("/rt"),
            build: &LINUX_X86_64,
            boot_dir: None,
            image: None,
            options: &[],
            data_dir: Path::new("/data"),
            classpath: &[PathBuf::from("/x/runner.dex"), PathBuf::from("/x/tests.jar")],
            framework: None,
            runner_args: &["--results".into(), "/r.jsonl".into()],
        });
        assert_eq!(l.program, Path::new("/rt/bin/dalvikvm64"));
        let bcp = arg(&l, "-Xbootclasspath:").expect("bcp");
        let loc = arg(&l, "-Xbootclasspath-locations:").expect("locations");
        assert!(bcp.starts_with("-Xbootclasspath:/rt/apex/com.android.art/javalib/core-oj.jar:"), "{bcp}");
        assert!(bcp.ends_with("/rt/apex/com.android.conscrypt/javalib/conscrypt.jar"), "{bcp}");
        assert!(loc.starts_with("-Xbootclasspath-locations:out/host/linux-x86/apex/com.android.art/javalib/core-oj.jar:"), "{loc}");
        assert_eq!(bcp.matches(':').count(), 7, "seven jars: {bcp}");
        assert!(l.args.iter().take_while(|a| *a != "-cp").any(|a| a == NO_JVM_CONSCRYPT), "a flag of the runtime's, before the class path");
        assert_eq!(loc.matches(':').count(), 7, "{loc}");
        assert_eq!(arg(&l, "-Ximage:").as_deref(), Some("-Ximage:/rt/apex/art_boot_images/javalib/boot.art"));
        assert!(arg(&l, "-Dcore_native_classes").is_none(), "no framework flags");
        let after: Vec<&str> = l.args.iter().filter_map(|a| a.to_str()).skip_while(|a| *a != "-cp").collect();
        assert_eq!(after, ["-cp", "/x/runner.dex:/x/tests.jar", "SimeeRunner", "--results", "/r.jsonl"]);
    }

    // The runtime is Linux's, so are its paths: joined on Windows they have a backslash.
    #[cfg(unix)]
    #[test]
    fn the_environment_names_the_runtimes_directories() {
        let l = launch(&Input {
            runtime: Path::new("/rt"),
            build: &LINUX_X86_64,
            boot_dir: None,
            image: None,
            options: &[],
            data_dir: Path::new("/data"),
            classpath: &[],
            framework: None,
            runner_args: &[],
        });
        let get = |k: &str| l.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.to_string_lossy().into_owned());
        assert_eq!(get("ANDROID_DATA").as_deref(), Some("/data"));
        assert_eq!(get("ANDROID_ROOT").as_deref(), Some("/rt"));
        assert_eq!(get("ANDROID_ART_ROOT").as_deref(), Some("/rt/com.android.art"));
        assert_eq!(get("ANDROID_I18N_ROOT").as_deref(), Some("/rt/com.android.i18n"));
        assert_eq!(get("ANDROID_TZDATA_ROOT").as_deref(), Some("/rt/com.android.tzdata"));
        assert_eq!(get("LD_LIBRARY_PATH").as_deref(), Some("/rt/lib64"));
    }

    #[test]
    fn a_framework_adds_the_images_jars_after_libcore_and_the_runners_loading_flags() {
        let f = sample_framework();
        let l = launch(&Input {
            runtime: Path::new("/rt"),
            build: &LINUX_X86_64,
            boot_dir: None,
            image: None,
            options: &[],
            data_dir: Path::new("/data"),
            classpath: &[PathBuf::from("/x/t.jar")],
            framework: Some(&f),
            runner_args: &["--results".into(), "/r".into()],
        });
        let bcp = arg(&l, "-Xbootclasspath:").expect("bcp");
        assert!(bcp.contains(":/fw/system/framework/framework.jar:/fw/apex/com.android.wifi/javalib/framework-wifi.jar"), "{bcp}");
        // The image's jars are their own recorded locations; libcore's are the build's.
        let loc = arg(&l, "-Xbootclasspath-locations:").expect("loc");
        assert!(loc.ends_with(":/fw/system/framework/framework.jar:/fw/apex/com.android.wifi/javalib/framework-wifi.jar"), "{loc}");
        assert_eq!(arg(&l, "-Dcore_native_classes=").as_deref(), Some("-Dcore_native_classes=android.os.Parcel,android.util.Log"));
        assert_eq!(arg(&l, "-Dgraphics_native_classes=").as_deref(), Some("-Dgraphics_native_classes=android.graphics.Graphics"));
        assert_eq!(arg(&l, "-Dicu.data.path=").as_deref(), Some("-Dicu.data.path=/ll/data/icu/icudt75l.dat"));
        let after: Vec<&str> = l.args.iter().filter_map(|a| a.to_str()).skip_while(|a| *a != "SimeeRunner").collect();
        assert_eq!(
            after[..7],
            [
                "SimeeRunner",
                "--native-lib",
                "/ll/data/linux/lib64/libandroid_runtime.so",
                "--props",
                "/fw/system/build.prop",
                "--fonts",
                "/ll/data/fonts"
            ]
        );
        assert_eq!(after[7..], ["--results", "/r"]);
    }

    #[test]
    fn only_a_runtimes_own_api_level_has_a_profile_and_the_others_say_what_they_need() {
        for (build, api) in [(&LINUX_X86_64, 35), (&MACOS_ARM64, 36)] {
            assert_eq!(build.api_profile(api).expect("its own").api, api);
            let new = build.api_profile(api + 1).expect_err("newer");
            assert!(new.contains("needs a newer host ART") && new.contains(&format!("API {api} here")), "{new}");
            let old = build.api_profile(api - 1).expect_err("older");
            assert!(old.contains("older than"), "{old}");
        }
    }

    #[test]
    fn a_profile_names_each_class_once_and_only_simees_own_natives_need_its_library() {
        for build in [&LINUX_X86_64, &MACOS_ARM64] {
            let p = build.profile;
            let mut all = [p.core_native_classes, p.graphics_native_classes, p.own_native_classes].concat();
            assert_eq!(p.graphics_native_classes.last(), Some(&"android.graphics.Graphics"), "its registration reads the others");
            let n = all.len();
            all.sort_unstable();
            all.dedup();
            assert_eq!(all.len(), n, "API {}", p.api);
            assert_eq!(p.own_native_classes.is_empty(), build.natives.is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn simees_natives_load_after_layoutlibs_with_the_classes_they_are_for() {
        let mut f = sample_framework();
        f.profile = API_36_MACOS;
        let l = launch(&Input {
            runtime: Path::new("/rt"),
            build: &MACOS_ARM64,
            boot_dir: None,
            image: None,
            options: &[],
            data_dir: Path::new("/data"),
            classpath: &[],
            framework: Some(&f),
            runner_args: &[],
        });
        let own = arg(&l, "-Dsimee_native_classes=").expect("the classes");
        assert!(own.contains("android.os.Parcel,") && own.ends_with("android.os.Trace"), "{own}");
        let libs: Vec<&str> =
            l.args.iter().filter_map(|a| a.to_str()).skip_while(|a| *a != "SimeeRunner").skip(1).step_by(2).take(3).collect();
        assert_eq!(libs, ["--native-lib", "--native-lib", "--props"]);
        assert!(l.args.iter().any(|a| a == "/rt/lib/libsimee_natives.dylib"));
    }

    #[test]
    fn the_file_lists_name_what_a_run_loads() {
        for build in [&LINUX_X86_64, &MACOS_ARM64] {
            assert!(build.files.contains(&"bin/dalvikvm64"));
            assert!(build.files.iter().chain(build.dirs).all(|f| !f.starts_with('/') && !f.contains("..")));
            assert!(build.files.windows(2).all(|w| w[0] != w[1]));
            let held = |p: &str| build.files.contains(&p) || build.dirs.iter().any(|d| p.starts_with(&format!("{d}/")));
            assert!(build.boot_jars.iter().all(|j| held(j)), "{}", build.release);
        }
        // An install keeps these files alone, and without its compiler a runtime makes no boot image.
        assert!(MACOS_ARM64.files.contains(&COMPILER));
        let real = LINUX_X86_64.files.iter().find(|f| f.ends_with("/boot.art")).expect("the image's file");
        assert_eq!(
            Some(real.replace("/x86_64/", "/").as_str()),
            LINUX_X86_64.boot_image,
            "the location is the file without its ISA directory"
        );
    }

    #[test]
    fn inputs_are_dex_or_a_zip_with_dex_and_a_zip_of_classes_says_to_run_d8() {
        assert_eq!(classify_input("a.dex", b"dex\n039\0", || unreachable!("not a zip")), Ok(InputKind::Dex));
        let zip = b"PK\x03\x04rest";
        assert_eq!(classify_input("a.jar", zip, || vec!["META-INF/MANIFEST.MF".into(), "classes.dex".into()]), Ok(InputKind::Archive));
        assert_eq!(classify_input("a.apk", zip, || vec!["classes2.dex".into(), "AndroidManifest.xml".into()]), Ok(InputKind::Archive));
        let classes = classify_input("t.jar", zip, || vec!["a/B.class".into(), "META-INF/services/x".into()]).expect_err("classes");
        assert!(classes.contains("Java class files, not dex") && classes.contains("D8") && classes.contains("t.jar"), "{classes}");
        assert_eq!(classify_input("e.zip", zip, || vec!["hello.txt".into()]), Ok(InputKind::Resources));
        assert!(classify_input("x.txt", b"hello", Vec::new).expect_err("text").contains("neither a dex file"));
        // classes.dex in a subdirectory isn't the one ART loads.
        assert_eq!(classify_input("n.jar", zip, || vec!["nested/classes.dex".into()]), Ok(InputKind::Resources));
    }

    #[test]
    fn boot_paths_come_out_of_a_protobuf_in_order() {
        // Two entries: a path string behind its length byte and a field tag after it.
        let mut pb = Vec::new();
        for p in [
            "/apex/com.android.art/javalib/core-oj.jar",
            "/system/framework/framework.jar",
            "/apex/com.android.wifi/javalib/framework-wifi.jar",
        ] {
            pb.extend([0x0a, p.len() as u8 + 2, 0x0a, p.len() as u8]);
            pb.extend(p.as_bytes());
            pb.extend([0x10, 0x01]);
        }
        assert_eq!(
            boot_paths(&pb),
            [
                "/apex/com.android.art/javalib/core-oj.jar",
                "/system/framework/framework.jar",
                "/apex/com.android.wifi/javalib/framework-wifi.jar"
            ]
        );
        assert!(boot_paths(b"/system/framework/framework.apk").is_empty(), "only jars");
        assert!(boot_paths(&[0xff, 0x00, b'/', b's']).is_empty());
    }

    #[test]
    fn the_images_classpath_puts_arts_fragment_first_and_names_each_jar_once() {
        let art = b"\x0a/apex/com.android.art/javalib/core-oj.jar\x10\x01";
        let system = b"\x0a/system/framework/framework.jar\x10\x01\x0a/apex/com.android.art/javalib/core-oj.jar\x10\x01";
        let wifi = b"\x0a/apex/com.android.wifi/javalib/framework-wifi.jar\x10\x01";
        let jars = image_boot_jars(Some(art), Some(system), &[wifi]);
        assert_eq!(
            jars,
            [
                "/apex/com.android.art/javalib/core-oj.jar",
                "/system/framework/framework.jar",
                "/apex/com.android.wifi/javalib/framework-wifi.jar"
            ]
        );
        assert!(runtime_has(&jars[0]) && !runtime_has(&jars[1]));
        assert!(
            runtime_has("/apex/com.android.i18n/javalib/core-icu4j.jar")
                && runtime_has("/apex/com.android.conscrypt/javalib/conscrypt.jar")
        );
        assert_eq!(extracted_path(Path::new("/fw"), "/system/framework/framework.jar"), Path::new("/fw/system/framework/framework.jar"));
    }

    #[test]
    fn a_path_out_of_an_image_never_leaves_its_directory() {
        assert_eq!(boot_paths(b"\x0a/system/../../etc/x.jar\x0a/apex//a.jar\x0a/system/framework/ok.jar"), ["/system/framework/ok.jar"]);
        for bad in ["", ".", "..", "a/b", "a\\b", "a\0"] {
            assert!(!is_file_name(bad), "{bad:?}");
        }
        assert!(is_file_name("com.android.art") && is_file_name("framework-wifi.jar"));
    }

    #[test]
    fn an_apex_is_named_by_its_manifest() {
        assert_eq!(apex_name(b"\x0a\x0fcom.android.art\x10\x01").as_deref(), Some("com.android.art"));
        for bad in [&b""[..], b"\x0a", b"\x0a\x7fshort", b"\x0a\x03a/b", b"\x0a\x02..", b"\x12\x01a", b"\x0a\xff\xff"] {
            assert_eq!(apex_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn threads_of_one_core_count_once() {
        let cpus = |l: &[&str]| l.iter().map(|s| format!("{s}\n")).collect::<Vec<_>>();
        assert_eq!(physical_cores(&cpus(&["0-1", "0-1", "2-3", "2-3"])), Some(2), "4 vCPUs of a hosted runner");
        assert_eq!(physical_cores(&cpus(&["0", "1", "2"])), Some(3), "no SMT");
        assert_eq!(physical_cores(&cpus(&[""])), None);
    }
}
