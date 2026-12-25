//! How long one screenshot takes to compress as the threads and the devices taking one at the same
//! moment grow, against the `png` crate's `Fastest`.
//!
//!     cargo run --release -p simee-png --example strips -- image.png [rounds] [out.png]
use std::sync::Barrier;
use std::time::Instant;

use simee_png::{Pixels, decode, encode, encode_on};

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("an 8-bit RGB or RGBA PNG");
    let rounds: usize = args.next().map_or(15, |n| n.parse().expect("rounds"));
    let file = std::fs::File::open(&path).expect("image");
    let mut reader = png::Decoder::new(std::io::BufReader::new(file)).read_info().expect("png");
    let mut buf = vec![0; reader.output_buffer_size().expect("size")];
    let info = reader.next_frame(&mut buf).expect("frame");
    buf.truncate(info.buffer_size());
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => buf.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        other => panic!("{path}: unsupported color type {other:?}"),
    };
    let (w, h) = (info.width, info.height);
    let serial = || {
        let rgb: Vec<u8> = rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        let mut out = Vec::with_capacity(rgb.len() / 2);
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgb);
        e.set_compression(png::Compression::Fastest);
        e.write_header().and_then(|mut wr| wr.write_image_data(&rgb)).expect("png");
        out.len()
    };
    println!("{path}: {w}x{h}, median ms per screenshot (and screenshots a second over all devices)");
    println!("{:<12} {:>16} {:>16} {:>16}", "", "1 device", "4 devices", "8 devices");
    let row = |name: &str, f: &(dyn Fn() -> usize + Sync)| {
        let cells: Vec<String> = [1, 4, 8].iter().map(|n| at_once(*n, rounds, f)).collect();
        println!("{name:<12} {:>16} {:>16} {:>16}   {} bytes", cells[0], cells[1], cells[2], f());
    };
    row("png Fastest", &serial);
    for threads in [1, 2, 3, 4, 6, 8] {
        row(&format!("{threads} threads"), &|| encode_on(threads, w, h, Pixels::Rgba(&rgba)).expect("png").len());
    }
    let striped = encode(w, h, Pixels::Rgba(&rgba)).expect("png");
    if let Some(out) = args.next() {
        std::fs::write(out, &striped).expect("write");
    }
    row("decode", &|| decode(&striped).expect("pixels").rgba.len());
}

fn at_once(devices: usize, rounds: usize, f: &(dyn Fn() -> usize + Sync)) -> String {
    let start = Barrier::new(devices);
    let all = Instant::now();
    let mut times: Vec<f64> = std::thread::scope(|s| {
        let each: Vec<_> = (0..devices)
            .map(|_| {
                s.spawn(|| {
                    f();
                    start.wait();
                    (0..rounds)
                        .map(|_| {
                            let t = Instant::now();
                            std::hint::black_box(f());
                            t.elapsed().as_secs_f64() * 1000.0
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        each.into_iter().flat_map(|t| t.join().expect("device")).collect()
    });
    let rate = (devices * (rounds + 1)) as f64 / all.elapsed().as_secs_f64();
    times.sort_unstable_by(f64::total_cmp);
    format!("{:.2} ({rate:.0})", times[times.len() / 2])
}
