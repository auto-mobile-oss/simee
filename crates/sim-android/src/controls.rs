//! The emulator console's hardware controls as typed calls (#160): the battery (`power`), the
//! cellular radio's signal and registration (`gsm signal`, `gsm voice|data`, `gsm status`), calls
//! (`gsm call|accept|busy|hold|cancel`, `gsm list`), incoming SMS (`sms send`), the sensors
//! (`sensor set|get|status`) and a shake (the accelerometer swung and put back).
//!
//! Each command is formatted and its arguments checked here, before the console sees them, and
//! each reply the console prints (`power display`, `gsm status`, `gsm list`, `sensor get`) is
//! read back into a value. emu's console implements every command with stock's syntax.

use std::time::Duration;

use crate::{Device, console};

/// The battery's charge state, as the console's `power status` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatteryStatus {
    Unknown,
    Charging,
    Discharging,
    NotCharging,
    Full,
}

impl BatteryStatus {
    pub const ALL: [BatteryStatus; 5] =
        [BatteryStatus::Unknown, BatteryStatus::Charging, BatteryStatus::Discharging, BatteryStatus::NotCharging, BatteryStatus::Full];

    /// The name `power status` takes.
    pub fn name(self) -> &'static str {
        match self {
            BatteryStatus::Unknown => "unknown",
            BatteryStatus::Charging => "charging",
            BatteryStatus::Discharging => "discharging",
            BatteryStatus::NotCharging => "not-charging",
            BatteryStatus::Full => "full",
        }
    }

    /// The name `power display` prints.
    fn display(self) -> &'static str {
        match self {
            BatteryStatus::Unknown => "Unknown",
            BatteryStatus::Charging => "Charging",
            BatteryStatus::Discharging => "Discharging",
            BatteryStatus::NotCharging => "Not charging",
            BatteryStatus::Full => "Full",
        }
    }

    pub fn parse(name: &str) -> Result<BatteryStatus, String> {
        Self::ALL
            .into_iter()
            .find(|s| s.name() == name)
            .ok_or_else(|| format!("unknown battery status `{name}` ({})", Self::ALL.map(BatteryStatus::name).join(", ")))
    }
}

/// The battery's health, as the console's `power health` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatteryHealth {
    Unknown,
    Good,
    Overheat,
    Dead,
    Overvoltage,
    Failure,
    Cold,
}

impl BatteryHealth {
    pub const ALL: [BatteryHealth; 7] = [
        BatteryHealth::Unknown,
        BatteryHealth::Good,
        BatteryHealth::Overheat,
        BatteryHealth::Dead,
        BatteryHealth::Overvoltage,
        BatteryHealth::Failure,
        BatteryHealth::Cold,
    ];

    /// The name `power health` takes.
    pub fn name(self) -> &'static str {
        match self {
            BatteryHealth::Unknown => "unknown",
            BatteryHealth::Good => "good",
            BatteryHealth::Overheat => "overheat",
            BatteryHealth::Dead => "dead",
            BatteryHealth::Overvoltage => "overvoltage",
            BatteryHealth::Failure => "failure",
            BatteryHealth::Cold => "cold",
        }
    }

    /// The name `power display` prints.
    fn display(self) -> &'static str {
        match self {
            BatteryHealth::Failure => "Unspecified failure",
            BatteryHealth::Unknown => "Unknown",
            BatteryHealth::Good => "Good",
            BatteryHealth::Overheat => "Overheat",
            BatteryHealth::Dead => "Dead",
            BatteryHealth::Overvoltage => "Overvoltage",
            BatteryHealth::Cold => "Cold",
        }
    }

    pub fn parse(name: &str) -> Result<BatteryHealth, String> {
        Self::ALL
            .into_iter()
            .find(|h| h.name() == name)
            .ok_or_else(|| format!("unknown battery health `{name}` ({})", Self::ALL.map(BatteryHealth::name).join(", ")))
    }
}

/// The battery as `power display` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    /// Charge, 0 to 100 percent.
    pub level: u32,
    /// Whether the charger (AC) is plugged in.
    pub ac: bool,
    pub status: BatteryStatus,
    pub health: BatteryHealth,
    pub present: bool,
}

impl Battery {
    /// Reads `power display`'s lines: `AC: online`, `status: Charging`, `health: Good`,
    /// `present: true`, `capacity: 50`.
    pub fn parse(lines: &[String]) -> Result<Battery, String> {
        let field = |key: &str| {
            lines
                .iter()
                .find_map(|l| l.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case(key)).map(|(_, v)| v.trim()))
                .ok_or_else(|| format!("`power display` has no `{key}` line: {lines:?}"))
        };
        let ac = match field("AC")? {
            "online" => true,
            "offline" => false,
            other => return Err(format!("`power display` says AC is `{other}`")),
        };
        let status = field("status")?;
        let status = BatteryStatus::ALL
            .into_iter()
            .find(|s| s.display() == status)
            .ok_or_else(|| format!("`power display` says the status is `{status}`"))?;
        let health = field("health")?;
        let health = BatteryHealth::ALL
            .into_iter()
            .find(|h| h.display() == health)
            .ok_or_else(|| format!("`power display` says the health is `{health}`"))?;
        let present = field("present")? == "true";
        let level = field("capacity")?;
        let level = level.parse().map_err(|_| format!("`power display` says the capacity is `{level}`"))?;
        Ok(Battery { level, ac, status, health, present })
    }
}

