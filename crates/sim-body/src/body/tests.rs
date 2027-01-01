use std::collections::HashMap;

use super::*;
use sim_core::device::DeviceInfo;
use sim_core::fold;
use sim_core::form_factor::{Kind, matrix};
use sim_core::overlay::Keepout;
use sim_core::rotation::Rotation;
use sim_core::safe_area::Source as SafeSource;

/// How closely a drawn screen matches simee's pixels (aspect and px/ppi size): 0.1%.
const EXACT: f32 = 0.001;
/// How closely a screen matches the maker's rounded figure (6.27" sold as 6.3"): 3%.
const PUBLISHED: f32 = 0.03;

fn close(a: f32, b: f32, tolerance: f32) -> bool {
    (a - b).abs() <= tolerance * b.abs().max(1e-6)
}

fn kind(platform: Platform, form_factor: FormFactor) -> Kind {
    Kind::new(platform, form_factor).expect("supported")
}

/// The form factors with a body that simee creates AVDs of.
fn bodied() -> Vec<FormFactor> {
    FormFactor::ALL.into_iter().filter(|f| has_body(*f) && Kind::new(Platform::Android, *f).is_ok()).collect()
}

/// An Apple device type as CoreSimulator reports it (screen in pixels).
fn apple_type(id: &str, name: &str, family: &str, (w, h): (u32, u32), scale: u32) -> DeviceTypeInfo {
    DeviceTypeInfo {
        identifier: format!("com.apple.CoreSimulator.SimDeviceType.{id}"),
        name: name.to_owned(),
        model: String::new(),
        product_family: family.to_owned(),
        screen_width: f64::from(w),
        screen_height: f64::from(h),
        screen_scale: f64::from(scale),
        platform: Platform::Ios,
        form_factor: sim_core::form_factor::apple_type_form_factor(&format!("com.apple.CoreSimulator.SimDeviceType.{id}"), family),
    }
}

/// The profile sim-android gives a new AVD following a foldable definition.
fn foldable_profile(d: &fold::FoldableDevice) -> Profile {
    let mut p = kind(Platform::Android, FormFactor::Foldable).profile().with_screen(d.lcd.0, d.lcd.1, Density::Dpi(d.lcd.2));
    if let (Some(f), Some(r)) = (&mut p.fold, d.hinge.folded) {
        (f.folded_width, f.folded_height) = (r.width, r.height);
    }
    p
}

#[test]
fn every_device_type_simee_lists_gets_a_body() {
    // Every kind's reference profile: a body for phones, tablets, foldables and watches.
    for (form_factor, platform, k) in matrix() {
        let Ok(k) = k else { continue };
        let body = for_profile(&k.profile());
        assert_eq!(body.is_some(), has_body(form_factor), "{form_factor:?} on {platform:?}");
        if let Some(b) = body {
            assert_eq!((b.platform, b.form_factor), (platform, form_factor));
        }
    }
    // The AVD form factors simee creates are rows of the table, marked generic.
    for f in bodied() {
        let b = for_profile(&kind(Platform::Android, f).profile()).expect("body");
        assert!(all().iter().any(|row| Arc::ptr_eq(row, &b)), "{f:?} is a table row");
        assert!(matches!(b.source, Source::Generic(_)), "{f:?}");
    }
    // The foldable definitions new AVDs follow get their published bodies.
    for d in fold::devices() {
        let b = for_android(d.id, &foldable_profile(&d)).expect("body");
        assert_eq!(b.id, d.id);
        assert!(matches!(b.source, Source::Published(_)), "{}", d.id);
    }
    // The Apple device types simee names, and a current line-up.
    for id in [
        "iPhone-17",
        "iPhone-17-Pro",
        "iPhone-17-Pro-Max",
        "iPhone-Air",
        "iPhone-16e",
        "iPhone-16",
        "iPhone-16-Plus",
        "iPhone-16-Pro",
        "iPhone-16-Pro-Max",
        "iPhone-SE-3rd-generation",
        "iPad-Pro-11-inch-M4",
        "iPad-Pro-13-inch-M4",
        "iPad-Air-11-inch-M3",
        "iPad-Air-13-inch-M3",
        "iPad-mini-A17-Pro",
        "iPad-A16",
        "Apple-Watch-Series-10-46mm",
        "Apple-Watch-Series-10-42mm",
        "Apple-Watch-Ultra-2-49mm",
        "Apple-Watch-SE-44mm-2nd-generation",
        "iPhone-Duo",
    ] {
        let b = get(&format!("com.apple.CoreSimulator.SimDeviceType.{id}")).unwrap_or_else(|| panic!("{id} has a body"));
        assert_eq!(b.platform, Platform::Ios, "{id}");
    }
    let mut ids: Vec<&str> = all().iter().map(|b| b.id.as_str()).collect();
    ids.sort_unstable();
    let before = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), before, "ids are unique");
    for b in all() {
        assert!(!b.source.note().is_empty() && !b.screens.is_empty(), "{}", b.id);
    }
}

#[test]
fn unknown_types_get_a_generic_body_from_the_screen_they_report() {
    let ty = apple_type("iPhone-19-Pro", "iPhone 19 Pro", "iPhone", (1206, 2622), 3);
    let b = for_apple_type(&ty).expect("generic body");
    assert!(matches!(b.source, Source::Generic(_)));
    assert!(b.shows((1206, 2622)));
    assert!(Arc::ptr_eq(&b, &for_apple_type(&ty).expect("again")), "cached");
    // A known type whose reported screen differs from the row's isn't drawn with the row.
    let odd = apple_type("iPhone-17-Pro", "iPhone 17 Pro", "iPhone", (1179, 2556), 3);
    let b = for_apple_type(&odd).expect("generic body");
    assert!(matches!(b.source, Source::Generic(_)) && b.shows((1179, 2556)));
    let known = apple_type("iPhone-17-Pro", "iPhone 17 Pro", "iPhone", (1206, 2622), 3);
    assert_eq!(for_apple_type(&known).map(|b| b.id.clone()).as_deref(), Some("iPhone-17-Pro"));
    let tv = for_apple_type(&apple_type("Apple-TV-4K-3rd-generation-4K", "Apple TV 4K", "Apple TV", (3840, 2160), 1));
    assert_eq!(tv.is_some(), has_body(FormFactor::Tv));
    // An AVD on a custom screen, and a square watch.
    let custom = kind(Platform::Android, FormFactor::Phone).profile().with_screen(1080, 2400, Density::Dpi(420));
    let b = for_android("custom", &custom).expect("generic body");
    assert!(b.shows((1080, 2400)) && matches!(b.source, Source::Generic(_)));
    let mut square = kind(Platform::Android, FormFactor::Watch).profile();
    square.shape = Shape::Rectangle;
    assert_eq!(for_android("wearos_square", &square).expect("watch").screens[0].shape, Shape::Rectangle);
}

#[test]
fn screens_match_the_screen_simee_reports() {
    for b in all() {
        for s in &b.screens {
            let [w, h] = s.size();
            let what = format!("{} {:?}", b.id, s.display);
            match s.published {
                Some(Published::Diagonal(inches)) => {
                    assert!(close(s.diagonal_inches(), inches, PUBLISHED), "{what}: {} vs {inches} in", s.diagonal_inches())
                }
                Some(Published::Area(mm2)) => assert!(close(w * h, mm2, PUBLISHED), "{what}: {} vs {mm2} mm²", w * h),
                None => assert!(matches!(b.source, Source::Generic(_)), "{what}: a published body publishes its screen"),
            }
            // On the face, inside the rounded-over edge.
            let [l, r, bottom, top] = s.rect();
            let [bw, bh, _] = b.size;
            let m = b.bevel;
            assert!(l >= -bw / 2.0 + m && r <= bw / 2.0 - m && bottom >= -bh / 2.0 + m && top <= bh / 2.0 - m, "{what}: inside the body");
        }
    }
    // The pixels are simee's own: reference profiles, foldable definitions, the iPhone Duo. The
    // screen drawn on the body has the shape simee reports (its aspect, and at the density a
    // generic body assumes, its size in millimeters).
    for f in bodied() {
        let p = kind(Platform::Android, f).profile();
        let b = for_profile(&p).expect("body");
        reference_screen(&b, &p, sizes_by_dpi(f));
    }
    for d in fold::devices() {
        let b = get(d.id).expect("body");
        assert_eq!(b.screen(Display::Inner).map(|s| s.px), Some((d.lcd.0, d.lcd.1)), "{}", d.id);
        // A published body has its maker's density, not the emulator's.
        drawn_as_reported(&b, Display::Inner, (d.lcd.0, d.lcd.1), None);
        if d.hinge.fold_at == fold::StockPosture::Closed {
            let r = d.hinge.folded.expect("outer");
            assert_eq!(b.screen(Display::Outer).map(|s| (s.px, s.face)), Some(((r.width, r.height), Face::Back)), "{}", d.id);
            drawn_as_reported(&b, Display::Outer, (r.width, r.height), None);
        }
    }
    for (id, f) in [
        ("iPhone-17-Pro", FormFactor::Phone),
        ("iPad-Pro-11-inch-M4", FormFactor::Tablet),
        ("Apple-Watch-Series-10-46mm", FormFactor::Watch),
    ] {
        let p = kind(Platform::Ios, f).profile();
        let b = get(id).expect("row");
        assert!(b.shows((p.width, p.height)), "{id} shows the {f:?} reference screen");
        drawn_as_reported(&b, Display::Main, (p.width, p.height), None);
    }
    let duo = get("iPhone-Duo").expect("duo");
    assert_eq!(duo.screen(Display::Outer).map(|s| s.px), Some((1398, 2034)));
    assert!(duo.shows((2007, 2853)), "the inner LCD, stored portrait");
    drawn_as_reported(&duo, Display::Outer, (1398, 2034), None);
    drawn_as_reported(&duo, Display::Inner, (2007, 2853), None);
}

/// The Android reference body's main screen is the profile's pixels and shape, and when its module
/// sizes by dpi (`SIZES_BY_DPI`) drawn at the dpi simee reports; otherwise only at its aspect.
fn reference_screen(b: &Body, p: &Profile, by_dpi: bool) {
    let main = b.screen(Display::Main).or(b.screen(Display::Inner)).expect("screen");
    let f = p.kind.form_factor;
    assert_eq!((main.px, main.shape), ((p.width, p.height), p.shape), "{f:?}");
    if by_dpi {
        assert_eq!(main.ppi, dpi(p.density), "{f:?}");
    }
    drawn_as_reported(b, main.display, (p.width, p.height), by_dpi.then(|| dpi(p.density)));
}

/// The screen drawn for `display` has the aspect of the pixels simee reports for it, turned if it
/// is stored on its side, and with the density simee reports (`dpi`), the size those pixels make.
fn drawn_as_reported(b: &Body, display: Display, (rw, rh): (u32, u32), dpi: Option<f32>) {
    let s = b.screen(display).unwrap_or_else(|| panic!("{} has a {display:?} screen", b.id));
    let [w, h] = s.size();
    let (rw, rh) = if (w >= h) == (rw >= rh) { (rw as f32, rh as f32) } else { (rh as f32, rw as f32) };
    let what = format!("{} {display:?}", b.id);
    assert!(close(w / h, rw / rh, EXACT), "{what}: drawn {w}x{h} mm for {rw}x{rh} px");
    if let Some(dpi) = dpi {
        assert!(close(w, rw * MM_PER_INCH / dpi, EXACT) && close(h, rh * MM_PER_INCH / dpi, EXACT), "{what}: size at {dpi} dpi");
    }
}

fn dpi(d: Density) -> f32 {
    match d {
        Density::Dpi(v) => v as f32,
        Density::Scale(_) => f32::NAN,
    }
}

