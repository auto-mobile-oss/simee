//! A simulated BLE peripheral (#2524): its description (services, characteristics, advertising),
//! the advertising data it sends, and the GATT server that answers a central's ATT requests.
//! Pure: a front end joins the device's netsim group and moves the bytes (docs/research/bluetooth.md,
//! "BLE peripheral").
//!
//! The server is the ATT/GATT subset a scan-connect-discover-read-write-subscribe flow uses: MTU
//! exchange, Find Information, Read By Group Type, Read By Type, Read, Write (request and
//! command) and notifications. Anything else answers Request Not Supported, as a minimal server
//! may.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The most services, characteristics per service and value bytes a description may have.
pub const MAX_SERVICES: usize = 16;
pub const MAX_CHARACTERISTICS: usize = 32;
pub const MAX_VALUE: usize = 512;
/// The ATT MTU this server offers.
pub const SERVER_MTU: u16 = 247;
/// The default ATT MTU before an exchange.
const DEFAULT_MTU: u16 = 23;

/// The Bluetooth base UUID, `00000000-0000-1000-8000-00805F9B34FB`.
const BASE: u128 = 0x0000_0000_0000_1000_8000_0080_5F9B_34FB;

/// A UUID of 16, 32 or 128 bits, kept as 128.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Uuid(pub u128);

impl Uuid {
    /// `180F`, `0x180f`, `0000180f` or `0000180f-0000-1000-8000-00805f9b34fb`.
    pub fn parse(s: &str) -> Result<Uuid, String> {
        let t = s.trim();
        let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
        let bad = || format!("{s:?} is not a UUID (4 or 8 hex digits, or 8-4-4-4-12)");
        if t.len() == 36 {
            let dashes = [8, 13, 18, 23];
            if !dashes.iter().all(|&i| t.as_bytes()[i] == b'-') {
                return Err(bad());
            }
            let hex: String = t.chars().filter(|c| *c != '-').collect();
            if hex.len() != 32 {
                return Err(bad());
            }
            return u128::from_str_radix(&hex, 16).map(Uuid).map_err(|_| bad());
        }
        if (t.len() != 4 && t.len() != 8) || !t.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(bad());
        }
        let short = u32::from_str_radix(t, 16).map_err(|_| bad())?;
        Ok(Uuid(BASE | (u128::from(short) << 96)))
    }

    /// The 16-bit alias, when the UUID is on the base.
    pub fn short(self) -> Option<u16> {
        (self.0 & !(0xFFFF_u128 << 96) == BASE).then_some((self.0 >> 96) as u16)
    }

    /// The ATT wire form: 2 bytes for a 16-bit alias, else 16, least significant byte first.
    pub fn wire(self) -> Vec<u8> {
        match self.short() {
            Some(s) => s.to_le_bytes().to_vec(),
            None => self.0.to_le_bytes().to_vec(),
        }
    }

    fn from_wire(b: &[u8]) -> Option<Uuid> {
        match b.len() {
            2 => Some(Uuid(BASE | (u128::from(u16::from_le_bytes([b[0], b[1]])) << 96))),
            16 => Some(Uuid(u128::from_le_bytes(b.try_into().ok()?))),
            _ => None,
        }
    }
}

impl fmt::Display for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.short() {
            Some(s) => write!(f, "{s:04x}"),
            None => {
                let v = self.0;
                write!(
                    f,
                    "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
                    (v >> 96) as u32,
                    (v >> 80) as u16,
                    (v >> 64) as u16,
                    (v >> 48) as u16,
                    v & 0xFFFF_FFFF_FFFF
                )
            }
        }
    }
}

/// One characteristic as a caller describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Characteristic {
    pub uuid: String,
    /// Any of `read`, `write`, `write_no_response`, `notify`, `indicate`.
    #[serde(default)]
    pub properties: Vec<String>,
    /// The initial value, hex.
    #[serde(default)]
    pub value: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Service {
    pub uuid: String,
    #[serde(default)]
    pub characteristics: Vec<Characteristic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Advertise {
    /// Whether a central may connect (default true).
    #[serde(default = "yes")]
    pub connectable: bool,
    /// Advertising interval in milliseconds, 20 to 10240 (default 100).
    #[serde(default = "hundred")]
    pub interval_ms: u32,
}

fn yes() -> bool {
    true
}
fn hundred() -> u32 {
    100
}

impl Default for Advertise {
    fn default() -> Self {
        Advertise { connectable: true, interval_ms: 100 }
    }
}

/// A peripheral's whole description.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peripheral {
    /// The complete local name in the advertisement.
    pub name: String,
    #[serde(default)]
    pub services: Vec<Service>,
    #[serde(default)]
    pub advertise: Advertise,
}

