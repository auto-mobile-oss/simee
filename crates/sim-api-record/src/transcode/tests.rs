#![allow(clippy::unwrap_used)]
use sim_core::hostfs::CommandExt;
use sim_core::platform::Platform;
use sim_recording::recording::{Clock, Device, Origin, OriginKind, State, Transcode, Video};
use std::sync::atomic::AtomicBool;

use super::*;

struct Temp(sim_core::scratch::Scratch);

impl Temp {
    fn new() -> Temp {
        Temp(sim_core::scratch::Scratch::new("simee-transcode"))
    }
}

/// A fake `ffmpeg`: logs each call (its niceness and arguments), and for the last pass writes
/// `$0.out` to the output, and keeps a copy of an `audio.pcm` input as `$0.pcm`. `$0.fail` makes it exit 1; `$0.say` makes it print that file to stderr and exit 1; `$0.gate` makes it wait for `$0.go` after
/// reporting half its progress and writing `$0.pid`, with `$0.waiting` saying it is there; `$0.slow` holds each call for 20 ms.
/// [`sim_android::testing::write_script`] adds the `#!/bin/sh` line.
const FAKE: &str = r#"me="$0"
for last; do :; done
echo "start nice=$(ps -o ni= -p $$ | tr -d " ") $*" >> "$me.log"
for a; do case "$a" in *audio.pcm) cp "$a" "$me.pcm";; esac; done
echo "out_time_us=500000"
echo $$ > "$me.pid"
if [ -f "$me.gate" ]; then
  touch "$me.waiting"
  while [ ! -f "$me.go" ]; do sleep 0.05; done
fi
[ -f "$me.slow" ] && sleep 0.02
if [ -f "$me.die" ]; then kill -KILL $$; fi
echo "pgid=$(ps -o pgid= -p $$ | tr -d " ") ppgid=$(ps -o pgid= -p $PPID | tr -d " ")" > "$me.pg"
if [ -f "$me.say" ]; then cat "$me.say" >&2; exit 1; fi
if [ -f "$me.fail" ]; then echo "boom: no space left" >&2; exit 1; fi
echo "out_time_us=1000000"
case "$last" in *.part) cp "$me.out" "$last";; esac
echo "end" >> "$me.log"
"#;

struct Rig {
    _tmp: Temp,
    store: RecordingStore,
    script: PathBuf,
    env: Env,
}

fn accept(_: &Path, _: u64, _: u64, _: u64) -> Result<(), String> {
    Ok(())
}

impl Rig {
    fn new() -> Rig {
        let tmp = Temp::new();
        let script = tmp.0.join("ffmpeg");
        // Not `fs::write`: another test thread's fork while it held the file open for writing would
        // keep it open in that child until its exec, and the job's exec of the fake would fail
        // with ETXTBSY (#1694). `write_script` returns once the fake has run.
        sim_android::testing::write_script(&script, FAKE);
        fs::write(tmp.0.join("ffmpeg.out"), b"webm bytes").unwrap();
        let env = Env {
            ffmpeg: Report {
                path: script.clone(),
                origin: ffmpeg::Origin::Env,
                version: "7.1".into(),
                video: true,
                audio: Some("libopus"),
                sync: Some("-fps_mode"),
                unknown_options: Vec::new(),
            },
            wrappers: Vec::new(),
            busy: || false,
            busy_poll: Duration::from_millis(10),
            sync: |_| Ok(()),
            verify: accept,
            stop: || false,
        };
        Rig { store: RecordingStore::new(tmp.0.join("recordings")), _tmp: tmp, script, env }
    }

    fn flag(&self, name: &str) {
        fs::write(format!("{}.{name}", self.script.display()), b"").unwrap();
    }

    fn log(&self) -> Vec<String> {
        fs::read_to_string(format!("{}.log", self.script.display())).unwrap_or_default().lines().map(String::from).collect()
    }

    /// A complete recording of `device` with `n` two-second segments, in `state`.
    fn recording(&self, device: &str, state: VideoState) -> String {
        let device = Device { id: device.into(), name: device.into(), platform: Some(Platform::Android), ..Device::default() };
        let rec = self
            .store
            .create(device, Origin { kind: OriginKind::Manual, reason: None, ..Default::default() }, Clock::start("CLOCK_MONOTONIC", 1, 1))
            .unwrap();
        let video = rec.dir.join("video");
        fs::create_dir_all(&video).unwrap();
        fs::write(video.join("init.mp4"), b"init").unwrap();
        let mut index = String::new();
        for seq in 0..3u32 {
            fs::write(video.join(format!("seg-{seq:06}.m4s")), format!("seg{seq}")).unwrap();
            index.push_str(&format!(
                "{{\"seq\":{seq},\"t_ns\":{},\"end_ns\":{},\"bytes\":4}}\n",
                u64::from(seq) * 2_000_000_000,
                (u64::from(seq) + 1) * 2_000_000_000
            ));
        }
        fs::write(video.join("index.jsonl"), index).unwrap();
        let id = rec.manifest.id.clone();
        self.store
            .update(&rec.manifest.device.id, &id, |m| {
                m.state = State::Complete;
                m.span.t1_ns = 6_000_000_000;
                m.video = Some(Video {
                    state,
                    codec: "h264".into(),
                    fps_max: 30,
                    bytes: 1000,
                    transcode: Some(Transcode { preset: "size".into(), ..Transcode::default() }),
                    ..Video::default()
                });
            })
            .unwrap();
        id
    }

    fn manifest(&self, device: &str, id: &str) -> Manifest {
        self.store.open(device, id).unwrap().manifest
    }
}

fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !cond() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn plan<'a>(preset: Preset, audio: Option<AudioIn<'a>>) -> Plan<'a> {
    Plan {
        preset,
        input: Input::File(Path::new("/w/run-0.mp4")),
        out: Path::new("/r/video.webm.part"),
        pass_log: Path::new("/w/pass"),
        audio,
        sync: "-fps_mode",
        hold: None,
        fit: None,
        color: Color::SCREEN,
    }
}

/// What every pass says about the picture's colors, as literals: ffmpeg's own names, not simee's constant.
const LABEL: &str = "setparams=range=tv:color_primaries=bt709:color_trc=iec61966-2-1:colorspace=bt709";
const COLORS: &str = "-vf setparams=range=tv:color_primaries=bt709:color_trc=iec61966-2-1:colorspace=bt709 -color_range tv -color_primaries bt709 -color_trc iec61966-2-1 -colorspace bt709";

const COMMON: &str = "-y -hide_banner -nostdin -loglevel error -nostats -progress pipe:1 -i /w/run-0.mp4 -map 0:v:0 -c:v libvpx-vp9 -b:v 0";

#[test]
fn the_size_preset_is_two_passes_and_the_fast_preset_one() {
    let p = plan(Preset::Size, None);
    assert_eq!(
        args(&p, 1).join(" "),
        format!(
            "{COMMON} -crf 36 -deadline good -cpu-used 2 -row-mt 1 -tune-content screen -g 60 -auto-alt-ref 0 -fps_mode vfr -enc_time_base:v 1/1000 {COLORS} -pass 1 -passlogfile /w/pass -an -f null -"
        )
    );
    assert_eq!(
        args(&p, 2).join(" "),
        format!(
            "{COMMON} -crf 36 -deadline good -cpu-used 2 -row-mt 1 -tune-content screen -g 60 -auto-alt-ref 0 -fps_mode vfr -enc_time_base:v 1/1000 {COLORS} -pass 2 -passlogfile /w/pass -an -f webm /r/video.webm.part"
        )
    );
    let fast = plan(Preset::Fast, None);
    assert_eq!(
        args(&fast, 1).join(" "),
        format!(
            "{COMMON} -crf 38 -deadline good -cpu-used 5 -row-mt 1 -tune-content screen -g 60 -auto-alt-ref 0 -fps_mode vfr -enc_time_base:v 1/1000 {COLORS} -an -f webm /r/video.webm.part"
        )
    );
    assert!(!args(&p, 2).iter().any(|a| a == "-copyts"));
}

/// #1617: ffmpeg before 5.1 has no `-fps_mode` ("Option not found"); the plan names the option
/// the probe found, and `-vsync vfr` is the same setting there.
#[test]
fn the_frame_time_option_is_the_one_the_probe_found() {
    let mut p = plan(Preset::Fast, None);
    p.sync = "-vsync";
    let a = args(&p, 1).join(" ");
    assert!(a.contains("-auto-alt-ref 0 -vsync vfr -enc_time_base:v 1/1000 -vf setparams=") && !a.contains("-fps_mode"), "{a}");
}

#[test]
fn audio_uses_the_encoder_found_and_concat_lists_are_read_unsafe() {
    let encoder = ["-c:a", "opus", "-strict", "experimental"];
    let audio = AudioIn { pcm: Path::new("/w/audio.pcm"), rate: 48_000, encoder: &encoder };
    let mut p = plan(Preset::Fast, Some(audio));
    let a = args(&p, 1).join(" ");
    assert!(a.contains("-c:a opus -strict experimental -b:a 48k -vbr on -application audio -f webm"), "{a}");
    p.input = Input::Concat(Path::new("/w/list.ffconcat"));
    assert!(args(&p, 1).join(" ").contains("-f concat -safe 0 -i /w/list.ffconcat"));
}

/// #1057: the audio is a second input, raw PCM at the recording's rate, read only by the pass
/// that writes the WebM (the first pass of two encodes video into null) and mapped beside the
/// video. No `-itsoffset`: the assembly already starts it at the video's first frame.
#[test]
fn the_audio_is_a_raw_pcm_input_of_the_last_pass_only() {
    let encoder = ["-c:a", "libopus"];
    let audio = AudioIn { pcm: Path::new("/w/audio.pcm"), rate: 44_100, encoder: &encoder };
    let p = plan(Preset::Size, Some(audio));
    let first = args(&p, 1).join(" ");
    assert!(!first.contains("audio.pcm") && first.ends_with("-an -f null -"), "{first}");
    let last = args(&p, 2).join(" ");
    assert!(last.contains("-i /w/run-0.mp4 -f s16le -ar 44100 -ac 2 -i /w/audio.pcm -map 0:v:0 "), "{last}");
    assert!(last.ends_with("-map 1:a:0 -c:a libopus -b:a 48k -vbr on -application audio -f webm /r/video.webm.part"), "{last}");
    assert!(!last.contains("-an") && !last.contains("-itsoffset"), "{last}");
}