/// What to change on the battery; `None` leaves that part as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BatteryChange {
    pub level: Option<u32>,
    pub ac: Option<bool>,
    pub status: Option<BatteryStatus>,
    pub health: Option<BatteryHealth>,
    pub present: Option<bool>,
}

impl BatteryChange {
    /// Plugged in and charging, or unplugged and discharging: what a charger cable does.
    pub fn charging(on: bool) -> BatteryChange {
        let status = if on { BatteryStatus::Charging } else { BatteryStatus::Discharging };
        BatteryChange { ac: Some(on), status: Some(status), ..BatteryChange::default() }
    }

    /// The `power` commands, in a fixed order (AC before status, as a charger plugs in first).
    pub fn commands(&self) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        if let Some(ac) = self.ac {
            out.push(format!("power ac {}", if ac { "on" } else { "off" }));
        }
        if let Some(status) = self.status {
            out.push(format!("power status {}", status.name()));
        }
        if let Some(health) = self.health {
            out.push(format!("power health {}", health.name()));
        }
        if let Some(present) = self.present {
            out.push(format!("power present {present}"));
        }
        if let Some(level) = self.level {
            if level > 100 {
                return Err(format!("battery level {level} is past 100 percent"));
            }
            out.push(format!("power capacity {level}"));
        }
        Ok(out)
    }
}

/// A cellular registration state, as `gsm voice|data` take it and `gsm status` prints it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Registration {
    Home,
    Roaming,
    Searching,
    Denied,
    Unregistered,
}

impl Registration {
    pub const ALL: [Registration; 5] =
        [Registration::Home, Registration::Roaming, Registration::Searching, Registration::Denied, Registration::Unregistered];

    pub fn name(self) -> &'static str {
        match self {
            Registration::Home => "home",
            Registration::Roaming => "roaming",
            Registration::Searching => "searching",
            Registration::Denied => "denied",
            Registration::Unregistered => "unregistered",
        }
    }

    /// A state by its name; stock's `on` and `off` are `home` and `unregistered`.
    pub fn parse(name: &str) -> Result<Registration, String> {
        match name {
            "on" => Ok(Registration::Home),
            "off" => Ok(Registration::Unregistered),
            _ => Self::ALL
                .into_iter()
                .find(|r| r.name() == name)
                .ok_or_else(|| format!("unknown registration `{name}` ({})", Self::ALL.map(Registration::name).join(", "))),
        }
    }
}

/// The radio's registrations as `gsm status` reports them; `None` for a state it calls unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cellular {
    pub voice: Option<Registration>,
    pub data: Option<Registration>,
}

impl Cellular {
    /// Reads `gsm voice state: home` and `gsm data state:  home`.
    pub fn parse(lines: &[String]) -> Result<Cellular, String> {
        let state = |which: &str| -> Result<Option<Registration>, String> {
            let line = lines
                .iter()
                .find_map(|l| l.trim().strip_prefix(&format!("gsm {which} state:")))
                .ok_or_else(|| format!("`gsm status` has no {which} state: {lines:?}"))?;
            Ok(Registration::parse(line.trim()).ok())
        };
        Ok(Cellular { voice: state("voice")?, data: state("data")? })
    }
}

/// What to change on the cellular radio; `None` leaves that part as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CellularChange {
    /// Signal strength, TS 27.007's rssi: 0 (-113 dBm or less) to 31 (-51 dBm or more).
    pub rssi: Option<u8>,
    pub voice: Option<Registration>,
    pub data: Option<Registration>,
}

impl CellularChange {
    pub fn commands(&self) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        if let Some(voice) = self.voice {
            out.push(format!("gsm voice {}", voice.name()));
        }
        if let Some(data) = self.data {
            out.push(format!("gsm data {}", data.name()));
        }
        if let Some(rssi) = self.rssi {
            if rssi > 31 {
                return Err(format!("rssi {rssi} is past 31 (-51 dBm, full signal)"));
            }
            out.push(format!("gsm signal {rssi}"));
        }
        Ok(out)
    }
}

/// What a call's far end does: `gsm <action> <number>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallAction {
    /// The number calls the device: it rings.
    Incoming,
    /// The far end answers the device's outgoing call, or takes a held call off hold.
    Accept,
    /// The far end is busy (an outgoing call).
    Busy,
    /// The far end puts the call on hold.
    Hold,
    /// The far end hangs up (or the incoming call stops ringing).
    Cancel,
}

impl CallAction {
    pub const ALL: [CallAction; 5] = [CallAction::Incoming, CallAction::Accept, CallAction::Busy, CallAction::Hold, CallAction::Cancel];

