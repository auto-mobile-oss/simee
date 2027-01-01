use std::io::Write as _;

use sim_core::scratch::Scratch;

use super::*;

/// The program's sources in the order `app/build.sh` reads them, the shrinker's rules and the test's app.
const SOURCES: &[&str] = &[
    include_str!("../app/src/App.kt"),
    include_str!("../app/src/Broadcasts.kt"),
    include_str!("../app/src/Changes.kt"),
    include_str!("../app/src/Codecs.kt"),
    include_str!("../app/src/Dump.kt"),
    include_str!("../app/src/Fake.kt"),
    include_str!("../app/src/Fed.kt"),
    include_str!("../app/src/HostApp.kt"),
    include_str!("../app/src/Keys.kt"),
    include_str!("../app/src/Live.kt"),
    include_str!("../app/src/Natives.kt"),
    include_str!("../app/src/Numbers.kt"),
    include_str!("../app/src/Online.kt"),
    include_str!("../app/src/PageSettings.kt"),
    include_str!("../app/src/Pending.kt"),
    include_str!("../app/src/Permissions.kt"),
    include_str!("../app/src/Platform.kt"),
    include_str!("../app/src/Properties.kt"),
    include_str!("../app/src/Reflect.kt"),
    include_str!("../app/src/Running.kt"),
    include_str!("../app/src/Sample.kt"),
    include_str!("../app/src/Screen.kt"),
    include_str!("../app/src/Services.kt"),
    include_str!("../app/src/Shared.kt"),
    include_str!("../app/src/Sounds.kt"),
    include_str!("../app/src/Spans.kt"),
    include_str!("../app/src/Stack.kt"),
    include_str!("../app/src/StoodIn.kt"),
    include_str!("../app/src/Surfaces.kt"),
    include_str!("../app/src/WebView.kt"),
    include_str!("../app/src/Windows.kt"),
    include_str!("../app/keep.txt"),
    include_str!("../app/fixture/Apart.kt"),
    include_str!("../app/fixture/Asking.kt"),
    include_str!("../app/fixture/Back.kt"),
    include_str!("../app/fixture/Broadcasts.kt"),
    include_str!("../app/fixture/Browsing.kt"),
    include_str!("../app/fixture/Drawing.kt"),
    include_str!("../app/fixture/Filming.kt"),
    include_str!("../app/fixture/Granted.kt"),
    include_str!("../app/fixture/JavaGl.kt"),
    include_str!("../app/fixture/Keeping.kt"),
    include_str!("../app/fixture/Loading.kt"),
    include_str!("../app/fixture/Moving.kt"),
    include_str!("../app/fixture/Native.kt"),
    include_str!("../app/fixture/Numbers.kt"),
    include_str!("../app/fixture/Online.kt"),
    include_str!("../app/fixture/OpenGl.kt"),
    include_str!("../app/fixture/Playing.kt"),
    include_str!("../app/fixture/Shaping.kt"),
    include_str!("../app/fixture/Sharing.kt"),
    include_str!("../app/fixture/Showing.kt"),
    include_str!("../app/fixture/Sounding.kt"),
    include_str!("../app/fixture/Turning.kt"),
];

/// What an app's own OpenGL needs of the renderer's folder are the host's libraries: ANGLE's two, and SwiftShader's under them.
#[test]
fn the_renderers_libraries_are_the_hosts() {
    let suffix = if cfg!(target_os = "macos") { ".dylib" } else { ".so" };
    assert_eq!(
        OPENGL.map(|f| f.strip_suffix(suffix).map(str::to_owned)),
        ["libEGL", "libGLESv2", "libvk_swiftshader"].map(|f| Some(f.to_owned()))
    );
}

#[test]
fn the_dex_is_built_from_the_sources_beside_it() {
    let sha: String = Sha256::digest(SOURCES.concat().as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        sha,
        include_str!("../app/HostApp.sha256").trim(),
        "app/src changed (or a file was added there and not here): run crates/emu-hostart/app/build.sh and commit the dex"
    );
}

#[test]
fn the_dex_holds_the_program_and_little_of_the_kotlin_library() {
    assert!(DEX.starts_with(b"dex\n03"), "magic: {:?}", &DEX[..8]);
    let has = |needle: &[u8]| DEX.windows(needle.len()).any(|w| w == needle);
    assert!(has(b"Lsimee/host/HostApp;") && has(b"Lsimee/host/Natives;"));
    assert!(DEX.len() < 1 << 20, "R8 leaves out what nothing uses: {} bytes", DEX.len());
}

