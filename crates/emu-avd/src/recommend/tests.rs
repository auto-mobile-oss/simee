use super::*;

fn ours() -> Renderer {
    Renderer { source: Source::Fork, drivers: Drivers { own_lavapipe: true, swiftshader: true }, missing: Some(Vec::new()) }
}

/// A host of `class` where everything works.
fn host(class: HostClass) -> Facts {
    let linux = class.is_linux();
    Facts {
        class,
        place: Place::Headless,
        display: !linux,
        cpus: Some(8),
        hypervisor: class.boots_guests().then_some(Ok(())),
        own_cpu: (class == HostClass::LinuxX86_64).then_some(Ok(())),
        kvm: linux.then_some(Kvm { present: true, accessible: true }),
        whpx: None,
        renderer: Ok(Some(ours())),
        udmabuf: Ok(()),
        thp: linux.then(|| "madvise".to_owned()),
        images: vec![Image { id: "system-images;android-36;google_apis;x".into(), api: Some(36), egl: "angle", lacks_host_gl: false }],
        fit: Some(Fit { devices: 4, asked: 64, stopped_by: None }),
        overrides: Vec::new(),
        pinned: None,
    }
}

fn row(r: &Recommendation, key: &str) -> Setting {
    r.settings.iter().find(|s| s.key == key).unwrap_or_else(|| panic!("no {key} in {r:#?}")).clone()
}

fn no_kvm() -> Option<Result<(), String>> {
    Some(Err("/dev/kvm is missing.".into()))
}

#[test]
fn x86_64_linux_runs_on_kvm_wherever_it_is() {
    for (place, name) in [
        (Place::Gpu, "linux-x86_64-kvm-gpu"),
        (Place::Headless, "linux-x86_64-kvm-headless"),
        (Place::Container, "linux-x86_64-kvm-container"),
    ] {
        let r = recommend(&Facts { place, ..host(HostClass::LinuxX86_64) });
        assert_eq!((r.host_class.as_str(), r.supported), (name, Some(true)));
        for (key, value) in
            [("accel", "kvm"), ("gpu", "lavapipe"), ("renderer_source", "fork"), ("x11_libs", "present"), ("huge_pages", "on")]
        {
            let s = row(&r, key);
            assert_eq!((s.value, s.status, s.applied_by_default, s.fix), (json!(value), Level::Ok, true, None), "{name} {key}");
        }
        assert_eq!((row(&r, "memory_mb").value, row(&r, "cores").value), (json!(2048), json!(4)));
        assert_eq!(row(&r, "gpu").why.contains("this host's GPU stays unused"), place == Place::Gpu, "{name}");
        assert_eq!(r.stock_equivalent.as_deref(), Some("emulator -avd NAME -accel on -gpu lavapipe -no-window -memory 2048 -cores 4"));
    }
}

#[test]
fn x86_64_linux_without_kvm_runs_on_simees_own_cpu_and_says_how_to_get_kvm() {
    let denied = Some(Kvm { present: true, accessible: false });
    let absent = Some(Kvm { present: false, accessible: false });
    for (place, kvm, name, fix) in [
        (Place::Gpu, denied, "linux-x86_64-no-kvm-gpu", command("sudo usermod -aG kvm $USER   # then log out and in again")),
        (Place::Headless, absent, "linux-x86_64-no-kvm-headless", doc("docs/install.md#linux-android-with-kvm")),
        // Neither a group nor a kernel module helps in there: the container has to be started with the device.
        (Place::Container, absent, "linux-x86_64-no-kvm-container", doc("docs/install.md#linux-a-container-image")),
    ] {
        let r = recommend(&Facts { place, kvm, hypervisor: no_kvm(), ..host(HostClass::LinuxX86_64) });
        assert_eq!((r.host_class.as_str(), r.supported), (name, Some(true)));
        let accel = row(&r, "accel");
        assert_eq!(
            (accel.value, accel.after_fix, accel.status, accel.fix),
            (json!("own_cpu"), Some(json!("kvm")), Level::Warn, fix),
            "{name}"
        );
        assert!(accel.why.ends_with("slower than KVM: /dev/kvm is missing"), "{}", accel.why);
        // The frames were compared with KVM only.
        assert!(matches!(row(&r, "gpu").evidence, Evidence::Estimate { .. }));
        assert!(r.stock_equivalent.is_some_and(|s| s.contains("-accel off")));
    }
}