    pub fn name(self) -> &'static str {
        match self {
            CallAction::Incoming => "incoming",
            CallAction::Accept => "accept",
            CallAction::Busy => "busy",
            CallAction::Hold => "hold",
            CallAction::Cancel => "cancel",
        }
    }

    pub fn parse(name: &str) -> Result<CallAction, String> {
        Self::ALL
            .into_iter()
            .find(|a| a.name() == name)
            .ok_or_else(|| format!("unknown call action `{name}` ({})", Self::ALL.map(CallAction::name).join(", ")))
    }

    /// The console command, the number checked as the modem checks it.
    pub fn command(self, number: &str) -> Result<String, String> {
        check_number(number)?;
        let verb = match self {
            CallAction::Incoming => "call",
            other => other.name(),
        };
        check_command(format!("gsm {verb} {number}"))
    }
}

/// The longest console command simee sends from a typed control, in bytes. The stock console
/// starts a new line after 4095 bytes of one, so a longer text would run its remainder as a
/// command of its own; an SMS part is at most 160 characters, and this leaves room for the rest.
pub const MAX_COMMAND: usize = 1024;

/// Refuses a console command with a control character or a line too long for one: see
/// [`MAX_COMMAND`]. Every typed control's formatted line goes through it.
pub fn check_command(command: String) -> Result<String, String> {
    if command.chars().any(char::is_control) {
        return Err(
            "the console command has a control character (a line break, CR, NUL, tab, ESC): the console reads those as separators".into()
        );
    }
    if command.len() > MAX_COMMAND {
        return Err(format!("the console command is {} bytes, over the {MAX_COMMAND} one line may carry", command.len()));
    }
    Ok(command)
}

/// A phone number as the modem takes one: digits, `*` and `#`, after an optional `+`, at most 40.
pub fn check_number(number: &str) -> Result<(), String> {
    let digits = number.strip_prefix('+').unwrap_or(number);
    if digits.is_empty() || digits.len() > 40 || !digits.bytes().all(|b| b.is_ascii_digit() || b == b'*' || b == b'#') {
        return Err(format!("bad phone number `{number}`: digits, * and # after an optional +, at most 40"));
    }
    Ok(())
}

/// One call as `gsm list` prints it: `inbound from 5551234   : incoming`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// `inbound` or `outbound`.
    pub direction: String,
    pub number: String,
    /// `incoming`, `waiting`, `active`, `held`, `ringing` (the far end of an outgoing call) or
    /// `unknown` (dialing).
    pub state: String,
}

impl Call {
    pub fn parse_list(lines: &[String]) -> Result<Vec<Call>, String> {
        lines
            .iter()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let bad = || format!("`gsm list` line `{l}` isn't `<inbound from|outbound to> <number> : <state>`");
                let (left, state) = l.rsplit_once(':').ok_or_else(bad)?;
                let mut words = left.split_whitespace();
                let direction = match (words.next(), words.next()) {
                    (Some("inbound"), Some("from")) => "inbound",
                    (Some("outbound"), Some("to")) => "outbound",
                    _ => return Err(bad()),
                };
                let number = words.next().ok_or_else(bad)?;
                Ok(Call { direction: direction.to_owned(), number: number.to_owned(), state: state.trim().to_owned() })
            })
            .collect()
    }
}

/// What `sms` did besides delivering the SMS.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SmsSent {
    /// The device still had the golden's marker ([`emu_avd::golden::MESSAGES_OFF_MARKER`]: a golden
    /// clone keeps Google Messages off until its first SMS) and this call turned Messages back on,
    /// made it the SMS app when no app held that role, and waited for its process to start cold
    /// after the SMS: why the call took longer.
    pub messages_started: bool,
    /// Why Messages, turned back on, wasn't made the SMS app: another app holds the role (it keeps
    /// it), or the image is API 28 or older (no `cmd role`).
    pub messages_note: Option<String>,
    /// Why Messages' state couldn't be checked (no adb, adb failed or took too long): the SMS went
    /// to the console anyway, and a Messages that is off doesn't show it.
    pub messages_unchecked: Option<String>,
}

/// The guest line `sms` runs before each SMS. Only where the golden's marker
/// ([`emu_avd::golden::MESSAGES_OFF_MARKER`]) is does it change anything: it turns Google Messages
/// on for user 0 and, when no app holds the SMS role, gives it to Messages (turning Messages off
/// took the role away, and turning it on doesn't give it back at once: API 36, 2026-12-11), then
/// removes the marker and prints `@started`. An app that holds the role keeps it (`@held <app>`);
/// API 28 and older have no `cmd role` (`@norole`). With no marker it prints `@on` and touches
/// nothing, whatever Messages' state: someone else turned it off.
///
/// Each step is idempotent and the marker goes last, so two first SMSs at once are safe: the
/// second either finds the marker and repeats the steps, or finds none because the first is done
/// (it never sends while Messages is half back). The role is checked and added in this one shell.
pub fn messages_on_line() -> String {
    let (m, p) = (emu_avd::golden::MESSAGES_OFF_MARKER, emu_avd::golden::MESSAGES);
    format!(
        "m={m}; p={p}; r=android.app.role.SMS; if [ ! -e $m ]; then echo @on; elif pm enable --user 0 $p; then \
         if [ \"$(getprop ro.build.version.sdk)\" -le 28 ]; then echo @norole; else h=$(cmd role get-role-holders --user 0 $r); \
         if [ -z \"$h\" ]; then cmd role add-role-holder --user 0 $r $p || exit 1; elif [ \"$h\" != $p ]; then echo \"@held $h\"; fi; fi; \
         rm -f $m && echo @started; fi"
    )
}

