//! Physical Android discovery, the pure half: `adb devices -l` (`host:devices-l`) rows, `adb mdns
//! services` rows, and what kind of transport a serial names (#3348). The callers run adb and hand
//! the text over, so every case tests without a phone.
//!
//! Unknown states are kept as [`State::Other`], never dropped: a device adb lists is one the user
//! can see in `adb devices`.

/// A device's state in adb's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Device,
    Offline,
    /// The phone hasn't accepted this host's RSA key.
    Unauthorized,
    /// The RSA prompt is on screen.
    Authorizing,
    /// adb can't open the USB node (udev rules, plugdev group).
    NoPermissions,
    /// Any other word (`recovery`, `sideload`, `bootloader`, `connecting`, ...).
    Other(String),
}

impl State {
    fn parse(word: &str) -> State {
        match word {
            "device" => State::Device,
            "offline" => State::Offline,
            "unauthorized" => State::Unauthorized,
            "authorizing" => State::Authorizing,
            "no permissions" => State::NoPermissions,
            other => State::Other(other.to_owned()),
        }
    }

    /// adb's word for the state.
    pub fn as_str(&self) -> &str {
        match self {
            State::Device => "device",
            State::Offline => "offline",
            State::Unauthorized => "unauthorized",
            State::Authorizing => "authorizing",
            State::NoPermissions => "no permissions",
            State::Other(s) => s,
        }
    }

    /// What the user can do about a state that blocks use; `None` for a ready or unknown one.
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            State::Unauthorized | State::Authorizing => {
                Some("accept the \"Allow USB debugging?\" RSA prompt on the device, then list again")
            }
            State::Offline => Some("unplug and replug the device, or run `adb reconnect offline`"),
            State::NoPermissions => Some("adb can't open the device: add the user to the plugdev group or fix the udev rules"),
            _ => None,
        }
    }
}

/// How a serial reaches the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// `emulator-5554`.
    Emulator,
    /// `host:port`, adb over TCP (`adb connect`).
    Tcp,
    /// `adb-<serial>-<suffix>._adb-tls-connect._tcp`, wireless debugging found by mDNS.
    Mdns,
    /// Any other serial: a device on a cable.
    Usb,
}

impl Transport {
    /// Classifies a serial.
    pub fn of(serial: &str) -> Transport {
        if serial.strip_prefix("emulator-").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            return Transport::Emulator;
        }
        let service = serial.trim_end_matches('.');
        if service.starts_with("adb-") && service.ends_with(CONNECT_SERVICE) {
            return Transport::Mdns;
        }
        match serial.rsplit_once(':') {
            Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok_and(|p| p > 0) => Transport::Tcp,
            _ => Transport::Usb,
        }
    }

    /// `emulator`, `tcp`, `mdns` or `usb`.
    pub fn as_str(self) -> &'static str {
        match self {
            Transport::Emulator => "emulator",
            Transport::Tcp => "tcp",
            Transport::Mdns => "mdns",
            Transport::Usb => "usb",
        }
    }

    /// Whether the serial is real hardware (everything but an emulator).
    pub fn is_physical(self) -> bool {
        self != Transport::Emulator
    }
}

const CONNECT_SERVICE: &str = "._adb-tls-connect._tcp";

/// One row of `adb devices -l`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub state: State,
    /// Text adb adds after the state (`no permissions (user in plugdev group; ...); see [...]`).
    pub detail: Option<String>,
    /// `usb:1-1`'s bus path.
    pub usb: Option<String>,
    pub product: Option<String>,
    pub model: Option<String>,
    /// `device:` (the device's codename).
    pub device: Option<String>,
    pub transport_id: Option<u32>,
}

impl AdbDevice {
    pub fn transport(&self) -> Transport {
        Transport::of(&self.serial)
    }

    /// The state's hint, when it blocks use.
    pub fn hint(&self) -> Option<&'static str> {
        self.state.hint()
    }
}

/// Parses `adb devices -l` output. The header, blank lines and the server's `* daemon ...` notices
/// are skipped; every other row is kept.
pub fn parse_devices(text: &str) -> Vec<AdbDevice> {
    text.lines().filter_map(parse_row).collect()
}

