//! A project's pinned Android settings (#6174): the `[android.host.<class>]` tables of its project file ([`crate::android_project`]),
//! one per [`HostClass`], so that a farm of unlike hosts reads one file. A flag or a parameter wins over a pin, then an environment
//! variable, and a pin wins over the AVD's own `config.ini` and what simee would pick. Every table is checked wherever the file is
//! read, not only this host's: a mistake shows on the machine that made it.

use std::path::{Path, PathBuf};

use crate::android_hw::BootHw;
use crate::android_project::{find_up, parse};
use crate::host_class::HostClass;
use sim_core::form_factor::FormFactor;

/// The keys of a table, as `doctor`'s recommended settings name them.
pub const KEYS: [&str; 7] = ["accel", "gpu", "renderer_source", "external_memory", "huge_pages", "memory_mb", "cores"];

/// Set to `off`, `emu` looks for no project file by itself and reads only the one `-project-file` names. simee sets it on every
/// emulator it starts: a server's own directory says nothing about whose project a device belongs to.
pub const LOOKUP_VAR: &str = "EMU_PROJECT_LOOKUP";

/// The key of `emu`'s running-instance advertisement for the project file whose pins the instance was started with, a full path.
pub const ADVERTISED_KEY: &str = "project.file";

/// Where the pins are described.
pub const DOC: &str = "docs/host-settings.md#pinning-settings-in-a-project";

/// Whether the pinned `key` applies to a device of `form_factor`. `memory_mb` and `cores` are sizes for a phone, so they apply to
/// phones, tablets and foldables; a watch, a TV, a car or a headset keeps what its AVD asks for. Every other key is about the host.
pub fn applies(key: &str, form_factor: FormFactor) -> bool {
    !matches!(key, "memory_mb" | "cores") || matches!(form_factor, FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable)
}

/// What a project pins for one class of host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pins {
    /// `auto`, `on` or `off`, as `-accel` takes it.
    pub accel: Option<String>,
    /// A `-gpu` mode.
    pub gpu: Option<String>,
    /// `fork` (simee's own) or `prebuilt` (Google's), as `SIMEE_RENDERER_SOURCE` takes it.
    pub renderer_source: Option<String>,
    /// `OpaqueFd` or `DmaBuf`: the renderer's `VulkanExternalMemoryMode`.
    pub external_memory: Option<String>,
    pub huge_pages: Option<bool>,
    pub memory_mb: Option<u64>,
    pub cores: Option<u32>,
}

/// Pins and the file they are in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pinned {
    pub file: PathBuf,
    pub pins: Pins,
}

impl Pins {
    /// The pinned value of `key` ([`KEYS`]).
    pub fn get(&self, key: &str) -> Option<serde_json::Value> {
        match key {
            "accel" => self.accel.as_deref().map(Into::into),
            "gpu" => self.gpu.as_deref().map(Into::into),
            "renderer_source" => self.renderer_source.as_deref().map(Into::into),
            "external_memory" => self.external_memory.as_deref().map(Into::into),
            "huge_pages" => self.huge_pages.map(|on| if on { "on" } else { "off" }.into()),
            "memory_mb" => self.memory_mb.map(Into::into),
            "cores" => self.cores.map(Into::into),
            _ => None,
        }
    }
}

/// The pins for `class` in the project file at `file`; None when it has no table for that class. An error names the file and the key.
pub fn read(file: &Path, class: HostClass) -> Result<Option<Pinned>, String> {
    let said = |e: String| format!("{}: {e}", file.display());
    let text = std::fs::read_to_string(file).map_err(|e| said(e.to_string()))?;
    let project = parse(&text).map_err(said)?;
    let pins = project.hosts.into_iter().find(|(c, _)| *c == class).map(|(_, pins)| pins);
    Ok(pins.map(|pins| Pinned { file: file.to_path_buf(), pins }))
}