// --- mesh ---

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// The volume the parts enclose if, with positions welded, every edge is shared by exactly two
/// triangles that run it in opposite directions (closed and consistently wound).
fn closed_volume(m: &Mesh, parts: &[Part]) -> Result<f32, String> {
    // Bodies share parts (a family's buttons, a cabin's panels): a part whose triangles are
    // bit-for-bit one already measured has its answer, so each distinct shape is walked once
    // (by every thread of a sweep and every test, not once per thread).
    static SEEN: std::sync::Mutex<Option<HashMap<u64, Result<f32, String>>>> = std::sync::Mutex::new(None);
    let lock = || SEEN.lock().expect("seen");
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |x: u32| h = (h ^ u64::from(x)).wrapping_mul(0x0100_0000_01b3).rotate_left(5);
    for part in parts {
        mix(part.count);
        for &i in m.part_indices(part) {
            m.positions[i as usize].iter().for_each(|c| mix(c.to_bits()));
        }
    }
    if let Some(r) = lock().get_or_insert_default().get(&h).cloned() {
        return r;
    }
    let r = closed_volume_of(m, parts);
    lock().get_or_insert_default().insert(h, r.clone());
    r
}
fn closed_volume_of(m: &Mesh, parts: &[Part]) -> Result<f32, String> {
    // Vertices that sit at one point (to a thousandth) are one vertex. Sorted vectors stand in for
    // hash maps: the same answer several times faster in an unoptimized test build.
    // Resolve each vertex once: `ids[i]` is the number of the point (to a thousandth) vertex `i`
    // sits at, `usize::MAX` for one these parts don't use.
    let mut used: Vec<([i64; 3], u32)> = parts
        .iter()
        .flat_map(|p| m.part_indices(p).iter().map(|&i| (m.positions[i as usize].map(|c| (f64::from(c) * 1000.0).round() as i64), i)))
        .collect();
    used.sort_unstable();
    used.dedup();
    // Sized to the vertices these parts span, not the whole mesh: a mesh has hundreds of parts.
    let base = used.iter().map(|e| e.1).min().unwrap_or(0) as usize;
    let top = used.iter().map(|e| e.1).max().map_or(0, |i| i as usize + 1);
    let mut ids = vec![usize::MAX; top - base];
    let mut next = 0;
    for (n, &(k, i)) in used.iter().enumerate() {
        if n > 0 && used[n - 1].0 != k {
            next += 1;
        }
        ids[i as usize - base] = next;
    }
    let id = |i: u32| ids[i as usize - base];
    let mut edges: Vec<(usize, usize)> = Vec::new();
    let mut volume = 0.0f64;
    // Measured from a point of the parts' own, in f64: a small part far from the origin (a stitch
    // on a wide dash) has a volume far below f32's rounding of the big terms about the origin.
    let o = parts.first().and_then(|p| m.part_indices(p).first()).map_or([0.0; 3], |&i| m.positions[i as usize]);
    for part in parts {
        for t in m.part_indices(part).chunks(3) {
            let id = [id(t[0]), id(t[1]), id(t[2])];
            if id[0] == id[1] || id[1] == id[2] || id[0] == id[2] {
                continue;
            }
            edges.extend([(id[0], id[1]), (id[1], id[2]), (id[2], id[0])]);
            let q = [0, 1, 2].map(|i| {
                let v = m.positions[t[i] as usize];
                [0, 1, 2].map(|k| f64::from(v[k]) - f64::from(o[k]))
            });
            volume += (q[0][0] * (q[1][1] * q[2][2] - q[1][2] * q[2][1])
                + q[0][1] * (q[1][2] * q[2][0] - q[1][0] * q[2][2])
                + q[0][2] * (q[1][0] * q[2][1] - q[1][1] * q[2][0]))
                / 6.0;
        }
    }
    edges.sort_unstable();
    for run in edges.chunk_by(|a, b| a == b) {
        let (a, b) = run[0];
        if run.len() != 1 || edges.binary_search(&(b, a)).is_err() {
            let back = edges.binary_search(&(b, a)).map(|_| 1);
            return Err(format!("edge {a}-{b} used {} times, back {:?}", run.len(), back.ok()));
        }
    }
    Ok(volume as f32)
}

#[test]
fn a_parts_positions_are_the_vertices_its_triangles_use() {
    for b in bodies_to_mesh() {
        let m = mesh(&b);
        for part in &m.parts {
            let (lo, hi) = (part.vertex_first, part.vertex_first + part.vertex_count);
            assert!(m.part_indices(part).iter().all(|i| (lo..hi).contains(i)), "{} {:?}", b.id, part.role);
            assert_eq!(m.part_positions(part).len(), part.vertex_count as usize);
            // The box of its positions is the box of what it draws, but for a panel's skin, whose
            // three parts share the panel's vertices.
            if !matches!(part.role, Role::Glass | Role::Shell | Role::Back) {
                let drawn = part_bounds(&m, part);
                let all = m.part_positions(part).iter().fold(([f32::MAX; 3], [f32::MIN; 3]), |(lo, hi), p| {
                    (std::array::from_fn(|k| lo[k].min(p[k])), std::array::from_fn(|k| hi[k].max(p[k])))
                });
                assert_eq!(drawn, all, "{} {:?}", b.id, part.role);
            }
        }
    }
}

/// The box a part's vertices fill.
fn part_bounds(m: &Mesh, part: &Part) -> ([f32; 3], [f32; 3]) {
    m.part_indices(part).iter().map(|&i| m.positions[i as usize]).fold(([f32::MAX; 3], [f32::MIN; 3]), |(lo, hi), p| {
        (std::array::from_fn(|k| lo[k].min(p[k])), std::array::from_fn(|k| hi[k].max(p[k])))
    })
}

fn bodies_to_mesh() -> Vec<Arc<Body>> {
    let mut out = all().to_vec();
    out.push(for_apple_type(&apple_type("iPhone-19-Pro", "iPhone 19 Pro", "iPhone", (1206, 2622), 3)).expect("generic"));
    let mut square = kind(Platform::Android, FormFactor::Watch).profile();
    square.shape = Shape::Rectangle;
    out.push(for_profile(&square).expect("square watch"));
    out.extend(unlisted_foldables());
    out.extend(with_extras());
    out
}

/// A foldable's `config.ini` hinge keys, with the screen's.
fn hinge_config(ty: u8, sub_type: u8, ranges: &str, area: Option<&str>) -> impl Fn(&str) -> Option<String> {
    let mut map: HashMap<&str, String> = HashMap::new();
    for (k, v) in [
        ("tag.id", "google_apis"),
        ("hw.lcd.width", "1080"),
        ("hw.lcd.height", "2640"),
        ("hw.lcd.density", "420"),
        ("hw.sensor.hinge", "yes"),
        ("hw.sensor.hinge.defaults", "180"),
        ("hw.displayRegion.0.1.xOffset", "0"),
        ("hw.displayRegion.0.1.yOffset", "0"),
        ("hw.displayRegion.0.1.width", "720"),
        ("hw.displayRegion.0.1.height", "748"),
    ] {
        map.insert(k, v.to_owned());
    }
    map.insert("hw.sensor.hinge.type", ty.to_string());
    map.insert("hw.sensor.hinge.sub_type", sub_type.to_string());
    map.insert("hw.sensor.hinge.ranges", ranges.to_owned());
    if let Some(a) = area {
        map.insert("hw.sensor.hinge.areas", a.to_owned());
    }
    move |k| map.get(k).cloned()
}

/// The body of an unlisted foldable whose AVD has this hinge.
fn avd_foldable(name: &str, get: impl Fn(&str) -> Option<String>) -> Arc<Body> {
    let profile = sim_core::form_factor::android_profile(&get);
    assert_eq!(profile.kind.form_factor, FormFactor::Foldable);
    for_android_hinge(name, &profile, fold::Hinge::from_config(&get).as_ref()).expect("body")
}

/// Unlisted foldables as AVDs describe them: a flip, a book over a shorter range, and a dual-screen
/// device with a physical hinge between its screens.
fn unlisted_foldables() -> Vec<Arc<Body>> {
    vec![
        avd_foldable("flip", hinge_config(0, 0, "0-180", None)),
        avd_foldable("shallow_book", hinge_config(1, 0, "0-120", Some("540-0-0-2640"))),
        avd_foldable("two_screens", hinge_config(1, 1, "0-360", Some("1080-0-84-1800"))),
    ]
}

#[test]
fn meshes_are_well_formed() {
    let check = |b: &Arc<Body>| {
        let m = mesh(b);
        let id = &b.id;
        let n = m.positions.len();
        assert!(n > 0 && m.normals.len() == n && m.uvs.len() == n, "{id}");
        assert_eq!(m.indices.len() % 3, 0, "{id}");
        assert!(m.indices.iter().all(|&i| (i as usize) < n), "{id}: indices in range");
        assert_eq!(m.parts.iter().map(|p| p.count as usize).sum::<usize>(), m.indices.len(), "{id}: parts cover the indices");
        assert!(m.normals.iter().all(|v| (dot(*v, *v).sqrt() - 1.0).abs() < 1e-4), "{id}: unit normals");
        assert!(m.uvs.iter().all(|uv| uv.iter().all(|c| (0.0..=1.0).contains(c))), "{id}: uvs in 0..1");
        let panels = b.panels().len();
        for panel in 0..panels {
            // The shell and the screens set into it close up, and face out.
            // The panel's skin: its cover glass, band and back (the slab's own parts, before any
            // block of the same role) with the screens set into them.
            let skin = |p: &&Part| p.panel == panel && matches!(p.role, Role::Glass | Role::Shell | Role::Back | Role::Screen(_));
            let outer: Vec<Part> =
                m.parts.iter().take_while(|p| !matches!(p.role, Role::Cutout | Role::Bump | Role::Recess)).filter(skin).copied().collect();
            assert_eq!(outer.iter().filter(|p| p.role == Role::Shell).count(), 1, "{id}: one band per panel");
            assert!(outer.iter().any(|p| p.role == Role::Glass), "{id}: cover glass round the front screen");
            assert!(outer.iter().any(|p| matches!(p.role, Role::Back | Role::Glass) && p.first > outer[0].first), "{id}: a back");
            let v = closed_volume(&m, &outer).unwrap_or_else(|e| panic!("{id} panel {panel}: {e}"));
            let p = b.panels()[panel];
            let slab = p.size[0] * p.size[1] * b.size[2];
            assert!(v > 0.6 * slab && v <= slab * 1.001, "{id} panel {panel}: volume {v} of {slab}");
        }
        for part in m.parts.iter().filter(|p| !matches!(p.role, Role::Shell | Role::Glass | Role::Back | Role::Screen(_) | Role::Cutout)) {
            let v = closed_volume(&m, &[*part]).unwrap_or_else(|e| panic!("{id} {:?}: {e}", part.role));
            assert!(v > 0.0, "{id} {:?} faces out", part.role);
        }
        // Each extra block is the last parts, in order: its own role and panel, watertight,
        // facing out, and about the box it describes.
        let extras = &m.parts[m.parts.len() - b.extras.len()..];
        for (x, part) in b.extras.iter().zip(extras) {
            let what = format!("{id} {:?} at {:?}", x.role, x.center);
            assert!(
                !matches!(x.role, Role::Shell | Role::Glass | Role::Back | Role::Recess | Role::Screen(_) | Role::Cutout),
                "{what}: a block is a solid part"
            );
            assert_eq!((part.role, part.panel), (x.role, b.panel_at([x.center[0], x.center[1]])), "{what}");
            let v = closed_volume(&m, &[*part]).unwrap_or_else(|e| panic!("{what}: {e}"));
            let cube = x.size[0] * x.size[1] * x.size[2];
            assert!(v > 0.5 * cube && v <= cube * 1.001, "{what}: volume {v} of {cube}");
            // A block that leans (a band's segment) fills another box than its own.
            let (lo, hi) = part_bounds(&m, part);
            for k in (0..3).filter(|_| x.tilt == 0.0) {
                let (want_lo, want_hi) = (x.center[k] - x.size[k] / 2.0, x.center[k] + x.size[k] / 2.0);
                assert!((lo[k] - want_lo).abs() < 1e-3 && (hi[k] - want_hi).abs() < 1e-3, "{what}: axis {k} spans {lo:?}..{hi:?}");
            }
        }
        // Each triangle winds the way its normals face.
        for part in &m.parts {
            for t in m.part_indices(part).chunks(3) {
                let [a, b2, c] = [0, 1, 2].map(|i| t[i] as usize);
                let g = cross(sub(m.positions[b2], m.positions[a]), sub(m.positions[c], m.positions[a]));
                if dot(g, g) < 1e-12 {
                    continue;
                }
                let avg = [0, 1, 2].map(|k| m.normals[a][k] + m.normals[b2][k] + m.normals[c][k]);
                assert!(dot(g, avg) > 0.0, "{id} {:?}: a triangle faces in", part.role);
            }
        }
        // Each screen's UVs span 0..1 (across both panels of a foldable's inner screen), with v
        // growing down the screen, and its face covers the screen's rect.
        for s in &b.screens {
            let verts: Vec<usize> = m
                .parts
                .iter()
                .filter(|p| p.role == Role::Screen(s.display))
                .flat_map(|p| m.part_indices(p).iter().map(|&i| i as usize))
                .collect();
            assert!(!verts.is_empty(), "{id} {:?} is drawn", s.display);
            let span = |f: &dyn Fn(usize) -> f32| verts.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &i| (lo.min(f(i)), hi.max(f(i))));
            for k in 0..2 {
                let (lo, hi) = span(&|i| m.uvs[i][k]);
                assert!(lo.abs() < 1e-4 && (hi - 1.0).abs() < 1e-4, "{id} {:?}: uv {k} spans {lo}..{hi}", s.display);
            }
            let top = verts.iter().copied().max_by(|&i, &j| m.positions[i][1].total_cmp(&m.positions[j][1])).expect("top");
            assert!(m.uvs[top][1] < 1e-4, "{id} {:?}: v is 0 at the top", s.display);
            let [l, r, bottom, t] = s.rect();
            let (x0, x1) = span(&|i| m.positions[i][0]);
            let (y0, y1) = span(&|i| m.positions[i][1]);
            assert!([x0 - l, x1 - r, y0 - bottom, y1 - t].iter().all(|d| d.abs() < 1e-3), "{id} {:?}: face is the rect", s.display);
            // A foldable's inner screen is two halves, one per panel, that meet at the hinge.
            if b.fold.is_some() && s.display == Display::Inner {
                halves_meet(b, &m);
            }
            let z = m.positions[verts[0]][2];
            let face = if s.face == Face::Front { b.size[2] / 2.0 } else { -b.size[2] / 2.0 };
            assert!((z - face).abs() < 1e-4, "{id} {:?}: on its face", s.display);
        }
    };
    for_each_parallel(&bodies_to_mesh(), check);
}