fn parse_row(line: &str) -> Option<AdbDevice> {
    let line = line.trim();
    if line.is_empty() || line.starts_with("List of devices") || line.starts_with('*') {
        return None;
    }
    let (serial, rest) = line.split_once(char::is_whitespace)?;
    let rest = rest.trim_start();
    let (state, rest) = match rest.strip_prefix("no permissions") {
        Some(after) => (State::NoPermissions, after),
        None => {
            let (word, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            (State::parse(word), after)
        }
    };
    let mut row = AdbDevice {
        serial: serial.to_owned(),
        state,
        detail: None,
        usb: None,
        product: None,
        model: None,
        device: None,
        transport_id: None,
    };
    let mut detail = Vec::new();
    for token in rest.split_whitespace() {
        match token.split_once(':') {
            Some(("usb", v)) => row.usb = Some(v.to_owned()),
            Some(("product", v)) => row.product = Some(v.to_owned()),
            Some(("model", v)) => row.model = Some(v.to_owned()),
            Some(("device", v)) => row.device = Some(v.to_owned()),
            Some(("transport_id", v)) if v.parse::<u32>().is_ok() => row.transport_id = v.parse().ok(),
            _ => detail.push(token),
        }
    }
    if !detail.is_empty() {
        row.detail = Some(detail.join(" "));
    }
    Some(row)
}

/// What an mDNS service offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceKind {
    /// `_adb-tls-connect._tcp`: `adb connect` takes the address.
    Connect,
    /// `_adb-tls-pairing._tcp`: `adb pair` takes the address and the on-screen code.
    Pairing,
    /// Any other type (`_adb._tcp`).
    Other(String),
}

/// One row of `adb mdns services`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdnsService {
    /// `adb-<serial>-<suffix>`.
    pub name: String,
    pub kind: ServiceKind,
    /// `host:port`.
    pub address: String,
}

impl MdnsService {
    /// The device's own serial: the name without `adb-` and the random suffix.
    pub fn device_serial(&self) -> Option<&str> {
        let rest = self.name.strip_prefix("adb-")?;
        let (serial, suffix) = rest.rsplit_once('-')?;
        (!serial.is_empty() && !suffix.is_empty()).then_some(serial)
    }

    /// The serial adb lists the device under once connected: `<name>._adb-tls-connect._tcp`.
    pub fn mdns_serial(&self) -> String {
        format!("{}{CONNECT_SERVICE}", self.name)
    }
}

/// Parses `adb mdns services` output (tab or space separated: name, type, address). The header
/// and blank lines are skipped, and so is a row without all three columns.
pub fn parse_mdns_services(text: &str) -> Vec<MdnsService> {
    text.lines()
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            let (name, kind, address) = (cols.next()?, cols.next()?, cols.next()?);
            if name == "List" || !kind.starts_with('_') {
                return None;
            }
            let kind = match kind.trim_end_matches('.') {
                "_adb-tls-connect._tcp" => ServiceKind::Connect,
                "_adb-tls-pairing._tcp" => ServiceKind::Pairing,
                other => ServiceKind::Other(other.to_owned()),
            };
            Some(MdnsService { name: name.to_owned(), kind, address: address.to_owned() })
        })
        .collect()
}

/// The one `getprop` shell that describes a phone: its API level, model and characteristics, one
/// per line, in that order ([`parse_props`] reads the answer).
pub const PROPS_COMMAND: &str = "getprop ro.build.version.sdk; getprop ro.product.model; getprop ro.build.characteristics";

/// What [`PROPS_COMMAND`] reads from a phone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Props {
    pub api_level: Option<u32>,
    pub model: Option<String>,
    /// `ro.build.characteristics`, comma separated (`tablet,nosdcard`).
    pub characteristics: Vec<String>,
}

impl Props {
    /// The form factor the characteristics name: `tablet`, `watch` and `tv` are what they say,
    /// anything else (`default`, `nosdcard`, empty) a phone.
    pub fn form_factor(&self) -> crate::form_factor::FormFactor {
        use crate::form_factor::FormFactor;
        let has = |word: &str| self.characteristics.iter().any(|c| c == word);
        if has("tablet") {
            FormFactor::Tablet
        } else if has("watch") {
            FormFactor::Watch
        } else if has("tv") {
            FormFactor::Tv
        } else {
            FormFactor::Phone
        }
    }
}

