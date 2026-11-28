//! Streams 1080x2400 RGBA frames through Rune's `Pixels` the way simee's Android screen does
//! (`desktop/src/android.rs`): a fresh Vec per frame filled from the frame source, `Pixels::set`,
//! then the window's frame: layout (`ImageAtlas::place` copies into the page), `upload_images`
//! (staging), draw, submit, wait.
//!   frame-bench render  — one thread, per-phase times, page faults and RSS per frame
//!   frame-bench contend — a producer thread sets frames while the render loop runs; set() latency
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use rune::{Cx, El, Env, Pixels, Runtime, el};

const W: u32 = 1080;
const H: u32 = 2400;
const LEN: usize = (W * H * 4) as usize;

/// The window's size: small, so lavapipe's software raster doesn't hide the hand-off. A streamed
/// `Pixels` is copied and uploaded at its full size whatever size it's drawn at.
const VIEW: (f32, f32) = (108.0, 240.0);

fn view(s: &Pixels, _: &mut Cx<Pixels>) -> El {
    el().size(VIEW.0, VIEW.1).pixels(s)
}

/// (minor faults, user+system CPU seconds) for this process.
fn proc_stat() -> (u64, f64) {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap();
    let f: Vec<&str> = s[s.rfind(')').unwrap() + 2..].split(' ').collect();
    let tick = 100.0;
    (f[7].parse().unwrap(), (f[11].parse::<f64>().unwrap() + f[12].parse::<f64>().unwrap()) / tick)
}

fn peak_rss_mb() -> f64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let l = s.lines().find(|l| l.starts_with("VmHWM")).unwrap();
    l.split_whitespace().nth(1).unwrap().parse::<f64>().unwrap() / 1024.0
}

/// A new frame as `Frames::next_frame` makes one: a fresh buffer filled from the source.
fn next_frame(src: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(LEN);
    v.extend_from_slice(src);
    v
}

struct Window {
    gpu: Gpu,
    renderer: Renderer,
    target: Offscreen,
    rt: Runtime<Pixels>,
    t: f64,
}

impl Window {
    fn new(pixels: &Pixels) -> Window {
        let gpu = Gpu::headless();
        eprintln!("adapter: {:?}", gpu.adapter.get_info().name);
        let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, VIEW.0 as u32, VIEW.1 as u32);
        let rt = Runtime::new(pixels.clone(), view, VIEW, Env::new(true, 1.0));
        Window { gpu, renderer, target, rt, t: 0.0 }
    }

    /// One window frame; returns (layout incl. atlas copy, upload+draw+submit+wait).
    fn frame(&mut self) -> (Duration, Duration) {
        let a = Instant::now();
        self.t += 1.0 / 60.0;
        self.rt.frame(self.t);
        let b = Instant::now();
        let (w, h) = (self.target.width, self.target.height);
        self.renderer.prepare(&self.gpu.device, &self.gpu.queue, &mut self.rt.text.atlas, &self.rt.instances, (w, h));
        self.renderer.upload_images(&self.gpu.device, &self.gpu.queue, &mut self.rt.images);
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        self.renderer.draw(&mut encoder, &self.target.view, [0.0; 4]);
        self.renderer.submit(&self.gpu.queue, encoder);
        let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
        (b - a, b.elapsed())
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn summary(name: &str, mut v: Vec<f64>) {
    v.sort_by(f64::total_cmp);
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    println!("{name:<28} median {:7.3} ms  p95 {:7.3} ms  max {:7.3} ms  mean {:7.3} ms", v[v.len() / 2], v[v.len() * 95 / 100], v[v.len() - 1], mean);
}

fn render(n: usize) {
    let frames: Vec<Vec<u8>> = (0..2u8).map(|i| vec![i.wrapping_mul(97); LEN]).collect();
    let pixels = Pixels::new();
    let mut win = Window::new(&pixels);
    // Warm up: first-use pipelines, page textures, staging pools.
    for i in 0..20 {
        pixels.set(W, H, next_frame(&frames[i % 2]));
        win.frame();
    }
    let (mut set, mut layout, mut gpu, mut total) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (f0, c0) = proc_stat();
    let t0 = Instant::now();
    for i in 0..n {
        let a = Instant::now();
        pixels.set(W, H, next_frame(&frames[i % 2]));
        let s = a.elapsed();
        let (l, g) = win.frame();
        set.push(ms(s));
        layout.push(ms(l));
        gpu.push(ms(g));
        total.push(ms(a.elapsed()));
    }
    let wall = t0.elapsed().as_secs_f64();
    let (f1, c1) = proc_stat();
    // The same window frames with an unchanged image: what drawing alone costs.
    let mut still = Vec::new();
    for _ in 0..n.min(100) {
        still.push(ms(win.frame().1));
    }
    println!("{n} frames of {W}x{H}");
    summary("alloc+fill+Pixels::set", set);
    summary("rt.frame (atlas copy)", layout);
    summary("upload+draw+submit+wait", gpu);
    summary("whole frame", total);
    summary("  (unchanged image: draw)", still);
    println!("CPU {:.2} ms/frame, wall {:.2} ms/frame, {:.0} minor faults/frame, peak RSS {:.0} MB", (c1 - c0) * 1000.0 / n as f64, wall * 1000.0 / n as f64, (f1 - f0) as f64 / n as f64, peak_rss_mb());
}

fn contend(n: usize) {
    let pixels = Pixels::new();
    let mut win = Window::new(&pixels);
    let stop = Arc::new(AtomicBool::new(false));
    let (p, st) = (pixels.clone(), stop.clone());
    let producer = std::thread::spawn(move || {
        let frames: Vec<Vec<u8>> = (0..2u8).map(|i| vec![i.wrapping_mul(97); LEN]).collect();
        let mut lat = Vec::new();
        let mut i = 0;
        while !st.load(Ordering::Relaxed) {
            let rgba = next_frame(&frames[i % 2]);
            let a = Instant::now();
            p.set(W, H, rgba);
            lat.push(ms(a.elapsed()));
            i += 1;
            // The emulator's frame interval (60 fps).
            std::thread::sleep(Duration::from_millis(16));
        }
        lat
    });
    for _ in 0..20 {
        win.frame();
    }
    let mut frame = Vec::new();
    for _ in 0..n {
        let a = Instant::now();
        win.frame();
        frame.push(ms(a.elapsed()));
    }
    stop.store(true, Ordering::Relaxed);
    let lat = producer.join().unwrap();
    println!("{} producer sets at 60 fps against {n} back-to-back window frames", lat.len());
    let waited = lat.iter().filter(|&&l| l > 0.5).count();
    summary("Pixels::set (producer)", lat);
    println!("sets that waited over 0.5 ms: {waited}");
    summary("window frame", frame);
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "render".into());
    let n = std::env::args().nth(2).and_then(|n| n.parse().ok()).unwrap_or(300);
    match mode.as_str() {
        "render" => render(n),
        "contend" => contend(n),
        _ => panic!("render | contend"),
    }
}
