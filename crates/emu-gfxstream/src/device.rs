//! Which Vulkan device the renderer draws on and how it shares memory, read from what the renderer logs while it starts:
//! it has no call that says so. A driver that offers no way to share memory still "starts", and the guest then boots to a
//! black screen, so [`Device::refusal`] is asked before the boot goes on (#4159).

use std::sync::{Mutex, PoisonError};

/// The Vulkan device the renderer selected.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    /// The driver's own name for it, such as `llvmpipe (LLVM 22.1.8, 256 bits)`.
    pub name: String,
    /// gfxstream's name for how its memory is shared: `OpaqueFd`, `DmaBuf`, `Metal`, `NotSupported`...
    pub memory: String,
}

static SELECTED: Mutex<Device> = Mutex::new(Device { name: String::new(), memory: String::new() });

/// The device this process's renderer selected. None before it starts, and for a renderer that logs neither line.
pub fn selected() -> Option<Device> {
    let d = SELECTED.lock().unwrap_or_else(PoisonError::into_inner).clone();
    (!d.name.is_empty()).then_some(d)
}

/// Says which device the renderer that just started with `features` draws on, or fails where a guest can't draw on it
/// ([`Device::refusal`]). Linux only: elsewhere emu picks drivers known to work.
pub fn announce(features: &str) -> Result<(), String> {
    let Some(device) = selected().filter(|_| cfg!(target_os = "linux")) else { return Ok(()) };
    match device.refusal(features) {
        Some(why) => Err(why),
        None => {
            eprintln!("emu: {device}");
            Ok(())
        }
    }
}

/// Notes a line the renderer logged.
pub(crate) fn note(line: &str) {
    if line.contains(DEVICE) || line.contains(MEMORY) {
        read(line, &mut SELECTED.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

const DEVICE: &str = "Selecting Vulkan device: ";
const MEMORY: &str = "Using Vulkan externalMemoryMode: ";

fn read(line: &str, d: &mut Device) {
    if let Some((_, rest)) = line.split_once(DEVICE) {
        // A device's name may hold commas; the version comes last.
        d.name = rest.rsplit_once(", Version: ").map_or(rest, |(name, _)| name).trim().to_owned();
        d.memory.clear();
    } else if let Some((_, rest)) = line.split_once(MEMORY) {
        d.memory = rest.split_whitespace().next().unwrap_or_default().to_owned();
    }
}

impl Device {
    /// Why a guest can't draw on this device: its driver can't share memory the way `features` (the renderer's feature list)
    /// asks for, or in no way the renderer knows.
    pub fn refusal(&self, features: &str) -> Option<String> {
        if !matches!(self.memory.as_str(), "NotSupported" | "Unknown") {
            return None;
        }
        // The last entry counts, as in the renderer.
        let asked = features.split(',').filter_map(|f| f.strip_prefix("VulkanExternalMemoryMode:")).next_back();
        Some(match asked {
            Some(mode) => format!(
                "{} can't share its memory as {mode}, which EMU_RENDERER_FEATURES or the project's external_memory asks for, and Android would boot to a black \
                 screen: leave it out",
                self.name
            ),
            None => format!(
                "{} can't share its memory with the guest (it lacks VK_KHR_external_memory_fd), and Android would boot to a black screen: \
                 use another Vulkan driver",
                self.name
            ),
        })
    }
}

impl std::fmt::Display for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "rendering on {}", self.name)?;
        if !self.memory.is_empty() {
            write!(f, ", memory shared as {}", self.memory)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(lines: &[&str]) -> Device {
        let mut d = Device::default();
        lines.iter().for_each(|l| read(l, &mut d));
        d
    }

    #[test]
    fn the_device_and_its_memory_mode_come_from_the_renderers_log() {
        // simee-2026.12.29 on a GitHub runner.
        let d = after(&[
            "[vk_common_operations.cpp(1184)] llvmpipe (LLVM 22.1.8, 256 bits) can't export dma-bufs, so they aren't used.",
            "[vk_common_operations.cpp(1366)] Selecting Vulkan device: llvmpipe (LLVM 22.1.8, 256 bits), Version: 1.4.354",
            "[vk_common_operations.cpp(1370)] Using Vulkan externalMemoryMode: OpaqueFd for VkEmulation\n",
        ]);
        assert_eq!(d, Device { name: "llvmpipe (LLVM 22.1.8, 256 bits)".into(), memory: "OpaqueFd".into() });
        assert_eq!(d.to_string(), "rendering on llvmpipe (LLVM 22.1.8, 256 bits), memory shared as OpaqueFd");
        // A second start (without the version cap) replaces both.
        let d = after(&[
            "Using Vulkan externalMemoryMode: DmaBuf for VkEmulation",
            "Selecting Vulkan device: SwiftShader Device (LLVM 10.0.0), Version: 1.3.0",
        ]);
        assert_eq!(d.to_string(), "rendering on SwiftShader Device (LLVM 10.0.0)");
    }

    #[test]
    fn only_a_driver_that_cannot_share_memory_is_refused() {
        let on = |memory: &str| Device { name: "SwiftShader Device (LLVM 10.0.0)".into(), memory: memory.into() };
        // Each driver of #4159's table, in a mode it works with.
        for mode in ["OpaqueFd", "DmaBuf", "Metal", "HostAllocation", ""] {
            assert_eq!(on(mode).refusal("VulkanExternalMemoryMode:DmaBuf"), None, "{mode}");
        }
        let asked = on("NotSupported").refusal("RefCountPipe:enabled,VulkanExternalMemoryMode:DmaBuf").expect("refused");
        assert!(
            asked.starts_with("SwiftShader Device (LLVM 10.0.0) can't share its memory as DmaBuf, which EMU_RENDERER_FEATURES"),
            "{asked}"
        );
        let last = on("Unknown").refusal("VulkanExternalMemoryMode:DmaBuf,VulkanExternalMemoryMode:Dmabuf").expect("refused");
        assert!(last.contains("as Dmabuf,"), "{last}");
        let none = on("NotSupported").refusal("RefCountPipe:enabled").expect("refused");
        assert!(none.contains("VK_KHR_external_memory_fd") && none.contains("another Vulkan driver"), "{none}");
    }
}