/// Runs `check` on every item, spread over a few threads: the items are independent and each is
/// the cost, so a sweep's wall time is its work over the cores (at most four) instead of the sum.
fn for_each_parallel<T: Sync>(items: &[T], check: impl Fn(&T) + Sync) {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4);
    std::thread::scope(|scope| {
        for k in 0..threads {
            let check = &check;
            scope.spawn(move || items.iter().skip(k).step_by(threads).for_each(check));
        }
    });
}

#[test]
fn meshes_are_cached_per_device_type() {
    let b = get("iPhone-17-Pro").expect("row");
    let first = cached_mesh(&b);
    assert!(Arc::ptr_eq(&first, &cached_mesh(&b)), "the same mesh");
    assert!(Arc::ptr_eq(&b, &get("iPhone-17-Pro").expect("row")), "the same body");
    assert_eq!(*first, mesh(&b));
    let other = cached_mesh(&get("iPhone-17").expect("row"));
    assert!(!Arc::ptr_eq(&first, &other));
}

fn apply(m: &[[f32; 4]; 4], p: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|i| m[0][i] * p[0] + m[1][i] * p[1] + m[2][i] * p[2] + m[3][i])
}

/// The vertices of a foldable's inner screen on each panel.
fn inner_halves(m: &Mesh) -> [Vec<[f32; 3]>; 2] {
    [0, 1].map(|panel| {
        m.parts
            .iter()
            .filter(|p| p.panel == panel && p.role == Role::Screen(Display::Inner))
            .flat_map(|p| m.part_indices(p).iter().map(|&i| m.positions[i as usize]))
            .collect()
    })
}

/// A foldable's inner screen halves reach the hinge: both stop half the body's screen gap short
/// of it (none for one flexible display, where they meet exactly), spanning the same stretch of
/// it. A flexible display's two edges are then the same line at every angle it folds in to, the
/// halves bending at the hinge.
fn halves_meet(b: &Body, m: &Mesh) {
    let id = &b.id;
    let f = b.fold.expect("a fold");
    let (a, o) = if f.hinge.vertical { (0, 1) } else { (1, 0) };
    let [h0, h1] = inner_halves(m);
    assert!(!h0.is_empty() && !h1.is_empty(), "{id}: a half on each panel");
    let near0 = h0.iter().map(|p| p[a]).fold(f32::MIN, f32::max);
    let near1 = h1.iter().map(|p| p[a]).fold(f32::MAX, f32::min);
    let half_gap = f.screen_gap / 2.0;
    assert!((near0 - (f.hinge.at - half_gap)).abs() < 1e-4, "{id}: panel 0's half ends at {near0}");
    assert!((near1 - (f.hinge.at + half_gap)).abs() < 1e-4, "{id}: panel 1's half starts at {near1}");
    let edge = |half: &[[f32; 3]], x: f32| half.iter().filter(|p| (p[a] - x).abs() < 1e-4).copied().collect::<Vec<_>>();
    let (e0, e1) = (edge(&h0, near0), edge(&h1, near1));
    let reach = |e: &[[f32; 3]]| e.iter().map(|p| p[o]).fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
    let ((lo0, hi0), (lo1, hi1)) = (reach(&e0), reach(&e1));
    assert!((lo0 - lo1).abs() < 1e-4 && (hi0 - hi1).abs() < 1e-4, "{id}: the edges span {lo0}..{hi0} and {lo1}..{hi1}");
    if f.screen_gap > 0.0 {
        return;
    }
    let (lo, hi) = f.hinge.range;
    for angle in [lo, (lo + HingeAxis::FLAT.min(hi)) / 2.0, HingeAxis::FLAT.min(hi)] {
        let turn = f.hinge.transform(angle);
        let moved: Vec<[f32; 3]> = e1.iter().map(|&p| apply(&turn, p)).collect();
        let same = |p: &[f32; 3], q: &[f32; 3]| (0..3).all(|k| (p[k] - q[k]).abs() < 1e-3);
        assert!(moved.iter().all(|p| e0.iter().any(|q| same(p, q))), "{id} at {angle}°: panel 1's edge leaves panel 0's");
        assert!(e0.iter().all(|q| moved.iter().any(|p| same(p, q))), "{id} at {angle}°: panel 0's edge leaves panel 1's");
    }
}

/// A foldable has its two panels either side of the hinge, in the order the transform folds them,
/// a screen half on each, and a hinge that closes and opens through `range`.
fn check_fold(b: &Body, vertical: bool, range: (f32, f32)) {
    let id = &b.id;
    let f = b.fold.expect("a fold");
    assert!(f.hinge.vertical == vertical && f.hinge.range == range, "{id}: {:?}", f.hinge);
    let a = usize::from(!vertical);
    let [p0, p1] = f.panels;
    let t = b.size[2];
    assert!(
        close(p0.size[a] + p1.size[a], b.size[a], EXACT) && close(p0.size[1 - a], b.size[1 - a], EXACT),
        "{id}: the panels make the body"
    );
    assert!(p0.center[a] < f.hinge.at && p1.center[a] > f.hinge.at, "{id}: one either side");
    assert_eq!(f.hinge_side(0), if vertical { Side::Right } else { Side::Top }, "{id}");
    assert_eq!(f.hinge_side(1), if vertical { Side::Left } else { Side::Bottom }, "{id}");
    let m = mesh(b);
    for panel in [0, 1] {
        assert!(m.parts.iter().any(|p| p.panel == panel && p.role == Role::Screen(Display::Inner)), "{id}: inner screen on {panel}");
    }
    // A point of panel 1 at `z`, on the line through its center across the hinge.
    let on_axis = |z: f32| {
        let mut p = [0.0, 0.0, z];
        p[a] = p1.center[a];
        p
    };
    // Flat is where the mesh is authored (when the hinge opens that far); closed folds panel 1
    // onto panel 0, screen to screen.
    if range.1 >= HingeAxis::FLAT {
        let flat = f.hinge.transform(HingeAxis::FLAT);
        let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        assert!(flat.iter().flatten().zip(ident.iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-6), "{id}: flat");
    }
    let closed = f.hinge.transform(range.0);
    let q = apply(&closed, on_axis(t / 2.0));
    assert!((q[a] - (2.0 * f.hinge.at - p1.center[a])).abs() < 1e-3 && (q[2] - t / 2.0).abs() < 1e-3, "{id}: closed {q:?}");
    let back = apply(&closed, on_axis(-t / 2.0));
    assert!((back[2] - 1.5 * t).abs() < 1e-3, "{id}: panel 1's back is on top {back:?}");
    if range.1 > 180.0 {
        // Folded all the way back, the backs meet.
        let q = apply(&f.hinge.transform(range.1), on_axis(-t / 2.0));
        assert!((q[a] - (2.0 * f.hinge.at - p1.center[a])).abs() < 1e-3 && (q[2] + t / 2.0).abs() < 1e-3, "{id}: flipped {q:?}");
    }
    // Half open, panel 1 stands up off the front.
    let up = apply(&f.hinge.transform(90.0f32.clamp(range.0, range.1)), on_axis(t / 2.0));
    assert!(up[2] > t && (up[a] - f.hinge.at).abs() < 1e-3, "{id}: half open {up:?}");
}

#[test]
fn foldables_have_two_panels_and_a_hinge() {
    for (id, range) in
        [("pixel_fold", fold::pixel_fold().hinge.range), ("surface_duo", fold::dual_screen().hinge.range), ("iPhone-Duo", (0.0, 180.0))]
    {
        check_fold(&get(id).expect("foldable"), true, range);
    }
    let pf = get("pixel_fold").expect("pixel fold");
    let outer = pf.screen(Display::Outer).expect("outer screen");
    assert_eq!((outer.face, pf.panel_at(outer.center)), (Face::Back, 0), "the cover screen is on the back of the left panel");
    assert!(get("iPhone-17").expect("phone").fold.is_none());
}

#[test]
fn a_flexible_inner_screen_is_one_face_across_the_hinge() {
    // One flexible display: the halves meet at the hinge, with no strip of body between them, and
    // each is on its own panel so the face bends there.
    for id in ["pixel_fold", "iPhone-Duo"] {
        let b = get(id).expect("foldable");
        let f = b.fold.expect("a fold");
        assert_eq!(f.screen_gap, 0.0, "{id}");
        let m = mesh(&b);
        halves_meet(&b, &m);
        let [h0, h1] = inner_halves(&m);
        let (right0, left1) = (h0.iter().map(|p| p[0]).fold(f32::MIN, f32::max), h1.iter().map(|p| p[0]).fold(f32::MAX, f32::min));
        assert!(right0 == left1 && right0 == f.hinge.at, "{id}: {right0} meets {left1} at {}", f.hinge.at);
        // The face is as wide as the screen, across the hinge.
        let s = b.screen(Display::Inner).expect("inner");
        assert!(close(
            h1.iter().map(|p| p[0]).fold(f32::MIN, f32::max) - h0.iter().map(|p| p[0]).fold(f32::MAX, f32::min),
            s.size()[0],
            EXACT
        ));
    }
    // Two real screens keep the hinge's width between them: the Surface Duo's 84 px at 401 ppi.
    let duo = get("surface_duo").expect("dual screen");
    let f = duo.fold.expect("a fold");
    assert!(close(f.screen_gap, 84.0 * MM_PER_INCH / 401.0, EXACT), "{}", f.screen_gap);
    let m = mesh(&duo);
    halves_meet(&duo, &m);
    let [h0, h1] = inner_halves(&m);
    let gap = h1.iter().map(|p| p[0]).fold(f32::MAX, f32::min) - h0.iter().map(|p| p[0]).fold(f32::MIN, f32::max);
    assert!(close(gap, f.screen_gap, EXACT), "two screens {gap} mm apart");
}

