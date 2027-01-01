//! `-gpu host` on Linux: whether the host's own Vulkan driver can draw for the guest, asked in a child process before the boot
//! commits to it. The renderer starts Vulkan once per process and a driver that fails there (or hangs, or crashes) takes the process
//! with it, so the child starts the renderer exactly as a boot does (`emu_vmm::warm_renderer`) on whatever Vulkan loader the host has,
//! and says which device it drew on and how its memory is shared. Nothing is cached: a GPU's driver changes under a host with its
//! packages, and the probe takes about a second.
//!
//! The answer is one of two: the device, or why the boot runs the default software driver instead. A device that draws on the CPU
//! (lavapipe, SwiftShader) is never the host's GPU; `EMU_HOST_GPU_ALLOW_SOFTWARE=1` lets a test use one as a stand-in, so the whole
//! path (the loader's driver, exported memory, mapped blobs) can be run on a host with no GPU.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use emu_gfxstream::device::Device;

use crate::vkprobe::{PROBE_FAILED, Verdict};

/// The child's flag: `emu -probe-host-gpu <lib64>`.
pub const FLAG: &str = "-probe-host-gpu";

/// Set, a software device counts as the host's GPU. For tests only: it is how lavapipe stands in for a driver.
pub const ALLOW_SOFTWARE: &str = "EMU_HOST_GPU_ALLOW_SOFTWARE";

/// How long the child may take: a GPU driver compiling its first shaders on a small board is slow, and only a hang has to end.
const TIMEOUT: Duration = Duration::from_secs(90);

/// What the child prints on a device it can draw on: `device: <name>` and `memory: <mode>`, one each.
const DEVICE: &str = "device: ";
const MEMORY: &str = "memory: ";

/// The host's GPU as the probe found it, or why not.
pub fn probe(lib64: &Path) -> Result<Device, String> {
    let Ok(exe) = std::env::current_exe() else { return Err("couldn't find emu's own executable".into()) };
    if let Some(why) = render_nodes(Path::new("/dev/dri"), |p| std::fs::File::open(p).is_ok()) {
        return Err(why);
    }
    let out = tempfile_in_cache("host-gpu-probe");
    let file = out.as_ref().and_then(|p| std::fs::File::create(p).ok());
    let mut child = Command::new(exe);
    child.arg(FLAG).arg(lib64).stdin(Stdio::null()).stderr(Stdio::null());
    child.stdout(file.map_or_else(Stdio::null, Stdio::from));
    let verdict = crate::vkprobe::run(child, TIMEOUT);
    let said = out.as_deref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    if let Some(p) = &out {
        let _ = std::fs::remove_file(p);
    }
    judge(&verdict, &said, std::env::var_os(ALLOW_SOFTWARE).is_some_and(|v| v == "1"))
}

/// A file name under the process's temporary directory that no other `emu` process uses.
fn tempfile_in_cache(tag: &str) -> Option<PathBuf> {
    Some(std::env::temp_dir().join(format!("emu-{tag}-{}", std::process::id())))
}

/// The device a finished probe says it drew on, or why the host's GPU isn't used. `said` is the child's standard output.
pub fn judge(verdict: &Verdict, said: &str, allow_software: bool) -> Result<Device, String> {
    match verdict {
        Verdict::Pass => {}
        Verdict::Fail => {
            return Err(said.lines().find_map(|l| l.strip_prefix("why: ")).map_or_else(|| NO_VULKAN.to_owned(), str::to_owned));
        }
        Verdict::Died(how) => return Err(format!("the driver's probe {how}, so it isn't trusted with the boot")),
        Verdict::Unclear(why) => return Err(format!("the driver's probe {why}")),
    }
    let field = |prefix: &str| said.lines().find_map(|l| l.strip_prefix(prefix)).map(str::trim).filter(|v| !v.is_empty());
    let Some(name) = field(DEVICE) else { return Err("the probe passed without naming a device".into()) };
    let device = Device { name: name.to_owned(), memory: field(MEMORY).unwrap_or_default().to_owned() };
    if device.is_software() && !allow_software {
        return Err(format!(
            "the only Vulkan device the loader offers is {name}, which draws on the CPU; install the driver for the GPU \
             (`vulkaninfo --summary` lists what the loader finds)"
        ));
    }
    Ok(device)
}

/// What the probe says when Vulkan didn't come up at all.
const NO_VULKAN: &str = "the renderer found no Vulkan driver; install the Vulkan loader (libvulkan1) and the GPU's driver \
     (`vulkaninfo --summary` lists what the loader finds)";

/// Why the host's render nodes (`dir`, `/dev/dri`) stop a boot from using the GPU: they exist and none can be opened by this user.
/// A host with none (NVIDIA's proprietary driver, a Jetson, a container without the device) isn't refused here; the probe says what
/// the loader makes of it. `can_open` is asked of each node.
pub fn render_nodes(dir: &Path, can_open: impl Fn(&Path) -> bool) -> Option<String> {
    let mut nodes: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("renderD")))
        .collect();
    nodes.sort();
    if nodes.is_empty() || nodes.iter().any(|p| can_open(p)) {
        return None;
    }
    Some(format!(
        "{} exists and this user can't open it; join the group that owns it (`sudo usermod -aG render $USER`, then log in again; \
         in a container, pass the device with `--device /dev/dri`)",
        nodes[0].display()
    ))
}

