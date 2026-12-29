//! Which hypervisor backend this target gets (`crate::hv`): `hv_hvf` (Hypervisor.framework on
//! Apple silicon) or `hv_kvm` (KVM on arm64 Linux), and `hv` for either: the targets that boot the
//! arm64 machine. The x86 machine (`x86::machine`) has `hv_whpx` (the Windows Hypervisor Platform on x86_64
//! Windows) or `hv_kvm_x86` (KVM on x86_64 Linux), and `hv_x86` for either. They don't set `hv`,
//! which names the arm64 machine's targets.
//! `boots` names the targets whose machine boots Android: `hv`'s, and KVM on x86_64 Linux.
//! Everything else builds the device models only.
fn main() {
    println!("cargo::rustc-check-cfg=cfg(hv, hv_hvf, hv_kvm, hv_x86, hv_whpx, hv_kvm_x86, boots)");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    match (os.as_str(), arch.as_str()) {
        ("macos", "aarch64") => println!("cargo::rustc-cfg=hv\ncargo::rustc-cfg=hv_hvf\ncargo::rustc-cfg=boots"),
        ("linux", "aarch64") => println!("cargo::rustc-cfg=hv\ncargo::rustc-cfg=hv_kvm\ncargo::rustc-cfg=boots"),
        ("windows", "x86_64") => println!("cargo::rustc-cfg=hv_x86\ncargo::rustc-cfg=hv_whpx"),
        ("linux", "x86_64") => println!("cargo::rustc-cfg=hv_x86\ncargo::rustc-cfg=hv_kvm_x86\ncargo::rustc-cfg=boots"),
        _ => {}
    }
}
