//! The stock emulator's `EmulatorController` messages AndroidEnv calls: `getStatus`, `sendTouch`,
//! `sendKey`, `getScreenshot` and `setVmState`, and the dispatch from a method path to a
//! [`Controller`].
//!
//! Field numbers and enum values are from `emulator_controller.proto` (package
//! `android.emulation.control`, Apache-2.0) in the Android emulator's source. Messages follow
//! proto3: a field at its default is not written, an unknown field is skipped on decode, and a
//! malformed message decodes to `None`. The wiring to a machine is `apps/emu`'s.
use super::audio::SERVICE;
use super::proto::{Value, fields, put_bytes_field, put_varint_field};
use super::status;

/// A string field's value; None when it is not UTF-8.
fn text(b: &[u8]) -> Option<String> {
    String::from_utf8(b.to_vec()).ok()
}

fn put_str(out: &mut Vec<u8>, field: u32, s: &str) {
    if !s.is_empty() {
        put_bytes_field(out, field, s.as_bytes());
    }
}

fn put_uint(out: &mut Vec<u8>, field: u32, v: u64) {
    if v != 0 {
        put_varint_field(out, field, v);
    }
}

/// An `int32`: negative values are sign-extended to ten bytes.
fn put_int(out: &mut Vec<u8>, field: u32, v: i32) {
    put_uint(out, field, i64::from(v) as u64);
}

fn put_msg(out: &mut Vec<u8>, field: u32, body: &[u8]) {
    put_bytes_field(out, field, body);
}

/// `VmConfiguration`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VmConfiguration {
    /// `VmHypervisorType`: 0 unknown, 1 none, 2 KVM, 3 HAXM, 4 HVF, 5 WHPX, 6 AEHD.
    pub hypervisor_type: u32,
    pub cpu_cores: u32,
    pub ram_size_bytes: u64,
}

impl VmConfiguration {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_uint(&mut out, 1, u64::from(self.hypervisor_type));
        put_uint(&mut out, 2, u64::from(self.cpu_cores));
        put_uint(&mut out, 3, self.ram_size_bytes);
        out
    }

    pub fn decode(b: &[u8]) -> Option<VmConfiguration> {
        let mut m = VmConfiguration::default();
        for (field, value) in fields(b)? {
            match (field, value) {
                (1, Value::Varint(v)) => m.hypervisor_type = v as u32,
                (2, Value::Varint(v)) => m.cpu_cores = v as u32,
                (3, Value::Varint(v)) => m.ram_size_bytes = v,
                _ => {}
            }
        }
        Some(m)
    }
}

/// `EmulatorStatus`, what `getStatus` answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmulatorStatus {
    pub version: String,
    /// Milliseconds since the emulator started.
    pub uptime_ms: u64,
    pub booted: bool,
    pub vm_config: Option<VmConfiguration>,
    /// The `hardwareConfig` map (`hardware.ini`'s keys), in the order sent.
    pub hardware_config: Vec<(String, String)>,
    pub heartbeat: u32,
}

impl EmulatorStatus {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.version);
        put_uint(&mut out, 2, self.uptime_ms);
        put_uint(&mut out, 3, u64::from(self.booted));
        if let Some(c) = &self.vm_config {
            put_msg(&mut out, 4, &c.encode());
        }
        for (k, v) in &self.hardware_config {
            let mut entry = Vec::new();
            put_str(&mut entry, 1, k);
            put_str(&mut entry, 2, v);
            put_msg(&mut out, 5, &entry);
        }
        put_uint(&mut out, 6, u64::from(self.heartbeat));
        out
    }

    pub fn decode(b: &[u8]) -> Option<EmulatorStatus> {
        let mut m = EmulatorStatus::default();
        for (field, value) in fields(b)? {
            match (field, value) {
                (1, Value::Bytes(s)) => m.version = text(s)?,
                (2, Value::Varint(v)) => m.uptime_ms = v,
                (3, Value::Varint(v)) => m.booted = v != 0,
                (4, Value::Bytes(c)) => m.vm_config = Some(VmConfiguration::decode(c)?),
                (5, Value::Bytes(e)) => {
                    let (mut k, mut v) = (String::new(), String::new());
                    for (f, value) in fields(e)? {
                        match (f, value) {
                            (1, Value::Bytes(s)) => k = text(s)?,
                            (2, Value::Bytes(s)) => v = text(s)?,
                            _ => {}
                        }
                    }
                    m.hardware_config.push((k, v));
                }
                (6, Value::Varint(v)) => m.heartbeat = v as u32,
                _ => {}
            }
        }
        Some(m)
    }
}