#[test]
fn an_unlisted_foldable_takes_its_avds_hinge() {
    // A flip: the fold runs across the screen, the lid on top.
    let flip = avd_foldable("flip", hinge_config(0, 0, "0-180", None));
    check_fold(&flip, false, (0.0, 180.0));
    let f = flip.fold.expect("a fold");
    assert_eq!(f.screen_gap, 0.0, "a fold in one screen");
    assert!(f.panels[0].center[1] < 0.0 && f.panels[1].center[1] > 0.0, "the lid is panel 1, on top");
    assert!(close(f.panels[0].size[0], flip.size[0], EXACT) && close(f.panels[0].size[1] * 2.0, flip.size[1], EXACT));
    let s = flip.screen(Display::Inner).expect("inner");
    assert_eq!(s.px, (1080, 2640));
    assert!(flip.size[1] > flip.size[0], "a flip's body is as tall as its screen");
    let outer = flip.screen(Display::Outer).expect("cover screen");
    assert_eq!((outer.px, outer.face, flip.panel_at(outer.center)), ((720, 748), Face::Back, 1), "on the back of the lid");
    assert!(flip.bump.is_some_and(|b| flip.panel_at(b.center) == 1), "the camera is on the lid too");
    halves_meet(&flip, &mesh(&flip));
    // The hinge's own range, and a vertical hinge over it, not the default 0-180° book.
    let shallow = avd_foldable("shallow_book", hinge_config(1, 0, "0-120", Some("540-0-0-2640")));
    check_fold(&shallow, true, (0.0, 120.0));
    // Two screens with a physical hinge between them, the gap the hinge's width at the AVD's density.
    let duo = avd_foldable("two_screens", hinge_config(1, 1, "0-360", Some("1080-0-84-1800")));
    check_fold(&duo, true, (0.0, 360.0));
    assert!(close(duo.fold.expect("a fold").screen_gap, 84.0 * MM_PER_INCH / 420.0, EXACT));
    halves_meet(&duo, &mesh(&duo));
    // The bodies are told apart by their hinge, and cached by it.
    let again = avd_foldable("flip", hinge_config(0, 0, "0-180", None));
    assert!(Arc::ptr_eq(&flip, &again) && !Arc::ptr_eq(&flip, &shallow));
    // Without a hinge description the body is the vertical 0-180° book it always was; so is a
    // profile that is not a foldable, whatever hinge it is handed.
    let get = hinge_config(0, 0, "0-180", None);
    let profile = sim_core::form_factor::android_profile(&get);
    let book = for_android("flip", &profile).expect("body");
    check_fold(&book, true, (0.0, 180.0));
    assert_eq!(for_profile(&profile).map(|b| b.id.clone()), Some(book.id.clone()));
    let hinge = fold::Hinge::from_config(&get);
    let phone = kind(Platform::Android, FormFactor::Phone).profile();
    assert_eq!(for_profile_hinge(&phone, hinge.as_ref()).map(|b| b.id.clone()), for_profile(&phone).map(|b| b.id.clone()));
    // A hinge range that can't be a hinge's falls back to the default.
    let mut odd = fold::pixel_fold().hinge;
    odd.range = (200.0, 100.0);
    let body = for_profile_hinge(&foldable_profile(&fold::pixel_fold()), Some(&odd)).expect("body");
    assert_eq!(body.fold.map(|f| f.hinge.range), Some((0.0, 180.0)));
}

#[test]
fn the_iphone_duo_inner_screen_lies_on_its_side() {
    // The face is landscape (2853x2007) and its UVs are upright: (0, 0) at its top-left, u to the
    // right, v down. The frame arrives 2007x2853 and goes on a quarter turn clockwise.
    let b = get("iPhone-Duo").expect("duo");
    let s = b.screen(Display::Inner).expect("inner");
    assert_eq!(s.px, (2853, 2007));
    let [w, h] = s.size();
    assert!(close(w / h, 2853.0 / 2007.0, EXACT));
    let m = mesh(&b);
    let verts: Vec<usize> = m
        .parts
        .iter()
        .filter(|p| p.role == Role::Screen(Display::Inner))
        .flat_map(|p| m.part_indices(p).iter().map(|&i| i as usize))
        .collect();
    let [l, r, bottom, top] = s.rect();
    for &i in &verts {
        let [x, y, _] = m.positions[i];
        let want = [(x - l) / (r - l), (top - y) / (top - bottom)];
        assert!((m.uvs[i][0] - want[0]).abs() < 1e-4 && (m.uvs[i][1] - want[1]).abs() < 1e-4, "uv {:?} at ({x}, {y})", m.uvs[i]);
    }
    // The face's own corners, by extreme vertices.
    let extreme = |key: &dyn Fn(usize) -> f32| verts.iter().copied().max_by(|&i, &j| key(i).total_cmp(&key(j))).expect("vertex");
    let (left, right) = (extreme(&|i| -m.positions[i][0]), extreme(&|i| m.positions[i][0]));
    let (upper, lower) = (extreme(&|i| m.positions[i][1]), extreme(&|i| -m.positions[i][1]));
    assert!(m.uvs[left][0] < 1e-4 && (m.uvs[right][0] - 1.0).abs() < 1e-4, "u runs left to right");
    assert!(m.uvs[upper][1] < 1e-4 && (m.uvs[lower][1] - 1.0).abs() < 1e-4, "v runs top to bottom");
    // The frame's (u, v) on the face, a quarter turn clockwise: its top-left corner lands on the
    // face's top-right, its top-right on the bottom-right, its bottom-left on the top-left.
    let onto_face = |[u, v]: [f32; 2]| [1.0 - v, u];
    let into_frame = |[u, v]: [f32; 2]| [v, 1.0 - u];
    assert_eq!(onto_face([0.0, 0.0]), [1.0, 0.0]);
    assert_eq!(onto_face([1.0, 0.0]), [1.0, 1.0]);
    assert_eq!(onto_face([0.0, 1.0]), [0.0, 0.0]);
    for uv in [[0.0, 0.0], [0.3, 0.8], [1.0, 1.0], [0.5, 0.25]] {
        assert_eq!(onto_face(into_frame(uv)), uv, "the two maps are inverses");
    }
    // The frame's right edge is the face's bottom: `swipe --edge right` goes home from there.
    assert_eq!(onto_face([1.0, 0.5])[1], 1.0);
    // Its 2007x2853 pixels fill the 2853x2007 face turned: the frame's aspect is the face's flipped.
    assert!(close(2007.0 / 2853.0, h / w, EXACT));
}

/// FNV-1a over a body's every field (its `Debug`; a body with no extras prints as it did before
/// `extras` existed) and its mesh: equal fingerprints are the same body and the same triangles.
/// Every float is first put on a grid ([`on_grid`]: positions to 1/64 mm, everything else to
/// 1/1024), so values a rounding apart hash the same.
pub(super) fn fingerprint(b: &Body) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for &x in bytes {
            h = (h ^ u64::from(x)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    let fields = format!("{b:?}").replace(", rings: []", "").replace(", sculpts: []", "").replace(", extras: []", "");
    eat(floats_on_grid(&fields, FINE).as_bytes());
    let m = mesh(b);
    m.positions.iter().for_each(|v| v.iter().for_each(|&c| eat(&on_grid(c, MM).to_le_bytes())));
    m.normals.iter().for_each(|v| v.iter().for_each(|&c| eat(&on_grid(c, FINE).to_le_bytes())));
    m.uvs.iter().for_each(|v| v.iter().for_each(|&c| eat(&on_grid(c, FINE).to_le_bytes())));
    m.indices.iter().for_each(|i| eat(&i.to_le_bytes()));
    m.parts.iter().for_each(|p| eat(floats_on_grid(&format!("{p:?}"), FINE).as_bytes()));
    h
}

/// The grid a fingerprint puts positions on: 1/64 mm, far under anything drawn.
const MM: f32 = 64.0;
/// The grid for normals, UVs and a body's fields.
pub(super) const FINE: f32 = 1024.0;

/// `x` as a whole number of `1/scale` steps. `scale` is a power of two, so the multiply is exact
/// and only the rounding decides. A pin hashes these rather than raw bits: `sin` and `cos` can
/// come out an ulp apart between a debug and a release build (LLVM folds calls on constants at
/// compile time, where the platform's libm runs them at run time, #1532), and an ulp almost never
/// crosses a step.
fn on_grid(x: f32, scale: f32) -> i64 {
    (x * scale).round() as i64
}

/// `text` (a `Debug`) with each float in it (a number with a `.` or an exponent) replaced by its
/// [`on_grid`] step; names, integers and everything else as they were.
pub(super) fn floats_on_grid(text: &str, scale: f32) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let starts = c.is_ascii_digit() || (c == '-' && rest[1..].starts_with(|d: char| d.is_ascii_digit()));
        let after_word = out.chars().next_back().is_some_and(|p| p.is_alphanumeric() || p == '_');
        if !starts || after_word {
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        let len = rest[1..].find(|d: char| !(d.is_ascii_digit() || matches!(d, '.' | 'e' | 'E' | '-' | '+'))).map_or(rest.len(), |i| i + 1);
        let token = &rest[..len];
        match token.parse::<f32>() {
            Ok(x) if token.contains(['.', 'e', 'E']) => out.push_str(&on_grid(x, scale).to_string()),
            _ => out.push_str(token),
        }
        rest = &rest[len..];
    }
    out
}

/// A fingerprint's floats: an ulp's difference lands on the same step, a visible one does not;
/// names with digits in them are left alone.
#[test]
fn fingerprints_put_floats_on_a_grid() {
    let x = 12.345_f32;
    let ulp = f32::from_bits(x.to_bits() + 1);
    assert_eq!(on_grid(x, MM), on_grid(ulp, MM));
    assert_ne!(on_grid(x, MM), on_grid(x + 0.05, MM), "a twentieth of a mm shows");
    assert_eq!(on_grid(-0.5, FINE), -512);
    assert_eq!(
        floats_on_grid("Screen { ppi: 460.0, px: (1206, 2622), r: -0.25, t: 1e-3 }", 4.0),
        "Screen { ppi: 1840, px: (1206, 2622), r: -1, t: 0 }"
    );
    assert_eq!(floats_on_grid("iPhone-17-Pro pixel_9e Some(2.5)", 2.0), "iPhone-17-Pro pixel_9e Some(5)");
    let (a, b) = (format!("{:?}", [x]), format!("{:?}", [ulp]));
    assert_ne!(a, b);
    assert_eq!(floats_on_grid(&a, FINE), floats_on_grid(&b, FINE));
}

#[test]
fn phone_tablet_and_foldable_bodies_are_pinned() {
    // Every phone, tablet and foldable body and its mesh; the watches' own pin is in watch.rs.
    // #500 took these so that splitting the form factors into modules changed none of them;
    // #590 redrew every body (cover glass, band and back as separate parts, continuous corners,
    // recessed keys, camera housings and lenses, finishes) and took them again; #1355 moved each
    // Dynamic Island to where iOS reports it (ios_display.rs); #1469 rebuilt the Pixels (visors, colors from
    // a table, the Pixel 9 Pro Fold) and the generic Android phone and tablet; #1470 the iPads (colors,
    // ringed lenses, the Pro's Smart Connector, ports), the Surface Duo and the iPhone Duo's plateau. A
    // change here is a change to how a device looks: update the values with the change.
    let mut bodies: Vec<Arc<Body>> = all().to_vec();
    bodies.push(for_apple_type(&apple_type("iPhone-19-Pro", "iPhone 19 Pro", "iPhone", (1206, 2622), 3)).expect("generic"));
    bodies.extend(unlisted_foldables());
    let by_id: HashMap<&str, u64> = bodies.iter().map(|b| (b.id.as_str(), fingerprint(b))).collect();
    let got: Vec<(&str, u64)> = PINS.iter().map(|&(id, _)| (id, by_id.get(id).copied().unwrap_or_default())).collect();
    assert_eq!(got, PINS, "{got:#x?}");
    // Every phone, tablet and foldable row is pinned.
    for b in all().iter().filter(|b| matches!(b.form_factor, FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable)) {
        assert!(PINS.iter().any(|(id, _)| *id == b.id), "{} has no pin", b.id);
    }
}

/// One pin per body, one line each, sorted by id: a slice, so adding one touches only its own line.
const PINS: &[(&str, u64)] = &[
    ("android-foldable-1080x2640-420dpi-rectangle-folded-720x748-horizontal-hinge-0-180-gap0", 0x77c708994a904b9e),
    ("android-foldable-1080x2640-420dpi-rectangle-folded-720x748-vertical-hinge-0-120-gap0", 0x8d41682d75528a71),
    ("android-foldable-1080x2640-420dpi-rectangle-folded-720x748-vertical-hinge-0-360-gap84", 0x7d2856abca80988c),
    ("android-foldable-2208x1840-420dpi-rectangle-folded-1080x2092", 0xb9962b2a63e6073c),
    ("android-phone-720x1280-320dpi-rounded", 0xd08d8ff0f29d80ad),
    ("android-tablet-2560x1600-320dpi-rounded", 0x61a95ec5282d256b),
    ("iPad-A16", 0xef2865037c068445),
    ("iPad-Air-11-inch-M3", 0xb4d56d43c45b3213),
    ("iPad-Air-13-inch-M3", 0x560054424f55ef27),
    ("iPad-Pro-11-inch-M4", 0xf3a6c9d8ca9c6995),
    ("iPad-Pro-13-inch-M4", 0xab9fd5b5a0a36ab0),
    ("iPad-mini-A17-Pro", 0xc25911f879503b7d),
    ("iPhone-16", 0x97fb39bfca9d79b),
    ("iPhone-16-Plus", 0x18f02f3e627901fb),
    ("iPhone-16-Pro", 0xa08cf8a0ff99aea),
    ("iPhone-16-Pro-Max", 0x6a9a7127b1a107a7),
    ("iPhone-16e", 0x72f08d7c5f39d4c2),
    ("iPhone-17", 0x8f0e9e0aee46cc03),
    ("iPhone-17-Pro", 0x9348f02ad3731f47),
    ("iPhone-17-Pro-Max", 0xb238b14dc9140461),
    ("iPhone-18-Pro", 0x94158d20eb6a5c1),
    ("iPhone-Air", 0x9265631e778ab143),
    ("iPhone-Duo", 0x2c924ac642a40b57),
    ("iPhone-SE-3rd-generation", 0x140fc33fa4ebd80f),
    ("ios-phone-1206x2622-3x-rounded", 0x80036079b9726435),
    ("pixel_8", 0x334c530e210ad692),
    ("pixel_8_pro", 0x989e10eb789e2595),
    ("pixel_9", 0xa5e357ab0672d7ec),
    ("pixel_9_pro", 0x9a400b4976d18f0d),
    ("pixel_9_pro_fold", 0xddac3e75478e6686),
    ("pixel_9_pro_xl", 0x7002769ab4a8f181),
    ("pixel_fold", 0xa2ddee8b0f881a58),
    ("pixel_tablet", 0xe489d8f548605b46),
    ("surface_duo", 0x8330b732f96d21bc),
];

