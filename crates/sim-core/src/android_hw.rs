//! Hardware options for an Android `boot` and `create` (#2515): the pure validation and what each
//! option turns into. `boot` becomes `emu` command-line flags (stock's own spelling, so the stock
//! emulator takes the same ones); `create` becomes `config.ini` edits (`avdmanager`'s keys).

/// The `-gpu` modes `emu` accepts (`emu-avd`'s `gpu::MODES`, checked equal by a test there).
pub const GPU_MODES: &[&str] =
    &["auto", "host", "software", "lavapipe", "swiftshader", "swangle", "off", "none", "swiftshader_indirect", "angle_indirect", "guest"];

/// CPU cores a guest may have (emu reads at most 16).
pub const CORES: std::ops::RangeInclusive<u32> = 1..=16;
/// Guest RAM, in MiB (`memory_mb` at boot, `ram_mb` at creation).
pub const RAM_MB: std::ops::RangeInclusive<u64> = 256..=32768;
/// The Dalvik heap limit, in MiB (`vm.heapSize`).
pub const HEAP_MB: std::ops::RangeInclusive<u64> = 16..=1024;
/// The user data partition, in MiB.
pub const DISK_MB: std::ops::RangeInclusive<u64> = 512..=1_048_576;
/// One side of the screen, in pixels.
pub const LCD_SIDE: std::ops::RangeInclusive<u32> = 100..=8192;
/// Screen density, in dpi.
pub const LCD_DPI: std::ops::RangeInclusive<u32> = 72..=960;

/// What `boot` was asked for on Android's hardware.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BootHw {
    /// Start without loading a snapshot.
    pub cold: bool,
    /// Reset user data before booting.
    pub wipe_data: bool,
    pub gpu: Option<String>,
    pub memory_mb: Option<u64>,
    pub cores: Option<u32>,
}

impl BootHw {
    /// The checked options, or what is wrong with them.
    pub fn new(cold: bool, wipe_data: bool, gpu: Option<&str>, memory_mb: Option<u64>, cores: Option<u64>) -> Result<BootHw, String> {
        if let Some(g) = gpu.filter(|g| !GPU_MODES.contains(g)) {
            return Err(format!("gpu: unknown mode `{g}` (modes: {})", GPU_MODES.join(", ")));
        }
        if let Some(m) = memory_mb {
            in_range("memory_mb", m, &RAM_MB, "MiB")?;
        }
        let cores = cores.map(|c| in_range("cores", c, &(u64::from(*CORES.start())..=u64::from(*CORES.end())), "")).transpose()?;
        Ok(BootHw { cold, wipe_data, gpu: gpu.map(str::to_owned), memory_mb, cores: cores.and_then(|c| u32::try_from(c).ok()) })
    }

    /// Whether any option was given.
    pub fn is_default(&self) -> bool {
        *self == BootHw::default()
    }

    /// The flags added to `emu`'s command line.
    pub fn flags(&self) -> Vec<String> {
        let mut f = Vec::new();
        if self.cold {
            f.push("-no-snapshot".to_owned());
        }
        if self.wipe_data {
            f.push("-wipe-data".to_owned());
        }
        if let Some(g) = &self.gpu {
            f.extend(["-gpu".to_owned(), g.clone()]);
        }
        if let Some(m) = self.memory_mb {
            f.extend(["-memory".to_owned(), m.to_string()]);
        }
        if let Some(c) = self.cores {
            f.extend(["-cores".to_owned(), c.to_string()]);
        }
        f
    }
}

/// What `create` was asked for on Android's hardware.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreateHw {
    /// Width, height and, when given, density.
    pub lcd: Option<(u32, u32, Option<u32>)>,
    pub ram_mb: Option<u64>,
    pub heap_mb: Option<u64>,
    pub cores: Option<u32>,
    pub disk_mb: Option<u64>,
}

impl CreateHw {
    /// The checked options, or what is wrong with them. `lcd` is `WxH` or `WxH@DPI`.
    pub fn new(
        lcd: Option<&str>,
        ram_mb: Option<u64>,
        heap_mb: Option<u64>,
        cores: Option<u64>,
        disk_mb: Option<u64>,
    ) -> Result<CreateHw, String> {
        let lcd = lcd.map(parse_lcd).transpose()?;
        if let Some(v) = ram_mb {
            in_range("ram_mb", v, &RAM_MB, "MiB")?;
        }
        if let Some(v) = heap_mb {
            in_range("heap_mb", v, &HEAP_MB, "MiB")?;
        }
        if let Some(v) = disk_mb {
            in_range("disk_mb", v, &DISK_MB, "MiB")?;
        }
        let cores = cores.map(|c| in_range("cores", c, &(u64::from(*CORES.start())..=u64::from(*CORES.end())), "")).transpose()?;
        Ok(CreateHw { lcd, ram_mb, heap_mb, cores: cores.and_then(|c| u32::try_from(c).ok()), disk_mb })
    }

