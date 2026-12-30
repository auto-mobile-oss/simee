//! Made-up hosts for tests, here and in `apps/emu` (`testing` feature), whose tests compare docs/host-settings.md with them: a
//! document read by this crate's own tests would make every edit of it run all of CI's jobs.

use super::*;

/// Every document a row can name as its measurement.
pub const MEASURED: [&str; 4] = [ONE_DEVICE, NO_KVM, BOTH_SWIFTSHADER, MAC_RENDERERS];

pub fn ours() -> Renderer {
    Renderer { source: Source::Fork, drivers: Drivers { own_lavapipe: true, swiftshader: true }, missing: Some(Vec::new()) }
}

/// A host of `class` where everything works.
pub fn host(class: HostClass) -> Facts {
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
        pinned_renderer: None,
    }
}

pub fn kvm_missing() -> Option<Result<(), String>> {
    Some(Err("/dev/kvm is missing.".into()))
}

/// Hosts of every class and place, working and not.
pub fn hosts() -> Vec<Facts> {
    let mut all = Vec::new();
    for class in HostClass::ALL {
        for place in [Place::Container, Place::Gpu, Place::Headless] {
            for works in [true, false] {
                let f = Facts { place, ..host(class) };
                all.push(if works { f } else { Facts { hypervisor: kvm_missing(), cpus: Some(2), fit: None, ..f } });
            }
        }
    }
    all
}

/// Every document, with its heading, that a row or a fix of [`hosts`] names.
pub fn documents() -> Vec<String> {
    let fixes = hosts().into_iter().flat_map(|f| {
        let r = recommend(&f);
        r.settings.into_iter().map(|s| s.fix).chain([r.fix]).collect::<Vec<_>>()
    });
    let named = fixes.chain([libraries_fix(&["GLIBC_2.38".into()])]).filter_map(|fix| match fix {
        Some(Fix::Doc { doc }) => Some(doc),
        _ => None,
    });
    MEASURED.iter().map(|d| (*d).to_owned()).chain(named).collect()
}

/// The table of docs/host-settings.md: what [`recommend`] says of each class.
pub fn matrix() -> String {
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
