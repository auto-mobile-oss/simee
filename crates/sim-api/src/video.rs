//! A device's live H.264 for a viewer in this process (#1175): the MCP server's `/stream.avcc`
//! subscribes here and frames what arrives for a browser (`sim_recording::avcc_stream`).
//!
//! A [`Feed`] is a subscription to the device's shared encoder (`sim_encode::hub`): it joins the
//! encoder a stream or a recording already runs, whatever its fps and size, or opens one at the
//! defaults. Its queue is short ([`VIEWER_QUEUE`]): a viewer that reads slowly loses units, and
//! the hub asks for an IDR and holds the rest back until it, so the viewer catches up at once
//! instead of falling further behind. Joining asks for an IDR, so the first unit is one.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use sim_core::device::DeviceState;
use sim_encode::EncoderConfig;
use sim_encode::hub::{Hubs, RecvError, SubscriberConfig, Subscription, Want};
pub use sim_encode::stream::AccessUnit;

use crate::methods::Session;
use crate::stream::{HostMedia, Media, Target, hub_opener};

/// Units a viewer's queue holds before the hub drops them for it: about a quarter second at
/// 30 fps. A browser that keeps up never fills it; one that can't is better off skipping to the
/// next IDR than watching a picture that falls further behind.
pub const VIEWER_QUEUE: usize = 8;

/// What [`Feed::next`] has.
#[derive(Debug)]
pub enum Next {
    /// An access unit: Annex B, an IDR with its SPS and PPS in front.
    Unit(Arc<AccessUnit>),
    /// Nothing within the wait.
    Idle,
    /// The encoder stopped (the device shut down, the source failed): why.
    Ended(String),
}

/// One viewer's subscription to a device's encoder.
pub struct Feed {
    sub: Subscription,
    device: String,
    dropped: u64,
}

impl Feed {
    /// The device's UDID (an AVD's serial on Android).
    pub fn device(&self) -> &str {
        &self.device
    }

    /// The next unit, waiting at most `wait`.
    pub fn next(&mut self, wait: Duration) -> Next {
        match self.sub.recv_timeout(wait) {
            Ok(unit) => Next::Unit(unit),
            Err(RecvError::Timeout) => Next::Idle,
            Err(RecvError::Ended(why)) => Next::Ended(why),
        }
    }

    /// Whether the hub dropped units for this viewer since the last time it was asked.
    pub fn lost(&mut self) -> bool {
        let now = self.sub.dropped();
        let lost = now > self.dropped;
        self.dropped = now;
        lost
    }

    /// Asks the encoder for an IDR.
    pub fn request_keyframe(&self) {
        self.sub.request_keyframe();
    }
}

/// A feed of `device` (a name, UDID or `booted`), which must be booted, from the host's encoder.
pub fn subscribe(session: &mut Session, device: &str) -> Result<Feed, String> {
    crate::table::register_table();
    let target = crate::stream::lookup(session, &json!({"device": device}), false)?;
    subscribe_on(&Hubs::process(), Arc::new(HostMedia), target)
}

fn subscribe_on(hubs: &Hubs, media: Arc<dyn Media>, target: Target) -> Result<Feed, String> {
    media.available()?;
    if target.state != DeviceState::Booted {
        return Err(format!("{} is not booted, so it has no picture to stream", target.name));
    }
    let config = EncoderConfig::default();
    let subscriber = SubscriberConfig { keyframe_interval: config.keyframe_interval, bitrate_floor: 0, queue: VIEWER_QUEUE };
    let device = target.udid.clone();
    let open = hub_opener(media, target, config);
    // Any fps and size: a viewer takes the encoder that runs rather than starting a second.
    let sub = hubs.subscribe(&device, &Want::default(), subscriber, open).map_err(|e| e.to_string())?;
    let sub = sub.map_err(|unshared| unshared.reason)?;
    // A late joiner is held until an IDR it asked for; a new hub's first unit is one.
    Ok(Feed { sub, device, dropped: 0 })
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Instant;

    use sim_core::platform::Platform;
    use sim_encode::pacing::Pacing;
    use sim_encode::stream::{Controls, Flow};

    use super::*;

    /// A unit every 5 ms, every tenth an IDR.
    struct Ticks;

    impl Media for Ticks {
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
            let start = Instant::now();
            let mut n = 0u64;
            while !controls.stopped() {
                let keyframe = n.is_multiple_of(10);
                let unit = AccessUnit {
                    data: vec![0, 0, 0, 1, if keyframe { 0x65 } else { 0x41 }, n as u8],
                    pts: start.elapsed(),
                    keyframe,
                    heartbeat: false,
                    encode_time: Duration::ZERO,
                };
                if sink(unit).map_err(|e| e.to_string())? == Flow::Stop {
                    break;
                }
                n += 1;
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        }
    }

    struct Missing;

    impl Media for Missing {
        fn available(&self) -> Result<(), String> {
            Err("unsupported: no encoder here".into())
        }

        fn run(
            &self,
            _: &Target,
            _: &EncoderConfig,
            _: Pacing,
            _: &Controls,
            _: &mut dyn FnMut(AccessUnit) -> sim_encode::Result<Flow>,
        ) -> Result<(), String> {
            unreachable!("never opened")
        }
    }

    fn target(state: DeviceState) -> Target {
        Target {
            platform: Platform::Android,
            udid: "emulator-5554".into(),
            name: "Pixel".into(),
            state,
            avd_dir: None,
            screen: None,
            set: None,
            external: false,
        }
    }

    fn first_unit(feed: &mut Feed) -> Arc<AccessUnit> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match feed.next(Duration::from_millis(50)) {
                Next::Unit(u) => return u,
                Next::Idle => assert!(Instant::now() < deadline, "no unit"),
                Next::Ended(why) => panic!("ended: {why}"),
            }
        }
    }

    #[test]
    fn every_viewer_starts_at_an_idr_even_one_joining_a_running_encoder() {
        let hubs = Hubs::new();
        let mut first = subscribe_on(&hubs, Arc::new(Ticks), target(DeviceState::Booted)).expect("first");
        assert!(first_unit(&mut first).keyframe);
        // Let the encoder run into deltas, then join it.
        while !matches!(first.next(Duration::from_secs(1)), Next::Unit(u) if !u.keyframe) {}
        let mut late = subscribe_on(&hubs, Arc::new(Missing), target(DeviceState::Booted));
        assert!(late.is_err(), "the host check comes first");
        late = subscribe_on(&hubs, Arc::new(Ticks), target(DeviceState::Booted));
        let mut late = late.expect("late");
        assert_eq!(late.device(), "emulator-5554");
        assert!(first_unit(&mut late).keyframe, "a late viewer's first unit is an IDR");
    }

    #[test]
    fn a_device_that_is_not_booted_or_a_host_with_no_encoder_is_refused() {
        let hubs = Hubs::new();
        let down = subscribe_on(&hubs, Arc::new(Ticks), target(DeviceState::Shutdown)).err().expect("refused");
        assert!(down.contains("not booted"), "{down}");
        let none = subscribe_on(&hubs, Arc::new(Missing), target(DeviceState::Booted)).err().expect("refused");
        assert!(none.contains("no encoder"), "{none}");
    }
}
