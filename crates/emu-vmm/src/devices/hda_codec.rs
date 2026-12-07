//! QEMU's `hda-duplex` codec, the one stock's `-soundhw hda` puts behind its Intel HDA controller
//! on API 29 and 30 (docs/reference/stock-board.md "Intel HDA"): one stereo output converter (node
//! 2) to a line-out pin (3), one stereo input converter (4) from a line-in pin (5), 16-bit PCM at
//! 8 to 96 kHz. The node IDs, widget capabilities, amp capabilities and pin defaults are what a
//! stock guest's `/proc/asound/card0/codec#0` reports.
//!
//! [`Codec::command`] answers one verb (the low 20 bits of a CORB entry: node ID and verb with its
//! payload); unknown verbs answer 0, as QEMU's, so the guest's probe never waits on a response.

/// Vendor and device (`0x1af4` Red Hat / QEMU, `0x0022` duplex); also the subsystem ID.
pub const VENDOR_ID: u32 = 0x1af4_0022;
const REVISION_ID: u32 = 0x0010_0101;

pub const NID_ROOT: u8 = 0;
pub const NID_AFG: u8 = 1;
pub const NID_DAC: u8 = 2;
pub const NID_OUT_PIN: u8 = 3;
pub const NID_ADC: u8 = 4;
pub const NID_IN_PIN: u8 = 5;

// Parameters (`AC_PAR_*`), read with GET_PARAMETER.
const PAR_VENDOR_ID: u8 = 0x00;
const PAR_SUBSYSTEM_ID: u8 = 0x01;
const PAR_REV_ID: u8 = 0x02;
const PAR_NODE_COUNT: u8 = 0x04;
const PAR_FUNCTION_TYPE: u8 = 0x05;
const PAR_AUDIO_FG_CAP: u8 = 0x08;
const PAR_AUDIO_WIDGET_CAP: u8 = 0x09;
const PAR_PCM: u8 = 0x0a;
const PAR_STREAM: u8 = 0x0b;
const PAR_PIN_CAP: u8 = 0x0c;
const PAR_AMP_IN_CAP: u8 = 0x0d;
const PAR_CONNLIST_LEN: u8 = 0x0e;
const PAR_POWER_STATE: u8 = 0x0f;
const PAR_GPIO_CAP: u8 = 0x11;
const PAR_AMP_OUT_CAP: u8 = 0x12;

/// 16-bit samples (bit 17) at 8, 11.025, 16, 22.05, 32, 44.1, 48, 88.2 and 96 kHz (bits 0-8).
const PCM_CAPS: u32 = 1 << 17 | 0x1ff;
/// PCM streams only.
const STREAM_PCM: u32 = 1;
/// Mute (bit 31), step size 3 (1 dB per step), 0x4a steps, 0 dB at step 0x4a.
const AMP_CAPS: u32 = 1 << 31 | 3 << 16 | AMP_STEPS << 8 | AMP_STEPS;
pub const AMP_STEPS: u32 = 0x4a;
/// `AC_AMP_MUTE` in an amp's gain byte.
pub const AMP_MUTE: u8 = 0x80;

// Verbs with an 8-bit payload (`AC_VERB_*`).
const GET_PARAMETER: u32 = 0xf00;
const GET_CONNECT_SEL: u32 = 0xf01;
const SET_CONNECT_SEL: u32 = 0x701;
const GET_CONNECT_LIST: u32 = 0xf02;
const GET_PROC_STATE: u32 = 0xf03;
const GET_POWER_STATE: u32 = 0xf05;
const SET_POWER_STATE: u32 = 0x705;
const GET_CONV: u32 = 0xf06;
const SET_CONV: u32 = 0x706;
const GET_PIN_WIDGET_CONTROL: u32 = 0xf07;
const SET_PIN_WIDGET_CONTROL: u32 = 0x707;
const GET_UNSOLICITED_RESPONSE: u32 = 0xf08;
const SET_UNSOLICITED_ENABLE: u32 = 0x708;
const GET_PIN_SENSE: u32 = 0xf09;
const GET_EAPD_BTLENABLE: u32 = 0xf0c;
const SET_EAPD_BTLENABLE: u32 = 0x70c;
const GET_CONFIG_DEFAULT: u32 = 0xf1c;
const GET_SUBSYSTEM_ID: u32 = 0xf20;
const FUNCTION_RESET: u32 = 0x7ff;
// Verbs with a 16-bit payload (bits 19:16).
const SET_STREAM_FORMAT: u32 = 0x2;
const SET_AMP_GAIN_MUTE: u32 = 0x3;
const GET_STREAM_FORMAT: u32 = 0xa;
const GET_AMP_GAIN_MUTE: u32 = 0xb;