/// [`read`] of the project file at or above `dir`.
pub fn read_from(dir: &Path, class: HostClass) -> Result<Option<Pinned>, String> {
    find_up(dir).map_or(Ok(None), |file| read(&file, class))
}

/// The `android.host` table: a table per class.
pub(crate) fn hosts(item: &toml_edit::Item) -> Result<Vec<(HostClass, Pins)>, String> {
    let table = item.as_table_like().ok_or("`android.host` must be a table with one table per host class")?;
    let mut hosts = Vec::new();
    for (name, value) in table.iter() {
        let at = format!("android.host.{name}");
        let class: HostClass = name.parse().map_err(|_| {
            let known: Vec<_> = HostClass::ALL.iter().map(|c| c.as_str()).collect();
            format!("unknown host class `{at}` (known: {})", known.join(", "))
        })?;
        hosts.push((class, pins(&at, class, value)?));
    }
    Ok(hosts)
}

fn pins(at: &str, class: HostClass, item: &toml_edit::Item) -> Result<Pins, String> {
    let table = item.as_table_like().ok_or_else(|| format!("`{at}` must be a table"))?;
    let mut pins = Pins::default();
    for (key, value) in table.iter() {
        let at = format!("{at}.{key}");
        if !KEYS.contains(&key) {
            return Err(format!("unknown key `{at}` (known: {})", KEYS.join(", ")));
        }
        if !class.boots_guests() {
            return Err(format!("`{at}`: simee boots no Android guest on {class}, so nothing would read it"));
        }
        if !class.is_linux() && matches!(key, "external_memory" | "huge_pages") {
            return Err(format!("`{at}`: only Linux hosts have this setting"));
        }
        let one_of = |known: &[&str]| {
            let v = value.as_str().ok_or_else(|| format!("`{at}` must be one of the strings {}", known.join(", ")))?;
            if known.contains(&v) { Ok(v.to_owned()) } else { Err(format!("`{at}`: `{v}` isn't one of {}", known.join(", "))) }
        };
        let number = || value.as_integer().and_then(|n| u64::try_from(n).ok()).ok_or_else(|| format!("`{at}` must be a whole number"));
        let hw = |hw: Result<BootHw, String>| hw.map_err(|e| format!("`{at}`: {e}"));
        match key {
            // simee has a CPU of its own on x86_64 Linux alone.
            "accel" if class == HostClass::LinuxX86_64 => pins.accel = Some(one_of(&["auto", "on", "off"])?),
            "accel" => pins.accel = Some(one_of(&["auto", "on"])?),
            "gpu" => {
                let mode = value.as_str().ok_or_else(|| format!("`{at}` must be a string"))?;
                if class.is_macos() && mode == "swiftshader" {
                    return Err(format!("`{at}`: SwiftShader doesn't run on macOS; use lavapipe or host"));
                }
                pins.gpu = hw(BootHw::new(false, false, Some(mode), None, None))?.gpu;
            }
            "renderer_source" => pins.renderer_source = Some(one_of(&["fork", "prebuilt"])?),
            "external_memory" => pins.external_memory = Some(one_of(&["OpaqueFd", "DmaBuf"])?),
            "huge_pages" => pins.huge_pages = Some(value.as_bool().ok_or_else(|| format!("`{at}` must be true or false"))?),
            "memory_mb" => pins.memory_mb = hw(BootHw::new(false, false, None, Some(number()?), None))?.memory_mb,
            _ => pins.cores = hw(BootHw::new(false, false, None, None, Some(number()?)))?.cores,
        }
    }
    Ok(pins)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::scratch::Scratch;

    const FILE: &str = "[android]\nimages = [\"36\"]\n\n[android.host.linux-x86_64]\naccel = \"on\"\ngpu = \"lavapipe\"\n\
        renderer_source = \"fork\"\nexternal_memory = \"OpaqueFd\"\nhuge_pages = true\nmemory_mb = 3072\ncores = 2\n\n\
        [android.host.macos-arm64]\ngpu = \"host\"\n";

    #[test]
    fn each_class_reads_its_own_table() {
        let dir = Scratch::new("simee-android-pins");
        std::fs::write(dir.join("simee.toml"), FILE).expect("write");
        std::fs::create_dir_all(dir.join("app/src")).expect("mkdir");
        let of = |class| read_from(&dir.join("app/src"), class).expect("reads");
        let linux = of(HostClass::LinuxX86_64).expect("a table");
        assert_eq!(linux.file, dir.join("simee.toml"));
        let values: Vec<_> = KEYS.iter().map(|k| linux.pins.get(k).expect("pinned").to_string()).collect();
        assert_eq!(values, ["\"on\"", "\"lavapipe\"", "\"fork\"", "\"OpaqueFd\"", "\"on\"", "3072", "2"]);
        assert_eq!(of(HostClass::MacosArm64).expect("a table").pins, Pins { gpu: Some("host".into()), ..Pins::default() });
        assert_eq!(of(HostClass::LinuxArm64), None);
        assert_eq!(linux.pins.get("guest_egl"), None);
    }

    #[test]
    fn sizes_are_for_phones_tablets_and_foldables() {
        use FormFactor::*;
        for f in [Phone, Tablet, Foldable, Watch, Tv, Auto, Vision] {
            let sized: Vec<_> = KEYS.into_iter().filter(|k| !applies(k, f)).collect();
            let want: &[&str] = if matches!(f, Phone | Tablet | Foldable) { &[] } else { &["memory_mb", "cores"] };
            assert_eq!(sized, want, "{f:?}");
        }
    }

    #[test]
    fn an_error_names_the_file_and_the_key_whichever_class_reads_it() {
        let dir = Scratch::new("simee-android-pins-bad");
        for (table, line, want) in [
            ("linux-x86_64", "gpus = \"host\"", "unknown key `android.host.linux-x86_64.gpus` (known: accel, gpu,"),
            ("linux-x86_64", "gpu = \"fast\"", "`android.host.linux-x86_64.gpu`: gpu: unknown mode `fast`"),
            ("linux-x86_64", "accel = true", "`android.host.linux-x86_64.accel` must be one of"),
            ("linux-arm64", "accel = \"off\"", "`off` isn't one of auto, on"),
            ("linux-x86_64", "memory_mb = 8", "`android.host.linux-x86_64.memory_mb`: memory_mb: 8 is out of range"),
            ("linux-x86_64", "cores = \"4\"", "`android.host.linux-x86_64.cores` must be a whole number"),
            ("linux-x86_64", "cores = -1", "must be a whole number"),
            ("linux-x86_64", "huge_pages = \"on\"", "must be true or false"),
            ("linux-x86_64", "external_memory = \"dmabuf\"", "`dmabuf` isn't one of OpaqueFd, DmaBuf"),
            ("macos-arm64", "huge_pages = true", "only Linux hosts"),
            ("macos-arm64", "gpu = \"swiftshader\"", "doesn't run on macOS"),
            ("windows-x86_64", "cores = 4", "boots no Android guest on windows-x86_64"),
            ("linux-riscv64", "cores = 4", "unknown host class `android.host.linux-riscv64` (known: linux-x86_64,"),
        ] {
            let file = dir.join("simee.toml");
            std::fs::write(&file, format!("[android.host.{table}]\n{line}\n")).expect("write");
            for class in [HostClass::LinuxX86_64, HostClass::MacosArm64] {
                let e = read(&file, class).expect_err(line);
                assert!(e.starts_with(&format!("{}: ", file.display())) && e.contains(want), "{line}: {e}");
            }
        }
        assert!(read(&dir.join("none.toml"), HostClass::LinuxX86_64).expect_err("missing").contains("none.toml"));
    }
}
