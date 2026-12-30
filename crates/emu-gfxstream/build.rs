// The renderer_caps example resolves libraries gfxstream dlopens by bare name the way `emu` does
// (apps/emu/build.rs): through `@executable_path/lib64`, which `link_beside_exe` points at the
// renderer, and `@executable_path/lib64/gles_angle`, where ANGLE's libEGL and libGLESv2 live.
// Without the second, Google's backend finds no EGL during init and crashes.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg-examples=-Wl,-rpath,@executable_path/lib64");
        println!("cargo:rustc-link-arg-examples=-Wl,-rpath,@executable_path/lib64/gles_angle");
    }
}