/// What [`messages_on_line`] printed: whether it turned Messages on, and why it didn't make it the
/// SMS app; Err with the output when it said neither `@started` nor `@on` (the package manager or
/// the role failed: the marker stays, so the next SMS tries again).
pub fn messages_turned_on(out: &str) -> Result<(bool, Option<String>), String> {
    let lines = || out.lines().map(str::trim);
    if lines().any(|l| l == "@started") {
        let note = lines().find_map(|l| {
            if l == "@norole" {
                Some("API 28 and older have no `cmd role`: Google Messages is on, not made the SMS app".to_owned())
            } else {
                l.strip_prefix("@held ").map(|h| format!("{} holds the SMS role and keeps it", h.trim()))
            }
        });
        Ok((true, note))
    } else if lines().any(|l| l == "@on") {
        Ok((false, None))
    } else {
        Err(format!("couldn't turn Google Messages back on: {}", out.trim()))
    }
}

/// The guest line that waits (at most 15 s) for Messages' process after the first SMS: `@up`, or
/// `@down` when it never started.
pub fn messages_up_line() -> String {
    format!(
        "n=0; while [ $n -lt 30 ]; do pidof {} >/dev/null && {{ echo @up; exit 0; }}; sleep 0.5; n=$((n+1)); done; echo @down",
        emu_avd::golden::MESSAGES
    )
}

/// The longest [`messages_up_line`] may take on the host's side: the guest's own 15 s wait, and
/// adb's. [`messages_on_line`] runs before every SMS, which waits for it, so it gets adb's
/// `query` deadline (10 s): a hung adb can't hold the SMS longer.
const MESSAGES_UP_LIMIT: Duration = Duration::from_secs(30);

/// `sms send <from> <text>`. The sender is a number (as [`check_number`], at most 20) or a name
/// of at most 11 letters and digits (an alphanumeric sender, such as a bank's). The console reads
/// a line, so the text has no line breaks, and its runs of spaces arrive as one space.
pub fn sms_command(from: &str, text: &str) -> Result<String, String> {
    let numeric = check_number(from).is_ok();
    let named = !from.is_empty() && from.len() <= 11 && from.bytes().all(|b| b.is_ascii_alphanumeric());
    if !(numeric && from.len() <= 20 || named) {
        return Err(format!(
            "bad SMS sender `{from}`: a phone number of at most 20 characters, or a name of at most 11 letters and digits"
        ));
    }
    if text.trim().is_empty() {
        return Err("the SMS text is empty".into());
    }
    if text.contains(['\r', '\n']) {
        return Err("the SMS text has a line break, which the console can't carry: send each line as its own SMS".into());
    }
    if text.chars().any(char::is_control) {
        return Err("the SMS text has a control character (NUL, tab, ESC, ...), which the console can't carry".into());
    }
    let line = format!("sms send {from} {}", text.split_whitespace().collect::<Vec<_>>().join(" "));
    if line.len() > MAX_COMMAND {
        return Err(format!(
            "the SMS is {} bytes on the console line, over the {MAX_COMMAND} one line may carry: shorten the text (an SMS part is 160 characters)",
            line.len()
        ));
    }
    check_command(line)
}

/// The sensors the console sets, with how many values each takes (emu's and stock's console
/// spellings; `magnetic-field` is stock's name for `magnetic`).
pub fn sensor_values(name: &str) -> Option<usize> {
    sim_core::goldfish::sensor_values(protocol_name(name))
}

/// What sensor `name` (a console spelling) reads on a device that has just booted.
pub fn sensor_default(name: &str) -> Option<&'static [f64]> {
    sim_core::goldfish::sensor_default(protocol_name(name))
}

fn protocol_name(name: &str) -> &str {
    match name {
        "magnetic-field" => "magnetic",
        "magnetic-field-uncalibrated" => "magnetic-uncalibrated",
        other => other,
    }
}