/// A converter's state: the stream tag and first channel (`SET_CONV`), the format, and its amp's
/// left and right gain bytes (mute in bit 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Converter {
    pub stream: u8,
    pub channel: u8,
    pub format: u16,
    pub amp: [u8; 2],
}

impl Default for Converter {
    /// QEMU's power-on state: no stream, 48 kHz stereo 16-bit, full gain, unmuted.
    fn default() -> Self {
        Converter { stream: 0, channel: 0, format: 0x0011, amp: [AMP_STEPS as u8; 2] }
    }
}

impl Converter {
    /// The linear factor its amp applies to the left and right samples (0 when muted).
    pub fn gain(&self) -> [f32; 2] {
        self.amp.map(|a| {
            if a & AMP_MUTE != 0 {
                0.0
            } else {
                let db = f32::from(a & 0x7f) - AMP_STEPS as f32;
                10f32.powf(db / 20.0)
            }
        })
    }
}

/// The codec's mutable state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Codec {
    pub dac: Converter,
    pub adc: Converter,
    out_pin_ctl: u8,
    in_pin_ctl: u8,
    power: u8,
    unsol: u8,
}

impl Default for Codec {
    fn default() -> Self {
        Codec { dac: Converter::default(), adc: Converter::default(), out_pin_ctl: 0x40, in_pin_ctl: 0x20, power: 0, unsol: 0 }
    }
}

impl Codec {
    /// The response to one verb: `cmd` is a CORB entry's low 20 bits plus its node ID (bits 27:20);
    /// the codec address (bits 31:28) is the controller's business.
    pub fn command(&mut self, cmd: u32) -> u32 {
        let nid = ((cmd >> 20) & 0xff) as u8;
        // 0x7xx (set) and 0xfxx (get) verbs carry 8 bits; the 4-bit ones (format, amp,
        // coefficients) 16.
        let (verb, payload) =
            if matches!((cmd >> 16) & 0xf, 0x7 | 0xf) { ((cmd >> 8) & 0xfff, cmd & 0xff) } else { ((cmd >> 16) & 0xf, cmd & 0xffff) };
        match verb {
            GET_PARAMETER => param(nid, payload as u8),
            GET_SUBSYSTEM_ID => VENDOR_ID,
            GET_CONNECT_LIST => match nid {
                NID_OUT_PIN => u32::from(NID_DAC),
                NID_ADC => u32::from(NID_IN_PIN),
                _ => 0,
            },
            GET_CONNECT_SEL | SET_CONNECT_SEL | GET_PROC_STATE | GET_PIN_SENSE | GET_EAPD_BTLENABLE | SET_EAPD_BTLENABLE => 0,
            GET_CONFIG_DEFAULT => match nid {
                // Line out, green, at the back; line in, red, association 2.
                NID_OUT_PIN => 0x0000_4010,
                NID_IN_PIN => 0x0080_5020,
                _ => 0,
            },
            GET_POWER_STATE => u32::from(self.power) << 4 | u32::from(self.power),
            SET_POWER_STATE => {
                self.power = (payload & 0xf) as u8;
                0
            }
            GET_UNSOLICITED_RESPONSE => u32::from(self.unsol),
            SET_UNSOLICITED_ENABLE => {
                self.unsol = payload as u8;
                0
            }
            GET_PIN_WIDGET_CONTROL => match nid {
                NID_OUT_PIN => u32::from(self.out_pin_ctl),
                NID_IN_PIN => u32::from(self.in_pin_ctl),
                _ => 0,
            },
            SET_PIN_WIDGET_CONTROL => {
                match nid {
                    NID_OUT_PIN => self.out_pin_ctl = payload as u8,
                    NID_IN_PIN => self.in_pin_ctl = payload as u8,
                    _ => {}
                }
                0
            }
            GET_CONV => self.converter(nid).map_or(0, |c| u32::from(c.stream) << 4 | u32::from(c.channel)),
            SET_CONV => {
                if let Some(c) = self.converter_mut(nid) {
                    c.stream = ((payload >> 4) & 0xf) as u8;
                    c.channel = (payload & 0xf) as u8;
                }
                0
            }
            GET_STREAM_FORMAT => self.converter(nid).map_or(0, |c| u32::from(c.format)),
            SET_STREAM_FORMAT => {
                if let Some(c) = self.converter_mut(nid) {
                    c.format = payload as u16;
                }
                0
            }
            // Bit 15: output amp (else input), bit 13: left (else right); index in bits 3:0.
            GET_AMP_GAIN_MUTE => {
                let out = payload & 1 << 15 != 0;
                let side = usize::from(payload & 1 << 13 == 0);
                match (nid, out) {
                    (NID_DAC, true) => u32::from(self.dac.amp[side]),
                    (NID_ADC, false) => u32::from(self.adc.amp[side]),
                    _ => 0,
                }
            }
            // Bit 15: output, 14: input, 13: left, 12: right; bit 7 mute, bits 6:0 gain.
            SET_AMP_GAIN_MUTE => {
                let c = match nid {
                    NID_DAC if payload & 1 << 15 != 0 => Some(&mut self.dac),
                    NID_ADC if payload & 1 << 14 != 0 => Some(&mut self.adc),
                    _ => None,
                };
                if let Some(c) = c {
                    let v = (payload & 0x80) as u8 | ((payload & 0x7f) as u8).min(AMP_STEPS as u8);
                    if payload & 1 << 13 != 0 {
                        c.amp[0] = v;
                    }
                    if payload & 1 << 12 != 0 {
                        c.amp[1] = v;
                    }
                }
                0
            }
            FUNCTION_RESET => {
                *self = Codec::default();
                0
            }
            _ => 0,
        }
    }