/// A module that sizes its generic body another way (`SIZES_BY_DPI` false: a TV by its diagonal, a
/// headset by its eyepiece) passes the shared reference check with a screen of any size, while one
/// that sizes by dpi does not. The phone, tablet, foldable and watch rules stay by dpi.
#[test]
fn a_module_that_sizes_another_way_opts_out_of_the_dpi_check() {
    assert!([FormFactor::Phone, FormFactor::Tablet, FormFactor::Foldable, FormFactor::Watch].into_iter().all(sizes_by_dpi));
    let p = kind(Platform::Android, FormFactor::Phone).profile();
    // The image tag reaches only the modules that read it: a phone has one body per screen.
    let tagged = for_android_image("custom", &p, None, "google_apis").expect("phone");
    assert_eq!(tagged.id, for_profile(&p).expect("phone").id);
    let mut stub = (*for_profile(&p).expect("phone")).clone();
    reference_screen(&stub, &p, true);
    // The same screen drawn half again as large, as a nominal-diagonal TV would be.
    stub.screens[0].ppi /= 1.5;
    reference_screen(&stub, &p, false);
    let by_dpi = std::panic::catch_unwind(|| reference_screen(&stub, &p, true));
    assert!(by_dpi.is_err(), "a body at another size fails the dpi rule");
    // A wrong aspect or pixel count fails either way.
    stub.screens[0].px.0 += 1;
    assert!(std::panic::catch_unwind(|| reference_screen(&stub, &p, false)).is_err());
}

#[test]
fn has_body_is_what_each_form_factor_module_says() {
    assert!([FormFactor::Phone, FormFactor::Tablet, FormFactor::Foldable].into_iter().all(has_body));
    let modules = [
        (FormFactor::Watch, watch::ENABLED),
        (FormFactor::Tv, tv::ENABLED),
        (FormFactor::Auto, car::ENABLED),
        (FormFactor::Vision, headset::ENABLED),
    ];
    for (f, enabled) in modules {
        // An enabled module produces a body for its reference screen on every platform that has the form factor.
        if enabled {
            for platform in Platform::ALL {
                if let Ok(k) = Kind::new(platform, f) {
                    assert!(for_profile(&k.profile()).is_some(), "{f:?} is enabled but has no body on {platform:?}");
                }
            }
        }
        // A form factor with no body has no row, and no generic body on either platform.
        if !enabled {
            assert!(all().iter().all(|b| b.form_factor != f), "{f:?} has rows but no body");
            for platform in Platform::ALL {
                if let Ok(k) = Kind::new(platform, f) {
                    assert!(for_profile(&k.profile()).is_none(), "{f:?} on {platform:?}");
                }
            }
        }
    }
}

// --- #590: the bodies as the hardware is ---

/// The profile of an AVD made for a hardware definition with this screen.
fn avd_profile(form_factor: FormFactor, (w, h): (u32, u32), dpi: u32) -> Profile {
    kind(Platform::Android, form_factor).profile().with_screen(w, h, Density::Dpi(dpi))
}

#[test]
fn pixel_phones_and_the_tablet_are_rows_with_googles_dimensions() {
    // (hardware definition, width, height, depth mm, pixels, diagonal inches, rear lenses).
    let phones = [
        ("pixel_9", [72.0, 152.8, 8.5], (1080, 2424), 6.3, 2),
        ("pixel_9_pro", [72.0, 152.8, 8.5], (1280, 2856), 6.3, 3),
        ("pixel_9_pro_xl", [76.6, 162.8, 8.5], (1344, 2992), 6.8, 3),
        ("pixel_8", [70.8, 150.5, 8.9], (1080, 2400), 6.2, 2),
        ("pixel_8_pro", [76.5, 162.6, 8.8], (1344, 2992), 6.7, 3),
    ];
    for (id, size, px, inches, lenses) in phones {
        // An AVD made for the definition (the emulator's density, not the panel's) gets the row.
        let b = for_android(id, &avd_profile(FormFactor::Phone, px, 420)).unwrap_or_else(|| panic!("{id}: a body"));
        assert_eq!((b.id.as_str(), b.size, b.form_factor), (id, size, FormFactor::Phone));
        assert!(matches!(b.source, Source::Published(_)), "{id}");
        let s = b.screen(Display::Main).expect("screen");
        assert!(close(s.diagonal_inches(), inches, PUBLISHED), "{id}: {} in", s.diagonal_inches());
        assert_eq!(s.cutout.map(|c| c.kind), Some(CutoutKind::PunchHole), "{id}: a punch hole");
        // The camera bar crosses the back near the top, its lenses under one cover glass.
        let bar = b.bump.expect("camera bar");
        assert!(bar.size[0] > 0.6 * size[0] && bar.size[0] <= size[0] && bar.center[1] > 0.25 * size[1], "{id}: {bar:?}");
        assert!(bar.height >= 2.0, "{id}: the bar stands {} mm proud", bar.height);
        let count = |role| b.extras.iter().filter(|x| x.role == role).count();
        assert_eq!((count(Role::Camera), count(Role::Lens), count(Role::Flash)), (lenses, 1, 1), "{id}");
        let top = -size[2] / 2.0 - bar.height;
        for x in b.extras.iter() {
            let inside = (x.center[0] - bar.center[0]).abs() + x.size[0] / 2.0 <= bar.size[0] / 2.0
                && (x.center[1] - bar.center[1]).abs() + x.size[1] / 2.0 <= bar.size[1] / 2.0;
            assert!(inside, "{id}: {:?} is on the bar", x.role);
            assert!(x.center[2] - x.size[2] / 2.0 <= top + 1e-3, "{id}: {:?} reaches the bar's face", x.role);
        }
        assert_eq!(b.buttons.iter().map(|k| (k.name, k.side)).collect::<Vec<_>>(), [("power", Side::Right), ("volume", Side::Right)]);
        // A screen that isn't the definition's is not drawn on its row.
        let other = for_android(id, &avd_profile(FormFactor::Phone, (720, 1280), 320)).expect("generic");
        assert!(matches!(other.source, Source::Generic(_)), "{id}");
    }
    let tablet = for_android("pixel_tablet", &avd_profile(FormFactor::Tablet, (2560, 1600), 320)).expect("tablet");
    assert_eq!((tablet.id.as_str(), tablet.size), ("pixel_tablet", [258.0, 169.0, 8.1]));
    assert!(close(tablet.screens[0].diagonal_inches(), 10.95, PUBLISHED));
}

/// The `config.ini` keys an AVD made for the SDK's hardware definition `id` has (devices.xml's
/// resolution, density bucketed as avdmanager writes it), the screen scaled to a width of `scale`
/// when the AVD runs a smaller one (a farm AVD: `hw.lcd.width` 720 of 1280).
fn avd_config(id: &str, (w, h): (u32, u32), density: u32, scale: Option<u32>) -> impl Fn(&str) -> Option<String> {
    let (w, h) = scale.map_or((w, h), |nw| (nw, (u64::from(h) * u64::from(nw) / u64::from(w)) as u32));
    let keys = [
        ("hw.device.name", id.to_owned()),
        ("hw.device.manufacturer", "Google".to_owned()),
        ("hw.lcd.width", w.to_string()),
        ("hw.lcd.height", h.to_string()),
        ("hw.lcd.density", density.to_string()),
        ("tag.id", "google_apis".to_owned()),
        ("hw.keyboard", "yes".to_owned()),
    ];
    move |k| keys.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone())
}

#[test]
fn a_live_pixel_avd_gets_its_own_row_at_any_resolution() {
    // (hardware definition, devices.xml pixels, avdmanager's density, rear lenses): a phone AVD
    // as the desktop resolves its body, running the definition's own screen or a smaller one of
    // the same panel (the 720-wide screen a lane's AVD runs). #625: a live pixel_9_pro had a
    // generic body with two lenses, not the row's three.
    let phones = [
        ("pixel_9", (1080, 2424), 420, 2),
        ("pixel_9_pro", (1280, 2856), 480, 3),
        ("pixel_9_pro_xl", (1344, 2992), 480, 3),
        ("pixel_8", (1080, 2400), 420, 2),
        ("pixel_8_pro", (1344, 2992), 480, 3),
    ];
    for (id, px, density, lenses) in phones {
        for scale in [None, Some(720), Some(540)] {
            let config = avd_config(id, px, density, scale);
            let profile = sim_core::form_factor::android_profile(&config);
            assert_eq!(profile.kind.form_factor, FormFactor::Phone, "{id}");
            let b = for_android_image(id, &profile, None, "google_apis").expect("body");
            assert_eq!(b.id, id, "{id} at {scale:?}: the row, not a generic body");
            let cameras = b.extras.iter().filter(|x| x.role == Role::Camera).count();
            assert_eq!(cameras, lenses, "{id} at {scale:?}");
        }
        // Another panel under the same name (a different aspect) is not the row.
        let odd = sim_core::form_factor::android_profile(avd_config(id, (1080, 1920), 420, None));
        assert!(matches!(for_android(id, &odd).expect("generic").source, Source::Generic(_)), "{id}");
    }
}

#[test]
fn every_apple_row_resolves_from_what_a_live_device_reports() {
    // CoreSimulator reports a device type's identifier, name and screen in pixels: an iPhone or a
    // watch is its row, never a generic body. Coverage beside #625's Android fix, not a test of
    // it: an Apple row resolves by its identifier, a path `shows_scaled` doesn't touch.
    let mut checked = 0;
    for row in all().iter().filter(|b| b.platform == Platform::Ios && matches!(b.form_factor, FormFactor::Phone | FormFactor::Watch)) {
        let family = if row.form_factor == FormFactor::Phone { "iPhone" } else { "Apple Watch" };
        let ty = apple_type(&row.id, &row.name, family, row.screens[0].px, 3);
        let b = for_apple_type(&ty).unwrap_or_else(|| panic!("{}: a body", row.id));
        assert_eq!(b.id, row.id, "{}: resolves to its own row", row.id);
        checked += 1;
    }
    assert!(checked >= 10, "{checked} iPhone and watch rows");
}

#[test]
fn modern_phones_have_thin_even_bezels() {
    // From the body's edge to the screen: the band's rounded-over edge, then black under the cover
    // glass. Even on all four sides, and the black border 1 to 2.2 mm wide.
    for id in ["iPhone-17-Pro", "iPhone-17-Pro-Max", "iPhone-17", "iPhone-Air", "iPhone-16-Pro", "pixel_9", "pixel_9_pro", "pixel_9_pro_xl"]
    {
        let b = get(id).expect("row");
        let [l, r, bottom, top] = b.screens[0].rect();
        let [w, h, _] = b.size;
        let margins = [l + w / 2.0, w / 2.0 - r, bottom + h / 2.0, h / 2.0 - top];
        let (lo, hi) = margins.iter().fold((f32::MAX, f32::MIN), |(lo, hi), m| (lo.min(*m), hi.max(*m)));
        assert!(hi - lo < 0.45, "{id}: bezels {margins:?} are even");
        let border = lo - b.bevel;
        assert!((1.0..=2.2).contains(&border), "{id}: {border} mm of black border inside a {} mm band edge", b.bevel);
        assert!(hi < 3.7, "{id}: {hi} mm from the edge to the screen");
    }
    // A generic phone is drawn the same way: no thick slab round the screen.
    let generic = for_profile(&kind(Platform::Android, FormFactor::Phone).profile()).expect("generic");
    let [l, _, bottom, _] = generic.screens[0].rect();
    let [w, h, t] = generic.size;
    assert!(l + w / 2.0 <= 3.0 + 1e-4 && (l + w / 2.0 - (bottom + h / 2.0)).abs() < 1e-3 && t < 9.0);
}