/// `Touch`: one finger. `identifier` is the slot a multi-touch gesture keeps for a finger;
/// pressure 0 lifts it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Touch {
    pub x: i32,
    pub y: i32,
    pub identifier: i32,
    pub pressure: i32,
    pub touch_major: i32,
    pub touch_minor: i32,
    /// `EventExpiration`: 0 unspecified, 1 never expire.
    pub expiration: u32,
}

impl Touch {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_int(&mut out, 1, self.x);
        put_int(&mut out, 2, self.y);
        put_int(&mut out, 3, self.identifier);
        put_int(&mut out, 4, self.pressure);
        put_int(&mut out, 5, self.touch_major);
        put_int(&mut out, 6, self.touch_minor);
        put_uint(&mut out, 7, u64::from(self.expiration));
        out
    }

    pub fn decode(b: &[u8]) -> Option<Touch> {
        let mut m = Touch::default();
        for (field, value) in fields(b)? {
            let Value::Varint(v) = value else { continue };
            match field {
                1 => m.x = v as i32,
                2 => m.y = v as i32,
                3 => m.identifier = v as i32,
                4 => m.pressure = v as i32,
                5 => m.touch_major = v as i32,
                6 => m.touch_minor = v as i32,
                7 => m.expiration = v as u32,
                _ => {}
            }
        }
        Some(m)
    }
}

/// `TouchEvent`: the fingers now down (or lifting) on one display.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TouchEvent {
    pub touches: Vec<Touch>,
    pub display: i32,
}

impl TouchEvent {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for t in &self.touches {
            put_msg(&mut out, 1, &t.encode());
        }
        put_int(&mut out, 2, self.display);
        out
    }

    pub fn decode(b: &[u8]) -> Option<TouchEvent> {
        let mut m = TouchEvent::default();
        for (field, value) in fields(b)? {
            match (field, value) {
                (1, Value::Bytes(t)) => m.touches.push(Touch::decode(t)?),
                (2, Value::Varint(v)) => m.display = v as i32,
                _ => {}
            }
        }
        Some(m)
    }
}

/// `KeyboardEvent.KeyCodeType`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyCodeType {
    #[default]
    Usb,
    Evdev,
    Xkb,
    Win,
    Mac,
    /// A value this build doesn't know, kept to re-encode.
    Other(u32),
}

impl KeyCodeType {
    fn value(self) -> u32 {
        match self {
            KeyCodeType::Usb => 0,
            KeyCodeType::Evdev => 1,
            KeyCodeType::Xkb => 2,
            KeyCodeType::Win => 3,
            KeyCodeType::Mac => 4,
            KeyCodeType::Other(v) => v,
        }
    }

    fn from_value(v: u32) -> KeyCodeType {
        match v {
            0 => KeyCodeType::Usb,
            1 => KeyCodeType::Evdev,
            2 => KeyCodeType::Xkb,
            3 => KeyCodeType::Win,
            4 => KeyCodeType::Mac,
            v => KeyCodeType::Other(v),
        }
    }
}

/// `KeyboardEvent.KeyEventType`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyEventType {
    /// Press and hold.
    #[default]
    KeyDown,
    KeyUp,
    /// Down then up.
    KeyPress,
    Other(u32),
}

impl KeyEventType {
    fn value(self) -> u32 {
        match self {
            KeyEventType::KeyDown => 0,
            KeyEventType::KeyUp => 1,
            KeyEventType::KeyPress => 2,
            KeyEventType::Other(v) => v,
        }
    }

    fn from_value(v: u32) -> KeyEventType {
        match v {
            0 => KeyEventType::KeyDown,
            1 => KeyEventType::KeyUp,
            2 => KeyEventType::KeyPress,
            v => KeyEventType::Other(v),
        }
    }
}

