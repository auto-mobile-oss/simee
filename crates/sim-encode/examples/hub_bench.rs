//! One shared encoder against a private encoder per consumer (#1039), on a synthetic screen: the
//! same N consumers (a WHIP stream, a recorder, the always-on ring) either subscribe to one
//! `sim_encode::hub::Hub` or each run their own `stream::run` with their own encoder. Prints one
//! JSON line: for each arm the encoder sessions opened, encode calls, process CPU, and what each
//! consumer saw (frames per second, the gap between access units: median, p95, max, the share
//! later than 1.5 frames, units its queue lost).
//!
//! ```text
//! cargo run --release -p simee-encode --features openh264 --example hub_bench -- \
//!   [--consumers 3] [--size 1080x2400] [--max-size 1280] [--fps 30] [--source-fps 60] \
//!   [--seconds 10] [--bitrate 4000000] [--encoder openh264|fake]
//! ```
//! `--encoder fake` emits fixed-size units for free: sessions and pacing without the encoder's CPU
//! (what the tests run). scripts/bench/hub.sh adds the quiet gate and the host record.

#[path = "synthetic/mod.rs"]
#[allow(dead_code)] // the noise content is linux_bench's
mod synthetic;

fn main() {
    if let Err(e) = bench::run(&std::env::args().skip(1).collect::<Vec<_>>()) {
        eprintln!("hub_bench: {e}");
        std::process::exit(1);
    }
}

mod bench {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use simee_encode::hub::{Hub, RecvError, SubscriberConfig};
    use simee_encode::pacing::Pacing;
    use simee_encode::stream::{self, AccessUnit, Controls, Encoder, Flow, Source};
    use simee_encode::{EncoderConfig, Picture, PixelOrder, Result};

    use crate::synthetic::{self, Content};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Kind {
        OpenH264,
        Fake,
    }

    /// Frames at a fixed rate from a pre-rendered cycle, like a device that presents them.
    struct Cycle {
        frames: Vec<Picture>,
        period: Duration,
        next_at: Instant,
        shown: usize,
        current: Option<usize>,
    }

    impl Cycle {
        fn new(frames: Vec<Picture>, source_fps: u64) -> Cycle {
            Cycle { frames, period: Duration::from_micros(1_000_000 / source_fps.max(1)), next_at: Instant::now(), shown: 0, current: None }
        }
    }

    impl Source for Cycle {
        type Picture = Picture;

        fn wait(&mut self, deadline: Instant) -> Result<Option<Instant>> {
            let (at, frame) = (self.next_at, self.shown % self.frames.len());
            std::thread::sleep(at.min(deadline).saturating_duration_since(Instant::now()));
            if at > deadline {
                return Ok(None);
            }
            self.current = Some(frame);
            self.shown += 1;
            self.next_at += self.period;
            Ok(Some(at))
        }

        fn picture(&mut self) -> Result<Option<&Picture>> {
            Ok(self.current.map(|i| &self.frames[i]))
        }
    }

    /// What the bench counts about every encoder an arm opens.
    #[derive(Default)]
    struct Counts {
        sessions: AtomicU64,
        calls: AtomicU64,
    }

    /// An encoder that counts its own opening and its calls.
    struct Counted {
        inner: Option<Box<dyn Encoder<Picture>>>,
        counts: Arc<Counts>,
    }

    impl Counted {
        fn open(kind: Kind, config: &EncoderConfig, counts: &Arc<Counts>) -> Result<Counted> {
            counts.sessions.fetch_add(1, Ordering::Relaxed);
            let inner: Option<Box<dyn Encoder<Picture>>> = match kind {
                Kind::Fake => None,
                #[cfg(all(target_os = "linux", feature = "openh264"))]
                Kind::OpenH264 => Some(Box::new(simee_encode::OpenH264Encoder::new(config.clone())?)),
                #[cfg(not(all(target_os = "linux", feature = "openh264")))]
                Kind::OpenH264 => {
                    let _ = config;
                    return Err(simee_encode::Error::Encoder("--encoder openh264 needs Linux and --features openh264".into()));
                }
            };
            Ok(Counted { inner, counts: counts.clone() })
        }
    }