    fn converter(&self, nid: u8) -> Option<&Converter> {
        match nid {
            NID_DAC => Some(&self.dac),
            NID_ADC => Some(&self.adc),
            _ => None,
        }
    }

    fn converter_mut(&mut self, nid: u8) -> Option<&mut Converter> {
        match nid {
            NID_DAC => Some(&mut self.dac),
            NID_ADC => Some(&mut self.adc),
            _ => None,
        }
    }

    /// The converter that carries stream `tag` in `output` direction, if the guest bound one.
    pub fn bound(&self, output: bool, tag: u8) -> Option<&Converter> {
        let c = if output { &self.dac } else { &self.adc };
        (tag != 0 && c.stream == tag).then_some(c)
    }
}

/// A node's parameter (`GET_PARAMETER`).
fn param(nid: u8, p: u8) -> u32 {
    match (nid, p) {
        (NID_ROOT, PAR_VENDOR_ID) | (NID_ROOT, PAR_SUBSYSTEM_ID) => VENDOR_ID,
        (NID_ROOT, PAR_REV_ID) => REVISION_ID,
        // One function group, node 1.
        (NID_ROOT, PAR_NODE_COUNT) => 0x0001_0001,
        // Widgets 2 to 5.
        (NID_AFG, PAR_NODE_COUNT) => 0x0002_0004,
        (NID_AFG, PAR_FUNCTION_TYPE) => 0x0000_0001,
        (NID_AFG, PAR_AUDIO_FG_CAP) => 0x0000_0808,
        (NID_AFG | NID_DAC | NID_ADC, PAR_PCM) => PCM_CAPS,
        (NID_AFG | NID_DAC | NID_ADC, PAR_STREAM) => STREAM_PCM,
        (NID_AFG, PAR_AMP_IN_CAP | PAR_AMP_OUT_CAP | PAR_GPIO_CAP | PAR_POWER_STATE) => 0,
        // Output: stereo, out amp, amp override, format override.
        (NID_DAC, PAR_AUDIO_WIDGET_CAP) => 0x0000_001d,
        (NID_DAC, PAR_AMP_OUT_CAP) => AMP_CAPS,
        // Pin, connection list, stereo.
        (NID_OUT_PIN, PAR_AUDIO_WIDGET_CAP) => 0x0040_0101,
        (NID_OUT_PIN, PAR_PIN_CAP) => 0x10,
        (NID_OUT_PIN | NID_ADC, PAR_CONNLIST_LEN) => 1,
        // Input: connection list, stereo, in amp, amp override, format override.
        (NID_ADC, PAR_AUDIO_WIDGET_CAP) => 0x0010_011b,
        (NID_ADC, PAR_AMP_IN_CAP) => AMP_CAPS,
        // Pin, stereo.
        (NID_IN_PIN, PAR_AUDIO_WIDGET_CAP) => 0x0040_0001,
        (NID_IN_PIN, PAR_PIN_CAP) => 0x20,
        _ => 0,
    }
}

