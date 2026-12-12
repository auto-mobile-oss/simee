//! What each CPU-side step of a frame's way from the renderer to a client costs, on the code the
//! emulator runs: `FrameStore`, the display server's ring and scaling, the client's ring read and
//! sim-core's pixel conversions. Nothing here needs a guest, a GPU or a hypervisor; the renderer's
//! readback is stood in for by the copy out of its staging buffer (the GPU-to-staging copy is not
//! measured). docs/research/frame-copies.md explains every row.
//!
//! `cargo test --release -p simee-emu frame_copies_bench -- --ignored --nocapture`
//!
//! `FRAME_BENCH_DISK=<dir>` also times the ring in a directory on a disk (the real ring is a file
//! in `<avd>/simee/`; the tests' rings live in tmpfs). `FRAME_BENCH_ROUNDS` (default 7) and
//! `FRAME_BENCH_ITERS` (default 30 frames a round) change the sampling.
use std::time::Instant;

use emu_vmm::display::{DisplaySink, Readback};
use sim_android::display::Frames;
use sim_core::net::UnixStream;
use sim_core::pixels::{self, PixelFormat};
use sim_core::rotation::{Rotation, rotate_rgba_into};

use super::*;

/// The phone of the research note: 1080x2424, 10.5 MB a frame.
const W: u32 = 1080;
const H: u32 = 2424;
const LEN: usize = (W * H * 4) as usize;

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// One timed step: the median over rounds of each round's median per-frame time.
struct Row {
    name: String,
    /// Bytes the step writes (the frame, or the downscaled frame): what the rate is figured on.
    bytes: usize,
    ns: Vec<f64>,
    /// The 99th percentile of every timed frame, all rounds together.
    p99: f64,
}

impl Row {
    fn median(&self) -> f64 {
        let mut v = self.ns.clone();
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    }

    fn line(&self) -> String {
        let (min, max) = (self.ns.iter().copied().fold(f64::MAX, f64::min), self.ns.iter().copied().fold(0.0, f64::max));
        let med = self.median();
        format!(
            "| {} | {:.0} | {:.0}..{:.0} | {:.0} | {:.2} | {:.1} |",
            self.name,
            med,
            min,
            max,
            self.p99,
            self.bytes as f64 / med,
            self.bytes as f64 / 1e6
        )
    }
}

/// Times `step` per call: a warm-up round, then `rounds` rounds of `iters` calls, each round's
/// median kept. `setup` runs before every call and isn't timed.
fn measure(name: &str, bytes: usize, mut setup: impl FnMut(), mut step: impl FnMut()) -> Row {
    let (rounds, iters) = (env_usize("FRAME_BENCH_ROUNDS", 7), env_usize("FRAME_BENCH_ITERS", 30));
    for _ in 0..3 {
        setup();
        step();
    }
    let (mut medians, mut all) = (Vec::new(), Vec::new());
    for _ in 0..rounds {
        let mut samples: Vec<f64> = (0..iters)
            .map(|_| {
                setup();
                let t = Instant::now();
                step();
                t.elapsed().as_nanos() as f64
            })
            .collect();
        samples.sort_by(f64::total_cmp);
        medians.push(samples[samples.len() / 2]);
        all.extend(samples);
    }
    all.sort_by(f64::total_cmp);
    let row = Row { name: name.to_owned(), bytes, ns: medians, p99: all[(all.len() * 99 / 100).min(all.len() - 1)] };
    println!("{}", row.line());
    row
}

/// A frame the way the compositor writes it: flat areas and gradients, so nothing compresses or
/// skips (the copies don't care), with a different corner each time it's needed.
fn picture(n: u8) -> Vec<u8> {
    (0..LEN)
        .map(|i| ((i / 4 % W as usize) as u8).wrapping_add((i / 4 / W as usize / 64) as u8 * 16).wrapping_add(n) ^ (i % 4) as u8)
        .collect()
}

/// A store whose readback copies `staging` out, as the renderer's `read_last_posted_to` does after
/// its GPU copy: one memcpy into the buffer it's given.
fn store(staging: &Arc<Vec<u8>>) -> Arc<FrameStore> {
    let s = Arc::new(FrameStore::default());
    let staging = staging.clone();
    let readback: Readback = Box::new(move |_, _, dst| {
        dst.copy_from_slice(&staging);
        true
    });
    s.set_readback(readback);
    s
}