#[test]
fn an_x86_64_linux_host_that_runs_nothing_gives_both_reasons() {
    let own_cpu = Some(Err("this host's CPU lacks SSE4_1".to_owned()));
    let r = recommend(&Facts { hypervisor: no_kvm(), own_cpu, ..host(HostClass::LinuxX86_64) });
    assert_eq!((r.supported, r.settings.len(), r.stock_equivalent), (Some(false), 0, None));
    let why = r.why.expect("why");
    assert!(why.contains("/dev/kvm is missing") && why.contains("SSE4_1") && !why.contains(".."), "{why}");
}

#[test]
fn arm64_linux_needs_kvm() {
    let r = recommend(&Facts {
        renderer: Ok(Some(Renderer { drivers: Drivers { own_lavapipe: true, swiftshader: false }, ..ours() })),
        ..host(HostClass::LinuxArm64)
    });
    assert_eq!((r.host_class.as_str(), r.supported), ("linux-arm64-kvm-headless", Some(true)));
    assert_eq!((row(&r, "accel").value, row(&r, "gpu").value), (json!("kvm"), json!("lavapipe")));
    assert!(row(&r, "accel").why.contains("No Android image has been booted on arm64 KVM hardware yet"));
    let r = recommend(&Facts { hypervisor: no_kvm(), ..host(HostClass::LinuxArm64) });
    assert_eq!((r.host_class.as_str(), r.supported), ("linux-arm64-no-kvm-headless", Some(false)));
    assert!(r.why.is_some_and(|w| w.contains("KVM alone")) && r.instead.is_some_and(|i| i.contains("host_test")) && r.fix.is_some());
}

#[test]
fn an_apple_silicon_mac_draws_on_its_gpu_and_has_no_linux_rows() {
    let r = recommend(&Facts { display: true, ..host(HostClass::MacosArm64) });
    assert_eq!((r.host_class.as_str(), r.supported), ("macos-arm64", Some(true)));
    let keys: Vec<_> = r.settings.iter().map(|s| s.key).collect();
    assert_eq!(keys, ["accel", "gpu", "renderer_source", "guest_egl", "memory_mb", "cores", "devices_that_fit"]);
    assert_eq!((row(&r, "accel").value, row(&r, "gpu").value), (json!("hvf"), json!("host")));
    assert_eq!(r.stock_equivalent.as_deref(), Some("emulator -avd NAME -accel on -gpu host -memory 2048 -cores 4"));
    let old = recommend(&Facts { hypervisor: Some(Err("needs macOS 15".into())), ..host(HostClass::MacosArm64) });
    assert!(old.supported == Some(false) && old.why.is_some_and(|w| w.contains("needs macOS 15")));
}

#[test]
fn a_class_that_boots_no_guest_says_why_and_what_to_run_instead() {
    for (class, whpx, want) in [
        (HostClass::MacosX86_64, None, "Intel Mac"),
        (HostClass::WindowsX86_64, Some("enabled: a guest can run"), "#2250). The Windows Hypervisor Platform here: enabled"),
        (HostClass::WindowsX86_64, Some("feature_off: the optional feature is off."), "feature_off: the optional feature is off"),
        (HostClass::WindowsX86_64, None, "couldn't be read"),
        (HostClass::WindowsArm64, None, "no arm64 Windows build"),
    ] {
        let r = recommend(&Facts { whpx: whpx.map(str::to_owned), ..host(class) });
        assert_eq!((r.host_class.as_str(), r.supported, r.settings.len()), (class.as_str(), Some(false), 0));
        assert!(r.why.as_deref().is_some_and(|w| w.contains(want)), "{class}: {r:#?}");
        assert!(r.instead.is_some_and(|i| i.contains("Linux") && i.contains("host_test")), "{class}");
    }
}