    impl Encoder<Picture> for Counted {
        fn encode(&mut self, picture: &Picture, pts: Duration, keyframe: bool) -> Result<Vec<AccessUnit>> {
            self.counts.calls.fetch_add(1, Ordering::Relaxed);
            match self.inner.as_mut() {
                Some(e) => e.encode(picture, pts, keyframe),
                None => Ok(vec![AccessUnit {
                    data: vec![0; if keyframe { 20_000 } else { 2_000 }],
                    pts,
                    keyframe,
                    heartbeat: false,
                    encode_time: Duration::ZERO,
                }]),
            }
        }

        fn set_bitrate(&mut self, bps: u64) -> Result<()> {
            self.inner.as_mut().map_or(Ok(()), |e| e.set_bitrate(bps))
        }
    }

    /// When each access unit reached one consumer.
    #[derive(Default)]
    struct Seen {
        at: Vec<Instant>,
        bytes: u64,
        dropped: u64,
    }

    impl Seen {
        fn note(&mut self, unit: &AccessUnit) {
            self.at.push(Instant::now());
            self.bytes += unit.data.len() as u64;
        }
    }

    pub struct Settings {
        consumers: usize,
        size: (u32, u32),
        max_size: Option<u32>,
        fps: u32,
        source_fps: u64,
        seconds: f64,
        bitrate: u32,
        kind: Kind,
    }

    fn value(args: &[String], name: &str) -> Option<String> {
        args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
    }

    fn number<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> std::result::Result<T, String> {
        value(args, name).map_or(Ok(default), |v| v.parse().map_err(|_| format!("{name} wants a number, got {v}")))
    }

    impl Settings {
        pub fn parse(args: &[String]) -> std::result::Result<Settings, String> {
            let size = match value(args, "--size") {
                None => (1080, 2400),
                Some(s) => {
                    let (w, h) = s.split_once('x').ok_or("--size wants WxH")?;
                    (w.parse().map_err(|_| "--size width")?, h.parse().map_err(|_| "--size height")?)
                }
            };
            let kind = match value(args, "--encoder").as_deref() {
                None | Some("openh264") => Kind::OpenH264,
                Some("fake") => Kind::Fake,
                Some(other) => return Err(format!("--encoder openh264|fake, not {other}")),
            };
            let consumers = number(args, "--consumers", 3usize)?;
            if consumers == 0 {
                return Err("--consumers wants at least 1".into());
            }
            Ok(Settings {
                consumers,
                size,
                max_size: value(args, "--max-size")
                    .map(|v| v.parse::<u32>().map_err(|_| "--max-size wants a number"))
                    .transpose()?
                    .filter(|n| *n != 0),
                fps: number(args, "--fps", 30)?,
                source_fps: number(args, "--source-fps", 60)?,
                seconds: number(args, "--seconds", 10.0)?,
                bitrate: number(args, "--bitrate", 4_000_000)?,
                kind,
            })
        }

        fn config(&self) -> EncoderConfig {
            EncoderConfig { fps: self.fps, bitrate_bps: self.bitrate, max_size: self.max_size, ..EncoderConfig::default() }
        }
    }

    fn frames(s: &Settings) -> Vec<Picture> {
        // Eight steps of a 24-pixel scroll and back: a drawer being dragged.
        (0..16)
            .map(|i| synthetic::picture(Content::Drawer, s.size.0, s.size.1, if i < 8 { i * 24 } else { (15 - i) * 24 }, PixelOrder::Rgba))
            .collect()
    }

    /// User plus system CPU time of this process in seconds; `None` where /proc has none.
    fn cpu_seconds() -> Option<f64> {
        let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
        let rest = stat.rsplit_once(')')?.1;
        let f: Vec<f64> = rest.split_whitespace().skip(11).take(2).filter_map(|v| v.parse().ok()).collect();
        (f.len() == 2).then(|| f.iter().sum::<f64>() / 100.0)
    }

    /// One arm's measurements, as a JSON object.
    pub struct Arm {
        sessions: u64,
        calls: u64,
        wall: f64,
        cpu: Option<f64>,
        consumers: Vec<Seen>,
        period_ms: f64,
    }

