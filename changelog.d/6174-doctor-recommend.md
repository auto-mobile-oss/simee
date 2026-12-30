---
kind: added
---
`simee doctor --recommend` (`doctor {recommend: true}`, over MCP too) says what this kind of host should run Android devices with: what runs the guest, the Vulkan driver and renderer, the libraries it lacks, guest GLES per installed image, memory, cores and how many devices fit, each with its reason, whether that was measured, probed or estimated, and a fix. docs/host-settings.md has the table of host classes. `emu -dry-run` prints the Vulkan driver (#6174).