fn dir(root: &Path, tag: &str) -> PathBuf {
    let d = root.join(format!("frame-bench-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("dir");
    d
}

/// `FRAME_BENCH_LOAD=<n>`: n threads spinning for the whole run, a compile's stand-in.
fn load() -> Vec<std::thread::JoinHandle<()>> {
    let stop = Arc::new(AtomicBool::new(false));
    let n = env_usize("FRAME_BENCH_LOAD", 0);
    if n > 0 {
        println!("background load: {n} spinning threads");
    }
    let spinners = (0..n)
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut x = 1u64;
                while !stop.load(Ordering::Relaxed) {
                    x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407));
                }
            })
        })
        .collect();
    LOAD_STOP.get_or_init(|| stop);
    spinners
}

static LOAD_STOP: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();

fn host() {
    let cpu = std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("model name")).map(|l| l.split(':').nth(1).unwrap_or("").trim().to_owned()))
        .unwrap_or_default();
    let load = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
    println!(
        "host: {} {}, {} CPUs{}{}; loadavg {}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        if cpu.is_empty() { "" } else { "; " },
        cpu,
        if load.is_empty() { "n/a" } else { load.trim() }
    );
    println!(
        "frame: {W}x{H} RGBA, {LEN} bytes; rounds {} x {} frames",
        env_usize("FRAME_BENCH_ROUNDS", 7),
        env_usize("FRAME_BENCH_ITERS", 30)
    );
    println!("| step | median ns/frame | round medians min..max | p99 ns | GB/s (bytes written / ns) | MB written |");
    println!("| --- | ---: | ---: | ---: | ---: | ---: |");
}