/// `KeyboardEvent`: a key by code, by name (`key`, a DOM key value such as "Enter"), or text
/// to type.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyboardEvent {
    pub code_type: KeyCodeType,
    pub event_type: KeyEventType,
    pub key_code: i32,
    pub key: String,
    pub text: String,
}

impl KeyboardEvent {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_uint(&mut out, 1, u64::from(self.code_type.value()));
        put_uint(&mut out, 2, u64::from(self.event_type.value()));
        put_int(&mut out, 3, self.key_code);
        put_str(&mut out, 4, &self.key);
        put_str(&mut out, 5, &self.text);
        out
    }

    pub fn decode(b: &[u8]) -> Option<KeyboardEvent> {
        let mut m = KeyboardEvent::default();
        for (field, value) in fields(b)? {
            match (field, value) {
                (1, Value::Varint(v)) => m.code_type = KeyCodeType::from_value(v as u32),
                (2, Value::Varint(v)) => m.event_type = KeyEventType::from_value(v as u32),
                (3, Value::Varint(v)) => m.key_code = v as i32,
                (4, Value::Bytes(s)) => m.key = text(s)?,
                (5, Value::Bytes(s)) => m.text = text(s)?,
                _ => {}
            }
        }
        Some(m)
    }
}

/// `ImageFormat.ImgFormat`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImgFormat {
    #[default]
    Png,
    Rgba8888,
    Rgb888,
    Other(u32),
}

impl ImgFormat {
    fn value(self) -> u32 {
        match self {
            ImgFormat::Png => 0,
            ImgFormat::Rgba8888 => 1,
            ImgFormat::Rgb888 => 2,
            ImgFormat::Other(v) => v,
        }
    }

    fn from_value(v: u32) -> ImgFormat {
        match v {
            0 => ImgFormat::Png,
            1 => ImgFormat::Rgba8888,
            2 => ImgFormat::Rgb888,
            v => ImgFormat::Other(v),
        }
    }
}

/// `ImageFormat`, what `getScreenshot` is asked for. A zero width or height means the display's
/// own size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageFormat {
    pub format: ImgFormat,
    /// `Rotation.SkinRotation` (`ImageFormat.rotation.rotation`): 0 portrait, 1 landscape,
    /// 2 reverse portrait, 3 reverse landscape.
    pub rotation: u32,
    pub width: u32,
    pub height: u32,
    pub display: u32,
}

impl ImageFormat {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_uint(&mut out, 1, u64::from(self.format.value()));
        let mut rotation = Vec::new();
        put_uint(&mut rotation, 1, u64::from(self.rotation));
        if !rotation.is_empty() {
            put_msg(&mut out, 2, &rotation);
        }
        put_uint(&mut out, 3, u64::from(self.width));
        put_uint(&mut out, 4, u64::from(self.height));
        put_uint(&mut out, 5, u64::from(self.display));
        out
    }

    pub fn decode(b: &[u8]) -> Option<ImageFormat> {
        let mut m = ImageFormat::default();
        for (field, value) in fields(b)? {
            match (field, value) {
                (1, Value::Varint(v)) => m.format = ImgFormat::from_value(v as u32),
                (2, Value::Bytes(r)) => {
                    for (f, value) in fields(r)? {
                        if let (1, Value::Varint(v)) = (f, value) {
                            m.rotation = v as u32;
                        }
                    }
                }
                (3, Value::Varint(v)) => m.width = v as u32,
                (4, Value::Varint(v)) => m.height = v as u32,
                (5, Value::Varint(v)) => m.display = v as u32,
                _ => {}
            }
        }
        Some(m)
    }
}

/// `Image`: a frame, its bytes encoded as `format` says (PNG, or packed RGB888 / RGBA8888 rows).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Image {
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    pub image: Vec<u8>,
    pub seq: u32,
    /// Unix time in microseconds.
    pub timestamp_us: u64,
}

