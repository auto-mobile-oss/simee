//! Fakes for `simee-api`'s shutdown tests (unix: they need a child process's signals): this
//! process's streams on a WHIP session that appends its DELETE to a file another process reads.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sim_encode::EncoderConfig;
use sim_encode::pacing::Pacing;
use sim_encode::stream::{AccessUnit, Controls, Flow};
use sim_rtc::{InputSession, PublisherConfig, PublisherEvent, Sent};

use crate::{Connected, DeviceInput, GLOBAL, MakeInput, Media, Publication, Streams, SystemClock, Target, Whip};

/// An IDR (SPS `42e034`, PPS, slice).
const IDR: &[u8] = &[0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x34, 0x8c, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65, 0x88, 0x84];

/// One IDR, then nothing until the stream stops.
struct OneFrame;

impl Media for OneFrame {
    fn available(&self) -> Result<(), String> {
        Ok(())
    }

    fn run(
        &self,
        _: &Target,
        _: &EncoderConfig,
        _: Pacing,
        controls: &Controls,
        sink: &mut dyn FnMut(AccessUnit) -> sim_encode::Result<Flow>,
    ) -> Result<(), String> {
        let unit = AccessUnit { data: IDR.to_vec(), pts: Duration::ZERO, keyframe: true, heartbeat: false, encode_time: Duration::ZERO };
        if sink(unit).map_err(|e| e.to_string())? == Flow::Stop {
            return Ok(());
        }
        while !controls.stopped() {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

/// A WHIP session that appends its DELETE to a file another process reads, or, `wedged`, never
/// finishes it.
struct FilePublication {
    resource: String,
    log: PathBuf,
    wedged: bool,
}

impl Publication for FilePublication {
    fn send(&mut self, access_unit: &[u8], _: Duration) -> sim_rtc::Result<Sent> {
        Ok(Sent::Queued { packets: 1, keyframe: access_unit.get(4) == Some(&0x67) })
    }

    fn resource(&self) -> String {
        self.resource.clone()
    }

    fn level_note(&self) -> Option<String> {
        None
    }

    fn close(self: Box<Self>) -> sim_rtc::Result<()> {
        if self.wedged {
            loop {
                std::thread::park();
            }
        }
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.log).expect("log");
        writeln!(f, "DELETE {}", self.resource).expect("write");
        Ok(())
    }
}

struct FileWhip {
    log: PathBuf,
    wedged: bool,
}

impl Whip for FileWhip {
    fn connect(
        &self,
        config: PublisherConfig,
        _: Option<InputSession>,
        _: Box<dyn FnMut(PublisherEvent) + Send>,
    ) -> sim_rtc::Result<Connected> {
        let resource = format!("{}/session-0", config.endpoint);
        Ok(Connected::new(Box::new(FilePublication { resource, log: self.log.clone(), wedged: self.wedged })))
    }
}

struct NoInput;

impl DeviceInput for NoInput {
    fn call(&mut self, _: &str, _: &Value) -> Result<Value, String> {
        Ok(Value::Null)
    }
}

/// Makes this process's streams (the ones the server stops as it exits) run on fakes whose
/// DELETE goes to `log` (or never finishes, `wedged`), and starts one; its id.
pub fn start_global_fake_stream(log: &Path, wedged: bool) -> String {
    let make: MakeInput = Arc::new(|| Box::new(NoInput));
    let whip = Arc::new(FileWhip { log: log.to_owned(), wedged });
    let streams = Arc::new(Streams::new(Arc::new(SystemClock), Arc::new(OneFrame), whip, make));
    assert!(GLOBAL.set(streams.clone()).is_ok(), "this process's streams were already made");
    let target = |_: &Value, _: bool| {
        Ok(Target {
            platform: sim_core::platform::Platform::Ios,
            udid: "iphone".into(),
            name: "iphone".into(),
            state: sim_core::device::DeviceState::Booted,
            avd_dir: None,
            screen: Some((1179, 2556)),
            set: None,
        })
    };
    let started = streams.call("stream_start", &json!({"whip_url": "http://127.0.0.1:8889/sim/whip"}), &mut { target }).expect("start");
    started["stream_id"].as_str().expect("id").to_owned()
}