/// #1057: a recording with live audio is muxed from its segments, placed by `t_ns` from the
/// video's first frame (`offset_ns`) with its gap silent, and the commit replaces `audio/` too.
#[test]
fn a_recordings_audio_segments_go_into_the_webm_by_their_time() {
    use sim_recording::recording::audio::{self as pcm_track, Writer};
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Segments);
    let dir = rig.store.dir("dev", &id).unwrap();
    let origin = rig.manifest("dev", &id).clock.origin_mono_ns;
    let rate = 48_000;
    let buf = |v: i16| vec![v; 480 * 2];
    let step = pcm_track::frames_to_ns(480, rate);
    let mut w = Writer::create(&dir, origin, rate).unwrap();
    // 10 ms buffers from 1 s; a 50 ms hole after the second.
    w.push(origin + 1_000_000_000, rate, &buf(100), false).unwrap();
    w.push(origin + 1_000_000_000 + step, rate, &buf(100), false).unwrap();
    w.push(origin + 1_000_000_000 + 2 * step + 50_000_000, rate, &buf(-100), false).unwrap();
    w.finish().unwrap();
    rig.store
        .update("dev", &id, |m| {
            m.video.as_mut().unwrap().offset_ns = 500_000_000;
            m.audio = Some(Audio {
                state: VideoState::Segments,
                codec: "pcm".into(),
                sample_rate: Some(rate),
                offset_ms: Some(55),
                ..Audio::default()
            });
        })
        .unwrap();
    assert_eq!(run_job(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Committed, "{:?}", rig.manifest("dev", &id).warnings);
    let starts: Vec<_> = rig.log().into_iter().filter(|l| l.starts_with("start")).collect();
    assert!(!starts[0].contains("audio.pcm"), "{starts:?}");
    assert!(starts[1].contains("-f s16le -ar 48000 -ac 2 -i ") && starts[1].contains("-map 1:a:0 -c:a libopus"), "{starts:?}");
    let pcm = fs::read(format!("{}.pcm", rig.script.display())).unwrap();
    let left = |frame: usize| i16::from_le_bytes([pcm[frame * 4], pcm[frame * 4 + 1]]);
    // 0.5 s of silence (1 s less offset_ns), 20 ms of the first segment, 50 ms of gap, 10 ms more.
    assert_eq!((left(0), left(23_999)), (0, 0));
    assert_eq!((left(24_000), left(24_959)), (100, 100));
    assert_eq!((left(24_960), left(27_359)), (0, 0), "the gap is silent in the WebM");
    assert_eq!(left(27_360), -100);
    assert_eq!(pcm.len(), (27_360 + 480) * 4, "nothing made up past the last segment");
    let m = rig.manifest("dev", &id);
    let a = m.audio.unwrap();
    assert_eq!((a.state, a.codec.as_str(), a.bitrate_bps, a.sample_rate), (VideoState::Webm, "opus", 48_000, None));
    assert_eq!(a.offset_ms, Some(55), "nothing was shifted, so the WebM's sound is as late as the PCM's");
    assert!(!dir.join("audio").exists(), "the WebM replaces audio/ too");
}

#[test]
fn priority_wrappers_per_host() {
    let all = |_: &str| true;
    let words = |v: Vec<Vec<String>>| v.iter().map(|w| w.join(" ")).collect::<Vec<_>>();
    assert_eq!(words(priority_wrappers("linux", all)), ["ionice -c3", "nice -n 19"]);
    assert_eq!(words(priority_wrappers("macos", all)), ["taskpolicy -b", "nice -n 19"]);
    assert_eq!(words(priority_wrappers("linux", |n| n == "nice")), ["nice -n 19"]);
    assert!(priority_wrappers("windows", all).is_empty());
}

#[test]
fn the_command_line_is_the_wrappers_then_ffmpeg() {
    let mut rig = Rig::new();
    rig.env.wrappers = priority_wrappers("linux", |_| true);
    let argv = command_line(&rig.env, vec!["-i".into(), "x".into()]);
    assert_eq!(&argv[..3], ["ionice", "-c3", "nice"]);
    assert_eq!(argv[4], "19");
    assert_eq!(&argv[argv.len() - 3..], [rig.script.display().to_string(), "-i".into(), "x".into()].map(String::from));
}

#[test]
fn success_leaves_only_the_webm_and_a_webm_manifest() {
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Segments);
    assert_eq!(run_job(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Committed);
    let dir = rig.store.dir("dev", &id).unwrap();
    assert_eq!(fs::read(dir.join(WEBM)).unwrap(), b"webm bytes");
    for gone in ["video", PART, WORK] {
        assert!(!dir.join(gone).exists(), "{gone} remains");
    }
    let m = rig.manifest("dev", &id);
    let v = m.video.unwrap();
    assert_eq!((v.state, v.codec.as_str(), v.file.as_deref(), v.bytes), (VideoState::Webm, "vp9", Some(WEBM), 10));
    assert_eq!(v.transcode.unwrap().preset, "size");
    assert!(m.warnings.is_empty());
    // Two passes, the first into null, the second into the part file; no input but the segments joined in order.
    let starts: Vec<_> = rig.log().into_iter().filter(|l| l.starts_with("start")).collect();
    assert_eq!(starts.len(), 2);
    assert!(starts[0].ends_with("-f null -") && starts[1].ends_with("video.webm.part"), "{starts:?}");
}

#[test]
fn the_segments_are_joined_in_order_and_a_new_init_starts_a_run() {
    let tmp = Temp::new();
    let video = tmp.0.join("video");
    fs::create_dir_all(&video).unwrap();
    fs::write(video.join("init.mp4"), "A").unwrap();
    fs::write(video.join("init-1.mp4"), "B").unwrap();
    for (seq, body) in [(0, "x"), (1, "y"), (2, "z")] {
        fs::write(video.join(format!("seg-{seq:06}.m4s")), body).unwrap();
    }
    fs::write(video.join("index.jsonl"), "{\"seq\":0}\n{\"seq\":1}\n{\"seq\":2,\"init\":\"init-1.mp4\"}\n").unwrap();
    let work = tmp.0.join("work");
    fs::create_dir_all(&work).unwrap();
    let runs = concat_runs(&video, &work).unwrap();
    let text: Vec<_> = runs.iter().map(|p| fs::read_to_string(p).unwrap()).collect();
    assert_eq!(text, ["Axy", "Bz"]);
}

#[test]
fn segments_after_a_new_init_stay_with_it_until_the_next_one() {
    let tmp = Temp::new();
    let video = tmp.0.join("video");
    fs::create_dir_all(&video).unwrap();
    let index = "{\"seq\":0,\"init\":\"init-0.mp4\"}\n{\"seq\":1}\n{\"seq\":2,\"init\":\"init-2.mp4\"}\n{\"seq\":3}\n{\"seq\":4}\n";
    fs::write(video.join("index.jsonl"), index).unwrap();
    let runs = index_runs(&video).unwrap();
    let seg = |n: &[u32]| n.iter().map(|s| format!("seg-{s:06}.m4s")).collect::<Vec<_>>();
    assert_eq!(runs, [("init-0.mp4".to_owned(), seg(&[0, 1])), ("init-2.mp4".to_owned(), seg(&[2, 3, 4]))]);
}

#[test]
fn ffmpeg_failing_keeps_the_segments_and_records_why() {
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Segments);
    rig.flag("fail");
    let Outcome::Failed(why) = run_job(&rig.store, &rig.env, "dev", &id).unwrap() else { panic!("committed") };
    assert!(why.starts_with("ffmpeg_exit_1") && why.contains("no space left"), "{why}");
    let dir = rig.store.dir("dev", &id).unwrap();
    assert!(dir.join("video/init.mp4").exists() && !dir.join(WEBM).exists() && !dir.join(PART).exists() && !dir.join(WORK).exists());
    let m = rig.manifest("dev", &id);
    assert_eq!(m.video.unwrap().state, VideoState::Failed);
    assert_eq!(m.warnings, [format!("transcode_failed:{why}")]);
    assert!(!is_pending(&rig.manifest("dev", &id)), "a failed recording isn't requeued");
}

/// #6294: a recording's directory is copied elsewhere, so what ffmpeg says is kept without this
/// host's paths: in a failed transcode's warning, a failed audio retry's and a missing ffmpeg's.
#[test]
fn a_warning_with_ffmpegs_words_names_no_host_path_or_home() {
    let clean = |warnings: &[String], root: &Path| {
        assert!(!warnings.is_empty());
        for w in warnings {
            assert!(!w.contains("somebody") && !w.contains("/opt") && !w.contains(&root.display().to_string()), "{w}");
        }
    };
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Segments);
    let dir = rig.store.dir("dev", &id).unwrap();
    let say = PathBuf::from(format!("{}.say", rig.script.display()));
    fs::write(&say, format!("{}/video.tmp/run-0.mp4: bad data; /opt/x/libvpx.so; /Users/somebody/a.log\n", dir.display())).unwrap();
    assert!(matches!(run_job(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Failed(_)));
    let warnings = rig.manifest("dev", &id).warnings;
    assert_eq!(warnings, ["transcode_failed:ffmpeg_exit_1: video.tmp/run-0.mp4: bad data; <path>/libvpx.so; <path>/a.log"]);
    clean(&warnings, rig.store.root());

    // Masked, the line fits in what is kept; cut first, it would end in `/Users/somebod`.
    let id = rig.recording("dev", VideoState::Segments);
    fs::write(&say, format!("{} /Users/somebody/a.log\n", "w".repeat(185))).unwrap();
    run_job(&rig.store, &rig.env, "dev", &id).unwrap();
    assert_eq!(rig.manifest("dev", &id).warnings, [format!("transcode_failed:ffmpeg_exit_1: {} <path>/a.log", "w".repeat(185))]);

    let id = rig.recording("dev", VideoState::Segments);
    assert_eq!(mark_unavailable(&rig.store, "ffmpeg 4.0 at /opt/somebody/bin/ffmpeg lacks the libopus encoder").unwrap(), 1);
    assert_eq!(rig.manifest("dev", &id).warnings, ["transcode_off:ffmpeg 4.0 at <path>/ffmpeg lacks the libopus encoder"]);

    let rig = Rig::new();
    let (id, dir, repair) = kept_take(&rig);
    repair();
    fs::write(format!("{}.say", rig.script.display()), format!("{}/video.webm: /Users/somebody/x: bad\n", dir.display())).unwrap();
    assert!(matches!(retry_audio(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Failed(_)));
    let warnings = rig.manifest("dev", &id).warnings;
    assert!(warnings.contains(&"audio_retry_failed:ffmpeg_exit_1: video.webm: <path>/x: bad".to_owned()), "{warnings:?}");
    clean(&warnings, rig.store.root());
}

#[test]
fn a_truncated_output_fails_the_check_and_is_not_committed() {
    let mut rig = Rig::new();
    rig.env.verify = verify;
    fs::write(format!("{}.out", rig.script.display()), [0x1A, 0x45, 0xDF, 0xA3, 0x84]).unwrap();
    let id = rig.recording("dev", VideoState::Segments);
    let outcome = run_job(&rig.store, &rig.env, "dev", &id).unwrap();
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    let dir = rig.store.dir("dev", &id).unwrap();
    assert!(!dir.join(WEBM).exists() && !dir.join(PART).exists() && dir.join("video").exists());
    let m = rig.manifest("dev", &id);
    assert_eq!(m.video.unwrap().state, VideoState::Failed);
    assert!(m.warnings[0].starts_with("transcode_failed:webm_"), "{:?}", m.warnings);
}

/// #1694: while any process holds the fake open for writing, as a child another test thread forked
/// does until its own exec, the job's exec of it fails with ETXTBSY and the job ends failed: how
/// a rig test failed under load (`success_leaves_only_the_webm_and_a_webm_manifest`, `Failed
/// ("ffmpeg_spawn: Text file busy")`). The rig's `write_script` returns only once the fake runs,
/// so no write descriptor of the rig's own can be left in such a child. Linux refuses the exec;
/// macOS runs it.
#[cfg(target_os = "linux")]
#[test]
fn a_fake_held_open_for_writing_fails_its_exec_as_busy() {
    let rig = Rig::new();
    let held = fs::OpenOptions::new().append(true).open(&rig.script).unwrap();
    let busy = rig.recording("dev", VideoState::Segments);
    let Outcome::Failed(why) = run_job(&rig.store, &rig.env, "dev", &busy).unwrap() else { panic!("the exec ran") };
    assert!(why.starts_with("ffmpeg_spawn") && why.contains("Text file busy"), "{why}");
    // Not run again after `held` closes: another thread's fork may have copied it meanwhile.
    drop(held);
}

#[test]
fn a_crashed_job_is_requeued_and_its_part_file_removed() {
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Transcoding);
    let dir = rig.store.dir("dev", &id).unwrap();
    fs::write(dir.join(PART), b"half").unwrap();
    fs::create_dir_all(dir.join(WORK)).unwrap();
    assert_eq!(drain(&rig.store, &rig.env).unwrap(), 1);
    assert_eq!(fs::read(dir.join(WEBM)).unwrap(), b"webm bytes");
    assert!(!dir.join(PART).exists() && !dir.join(WORK).exists());
    assert_eq!(rig.manifest("dev", &id).video.unwrap().state, VideoState::Webm);
}