#[test]
#[ignore = "bench"]
fn frame_copies_bench() {
    host();
    let spinners = load();
    let staging = Arc::new(picture(1));
    let mut rows = Vec::new();

    // The floor: what one full-frame memcpy costs here, into a warm heap buffer and a ring slot.
    let mut heap = vec![0u8; LEN];
    rows.push(measure(
        "memcpy heap -> heap (floor)",
        LEN,
        || {},
        || {
            heap.copy_from_slice(&staging);
            std::hint::black_box(&heap);
        },
    ));
    // First-touch cost: a mapping that is new every frame (glibc's malloc reuses a freed 10 MB
    // block, so a fresh Vec would not show it; macOS's allocator maps new pages for each one).
    {
        let d = dir(&scratch_root(), "fresh");
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(d.join("m")).expect("file");
        rows.push(measure(
            "memcpy heap -> a new shared mapping each frame (tmpfs: mmap, page faults, munmap)",
            LEN,
            || file.set_len(0).expect("truncate"),
            || {
                let mut map = SharedMap::new(&file, LEN).expect("map");
                map.as_mut_slice().copy_from_slice(&staging);
            },
        ));
        let _ = std::fs::remove_dir_all(&d);
    }

    let mut roots = vec![("tmpfs", scratch_root())];
    if let Some(d) = std::env::var_os("FRAME_BENCH_DISK") {
        roots.push(("disk", PathBuf::from(d)));
    }
    for (kind, root) in &roots {
        let d = dir(root, kind);
        let header = FrameHeader::new(W, H, W, H, 1).expect("size");
        let mut ring = Ring::create(&d, u64::from(header.len)).expect("ring");
        rows.push(measure(
            &format!("memcpy heap -> ring slot ({kind}), Ring::publish"),
            LEN,
            || {},
            || {
                ring.publish(&header, |dst| dst.copy_from_slice(&staging));
            },
        ));
        let _ = std::fs::remove_dir_all(&d);
    }

    // FrameStore: a posted frame read back into its capture (what `latest` does for a stream that
    // scales, a screenshot or a turned display), and straight into a destination.
    let s = store(&staging);
    s.posted(W, H);
    rows.push(measure(
        "FrameStore::latest, posted frame (readback into the capture)",
        LEN,
        || s.posted(W, H),
        || {
            s.latest(|c| std::hint::black_box(c.rgba.len()));
        },
    ));
    let mut dst = vec![0u8; LEN];
    rows.push(measure(
        "FrameStore::read_into, posted frame (readback straight into dst)",
        LEN,
        || s.posted(W, H),
        || {
            let f = s.frames();
            assert!(s.read_into(W, H, f, &mut dst));
        },
    ));

    // The display server's frame builders, as `frames` calls them for one client.
    for (kind, root) in &roots {
        let d = dir(root, &format!("srv-{kind}"));
        for (label, max_width) in [
            ("full size (read_into -> ring slot)", 4096),
            ("half (hello 540: latest + downscale_into -> ring slot)", 540),
            ("third (hello 360)", 360),
        ] {
            let mut ring = None;
            let (w, h) = downscaled_size(W, H, downscale_factor(W, max_width));
            let s = store(&staging);
            let bytes = (w * h * 4) as usize;
            rows.push(measure(
                &format!("shared_frame {label}, ring on {kind}"),
                bytes,
                || s.posted(W, H),
                || {
                    let out = shared_frame(&s, max_width, s.frames(), &mut ring, &d, Turn::Upright).expect("ring");
                    assert!(out.is_some());
                },
            ));
        }
        let _ = std::fs::remove_dir_all(&d);
    }
    // A turned display: the capture is rotated into the upright buffer, then copied into the slot.
    {
        let d = dir(&roots[0].1, "turn");
        let s = store(&staging);
        s.set_rotation(Rotation::Deg90);
        let mut ring = None;
        rows.push(measure(
            "shared_frame upright of a display turned 90 degrees (latest_upright -> ring slot)",
            LEN,
            || s.posted(W, H),
            || {
                assert!(shared_frame(&s, 4096, s.frames(), &mut ring, &d, Turn::Upright).expect("ring").is_some());
            },
        ));
        let _ = std::fs::remove_dir_all(&d);
    }
    // The socket path (a client that never asked for the ring).
    {
        let s = store(&staging);
        let mut rows_buf = Vec::new();
        rows.push(measure(
            "socket_frame full size (latest + downscale_into factor 1 into the socket buffer)",
            LEN,
            || s.posted(W, H),
            || {
                assert!(socket_frame(&s, 4096, &mut rows_buf, Turn::Upright).is_some());
            },
        ));
        let (mut a, mut b) = UnixStream::pair().expect("pair");
        let reader = std::thread::spawn(move || {
            let mut sink = vec![0u8; LEN];
            use std::io::Read as _;
            while b.read_exact(&mut sink).is_ok() {}
        });
        rows.push(measure(
            "unix socket write of the frame (kernel copy in; reader drains it)",
            LEN,
            || {},
            || a.write_all(&staging).expect("write"),
        ));
        drop(a);
        let _ = reader.join();
    }

    // Guest-composed frames (virtio-gpu flush): presented as pixels, converted when read.
    {
        let s = Arc::new(FrameStore::default());
        for (label, format) in [("RGBA", PixelFormat::RGBA_VIRTIO), ("BGRA", 1)] {
            let mut fill = |dst: &mut [u8]| {
                dst.copy_from_slice(&staging);
                true
            };
            rows.push(measure(
                &format!("present_with {label} (readback into the spare buffer) + latest (to RGBA)"),
                LEN,
                || {},
                || {
                    s.present_with(W, H, W * 4, format, &mut fill);
                    s.latest(|c| std::hint::black_box(c.rgba.len()));
                },
            ));
        }
        let flipped = staging.clone();
        rows.push(measure(
            "present_bottom_up (GL post callback: rows reversed into the kept buffer) + latest",
            LEN,
            || {},
            || {
                s.present_bottom_up(W, H, PixelFormat::RGBA_VIRTIO, &flipped);
                s.latest(|c| std::hint::black_box(c.rgba.len()));
            },
        ));
    }

    // sim-core's conversions, on a warm buffer each.
    {
        let mut out = vec![0u8; LEN];
        rows.push(measure(
            "sim_core swap_red_blue_into (RGBA -> BGRA, the encoder's pool fill)",
            LEN,
            || {},
            || {
                assert!(pixels::swap_red_blue_into(&staging, (W * 4) as usize, &mut out, (W * 4) as usize, W as usize, H as usize));
                std::hint::black_box(&out);
            },
        ));
        let mut v = Vec::new();
        rows.push(measure(
            "sim_core to_rgba_into Bgra (reused Vec)",
            LEN,
            || {},
            || {
                assert!(pixels::to_rgba_into(&staging, W as usize, H as usize, (W * 4) as usize, PixelFormat::Bgra, &mut v));
                std::hint::black_box(&v);
            },
        ));
        rows.push(measure(
            "sim_core to_rgba_into Rgba (a memcpy by another name)",
            LEN,
            || {},
            || {
                assert!(pixels::to_rgba_into(&staging, W as usize, H as usize, (W * 4) as usize, PixelFormat::Rgba, &mut v));
                std::hint::black_box(&v);
            },
        ));
        for f in [2, 3, 4] {
            let (w, h) = downscaled_size(W, H, f);
            let mut small = vec![0u8; (w * h * 4) as usize];
            rows.push(measure(
                &format!("sim_core downscale_into factor {f}"),
                small.len(),
                || {},
                || {
                    pixels::downscale_into(W, H, &staging, f, &mut small);
                    std::hint::black_box(&small);
                },
            ));
        }
        for r in [Rotation::Deg90, Rotation::Deg180] {
            rows.push(measure(
                &format!("sim_core rotate_rgba_into {r:?}"),
                LEN,
                || {},
                || {
                    rotate_rgba_into(&staging, W, H, r, &mut out);
                    std::hint::black_box(&out);
                },
            ));
        }
        rows.push(measure(
            "sim_core reveals_layout (scan, writes nothing)",
            LEN,
            || {},
            || {
                std::hint::black_box(pixels::reveals_layout(&staging, W, H));
            },
        ));
    }

    // The client's side: the notice on the socket and the frame read from the ring file.
    {
        let d = dir(&roots[0].1, "client");
        let header = FrameHeader::new(W, H, W, H, 1).expect("size");
        let mut ring = Ring::create(&d, u64::from(header.len)).expect("ring");
        let slot = ring.publish(&header, |dst| dst.copy_from_slice(&staging));
        let path = ring.path.clone();
        let p = path.as_os_str().as_encoded_bytes();
        let (client, mut server) = UnixStream::pair().expect("pair");
        let mut first = Record::Ring { path_len: p.len() as u32 }.encode().to_vec();
        first.extend(p);
        server.write_all(&first).expect("ring notice");
        let mut frames = Frames::new(client);
        let mut buf = Vec::new();
        let notice = Record::Shared { header, slot }.encode();
        rows.push(measure(
            "client Frames::newest_frame_into from the ring (reused buffer: pread into it)",
            LEN,
            || server.write_all(&notice).expect("notice"),
            || {
                frames.newest_frame_into(&mut buf, || true).expect("frame");
            },
        ));
        let _ = std::fs::remove_dir_all(&d);
    }

    // Post to pixels in the client's buffer, through the real server over its socket, one frame in
    // flight at a time and spaced past the pacing interval, so the number is the whole hand-off.
    // The small frame is the fixed part: wake-ups and notices with next to nothing to copy.
    for (w, h) in [(W, H), (64, 64)] {
        let staging = Arc::new(picture(1)[..(w * h * 4) as usize].to_vec());
        let dir = dir(&roots[0].1, "e2e");
        let store = store(&staging);
        let stop = Arc::new(AtomicBool::new(false));
        let server = start(&dir, store.clone(), Arc::new(Mutex::new(None)), stop.clone()).expect("serving");
        let mut d = sim_android::display::Display::connect(&dir).expect("connect");
        d.request_shared().expect("shm");
        d.send(&Input::Hello { max_width: 4096 }).expect("hello");
        let r = d.try_clone().expect("clone");
        r.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
        let mut frames = Frames::new(r);
        let mut buf = Vec::new();
        store.posted(w, h);
        frames.newest_frame_into(&mut buf, || true).expect("first frame (makes the ring)");
        rows.push(measure(
            &format!("end to end {w}x{h}: post -> server wakes, reads back into the slot, notice -> client's buffer (spaced 20 ms)"),
            (w * h * 4) as usize,
            || std::thread::sleep(Duration::from_millis(20)),
            || {
                store.posted(w, h);
                frames.newest_frame_into(&mut buf, || true).expect("frame");
            },
        ));
        let _ = d.send(&Input::Hello { max_width: 0 });
        stop.store(true, Ordering::Relaxed);
        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }
    println!("\n{} rows", rows.len());
    if let Some(stop) = LOAD_STOP.get() {
        stop.store(true, Ordering::Relaxed);
    }
    for t in spinners {
        let _ = t.join();
    }
}

fn scratch_root() -> PathBuf {
    ["/dev/shm", "/tmp"].into_iter().map(PathBuf::from).find(|d| d.is_dir()).unwrap_or_else(std::env::temp_dir)
}