#[test]
fn a_container_without_libxshmfence_falls_back_to_swiftshader_and_gets_the_apt_line() {
    let missing = Some(vec!["libxshmfence.so.1".to_owned()]);
    let r =
        recommend(&Facts { place: Place::Container, renderer: Ok(Some(Renderer { missing, ..ours() })), ..host(HostClass::LinuxX86_64) });
    let apt = command("apt-get install -y libxshmfence1");
    let libs = row(&r, "x11_libs");
    assert_eq!((libs.value, libs.status, &libs.fix), (json!("missing: libxshmfence.so.1"), Level::Warn, &apt));
    assert!(!libs.applied_by_default && libs.why.contains("falls back to SwiftShader"), "{}", libs.why);
    let gpu = row(&r, "gpu");
    assert_eq!((gpu.value, gpu.after_fix, gpu.fix), (json!("swiftshader"), Some(json!("lavapipe")), apt));
    assert!(gpu.why.contains("libxshmfence.so.1"), "{}", gpu.why);
    // A library in no package known here: the document, never a guessed command.
    let missing = Some(vec!["GLIBC_2.38".to_owned()]);
    let r = recommend(&Facts { renderer: Ok(Some(Renderer { missing, ..ours() })), ..host(HostClass::LinuxX86_64) });
    assert_eq!(row(&r, "x11_libs").fix, doc("docs/android.md#rendering-modes"));
}

#[test]
fn a_host_without_udmabuf_keeps_opaque_fds_and_only_a_boot_told_to_use_dma_bufs_fails() {
    let none = Facts { udmabuf: Err("No such file or directory".into()), ..host(HostClass::LinuxX86_64) };
    let s = row(&recommend(&none), "external_memory");
    assert_eq!((s.value, s.status, s.overridden_by), (json!("OpaqueFd"), Level::Ok, None));
    assert!(s.why.contains("doesn't open here (No such file or directory)"), "{}", s.why);
    let asked = |v: &str| vec![("EMU_RENDERER_FEATURES", v.to_owned())];
    let s = row(&recommend(&Facts { overrides: asked("VulkanExternalMemoryMode:DmaBuf"), ..none.clone() }), "external_memory");
    assert_eq!(s.overridden_by.as_deref(), Some("EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf"));
    assert!(s.status == Level::Fail && s.fix.is_some());
    let s = row(&recommend(&Facts { overrides: asked("HostComposition:disabled"), ..none }), "external_memory");
    assert_eq!((s.status, s.overridden_by), (Level::Ok, None), "another feature");
}

#[test]
fn the_renderer_that_loads_decides_what_draws() {
    let google = Renderer { source: Source::Prebuilt, drivers: Drivers { own_lavapipe: false, swiftshader: true }, missing: None };
    let r = recommend(&Facts { renderer: Ok(Some(google)), ..host(HostClass::LinuxX86_64) });
    for (key, now, then) in [("gpu", "swiftshader", "lavapipe"), ("renderer_source", "prebuilt", "fork")] {
        let s = row(&r, key);
        assert_eq!((s.value, s.after_fix, s.status), (json!(now), Some(json!(then)), Level::Warn), "{key}");
        assert_eq!(s.fix, command(PROVISION_RENDERER), "{key}");
    }
    assert!(!r.settings.iter().any(|s| s.key == "x11_libs"), "Google's SwiftShader links none of them");
    assert!(r.stock_equivalent.is_some_and(|s| s.contains("-gpu swiftshader_indirect")));
    for renderer in [Ok(None), Err("SIMEE_RENDERER=/x: not a directory".to_owned())] {
        let r = recommend(&Facts { renderer, ..host(HostClass::MacosArm64) });
        assert_eq!((row(&r, "gpu").value, row(&r, "gpu").status), (Value::Null, Level::Fail));
        assert_eq!((row(&r, "renderer_source").value, row(&r, "renderer_source").status), (Value::Null, Level::Fail));
    }
}