    fn percentile(sorted: &[f64], p: f64) -> f64 {
        sorted.get(((sorted.len().max(1) - 1) as f64 * p).round() as usize).copied().unwrap_or(0.0)
    }

    impl Arm {
        #[cfg(test)]
        pub fn sessions(&self) -> u64 {
            self.sessions
        }

        #[cfg(test)]
        pub fn calls(&self) -> u64 {
            self.calls
        }

        #[cfg(test)]
        pub fn units(&self) -> Vec<usize> {
            self.consumers.iter().map(|c| c.at.len()).collect()
        }

        fn json(&self) -> String {
            let late_after = self.period_ms * 1.5;
            let per: Vec<String> = self
                .consumers
                .iter()
                .map(|c| {
                    // The first units settle the encoder; the gaps after them are the pacing.
                    let mut gaps: Vec<f64> = c.at.windows(2).skip(5).map(|w| (w[1] - w[0]).as_secs_f64() * 1e3).collect();
                    gaps.sort_by(f64::total_cmp);
                    let late = gaps.iter().filter(|g| **g > late_after).count() as f64 / gaps.len().max(1) as f64;
                    format!(
                        "{{\"fps\":{:.1},\"gap_ms_p50\":{:.2},\"gap_ms_p95\":{:.2},\"gap_ms_max\":{:.2},\"late_share\":{:.3},\"kbit_s\":{:.0},\"dropped\":{}}}",
                        c.at.len() as f64 / self.wall,
                        percentile(&gaps, 0.5),
                        percentile(&gaps, 0.95),
                        gaps.last().copied().unwrap_or(0.0),
                        late,
                        c.bytes as f64 * 8.0 / self.wall / 1e3,
                        c.dropped,
                    )
                })
                .collect();
            let cpu = self.cpu.map_or("null".to_string(), |c| format!("{:.1}", c / self.wall * 100.0));
            format!(
                "{{\"encoder_sessions\":{},\"encode_calls\":{},\"cpu_pct_of_a_core\":{cpu},\"wall_s\":{:.2},\"consumers\":[{}]}}",
                self.sessions,
                self.calls,
                self.wall,
                per.join(",")
            )
        }
    }

    /// All consumers subscribed to one hub.
    pub fn shared(s: &Settings, pictures: Vec<Picture>) -> std::result::Result<Arm, String> {
        let counts = Arc::new(Counts::default());
        // The window opens before the first subscriber starts the encoder, as the private arm's
        // does before its threads open theirs: both pay their setup inside it.
        let (cpu0, t0) = (cpu_seconds(), Instant::now());
        let until = t0 + Duration::from_secs_f64(s.seconds);
        let (c, kind, source_fps) = (counts.clone(), s.kind, s.source_fps);
        let hub = Hub::open(
            "bench",
            s.config(),
            None,
            move |_| Ok(Cycle::new(pictures, source_fps)),
            move |config| Counted::open(kind, config, &c),
        );
        let subs = (0..s.consumers)
            .map(|_| hub.subscribe(SubscriberConfig::default()).map_err(|e| e.to_string()))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let handles: Vec<_> = subs
            .into_iter()
            .map(|sub| {
                std::thread::spawn(move || -> std::result::Result<Seen, String> {
                    let mut seen = Seen::default();
                    while Instant::now() < until {
                        match sub.recv_timeout(Duration::from_millis(100)) {
                            Ok(unit) => seen.note(&unit),
                            Err(RecvError::Timeout) => {}
                            Err(RecvError::Ended(why)) => return Err(why),
                        }
                    }
                    seen.dropped = sub.dropped();
                    Ok(seen)
                })
            })
            .collect();
        let consumers = handles
            .into_iter()
            .map(|h| h.join().map_err(|_| "a consumer panicked".to_string())?)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let (wall, cpu) = (t0.elapsed().as_secs_f64(), cpu_seconds().zip(cpu0).map(|(a, b)| a - b));
        Ok(Arm {
            sessions: counts.sessions.load(Ordering::Relaxed),
            calls: counts.calls.load(Ordering::Relaxed),
            wall,
            cpu,
            consumers,
            period_ms: 1e3 / f64::from(s.fps.max(1)),
        })
    }