#[test]
fn progress_reaches_the_status_while_ffmpeg_runs() {
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Segments);
    rig.flag("gate");
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| run_job(&rig.store, &rig.env, "dev", &id).unwrap());
        wait_until("progress", || progress_of(&id).is_some_and(|p| p > 0.0));
        assert_eq!(rig.manifest("dev", &id).video.unwrap().state, VideoState::Transcoding);
        // Pass 1 of 2 is at 500 000 us of a 6 s span.
        let p = progress_of(&id).unwrap();
        assert!(p > 0.0 && p < 0.5, "{p}");
        let status = crate::status::of_manifest(&rig.manifest("dev", &id), false);
        assert_eq!(status["video"]["progress"].as_f64().map(|p| p > 0.0), Some(true), "{status}");
        fs::write(format!("{}.go", rig.script.display()), b"").unwrap();
        assert_eq!(worker.join().unwrap(), Outcome::Committed);
    });
    assert_eq!(progress_of(&id), None);
}

#[test]
fn two_jobs_run_one_after_the_other_and_a_held_lock_leaves_the_queue_alone() {
    let rig = Rig::new();
    let (a, b) = (rig.recording("dev-a", VideoState::Segments), rig.recording("dev-b", VideoState::Segments));
    rig.flag("slow");
    {
        let _held = host_lock(rig.store.root()).unwrap().unwrap();
        assert!(host_lock(rig.store.root()).unwrap().is_none());
        assert_eq!(drain(&rig.store, &rig.env).unwrap(), 0);
        assert!(rig.log().is_empty());
    }
    assert_eq!(drain(&rig.store, &rig.env).unwrap(), 2);
    // start, start, end, start, start, end... : never two starts before an end of the same job
    let marks: Vec<_> = rig.log().iter().map(|l| l.split(' ').next().unwrap().to_owned()).collect();
    assert_eq!(marks, ["start", "end", "start", "end", "start", "end", "start", "end"]);
    for (d, id) in [("dev-a", a), ("dev-b", b)] {
        assert_eq!(rig.manifest(d, &id).video.unwrap().state, VideoState::Webm);
    }
}

#[test]
fn ffmpeg_runs_niced_when_the_wrappers_say_so() {
    let mut rig = Rig::new();
    if sim_core::exe::find("nice").is_none() {
        return;
    }
    rig.env.wrappers = priority_wrappers("other", |n| n == "nice");
    let id = rig.recording("dev", VideoState::Segments);
    run_job(&rig.store, &rig.env, "dev", &id).unwrap();
    let niceness: i32 = rig.log()[0].split("nice=").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
    // `nice -n 19` adds to the caller's niceness (capped by the system's top), so compare with ours.
    let own = Command::new("ps").args(["-o", "ni=", "-p", &std::process::id().to_string()]).output().unwrap();
    let own: i32 = String::from_utf8_lossy(&own.stdout).trim().parse().unwrap();
    assert!(niceness > own, "ran at niceness {niceness}, the test at {own}");
}

#[test]
fn off_and_live_recordings_are_not_queued_and_pending_bytes_counts_the_rest() {
    let rig = Rig::new();
    let waiting = rig.recording("dev", VideoState::Segments);
    let off = rig.recording("dev", VideoState::Segments);
    rig.store.update("dev", &off, |m| m.transcode_off = true).unwrap();
    let live = rig.recording("dev", VideoState::Segments);
    rig.store.update("dev", &live, |m| m.state = State::Recording).unwrap();
    let done = rig.recording("dev", VideoState::Webm);
    assert_eq!(pending_bytes(&rig.store).unwrap(), 1000);
    assert_eq!(drain(&rig.store, &rig.env).unwrap(), 1);
    assert_eq!(rig.manifest("dev", &waiting).video.unwrap().state, VideoState::Webm);
    for id in [&off, &live] {
        assert_eq!(rig.manifest("dev", id).video.unwrap().state, VideoState::Segments);
    }
    assert_eq!(rig.manifest("dev", &done).video.unwrap().codec, "h264");
    assert_eq!(pending_bytes(&rig.store).unwrap(), 0);
}

#[test]
fn a_writer_that_read_segments_before_the_commit_cannot_bring_them_back() {
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Segments);
    let (store, job) = (rig.store.clone(), id.clone());
    let (read_tx, read_rx) = std::sync::mpsc::channel();
    // Holds the manifest lock across a pause, as a writer between its read and write does.
    let writer = std::thread::spawn(move || {
        store
            .update("dev", &job, |m| {
                assert_ne!(m.video.as_ref().unwrap().state, VideoState::Webm);
                read_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(300));
                m.keep = true;
            })
            .unwrap();
    });
    read_rx.recv().unwrap();
    run_job(&rig.store, &rig.env, "dev", &id).unwrap();
    writer.join().unwrap();
    let m = rig.manifest("dev", &id);
    assert!(m.keep);
    assert_eq!(m.video.unwrap().state, VideoState::Webm);
    assert!(!rig.store.dir("dev", &id).unwrap().join("video").exists());
}

#[test]
fn a_busy_host_makes_the_job_wait() {
    static BUSY: AtomicBool = AtomicBool::new(true);
    let mut rig = Rig::new();
    rig.env.busy = || BUSY.load(Ordering::SeqCst);
    let id = rig.recording("dev", VideoState::Segments);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| run_job(&rig.store, &rig.env, "dev", &id).unwrap());
        std::thread::sleep(Duration::from_millis(100));
        assert!(rig.log().is_empty());
        assert_eq!(rig.manifest("dev", &id).video.unwrap().state, VideoState::Segments);
        BUSY.store(false, Ordering::SeqCst);
        assert_eq!(worker.join().unwrap(), Outcome::Committed);
    });
}

#[test]
fn transcode_is_a_record_start_video_option() {
    let preset = |v: serde_json::Value| crate::options(&serde_json::json!({"device": "d", "video": v})).map(|o| o.preset());
    assert_eq!(preset(serde_json::json!({})).unwrap(), Preset::Size);
    assert_eq!(preset(serde_json::json!({"transcode": "fast"})).unwrap(), Preset::Fast);
    assert_eq!(preset(serde_json::json!({"transcode": "off"})).unwrap(), Preset::Off);
    assert!(preset(serde_json::json!({"transcode": "best"})).unwrap_err().contains("size, fast or off"));
}

#[test]
fn the_real_ffmpeg_makes_a_webm_the_check_accepts() {
    let status = ffmpeg::status();
    let Ok(report) = status.require() else {
        eprintln!("SKIP: no ffmpeg with libvpx-vp9 and Opus ({})", status.require().unwrap_err());
        return;
    };
    let rig = Rig::new();
    let src = rig._tmp.0.join("src.mp4");
    // A two-second fragmented H.264 clip stands in for a recording's segments.
    let made = Command::new(&report.path)
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=30:duration=2", "-c:v", "libx264"])
        .args(["-movflags", "empty_moov+frag_keyframe+default_base_moof", "-pix_fmt", "yuv420p"])
        .arg(&src)
        .status();
    if !made.is_ok_and(|s| s.success()) {
        eprintln!("SKIP: this ffmpeg has no libx264 to make a source");
        return;
    }
    let id = rig.recording("dev", VideoState::Segments);
    let dir = rig.store.dir("dev", &id).unwrap();
    fs::write(dir.join("video/init.mp4"), fs::read(&src).unwrap()).unwrap();
    // No media beyond the init, which already carries the clip.
    fs::write(dir.join("video/index.jsonl"), "{\"seq\":0}\n").unwrap();
    fs::write(dir.join("video/seg-000000.m4s"), b"").unwrap();
    rig.store.update("dev", &id, |m| m.span.t1_ns = 2_000_000_000).unwrap();
    let env = Env {
        ffmpeg: report.clone(),
        wrappers: Vec::new(),
        busy: || false,
        busy_poll: Duration::from_millis(10),
        sync: sync_path,
        verify,
        stop: || false,
    };
    assert_eq!(run_job(&rig.store, &env, "dev", &id).unwrap(), Outcome::Committed, "{:?}", rig.manifest("dev", &id).warnings);
}

/// Writes a recording's `video/` the way the segmenter does from a real two-second H.264 clip at
/// `rate` frames a second with no B-frames: `init.mp4`, one `seg-<n>.m4s` per fragment (a `moof`
/// and its `mdat`) and their index. `None` when the host's ffmpeg can't make the clip.
fn real_segments(report: &Report, tmp: &Path, video: &Path, rate: u32) -> Option<()> {
    let src = tmp.join("src.mp4");
    let made = Command::new(&report.path)
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", &format!("testsrc=size=320x240:rate={rate}:duration=2"), "-c:v", "libx264"])
        .args(["-bf", "0", "-g", &rate.to_string(), "-movflags", "empty_moov+frag_keyframe+default_base_moof", "-pix_fmt", "yuv420p"])
        .arg(&src)
        .status();
    if !made.is_ok_and(|s| s.success()) {
        return None;
    }
    let bytes = fs::read(&src).unwrap();
    let mut boxes = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let size = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        boxes.push((bytes[at + 4..at + 8].to_vec(), at, at + size));
        at += size;
    }
    let first_moof = boxes.iter().find(|b| b.0 == b"moof").unwrap().1;
    fs::write(video.join("init.mp4"), &bytes[..first_moof]).unwrap();
    let mut index = String::new();
    for (seq, moof) in boxes.iter().filter(|b| b.0 == b"moof").enumerate() {
        let end = boxes.iter().find(|b| b.0 == b"mdat" && b.1 >= moof.2).unwrap().2;
        fs::write(video.join(format!("seg-{seq:06}.m4s")), &bytes[moof.1..end]).unwrap();
        index.push_str(&format!("{{\"seq\":{seq}}}\n"));
    }
    fs::write(video.join("index.jsonl"), index).unwrap();
    Some(())
}