/// A stream format (`SDnFMT`, `SET_STREAM_FORMAT`): rate, bits per sample, channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamFormat {
    pub rate: u32,
    pub bits: u8,
    pub channels: u8,
}

impl StreamFormat {
    /// Bit 14: 44.1 kHz base (else 48), 13:11 multiplier - 1, 10:8 divisor - 1, 6:4 sample size
    /// (8, 16, 20, 24, 32 bits), 3:0 channels - 1. None for non-PCM (bit 15) or a reserved size.
    pub fn decode(fmt: u16) -> Option<StreamFormat> {
        if fmt & 1 << 15 != 0 {
            return None;
        }
        let base = if fmt & 1 << 14 != 0 { 44_100 } else { 48_000 };
        let mult = u32::from((fmt >> 11) & 7) + 1;
        let div = u32::from((fmt >> 8) & 7) + 1;
        let bits = match (fmt >> 4) & 7 {
            0 => 8,
            1 => 16,
            2 => 20,
            3 => 24,
            4 => 32,
            _ => return None,
        };
        Some(StreamFormat { rate: base * mult / div, bits, channels: (fmt & 0xf) as u8 + 1 })
    }

    /// Bytes per sample in memory: 20 and 24 bits sit in 32-bit containers.
    pub fn sample_bytes(&self) -> u32 {
        match self.bits {
            8 => 1,
            16 => 2,
            _ => 4,
        }
    }

    pub fn frame_bytes(&self) -> u32 {
        self.sample_bytes() * u32::from(self.channels)
    }