const PROPS: [(&str, u8); 5] = [("read", 0x02), ("write_no_response", 0x04), ("write", 0x08), ("notify", 0x10), ("indicate", 0x20)];

/// The GATT properties byte of `names`; an unknown name is an error.
pub fn properties_byte(names: &[String]) -> Result<u8, String> {
    let mut b = 0;
    for n in names {
        let (_, bit) = PROPS
            .iter()
            .find(|(p, _)| p == n)
            .ok_or_else(|| format!("unknown property {n:?}: use read, write, write_no_response, notify or indicate"))?;
        b |= bit;
    }
    Ok(b)
}

/// Hex (`0a1b`, optional spaces) to bytes.
pub fn parse_hex(s: &str) -> Result<Vec<u8>, String> {
    let h: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if !h.len().is_multiple_of(2) || !h.is_ascii() {
        return Err(format!("{s:?} is not hex bytes (an even number of hex digits)"));
    }
    (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).map_err(|_| format!("{s:?} is not hex bytes"))).collect()
}

impl Peripheral {
    /// Checks the description: limits, UUIDs, properties, values, interval, and that the
    /// advertisement fits its 31 bytes.
    pub fn validate(&self) -> Result<(), String> {
        if self.name.is_empty() {
            return Err("name is required".into());
        }
        if self.services.is_empty() {
            return Err("services needs at least one service".into());
        }
        if self.services.len() > MAX_SERVICES {
            return Err(format!("at most {MAX_SERVICES} services"));
        }
        if !(20..=10240).contains(&self.advertise.interval_ms) {
            return Err("advertise.interval_ms is 20 to 10240".into());
        }
        for s in &self.services {
            Uuid::parse(&s.uuid)?;
            if s.characteristics.len() > MAX_CHARACTERISTICS {
                return Err(format!("service {}: at most {MAX_CHARACTERISTICS} characteristics", s.uuid));
            }
            for c in &s.characteristics {
                Uuid::parse(&c.uuid)?;
                let p = properties_byte(&c.properties)?;
                if p == 0 {
                    return Err(format!("characteristic {}: properties is empty", c.uuid));
                }
                if parse_hex(&c.value)?.len() > MAX_VALUE {
                    return Err(format!("characteristic {}: value over {MAX_VALUE} bytes", c.uuid));
                }
            }
        }
        self.advertising_data()?;
        self.scan_response()?;
        Ok(())
    }

    /// The advertising data: flags and the service UUIDs (16-bit ones in one field, 128-bit in
    /// another). At most 31 bytes; the name goes in the [`scan_response`](Self::scan_response).
    pub fn advertising_data(&self) -> Result<Vec<u8>, String> {
        let mut out = vec![2, 0x01, 0x06];
        let (mut u16s, mut u128s) = (Vec::new(), Vec::new());
        for s in &self.services {
            let u = Uuid::parse(&s.uuid)?;
            match u.short() {
                Some(_) => u16s.extend(u.wire()),
                None => u128s.extend(u.wire()),
            }
        }
        for (ty, data) in [(0x03, u16s), (0x07, u128s)] {
            if !data.is_empty() {
                out.push(data.len() as u8 + 1);
                out.push(ty);
                out.extend(data);
            }
        }
        if out.len() > 31 {
            return Err(format!("the advertisement is {} bytes, over 31: use fewer service UUIDs", out.len()));
        }
        Ok(out)
    }

    /// The scan response: the complete local name. At most 31 bytes.
    pub fn scan_response(&self) -> Result<Vec<u8>, String> {
        if self.name.len() > 29 {
            return Err(format!("name is {} bytes, over 29: use a shorter name", self.name.len()));
        }
        let mut out = vec![self.name.len() as u8 + 1, 0x09];
        out.extend(self.name.as_bytes());
        Ok(out)
    }
}

#[derive(Clone, Debug)]
enum Kind {
    Service,
    CharDecl,
    CharValue { props: u8 },
    Cccd,
}

