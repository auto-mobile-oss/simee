//! The service discovery response: who the head unit is and which channels it offers the phone.
//! Field numbers follow the published `.proto` descriptions (docs/research/car-head-unit-protocol.md).

use crate::proto::Writer;

/// Channel ids: the assignment the published head units use. The phone is told them in the
/// response, so they are the head unit's choice; these are the usual ones.
pub mod channel {
    pub const INPUT: u8 = 1;
    pub const SENSOR: u8 = 2;
    pub const VIDEO: u8 = 3;
    pub const MEDIA_AUDIO: u8 = 4;
    pub const SPEECH_AUDIO: u8 = 5;
    pub const SYSTEM_AUDIO: u8 = 6;
}

/// `SensorType`'s values a head unit reports.
pub mod sensor {
    pub const LOCATION: u32 = 1;
    pub const NIGHT_DATA: u32 = 10;
    pub const DRIVING_STATUS: u32 = 13;
}

/// `VideoResolution`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    P480 = 1,
    P720 = 2,
    P1080 = 3,
}

impl Resolution {
    /// The size in pixels the phone renders at.
    pub fn size(self) -> (u32, u32) {
        match self {
            Self::P480 => (800, 480),
            Self::P720 => (1280, 720),
            Self::P1080 => (1920, 1080),
        }
    }
}

/// `VideoFPS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fps {
    F30 = 1,
    F60 = 2,
}

/// `AudioType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioType {
    Speech = 1,
    System = 2,
    Media = 3,
    Alarm = 4,
}

/// What the head unit says about itself (the phone shows some of it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub head_unit_name: String,
    pub car_model: String,
    pub car_year: String,
    pub car_serial: String,
    pub left_hand_drive: bool,
    pub manufacturer: String,
    pub model: String,
    pub sw_build: String,
    pub sw_version: String,
    pub hide_clock: bool,
}

impl Identity {
    /// simee's own: named for what it is, so a phone's list of head units says so.
    pub fn simee() -> Self {
        Self {
            head_unit_name: "simee".into(),
            car_model: "simee".into(),
            car_year: "2026".into(),
            car_serial: "0".into(),
            left_hand_drive: true,
            manufacturer: "simee".into(),
            model: "head unit".into(),
            sw_build: env!("CARGO_PKG_VERSION").into(),
            sw_version: env!("CARGO_PKG_VERSION").into(),
            hide_clock: false,
        }
    }
}

/// One channel the head unit offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Service {
    /// The sensors it will report (`sensor::*`).
    Sensor { types: Vec<u32> },
    /// A video sink: H.264 for the car pane.
    Video { resolution: Resolution, fps: Fps, dpi: u32 },
    /// Touch input at the pane's size, and the keys it sends.
    Input { keycodes: Vec<u32>, touch: (u32, u32) },
    /// An audio sink: PCM at this rate, depth and channel count.
    Audio { kind: AudioType, sample_rate: u32, bit_depth: u32, channels: u32 },
}

impl Service {
    fn descriptor(&self, id: u8) -> Writer {
        let mut d = Writer::new();
        d.uint(1, u64::from(id));
        match self {
            Self::Sensor { types } => {
                let mut s = Writer::new();
                for t in types {
                    let mut one = Writer::new();
                    one.uint(1, u64::from(*t));
                    s.message(1, &one);
                }
                d.message(2, &s);
            }
            Self::Video { resolution, fps, dpi } => {
                let mut v = Writer::new();
                v.uint(1, *resolution as u64).uint(2, *fps as u64).uint(3, 0).uint(4, 0).uint(5, u64::from(*dpi));
                let mut av = Writer::new();
                av.uint(1, 3).message(4, &v).boolean(5, true);
                d.message(3, &av);
            }
            Self::Input { keycodes, touch } => {
                let mut i = Writer::new();
                for k in keycodes {
                    i.uint(1, u64::from(*k));
                }
                let mut t = Writer::new();
                t.uint(1, u64::from(touch.0)).uint(2, u64::from(touch.1));
                i.message(2, &t);
                d.message(4, &i);
            }
            Self::Audio { kind, sample_rate, bit_depth, channels } => {
                let mut a = Writer::new();
                a.uint(1, u64::from(*sample_rate)).uint(2, u64::from(*bit_depth)).uint(3, u64::from(*channels));
                let mut av = Writer::new();
                av.uint(1, 1).uint(2, *kind as u64).message(3, &a);
                d.message(3, &av);
            }
        }
        d
    }
}

/// The identity and the channels, as the phone's service discovery request is answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceDiscovery {
    pub identity: Identity,
    pub services: Vec<(u8, Service)>,
}

impl ServiceDiscovery {
    /// The channels `car_start` needs once the later slices land: driving status and night mode,
    /// 720p video at 30 fps, touch at the same size. Nothing here is a promise that those channels
    /// carry data yet: this slice answers discovery and the channel-open requests only.
    pub fn standard(identity: Identity) -> Self {
        let (w, h) = Resolution::P720.size();
        Self {
            identity,
            services: vec![
                (channel::SENSOR, Service::Sensor { types: vec![sensor::DRIVING_STATUS, sensor::NIGHT_DATA] }),
                (channel::VIDEO, Service::Video { resolution: Resolution::P720, fps: Fps::F30, dpi: 140 }),
                (channel::INPUT, Service::Input { keycodes: vec![], touch: (w, h) }),
            ],
        }
    }