    /// Each consumer runs its own loop and encoder, as every stream did before the hub.
    pub fn private(s: &Settings, pictures: Vec<Picture>) -> std::result::Result<Arm, String> {
        let counts = Arc::new(Counts::default());
        let (cpu0, t0) = (cpu_seconds(), Instant::now());
        let until = t0 + Duration::from_secs_f64(s.seconds);
        let handles: Vec<_> = (0..s.consumers)
            .map(|_| {
                let (config, kind, counts, pictures, source_fps, fps) =
                    (s.config(), s.kind, counts.clone(), pictures.clone(), s.source_fps, s.fps);
                std::thread::spawn(move || -> std::result::Result<Seen, String> {
                    let mut source = Cycle::new(pictures, source_fps);
                    let mut encoder = Counted::open(kind, &config, &counts).map_err(|e| e.to_string())?;
                    let mut seen = Seen::default();
                    stream::run(&mut source, &mut encoder, Pacing::new(fps, None), &Controls::default(), |unit| {
                        seen.note(&unit);
                        Ok(if Instant::now() >= until { Flow::Stop } else { Flow::Continue })
                    })
                    .map_err(|e| e.to_string())?;
                    Ok(seen)
                })
            })
            .collect();
        let consumers = handles
            .into_iter()
            .map(|h| h.join().map_err(|_| "a consumer panicked".to_string())?)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let (wall, cpu) = (t0.elapsed().as_secs_f64(), cpu_seconds().zip(cpu0).map(|(a, b)| a - b));
        Ok(Arm {
            sessions: counts.sessions.load(Ordering::Relaxed),
            calls: counts.calls.load(Ordering::Relaxed),
            wall,
            cpu,
            consumers,
            period_ms: 1e3 / f64::from(s.fps.max(1)),
        })
    }

    pub fn run(args: &[String]) -> std::result::Result<(), String> {
        let s = Settings::parse(args)?;
        let pictures = frames(&s);
        // The private arm first and the shared one second would favor neither: each has its own
        // threads and encoders, and the process is idle between them.
        let private = private(&s, pictures.clone())?;
        std::thread::sleep(Duration::from_secs(1));
        let shared = shared(&s, pictures)?;
        println!(
            "{{\"consumers\":{},\"size\":\"{}x{}\",\"fps_cap\":{},\"source_fps\":{},\"seconds\":{},\"shared\":{},\"private\":{}}}",
            s.consumers,
            s.size.0,
            s.size.1,
            s.fps,
            s.source_fps,
            s.seconds,
            shared.json(),
            private.json()
        );
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn settings(consumers: usize) -> Settings {
            let args: Vec<String> =
                ["--encoder", "fake", "--size", "64x64", "--seconds", "0.25", "--fps", "30", "--consumers", &consumers.to_string()]
                    .iter()
                    .map(ToString::to_string)
                    .collect();
            Settings::parse(&args).expect("settings")
        }

        #[test]
        fn one_encoder_serves_every_consumer_where_private_ones_each_open_their_own() {
            let s = settings(3);
            let shared = shared(&s, frames(&s)).expect("shared arm");
            let private = private(&s, frames(&s)).expect("private arm");
            assert_eq!((shared.sessions(), private.sessions()), (1, 3));
            // Counts and structure only, never elapsed time: a consumer sees at most one unit per
            // encode call of the shared encoder, and the private arm's units each cost a call.
            assert!(shared.units().iter().all(|n| (1..=shared.calls() as usize).contains(n)), "{:?}", shared.units());
            assert!(private.units().iter().all(|n| *n >= 1));
            assert!(private.units().iter().sum::<usize>() as u64 <= private.calls());
            assert!(shared.json().contains("\"encoder_sessions\":1"));
        }

        #[test]
        fn settings_refuse_nonsense() {
            let bad = |a: &[&str]| Settings::parse(&a.iter().map(ToString::to_string).collect::<Vec<_>>()).is_err();
            assert!(bad(&["--consumers", "0"]));
            // 0 is the full frame, as scripts/bench/hub.sh and encode-linux.sh spell it.
            assert!(!bad(&["--max-size", "0"]));
            assert!(bad(&["--max-size", "big"]));
            assert!(bad(&["--encoder", "x264"]));
            assert!(bad(&["--size", "wide"]));
        }
    }
}
