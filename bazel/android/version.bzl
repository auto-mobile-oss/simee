"""simee's version, read from Cargo.toml, as @simee_version//:version.bzl's SIMEE_VERSION.

The on-device APKs' versionName is simee's own version, as scripts/ondevice-build.sh passes it to
Gradle (-PVERSION_NAME), so a checkout's CtrlProxy APK passes `ctrlproxy_apk`'s version check
(#3332). The repository is fetched again whenever Cargo.toml changes.
"""

def _simee_version_impl(rctx):
    cargo = rctx.read(Label("//:Cargo.toml"), watch = "yes")
    version = None
    in_package = False
    for line in cargo.splitlines():
        line = line.strip()
        if line.startswith("["):
            in_package = line == "[workspace.package]"
            continue
        if in_package and line.startswith("version") and "=" in line:
            version = line.split("=", 1)[1].strip().strip('"')
            break
    if not version:
        fail("no version in Cargo.toml's [workspace.package]")
    rctx.file("BUILD.bazel", 'exports_files(["version.bzl"])\n')
    rctx.file("version.bzl", 'SIMEE_VERSION = "%s"\n' % version)

simee_version_repository = repository_rule(implementation = _simee_version_impl)

def _ext_impl(_mctx):
    simee_version_repository(name = "simee_version")

simee_version = module_extension(implementation = _ext_impl)