/// `sensor set <name> <v:v:v>`, the count checked against the sensor's.
pub fn sensor_set_command(name: &str, values: &[f64]) -> Result<String, String> {
    let want = sensor_values(name).ok_or_else(|| format!("unknown sensor `{name}` ({})", sim_core::goldfish::SENSORS.join(", ")))?;
    if values.len() != want {
        return Err(format!("sensor `{name}` takes {want} value{}, not {}", if want == 1 { "" } else { "s" }, values.len()));
    }
    if let Some(v) = values.iter().find(|v| !v.is_finite()) {
        return Err(format!("sensor value {v} isn't a finite number"));
    }
    check_command(format!("sensor set {name} {}", values.iter().map(f64::to_string).collect::<Vec<_>>().join(":")))
}

/// Reads `sensor get`'s `acceleration = 0:9.80665:0`.
pub fn parse_sensor(name: &str, lines: &[String]) -> Result<Vec<f64>, String> {
    let values = lines
        .iter()
        .find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == name).map(|(_, v)| v.trim()))
        .ok_or_else(|| format!("`sensor get {name}` answered {lines:?}"))?;
    values.split(':').map(|v| v.trim().parse::<f64>().map_err(|_| format!("`sensor get {name}` value `{v}` isn't a number"))).collect()
}

/// Reads `sensor status`'s `acceleration: enabled.` lines: the sensors the device has.
pub fn parse_sensor_status(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|l| l.split_once(':').filter(|(_, s)| s.trim().starts_with("enabled")).map(|(n, _)| n.trim().to_owned()))
        .collect()
}

/// How a shake moves the accelerometer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shake {
    pub duration: Duration,
    /// How far each swing pushes the acceleration along the device's x axis, m/s².
    pub intensity: f64,
}

/// Each swing lasts this long: under the 60 ms most shake detectors allow between samples, and
/// longer than the guest's sensor period at the rates they register for (`SENSOR_DELAY_GAME`, 20 ms).
pub const SHAKE_SWING: Duration = Duration::from_millis(50);

impl Shake {
    pub const DEFAULT: Shake = Shake { duration: Duration::from_millis(1000), intensity: 30.0 };

    /// The accelerations to set, one per [`SHAKE_SWING`], from `rest` (what the accelerometer
    /// reads now, put back after them): x swings `intensity` each way, at least two swings.
    pub fn plan(&self, rest: [f64; 3]) -> Result<Vec<[f64; 3]>, String> {
        if !(self.intensity.is_finite() && self.intensity > 0.0 && self.intensity <= 1000.0) {
            return Err(format!("shake intensity {} must be above 0 and at most 1000 m/s²", self.intensity));
        }
        if self.duration > Duration::from_secs(60) {
            return Err("a shake lasts at most 60 s (60000 ms)".into());
        }
        let swings = (self.duration.as_millis() / SHAKE_SWING.as_millis()).max(2) as usize;
        Ok((0..swings)
            .map(|i| {
                let push = if i % 2 == 0 { self.intensity } else { -self.intensity };
                [rest[0] + push, rest[1], rest[2]]
            })
            .collect())
    }
}

impl Device {
    /// Applies `change` to the battery, then reads it back (`power display`).
    pub fn battery(&self, change: &BatteryChange) -> Result<Battery, String> {
        let mut commands = change.commands()?;
        commands.push("power display".into());
        Battery::parse(&self.console(&commands)?)
    }

    /// Applies `change` to the cellular radio, then reads its registrations back (`gsm status`).
    pub fn cellular(&self, change: &CellularChange) -> Result<Cellular, String> {
        let mut commands = change.commands()?;
        commands.push("gsm status".into());
        Cellular::parse(&self.console(&commands)?)
    }

    /// Does `action` with the call to or from `number` (none: only lists), then lists the calls.
    pub fn phone_call(&self, action: Option<(CallAction, &str)>) -> Result<Vec<Call>, String> {
        let mut commands = Vec::new();
        if let Some((action, number)) = action {
            commands.push(action.command(number)?);
        }
        commands.push("gsm list".into());
        Call::parse_list(&self.console(&commands)?)
    }

    /// Delivers an SMS from `from` to the device. A golden clone keeps Google Messages off
    /// ([`emu_avd::golden::MESSAGES`]): the first SMS turns it back on first (over `android`'s
    /// adb), and waits for it to start cold after the SMS (see [`SmsSent`], [`messages_on_line`]).
    pub fn sms(&self, android: &crate::Android, from: &str, text: &str) -> Result<SmsSent, String> {
        let line = sms_command(from, text)?;
        let adb = self.adb(android);
        let checked = adb.as_ref().map_err(String::clone).and_then(|adb| {
            let out = adb.run(&["shell", &messages_on_line()], adb.deadlines.query)?.1;
            messages_turned_on(&out).map(|on| (adb, on))
        });
        self.console(&[line])?;
        match checked {
            Ok((adb, (started, note))) => {
                if started {
                    // The SMS starts Messages cold; whether it came up in time changes nothing for
                    // the caller, which has its SMS either way.
                    let _ = adb.run(&["shell", &messages_up_line()], MESSAGES_UP_LIMIT);
                }
                Ok(SmsSent { messages_started: started, messages_note: note, messages_unchecked: None })
            }
            Err(why) => Ok(SmsSent { messages_unchecked: Some(why), ..SmsSent::default() }),
        }
    }