/// #1792: an Android display sends nothing while the screen is still, so a take whose last
/// seconds are still has its last frame well before the span's end. The transcode holds that
/// frame to the end, which the check then finds there.
#[test]
fn a_still_tail_is_held_to_the_end_of_the_span() {
    let status = ffmpeg::status();
    let Ok(report) = status.require() else {
        eprintln!("SKIP: no ffmpeg with libvpx-vp9 and Opus ({})", status.require().unwrap_err());
        return;
    };
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Segments);
    let dir = rig.store.dir("dev", &id).unwrap();
    if real_segments(report, &rig._tmp.0, &dir.join("video"), 30).is_none() {
        eprintln!("SKIP: this ffmpeg has no libx264 to make a source");
        return;
    }
    // The clip's last frame is at 1.967 s; the take went on, still, to 3.5 s.
    rig.store.update("dev", &id, |m| m.span.t1_ns = 3_500_000_000).unwrap();
    assert_eq!(source_times(&dir.join("video")), Some((0, 1_966_666_666)));
    let env = Env {
        ffmpeg: report.clone(),
        wrappers: Vec::new(),
        busy: || false,
        busy_poll: Duration::from_millis(10),
        sync: sync_path,
        verify,
        stop: || false,
    };
    assert_eq!(run_job(&rig.store, &env, "dev", &id).unwrap(), Outcome::Committed, "{:?}", rig.manifest("dev", &id).warnings);
    let info = webm::parse(BufReader::new(File::open(dir.join(WEBM)).unwrap())).unwrap();
    assert_eq!(info.last_pts_ns, Some(3_500_000_000), "the last frame is held to the span's end");
}

/// #1875: an iOS display sends a frame about every half second while the screen is still, so a
/// take's average frame rate can be a few a second. ffmpeg's default encoder time base is one over
/// that rate, which moved the held frame (and every other) onto a grid of that step, here 500 ms:
/// the last frame missed the span's end by more than a frame. A millisecond time base keeps it.
#[test]
fn a_slow_take_keeps_each_frames_time_and_its_hold_lands_on_the_end() {
    let status = ffmpeg::status();
    let Ok(report) = status.require() else {
        eprintln!("SKIP: no ffmpeg with libvpx-vp9 and Opus ({})", status.require().unwrap_err());
        return;
    };
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Segments);
    let dir = rig.store.dir("dev", &id).unwrap();
    if real_segments(report, &rig._tmp.0, &dir.join("video"), 2).is_none() {
        eprintln!("SKIP: this ffmpeg has no libx264 to make a source");
        return;
    }
    // Frames at 0, 0.5, 1 and 1.5 s; the take went on, still, to 2.7 s (not on the 500 ms grid).
    rig.store.update("dev", &id, |m| m.span.t1_ns = 2_700_000_000).unwrap();
    assert_eq!(source_times(&dir.join("video")), Some((0, 1_500_000_000)));
    let env = Env {
        ffmpeg: report.clone(),
        wrappers: Vec::new(),
        busy: || false,
        busy_poll: Duration::from_millis(10),
        sync: sync_path,
        verify,
        stop: || false,
    };
    assert_eq!(run_job(&rig.store, &env, "dev", &id).unwrap(), Outcome::Committed, "{:?}", rig.manifest("dev", &id).warnings);
    let info = webm::parse(BufReader::new(File::open(dir.join(WEBM)).unwrap())).unwrap();
    assert_eq!(info.last_pts_ns, Some(2_700_000_000), "the last frame is held to the span's end");
}

#[test]
fn every_pass_encodes_on_a_millisecond_time_base() {
    let p = plan(Preset::Size, None);
    for pass in 1..=2 {
        let a = args(&p, pass);
        let at = a.iter().position(|a| a == "-enc_time_base:v").expect("the encoder's time base");
        assert_eq!(a[at + 1], "1/1000", "pass {pass}");
    }
}

#[test]
fn a_hold_clones_the_last_frame_to_the_end_in_every_pass_and_none_is_only_the_label() {
    let mut p = plan(Preset::Size, None);
    for pass in 1..=2 {
        let a = args(&p, pass);
        let at = a.iter().position(|a| a == "-vf").expect("the colors' label");
        assert_eq!(a[at + 1], LABEL, "no hold, only the label");
    }
    p.hold = Some(Hold { last_ns: 1_966_666_666, end_ns: 3_500_000_000 });
    for pass in 1..=2 {
        let a = args(&p, pass);
        let at = a.iter().position(|a| a == "-vf").expect("the hold's filter");
        assert_eq!(a[at + 1], format!("{LABEL},tpad=stop_mode=clone:stop=1,setpts=if(gt(PTS*TB\\,1.967666666)\\,3.500000000/TB\\,PTS)"));
    }
}

/// An SPS of a `width` by `height` macroblock picture, constrained baseline.
fn sps(width: u32, height: u32) -> Vec<u8> {
    fn golomb(bits: &mut Vec<bool>, v: u32) {
        let len = (v + 1).ilog2();
        bits.extend((0..len).map(|_| false));
        bits.extend((0..=len).rev().map(|i| (v + 1) >> i & 1 == 1));
    }
    let mut bits = Vec::new();
    // sps id, log2_max_frame_num, poc type 2, one reference frame, no gaps.
    [0, 0, 2, 1].into_iter().for_each(|v| golomb(&mut bits, v));
    bits.push(false);
    [width - 1, height - 1].into_iter().for_each(|v| golomb(&mut bits, v));
    // Frames only, direct 8x8, no cropping, no VUI, then the stop bit.
    bits.extend([true, true, false, false, true]);
    let bytes = bits.chunks(8).map(|c| c.iter().enumerate().fold(0u8, |b, (i, &x)| b | u8::from(x) << (7 - i)));
    [0x67, 0x42, 0xc0, 0x1e].into_iter().chain(bytes).collect()
}

/// The layout of a recording of `device` whose picture has each of `sizes` (in macroblocks) for a second,
/// from 0.5 s on: its segments hold no real frames.
fn layout_of(device: Device, sizes: &[(u32, u32)]) -> Layout {
    let dir = Temp::new();
    let video = dir.0.join("video");
    fs::create_dir_all(&video).unwrap();
    let mut index = String::new();
    for (seq, &(w, h)) in (0u64..).zip(sizes) {
        let mut mux = sim_recording::fmp4::Fmp4Muxer::new(w as u16 * 16, h as u16 * 16, 90_000);
        let init = if seq == 0 { "init.mp4".into() } else { format!("init-{seq}.mp4") };
        fs::write(video.join(&init), mux.init(&sps(w, h), &[0x68, 0xce]).unwrap()).unwrap();
        let frame = [0, 0, 0, 1, 0x65, 0x88, 0, 7];
        let sample = sim_recording::fmp4::Sample { annexb: &frame, pts_ns: 500_000_000 + seq * 1_000_000_000, keyframe: true };
        fs::write(video.join(format!("seg-{seq:06}.m4s")), mux.segment(&[sample], 1).unwrap().media).unwrap();
        index.push_str(&format!("{{\"seq\":{seq},\"init\":\"{init}\"}}\n"));
    }
    fs::write(video.join("index.jsonl"), index).unwrap();
    let origin = Origin { kind: OriginKind::Manual, reason: None, ..Default::default() };
    let made = RecordingStore::new(dir.0.join("store")).create(device, origin, Clock::start("CLOCK_MONOTONIC", 1, 1)).unwrap();
    Layout::of(&dir.0, &made.manifest)
}

fn phone() -> Device {
    Device { id: "d".into(), ..Device::default() }
}

fn rects(layout: Layout) -> Vec<(u32, u32, u32, u32)> {
    let pictures = layout.in_webm(Path::new("/none"), 0).pictures;
    pictures.iter().map(|p| p.rect.as_ref().unwrap()).map(|r| (r.x, r.y, r.width, r.height)).collect()
}

#[test]
fn a_folded_and_an_open_picture_are_both_whole_in_a_video_as_large_as_both() {
    let layout = layout_of(phone(), &[(40, 80), (78, 72), (40, 80)]);
    assert_eq!(layout.fit, Some((1248, 1280)));
    assert_eq!(rects(layout), [(304, 0, 640, 1280), (0, 64, 1248, 1152), (304, 0, 640, 1280)]);
    // Turned pictures too, none of them enlarged.
    let layout = layout_of(phone(), &[(40, 70), (78, 72), (70, 40)]);
    assert_eq!(rects(layout), [(304, 16, 640, 1120), (0, 0, 1248, 1152), (64, 256, 1120, 640)]);
    // An open foldable that only turned: the manifest says it has two screens.
    let display = |name: &str| sim_recording::recording::DeviceDisplay { name: name.into(), width: 9, height: 9, ..Default::default() };
    let foldable = Device { displays: vec![display("outer"), display("inner")], ..phone() };
    assert_eq!(layout_of(foldable, &[(78, 72), (72, 78)]).fit, Some((1248, 1248)));
}

#[test]
fn a_phone_that_turned_keeps_its_first_size_and_says_where_the_turned_picture_lies() {
    let layout = layout_of(phone(), &[(55, 80), (80, 55)]);
    assert_eq!(layout.fit, Some((880, 1280)));
    assert_eq!(rects(layout), [(0, 0, 880, 1280), (0, 338, 880, 604)]);
    assert_eq!(layout_of(phone(), &[(55, 80), (55, 80)]), Layout::default(), "another run of the same size needs no filter");
    assert_eq!(rect_in((1080, 1920), None), Rect { width: 1080, height: 1920, ..Rect::default() });
}

/// Copies the committed recording of a fold, still in segments, into `rig`'s store: its id and directory.
fn fold_recording(rig: &crate::read_tests::Rig) -> (String, PathBuf) {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-recording/testdata/recordings/v1/fold-duo-segments");
    let (id, dir) = rig.make();
    let theirs = Manifest::parse(&fs::read(from.join("manifest.json")).unwrap()).unwrap();
    fs::create_dir_all(dir.join("video")).unwrap();
    fs::copy(from.join("device_state.jsonl"), dir.join("device_state.jsonl")).unwrap();
    for file in fs::read_dir(from.join("video")).unwrap() {
        let file = file.unwrap();
        fs::copy(file.path(), dir.join("video").join(file.file_name())).unwrap();
    }
    rig.rec
        .store
        .update("pixel", &id, |m| {
            (m.span, m.video, m.tracks.device_state) = (theirs.span, theirs.video, theirs.tracks.device_state);
            m.video.as_mut().unwrap().pictures.clear();
            m.device.displays = theirs.device.displays;
        })
        .unwrap();
    (id, dir)
}