#[test]
fn what_could_not_be_read_is_said_and_never_guessed() {
    for class in HostClass::ALL.into_iter().filter(|c| c.boots_guests()) {
        let r = recommend(&Facts {
            hypervisor: None,
            own_cpu: None,
            kvm: None,
            renderer: Ok(Some(Renderer { missing: None, ..ours() })),
            thp: None,
            images: Vec::new(),
            fit: None,
            ..host(class)
        });
        assert_eq!((r.supported, &r.stock_equivalent), (None, &None), "{class}");
        assert!(!r.host_class.contains("kvm") && r.why.is_some(), "{}", r.host_class);
        for key in ["accel", "guest_egl", "devices_that_fit"] {
            assert_eq!(row(&r, key).value, Value::Null, "{class} {key}");
        }
        if class.is_linux() {
            assert_eq!(row(&r, "x11_libs").value, Value::Null);
            assert!(row(&r, "huge_pages").why.contains("couldn't be read"));
        }
    }
}

#[test]
fn images_that_cannot_boot_here_are_marked() {
    let image = |api, lacks_host_gl| Image { id: format!("i{api}"), api: Some(api), egl: "emulation", lacks_host_gl };
    let s = row(
        &recommend(&Facts { images: vec![image(28, false), image(33, true), image(33, false)], ..host(HostClass::LinuxArm64) }),
        "guest_egl",
    );
    let boots: Vec<_> = s.value.as_array().expect("rows").iter().map(|r| r["boots"].clone()).collect();
    assert_eq!((boots, s.status), (vec![json!(false), json!(false), json!(true)], Level::Info));
    assert!(s.why.contains("2 of these images can't boot here"), "{}", s.why);
}

#[test]
fn a_small_host_gets_fewer_cores_and_a_kernel_without_huge_pages_is_named() {
    let r = recommend(&Facts { cpus: Some(2), thp: Some("never".into()), ..host(HostClass::LinuxX86_64) });
    let cores = row(&r, "cores");
    assert_eq!((cores.value, cores.applied_by_default), (json!(2), false));
    assert!(r.stock_equivalent.as_deref().is_some_and(|s| s.ends_with("-cores 2")));
    assert!(row(&r, "huge_pages").fix.is_some());
    assert_eq!(row(&recommend(&Facts { cpus: None, ..host(HostClass::LinuxX86_64) }), "cores").value, json!(4));
}

#[test]
fn a_variable_that_decides_a_row_is_named_on_it() {
    let overrides = vec![
        ("EMU_GUEST_EGL", "emulation".to_owned()),
        ("SIMEE_RENDERER_SOURCE", "prebuilt".to_owned()),
        ("SIMEE_RENDERER", "/r".to_owned()),
    ];
    let r = recommend(&Facts { overrides, ..host(HostClass::LinuxX86_64) });
    assert_eq!(row(&r, "guest_egl").overridden_by.as_deref(), Some("EMU_GUEST_EGL=emulation"));
    assert_eq!(row(&r, "renderer_source").overridden_by.as_deref(), Some("SIMEE_RENDERER=/r"), "the one that wins");
    assert_eq!(row(&r, "gpu").overridden_by, None);
}

fn pins(pins: sim_core::android_pins::Pins) -> Option<Pinned> {
    Some(Pinned { file: "/p/simee.toml".into(), pins })
}