#[test]
fn a_continuous_corner_reads_as_the_circular_one_it_stands_for() {
    let c = Corner::continuous(10.0);
    assert_eq!(c.exponent, 3.0);
    assert!(close(c.radius, 10.0 * CONTINUOUS_REACH, EXACT) && c.radius > 14.0);
    // Its middle is as far in from the corner as a 10 mm arc's: reach * (1 - 2^(-1/3)) is 1 - 2^(-1/2).
    let superellipse = c.radius * (1.0 - 0.5f32.powf(1.0 / 3.0));
    let circle = 10.0 * (1.0 - 0.5f32.sqrt());
    assert!((superellipse - circle).abs() < 1e-3, "{superellipse} vs {circle}");
    assert_eq!(Corner::round(4.0), Corner { radius: 4.0, exponent: 2.0 });
    // Phones, tablets and Apple Watches have continuous corners; a round watch is a circle.
    for id in ["iPhone-17-Pro", "pixel_9", "iPad-Pro-11-inch-M4", "pixel_tablet", "Apple-Watch-Series-10-46mm"] {
        assert_eq!(get(id).expect("row").corner.exponent, 3.0, "{id}");
    }
    assert_eq!(get("wearos_large_round").expect("row").corner.exponent, 2.0);
}

#[test]
fn a_panels_skin_is_cover_glass_a_band_and_a_back() {
    let parts = |b: &Body| mesh(b).parts.iter().map(|p| p.role).collect::<Vec<_>>();
    let phone = get("pixel_9").expect("row");
    let roles = parts(&phone);
    assert_eq!(roles[..4], [Role::Glass, Role::Shell, Role::Back, Role::Screen(Display::Main)]);
    // Flat cover glass lies in the front face; a crystal that wraps comes down the front edge.
    let front_reach = |b: &Body| {
        let m = mesh(b);
        let glass = m.parts.iter().find(|p| p.role == Role::Glass).expect("cover glass");
        b.size[2] / 2.0 - part_bounds(&m, glass).0[2]
    };
    assert!(front_reach(&phone).abs() < 1e-4, "flat glass");
    let watch = get("Apple-Watch-Series-10-46mm").expect("row");
    assert!(watch.finish.glass_wraps && (front_reach(&watch) - watch.bevel).abs() < 1e-3, "the crystal wraps {}", front_reach(&watch));
    // A back with a screen set into it (a book's cover screen) is cover glass too; its other
    // panel has a back.
    let fold = get("pixel_fold").expect("row");
    let m = mesh(&fold);
    let of_panel = |panel: usize| m.parts.iter().filter(|p| p.panel == panel).map(|p| p.role).take(3).collect::<Vec<_>>();
    assert_eq!(of_panel(0), [Role::Glass, Role::Shell, Role::Glass]);
    assert_eq!(of_panel(1), [Role::Glass, Role::Shell, Role::Back]);
    // Every row says what it is made of, in colors a display can show.
    for b in all() {
        let f = b.finish;
        assert!(f.frame_color.iter().chain(&f.back_color).all(|c| (0.0..=1.0).contains(c)), "{}", b.id);
    }
    assert_eq!(get("iPhone-16-Pro").expect("row").finish.frame, Surface::Titanium);
    assert_eq!(get("pixel_9_pro").expect("row").finish.back, Surface::MatteGlass);
    // #1469: a Pixel 9 is satin aluminum round a matte glass back; a Pro's band is polished.
    let nine = get("pixel_9").expect("row").finish;
    assert_eq!((nine.frame, nine.back), (Surface::Aluminum, Surface::Glass));
    assert_eq!(get("pixel_9_pro").expect("row").finish.frame, Surface::Polished);
}

/// #1469: each Pixel row is finished in the first of the colors Google sells it in, from one
/// table a front end can offer the others from (#1471).
#[test]
fn pixel_rows_are_finished_from_their_color_table() {
    let names = |id| colorways(id).iter().map(|c| c.name).collect::<Vec<_>>();
    assert_eq!(names("pixel_9"), ["Porcelain", "Obsidian", "Wintergreen", "Peony"]);
    for (id, first) in [
        ("pixel_9", "Porcelain"),
        ("pixel_9_pro", "Hazel"),
        ("pixel_9_pro_xl", "Obsidian"),
        ("pixel_8", "Obsidian"),
        ("pixel_8_pro", "Porcelain"),
        ("pixel_fold", "Porcelain"),
        ("pixel_9_pro_fold", "Porcelain"),
        ("pixel_tablet", "Porcelain"),
    ] {
        let b = get(id).unwrap_or_else(|| panic!("{id}: a row"));
        let colors = colorways(id);
        assert_eq!((colors[0].name, colors[0].finish), (first, b.finish), "{id}");
        assert!(colors.len() >= 2, "{id}: more than one color");
        for c in colors {
            assert!(c.finish.frame_color.iter().chain(&c.finish.back_color).all(|v| (0.0..=1.0).contains(v)), "{id} {}", c.name);
        }
        // Every Pixel is drawn whole at any detail: no part a software renderer would shed.
        assert!(!b.has_small_parts(), "{id}");
    }
    assert!(colorways("iPhone-17-Pro").is_empty());
}

/// #1469: a Pixel's visor is the band's metal with a polished rim round a satin top, its lenses
/// in dark rings under one black glass window; a generic Android phone wears the same visor.
#[test]
fn pixel_visors_have_a_polished_rim_a_satin_top_and_ringed_lenses() {
    let generic = for_profile(&kind(Platform::Android, FormFactor::Phone).profile()).expect("generic");
    for b in ["pixel_9", "pixel_9_pro", "pixel_9_pro_xl", "pixel_8", "pixel_8_pro", "pixel_9_pro_fold"]
        .map(|id| get(id).expect("row"))
        .iter()
        .chain([&generic])
    {
        let count = |role| b.extras.iter().filter(|x| x.role == role).count();
        assert_eq!((count(Role::Polish), count(Role::Satin), count(Role::Lens)), (1, 1, 1), "{}", b.id);
        assert_eq!(count(Role::LensRing), count(Role::Camera), "{}: a ring round each lens", b.id);
        assert_eq!(count(Role::Flash), 1, "{}", b.id);
    }
    // An Apple generic phone keeps its own bar.
    let apple = for_profile(&kind(Platform::Ios, FormFactor::Phone).profile()).expect("generic");
    assert!(!apple.extras.iter().any(|x| x.role == Role::Polish), "{}", apple.id);
}

/// #1469: the Pixel 9 Pro Fold is a row: an AVD made for its definition gets it, with both
/// screens at Google's sizes and the camera block in the back's top corner.
#[test]
fn the_pixel_9_pro_fold_is_a_row() {
    let mut p = kind(Platform::Android, FormFactor::Foldable).profile().with_screen(2076, 2152, Density::Dpi(390));
    if let Some(f) = &mut p.fold {
        (f.folded_width, f.folded_height) = (1080, 2424);
    }
    let b = for_android("pixel_9_pro_fold", &p).expect("body");
    assert_eq!((b.id.as_str(), b.size), ("pixel_9_pro_fold", [150.2, 155.2, 5.1]));
    assert!(close(b.screen(Display::Inner).expect("inner").diagonal_inches(), 8.0, PUBLISHED));
    assert!(close(b.screen(Display::Outer).expect("outer").diagonal_inches(), 6.3, PUBLISHED));
    let block = b.bump.expect("camera block");
    assert!(block.center[0] > b.size[0] / 4.0 && block.center[1] > 0.3 * b.size[1], "{block:?}");
    assert_eq!(b.panel_at(block.center), 1, "the block is on the half without the cover screen");
}

#[test]
fn keys_are_machined_into_the_band_where_its_outline_is() {
    for b in bodies_to_mesh() {
        let m = mesh(&b);
        // The body's own keys: an extra block may be a key too (a head unit's), with no recess.
        let own = &m.parts[..m.parts.len() - b.extras.len()];
        let keys: Vec<(usize, &Part)> = own.iter().enumerate().filter(|(_, p)| matches!(p.role, Role::Button | Role::Crown)).collect();
        assert_eq!(keys.len(), b.buttons.len() + usize::from(b.crown.is_some()), "{}", b.id);
        for (i, key) in keys {
            // Each key follows its recess, which is a little larger along and across the side and
            // barely stands off it.
            let recess = &m.parts[i - 1];
            assert_eq!((recess.role, recess.panel), (Role::Recess, key.panel), "{}: a recess under each key", b.id);
            let ((klo, khi), (rlo, rhi)) = (part_bounds(&m, key), part_bounds(&m, recess));
            let wider = (0..3).filter(|&k| rlo[k] < klo[k] - 0.1 && rhi[k] > khi[k] + 0.1).count();
            assert_eq!(wider, 2, "{}: the recess shows all round its key", b.id);
        }
    }
    // A phone's keys stand a fraction of a millimeter proud of a flat side.
    let phone = get("iPhone-17-Pro").expect("row");
    assert!(phone.buttons.iter().all(|k| k.depth <= 0.4), "{:?}", phone.buttons);
    let m = mesh(&phone);
    let side = m.parts.iter().filter(|p| p.role == Role::Button).map(|p| part_bounds(&m, p).1[0]).fold(f32::MIN, f32::max);
    assert!((side - (phone.size[0] / 2.0 + 0.35)).abs() < 1e-3, "{side}");
    // On a round case the key starts at the circle, not at its bounding box: its outer face is
    // its depth beyond the circle where the key is, and its back is inside the circle at its ends.
    let round = get("wearos_large_round").expect("row");
    let key = round.buttons[0];
    let r = round.size[0] / 2.0;
    let at = |y: f32| (r * r - y * y).sqrt();
    let m = mesh(&round);
    let part = m.parts.iter().find(|p| p.role == Role::Button).expect("the side button");
    let (lo, hi) = part_bounds(&m, part);
    assert!((hi[0] - (at(key.at) + key.depth)).abs() < 0.02, "outer face at {} on a {r} mm circle", hi[0]);
    assert!(hi[0] < r, "inside the bounding box: the old key floated out here");
    let far = key.at.abs() + key.length / 2.0;
    assert!(lo[0] < at(far), "its back, {}, is inside the circle at its far end, {}", lo[0], at(far));
}

#[test]
fn iphones_carry_their_cameras_dynamic_island_and_keys() {
    let lenses = |id: &str| get(id).expect("row").extras.iter().filter(|x| x.role == Role::Camera).count();
    // The Pro's three lenses and LiDAR window; two on the 17 and 16; one on the Air, 16e and SE.
    assert_eq!(
        (lenses("iPhone-17-Pro"), lenses("iPhone-16-Pro"), lenses("iPhone-17"), lenses("iPhone-Air"), lenses("iPhone-16e")),
        (4, 4, 2, 1, 1)
    );
    let pro = get("iPhone-17-Pro").expect("row");
    // The plateau runs nearly the body's width across the top of the back.
    let plateau = pro.bump.expect("plateau");
    assert!(plateau.size[0] > 0.88 * pro.size[0] && plateau.size[1] > 30.0 && plateau.center[0] == 0.0, "{plateau:?}");
    assert!(pro.size[1] / 2.0 - (plateau.center[1] + plateau.size[1] / 2.0) < 4.0, "near the top edge");
    // The Dynamic Island: a pill near the screen's top.
    let s = &pro.screens[0];
    let island = s.cutout.expect("island");
    assert_eq!(island.kind, CutoutKind::Island);
    assert!(island.size[0] > 3.0 * island.size[1] && s.size()[1] / 2.0 - island.center[1] < 6.0);
    // Action, volume up and down on the left; the side button and the flush Camera Control on the right.
    let names: Vec<_> = pro.buttons.iter().map(|k| (k.name, k.side)).collect();
    assert_eq!(
        names,
        [
            ("action", Side::Left),
            ("volume-up", Side::Left),
            ("volume-down", Side::Left),
            ("side", Side::Right),
            ("camera-control", Side::Right)
        ]
    );
    assert!(pro.buttons[4].depth < 0.1, "the Camera Control lies flush");
    // No two lenses overlap, and each stands on its housing.
    for b in all().iter().filter(|b| b.form_factor == FormFactor::Phone) {
        let cams: Vec<&Block> = b.extras.iter().filter(|x| x.role == Role::Camera).collect();
        for (i, a) in cams.iter().enumerate() {
            for c in &cams[i + 1..] {
                let d = (a.center[0] - c.center[0]).hypot(a.center[1] - c.center[1]);
                assert!(d >= (a.size[0] + c.size[0]) / 2.0, "{}: lenses {d} mm apart overlap", b.id);
            }
            assert!(a.center[2] < -b.size[2] / 2.0, "{}: on the back", b.id);
        }
    }
}