/// The host's ffmpeg. Without one the test prints SKIP and passes, unless `SIMEE_REQUIRE_FFMPEG` is set (CI's is).
pub(crate) fn ffmpeg_or_skip() -> Option<Report> {
    match ffmpeg::status().require() {
        Ok(report) => Some(report.clone()),
        Err(why) => {
            assert!(std::env::var_os("SIMEE_REQUIRE_FFMPEG").is_none(), "SIMEE_REQUIRE_FFMPEG is set but ffmpeg isn't usable: {why}");
            eprintln!("SKIP: no ffmpeg with libvpx-vp9 and Opus ({why})");
            None
        }
    }
}

pub(crate) fn host_env(report: &Report) -> Env {
    Env {
        ffmpeg: report.clone(),
        wrappers: Vec::new(),
        busy: || false,
        busy_poll: Duration::from_millis(10),
        sync: sync_path,
        verify,
        stop: || false,
    }
}

/// The committed fold through the real transcode: each picture at full size where its `rect` says, from the
/// time of a frame that is there, and `recording_frame` answers the same from the WebM as from the segments.
#[test]
fn a_folds_webm_shows_each_screen_as_its_segments_did() {
    let Some(report) = ffmpeg_or_skip() else { return };
    let rig = crate::read_tests::Rig::new();
    let (id, dir) = fold_recording(&rig);
    let shot = |t_ns: u64, display: Option<&str>| {
        let path = rig.root.join("shot.png");
        let p = serde_json::json!({"id": id, "t_ns": t_ns, "display": display, "path": path.to_str()});
        let out = rig.call("recording_frame", p)?;
        Ok::<_, String>((out, sim_core::frame::decode_png(&fs::read(path).unwrap()).unwrap()))
    };
    const MS: u64 = 1_000_000;
    // Closed until 1.967 s and again from 6 s.
    let asked = [
        (1000 * MS, None, "outer"),
        (3000 * MS, None, "inner"),
        (6200 * MS, None, "outer"),
        (3000 * MS, Some("outer"), "outer"),
        // A nanosecond before the open screen's first frame in the WebM.
        (1_966_333_332, Some("outer"), "outer"),
        (3000 * MS, Some("inner"), "inner"),
        (6200 * MS, Some("inner"), "inner"),
    ];
    let from_segments: Vec<_> = asked.iter().map(|a| shot(a.0, a.1).unwrap()).collect();
    let live = rig.rec.store.open("pixel", &id).unwrap().manifest;
    assert_eq!(run_job(&rig.rec.store, &host_env(&report), "pixel", &id).unwrap(), Outcome::Committed, "{:?}", live.warnings);

    let m = rig.rec.store.open("pixel", &id).unwrap().manifest;
    let video = m.video.as_ref().unwrap();
    assert_eq!((video.width, video.height), (480, 480));
    let info = webm::parse(File::open(dir.join(WEBM)).unwrap()).unwrap();
    assert_eq!(info.video.as_ref().map(|v| (v.width, v.height)), Some((480, 480)));
    let shown: Vec<_> = video.pictures.iter().map(|p| (p.display.as_deref().unwrap(), p.rect.clone().unwrap())).collect();
    let rect = |x, y, width, height| Rect { x, y, width, height, ..Rect::default() };
    let (outer, inner) = (("outer", rect(76, 0, 328, 480)), ("inner", rect(0, 72, 480, 336)));
    assert_eq!(shown, [outer.clone(), inner, outer]);
    let frames = sim_recording::playback::read_index(&dir, video).unwrap();
    for p in &video.pictures {
        assert!(frames.times().contains(&p.t_ns), "{} is a frame's own time", p.t_ns);
    }
    // The frame just before a picture is not its own, to the nanosecond.
    let second = frames.times().iter().position(|t| *t == video.pictures[1].t_ns).unwrap();
    assert_eq!(second, 58, "the first segment's 58 frames are the outer screen's");

    for ((t_ns, display, screen), (was, before)) in asked.iter().zip(from_segments) {
        let (is, after) = shot(*t_ns, *display).unwrap();
        let what = format!("{display:?} at {t_ns}");
        assert_eq!((&was["display"], &is["display"]), (&serde_json::json!(screen), &serde_json::json!(screen)), "{what}");
        assert_eq!((was["source"].as_str(), is["source"].as_str()), (Some("segments"), Some("webm")), "{what}");
        assert!(was["t_ns"].as_u64().unwrap().abs_diff(is["t_ns"].as_u64().unwrap()) <= MS, "{what}: {was} {is}");
        assert_eq!((before.width, before.height), (after.width, after.height), "{what}");
        let off: u64 = before.rgba.iter().zip(&after.rgba).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
        assert!(off / (before.rgba.len() as u64) < 6, "{what}: {} a byte", off as f64 / before.rgba.len() as f64);
    }
    let err = shot(500 * MS, Some("inner")).unwrap_err();
    assert!(err.contains("showed nothing yet at 500000000 ns: its first picture is at 1966333333 ns"), "{err}");
    assert!(shot(0, Some("cover")).unwrap_err().contains("`outer` or `inner`"));
}

/// A picture that is shrunk lies where [`rect_in`] says ffmpeg puts it: black right outside, not inside.
#[test]
fn ffmpeg_puts_a_shrunk_picture_where_the_rect_says() {
    let Some(report) = ffmpeg_or_skip() else { return };
    for ((w, h), fit) in [((480, 336), (328, 480)), ((1280, 592), (592, 1280)), ((590, 1280), (1280, 590)), ((300, 200), (640, 480))] {
        let white = format!("color=white:size={w}x{h}:rate=1:duration=1");
        let run = Command::new(&report.path)
            .args(["-loglevel", "error", "-f", "lavfi", "-i", &white, "-vf", &format!("format=yuv420p,{}", fit_filter(fit))])
            .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "-"])
            .output()
            .unwrap();
        assert_eq!(run.stdout.len(), (fit.0 * fit.1) as usize, "{}", String::from_utf8_lossy(&run.stderr));
        let lit = |x: u32, y: u32| run.stdout[(y * fit.0 + x) as usize] > 128;
        let xs: Vec<u32> = (0..fit.0).filter(|&x| lit(x, fit.1 / 2)).collect();
        let ys: Vec<u32> = (0..fit.1).filter(|&y| lit(fit.0 / 2, y)).collect();
        let got = Rect { x: xs[0], y: ys[0], width: xs.len() as u32, height: ys.len() as u32, ..Rect::default() };
        assert_eq!(got, rect_in((w, h), Some(fit)), "{w}x{h} in {fit:?}");
    }
}

#[test]
fn the_fit_is_one_graph_with_the_hold_in_every_pass() {
    let mut p = plan(Preset::Size, None);
    p.fit = Some((880, 1280));
    p.hold = Some(Hold { last_ns: 0, end_ns: 1_000_000_000 });
    for pass in 1..=2 {
        let a = args(&p, pass);
        let at = a.iter().position(|a| a == "-vf").expect("a filter");
        assert!(a[at + 1].starts_with(&format!("{LABEL},scale=w=2*floor(")) && a[at + 1].contains(",pad=880:1280:"), "{}", a[at + 1]);
        assert!(a[at + 1].contains(",setsar=1,tpad="), "then the hold, in one graph: {}", a[at + 1]);
        assert_eq!(a.iter().filter(|a| *a == "-vf").count(), 1, "ffmpeg takes the last -vf only");
    }
}

#[test]
fn only_a_tail_longer_than_a_frame_is_held() {
    let frame = 33_333_333;
    assert_eq!(hold_for(Some((0, 1_970_000_000)), 2_000_000_000, frame), None, "the last frame is within a frame of the end");
    assert_eq!(hold_for(Some((0, 1_966_666_666)), 3_500_000_000, frame), Some(Hold { last_ns: 1_966_666_666, end_ns: 3_500_000_000 }));
    // A ring save's segments are on the ring's clock: what counts is the time since the first.
    assert_eq!(
        hold_for(Some((5_000_000_000, 6_966_666_666)), 3_500_000_000, frame),
        Some(Hold { last_ns: 1_966_666_666, end_ns: 3_500_000_000 })
    );
    assert_eq!(hold_for(None, 3_500_000_000, frame), None, "unreadable segments are transcoded as they are");
}

#[test]
fn a_host_without_ffmpeg_marks_the_queue_off_with_the_hint_and_stops_counting_it() {
    let rig = Rig::new();
    let waiting = rig.recording("dev", VideoState::Segments);
    let live = rig.recording("dev", VideoState::Segments);
    rig.store.update("dev", &live, |m| m.state = State::Recording).unwrap();
    assert_eq!(pending_bytes(&rig.store).unwrap(), 1000);
    assert_eq!(mark_unavailable(&rig.store, "no ffmpeg; install ffmpeg with `apt`").unwrap(), 1);
    let m = rig.manifest("dev", &waiting);
    assert!(m.transcode_off && !is_pending(&m));
    assert_eq!(m.video.unwrap().state, VideoState::Segments);
    assert_eq!(m.warnings, ["transcode_off:no ffmpeg; install ffmpeg with `apt`"]);
    assert!(!rig.manifest("dev", &live).transcode_off, "a recording being written is left alone");
    assert_eq!(pending_bytes(&rig.store).unwrap(), 0, "off isn't counted");
    assert_eq!(mark_unavailable(&rig.store, "again").unwrap(), 0);
    assert_eq!(rig.manifest("dev", &waiting).warnings.len(), 1);
}

#[test]
fn ffmpeg_runs_in_its_own_process_group() {
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Segments);
    run_job(&rig.store, &rig.env, "dev", &id).unwrap();
    let line = fs::read_to_string(format!("{}.pg", rig.script.display())).unwrap();
    let line = line.trim();
    let (pgid, ppgid) = line.strip_prefix("pgid=").unwrap().split_once(" ppgid=").unwrap();
    // `sh` is ffmpeg's stand-in; its parent here is the test process, whose group is not its own.
    let own = Command::new("ps").args(["-o", "pgid=", "-p", &std::process::id().to_string()]).output().unwrap();
    let own = String::from_utf8_lossy(&own.stdout).trim().to_owned();
    assert_ne!(pgid, own, "ffmpeg shares the caller's group");
    assert_eq!(ppgid, own);
}

#[test]
fn an_ffmpeg_that_crashed_on_a_signal_is_failed_with_the_signal_not_retried() {
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Segments);
    rig.flag("die");
    let Outcome::Failed(why) = run_job(&rig.store, &rig.env, "dev", &id).unwrap() else { panic!("not failed") };
    assert!(why.starts_with("ffmpeg_signal_9"), "{why}");
    let m = rig.manifest("dev", &id);
    assert!(!is_pending(&m), "a crash must not go back to the queue: {m:?}");
    assert_eq!(m.video.unwrap().state, VideoState::Failed);
    assert!(m.warnings.iter().any(|w| w.starts_with("transcode_failed:ffmpeg_signal_9")), "{:?}", m.warnings);
    let dir = rig.store.dir("dev", &id).unwrap();
    assert!(dir.join("video/init.mp4").exists() && !dir.join(PART).exists() && !dir.join(WORK).exists());
}

/// Holds ffmpeg at its gate, so the shutdown (the `stop` function) is what ends it.
fn shutdown_rig() -> (Rig, String) {
    let mut rig = Rig::new();
    rig.env.stop = || true;
    let id = rig.recording("dev", VideoState::Segments);
    rig.flag("gate");
    (rig, id)
}