#[test]
fn every_native_the_program_declares_is_in_the_c_file() {
    let natives = include_str!("../app/src/Natives.kt");
    let declared: Vec<&str> = natives.split("external fun ").skip(1).filter_map(|s| s.split('(').next()).collect();
    assert!(declared.len() >= 9, "{declared:?}");
    for name in declared {
        // The two that stay unregistered show what an unregistered native looks like.
        let here = NATIVE.contains(&format!("Java_simee_host_Natives_{name}("));
        // These are `emu-elfload`'s.
        assert_eq!(
            here,
            !name.starts_with("missing")
                && ![
                    "loader",
                    "ready",
                    "proc",
                    "threadId",
                    "systemFonts",
                    "network",
                    "dns",
                    "dnsAddresses",
                    "dnsAsk",
                    "activities",
                    "openGl",
                    "openGlClasses",
                    "glContext",
                    "film",
                    "filmless",
                    "filmGone"
                ]
                .contains(&name),
            "{name}"
        );
    }
}

#[test]
fn an_app_may_read_the_images_shared_libraries() {
    let dir = Scratch::new("emu-hostart-app-shared");
    for name in ["framework.jar", "framework-res.apk", "org.apache.http.legacy.jar", "a.b.jar", "a.b.xml"] {
        std::fs::write(dir.path().join(name), "").expect("a file");
    }
    let found = shared_libraries(&dir.path().join("framework-res.apk"));
    assert_eq!(found, ["a.b.jar", "org.apache.http.legacy.jar"].map(|n| dir.path().join(n)));
}

#[test]
fn both_halves_name_the_same_screen() {
    let services = include_str!("../app/src/Services.kt");
    use sim_core::host_app::{DPI, HEIGHT, WIDTH};
    for (name, n) in [("WIDTH", WIDTH), ("HEIGHT", HEIGHT), ("DPI", DPI)] {
        assert!(services.contains(&format!("const val {name} = {n}\n")), "{name}");
    }
}

#[test]
fn an_apks_libraries_are_listed_once_whatever_the_abi() {
    let dir = Scratch::new("emu-hostart-app-libs");
    let apk = dir.join("a.apk");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&apk).expect("file"));
    // This host's ABI and the other one's.
    let other = if ABI == "x86_64" { "arm64-v8a" } else { "x86_64" };
    let (ours_z, other_z, other_a) = (format!("lib/{ABI}/libz.so"), format!("lib/{other}/libz.so"), format!("lib/{other}/liba.so"));
    for name in ["classes.dex", &ours_z, &other_z, &other_a, "lib/readme.txt", "assets/lib/x/libn.so"] {
        zip.start_file(name, zip::write::SimpleFileOptions::default()).expect("entry");
        zip.write_all(b"x").expect("bytes");
    }
    zip.finish().expect("zip");
    assert_eq!(not_loaded_with(false, &apk).expect("reads"), ["liba.so", "libz.so"]);
    assert_eq!(not_loaded_with(true, &apk).expect("reads"), ["liba.so"], "there is a libz.so for this host");
    std::fs::write(&apk, "no zip").expect("file");
    assert!(not_loaded(&apk).expect_err("not a zip").to_string().contains("not an APK"));
}

#[cfg(unix)]
mod on_unix {
    use sim_core::host_app;
    use sim_core::host_art::LINUX_X86_64;
    use sim_core::script::write_script;

    use super::*;
    use crate::runtime::tests::fake_runtime;

    #[test]
    fn the_native_half_is_built_once_and_a_failure_shows_what_the_compiler_said() {
        let dir = Scratch::new("emu-hostart-app-native");
        let cc = dir.join("cc");
        write_script(&cc, "echo 'hostapp.c:1: no such header' >&2; exit 1\n");
        let e = native(&dir.join("cache"), &|| Ok(cc.clone()), &|| false).expect_err("fails").to_string();
        assert!(e.contains("no such header"), "{e}");
        write_script(&cc, "echo ran >> \"$(dirname \"$0\")/runs\"\nwhile [ \"$1\" != -o ]; do shift; done\necho built > \"$2\"\n");
        let made = native(&dir.join("cache"), &|| Ok(cc.clone()), &|| false).expect("builds");
        assert_eq!(native(&dir.join("cache"), &|| panic!("it is there"), &|| false).expect("kept"), made);
        assert_eq!(std::fs::read_to_string(dir.join("runs")).expect("runs"), "ran\nran\n", "the C file and the shaper");
        assert!(made.shaper.is_file());
        for name in LOADED_BY_NAME {
            assert!(made.dir.join(format!("lib{name}.{EXTENSION}")).is_file(), "{name}");
        }
        assert_eq!(std::fs::read(made.dir.join(LOADER_FILE)).ok().as_deref(), LOADER);
    }