    /// Sets sensor `name` to `values` (none: only reads) and reads it back.
    pub fn sensor(&self, name: &str, values: Option<&[f64]>) -> Result<Vec<f64>, String> {
        let mut commands = Vec::new();
        match values {
            Some(v) => commands.push(sensor_set_command(name, v)?),
            None if sensor_values(name).is_none() => {
                return Err(format!("unknown sensor `{name}` ({})", sim_core::goldfish::SENSORS.join(", ")));
            }
            None => {}
        }
        commands.push(format!("sensor get {name}"));
        parse_sensor(name, &self.console(&commands)?)
    }

    /// The sensors the device has (`sensor status`).
    pub fn sensors(&self) -> Result<Vec<String>, String> {
        Ok(parse_sensor_status(&self.console(&["sensor status".to_owned()])?))
    }

    /// Shakes the device: the accelerometer swings along x for `shake.duration`, over one console
    /// session, then reads what it read before. `canceled` is asked before each swing; true stops
    /// the shake with an error. The rest value is put back whatever happens (a failed swing, a
    /// cancel), over a fresh console connection when the session itself failed; a restore that
    /// fails too is part of the error.
    pub fn shake(&self, shake: &Shake, canceled: &dyn Fn() -> bool) -> Result<(), String> {
        let port = self.running()?.console_port;
        let mut session = console::Session::open(port)?;
        let rest = parse_sensor("acceleration", &session.command("sensor get acceleration")?)?;
        let rest: [f64; 3] = rest.try_into().map_err(|v: Vec<f64>| format!("the accelerometer reads {} values, not 3", v.len()))?;
        let swings = shake.plan(rest)?;
        let restore = sensor_set_command("acceleration", &rest)?;
        let mut result = Ok(());
        for a in &swings {
            if canceled() {
                result = Err("canceled: shake was canceled".to_owned());
                break;
            }
            result = session.command(&sensor_set_command("acceleration", a)?).map(drop);
            if result.is_err() {
                break;
            }
            std::thread::sleep(SHAKE_SWING);
        }
        let mut restored = session.command(&restore).map(drop);
        if restored.is_err() {
            drop(session);
            restored = console::send(port, std::slice::from_ref(&restore)).map(drop);
        }
        match (result, restored) {
            (Ok(()), Ok(())) => Ok(()),
            (Ok(()), Err(e)) => Err(format!("the shake ran, but putting the accelerometer back failed: {e}")),
            (Err(e), Ok(())) => Err(e),
            (Err(e), Err(r)) => Err(format!("{e}; and putting the accelerometer back failed: {r}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &[&str]) -> Vec<String> {
        s.iter().map(|l| (*l).to_owned()).collect()
    }

    #[test]
    fn battery_changes_become_power_commands() {
        let all = BatteryChange {
            level: Some(42),
            ac: Some(false),
            status: Some(BatteryStatus::NotCharging),
            health: Some(BatteryHealth::Overheat),
            present: Some(true),
        };
        assert_eq!(
            all.commands().expect("commands"),
            ["power ac off", "power status not-charging", "power health overheat", "power present true", "power capacity 42"]
        );
        assert_eq!(BatteryChange::charging(true).commands().expect("on"), ["power ac on", "power status charging"]);
        assert_eq!(BatteryChange::charging(false).commands().expect("off"), ["power ac off", "power status discharging"]);
        assert!(BatteryChange::default().commands().expect("nothing").is_empty());
        let err = BatteryChange { level: Some(101), ..BatteryChange::default() }.commands().expect_err("101");
        assert!(err.contains("past 100"), "{err}");
    }

    #[test]
    fn battery_names_parse_and_refuse_with_the_choices() {
        for s in BatteryStatus::ALL {
            assert_eq!(BatteryStatus::parse(s.name()), Ok(s));
        }
        for h in BatteryHealth::ALL {
            assert_eq!(BatteryHealth::parse(h.name()), Ok(h));
        }
        assert!(BatteryStatus::parse("Charging").expect_err("case").contains("unknown, charging, discharging, not-charging, full"));
        assert!(BatteryHealth::parse("ok").expect_err("ok").contains("good"));
    }

    #[test]
    fn power_display_reads_back_as_emu_prints_it() {
        let shown = lines(&["AC: online", "status: Not charging", "health: Unspecified failure", "present: false", "capacity: 7"]);
        assert_eq!(
            Battery::parse(&shown),
            Ok(Battery { level: 7, ac: true, status: BatteryStatus::NotCharging, health: BatteryHealth::Failure, present: false })
        );
        // Every name emu prints reads back.
        for s in BatteryStatus::ALL {
            for h in BatteryHealth::ALL {
                let shown = lines(&["AC: offline", &format!("status: {}", s.display()), &format!("health: {}", h.display())]);
                let mut shown = shown;
                shown.extend(lines(&["present: true", "capacity: 100"]));
                let b = Battery::parse(&shown).expect("parses");
                assert_eq!((b.status, b.health, b.ac, b.level), (s, h, false, 100));
            }
        }
        assert!(Battery::parse(&lines(&["AC: online"])).expect_err("short").contains("no `status` line"));
        assert!(Battery::parse(&lines(&["AC: maybe"])).expect_err("ac").contains("AC is `maybe`"));
    }

    #[test]
    fn cellular_changes_and_status() {
        let change = CellularChange { rssi: Some(10), voice: Some(Registration::Roaming), data: Some(Registration::Unregistered) };
        assert_eq!(change.commands().expect("commands"), ["gsm voice roaming", "gsm data unregistered", "gsm signal 10"]);
        assert!(CellularChange { rssi: Some(32), ..Default::default() }.commands().expect_err("32").contains("past 31"));
        assert_eq!(Registration::parse("off"), Ok(Registration::Unregistered));
        assert_eq!(Registration::parse("on"), Ok(Registration::Home));
        assert!(Registration::parse("lost").expect_err("lost").contains("home, roaming, searching, denied, unregistered"));
        let status = lines(&["gsm voice state: home", "gsm data state:  searching"]);
        assert_eq!(Cellular::parse(&status), Ok(Cellular { voice: Some(Registration::Home), data: Some(Registration::Searching) }));
        let unknown = lines(&["gsm voice state: <unknown>", "gsm data state:  denied"]);
        assert_eq!(Cellular::parse(&unknown), Ok(Cellular { voice: None, data: Some(Registration::Denied) }));
        assert!(Cellular::parse(&lines(&["gsm voice state: home"])).expect_err("no data").contains("no data state"));
    }

    #[test]
    fn calls_are_formatted_and_numbers_checked_as_the_modem_does() {
        assert_eq!(CallAction::Incoming.command("+15551234567"), Ok("gsm call +15551234567".into()));
        assert_eq!(CallAction::Accept.command("5551234"), Ok("gsm accept 5551234".into()));
        assert_eq!(CallAction::Busy.command("*21#"), Ok("gsm busy *21#".into()));
        assert_eq!(CallAction::Hold.command("1"), Ok("gsm hold 1".into()));
        assert_eq!(CallAction::Cancel.command("1"), Ok("gsm cancel 1".into()));
        for bad in ["", "+", "555-1234", "555 1234", "abc", &"1".repeat(41)] {
            assert!(CallAction::Incoming.command(bad).expect_err(bad).contains("bad phone number"), "{bad}");
        }
        assert!(check_number(&format!("+{}", "1".repeat(40))).is_ok());
        assert!(CallAction::parse("ring").expect_err("ring").contains("incoming, accept, busy, hold, cancel"));
    }

    #[test]
    fn gsm_list_reads_back() {
        let listed = lines(&["inbound from 5551234    : incoming", "outbound to  15550000   : ringing", ""]);
        assert_eq!(
            Call::parse_list(&listed),
            Ok(vec![
                Call { direction: "inbound".into(), number: "5551234".into(), state: "incoming".into() },
                Call { direction: "outbound".into(), number: "15550000".into(), state: "ringing".into() },
            ])
        );
        assert_eq!(Call::parse_list(&[]), Ok(vec![]));
        assert!(Call::parse_list(&lines(&["sideways 1 : x"])).expect_err("bad").contains("isn't"));
    }

    #[test]
    fn sms_senders_and_texts() {
        assert_eq!(sms_command("+15551234567", "Your  code   is 1234"), Ok("sms send +15551234567 Your code is 1234".into()));
        assert_eq!(sms_command("MyBank", "hi"), Ok("sms send MyBank hi".into()));
        for bad in ["", "My Bank", "VeryLongBankName", "+", &"1".repeat(21)] {
            assert!(sms_command(bad, "hi").expect_err(bad).contains("bad SMS sender"), "{bad}");
        }
        assert!(sms_command("1", " ").expect_err("empty").contains("empty"));
        assert!(sms_command("1", "a\nb").expect_err("newline").contains("line break"));
    }

    #[test]
    fn sms_refuses_control_characters_and_lines_past_the_cap() {
        for c in ['\0', '\x1b', '\t', '\r', '\x7f', '\u{85}', '\u{9f}'] {
            let text = format!("a{c}b");
            assert!(sms_command("1", &text).is_err(), "{c:?}");
        }
        // The exploit: a text that fills the console's 4095-byte line, then `kill`.
        let exploit = format!("{}kill", "a".repeat(4084));
        assert!(sms_command("1", &exploit).expect_err("4084").contains("over the 1024"));
        let exact = "a".repeat(MAX_COMMAND - "sms send 1 ".len());
        assert_eq!(sms_command("1", &exact).expect("at the cap").len(), MAX_COMMAND);
        assert!(sms_command("1", &format!("{exact}a")).is_err());
        assert!(check_command("a\0b".into()).is_err());
        assert!(check_command("x".repeat(MAX_COMMAND + 1)).is_err());
        // The longest a sensor line formats to fits.
        let big = sensor_set_command("acceleration", &[f64::MAX, f64::MIN, f64::MAX]).expect("max values");
        assert!(big.len() <= MAX_COMMAND, "{}", big.len());
        assert!(CallAction::Incoming.command(&"1".repeat(40)).is_ok());
    }

    #[test]
    fn sensors_take_their_value_counts() {
        assert_eq!(sensor_set_command("acceleration", &[0.0, 9.8, 0.5]), Ok("sensor set acceleration 0:9.8:0.5".into()));
        assert_eq!(sensor_set_command("light", &[1200.0]), Ok("sensor set light 1200".into()));
        assert_eq!(sensor_set_command("rgbc-light", &[1.0, 2.0, 3.0, 4.0]), Ok("sensor set rgbc-light 1:2:3:4".into()));
        assert_eq!(sensor_set_command("magnetic-field", &[1.0, 2.0, 3.0]), Ok("sensor set magnetic-field 1:2:3".into()));
        assert!(sensor_set_command("proximity", &[1.0, 2.0]).expect_err("count").contains("takes 1 value, not 2"));
        assert!(sensor_set_command("gyroscope", &[1.0]).expect_err("count").contains("takes 3 values, not 1"));
        assert!(sensor_set_command("smell", &[1.0]).expect_err("name").contains("unknown sensor `smell` (acceleration, gyroscope"));
        assert!(sensor_set_command("light", &[f64::NAN]).expect_err("nan").contains("finite"));
        for name in sim_core::goldfish::SENSORS {
            assert_eq!(sensor_default(name).map(<[f64]>::len), sensor_values(name), "{name}");
            assert!(sensor_values(name).is_some(), "{name}");
        }
        assert_eq!(parse_sensor("acceleration", &lines(&["acceleration = 0:9.80665:0"])), Ok(vec![0.0, 9.80665, 0.0]));
        assert!(parse_sensor("light", &lines(&["acceleration = 1"])).is_err());
        let status = lines(&["acceleration: enabled.", "gyroscope: enabled.", "light: disabled."]);
        assert_eq!(parse_sensor_status(&status), ["acceleration", "gyroscope"]);
    }

    #[test]
    fn a_shake_swings_x_both_ways_around_rest() {
        let rest = [0.0, 9.8, 0.0];
        let plan = Shake::DEFAULT.plan(rest).expect("plan");
        assert_eq!(plan.len(), 20, "1 s of 50 ms swings");
        assert_eq!(plan[0], [30.0, 9.8, 0.0]);
        assert_eq!(plan[1], [-30.0, 9.8, 0.0]);
        let short = Shake { duration: Duration::from_millis(10), intensity: 5.0 }.plan([1.0, 2.0, 3.0]).expect("short");
        assert_eq!(short, [[6.0, 2.0, 3.0], [-4.0, 2.0, 3.0]], "at least one swing each way");
        for intensity in [0.0, -1.0, 1001.0, f64::INFINITY] {
            assert!(Shake { intensity, ..Shake::DEFAULT }.plan(rest).is_err(), "{intensity}");
        }
        assert!(Shake { duration: Duration::from_secs(61), ..Shake::DEFAULT }.plan(rest).expect_err("long").contains("60 s"));
    }

    #[test]
    fn the_first_sms_turns_messages_on_only_where_the_golden_left_its_marker() {
        let on = messages_on_line();
        let (m, p) = (emu_avd::golden::MESSAGES_OFF_MARKER, emu_avd::golden::MESSAGES);
        assert!(on.starts_with(&format!("m={m}; p={p}; r=android.app.role.SMS; if [ ! -e $m ]; then echo @on; ")), "{on}");
        // The role is added only when nobody holds it, and the marker goes last.
        assert!(on.contains("if [ -z \"$h\" ]; then cmd role add-role-holder --user 0 $r $p || exit 1;"), "{on}");
        assert!(on.ends_with("rm -f $m && echo @started; fi"), "{on}");
        assert!(!on.contains('\n'), "one line: {on:?}");
        assert_eq!(messages_turned_on("Package com.google.android.apps.messaging new state: enabled\n@started\n"), Ok((true, None)));
        assert_eq!(messages_turned_on("@on\n"), Ok((false, None)));
        let (started, held) = messages_turned_on("@held com.example.sms\n@started\n").expect("held");
        assert!(started && held.is_some_and(|n| n.contains("com.example.sms holds")));
        let (started, old) = messages_turned_on("@norole\n@started\n").expect("API 28");
        assert!(started && old.is_some_and(|n| n.contains("API 28")));
        let err = messages_turned_on("Error: java.lang.SecurityException: Shell cannot change component state\n").expect_err("neither");
        assert!(err.contains("Google Messages") && err.contains("SecurityException"), "{err}");
        let up = messages_up_line();
        assert!(up.contains(&format!("pidof {p}")) && up.contains("@up") && up.contains("@down"), "{up}");
    }
}