#[derive(Clone, Debug)]
struct Attr {
    handle: u16,
    ty: Uuid,
    kind: Kind,
    value: Vec<u8>,
    /// For a service: the last handle of its group.
    end: u16,
}

/// The GATT server of one connection: the attribute table and its negotiated MTU.
pub struct Gatt {
    attrs: Vec<Attr>,
    mtu: u16,
}

const ERR_INVALID_HANDLE: u8 = 0x01;
const ERR_READ_NOT_PERMITTED: u8 = 0x02;
const ERR_WRITE_NOT_PERMITTED: u8 = 0x03;
const ERR_INVALID_PDU: u8 = 0x04;
const ERR_NOT_SUPPORTED: u8 = 0x06;
const ERR_NOT_FOUND: u8 = 0x0A;
const ERR_UNSUPPORTED_GROUP: u8 = 0x10;

fn short(v: u16) -> Uuid {
    Uuid(BASE | (u128::from(v) << 96))
}

fn err(op: u8, handle: u16, code: u8) -> Vec<u8> {
    let h = handle.to_le_bytes();
    vec![0x01, op, h[0], h[1], code]
}

fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

impl Gatt {
    /// The table for `p`, handles from 1: per service its declaration, then per characteristic a
    /// declaration, its value, and a Client Characteristic Configuration descriptor when it can
    /// notify or indicate.
    pub fn new(p: &Peripheral) -> Result<Gatt, String> {
        p.validate()?;
        let mut attrs: Vec<Attr> = Vec::new();
        let next = |attrs: &Vec<Attr>| attrs.len() as u16 + 1;
        for s in &p.services {
            let su = Uuid::parse(&s.uuid)?;
            let start = attrs.len();
            attrs.push(Attr { handle: next(&attrs), ty: short(0x2800), kind: Kind::Service, value: su.wire(), end: 0 });
            for c in &s.characteristics {
                let cu = Uuid::parse(&c.uuid)?;
                let props = properties_byte(&c.properties)?;
                let decl = attrs.len() as u16 + 1;
                let mut dv = vec![props];
                dv.extend((decl + 1).to_le_bytes());
                dv.extend(cu.wire());
                attrs.push(Attr { handle: decl, ty: short(0x2803), kind: Kind::CharDecl, value: dv, end: 0 });
                attrs.push(Attr { handle: next(&attrs), ty: cu, kind: Kind::CharValue { props }, value: parse_hex(&c.value)?, end: 0 });
                if props & 0x30 != 0 {
                    attrs.push(Attr { handle: next(&attrs), ty: short(0x2902), kind: Kind::Cccd, value: vec![0, 0], end: 0 });
                }
            }
            let last = attrs.len() as u16;
            attrs[start].end = last;
        }
        Ok(Gatt { attrs, mtu: DEFAULT_MTU })
    }

    /// The handle of the first characteristic with `uuid`.
    pub fn value_handle(&self, uuid: &str) -> Option<u16> {
        let u = Uuid::parse(uuid).ok()?;
        self.attrs.iter().find(|a| matches!(a.kind, Kind::CharValue { .. }) && a.ty == u).map(|a| a.handle)
    }

    pub fn mtu(&self) -> u16 {
        self.mtu
    }

    /// Sets a characteristic's value; false for a handle that isn't one.
    pub fn set_value(&mut self, handle: u16, value: &[u8]) -> bool {
        match self.attr_mut(handle) {
            Some(a) if matches!(a.kind, Kind::CharValue { .. }) && value.len() <= MAX_VALUE => {
                a.value = value.to_vec();
                true
            }
            _ => false,
        }
    }

    /// The notification (0x1B) or indication (0x1D) PDU for the characteristic at `handle`, when
    /// the central subscribed to that kind; `None` otherwise.
    pub fn notification(&self, handle: u16) -> Option<Vec<u8>> {
        let a = self.attr(handle)?;
        if !matches!(a.kind, Kind::CharValue { .. }) {
            return None;
        }
        let cccd = self.attr(handle + 1).filter(|c| matches!(c.kind, Kind::Cccd))?;
        let op = match cccd.value[0] & 3 {
            1 => 0x1B,
            2 => 0x1D,
            3 => 0x1B,
            _ => return None,
        };
        let mut pdu = vec![op];
        pdu.extend(handle.to_le_bytes());
        pdu.extend(&a.value[..a.value.len().min(self.mtu as usize - 3)]);
        Some(pdu)
    }