    /// The real source with this host's compiler, when it has one.
    #[test]
    fn the_c_file_builds_here() {
        let Ok(cc) = find_compiler() else { return eprintln!("skipped: no C compiler") };
        let dir = Scratch::new("emu-hostart-app-cc");
        native(&dir, &|| Ok(cc.clone()), &|| false).expect("builds");
    }

    fn framework() -> Framework {
        Framework {
            boot_jars: vec![("/system/framework/framework.jar".into(), "/fw/framework.jar".into())],
            native_lib: "/ll/libandroid_runtime.so".into(),
            icu_data: "/ll/icu.dat".into(),
            keyboard: "/ll/Generic.kcm".into(),
            build_prop: "/fw/build.prop".into(),
            fonts: "/ll/fonts".into(),
            profile: *LINUX_X86_64.profile,
        }
    }

    #[test]
    fn a_run_hands_the_program_its_files_and_reads_what_it_wrote() {
        let dir = Scratch::new("emu-hostart-app-run");
        fake_runtime(&dir);
        write_script(
            &dir.join("bin/dalvikvm64"),
            r#"while [ "$1" != --results ]; do shift; done
R=$2
while [ "$1" != --main ]; do shift; done
printf '%s\n' "$@" > args
cp "$8" given-steps
cp "${10}" given-reviewed
echo '{"event":"started","package":"a.b","activity":"a.b.Main","ms":3,"stood_in":[]}' >> "$R"
echo '{"event":"step","ok":true}' >> "$R"
echo '{"event":"done"}' >> "$R"
"#,
        );
        let runtime = Runtime::at(&*dir, &LINUX_X86_64).expect("runtime");
        let apk = signed_app(&dir);
        let resources = system(&dir);
        let (work, native) =
            (dir.join("work"), Native { dir: dir.join("native"), library: dir.join("native/libhostapp.so"), shaper: PathBuf::new() });
        let out = run(&Request {
            host: Host {
                runtime: &runtime,
                framework: &framework(),
                resources: &resources,
                native: &native,
                opengl: None,
                codecs: None,
                image: None,
                sandbox: None,
                canceled: &|| false,
            },
            stubs: Path::new("/x/missing.so"),
            work: &work,
            apk: &apk,
            activity: None,
            steps: &[Step::Screenshot(Some("/elsewhere.png".into()))],
            grant: &[],
            animations: true,
            online: None,
            shape: None,
            dns: None,
            strict: Some("service a.B.c\n"),
            live: None,
            fed: None,
            code: None,
            limits: Limits { timeout: Duration::from_secs(20), output: 1024, on_start: &|_| {} },
        })
        .expect("runs");
        assert_eq!(host_app::parse(&out.results).status(&out.ending, 1), "done", "{}", String::from_utf8_lossy(&out.output));
        let read = |f: &str| std::fs::read_to_string(work.join(f)).expect(f);
        let args = read("args");
        let args: Vec<&str> = args.lines().collect();
        assert_eq!(
            args[..5],
            ["--main", MAIN, native.library.to_str().expect("utf8"), resources.to_str().expect("utf8"), apk.to_str().expect("utf8")]
        );
        assert_eq!(args[5], "", "the launcher's activity");
        assert_eq!(args[8], "/x/missing.so");
        assert!(read("given-steps").contains(&*screenshot(&work, 0).to_string_lossy()), "its picture stays in the run's folder");
        assert_eq!(read("given-reviewed"), "service a.B.c\n");
        assert!(!read("signers.txt").is_empty(), "who signed the app");
        assert_eq!(read("platform-signers.txt"), read("signers.txt"), "and the system, alike here");
    }

