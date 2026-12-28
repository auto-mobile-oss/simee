// Intel macOS (#240): the WebRTC publisher's CryptoKit shim (`str0m-apple-crypto`) links the Swift
// runtime as `@rpath/libswiftCore.dylib` and, for an x86_64 target, leaves the binary no
// `LC_RPATH`, so dyld aborts at launch ("no LC_RPATH's found"). The runtime ships with macOS
// (`/usr/lib/swift`, ABI-stable since 10.14.4); name it. Apple silicon's deployment target
// already finds it, and a second rpath there is a linker warning.
fn main() {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if os == "macos" && arch == "x86_64" {
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
    // Chained fixups: dyld looks each imported symbol up once and patches a page's pointers when it is
    // first touched, not all of them before `main`. The linker's own default for our deployment
    // target (macOS 11) is the older format, though Apple silicon's dyld has read this one since then.
    if os == "macos" && arch == "aarch64" {
        println!("cargo:rustc-link-arg-bins=-Wl,-fixup_chains");
    }
}