    fn attr(&self, handle: u16) -> Option<&Attr> {
        handle.checked_sub(1).and_then(|i| self.attrs.get(i as usize))
    }

    fn attr_mut(&mut self, handle: u16) -> Option<&mut Attr> {
        handle.checked_sub(1).and_then(|i| self.attrs.get_mut(i as usize))
    }

    /// The attribute value as a read returns it.
    fn read_value(a: &Attr) -> Result<&[u8], u8> {
        match a.kind {
            Kind::CharValue { props } if props & 0x02 == 0 => Err(ERR_READ_NOT_PERMITTED),
            _ => Ok(&a.value),
        }
    }

    /// The response to one ATT PDU (empty for a command or an unknown response).
    pub fn handle(&mut self, pdu: &[u8]) -> Vec<u8> {
        let Some(&op) = pdu.first() else { return Vec::new() };
        let body = &pdu[1..];
        match op {
            0x02 if body.len() == 2 => {
                self.mtu = le16(body).clamp(DEFAULT_MTU, SERVER_MTU);
                let mut r = vec![0x03];
                r.extend(SERVER_MTU.to_le_bytes());
                r
            }
            0x04 if body.len() == 4 => self.find_information(le16(body), le16(&body[2..])),
            0x08 | 0x10 if body.len() == 6 || body.len() == 20 => {
                let (start, end) = (le16(body), le16(&body[2..]));
                let Some(ty) = Uuid::from_wire(&body[4..]) else { return err(op, start, ERR_INVALID_PDU) };
                if start == 0 || start > end {
                    return err(op, start, ERR_INVALID_HANDLE);
                }
                if op == 0x10 { self.read_by_group(start, end, ty) } else { self.read_by_type(start, end, ty) }
            }
            0x0A if body.len() == 2 => {
                let h = le16(body);
                match self.attr(h) {
                    None => err(op, h, ERR_INVALID_HANDLE),
                    Some(a) => match Self::read_value(a) {
                        Err(c) => err(op, h, c),
                        Ok(v) => {
                            let mut r = vec![0x0B];
                            r.extend(&v[..v.len().min(self.mtu as usize - 1)]);
                            r
                        }
                    },
                }
            }
            0x12 | 0x52 if body.len() >= 2 => {
                let h = le16(body);
                let r = self.write(h, &body[2..]);
                match (op, r) {
                    (0x52, _) => Vec::new(),
                    (_, Ok(())) => vec![0x13],
                    (_, Err(c)) => err(op, h, c),
                }
            }
            // Responses, confirmations and commands this server never asked for.
            0x01 | 0x03 | 0x05 | 0x09 | 0x0B | 0x11 | 0x13 | 0x1B | 0x1D | 0x1E => Vec::new(),
            _ => err(op, 0, ERR_NOT_SUPPORTED),
        }
    }

    fn write(&mut self, handle: u16, value: &[u8]) -> Result<(), u8> {
        let a = self.attr_mut(handle).ok_or(ERR_INVALID_HANDLE)?;
        match a.kind {
            Kind::CharValue { props } if props & 0x0C != 0 && value.len() <= MAX_VALUE => {
                a.value = value.to_vec();
                Ok(())
            }
            Kind::Cccd if value.len() == 2 => {
                a.value = value.to_vec();
                Ok(())
            }
            _ => Err(ERR_WRITE_NOT_PERMITTED),
        }
    }

    fn find_information(&self, start: u16, end: u16) -> Vec<u8> {
        if start == 0 || start > end {
            return err(0x04, start, ERR_INVALID_HANDLE);
        }
        let mut found = self.attrs.iter().filter(|a| a.handle >= start && a.handle <= end).peekable();
        let Some(first) = found.peek() else { return err(0x04, start, ERR_NOT_FOUND) };
        let wide = first.ty.short().is_none();
        let mut r = vec![0x05, if wide { 2 } else { 1 }];
        for a in found {
            if a.ty.short().is_none() != wide || r.len() + 2 + a.ty.wire().len() > self.mtu as usize {
                break;
            }
            r.extend(a.handle.to_le_bytes());
            r.extend(a.ty.wire());
        }
        r
    }