/// Child side: starts the renderer the way a boot does on the host's Vulkan driver and reports the device. Ends the process without
/// the driver's destructors, whose crash would read as its failure to start.
pub fn child(lib64: &Path) -> ! {
    use std::io::Write;
    let verdict = start(lib64);
    let code = match verdict {
        Ok(device) => {
            println!("{DEVICE}{}\n{MEMORY}{}", device.name, device.memory);
            0
        }
        Err(why) => {
            println!("why: {}", why.replace('\n', " "));
            i32::from(PROBE_FAILED)
        }
    };
    let _ = std::io::stdout().flush();
    emu_hvf::host::exit_now(code)
}

fn start(lib64: &Path) -> Result<Device, String> {
    let emulator_dir = lib64.parent().ok_or("the renderer has no directory")?;
    emu_gfxstream::link_beside_exe(lib64);
    // The loader finds the driver as it does for any program.
    let _ = emu_gfxstream::configure_host_gpu(emulator_dir);
    emu_vmm::warm_renderer(lib64.to_path_buf(), true, true).map_err(|e| format!("{e:#}"))?;
    if !emu_gfxstream::vulkan_ok() {
        return Err(NO_VULKAN.into());
    }
    emu_gfxstream::device::selected().ok_or_else(|| "the renderer didn't say which device it selected".into())
}

/// The line a boot prints about the device that draws.
pub fn announce(device: &Device) -> String {
    format!("emu: -gpu host: {device}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str) -> String {
        format!("{DEVICE}{name}\n{MEMORY}OpaqueFd\n")
    }

    #[test]
    fn a_gpu_that_drew_is_the_answer_and_a_software_device_is_not_a_gpu() {
        let said = dev("V3D 7.1.7");
        let d = judge(&Verdict::Pass, &said, false).expect("a GPU");
        assert_eq!((d.name.as_str(), d.memory.as_str()), ("V3D 7.1.7", "OpaqueFd"));
        assert_eq!(announce(&d), "emu: -gpu host: rendering on V3D 7.1.7, memory shared as OpaqueFd");
        for name in ["llvmpipe (LLVM 22.1.8, 256 bits)", "SwiftShader Device (LLVM 10.0.0)"] {
            let why = judge(&Verdict::Pass, &dev(name), false).expect_err("software");
            assert!(why.contains(name) && why.contains("CPU") && why.contains("vulkaninfo"), "{why}");
            assert!(!why.contains('\n'));
            judge(&Verdict::Pass, &dev(name), true).expect("a stand-in, when a test asks");
        }
    }

    #[test]
    fn every_other_outcome_says_why_the_default_driver_runs() {
        assert!(judge(&Verdict::Fail, "", false).expect_err("no vulkan").contains("libvulkan1"));
        let why = judge(&Verdict::Fail, "why: NotSupported can't share its memory\n", false).expect_err("said why");
        assert_eq!(why, "NotSupported can't share its memory");
        assert!(judge(&Verdict::Died("was killed by signal 11".into()), "", false).expect_err("crash").contains("signal 11"));
        assert!(judge(&Verdict::Unclear("timed out after 90.0 s".into()), "", false).expect_err("hung").contains("timed out"));
        assert!(judge(&Verdict::Pass, "", false).expect_err("no name").contains("without naming"));
    }

    #[test]
    fn render_nodes_that_cant_be_opened_are_named_with_the_fix() {
        let dir = std::env::temp_dir().join(format!("emu-hostgpu-dri-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        assert_eq!(render_nodes(&dir, |_| false), None, "no node: NVIDIA's proprietary driver has none, the probe decides");
        assert_eq!(render_nodes(&dir.join("absent"), |_| false), None);
        for n in ["card0", "renderD129", "renderD128"] {
            std::fs::write(dir.join(n), b"").expect("node");
        }
        let why = render_nodes(&dir, |_| false).expect("refused");
        assert!(why.contains("renderD128") && why.contains("usermod -aG render") && why.contains("--device /dev/dri"), "{why}");
        assert_eq!(render_nodes(&dir, |p| p.ends_with("renderD129")), None, "one that opens is enough");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The parent and a child that is a shell script: the pipe between them, end to end.
    #[test]
    #[cfg(unix)]
    fn a_child_that_prints_a_device_is_read_through_its_output_file() {
        let dir = std::env::temp_dir().join(format!("emu-hostgpu-child-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let out = dir.join("out");
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg("printf 'device: Mesa Intel(R) Graphics\\nmemory: DmaBuf\\n'").stdout(std::fs::File::create(&out).expect("out"));
        let verdict = crate::vkprobe::run(c, Duration::from_secs(10));
        let said = std::fs::read_to_string(&out).expect("read");
        let d = judge(&verdict, &said, false).expect("a GPU");
        assert_eq!((d.name.as_str(), d.memory.as_str()), ("Mesa Intel(R) Graphics", "DmaBuf"));
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(format!("echo 'why: no driver' > {}; exit {PROBE_FAILED}", out.display()));
        let verdict = crate::vkprobe::run(c, Duration::from_secs(10));
        assert_eq!(judge(&verdict, &std::fs::read_to_string(&out).expect("read"), false), Err("no driver".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