#[test]
fn a_pin_that_differs_from_the_pick_says_whether_the_pick_is_better() {
    use sim_core::android_pins::Pins;
    let mine =
        Pins { gpu: Some("swiftshader".into()), memory_mb: Some(4096), cores: Some(4), accel: Some("auto".into()), ..Pins::default() };
    let r = recommend(&Facts { pinned: pins(mine), ..host(HostClass::LinuxX86_64) });
    let pin = |key: &str| row(&r, key).pinned;
    let gpu = pin("gpu").expect("pinned");
    assert_eq!((gpu.value, gpu.file.as_str(), gpu.differs), (json!("swiftshader"), "/p/simee.toml", true));
    assert!(gpu.why.is_some_and(|w| w.contains("would pick lavapipe") && w.contains(BOTH_SWIFTSHADER)));
    let memory = pin("memory_mb").expect("pinned");
    assert!(memory.differs && memory.why.is_some_and(|w| w.contains("neither is known to be better")));
    for same in ["cores", "accel"] {
        assert_eq!(pin(same).map(|p| (p.differs, p.why)), Some((false, None)), "{same}");
    }
    assert_eq!(pin("renderer_source"), None, "not pinned");
    // Another spelling of the same driver isn't a difference.
    let host_mode = Pins { gpu: Some("software".into()), ..Pins::default() };
    let r = recommend(&Facts { pinned: pins(host_mode), ..host(HostClass::LinuxX86_64) });
    assert_eq!(row(&r, "gpu").pinned.map(|p| p.differs), Some(false));
}

#[test]
fn a_pin_this_host_cannot_have_fails_its_row() {
    use sim_core::android_pins::Pins;
    let mine = Pins {
        accel: Some("on".into()),
        gpu: Some("lavapipe".into()),
        renderer_source: Some("fork".into()),
        external_memory: Some("DmaBuf".into()),
        ..Pins::default()
    };
    let bad = Facts {
        hypervisor: no_kvm(),
        udmabuf: Err("No such file or directory".into()),
        renderer: Ok(Some(Renderer { source: Source::Prebuilt, missing: Some(vec!["libX11.so.6".into()]), ..ours() })),
        pinned: pins(mine),
        ..host(HostClass::LinuxX86_64)
    };
    let r = recommend(&bad);
    for (key, differs) in [("accel", false), ("gpu", false), ("renderer_source", false), ("external_memory", true)] {
        let s = row(&r, key);
        let pin = s.pinned.expect("pinned");
        assert_eq!((s.status, pin.differs), (Level::Fail, differs), "{key}");
        assert!(pin.why.is_some_and(|w| w.contains("stops with an error")), "{key}");
    }
    // The variable decides instead, so the pin stops nothing.
    let s = row(&recommend(&Facts { overrides: vec![("EMU_X86_CPU", "soft".into())], ..bad }), "accel");
    assert!(s.status == Level::Warn && s.pinned.is_some_and(|p| p.why.is_some_and(|w| w.contains("EMU_X86_CPU=soft wins"))));
}

/// Hosts of every class and place, working and not.
fn hosts() -> Vec<Facts> {
    let mut all = Vec::new();
    for class in HostClass::ALL {
        for place in [Place::Container, Place::Gpu, Place::Headless] {
            for works in [true, false] {
                let f = Facts { place, ..host(class) };
                all.push(if works { f } else { Facts { hypervisor: no_kvm(), cpus: Some(2), fit: None, ..f } });
            }
        }
    }
    all
}

/// A number in a reason would need a source: measured ones are in the document the row names, and API levels, issue numbers and the
/// class's own words aren't measurements.
#[test]
fn every_row_says_where_it_comes_from_and_no_reason_has_a_measurement_in_it() {
    for f in hosts() {
        for s in recommend(&f).settings {
            match &s.evidence {
                Evidence::Measured { doc } => assert!(MEASURED.contains(doc), "{doc}"),
                Evidence::Probe { from } | Evidence::Estimate { from } => assert!(!from.is_empty(), "{}", s.key),
            }
            for unit in ["%", " MB", " GB", " ms", " times "] {
                let why = s.why.replace("several times ", "");
                assert!(!why.contains(unit), "{}: {}", s.key, s.why);
            }
            assert!(
                !matches!(s.key, "devices_that_fit" | "memory_mb" | "cores" | "huge_pages")
                    || matches!(s.evidence, Evidence::Estimate { .. })
            );
            assert!(!matches!(s.status, Level::Warn | Level::Fail) || s.fix.is_some() || s.value.is_null(), "{}", s.key);
        }
    }
}