/// A body with one block of each extra role: on both panels of a foldable, standing off its
/// faces and its sides, round and square, sunk into it and clear of it.
fn with_extras() -> Vec<Arc<Body>> {
    let mut fold = (*get("pixel_fold").expect("pixel fold")).clone();
    fold.id = "test-extras-fold".into();
    let [w, h, t] = fold.size;
    let round = |d: f32| Corner { radius: d / 2.0, exponent: 2.0 };
    let square = Corner { radius: 2.0, exponent: 3.0 };
    fold.extras = vec![
        Block {
            role: Role::Stand,
            center: [-w / 4.0, -h / 2.0 - 10.0, 0.0],
            size: [40.0, 20.0, 30.0],
            corner: square,
            bevel: 1.0,
            tilt: 0.0,
        },
        Block {
            role: Role::Knob,
            center: [w / 4.0, 0.0, t / 2.0 + 3.0],
            size: [12.0, 12.0, 6.0],
            corner: round(12.0),
            bevel: 1.5,
            tilt: 0.0,
        },
        Block {
            role: Role::Lens,
            center: [w / 4.0, h / 4.0, -t / 2.0 - 0.5],
            size: [20.0, 14.0, 1.5],
            corner: round(14.0),
            bevel: 0.4,
            tilt: 0.0,
        },
        Block {
            role: Role::Trim,
            center: [0.0, 0.0, -t / 2.0 - 1.0],
            size: [w + 6.0, h + 6.0, 2.0],
            corner: square,
            bevel: 0.0,
            tilt: 0.0,
        },
    ];
    let mut watch = (*get("Apple-Watch-Series-10-46mm").expect("watch")).clone();
    watch.id = "test-extras-watch".into();
    let [ww, wh, wt] = watch.size;
    watch.extras = [1.0, -1.0]
        .map(|s| Block {
            role: Role::Strap,
            center: [0.0, s * (wh / 2.0 + 15.0), 0.0],
            size: [ww - 14.0, 32.0, wt * 0.4],
            corner: Corner { radius: 3.0, exponent: 2.0 },
            bevel: 1.0,
            tilt: 0.0,
        })
        .to_vec();
    vec![Arc::new(fold), Arc::new(watch)]
}

#[test]
fn every_measured_iphone_cutout_has_a_body_with_that_cutout() {
    // The overlay draws the cutout from ios_display; a type with no body row would draw it over a
    // generic slab with none (#1409).
    for d in sim_core::ios_display::TABLE.iter().filter(|d| d.cutout.is_some()) {
        let b = get(d.id).unwrap_or_else(|| panic!("{} has a measured cutout but no body row", d.id));
        let kind = d.cutout.map(|(k, _)| k);
        assert_eq!(b.screens[0].cutout.map(|c| c.kind), kind, "{}", d.id);
    }
}

#[test]
fn the_iphone_18_pro_island_is_the_measured_one() {
    let b = get("iPhone-18-Pro").expect("row");
    let island = b.screens[0].cutout.expect("island");
    let (_, _, size) = sim_core::ios_display::get("iPhone-18-Pro").and_then(|d| d.cutout_mm(460.0)).expect("measured");
    assert_eq!(island.kind, CutoutKind::Island);
    assert_eq!(island.size, size);
    let wide = get("iPhone-17-Pro").expect("row").screens[0].cutout.expect("island");
    assert!(island.size[0] < wide.size[0], "narrower than the 17 Pro's");
}

/// #1470: the watches, iPads, XR bodies and the Duos are finished in the first of the colors they
/// are sold in, from the same table as the Pixels (#1469), and stay whole at any detail.
#[test]
fn the_other_rows_are_finished_from_their_color_table() {
    for (id, first) in [
        ("Apple-Watch-Series-10-46mm", "Natural Titanium"),
        ("Apple-Watch-Series-11-42mm", "Jet Black"),
        ("Apple-Watch-Ultra-3-49mm", "Natural"),
        ("Apple-Watch-SE-3-40mm", "Starlight"),
        ("Apple-Watch-SE-44mm-2nd-generation", "Starlight"),
        ("wearos_small_round", "Polished Silver"),
        ("wearos_large_round", "Polished Silver"),
        ("wearos_rect", "Polished Silver"),
        ("iPad-Pro-11-inch-M4", "Space Black"),
        ("iPad-Pro-13-inch-M4", "Silver"),
        ("iPad-Air-11-inch-M3", "Blue"),
        ("iPad-Air-13-inch-M3", "Starlight"),
        ("iPad-mini-A17-Pro", "Purple"),
        ("iPad-A16", "Silver"),
        ("surface_duo", "Glacier"),
        ("iPhone-Duo", "Silver"),
        ("xr_headset_device", "Silver Shadow"),
        ("ai_glasses_device", "Black"),
    ] {
        let b = get(id).unwrap_or_else(|| panic!("{id}: a row"));
        let colors = colorways(id);
        assert_eq!((colors.first().map(|c| c.name), colors.first().map(|c| c.finish)), (Some(first), Some(b.finish)), "{id}");
        for c in colors {
            assert!(c.finish.frame_color.iter().chain(&c.finish.back_color).all(|v| (0.0..=1.0).contains(v)), "{id} {}", c.name);
        }
        assert!(!b.has_small_parts(), "{id}: drawn whole at any detail");
    }
    let names = |id| colorways(id).iter().map(|c| c.name).collect::<Vec<_>>();
    assert_eq!(names("iPad-A16"), ["Silver", "Blue", "Pink", "Yellow"]);
    assert_eq!(names("Apple-Watch-Ultra-2-49mm"), ["Natural", "Black"]);
    // A watch case is one metal, back and sides, and a crystal wraps it but for the Ultra's.
    for id in ["Apple-Watch-Series-11-46mm", "wearos_xl_round"] {
        assert!(colorways(id).iter().all(|c| c.finish.frame == c.finish.back && c.finish.glass_wraps), "{id}");
    }
    assert!(colorways("Apple-Watch-Ultra-2-49mm").iter().all(|c| !c.finish.glass_wraps && c.finish.frame == Surface::Titanium));
}

/// #1470: a watch's back is the case's metal round the dark sensor crystal, the sensors in a
/// polished ring in its middle; an Apple Watch's band-release buttons sit near its top and bottom
/// edges, a Wear OS watch has a polished collar and four charging pins; each has its speaker slots
/// in the left side.
#[test]
fn a_watch_back_has_its_sensors_band_releases_and_speaker() {
    for b in all().iter().filter(|b| b.form_factor == FormFactor::Watch) {
        let id = &b.id;
        let [w, h, t] = b.size;
        let on_back = |role| b.extras.iter().filter(|x| x.role == role && x.center[2] - x.size[2] / 2.0 < -t / 2.0).collect::<Vec<_>>();
        assert_eq!(on_back(Role::Camera).len(), 4, "{id}: four photodiodes");
        assert_eq!(on_back(Role::Flash).len(), 1, "{id}: the LEDs");
        let slots: Vec<_> = b.extras.iter().filter(|x| x.role == Role::Trim && x.center[0] < -w / 2.0 + 1.0).collect();
        assert_eq!(slots.len(), 2, "{id}: the speaker's two slots in the left side");
        for k in b.buttons.iter().filter(|k| k.side == Side::Left) {
            let (lo, hi) = (k.at - k.length / 2.0, k.at + k.length / 2.0);
            assert!(
                slots.iter().all(|x| x.center[1] + x.size[1] / 2.0 < lo || x.center[1] - x.size[1] / 2.0 > hi),
                "{id}: clear of the {}",
                k.name
            );
        }
        if b.platform == Platform::Ios {
            let releases = on_back(Role::Satin);
            assert_eq!(releases.len(), 2, "{id}: two band-release buttons");
            assert!(releases.iter().all(|x| x.center[1].abs() > 0.3 * h && x.center[1].abs() < h / 2.0), "{id}");
            assert_eq!(on_back(Role::Polish).len(), 1, "{id}: the sensors' ring");
        } else {
            assert_eq!(on_back(Role::Polish).len(), 1 + 1 + 4, "{id}: the collar, the sensors' ring and four pins");
        }
    }
}

/// #1470: an iPad's lens sits in a dark machined ring, with a microphone beside it; the Pro's
/// island adds the LiDAR scanner in its ring and the flash, its back the Smart Connector; only the
/// mini has a flash beside a single lens. Each has its USB-C port between two speaker grilles in
/// the bottom edge.
#[test]
fn an_ipad_has_ringed_lenses_its_flash_where_sold_and_its_ports() {
    for b in all().iter().filter(|b| b.platform == Platform::Ios && b.form_factor == FormFactor::Tablet) {
        let id = &b.id;
        let count = |role| b.extras.iter().filter(|x| x.role == role).count();
        let pro = id.starts_with("iPad-Pro");
        assert_eq!(count(Role::LensRing), usize::from(!pro) + usize::from(pro), "{id}: the lens's ring, or the LiDAR's");
        assert_eq!(count(Role::Flash), usize::from(pro || id.starts_with("iPad-mini")), "{id}: a flash");
        assert_eq!(count(Role::Polish), if pro { 3 } else { 0 }, "{id}: the Smart Connector");
        let [_, h, _] = b.size;
        let bottom = b.extras.iter().filter(|x| x.role == Role::Trim && x.center[1] < -h / 2.0 + 1.0).count();
        assert_eq!(bottom, 3, "{id}: USB-C between two speaker grilles");
    }
}

/// #1470: the Android XR headset's visor carries its cameras and depth sensor, each in a ring; a
/// forehead rest, keys on the top edge and a halo band with its fit dial. The glasses have rims,
/// hinges, and the camera and its light on the outside.
#[test]
fn the_xr_bodies_have_their_cameras_band_rims_and_hinges() {
    let b = get("xr_headset_device").expect("row");
    let count = |b: &Body, role| b.extras.iter().filter(|x| x.role == role).count();
    assert_eq!((count(&b, Role::Camera), count(&b, Role::LensRing)), (7, 7), "passthrough, tracking and depth");
    assert!(b.extras.iter().filter(|x| x.role == Role::Camera).all(|x| x.center[2] < -b.size[2] / 2.0), "on the outside");
    assert_eq!((count(&b, Role::Knob), count(&b, Role::Seal)), (1, 1), "the fit dial and the forehead rest");
    assert_eq!(b.buttons.iter().filter(|k| k.side == Side::Top).count(), 3);
    let g = get("ai_glasses_device").expect("row");
    assert_eq!((count(&g, Role::Metal), count(&g, Role::Camera), count(&g, Role::Flash)), (2, 1, 1));
    let rims: Vec<_> = g.extras.iter().filter(|x| x.role == Role::Bump && x.center[2] < 0.0).collect();
    assert_eq!(rims.len(), 2, "a rim round each lens outside");
    // Inside, the frame round the lenses: the bridge, then a rim above, a rim below and an end
    // piece each side, clear of the HUD.
    let inside: Vec<_> = g.extras.iter().filter(|x| x.role == Role::Bump && x.center[2] > 0.0).collect();
    assert_eq!(inside.len(), 7);
    let [l, r, bottom, top] = g.screens[0].rect();
    for x in &inside {
        let clear = x.center[0] + x.size[0] / 2.0 <= l
            || x.center[0] - x.size[0] / 2.0 >= r
            || x.center[1] + x.size[1] / 2.0 <= bottom
            || x.center[1] - x.size[1] / 2.0 >= top;
        assert!(clear, "{:?} covers the HUD", x.center);
    }
    for rim in rims {
        let lens = g.extras.iter().find(|x| x.role == Role::Lens && x.center[0] == rim.center[0]).expect("its lens");
        assert!(
            rim.size[0] > lens.size[0] && lens.center[2] - lens.size[2] / 2.0 < rim.center[2] - rim.size[2] / 2.0,
            "the lens stands in its rim"
        );
    }
}

/// #1470: the iPhone Duo carries an iPhone 17 Pro's plateau on the half without its cover screen;
/// the Surface Duo, which has no rear camera, its one camera in the inside's top bezel.
#[test]
fn the_duos_have_their_cameras_where_the_devices_do() {
    let b = get("iPhone-Duo").expect("row");
    let plateau = b.bump.expect("a plateau");
    assert_eq!(b.panel_at(plateau.center), 1, "on the half without the cover screen");
    assert_eq!(b.extras.iter().filter(|x| x.role == Role::Camera).count(), 4, "three lenses and the LiDAR window");
    assert!(b.extras.iter().all(|x| b.panel_at([x.center[0], x.center[1]]) == 1));
    let duo = get("surface_duo").expect("row");
    assert!(duo.bump.is_none());
    let camera = duo.extras.iter().find(|x| x.role == Role::Camera).expect("a camera");
    assert!(
        camera.center[2] + camera.size[2] / 2.0 > duo.size[2] / 2.0 && duo.panel_at([camera.center[0], camera.center[1]]) == 1,
        "inside, on the right half"
    );
    let [_, _, _, top] = duo.screens[0].rect();
    assert!(camera.center[1] - camera.size[1] / 2.0 > top, "above the screen");
}

