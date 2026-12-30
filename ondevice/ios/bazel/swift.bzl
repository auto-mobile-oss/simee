"""Swift settings and the Mac test macro the on-device iOS BUILD files share.

Apply SWIFT_FEATURES per package with `package(features = SWIFT_FEATURES)`, not in .bazelrc, so
they never reach Swift another module builds.
"""

load("@rules_swift//swift:swift_test.bzl", "swift_test")

# Swift 6 language mode with complete strict concurrency, as Package.swift's
# `.swiftLanguageMode(.v6)` and project.yml's SWIFT_VERSION 6.0 ask.
SWIFT_FEATURES = [
    "swift.enable_v6",
]

# SwiftPM defines SWIFT_PACKAGE; sources shared with the xcodegen targets test it. The targets that
# mirror a Package.swift target pass it.
SWIFTPM_COPTS = ["-DSWIFT_PACKAGE"]

# rules_swift finds XCTest's libraries for a Mac test through xcode-select's symlinks
# (/var/select/developer_dir), which name the Command Line Tools on a Mac where no Xcode is
# selected, simee's self-hosted runners among them. These run paths, after rules_swift's, name the
# Xcode the build ran with: the linker wrapper puts its Developer directory in place of
# __BAZEL_XCODE_DEVELOPER_DIR__.
_XCTEST_RPATHS = [
    "-Wl,-rpath,__BAZEL_XCODE_DEVELOPER_DIR__/Platforms/MacOSX.platform/Developer/" + d
    for d in [
        "usr/lib",
        "Library/Frameworks",
        "Library/PrivateFrameworks",
    ]
]

def mac_swift_test(name, copts = [], linkopts = [], **kwargs):
    """A SwiftPM test target as `swift test` runs it: an XCTest bundle on the Mac.

    Args:
        name: the test target, named as Package.swift's `.testTarget`.
        copts: extra Swift compiler flags (SWIFTPM_COPTS come first).
        linkopts: extra linker flags.
        **kwargs: swift_test's other attributes.
    """
    swift_test(
        name = name,
        module_name = name,
        copts = SWIFTPM_COPTS + copts,
        linkopts = linkopts + _XCTEST_RPATHS,
        **kwargs
    )