    /// Whether `channel` is one this head unit offers.
    pub fn offers(&self, channel: u8) -> bool {
        self.services.iter().any(|(id, _)| *id == channel)
    }

    /// The `ServiceDiscoveryResponse` message's bytes.
    pub fn encode(&self) -> Vec<u8> {
        let i = &self.identity;
        let mut w = Writer::new();
        for (id, service) in &self.services {
            w.message(1, &service.descriptor(*id));
        }
        w.string(2, &i.head_unit_name)
            .string(3, &i.car_model)
            .string(4, &i.car_year)
            .string(5, &i.car_serial)
            .boolean(6, i.left_hand_drive)
            .string(7, &i.manufacturer)
            .string(8, &i.model)
            .string(9, &i.sw_build)
            .string(10, &i.sw_version)
            .boolean(11, false)
            .boolean(12, i.hide_clock);
        w.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{Reader, Value};

    fn fields(bytes: &[u8]) -> Vec<(u32, Value<'_>)> {
        Reader::new(bytes).collect::<Result<_, _>>().unwrap()
    }

    fn bytes<'a>(f: &[(u32, Value<'a>)], n: u32) -> Vec<&'a [u8]> {
        f.iter()
            .filter_map(|(k, v)| matches!(v, Value::Bytes(_)).then_some((k, v)).filter(|(k, _)| **k == n))
            .map(|(_, v)| match v {
                Value::Bytes(b) => *b,
                Value::Varint(_) => unreachable!(),
            })
            .collect()
    }

    #[test]
    fn the_response_names_the_head_unit_and_every_channel() {
        let encoded = ServiceDiscovery::standard(Identity::simee()).encode();
        let top = fields(&encoded);
        let channels = bytes(&top, 1);
        assert_eq!(channels.len(), 3);
        assert_eq!(bytes(&top, 2), [b"simee".as_slice()]);
        assert_eq!(bytes(&top, 7), [b"simee".as_slice()]);
        assert!(top.contains(&(6, Value::Varint(1))), "left-hand drive");
        let ids: Vec<_> = channels.iter().map(|c| crate::proto::find_uint(c, 1).unwrap().unwrap()).collect();
        assert_eq!(ids, [2, 3, 1]);
    }

    #[test]
    fn the_video_descriptor_nests_as_the_proto_says() {
        let d = Service::Video { resolution: Resolution::P720, fps: Fps::F30, dpi: 140 }.descriptor(3).finish();
        let d = fields(&d);
        assert_eq!(d[0], (1, Value::Varint(3)));
        let av = fields(bytes(&d, 3)[0]);
        assert_eq!(av[0], (1, Value::Varint(3)), "stream type video");
        let video = fields(bytes(&av, 4)[0]);
        assert_eq!(video[0], (1, Value::Varint(2)), "720p");
        assert_eq!(video[1], (2, Value::Varint(1)), "30 fps");
        assert_eq!(video[4], (5, Value::Varint(140)), "dpi");
    }

    #[test]
    fn sensor_input_and_audio_descriptors() {
        let s = Service::Sensor { types: vec![13, 10] }.descriptor(2).finish();
        let sensors = fields(bytes(&fields(&s), 2)[0]);
        assert_eq!(sensors.len(), 2);
        assert_eq!(crate::proto::find_uint(bytes(&sensors, 1)[0], 1).unwrap(), Some(13));
        let i = Service::Input { keycodes: vec![19, 20], touch: (1280, 720) }.descriptor(1).finish();
        let input = fields(bytes(&fields(&i), 4)[0]);
        assert_eq!(input[0], (1, Value::Varint(19)));
        let touch = fields(bytes(&input, 2)[0]);
        assert_eq!(touch, [(1, Value::Varint(1280)), (2, Value::Varint(720))]);
        let a = Service::Audio { kind: AudioType::Media, sample_rate: 48000, bit_depth: 16, channels: 2 }.descriptor(4).finish();
        let av = fields(bytes(&fields(&a), 3)[0]);
        assert_eq!(av[0], (1, Value::Varint(1)), "stream type audio");
        assert_eq!(av[1], (2, Value::Varint(3)), "media");
        assert_eq!(fields(bytes(&av, 3)[0])[0], (1, Value::Varint(48000)));
    }

    #[test]
    fn offers_the_channels_it_lists() {
        let d = ServiceDiscovery::standard(Identity::simee());
        assert!(d.offers(channel::VIDEO) && d.offers(channel::INPUT) && d.offers(channel::SENSOR));
        assert!(!d.offers(channel::MEDIA_AUDIO) && !d.offers(0));
    }

    #[test]
    fn resolutions_have_their_sizes() {
        assert_eq!(Resolution::P480.size(), (800, 480));
        assert_eq!(Resolution::P1080.size(), (1920, 1080));
    }
}