    /// Runs a program that starts beside the sandbox's test and goes on once it is told to. `sandbox-exec` is one whose
    /// test ends only once the program has started, and says of what it has to stop that it ended with `code`.
    fn beside_the_test(dir: &Path, code: u8) -> (Result<launch::Outcome>, std::path::PathBuf) {
        fake_runtime(dir);
        write_script(
            &dir.join("bin/dalvikvm64"),
            r#"[ -e sandbox-tested ] && echo early >> seen
echo $$ > started
while [ ! -e sandbox-tested ]; do sleep 0.01; done
echo tested >> seen
"#,
        );
        write_script(
            &dir.join("sandbox-exec"),
            &format!(
                r#"for last in "$@"; do :; done
case "$last" in */env) code=0;; */true) code={code};; *) shift 2; exec "$@";; esac
n=0
while [ ! -s started ]; do n=$((n + 1)); [ $n -lt 1000 ] || exit 9; sleep 0.01; done
exit $code
"#
            ),
        );
        let runtime = Runtime::at(dir, &LINUX_X86_64).expect("runtime");
        let resources = system(dir);
        let native = Native { dir: dir.join("native"), library: dir.join("native/libhostapp.so"), shaper: PathBuf::new() };
        let real = dir.join("libandroid_runtime.so");
        std::fs::write(&real, b"").expect("written");
        std::fs::create_dir_all(&native.dir).expect("dir");
        for file in crate::framework::beside(&resources) {
            std::fs::write(&file, b"").expect("written");
        }
        let framework = Framework {
            boot_jars: Vec::new(),
            native_lib: real.clone(),
            icu_data: real.clone(),
            keyboard: real.clone(),
            build_prop: real,
            fonts: dir.join("native"),
            ..framework()
        };
        let sandbox = Sandbox::at(dir.join("sandbox-exec")).expect("there");
        let work = dir.join("work");
        std::fs::create_dir_all(&work).expect("dir");
        // What an earlier start left says nothing of this one.
        std::fs::write(work.join(TESTED), b"").expect("written");
        let out = run(&Request {
            host: Host {
                runtime: &runtime,
                framework: &framework,
                resources: &resources,
                native: &native,
                opengl: None,
                codecs: None,
                image: None,
                sandbox: Some(&sandbox),
                canceled: &|| false,
            },
            stubs: &resources,
            work: &work,
            apk: &signed_app(dir),
            activity: None,
            steps: &[],
            grant: &[],
            animations: true,
            online: None,
            shape: None,
            dns: None,
            strict: None,
            live: None,
            fed: None,
            code: None,
            limits: Limits { timeout: Duration::from_secs(20), output: 1024, on_start: &|_| {} },
        });
        (out, work)
    }

    #[test]
    fn the_program_starts_beside_the_sandboxs_test_and_goes_on_once_it_passed() {
        let dir = Scratch::new("emu-hostart-beside");
        let (out, work) = beside_the_test(&dir, 1);
        let out = out.expect("runs");
        assert_eq!(out.ending, Ending::Completed, "{}", String::from_utf8_lossy(&out.output));
        assert_eq!(std::fs::read_to_string(work.join("seen")).expect("seen"), "tested\n");
    }

    #[test]
    fn a_sandbox_that_fails_its_test_ends_the_program_before_it_goes_on() {
        let dir = Scratch::new("emu-hostart-beside-fails");
        let (out, work) = beside_the_test(&dir, 0);
        let e = out.expect_err("refused").to_string();
        assert!(e.contains("ran a program it was told not to") && e.contains("--no-sandbox"), "{e}");
        assert!(!work.join("seen").exists() && !work.join(TESTED).exists(), "it was never told to go on");
        let pid = std::fs::read_to_string(work.join("started")).expect("it had started");
        let there = std::process::Command::new("kill").args(["-0", pid.trim()]).output().expect("kill").status.success();
        assert!(!there, "{pid} still runs");
    }

    /// The system's own package, signed as the app is.
    fn system(dir: &Path) -> std::path::PathBuf {
        let resources = dir.join("framework-res.apk");
        std::fs::copy(signed_app(dir), &resources).expect("a copy");
        resources
    }

    /// An APK with a signer: a run reads who signed its app.
    fn signed_app(dir: &Path) -> std::path::PathBuf {
        let apk = dir.join("app.apk");
        let plain = sim_core::apk_sign::testing::zip(&[("AndroidManifest.xml", b"m", false)]);
        let cert = sim_core::apk_sign::testing::fake_cert(7, "someone");
        std::fs::write(&apk, sim_core::apk_sign::testing::signed(&plain, 0x7109_871a, &cert)).expect("written");
        apk
    }

    /// The program's side of a run that stays: its standard input is the socket, both ways, and it ends with it.
    #[test]
    fn an_app_that_stays_gets_the_socket_and_ends_when_the_other_end_does() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::{fd::OwnedFd, unix::net::UnixStream};

        let dir = Scratch::new("emu-hostart-live");
        fake_runtime(&dir);
        sim_core::script::write_script(
            &dir.join("bin/dalvikvm64"),
            r#"while [ "$1" != --main ]; do shift; done
printf '%s\n' "$@" > args
read -r line
echo "got $line" >&0
cat > /dev/null
"#,
        );
        let runtime = Runtime::at(&*dir, &LINUX_X86_64).expect("runtime");
        let (work, native) =
            (dir.join("work"), Native { dir: dir.join("native"), library: dir.join("native/libhostapp.so"), shaper: PathBuf::new() });
        let resources = system(&dir);
        let (ours, theirs) = UnixStream::pair().expect("pair");
        let theirs = std::fs::File::from(OwnedFd::from(theirs));
        let host = std::thread::spawn(move || {
            let mut line = String::new();
            writeln!(&ours, "hi").expect("writes");
            BufReader::new(&ours).read_line(&mut line).expect("reads");
            line
        });
        let out = run(&Request {
            host: Host {
                runtime: &runtime,
                framework: &framework(),
                resources: &resources,
                native: &native,
                opengl: None,
                codecs: None,
                image: None,
                sandbox: None,
                canceled: &|| false,
            },
            stubs: Path::new("/x/missing.so"),
            work: &work,
            apk: &signed_app(&dir),
            activity: None,
            steps: &[],
            grant: &[],
            animations: true,
            online: None,
            shape: None,
            dns: None,
            strict: None,
            live: Some(Live { socket: &theirs, token: "t0" }),
            fed: None,
            code: None,
            limits: Limits { timeout: Duration::from_secs(20), output: 1024, on_start: &|_| {} },
        })
        .expect("runs");
        assert_eq!(out.ending, Ending::Completed, "{}", String::from_utf8_lossy(&out.output));
        assert_eq!(host.join().expect("host"), "got hi\n");
        let args = std::fs::read_to_string(work.join("args")).expect("args");
        assert!(args.ends_with("/x/missing.so\n\nt0\n"), "no list of stand-ins, and the token: {args}");
    }

    /// A run whose steps come later: the program is told to stay, and has the shaper from the start, as a later step may need it.
    #[test]
    fn an_app_that_is_fed_reads_its_steps_from_the_pipe_and_ends_with_it() {
        let dir = Scratch::new("emu-hostart-fed");
        fake_runtime(&dir);
        sim_core::script::write_script(
            &dir.join("bin/dalvikvm64"),
            r#"while [ "$1" != --results ]; do shift; done
R=$2
[ -f fed ] && echo "shaped by $SIMEE_NETSHAPE" >> "$R"
while read -r line; do echo "did $line" >> "$R"; done
"#,
        );
        let runtime = Runtime::at(&*dir, &LINUX_X86_64).expect("runtime");
        let (work, native) =
            (dir.join("work"), Native { dir: dir.join("native"), library: dir.join("native/libhostapp.so"), shaper: dir.join("none") });
        let resources = system(&dir);
        let (theirs, ours) = crate::feed::pipe().expect("a pipe");
        let line = step_line(&work, 3, &Step::Screenshot(None));
        assert!(line.contains("step-3.png"), "{line}");
        assert!(crate::feed::send(&ours, &line, &|| false).expect("sent"));
        drop(ours);
        let out = run(&Request {
            host: Host {
                runtime: &runtime,
                framework: &framework(),
                resources: &resources,
                native: &native,
                opengl: None,
                codecs: None,
                image: None,
                sandbox: None,
                canceled: &|| false,
            },
            stubs: Path::new("/x/missing.so"),
            work: &work,
            apk: &signed_app(&dir),
            activity: None,
            steps: &[],
            grant: &[],
            animations: true,
            // A Mac starts nothing with a library that isn't there, which this shaper is.
            online: cfg!(target_os = "linux").then_some(&dir),
            shape: None,
            dns: None,
            strict: None,
            live: None,
            fed: Some(&theirs),
            code: None,
            limits: Limits { timeout: Duration::from_secs(20), output: 1024, on_start: &|_| {} },
        })
        .expect("runs");
        assert_eq!(out.ending, Ending::Completed, "{}", String::from_utf8_lossy(&out.output));
        let shaped = if cfg!(target_os = "linux") { work.join(PROFILE).display().to_string() } else { String::new() };
        assert_eq!(out.results, format!("shaped by {shaped}\ndid {line}\n"));
    }
}

#[cfg(unix)]
#[test]
fn the_fonts_are_the_images_and_only_a_recording_writes_them() {
    let (image, to) = (Path::new("/images/k-1/boot.art"), Path::new("/work/fonts.map"));
    assert_eq!(fonts(Some(image), "arm64", None), ["--font-table", "/images/k-1/arm64/fonts.map"]);
    assert_eq!(fonts(Some(image), "x86_64", None), ["--font-table", "/images/k-1/x86_64/fonts.map"]);
    assert_eq!(fonts(None, "arm64", Some(to)), ["--write-font-table", "/work/fonts.map"]);
    assert!(fonts(None, "arm64", None).is_empty(), "the runner builds them");
}