/// Each sculpt of every cabin closes up and faces out on its own, at both levels of detail, and
/// carries an occlusion term in range on every vertex (#1450).
#[test]
fn every_sculpt_is_closed_and_faces_out() {
    let sculpts: Vec<_> = all().iter().flat_map(|b| b.sculpts.iter().enumerate().map(move |(i, s)| (b.id.clone(), i, s.clone()))).collect();
    assert!(!sculpts.is_empty());
    for_each_parallel(&sculpts, |(id, i, s)| {
        for detail in [Detail::High, Detail::Low] {
            if detail == Detail::Low && s.minor {
                continue;
            }
            let m = mesh::sculpt_mesh(s, detail);
            assert_eq!(m.ao.len(), m.positions.len());
            assert!(m.ao.iter().all(|a| (0.0..=1.0).contains(a)), "{id} sculpt {i}");
            let v = closed_volume(&m, &m.parts).unwrap_or_else(|e| panic!("{id} sculpt {i} {:?} {detail:?}: {e}", s.role));
            assert!(v > 0.0, "{id} sculpt {i} {:?} faces in", s.role);
        }
    });
}

fn listed_device(platform: Platform, ty: &str, state: sim_core::device::DeviceState) -> DeviceInfo {
    let (sub, runtime) = match platform {
        Platform::Ios => {
            (sim_core::platform::SubPlatform::Apple(sim_core::platform::AppleOs::Ios), "com.apple.CoreSimulator.SimRuntime.iOS-26-0")
        }
        Platform::Android => (
            sim_core::platform::SubPlatform::Android(sim_core::platform::AndroidOs::Mobile),
            "system-images;android-36;google_apis;arm64-v8a",
        ),
    };
    DeviceInfo {
        udid: "U".into(),
        name: "n".into(),
        state,
        runtime_id: runtime.into(),
        device_type_id: ty.into(),
        available: true,
        platform,
        form_factor: Some(FormFactor::Phone),
        sub_platform: Some(sub),
        runner: None,
        physical: false,
    }
}

/// #1515: whether a device's own screen decides its body is one condition on the listed device
/// (an Android device that runs), not on what the caller happens to hold; the AVD is read only
/// then, and a running device whose AVD can't be read has no body to guess.
#[test]
fn only_a_running_android_device_reads_its_own_screen() {
    use sim_core::device::DeviceState::{Booted, Shutdown};
    // A pixel_9 AVD at a custom resolution (another panel's aspect): its own screen isn't the row's.
    let custom =
        || Ok(Live { profile: sim_core::form_factor::android_profile(avd_config("pixel_9", (1080, 1920), 420, None)), hinge: None });
    let never = || -> Result<Live, String> { panic!("read a device whose screen doesn't decide") };

    let off = listed_device(Platform::Android, "pixel_9", Shutdown);
    assert!(!runs_live(&off));
    assert_eq!(for_listed(&off, never).expect("listed").expect("a body").id, "pixel_9", "not running: the hardware row");

    let on = listed_device(Platform::Android, "pixel_9", Booted);
    assert!(runs_live(&on));
    let drawn = for_listed(&on, custom).expect("read").expect("a body");
    assert!(matches!(drawn.source, Source::Generic(_)), "running: its own screen, not the row");

    let e = for_listed(&on, || Err("pixel_9: its config or system image can't be read".into())).expect_err("unreadable");
    assert!(e.contains("can't be read"), "{e}");

    let iphone = listed_device(Platform::Ios, "com.apple.CoreSimulator.SimDeviceType.iPhone-17", Booted);
    assert!(!runs_live(&iphone), "an iOS device's body is its type's");
    assert_eq!(for_listed(&iphone, never).expect("listed").expect("a body").id, "iPhone-17");
}

/// #1567: an id `get` doesn't know points at the table's nearest ids, in their own spelling.
#[test]
fn an_unknown_id_names_the_nearest_bodies() {
    assert!(get("iphone-17-pro").is_none(), "ids are exact");
    assert_eq!(nearest("iphone-17-pro", 3).first(), Some(&"iPhone-17-Pro"), "case and separators aside");
    assert_eq!(nearest("com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pr", 1), ["iPhone-17-Pro"], "a typo, in full form");
    let pixels = nearest("pixel9", 5);
    assert_eq!(pixels.first(), Some(&"pixel_9"), "{pixels:?}");
    assert!(pixels.iter().all(|id| get(id).is_some()), "every suggestion is a table id: {pixels:?}");
    assert!(nearest("toaster-oven-deluxe", 3).is_empty(), "nothing close");
    assert!(nearest("", 3).is_empty());
    assert_eq!(nearest("pixel", 2).len(), 2, "at most n");
}

/// The screens of the device model against the body table: where the model's numbers must agree.

#[test]
fn every_iphone_and_ipad_in_the_body_table_has_a_measured_display() {
    use sim_core::form_factor::FormFactor;
    use sim_core::platform::Platform;
    for b in all().iter().filter(|b| b.platform == Platform::Ios) {
        if !matches!(b.form_factor, FormFactor::Phone | FormFactor::Tablet) {
            continue;
        }
        let d = sim_core::ios_display::get(&b.id).unwrap_or_else(|| panic!("{} has no measured display", b.id));
        let s = &b.screens[0];
        assert_eq!(s.px, ((d.points.0 * d.scale) as u32, (d.points.1 * d.scale) as u32), "{}: the body's screen is iOS's", b.id);
        // The body's island is the one iOS keeps out, to the pixel.
        if let (Some(c), Some((CutoutKind::Island, r))) = (s.cutout, d.cutout_px(s.px)) {
            let per_px = sim_core::screen_spec::MM_PER_INCH / s.ppi;
            let top = (s.size()[1] / 2.0 - c.center[1] - c.size[1] / 2.0) / per_px;
            assert!((top - r[1]).abs() < 0.05 && (c.size[0] / per_px - r[2]).abs() < 0.05, "{}: {top} vs {r:?}", b.id);
        }
    }
}

#[test]
fn an_iphone_17_keeps_out_what_ios_reports_upright_and_turned() {
    // The table's iPhone 17 body and the iPhone 17's measured display, on its full frame.
    let body = get("iPhone-17").expect("body");
    let d = sim_core::ios_display::get("iPhone-17").expect("measured");
    let panel = (1206, 2622);
    let k = Keepout::of(&body.screens[0], panel, Rotation::Deg0).with_display(d, panel, Rotation::Deg0);
    let (_, r) = k.cutout.expect("island");
    assert!(
        (r[0] - 415.0).abs() < 0.01 && (r[1] - 42.0).abs() < 0.01 && (r[2] - 375.0).abs() < 0.01 && (r[3] - 110.0).abs() < 0.01,
        "{r:?}"
    );
    // The outline starts where a full-screen app's content does: 62 pt down, 34 pt up.
    assert_eq!(k.safe(), [0.0, 186.0, 1206.0, 2622.0 - 186.0 - 102.0]);
    // The model alone already puts its island on the measured one (the body uses the table).
    let model = Keepout::of(&body.screens[0], panel, Rotation::Deg0).cutout.expect("island").1;
    assert!(model.iter().zip(r).all(|(a, b)| (a - b).abs() < 0.05), "{model:?} vs {r:?}");
    // Landscape, the top turned to the right: the island at the right edge, 62 pt each side.
    let turned = Keepout::of(&body.screens[0], panel, Rotation::Deg90).with_display(d, panel, Rotation::Deg90);
    let (_, t) = turned.cutout.expect("island");
    assert!((t[0] - (2622.0 - 152.0)).abs() < 0.01 && (t[1] - 415.0).abs() < 0.01 && (t[2] - 110.0).abs() < 0.01, "{t:?}");
    assert_eq!(turned.safe(), [186.0, 0.0, 2622.0 - 372.0, 1206.0 - 60.0]);
}

#[test]
fn the_model_answers_where_no_report_can_be_read() {
    use sim_core::form_factor::FormFactor;
    use sim_core::platform::{AppleOs, Platform, SubPlatform};
    let info = DeviceInfo {
        udid: "U".into(),
        name: "n".into(),
        state: sim_core::device::DeviceState::Booted,
        runtime_id: "com.apple.CoreSimulator.SimRuntime.iOS-26-5".into(),
        device_type_id: "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro".into(),
        available: true,
        platform: Platform::Ios,
        form_factor: Some(FormFactor::Phone),
        sub_platform: Some(SubPlatform::Apple(AppleOs::Ios)),
        runner: None,
        physical: false,
    };
    let m = safe_area_model(&info, (1206, 2622), Rotation::Deg0, None).expect("a body");
    assert_eq!((m.source, m.size, m.rotation), (SafeSource::Model, (1206, 2622), Rotation::Deg0));
    assert!(m.insets.top > 0.0 && m.insets.left == 0.0 && m.cutouts.len() == 1, "{m:?}");
    let side = safe_area_model(&info, (1206, 2622), Rotation::Deg90, None).expect("a body");
    assert_eq!(m.scale, Some(3.0), "the kind's reference density");
    let own = safe_area_model(&info, (1206, 2622), Rotation::Deg0, Some(sim_core::form_factor::Density::Dpi(480))).expect("a body");
    assert_eq!(own.scale, Some(3.0));
    let avd = safe_area_model(&info, (1206, 2622), Rotation::Deg0, Some(sim_core::form_factor::Density::Dpi(320))).expect("a body");
    assert_eq!(avd.scale, Some(2.0), "the AVD's own density wins");
    assert_eq!(side.size, (2622, 1206));
    assert!(side.insets.right > 0.0 && side.insets.top == 0.0, "the island's side keeps out: {side:?}");
    let unknown = DeviceInfo { device_type_id: "com.apple.CoreSimulator.SimDeviceType.Nothing".into(), form_factor: None, ..info };
    assert!(safe_area_model(&unknown, (100, 200), Rotation::Deg0, None).is_none_or(|m| m.source == SafeSource::Model));
}

/// A recording gives one density for both screens, so a flip phone's small cover comes out smaller than it is.
#[test]
fn a_flip_phones_small_cover_has_a_body() {
    let k = Kind::new(Platform::Android, FormFactor::Foldable).expect("supported");
    for (w, h) in [(112, 300), (300, 112)] {
        let mut p = k.profile().with_screen(1080, 2636, Density::Dpi(420));
        let f = p.fold.as_mut().expect("a fold");
        (f.folded_width, f.folded_height) = (w, h);
        let b = for_profile(&p).expect("a body");
        assert!(!mesh::mesh_at(&b, Detail::Low).positions.is_empty(), "{w}x{h}");
    }
}

/// Whatever screen a recording or an AVD claims, a body either isn't made or has a mesh of finite points: a panic
/// here ends the web player's module for every scene on the page.
#[test]
fn any_claimed_screen_has_no_body_or_a_whole_mesh() {
    let sides = [1, 60, 160, 200, 400, 900, 3000, 65_536];
    let folds = [None, Some((1, 1)), Some((60, 200)), Some((200, 60)), Some((260, 260)), Some((900, 400)), Some((65_536, 65_536))];
    let (mut made, mut refused) = (0, 0);
    for (form_factor, platform, k) in matrix() {
        let Ok(k) = k else { continue };
        let densities = match platform {
            Platform::Ios => [1, 2, 3, 16].map(Density::Scale),
            Platform::Android => [16, 160, 420, 2560].map(Density::Dpi),
        };
        let folds = if form_factor == FormFactor::Foldable { &folds[..] } else { &folds[..1] };
        for density in densities {
            for (&w, &h) in sides.iter().flat_map(|w| sides.iter().map(move |h| (w, h))) {
                for &folded in folds {
                    let mut p = k.profile().with_screen(w, h, density);
                    if let Some(f) = &mut p.fold {
                        (f.folded_width, f.folded_height) = folded.unwrap_or((w, h));
                    }
                    let Some(b) = for_profile(&p) else {
                        refused += 1;
                        continue;
                    };
                    made += 1;
                    // Not the cached one: the grid's meshes would stay.
                    let m = mesh::mesh_at(&b, Detail::Low);
                    let what = &b.id;
                    assert!(m.positions.iter().flatten().chain(m.uvs.iter().flatten()).all(|v| v.is_finite()), "{what}");
                    assert!(m.positions.len() < 400_000, "{what}: {} points", m.positions.len());
                }
            }
        }
    }
    assert!(made > 200 && refused > 200, "{made} made, {refused} refused");
}