impl Image {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.image.len() + 48);
        let format = self.format.encode();
        if !format.is_empty() {
            put_msg(&mut out, 1, &format);
        }
        put_uint(&mut out, 2, u64::from(self.width));
        put_uint(&mut out, 3, u64::from(self.height));
        if !self.image.is_empty() {
            put_bytes_field(&mut out, 4, &self.image);
        }
        put_uint(&mut out, 5, u64::from(self.seq));
        put_uint(&mut out, 6, self.timestamp_us);
        out
    }

    pub fn decode(b: &[u8]) -> Option<Image> {
        let mut m = Image::default();
        for (field, value) in fields(b)? {
            match (field, value) {
                (1, Value::Bytes(f)) => m.format = ImageFormat::decode(f)?,
                (2, Value::Varint(v)) => m.width = v as u32,
                (3, Value::Varint(v)) => m.height = v as u32,
                (4, Value::Bytes(i)) => m.image = i.to_vec(),
                (5, Value::Varint(v)) => m.seq = v as u32,
                (6, Value::Varint(v)) => m.timestamp_us = v,
                _ => {}
            }
        }
        Some(m)
    }
}

/// `VmRunState.RunState`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunState {
    #[default]
    Unknown,
    Running,
    RestoreVm,
    Paused,
    SaveVm,
    Shutdown,
    Terminate,
    Reset,
    InternalError,
    Other(u32),
}

impl RunState {
    fn value(self) -> u32 {
        match self {
            RunState::Unknown => 0,
            RunState::Running => 1,
            RunState::RestoreVm => 2,
            RunState::Paused => 3,
            RunState::SaveVm => 4,
            RunState::Shutdown => 5,
            RunState::Terminate => 7,
            RunState::Reset => 9,
            RunState::InternalError => 10,
            RunState::Other(v) => v,
        }
    }

    fn from_value(v: u32) -> RunState {
        match v {
            0 => RunState::Unknown,
            1 => RunState::Running,
            2 => RunState::RestoreVm,
            3 => RunState::Paused,
            4 => RunState::SaveVm,
            5 => RunState::Shutdown,
            7 => RunState::Terminate,
            9 => RunState::Reset,
            10 => RunState::InternalError,
            v => RunState::Other(v),
        }
    }
}

/// `VmRunState`, what `setVmState` takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VmRunState {
    pub state: RunState,
}

impl VmRunState {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_uint(&mut out, 1, u64::from(self.state.value()));
        out
    }

    pub fn decode(b: &[u8]) -> Option<VmRunState> {
        let mut m = VmRunState::default();
        for (field, value) in fields(b)? {
            if let (1, Value::Varint(v)) = (field, value) {
                m.state = RunState::from_value(v as u32);
            }
        }
        Some(m)
    }
}

/// Why a [`Controller`] call failed: a gRPC status code (see [`status`]) and a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: u32,
    pub message: String,
}

impl Failure {
    pub fn new(code: u32, message: impl Into<String>) -> Failure {
        Failure { code, message: message.into() }
    }
}

/// What the five methods do on a machine. `apps/emu` implements it; the dispatcher turns wire
/// bytes into these calls.
pub trait Controller {
    /// `getStatus`.
    fn status(&self) -> Result<EmulatorStatus, Failure>;
    /// `sendTouch`.
    fn touch(&self, event: &TouchEvent) -> Result<(), Failure>;
    /// `sendKey`.
    fn key(&self, event: &KeyboardEvent) -> Result<(), Failure>;
    /// `getScreenshot`.
    fn screenshot(&self, format: &ImageFormat) -> Result<Image, Failure>;
    /// `setVmState`.
    fn set_vm_state(&self, state: &VmRunState) -> Result<(), Failure>;
}

/// A unary call's answer: `code` is a gRPC status, `body` the response message (empty for
/// `google.protobuf.Empty`, and when `code` isn't OK).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub code: u32,
    pub message: String,
    pub body: Vec<u8>,
}

impl Response {
    fn ok(body: Vec<u8>) -> Response {
        Response { code: status::OK, message: String::new(), body }
    }

    fn fail(code: u32, message: impl Into<String>) -> Response {
        Response { code, message: message.into(), body: Vec::new() }
    }
}

/// Whether `path` is one of the five methods [`dispatch`] answers.
pub fn handles(path: &str) -> bool {
    method(path).is_some_and(|m| KNOWN.contains(&m))
}