    /// Whether any option was given.
    pub fn is_default(&self) -> bool {
        *self == CreateHw::default()
    }

    /// `config.ini` keys the options set beyond the ones `NewAvd` has fields for (`avdmanager`'s
    /// names): the heap and the data partition.
    pub fn extra(&self) -> Vec<(String, String)> {
        let mut e = Vec::new();
        if let Some(h) = self.heap_mb {
            e.push(("vm.heapSize".to_owned(), h.to_string()));
        }
        if let Some(d) = self.disk_mb {
            e.push(("disk.dataPartition.size".to_owned(), format!("{d}M")));
        }
        e
    }
}

fn in_range(name: &str, v: u64, range: &impl std::ops::RangeBounds<u64>, unit: &str) -> Result<u64, String> {
    use std::ops::Bound::Included;
    if range.contains(&v) {
        return Ok(v);
    }
    let (Included(lo), Included(hi)) = (range.start_bound(), range.end_bound()) else { unreachable!("inclusive ranges") };
    let unit = if unit.is_empty() { String::new() } else { format!(" {unit}") };
    Err(format!("{name}: {v} is out of range ({lo} to {hi}{unit})"))
}

fn parse_lcd(s: &str) -> Result<(u32, u32, Option<u32>), String> {
    let bad = || format!("lcd: `{s}` isn't WIDTHxHEIGHT or WIDTHxHEIGHT@DPI (1080x2400, 1080x2400@420)");
    let (size, dpi) = match s.split_once('@') {
        Some((size, dpi)) => (size, Some(dpi.parse::<u32>().map_err(|_| bad())?)),
        None => (s, None),
    };
    let (w, h) = size.split_once(['x', 'X']).ok_or_else(bad)?;
    let (w, h) = (w.parse::<u32>().map_err(|_| bad())?, h.parse::<u32>().map_err(|_| bad())?);
    for (name, v) in [("width", w), ("height", h)] {
        if !LCD_SIDE.contains(&v) {
            return Err(format!("lcd: {name} {v} is out of range ({} to {} px)", LCD_SIDE.start(), LCD_SIDE.end()));
        }
    }
    if let Some(d) = dpi.filter(|d| !LCD_DPI.contains(d)) {
        return Err(format!("lcd: density {d} is out of range ({} to {} dpi)", LCD_DPI.start(), LCD_DPI.end()));
    }
    Ok((w, h, dpi))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_options_become_emu_flags_in_a_fixed_order() {
        let hw = BootHw::new(true, true, Some("host"), Some(3072), Some(6)).expect("valid");
        assert_eq!(hw.flags(), ["-no-snapshot", "-wipe-data", "-gpu", "host", "-memory", "3072", "-cores", "6"]);
        assert!(BootHw::default().flags().is_empty() && BootHw::default().is_default());
        assert!(!hw.is_default());
    }

    #[test]
    fn boot_refuses_what_emu_would() {
        assert!(BootHw::new(false, false, Some("vulkan"), None, None).expect_err("refused").contains("unknown mode `vulkan`"));
        assert!(BootHw::new(false, false, None, Some(1), None).expect_err("refused").contains("memory_mb"));
        assert!(BootHw::new(false, false, None, None, Some(0)).expect_err("refused").contains("cores"));
        assert!(BootHw::new(false, false, None, None, Some(17)).expect_err("too many").contains("1 to 16"));
        assert!(BootHw::new(false, false, None, None, Some(16)).is_ok());
    }

    #[test]
    fn create_options_become_config_keys() {
        let hw = CreateHw::new(Some("1080x2400@420"), Some(4096), Some(512), Some(4), Some(8192)).expect("valid");
        assert_eq!(hw.lcd, Some((1080, 2400, Some(420))));
        assert_eq!(hw.extra(), [("vm.heapSize".into(), "512".into()), ("disk.dataPartition.size".into(), "8192M".into())]);
        assert_eq!(CreateHw::new(Some("720X1280"), None, None, None, None).expect("valid").lcd, Some((720, 1280, None)));
        assert!(CreateHw::default().extra().is_empty());
    }

    #[test]
    fn create_refuses_bad_values_naming_the_option() {
        for (lcd, want) in [("1080", "WIDTHxHEIGHT"), ("axb", "WIDTHxHEIGHT"), ("10x2400", "width 10"), ("1080x2400@5", "density 5")] {
            assert!(CreateHw::new(Some(lcd), None, None, None, None).expect_err("refused").contains(want), "{lcd}");
        }
        assert!(CreateHw::new(None, Some(10), None, None, None).expect_err("refused").contains("ram_mb"));
        assert!(CreateHw::new(None, None, Some(8), None, None).expect_err("refused").contains("heap_mb"));
        assert!(CreateHw::new(None, None, None, None, Some(1)).expect_err("refused").contains("disk_mb"));
    }
}