    fn read_by_type(&self, start: u16, end: u16, ty: Uuid) -> Vec<u8> {
        let room = self.mtu as usize - 4;
        let mut rows: Vec<(u16, &[u8])> = Vec::new();
        for a in self.attrs.iter().filter(|a| a.handle >= start && a.handle <= end && a.ty == ty) {
            match Self::read_value(a) {
                Err(c) if rows.is_empty() => return err(0x08, a.handle, c),
                Err(_) => break,
                Ok(v) => {
                    let v = &v[..v.len().min(room)];
                    if rows.first().is_some_and(|(_, f)| f.len() != v.len()) {
                        break;
                    }
                    rows.push((a.handle, v));
                }
            }
        }
        let Some((_, first)) = rows.first() else { return err(0x08, start, ERR_NOT_FOUND) };
        let len = first.len() + 2;
        let mut r = vec![0x09, len as u8];
        for (h, v) in rows {
            if r.len() + len > self.mtu as usize {
                break;
            }
            r.extend(h.to_le_bytes());
            r.extend(v);
        }
        r
    }

    fn read_by_group(&self, start: u16, end: u16, ty: Uuid) -> Vec<u8> {
        if ty != short(0x2800) {
            return err(0x10, start, ERR_UNSUPPORTED_GROUP);
        }
        let mut r = vec![0x11];
        let mut len = 0;
        for a in self.attrs.iter().filter(|a| matches!(a.kind, Kind::Service) && a.handle >= start && a.handle <= end) {
            if len != 0 && a.value.len() != len - 4 {
                break;
            }
            if len == 0 {
                len = a.value.len() + 4;
                r.push(len as u8);
            }
            if r.len() + len > self.mtu as usize {
                break;
            }
            r.extend(a.handle.to_le_bytes());
            r.extend(a.end.to_le_bytes());
            r.extend(&a.value);
        }
        if len == 0 { err(0x10, start, ERR_NOT_FOUND) } else { r }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn battery() -> Peripheral {
        Peripheral {
            name: "Fixture".into(),
            services: vec![
                Service {
                    uuid: "180F".into(),
                    characteristics: vec![Characteristic {
                        uuid: "2A19".into(),
                        properties: vec!["read".into(), "notify".into()],
                        value: "5a".into(),
                    }],
                },
                Service {
                    uuid: "12345678-1234-5678-1234-56789abcdef0".into(),
                    characteristics: vec![Characteristic { uuid: "2A00".into(), properties: vec!["write".into()], value: String::new() }],
                },
            ],
            advertise: Advertise::default(),
        }
    }

    #[test]
    fn uuids_parse_print_and_round_trip_the_wire() {
        let u = Uuid::parse("0x180f").unwrap();
        assert_eq!((u.short(), u.to_string(), u.wire()), (Some(0x180F), "180f".into(), vec![0x0F, 0x18]));
        assert_eq!(Uuid::parse("0000180f-0000-1000-8000-00805f9b34fb").unwrap(), u);
        let w = Uuid::parse("12345678-1234-5678-1234-56789abcdef0").unwrap();
        assert_eq!((w.short(), w.wire().len()), (None, 16));
        assert_eq!(Uuid::from_wire(&w.wire()), Some(w));
        assert_eq!(w.to_string(), "12345678-1234-5678-1234-56789abcdef0");
        for bad in ["", "18", "180G", "12345678-1234-5678-1234-56789abcdef", "12345678x1234-5678-1234-56789abcdef0"] {
            assert!(Uuid::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn advertising_data_has_flags_uuids_and_name_and_must_fit() {
        let d = battery().advertising_data().unwrap();
        assert_eq!(&d[..3], &[2, 1, 6]);
        assert_eq!(&d[3..7], &[3, 0x03, 0x0F, 0x18]);
        assert_eq!(&d[7..9], &[17, 0x07]);
        assert_eq!(d.len(), 25);
        assert_eq!(battery().scan_response().unwrap(), [8, 0x09, b'F', b'i', b'x', b't', b'u', b'r', b'e']);
        let mut p = battery();
        p.name = "n".repeat(30);
        assert!(p.validate().unwrap_err().contains("over 29"));
        p.name = "n".into();
        p.services = (0..2).map(|i| Service { uuid: format!("1234567{i}-1234-5678-1234-56789abcdef0"), ..Default::default() }).collect();
        assert!(p.validate().unwrap_err().contains("over 31"));
    }

    #[test]
    fn validation_names_the_problem() {
        let mut p = battery();
        p.services[0].characteristics[0].properties = vec!["shout".into()];
        assert!(p.validate().unwrap_err().contains("unknown property"));
        let mut p = battery();
        p.services[0].characteristics[0].value = "zz".into();
        assert!(p.validate().is_err());
        let mut p = battery();
        p.advertise.interval_ms = 5;
        assert!(p.validate().unwrap_err().contains("interval_ms"));
        assert!(Peripheral::default().validate().is_err());
        battery().validate().unwrap();
    }

    #[test]
    fn a_central_discovers_services_then_reads_the_battery_level() {
        let mut g = Gatt::new(&battery()).unwrap();
        assert_eq!(g.handle(&[0x02, 0x00, 0x02]), vec![0x03, 247, 0]);
        assert_eq!(g.mtu(), 247);
        // Primary services: the 16-bit one only (the 128-bit one has another length).
        assert_eq!(g.handle(&[0x10, 1, 0, 0xFF, 0xFF, 0x00, 0x28]), vec![0x11, 6, 1, 0, 4, 0, 0x0F, 0x18]);
        assert_eq!(&g.handle(&[0x10, 5, 0, 0xFF, 0xFF, 0x00, 0x28])[..2], &[0x11, 20]);
        assert_eq!(g.handle(&[0x10, 9, 0, 0xFF, 0xFF, 0x00, 0x28]), err(0x10, 9, ERR_NOT_FOUND));
        let h = g.value_handle("2a19").unwrap();
        assert_eq!(h, 3);
        assert_eq!(g.handle(&[0x0A, h as u8, 0]), vec![0x0B, 0x5A]);
        // Read By Type on the characteristic declarations.
        assert_eq!(g.handle(&[0x08, 1, 0, 4, 0, 0x03, 0x28]), vec![0x09, 7, 2, 0, 0x12, 3, 0, 0x19, 0x2A]);
        // Find Information over the first service.
        assert_eq!(g.handle(&[0x04, 1, 0, 4, 0]), vec![0x05, 1, 1, 0, 0x00, 0x28, 2, 0, 0x03, 0x28, 3, 0, 0x19, 0x2A, 4, 0, 0x02, 0x29]);
    }

    #[test]
    fn writes_respect_properties_and_subscriptions_gate_notifications() {
        let mut g = Gatt::new(&battery()).unwrap();
        // The battery characteristic can't be written.
        assert_eq!(g.handle(&[0x12, 3, 0, 1]), err(0x12, 3, ERR_WRITE_NOT_PERMITTED));
        // The write-only one can't be read.
        let w = g.value_handle("2a00").unwrap();
        assert_eq!(g.handle(&[0x12, w as u8, 0, 7, 8]), vec![0x13]);
        assert_eq!(g.handle(&[0x0A, w as u8, 0]), err(0x0A, w, ERR_READ_NOT_PERMITTED));
        assert_eq!(g.handle(&[0x0A, 99, 0]), err(0x0A, 99, ERR_INVALID_HANDLE));
        // A write command answers nothing.
        assert!(g.handle(&[0x52, w as u8, 0, 1]).is_empty());
        // Notifications wait for the CCCD.
        assert_eq!(g.notification(3), None);
        assert_eq!(g.handle(&[0x12, 4, 0, 1, 0]), vec![0x13]);
        assert!(g.set_value(3, &[0x50]));
        assert_eq!(g.notification(3), Some(vec![0x1B, 3, 0, 0x50]));
        assert!(!g.set_value(1, &[0]));
    }

    #[test]
    fn unknown_and_malformed_requests_get_an_error() {
        let mut g = Gatt::new(&battery()).unwrap();
        assert_eq!(g.handle(&[0x20]), err(0x20, 0, ERR_NOT_SUPPORTED));
        assert_eq!(g.handle(&[0x10, 1, 0, 2, 0, 0x03, 0x28]), err(0x10, 1, ERR_UNSUPPORTED_GROUP));
        assert_eq!(g.handle(&[0x08, 0, 0, 2, 0, 0x03, 0x28]), err(0x08, 0, ERR_INVALID_HANDLE));
        assert!(g.handle(&[]).is_empty());
    }
}