/// Parses [`PROPS_COMMAND`]'s output: three lines, an empty one for a property the phone doesn't
/// set. Carriage returns are dropped.
pub fn parse_props(text: &str) -> Props {
    let mut lines = text.lines().map(|l| l.trim_end_matches('\r').trim());
    let mut next = || lines.next().filter(|l| !l.is_empty());
    let api_level = next().and_then(|l| l.parse().ok());
    let model = next().map(str::to_owned);
    let characteristics = next().map(|l| l.split(',').map(|c| c.trim().to_owned()).filter(|c| !c.is_empty()).collect()).unwrap_or_default();
    Props { api_level, model, characteristics }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "List of devices attached\n\
R58M123ABC             device usb:1-1 product:beyond1 model:SM_G973F device:beyond1 transport_id:3\n\
192.168.1.5:5555       device product:oriole model:Pixel_6 device:oriole transport_id:4\n\
adb-R58M123ABC-aBcDeF._adb-tls-connect._tcp device product:beyond1 model:SM_G973F device:beyond1 transport_id:5\n\
emulator-5554          offline transport_id:1\n\
\n\
ZY22  unauthorized usb:1-3 transport_id:6\n\
AB12  authorizing usb:1-4 transport_id:7\n\
0123456789ABCDEF       no permissions (user in plugdev group; are your udev rules wrong?); see [http://developer.android.com/tools/device.html] usb:1-2 transport_id:8\n\
CD34  recovery usb:1-5 transport_id:9\n";

    #[test]
    fn usb_row_has_every_field() {
        let rows = parse_devices(LIST);
        let usb = &rows[0];
        assert_eq!(usb.serial, "R58M123ABC");
        assert_eq!(usb.state, State::Device);
        assert_eq!(usb.usb.as_deref(), Some("1-1"));
        assert_eq!(usb.product.as_deref(), Some("beyond1"));
        assert_eq!(usb.model.as_deref(), Some("SM_G973F"));
        assert_eq!(usb.device.as_deref(), Some("beyond1"));
        assert_eq!(usb.transport_id, Some(3));
        assert_eq!((usb.transport(), usb.detail.as_deref(), usb.hint()), (Transport::Usb, None, None));
    }

    #[test]
    fn header_and_blank_lines_are_skipped() {
        assert_eq!(parse_devices(LIST).len(), 8);
        assert!(parse_devices("List of devices attached\n\n").is_empty());
        assert!(parse_devices("").is_empty());
        let noisy = "* daemon not running; starting now at tcp:5037\n* daemon started successfully\nList of devices attached\nA1 device\n";
        assert_eq!(parse_devices(noisy).len(), 1);
    }

    #[test]
    fn wifi_and_mdns_rows() {
        let rows = parse_devices(LIST);
        assert_eq!((rows[1].serial.as_str(), rows[1].transport(), rows[1].usb.clone()), ("192.168.1.5:5555", Transport::Tcp, None));
        assert_eq!(rows[2].transport(), Transport::Mdns);
        assert_eq!(rows[2].transport_id, Some(5));
        assert_eq!(rows[3].transport(), Transport::Emulator);
    }

    #[test]
    fn every_state_is_kept() {
        let rows = parse_devices(LIST);
        let states: Vec<_> = rows.iter().map(|r| r.state.clone()).collect();
        assert_eq!(
            states[3..],
            [State::Offline, State::Unauthorized, State::Authorizing, State::NoPermissions, State::Other("recovery".into())]
        );
        assert!(rows[4].hint().is_some_and(|h| h.contains("RSA")));
        assert!(rows[5].hint().is_some_and(|h| h.contains("RSA")));
        assert!(rows[6].hint().is_some_and(|h| h.contains("plugdev")));
        assert_eq!(rows[7].hint(), None);
        assert_eq!(rows[7].state.as_str(), "recovery");
    }

    #[test]
    fn no_permissions_keeps_its_text_and_fields() {
        let r = &parse_devices(LIST)[6];
        assert_eq!(r.serial, "0123456789ABCDEF");
        assert_eq!((r.usb.as_deref(), r.transport_id), (Some("1-2"), Some(8)));
        let d = r.detail.as_deref().expect("detail");
        assert!(d.starts_with("(user in plugdev group; are your udev rules wrong?); see ["), "{d}");
    }

    #[test]
    fn bare_rows_and_unknown_keys() {
        let r = &parse_devices("S1\tdevice\nS2 device future:thing usb:2-2\n")[..];
        assert_eq!(r[0].state, State::Device);
        assert_eq!(r[1].detail.as_deref(), Some("future:thing"));
        assert_eq!(parse_devices("lonely").len(), 0);
    }

    #[test]
    fn fields_in_any_order_parse() {
        let rows = parse_devices("R58M123ABC device transport_id:3 device:beyond1 model:SM_G973F product:beyond1 usb:1-1\n");
        let r = &rows[0];
        assert_eq!((r.serial.as_str(), &r.state), ("R58M123ABC", &State::Device));
        assert_eq!(r.product.as_deref(), Some("beyond1"));
        assert_eq!(r.model.as_deref(), Some("SM_G973F"));
        assert_eq!(r.device.as_deref(), Some("beyond1"));
        assert_eq!((r.transport_id, r.usb.as_deref(), r.detail.as_deref()), (Some(3), Some("1-1"), None));
    }

    #[test]
    fn serials_classify() {
        for (serial, want) in [
            ("emulator-5554", Transport::Emulator),
            ("emulator-", Transport::Usb),
            ("emulator-abc", Transport::Usb),
            ("10.0.0.2:5555", Transport::Tcp),
            ("phone.local:37000", Transport::Tcp),
            ("[fe80::1]:5555", Transport::Tcp),
            ("host:0", Transport::Usb),
            ("host:notaport", Transport::Usb),
            ("adb-R58-xyz._adb-tls-connect._tcp", Transport::Mdns),
            ("adb-R58-xyz._adb-tls-connect._tcp.", Transport::Mdns),
            ("adb-R58-xyz._adb-tls-pairing._tcp", Transport::Usb),
            ("R58M123ABC", Transport::Usb),
        ] {
            assert_eq!(Transport::of(serial), want, "{serial}");
        }
        assert!(!Transport::Emulator.is_physical() && Transport::Mdns.is_physical());
    }

    #[test]
    fn mdns_rows() {
        let text = "List of discovered mdns services\n\
adb-R58M123ABC-aBcDeF\t_adb-tls-connect._tcp\t192.168.1.5:37123\n\
adb-R58M123ABC-xYz _adb-tls-pairing._tcp 192.168.1.5:40001\n\
legacy _adb._tcp 10.0.0.9:5555\n\n";
        let rows = parse_mdns_services(text);
        assert_eq!(rows.len(), 3);
        assert_eq!((rows[0].kind.clone(), rows[0].address.as_str()), (ServiceKind::Connect, "192.168.1.5:37123"));
        assert_eq!(rows[1].kind, ServiceKind::Pairing);
        assert_eq!(rows[2].kind, ServiceKind::Other("_adb._tcp".into()));
        assert_eq!(rows[0].device_serial(), Some("R58M123ABC"));
        assert_eq!(rows[2].device_serial(), None);
        assert_eq!(Transport::of(&rows[0].mdns_serial()), Transport::Mdns);
        assert!(parse_mdns_services("List of discovered mdns services\n").is_empty());
    }

    #[test]
    fn props_read_three_lines() {
        let p = parse_props("34\nPixel 8\nnosdcard\n");
        assert_eq!((p.api_level, p.model.as_deref()), (Some(34), Some("Pixel 8")));
        assert_eq!(p.form_factor(), crate::form_factor::FormFactor::Phone);
        let t = parse_props("34\r\nPixel Tablet\r\ntablet,nosdcard\r\n");
        assert_eq!(t.characteristics, ["tablet", "nosdcard"]);
        assert_eq!(t.form_factor(), crate::form_factor::FormFactor::Tablet);
    }

    #[test]
    fn props_missing_lines_are_none() {
        assert_eq!(parse_props(""), Props::default());
        let p = parse_props("\n\ntablet\n");
        assert_eq!((p.api_level, p.model.as_deref()), (None, None));
        assert_eq!(p.form_factor(), crate::form_factor::FormFactor::Tablet);
        assert_eq!(parse_props("x\nM\n").api_level, None);
    }
}
