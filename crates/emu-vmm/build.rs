//! Which hypervisor backend this target gets (`crate::hv`): `hv_hvf` (Hypervisor.framework on
//! Apple silicon) or `hv_kvm` (KVM on arm64 Linux), and `hv` for either: the targets that boot the
//! arm64 machine. `hv_whpx` (the Windows Hypervisor Platform on x86_64 Windows) runs the x86
//! machine (`x86::machine`) and doesn't set `hv`, which names the arm64 machine's targets.
//! Everything else builds the device models only.
fn main() {
    println!("cargo::rustc-check-cfg=cfg(hv, hv_hvf, hv_kvm, hv_whpx)");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    match (os.as_str(), arch.as_str()) {
        ("macos", "aarch64") => println!("cargo::rustc-cfg=hv\ncargo::rustc-cfg=hv_hvf"),
        ("linux", "aarch64") => println!("cargo::rustc-cfg=hv\ncargo::rustc-cfg=hv_kvm"),
        ("windows", "x86_64") => println!("cargo::rustc-cfg=hv_whpx"),
        _ => {}
    }
}