const KNOWN: [&str; 5] = ["getStatus", "sendTouch", "sendKey", "getScreenshot", "setVmState"];

fn method(path: &str) -> Option<&str> {
    path.strip_prefix(SERVICE)?.strip_prefix('/')
}

/// Runs the call `path` (`/android.emulation.control.EmulatorController/<method>`) with the
/// request message `request` against `controller`. Any other path is UNIMPLEMENTED, and a
/// request that doesn't decode is INVALID_ARGUMENT. `getStatus` ignores its (empty) request.
pub fn dispatch(controller: &dyn Controller, path: &str, request: &[u8]) -> Response {
    fn bad(name: &str) -> Response {
        Response::fail(status::INVALID_ARGUMENT, format!("{name} could not be decoded"))
    }
    fn done<T>(r: Result<T, Failure>, body: impl FnOnce(T) -> Vec<u8>) -> Response {
        match r {
            Ok(v) => Response::ok(body(v)),
            Err(f) => Response::fail(f.code, f.message),
        }
    }
    match method(path) {
        Some("getStatus") => done(controller.status(), |s| s.encode()),
        Some("sendTouch") => match TouchEvent::decode(request) {
            Some(e) => done(controller.touch(&e), |()| Vec::new()),
            None => bad("TouchEvent"),
        },
        Some("sendKey") => match KeyboardEvent::decode(request) {
            Some(e) => done(controller.key(&e), |()| Vec::new()),
            None => bad("KeyboardEvent"),
        },
        Some("getScreenshot") => match ImageFormat::decode(request) {
            Some(f) => done(controller.screenshot(&f), |i| i.encode()),
            None => bad("ImageFormat"),
        },
        Some("setVmState") => match VmRunState::decode(request) {
            Some(s) => done(controller.set_vm_state(&s), |()| Vec::new()),
            None => bad("VmRunState"),
        },
        _ => Response::fail(status::UNIMPLEMENTED, format!("{path} is not implemented by simee's emu")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grpc::{Deframer, frame_message};
    use std::cell::RefCell;

    fn path(m: &str) -> String {
        format!("{SERVICE}/{m}")
    }

    #[test]
    fn status_matches_hand_computed_bytes() {
        let s = EmulatorStatus {
            version: "34.2".into(),
            uptime_ms: 300,
            booted: true,
            vm_config: Some(VmConfiguration { hypervisor_type: 4, cpu_cores: 4, ram_size_bytes: 1 << 32 }),
            hardware_config: vec![("hw.lcd.width".into(), "1080".into())],
            heartbeat: 7,
        };
        let mut want = vec![0x0a, 4, b'3', b'4', b'.', b'2', 0x10, 0xac, 0x02, 0x18, 1];
        want.extend([0x22, 10, 0x08, 4, 0x10, 4, 0x18, 0x80, 0x80, 0x80, 0x80, 0x10]);
        want.extend([0x2a, 20, 0x0a, 12]);
        want.extend(b"hw.lcd.width");
        want.extend([0x12, 4]);
        want.extend(b"1080");
        want.extend([0x30, 7]);
        assert_eq!(s.encode(), want);
        assert_eq!(EmulatorStatus::decode(&want), Some(s));
        assert_eq!(EmulatorStatus::decode(&[]), Some(EmulatorStatus::default()));
        assert_eq!(EmulatorStatus::default().encode(), Vec::<u8>::new(), "proto3 omits defaults");
    }

    #[test]
    fn touch_matches_hand_computed_bytes() {
        let t = Touch { x: 540, y: -1, identifier: 2, pressure: 255, touch_major: 3, touch_minor: 4, expiration: 1 };
        let mut want = vec![0x08, 0x9c, 0x04, 0x10];
        want.extend([0xff; 9]);
        want.push(0x01); // -1 as a ten-byte varint
        want.extend([0x18, 2, 0x20, 0xff, 0x01, 0x28, 3, 0x30, 4, 0x38, 1]);
        assert_eq!(t.encode(), want);
        assert_eq!(Touch::decode(&want), Some(t));

        let e = TouchEvent { touches: vec![t, Touch::default()], display: 1 };
        let mut want_e = vec![0x0a, want.len() as u8];
        want_e.extend(&want);
        want_e.extend([0x0a, 0, 0x10, 1]);
        assert_eq!(e.encode(), want_e);
        assert_eq!(TouchEvent::decode(&want_e), Some(e));
    }

    #[test]
    fn key_matches_hand_computed_bytes() {
        let k = KeyboardEvent {
            code_type: KeyCodeType::Evdev,
            event_type: KeyEventType::KeyPress,
            key_code: 66,
            key: "Enter".into(),
            text: "hi".into(),
        };
        let mut want = vec![0x08, 1, 0x10, 2, 0x18, 66, 0x22, 5];
        want.extend(b"Enter");
        want.extend([0x2a, 2, b'h', b'i']);
        assert_eq!(k.encode(), want);
        assert_eq!(KeyboardEvent::decode(&want), Some(k));
        let other = KeyboardEvent { code_type: KeyCodeType::Other(9), event_type: KeyEventType::Other(8), ..Default::default() };
        assert_eq!(KeyboardEvent::decode(&other.encode()), Some(other));
        assert_eq!(KeyboardEvent::decode(&[0x22, 2, 0xff, 0xfe]), None, "a key that isn't UTF-8");
    }

    #[test]
    fn image_matches_hand_computed_bytes() {
        let f = ImageFormat { format: ImgFormat::Rgb888, rotation: 1, width: 2, height: 1, display: 3 };
        let want_f = [0x08, 2, 0x12, 2, 0x08, 1, 0x18, 2, 0x20, 1, 0x28, 3];
        assert_eq!(f.encode(), want_f);
        assert_eq!(ImageFormat::decode(&want_f), Some(f));
        assert_eq!(ImageFormat::default().encode(), Vec::<u8>::new(), "PNG at its own size is the empty message");

        let i = Image { format: f, width: 2, height: 1, image: vec![1, 2, 3, 4, 5, 6], seq: 9, timestamp_us: 1_000_000 };
        let mut want = vec![0x0a, want_f.len() as u8];
        want.extend(want_f);
        want.extend([0x10, 2, 0x18, 1, 0x22, 6, 1, 2, 3, 4, 5, 6, 0x28, 9, 0x30, 0xc0, 0x84, 0x3d]);
        assert_eq!(i.encode(), want);
        assert_eq!(Image::decode(&want), Some(i));
        assert_eq!(Image::decode(&[0x22, 9, 1]), None, "a truncated body");
    }

    #[test]
    fn vm_state_matches_hand_computed_bytes() {
        for (state, v) in [(RunState::Paused, 3), (RunState::Terminate, 7), (RunState::Reset, 9), (RunState::Other(6), 6)] {
            let s = VmRunState { state };
            assert_eq!(s.encode(), [0x08, v]);
            assert_eq!(VmRunState::decode(&[0x08, v]), Some(s));
        }
        assert_eq!(VmRunState::default().encode(), Vec::<u8>::new());
    }

    #[test]
    fn unknown_fields_are_skipped() {
        let mut extra = vec![0x78, 0x05, 0x7a, 2, 9, 9, 0x7d, 1, 2, 3, 4, 0x79, 1, 2, 3, 4, 5, 6, 7, 8];
        let t = Touch { x: 1, ..Default::default() };
        let mut b = t.encode();
        b.extend(&extra);
        assert_eq!(Touch::decode(&b), Some(t));
        let s = VmRunState { state: RunState::Running };
        let mut b = s.encode();
        b.extend(&extra);
        assert_eq!(VmRunState::decode(&b), Some(s));
        // A known field number with the wrong wire type is skipped too.
        extra = vec![0x0a, 1, 7];
        assert_eq!(VmRunState::decode(&extra), Some(VmRunState::default()));
        let k = KeyboardEvent { text: "a".into(), ..Default::default() };
        let mut b = k.encode();
        b.extend([0x78, 1]);
        assert_eq!(KeyboardEvent::decode(&b), Some(k));
        let e = EmulatorStatus { booted: true, ..Default::default() };
        let mut b = e.encode();
        b.extend([0x78, 1]);
        assert_eq!(EmulatorStatus::decode(&b), Some(e));
    }

    #[derive(Default)]
    struct Fake {
        calls: RefCell<Vec<String>>,
        fail: bool,
    }

    impl Fake {
        fn log(&self, what: impl Into<String>) {
            self.calls.borrow_mut().push(what.into());
        }
    }

    impl Controller for Fake {
        fn status(&self) -> Result<EmulatorStatus, Failure> {
            self.log("status");
            Ok(EmulatorStatus { version: "fake".into(), booted: true, ..Default::default() })
        }
        fn touch(&self, e: &TouchEvent) -> Result<(), Failure> {
            self.log(format!("touch {}", e.touches.len()));
            if self.fail { Err(Failure::new(status::FAILED_PRECONDITION, "not booted")) } else { Ok(()) }
        }
        fn key(&self, e: &KeyboardEvent) -> Result<(), Failure> {
            self.log(format!("key {}", e.key));
            Ok(())
        }
        fn screenshot(&self, f: &ImageFormat) -> Result<Image, Failure> {
            self.log(format!("screenshot {:?}", f.format));
            Ok(Image { format: *f, width: 1, height: 1, image: vec![9, 9, 9], ..Default::default() })
        }
        fn set_vm_state(&self, s: &VmRunState) -> Result<(), Failure> {
            self.log(format!("vm {:?}", s.state));
            Ok(())
        }
    }

    /// A call as the wire carries it: the request framed, the answer deframed.
    fn call(c: &Fake, method: &str, request: &[u8]) -> Response {
        let mut d = Deframer::default();
        let msgs = d.push(&frame_message(request)).expect("deframe");
        let r = dispatch(c, &path(method), &msgs[0]);
        if !r.body.is_empty() {
            assert_eq!(d.push(&frame_message(&r.body)).expect("deframe"), std::slice::from_ref(&r.body));
        }
        r
    }

    #[test]
    fn dispatch_routes_the_five_methods() {
        let c = Fake::default();
        let r = call(&c, "getStatus", &[]);
        assert_eq!((r.code, EmulatorStatus::decode(&r.body).expect("status").version), (status::OK, "fake".into()));
        let touch = TouchEvent { touches: vec![Touch::default(); 2], display: 0 };
        assert_eq!(call(&c, "sendTouch", &touch.encode()), Response { code: 0, message: String::new(), body: vec![] });
        call(&c, "sendKey", &KeyboardEvent { key: "Home".into(), ..Default::default() }.encode());
        let r = call(&c, "getScreenshot", &ImageFormat { format: ImgFormat::Rgb888, ..Default::default() }.encode());
        assert_eq!(Image::decode(&r.body).expect("image").image, [9, 9, 9]);
        call(&c, "setVmState", &VmRunState { state: RunState::Paused }.encode());
        assert_eq!(*c.calls.borrow(), ["status", "touch 2", "key Home", "screenshot Rgb888", "vm Paused"]);
        assert!(KNOWN.iter().all(|m| handles(&path(m))));
    }

    #[test]
    fn dispatch_answers_errors() {
        let c = Fake { fail: true, ..Default::default() };
        let r = call(&c, "sendTouch", &[]);
        assert_eq!((r.code, r.message.as_str()), (status::FAILED_PRECONDITION, "not booted"));

        let r = call(&c, "getLogcat", &[]);
        assert_eq!(r.code, status::UNIMPLEMENTED);
        assert!(r.message.contains("getLogcat"), "{}", r.message);
        assert!(!handles(&path("getLogcat")));
        assert_eq!(dispatch(&c, "/other.Service/getStatus", &[]).code, status::UNIMPLEMENTED);
        assert_eq!(dispatch(&c, SERVICE, &[]).code, status::UNIMPLEMENTED);
        assert_eq!(c.calls.borrow().len(), 1, "only the sendTouch reached the fake");

        for m in ["sendTouch", "sendKey", "getScreenshot", "setVmState"] {
            let r = dispatch(&c, &path(m), &[0x0a, 5]);
            assert_eq!(r.code, status::INVALID_ARGUMENT, "{m}");
        }
    }
}