    pub fn byte_rate(&self) -> u64 {
        u64::from(self.frame_bytes()) * u64::from(self.rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A verb with an 8-bit payload addressed to `nid`.
    fn v12(nid: u8, verb: u32, payload: u32) -> u32 {
        u32::from(nid) << 20 | verb << 8 | payload
    }

    /// A verb with a 16-bit payload.
    fn v4(nid: u8, verb: u32, payload: u32) -> u32 {
        u32::from(nid) << 20 | verb << 16 | payload
    }

    #[test]
    fn enumerates_as_a_stock_guest_reports_it() {
        let mut c = Codec::default();
        let p = |c: &mut Codec, nid, par| c.command(v12(nid, GET_PARAMETER, par));
        assert_eq!(p(&mut c, NID_ROOT, 0x00), 0x1af4_0022, "QEMU Generic, vendor 1af4 device 0022");
        assert_eq!(p(&mut c, NID_ROOT, 0x02), 0x0010_0101);
        assert_eq!(c.command(v12(NID_AFG, GET_SUBSYSTEM_ID, 0)), 0x1af4_0022);
        assert_eq!(p(&mut c, NID_ROOT, 0x04), 0x0001_0001, "one function group at node 1");
        assert_eq!(p(&mut c, NID_AFG, 0x05), 1, "an audio function group");
        assert_eq!(p(&mut c, NID_AFG, 0x04), 0x0002_0004, "nodes 2 to 5");
        // `/proc/asound/card0/codec#0` on stock API 30 (2026-12-07): wcaps, amp caps, pins.
        let widgets: Vec<u32> = (2..=5).map(|n| p(&mut c, n, 0x09)).collect();
        assert_eq!(widgets, [0x1d, 0x40_0101, 0x10_011b, 0x40_0001]);
        assert_eq!(p(&mut c, NID_DAC, 0x12), 0x8003_4a4a, "ofs=0x4a, nsteps=0x4a, stepsize=0x03, mute=1");
        assert_eq!(p(&mut c, NID_ADC, 0x0d), 0x8003_4a4a);
        assert_eq!(p(&mut c, NID_DAC, 0x0a), 0x0002_01ff, "rates [0x1ff], bits [0x2]: 16");
        assert_eq!((p(&mut c, NID_OUT_PIN, 0x0c), p(&mut c, NID_IN_PIN, 0x0c)), (0x10, 0x20), "OUT; IN");
        assert_eq!(c.command(v12(NID_OUT_PIN, GET_CONFIG_DEFAULT, 0)), 0x4010, "Line Out, green");
        assert_eq!(c.command(v12(NID_IN_PIN, GET_CONFIG_DEFAULT, 0)), 0x80_5020, "Line In, red");
        assert_eq!(c.command(v12(NID_OUT_PIN, GET_CONNECT_LIST, 0)), u32::from(NID_DAC));
        assert_eq!(c.command(v12(NID_ADC, GET_CONNECT_LIST, 0)), u32::from(NID_IN_PIN));
        assert_eq!(c.command(v12(NID_OUT_PIN, GET_PIN_WIDGET_CONTROL, 0)), 0x40);
        assert_eq!(c.command(v12(NID_IN_PIN, GET_PIN_WIDGET_CONTROL, 0)), 0x20);
        assert_eq!(c.command(v12(9, GET_PARAMETER, 0x09)), 0, "no such node");
        assert_eq!(c.command(v12(NID_AFG, 0xf7f, 0)), 0, "an unknown verb still answers");
    }

    #[test]
    fn binds_streams_formats_and_amps() {
        let mut c = Codec::default();
        // Stream 5, channel 0; 44.1 kHz stereo 16-bit.
        c.command(v12(NID_DAC, SET_CONV, 0x50));
        c.command(v4(NID_DAC, SET_STREAM_FORMAT, 0x4011));
        assert_eq!(c.command(v12(NID_DAC, GET_CONV, 0)), 0x50);
        assert_eq!(c.command(v4(NID_DAC, GET_STREAM_FORMAT, 0)), 0x4011);
        assert_eq!(c.bound(true, 5).map(|d| d.format), Some(0x4011));
        assert!(c.bound(false, 5).is_none() && c.bound(true, 0).is_none(), "stream 0 is unbound");
        // Mute both sides of the output amp, then set the left to 0x40 unmuted.
        c.command(v4(NID_DAC, SET_AMP_GAIN_MUTE, 0xb000 | 0x80));
        assert_eq!(c.command(v4(NID_DAC, GET_AMP_GAIN_MUTE, 0xa000)), 0x80, "left");
        assert_eq!(c.command(v4(NID_DAC, GET_AMP_GAIN_MUTE, 0x8000)), 0x80, "right");
        assert_eq!(c.dac.gain(), [0.0, 0.0]);
        c.command(v4(NID_DAC, SET_AMP_GAIN_MUTE, 0xa000 | 0x40));
        assert_eq!(c.dac.amp, [0x40, 0x80]);
        let g = c.dac.gain()[0];
        assert!((g - 10f32.powf(-10.0 / 20.0)).abs() < 1e-6, "{g}: 10 steps below 0 dB");
        // An input-amp write leaves the output amp alone; the ADC takes it.
        c.command(v4(NID_ADC, SET_AMP_GAIN_MUTE, 0x7000 | 0x20));
        assert_eq!((c.adc.amp, c.dac.amp), ([0x20, 0x20], [0x40, 0x80]));
        assert_eq!(c.command(v4(NID_ADC, GET_AMP_GAIN_MUTE, 0x2000)), 0x20);
        c.command(v12(NID_AFG, FUNCTION_RESET, 0));
        assert_eq!(c, Codec::default());
        assert_eq!(Codec::default().dac.gain(), [1.0, 1.0], "full gain at power-on");
    }

    #[test]
    fn decodes_stream_formats() {
        let f = |v| StreamFormat::decode(v);
        assert_eq!(f(0x0011), Some(StreamFormat { rate: 48_000, bits: 16, channels: 2 }));
        assert_eq!(f(0x4011), Some(StreamFormat { rate: 44_100, bits: 16, channels: 2 }));
        // 48 kHz / 3 = 16 kHz mono; 48 kHz x 2 = 96 kHz.
        assert_eq!(f(0x0210).map(|s| (s.rate, s.channels)), Some((16_000, 1)));
        assert_eq!(f(0x0811).map(|s| s.rate), Some(96_000));
        assert_eq!(f(0x0031).map(|s| (s.bits, s.sample_bytes(), s.frame_bytes())), Some((24, 4, 8)));
        assert_eq!(f(0x0011).map(|s| s.byte_rate()), Some(192_000));
        assert_eq!(f(0x8011), None, "non-PCM");
        assert_eq!(f(0x0071), None, "reserved sample size");
    }
}