/// The documents these tests read, each a literal so that `scripts/bazel-gen.py` finds it.
const DOCS: [&str; 5] = ["docs/android.md", "docs/benchmarks.md", "docs/host-settings.md", "docs/install.md", "docs/research/renderers.md"];

fn repo(path: &str) -> String {
    assert!(DOCS.contains(&path), "add {path} to DOCS and run scripts/bazel-gen.py");
    std::fs::read_to_string(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).join(path))
        .unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The anchor GitHub gives a heading.
fn anchor(heading: &str) -> String {
    let kept = heading.trim().to_lowercase();
    kept.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_')).map(|c| if c == ' ' { '-' } else { c }).collect()
}

fn has_anchor(doc: &str) -> bool {
    let (path, want) = doc.split_once('#').expect("an anchor");
    repo(path).lines().filter(|l| l.starts_with('#')).any(|l| anchor(l.trim_start_matches('#')) == want)
}

#[test]
fn every_document_named_has_the_heading() {
    for doc in MEASURED {
        assert!(has_anchor(doc), "{doc}");
    }
    let fixes = hosts().into_iter().flat_map(|f| {
        let r = recommend(&f);
        r.settings.into_iter().map(|s| s.fix).chain([r.fix]).collect::<Vec<_>>()
    });
    for fix in fixes.chain([libraries_fix(&["GLIBC_2.38".into()])]) {
        if let Some(Fix::Doc { doc }) = fix {
            assert!(has_anchor(&doc), "{doc}");
        }
    }
    assert!(!has_anchor("docs/benchmarks.md#no-such-heading"));
}

/// The rows of docs/host-settings.md's table are what [`recommend`] says of each class.
#[test]
fn the_documents_table_is_this_table() {
    let table = matrix();
    assert!(repo("docs/host-settings.md").contains(&table), "docs/host-settings.md's table should be:\n{table}");
}

fn matrix() -> String {
    let mut out = String::from(
        "| Host class | Runs the guest | `gpu` | Renderer | External memory | Huge pages | Asked of the SDK's emulator |\n|---|---|---|---|---|---|---|\n",
    );
    let mark = |s: &Setting| {
        let v = s.value.as_str().map_or_else(|| s.value.to_string(), str::to_owned);
        match &s.evidence {
            Evidence::Measured { doc } => format!("`{v}` ([measured]({}))", doc.trim_start_matches("docs/")),
            Evidence::Probe { .. } => format!("`{v}` (probe)"),
            Evidence::Estimate { .. } => format!("`{v}` (estimate)"),
        }
    };
    for f in hosts() {
        // One row for the places: they differ in the name and the reasons alone.
        if f.place != Place::Headless
            || (f.hypervisor != Some(Ok(())) && !f.class.is_linux() && f.class.boots_guests())
            || (!f.class.boots_guests() && f.cpus == Some(2))
        {
            continue;
        }
        let r = recommend(&Facts { cpus: Some(8), ..f });
        let name = r.host_class.replace("-headless", "-{gpu,headless,container}");
        if r.supported != Some(true) {
            out.push_str(&format!("| `{name}` | nothing: see below | | | | | |\n"));
            continue;
        }
        let cell = |key: &str| r.settings.iter().find(|s| s.key == key).map_or_else(|| "does not apply".to_owned(), mark);
        let stock = r.stock_equivalent.clone().unwrap_or_default().replace("emulator -avd NAME ", "");
        out.push_str(&format!(
            "| `{name}` | {} | {} | {} | {} | {} | `{stock}` |\n",
            cell("accel"),
            cell("gpu"),
            cell("renderer_source"),
            cell("external_memory"),
            cell("huge_pages")
        ));
    }
    out
}