fn alive(pid: &str) -> bool {
    Command::new("ps").args(["-p", pid]).output().unwrap().status.success()
}

#[test]
fn a_shutdown_kills_ffmpegs_group_and_requeues_the_recording() {
    let (mut rig, id) = shutdown_rig();
    // The shutdown comes once ffmpeg is held at its gate, its pid written (#1648): `|| true`
    // could kill its group before the script got that far.
    static WAITING: OnceLock<PathBuf> = OnceLock::new();
    fn at_gate() -> bool {
        WAITING.get().is_some_and(|p| p.exists())
    }
    WAITING.set(PathBuf::from(format!("{}.waiting", rig.script.display()))).unwrap();
    rig.env.stop = at_gate;
    let Outcome::Interrupted(why) = run_job(&rig.store, &rig.env, "dev", &id).unwrap() else { panic!("not interrupted") };
    assert!(why.starts_with("ffmpeg_stopped_by_shutdown"), "{why}");
    let pid = fs::read_to_string(format!("{}.pid", rig.script.display())).unwrap();
    assert!(!alive(pid.trim()), "ffmpeg is still running");
    let m = rig.manifest("dev", &id);
    assert!(is_pending(&m), "{m:?}");
    assert_eq!(m.video.unwrap().state, VideoState::Segments);
    assert_eq!(m.warnings.len(), 1);
    assert!(m.warnings[0].starts_with(INTERRUPTED), "{:?}", m.warnings);
    let dir = rig.store.dir("dev", &id).unwrap();
    assert!(dir.join("video/init.mp4").exists() && !dir.join(PART).exists() && !dir.join(WORK).exists());
    // The next worker finishes it.
    let next = Rig { env: Env { stop: || false, ..rig.env }, ..rig };
    fs::remove_file(format!("{}.gate", next.script.display())).unwrap();
    assert_eq!(run_job(&next.store, &next.env, "dev", &id).unwrap(), Outcome::Committed);
}

#[test]
fn an_ffmpeg_that_died_in_a_shutdown_before_the_watcher_looked_is_requeued() {
    let mut rig = Rig::new();
    rig.env.stop = || true;
    let id = rig.recording("dev", VideoState::Segments);
    // It exits non-zero at once, as ffmpeg does on the SIGTERM a service stop sends it directly.
    rig.flag("fail");
    assert!(matches!(run_job(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Interrupted(_)));
    assert!(is_pending(&rig.manifest("dev", &id)));
}

#[test]
fn a_worker_in_a_shutdown_starts_no_job() {
    let mut rig = Rig::new();
    rig.env.stop = || true;
    let id = rig.recording("dev", VideoState::Segments);
    assert_eq!(drain(&rig.store, &rig.env).unwrap(), 0);
    let m = rig.manifest("dev", &id);
    assert_eq!(m.video.unwrap().state, VideoState::Segments);
    assert!(m.warnings.is_empty(), "a job that never ran spent a retry: {:?}", m.warnings);
}

#[test]
fn a_shutdown_waits_for_the_worker_to_finish_its_job() {
    let kicker = Kicker::default();
    assert!(kicker.wait_idle(Duration::ZERO), "no worker runs yet");
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    kicker.kick(PathBuf::from("/r"), move |_| {
        release_rx.lock().unwrap().recv().unwrap();
    });
    assert!(!kicker.wait_idle(Duration::from_millis(50)), "the worker is mid-job");
    release_tx.send(()).unwrap();
    assert!(kicker.wait_idle(Duration::from_secs(20)));
}

#[test]
fn a_recording_interrupted_too_often_is_failed() {
    let (rig, id) = shutdown_rig();
    for _ in 1..MAX_INTERRUPTS {
        assert!(matches!(run_job(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Interrupted(_)));
        assert!(is_pending(&rig.manifest("dev", &id)));
    }
    let Outcome::Failed(why) = run_job(&rig.store, &rig.env, "dev", &id).unwrap() else { panic!("retried forever") };
    assert!(why.starts_with("interrupted_5_times"), "{why}");
    let m = rig.manifest("dev", &id);
    assert!(!is_pending(&m) && m.video.unwrap().state == VideoState::Failed);
}

#[test]
fn a_worker_stops_the_ffmpeg_a_killed_predecessor_left_behind() {
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Segments);
    let dir = rig.store.dir("dev", &id).unwrap();
    let work = dir.join(WORK);
    fs::create_dir_all(&work).unwrap();
    // A stand-in for the orphan: its own group, this recording's directory on its command line.  `; true` keeps the shell from exec-ing sleep (macOS), which would drop that argument.
    let mut orphan = Command::new("sh")
        .args(["-c", "sleep 60; true", &dir.join("video.webm.part").display().to_string()])
        .process_group(0)
        .spawn()
        .unwrap();
    fs::write(work.join(PGID_FILE), orphan.id().to_string()).unwrap();
    // An unrelated process reusing the id is left alone.
    let mut other = Command::new("sleep").arg("60").process_group(0).spawn().unwrap();
    let stale_other = tempdir_with_pgid(&rig, other.id());
    reap_stale(&stale_other);
    assert!(other.try_wait().unwrap().is_none(), "killed a process that isn't this recording's ffmpeg");
    other.kill().unwrap();
    other.wait().unwrap();
    reap_stale(&dir);
    let deadline = Instant::now() + Duration::from_secs(5);
    while orphan.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            orphan.kill().unwrap();
            orphan.wait().unwrap();
            panic!("the orphan's group was not stopped");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn tempdir_with_pgid(rig: &Rig, pgid: u32) -> PathBuf {
    let dir = rig._tmp.0.join("other-recording");
    fs::create_dir_all(dir.join(WORK)).unwrap();
    fs::write(dir.join(WORK).join(PGID_FILE), pgid.to_string()).unwrap();
    dir
}

#[test]
fn a_process_with_no_ffmpeg_leaves_what_another_process_is_transcoding_alone() {
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Transcoding);
    let held = host_lock(rig.store.root()).unwrap().expect("the lock is free");
    assert_eq!(mark_unavailable(&rig.store, "no ffmpeg").unwrap(), 0);
    assert!(!rig.manifest("dev", &id).transcode_off);
    drop(held);
    assert_eq!(mark_unavailable(&rig.store, "no ffmpeg").unwrap(), 1);
}

static SYNCED: Mutex<Vec<(PathBuf, bool)>> = Mutex::new(Vec::new());

fn record_sync(path: &Path) -> io::Result<()> {
    let during_commit = path.is_dir() || path.extension().is_some_and(|e| e == "part");
    // What the disk can see when this fsync runs: the part file is still there before the rename,
    // the WebM is, and `video/` always is: nothing is deleted before the last fsync.
    let dir = if path.is_dir() { path } else { path.parent().unwrap() };
    assert!(dir.join("video").exists(), "video/ was deleted before {}", path.display());
    SYNCED.lock().unwrap().push((path.to_owned(), dir.join(WEBM).exists()));
    assert!(during_commit);
    Ok(())
}

#[test]
fn the_webm_and_its_directory_are_synced_before_video_goes() {
    let mut rig = Rig::new();
    rig.env.sync = record_sync;
    SYNCED.lock().unwrap().clear();
    let id = rig.recording("dev", VideoState::Segments);
    assert_eq!(run_job(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Committed);
    let dir = rig.store.dir("dev", &id).unwrap();
    let synced = SYNCED.lock().unwrap().clone();
    // The part file before the rename (no WebM yet), then the directory after it (the WebM there).
    assert_eq!(synced, [(dir.join(PART), false), (dir.clone(), true)]);
    assert!(!dir.join("video").exists());
}

#[test]
fn a_failed_sync_keeps_the_segments() {
    let mut rig = Rig::new();
    rig.env.sync = |_| Err(io::Error::other("disk on fire"));
    let id = rig.recording("dev", VideoState::Segments);
    let Outcome::Failed(why) = run_job(&rig.store, &rig.env, "dev", &id).unwrap() else { panic!("committed") };
    assert!(why.contains("fsync") && why.contains("disk on fire"), "{why}");
    let dir = rig.store.dir("dev", &id).unwrap();
    assert!(dir.join("video/init.mp4").exists() && !dir.join(WEBM).exists());
}

#[test]
fn a_boot_or_a_settle_in_progress_is_host_load_and_nothing_else_is() {
    assert!(host_load("tap").is_none());
    let before = HOST_LOAD.load(Ordering::SeqCst);
    let held = host_load("boot_many").unwrap();
    assert!(host_busy());
    let second = host_load("settle").unwrap();
    drop(held);
    assert!(host_busy());
    drop(second);
    assert_eq!(HOST_LOAD.load(Ordering::SeqCst), before);
}

#[test]
fn a_kick_during_the_workers_last_scan_is_not_lost() {
    let kicker = Kicker::default();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let runs = Arc::new(AtomicUsize::new(0));
    let work = {
        let runs = Arc::clone(&runs);
        move |_: &Path| {
            if runs.fetch_add(1, Ordering::SeqCst) == 0 {
                started_tx.send(()).unwrap();
                release_rx.lock().unwrap().recv().unwrap();
            }
        }
    };
    let root = PathBuf::from("/r");
    kicker.kick(root.clone(), work);
    started_rx.recv().unwrap();
    // The worker is mid-scan: this kick must make it scan again.
    kicker.kick(root.clone(), |_| unreachable!("a second thread"));
    release_tx.send(()).unwrap();
    wait_until("the second scan", || runs.load(Ordering::SeqCst) == 2);
    wait_until("the worker to stop", || !kicker.0.lock().unwrap().running);
    // And with it stopped, a kick starts a new worker.
    kicker.kick(root, {
        let runs = Arc::clone(&runs);
        move |_| {
            runs.fetch_add(1, Ordering::SeqCst);
        }
    });
    wait_until("the third scan", || runs.load(Ordering::SeqCst) == 3);
}

#[test]
fn a_take_queued_while_the_worker_finishes_its_last_scan_is_drained() {
    let rig = Rig::new();
    let first = rig.recording("dev", VideoState::Segments);
    let late = std::cell::RefCell::new(None);
    let queued = || {
        // Another process's take ends here: its worker finds the host lock taken and goes away.
        assert!(host_lock(rig.store.root()).unwrap().is_none());
        late.borrow_mut().get_or_insert_with(|| rig.recording("other", VideoState::Segments));
    };
    assert_eq!(drain_with(&rig.store, &rig.env, &queued).unwrap(), 2);
    assert_eq!(rig.manifest("dev", &first).video.unwrap().state, VideoState::Webm);
    let late = late.into_inner().unwrap();
    assert_eq!(rig.manifest("other", &late).video.unwrap().state, VideoState::Webm);
}

#[test]
fn a_lock_just_released_is_retaken_once_a_forked_child_copy_of_it_is_gone() {
    // A child between `fork` and `exec` holds a copy of the lock's descriptor: the lock stays
    // taken after its owner closed it, until the child execs. Hold it here and let go shortly.
    let rig = Rig::new();
    let phantom = host_lock(rig.store.root()).unwrap().unwrap();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        drop(phantom);
    });
    assert!(retake_lock(rig.store.root(), || false).unwrap().is_some());
    releaser.join().unwrap();
}

