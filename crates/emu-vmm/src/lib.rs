//! The simee virtual machine: an arm64 board that boots unmodified Android emulator system
//! images on Hypervisor.framework (Apple silicon) or KVM (arm64 Linux).
//!
//! The device models and the vCPU threads' shared half ([`vcpu`]) build and test on any host; the
//! machine that runs them needs a hypervisor backend (`hv`: Hypervisor.framework on Apple
//! silicon, KVM on arm64 Linux) and the GPU renderer.

pub mod acpi;
pub mod audio;
pub mod board;
pub mod boot;
pub mod bt;
pub mod bus;
pub mod clock;
#[cfg(boots)]
mod config;
pub mod devices;
pub mod disk;
pub mod display;
pub mod gdb;
#[cfg(boots)]
mod graphics;
#[cfg(boots)]
mod guest_devices;
pub mod guest_ram;
#[cfg(any(hv, hv_x86, test))]
pub mod hv;
pub mod irq;
pub mod launch;
pub mod layout;
#[cfg(boots)]
mod lifecycle;
#[cfg(hv)]
mod machine;
pub mod modem;
pub mod net;
mod notify;
pub mod pipe;
pub mod profile;
pub mod qcow2;
#[cfg(test)]
mod ram_reports;
#[cfg(target_os = "linux")]
pub mod soft;
pub mod telephony;
pub mod vcpu;
#[cfg(target_os = "linux")]
pub mod vfio_user;
#[cfg(target_os = "linux")]
pub mod vhost_user;
pub mod virtio;
pub mod vmi;
pub mod wake;
pub mod x86;

#[cfg(boots)]
pub use config::{GpuSpec, MachineConfig, VulkanMaps};
pub use disk::{DiskMode, DiskPatch, DiskSpec};
#[cfg(all(boots, target_os = "macos"))]
pub use graphics::runs_without_gl;
#[cfg(boots)]
pub use graphics::{start_renderer, warm_renderer};
#[cfg(boots)]
pub use lifecycle::*;
#[cfg(hv)]
pub use machine::*;
pub use virtio::input::Inputs;

/// Ends a connection from any thread: shuts the socket and wakes whoever is blocked reading it, through
/// this clone or another. On unix `shutdown` does both; on Windows it leaves a blocked read waiting
/// until the peer closes (#5045).
pub fn end_connection(sock: &std::net::TcpStream) {
    let _ = sock.shutdown(std::net::Shutdown::Both);
    // Fails when nothing was waiting. After the shutdown, so a read that starts now ends at once.
    #[cfg(windows)]
    let _ = sim_winpipe::cancel_socket_io(std::os::windows::io::AsSocket::as_socket(sock));
}

/// Called first on every device worker thread: user-initiated QoS, as the vCPUs run. A thread
/// doesn't inherit its spawner's QoS on Darwin (`emu_hvf::host` pins this), so a worker started
/// from a vCPU thread would otherwise run at the default class.
pub(crate) fn device_thread() {
    emu_hvf::host::set_qos(emu_hvf::host::Qos::UserInitiated);
}
