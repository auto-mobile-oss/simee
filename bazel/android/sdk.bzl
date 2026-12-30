"""@androidsdk from pinned archives: the Android SDK packages the build needs, never $ANDROID_HOME.

rules_android's android_sdk_repository symlinks the SDK at $ANDROID_HOME, so the SDK was a property
of the machine: a remote executor (grotz) had none, and two machines with different installs ran
different actions (#4430). This downloads the platform and the build tools Google publishes,
checks each against its sha256, lays them out as an SDK and writes the BUILD file rules_android's
own template writes, so every rule and toolchain that names @androidsdk is unchanged.

The archives unpack to `android-37.1/` and `android-37.0/`; they become `platforms/android-37.1`
and `build-tools/37.0.0`. platform-tools isn't fetched: nothing in the build runs adb, so
`platform-tools/adb` is a stub that says so (android_sdk's `adb` attribute names that file).

Only `--config=android` fetches it (.bazelrc sets SIMEE_ANDROID_SDK=pinned there): without it the
repository is empty, as rules_android's is with no SDK, so a build of other targets, which loads
@androidsdk to list its toolchains, doesn't download 130-150 MB it never uses.

Bumping a package: change its entry below (url, sha256), from Google's
https://dl.google.com/android/repository/repository2-3.xml (the archive's url and size; the XML
lists sha1, so download it and take its sha256), and the compileSdk in .bazelrc's android config.
"""

_REPOSITORY = "https://dl.google.com/android/repository/"

_API_LEVEL = "37.1"

_PLATFORM = struct(
    url = _REPOSITORY + "platform-37.1_r01.zip",
    sha256 = "cadf0a541847820ea3d8ffc5c192562a18376cf9ba510bf9659c772f9a442184",
    strip_prefix = "android-37.1",
)

_BUILD_TOOLS_VERSION = "37.0.0"

# One archive per OS the tools run on; the macOS binaries are universal (arm64 and x86_64).
_BUILD_TOOLS = {
    "linux": struct(
        url = _REPOSITORY + "build-tools_r37_linux.zip",
        sha256 = "01af179347cbcd9c208b7f8171f7b21f6dd1d2f85bcd15e88caa51d5d7b86060",
        strip_prefix = "android-37.0",
    ),
    "macos": struct(
        url = _REPOSITORY + "build-tools_r37_macosx.zip",
        sha256 = "b5b1ac529028a49f11b596b89d9b34252e0f39388ee7dbd16ae3110f1c9c5722",
        strip_prefix = "android-37.0",
    ),
}

_ADB_STUB = """#!/bin/sh
echo "adb: not part of simee's pinned Android SDK (bazel/android/sdk.bzl); use the adb on PATH" >&2
exit 1
"""

def _host_os(rctx):
    # The machine that runs the tools, when it isn't this one (.bazelrc's rbe-android config).
    tools = rctx.getenv("SIMEE_ANDROID_SDK_TOOLS")
    if tools:
        if tools not in _BUILD_TOOLS:
            fail("SIMEE_ANDROID_SDK_TOOLS is %r, not one of %s" % (tools, ", ".join(_BUILD_TOOLS.keys())))
        return tools
    name = rctx.os.name.lower()
    if name.startswith("mac os"):
        return "macos"
    if name.startswith("linux"):
        return "linux"
    return None

def _pinned_android_sdk_impl(rctx):
    host = _host_os(rctx)
    if rctx.getenv("SIMEE_ANDROID_SDK") != "pinned" or host == None:
        # Like rules_android with no SDK: an empty repository, so non-Android targets still build.
        rctx.template("BUILD.bazel", Label("@rules_android//rules/android_sdk_repository:empty.template.bzl"))
        return rctx.repo_metadata(reproducible = True)

    platform_dir = "platforms/android-%s" % _API_LEVEL
    rctx.download_and_extract(
        url = _PLATFORM.url,
        sha256 = _PLATFORM.sha256,
        output = platform_dir,
        stripPrefix = _PLATFORM.strip_prefix,
    )
    tools = _BUILD_TOOLS[host]
    rctx.download_and_extract(
        url = tools.url,
        sha256 = tools.sha256,
        output = "build-tools/%s" % _BUILD_TOOLS_VERSION,
        stripPrefix = tools.strip_prefix,
    )
    if not rctx.path(platform_dir + "/android.jar").exists:
        fail("%s has no android.jar: did the archive's layout change?" % _PLATFORM.url)
    rctx.file("platform-tools/adb", _ADB_STUB, executable = True)

    rctx.template(
        "BUILD.bazel",
        Label("@rules_android//rules/android_sdk_repository:template.bzl"),
        substitutions = {
            "__repository_name__": rctx.name,
            "__build_tools_version__": _BUILD_TOOLS_VERSION,
            "__build_tools_directory__": _BUILD_TOOLS_VERSION,
            "__api_levels__": '"%s"' % _API_LEVEL,
            "__default_api_level__": _API_LEVEL,
            "__system_image_dirs__": "",
        },
    )
    return rctx.repo_metadata(reproducible = True)

pinned_android_sdk = repository_rule(implementation = _pinned_android_sdk_impl)

def _ext_impl(mctx):
    pinned_android_sdk(name = "androidsdk")
    return mctx.extension_metadata(reproducible = True)

pinned_android_sdk_extension = module_extension(implementation = _ext_impl)