/// #3413: another process really holds the lock and a shutdown has begun: the retake gives up
/// at once, not after `RETAKE_WAIT` (the shutdown waits less than that).
#[test]
fn a_retake_of_a_lock_another_process_holds_ends_at_the_stop_flag() {
    let rig = Rig::new();
    let _holder = host_lock(rig.store.root()).unwrap().unwrap();
    let start = Instant::now();
    assert!(retake_lock(rig.store.root(), || true).unwrap().is_none());
    assert!(start.elapsed() < RETAKE_WAIT / 2, "waited {:?}", start.elapsed());
}

/// A recording with `n` 10 ms buffers of audio at `rate` from 1 s, its manifest's audio as a
/// crash's recovery leaves it (no rate).
fn with_audio(rig: &Rig, rate: u32, n: u64) -> (String, PathBuf) {
    use sim_recording::recording::audio::Writer;
    let id = rig.recording("dev", VideoState::Segments);
    let dir = rig.store.dir("dev", &id).unwrap();
    let origin = rig.manifest("dev", &id).clock.origin_mono_ns;
    let frames = (rate / 100) as usize;
    let mut w = Writer::create(&dir, origin, rate).unwrap();
    for i in 0..n {
        // Two seconds apart from the second on, so each buffer is a segment of its own.
        let t = origin + 1_000_000_000 + i * 2_000_000_000;
        w.push(t, rate, &vec![50; frames * 2], false).unwrap();
    }
    w.finish().unwrap();
    rig.store
        .update("dev", &id, |m| m.audio = Some(Audio { state: VideoState::Segments, codec: "pcm".into(), ..Audio::default() }))
        .unwrap();
    (id, dir)
}

/// Review of #1057: a recovered manifest has no rate; the index lines carry it, so a 44.1 kHz
/// take is read at 44.1 kHz, not 48.
#[test]
fn the_rate_comes_from_the_index_not_the_manifest() {
    let rig = Rig::new();
    let (id, _) = with_audio(&rig, 44_100, 1);
    assert_eq!(run_job(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Committed);
    let starts: Vec<_> = rig.log().into_iter().filter(|l| l.starts_with("start")).collect();
    assert!(starts[1].contains("-f s16le -ar 44100 -ac 2 -i "), "{starts:?}");
}

/// Review of #1057: a lost segment is a gap (silence in the WebM, a warning), not a failed video.
#[test]
fn a_missing_audio_segment_is_a_gap_and_the_video_still_commits() {
    let rig = Rig::new();
    let (id, dir) = with_audio(&rig, 48_000, 2);
    fs::remove_file(dir.join("audio").join(sim_recording::recording::audio::segment_file(0))).unwrap();
    assert_eq!(run_job(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Committed);
    let m = rig.manifest("dev", &id);
    assert_eq!(m.audio.map(|a| a.state), Some(VideoState::Webm));
    assert!(m.warnings.contains(&"audio_gaps:segments_missing:0".to_owned()), "{:?}", m.warnings);
    assert!(!dir.join("audio").exists());
}

/// Re-review of #1057: audio that can't be read for a reason that may pass (here a directory
/// where the index, or a segment, should be: an I/O error, not a missing file) never fails the
/// video, and is kept, `audio/` and the manifest's entry both, for a later transcode.
#[test]
fn audio_that_cannot_be_read_is_kept_and_the_video_commits() {
    for (what, warning) in [("index", "audio_kept:audio/index.jsonl:"), ("segment", "audio_kept:audio: seg-000000.pcm:")] {
        let rig = Rig::new();
        let (id, dir) = with_audio(&rig, 48_000, 1);
        let path = match what {
            "index" => dir.join(sim_recording::recording::audio::INDEX),
            _ => dir.join("audio").join(sim_recording::recording::audio::segment_file(0)),
        };
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(run_job(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Committed, "{what}");
        let m = rig.manifest("dev", &id);
        assert_eq!(m.video.unwrap().state, VideoState::Webm, "{what}");
        assert_eq!(m.audio.map(|a| a.state), Some(VideoState::Segments), "{what}: the entry stays");
        assert!(m.warnings.iter().any(|w| w.starts_with(warning)), "{what}: {:?}", m.warnings);
        assert!(dir.join("audio").is_dir(), "{what}: audio/ stays");
        let starts: Vec<_> = rig.log().into_iter().filter(|l| l.starts_with("start")).collect();
        assert!(starts.iter().all(|l| !l.contains("audio.pcm") && l.contains("-an")), "{what}: {starts:?}");
    }
}

/// Review of #1057: audio with nothing in it never fails the video: the WebM commits without it,
/// `audio/` goes and the manifest no longer claims live audio.
#[test]
fn gone_or_empty_audio_is_dropped_and_the_video_commits() {
    // Every segment lost: nothing to mux, said once.
    let rig = Rig::new();
    let (id, dir) = with_audio(&rig, 48_000, 1);
    fs::remove_file(dir.join("audio").join(sim_recording::recording::audio::segment_file(0))).unwrap();
    assert_eq!(run_job(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Committed);
    let m = rig.manifest("dev", &id);
    assert_eq!(m.audio, None);
    assert_eq!(m.warnings, vec!["audio_dropped:segments_missing:0".to_owned()]);

    // An empty index: no warning, and the same consistent end.
    let rig = Rig::new();
    let (id, dir) = with_audio(&rig, 48_000, 0);
    assert!(dir.join("audio").is_dir());
    assert_eq!(run_job(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Committed);
    let m = rig.manifest("dev", &id);
    assert_eq!(m.audio, None);
    assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    assert!(!dir.join("audio").exists());
}

/// A take whose audio was kept (#1904): the index is unreadable while the job runs, then repaired.
/// Returns the id, its directory and the repair.
fn kept_take(rig: &Rig) -> (String, PathBuf, impl FnOnce()) {
    let (id, dir) = with_audio(rig, 48_000, 1);
    let index = dir.join(sim_recording::recording::audio::INDEX);
    let saved = fs::read(&index).unwrap();
    fs::remove_file(&index).unwrap();
    fs::create_dir(&index).unwrap();
    assert_eq!(run_job(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Committed);
    assert!(is_audio_pending(&rig.manifest("dev", &id)));
    let repair = move || {
        fs::remove_dir(&index).unwrap();
        fs::write(&index, saved).unwrap();
    };
    (id, dir, repair)
}

/// #1904: the next pass re-muxes kept audio into the WebM without re-encoding video, removes
/// `audio/` only then, clears the warning, and does not mux twice.
#[test]
fn kept_audio_is_muxed_on_retry_and_never_twice() {
    let rig = Rig::new();
    let (id, dir, repair) = kept_take(&rig);
    repair();
    assert!(has_work(&rig.store).unwrap());
    assert_eq!(drain(&rig.store, &rig.env).unwrap(), 1);
    let m = rig.manifest("dev", &id);
    assert_eq!(m.audio.map(|a| a.state), Some(VideoState::Webm));
    assert!(!m.warnings.iter().any(|w| w.starts_with("audio_kept:")), "{:?}", m.warnings);
    assert!(!dir.join("audio").exists());
    let starts: Vec<_> = rig.log().into_iter().filter(|l| l.starts_with("start")).collect();
    let retry = starts.last().unwrap();
    assert!(retry.contains("-c:v copy") && retry.contains("-f s16le -ar 48000 -ac 2 -i ") && !retry.contains("libvpx"), "{retry}");
    assert!(dir.join(WEBM).is_file());
    // Nothing left to do: a second pass runs no ffmpeg.
    let calls = starts.len();
    assert!(!has_work(&rig.store).unwrap());
    assert_eq!(drain(&rig.store, &rig.env).unwrap(), 0);
    assert_eq!(retry_audio(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Failed("not pending".into()));
    assert_eq!(rig.log().iter().filter(|l| l.starts_with("start")).count(), calls);
}

/// #1904: a retry that fails keeps `audio/`, the WebM and the warning, records why, and stops
/// after `MAX_AUDIO_RETRIES` attempts.
#[test]
fn a_failing_retry_keeps_the_audio_and_is_bounded() {
    let rig = Rig::new();
    let (id, dir, repair) = kept_take(&rig);
    // Still unreadable: the retry is kept again, nothing runs.
    assert_eq!(drain(&rig.store, &rig.env).unwrap(), 1);
    let m = rig.manifest("dev", &id);
    assert!(m.warnings.iter().any(|w| w.starts_with("audio_retry_failed:audio_kept:audio/index.jsonl")), "{:?}", m.warnings);
    assert!(dir.join("audio").is_dir() && is_audio_pending(&m));
    repair();
    // ffmpeg fails: the same.
    // An earlier retry was cut off after it put its WebM in place: the manifest is made to say so (#6298).
    fs::OpenOptions::new().append(true).open(dir.join(WEBM)).unwrap().write_all(b"more").unwrap();
    let webm = fs::read(dir.join(WEBM)).unwrap();
    rig.flag("fail");
    assert!(matches!(retry_audio(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Failed(_)));
    let m = rig.manifest("dev", &id);
    assert_eq!(m.video.as_ref().unwrap().bytes, webm.len() as u64);
    assert_eq!(m.audio.map(|a| a.state), Some(VideoState::Segments));
    assert!(m.warnings.iter().any(|w| w.starts_with("audio_kept:")));
    assert!(dir.join("audio").is_dir());
    assert_eq!(fs::read(dir.join(WEBM)).unwrap(), webm, "the WebM is untouched");
    assert!(!dir.join(PART).exists());
    // The third failure ends the retries.
    assert!(matches!(retry_audio(&rig.store, &rig.env, "dev", &id).unwrap(), Outcome::Failed(_)));
    let m = rig.manifest("dev", &id);
    assert_eq!(m.warnings.iter().filter(|w| w.starts_with("audio_retry_failed:")).count(), MAX_AUDIO_RETRIES);
    assert!(!is_audio_pending(&m) && !has_work(&rig.store).unwrap());
    assert!(dir.join("audio").is_dir(), "kept for a person");
}

/// #6298: a retry cut off after its rename left a WebM the manifest doesn't describe. The recording still
/// ends complete when ffmpeg is gone by then, and when the next retry finds no sound to put in.
#[test]
fn a_retry_cut_off_after_its_rename_is_made_up_for() {
    for no_ffmpeg in [true, false] {
        let rig = Rig::new();
        let (id, dir, repair) = kept_take(&rig);
        repair();
        let bytes = || rig.manifest("dev", &id).video.unwrap().bytes;
        let was = bytes();
        fs::write(dir.join(WEBM), b"the new webm, with the sound in it").unwrap();
        rig.store.settle("dev", &id).unwrap();
        assert!(!rig.store.files("dev", &id).unwrap().complete);
        if no_ffmpeg {
            assert_eq!(mark_unavailable(&rig.store, "no ffmpeg").unwrap(), 0);
        } else {
            fs::remove_file(dir.join("audio").join(sim_recording::recording::audio::segment_file(0))).unwrap();
            assert_eq!(drain(&rig.store, &rig.env).unwrap(), 1);
            assert_eq!(rig.manifest("dev", &id).audio, None);
        }
        assert!(bytes() != was && bytes() == fs::metadata(dir.join(WEBM)).unwrap().len());
        assert!(rig.store.files("dev", &id).unwrap().complete, "no ffmpeg: {no_ffmpeg}");
    }
}

/// #6298: a client that takes a hold while ffmpeg runs keeps the segments and the sound past the commit, until
/// it releases it; and what a hold that ran out left goes with the next worker, which has nothing else to do.
#[test]
fn a_hold_taken_during_a_transcode_keeps_what_it_replaces() {
    for released in [true, false] {
        let rig = Rig::new();
        let (id, dir) = with_audio(&rig, 48_000, 1);
        rig.flag("gate");
        let hold = std::thread::scope(|scope| {
            let worker = scope.spawn(|| drain(&rig.store, &rig.env).unwrap());
            wait_until("ffmpeg", || fs::exists(format!("{}.waiting", rig.script.display())).unwrap());
            let hold = rig.store.hold("dev", &id, Some(if released { 3600 } else { 5 }), None).unwrap();
            fs::write(format!("{}.go", rig.script.display()), b"").unwrap();
            assert_eq!(worker.join().unwrap(), 1);
            hold
        });
        let left = || (dir.join("video/seg-000000.m4s").is_file(), dir.join("audio/seg-000000.pcm").is_file());
        assert_eq!(rig.manifest("dev", &id).video.unwrap().state, VideoState::Webm);
        if released {
            assert_eq!(left(), (true, true));
            assert!(rig.store.files("dev", &id).unwrap().complete);
            assert!(rig.store.release("dev", &id, &hold.id).unwrap());
        } else {
            wait_until("the hold's end", || rig.store.holds("dev", &id).unwrap().active.is_empty());
            assert!(!has_work(&rig.store).unwrap());
            assert_eq!(drain(&rig.store, &rig.env).unwrap(), 0);
        }
        assert_eq!(left(), (false, false));
        assert!(dir.join(WEBM).is_file() && rig.store.files("dev", &id).unwrap().complete);
    }
}

/// #6298: a retry that gets the sound in leaves `audio/` to whoever holds the recording. A host without ffmpeg
/// clears up after a crash too.
#[test]
fn a_retry_under_a_hold_keeps_the_audio_and_a_host_without_ffmpeg_sweeps() {
    let rig = Rig::new();
    let (id, dir, repair) = kept_take(&rig);
    repair();
    let hold = rig.store.hold("dev", &id, None, None).unwrap();
    assert_eq!(drain(&rig.store, &rig.env).unwrap(), 1);
    assert_eq!(rig.manifest("dev", &id).audio.map(|a| a.state), Some(VideoState::Webm));
    assert!(dir.join("audio/seg-000000.pcm").is_file());
    rig.store.release("dev", &id, &hold.id).unwrap();
    assert!(!dir.join("audio").exists());

    // What a crash between the commit and the removal leaves.
    fs::create_dir(dir.join("video")).unwrap();
    assert!(rig.store.needs_sweep().unwrap());
    assert_eq!(mark_unavailable(&rig.store, "no ffmpeg").unwrap(), 0);
    assert!(!dir.join("video").exists());
}

#[test]
fn drain_jobs_runs_the_given_job_once_per_pending_recording_and_skips_a_live_owner() {
    let rig = Rig::new();
    let first = rig.recording("dev", VideoState::Segments);
    let owned = rig.recording("owned", VideoState::Segments);
    let _live = crate::hold_live_for_test(&rig.store.dir("owned", &owned).unwrap()).unwrap();
    let ran = Mutex::new(Vec::new());
    let job = |device: &str, id: &str, audio: bool| {
        ran.lock().unwrap().push((device.to_owned(), id.to_owned(), audio));
        rig.store
            .update(device, id, |m| {
                if let Some(v) = m.video.as_mut() {
                    v.state = VideoState::Webm;
                }
            })
            .map_err(|e| e.to_string())
    };
    assert_eq!(drain_jobs(&rig.store, &rig.env, &|| {}, &job).unwrap(), 1);
    assert_eq!(*ran.lock().unwrap(), vec![("dev".to_owned(), first, false)]);
}

/// #6298: a recording's video is offered once, as what it stays: the WebM a job commits, or the segments
/// when there will be none. The sound the WebM took in is said to be there now.
#[test]
fn a_worker_seals_the_video_in_its_final_form() {
    use sim_recording::recording::files::Promise;
    let listed = |rig: &Rig, id: &str| {
        let listing = rig.store.files("dev", id).unwrap();
        let sealed = |f: &&sim_recording::recording::files::Listed| matches!(f.promise, Promise::Sealed { .. });
        let paths: Vec<String> = listing.files.iter().filter(sealed).map(|f| f.path.clone()).collect();
        (listing, paths)
    };
    let segments = ["video/index.jsonl", "video/init.mp4", "video/seg-000000.m4s", "video/seg-000001.m4s", "video/seg-000002.m4s"];

    let rig = Rig::new();
    let (id, _) = with_audio(&rig, 48_000, 1);
    rig.store.settle("dev", &id).unwrap();
    assert_eq!(listed(&rig, &id).1, ["audio/index.jsonl", "audio/seg-000000.pcm"]);
    assert_eq!(drain(&rig.store, &rig.env).unwrap(), 1);
    let (listing, paths) = listed(&rig, &id);
    assert!(listing.complete);
    assert_eq!(paths, [WEBM, "manifest.json"]);
    let gone: Vec<_> = listing.superseded.iter().map(|s| (s.path.as_str(), s.by.as_deref())).collect();
    assert_eq!(gone, [("audio/", Some(WEBM))]);

    // Sound that couldn't be read holds nothing back, whether or not a worker ever tries again: the video is
    // sealed as it is and the manifest says why. A retry that gets the sound in makes another file.
    let rig = Rig::new();
    let (id, _, repair) = kept_take(&rig);
    assert_eq!(mark_unavailable(&rig.store, "no ffmpeg").unwrap(), 0);
    rig.store.settle("dev", &id).unwrap();
    let version = |l: &sim_recording::recording::files::Listing| l.files.iter().find(|f| f.path == WEBM).unwrap().version;
    let (without, paths) = listed(&rig, &id);
    assert!(without.complete && paths.contains(&WEBM.to_owned()), "{without:#?}");
    assert!(rig.manifest("dev", &id).warnings.iter().any(|w| w.starts_with("audio_kept:")));
    repair();
    assert_eq!(drain(&rig.store, &rig.env).unwrap(), 1);
    let (with, paths) = listed(&rig, &id);
    assert_eq!(paths, [WEBM, "manifest.json"]);
    assert!(with.complete && version(&with) > version(&without), "{with:#?}");

    for no_ffmpeg in [false, true] {
        let rig = Rig::new();
        let id = rig.recording("dev", VideoState::Segments);
        // Each as one whole box: a segment cut short isn't offered.
        for path in &segments[1..] {
            let kind = if path.ends_with(".m4s") { "mdat" } else { "moov" };
            fs::write(rig.store.dir("dev", &id).unwrap().join(path), format!("\0\0\0\x08{kind}")).unwrap();
        }
        if no_ffmpeg {
            assert_eq!(mark_unavailable(&rig.store, "no ffmpeg").unwrap(), 1);
        } else {
            rig.flag("fail");
            assert_eq!(drain(&rig.store, &rig.env).unwrap(), 1);
        }
        let (listing, mut paths) = listed(&rig, &id);
        assert!(listing.complete, "{listing:#?}");
        assert_eq!(paths.pop().as_deref(), Some("manifest.json"));
        assert_eq!(paths, segments);
    }
}

/// Every waiting recording, as a worker thread of a server marks them.
fn mark_unavailable(store: &RecordingStore, why: &str) -> io::Result<usize> {
    super::mark_unavailable(store, &|_| true, why)
}

fn all(_: &Manifest) -> bool {
    true
}

fn is_off(rig: &Rig, id: &str) -> bool {
    rig.manifest("dev", id).transcode_off
}

/// #6298: an ffmpeg that is there and doesn't answer (a busy host) is no reason to give the queue up.
#[test]
fn a_probe_that_times_out_leaves_the_queue_waiting() {
    let rig = Rig::new();
    let id = rig.recording("dev", VideoState::Segments);
    let hung = rig.store.root().parent().unwrap().join("hung");
    sim_android::testing::write_script(&hung, "exec sleep 30\n");
    let look = || {
        let found = Some((hung.clone(), ffmpeg::Origin::Path));
        Env::of(&ffmpeg::status_with(found, |p, o| ffmpeg::probe_within(p, o, Duration::from_millis(100))))
    };
    let why = drain_on(&rig.store, &all, &look, &|| panic!("nothing to look for again")).unwrap_err();
    assert!(why.contains("didn't answer within"), "{why}");
    assert!(is_pending(&rig.manifest("dev", &id)) && rig.manifest("dev", &id).warnings.is_empty());

    // Nor when only the second look finds it so.
    let looks = std::cell::Cell::new(0);
    let look = || {
        looks.set(looks.get() + 1);
        Err(NoEnv { why: "no".into(), unanswered: looks.get() == 2 })
    };
    drain_on(&rig.store, &all, &look, &|| true).unwrap_err();
    assert_eq!((looks.get(), is_off(&rig, &id)), (2, false));
}

#[test]
fn a_worker_started_for_one_recording_leaves_the_others_waiting() {
    let rig = Rig::new();
    let (ours, other) = (rig.recording("dev", VideoState::Segments), rig.recording("dev", VideoState::Segments));
    let none = || Err(NoEnv { why: "no ffmpeg".into(), unanswered: false });
    // One started for none, and one that a shutdown cuts off, mark nothing.
    drain_on(&rig.store, &|_| false, &none, &|| panic!("none of its own waits")).unwrap_err();
    drain_on(&rig.store, &all, &none, &|| false).unwrap_err();
    assert!(!is_off(&rig, &ours) && !is_off(&rig, &other));
    drain_on(&rig.store, &|m| m.id == ours, &none, &|| true).unwrap_err();
    assert!(is_off(&rig, &ours) && !is_off(&rig, &other));
}

/// An upgrade takes the old ffmpeg away for a moment.
#[test]
fn an_ffmpeg_that_is_back_at_the_second_look_transcodes() {
    let mut rig = Rig::new();
    let id = rig.recording("dev", VideoState::Segments);
    let back = std::cell::RefCell::new(Some(std::mem::replace(&mut rig.env, Rig::new().env)));
    let looks = std::cell::Cell::new(0);
    let look = || {
        looks.set(looks.get() + 1);
        if looks.get() == 1 { Err(NoEnv { why: "no".into(), unanswered: false }) } else { Ok(back.take().unwrap()) }
    };
    assert_eq!(drain_on(&rig.store, &all, &look, &|| true).unwrap(), 1);
    assert_eq!(rig.manifest("dev", &id).video.unwrap().state, VideoState::Webm);
}
