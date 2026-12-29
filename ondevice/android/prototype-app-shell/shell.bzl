"""What the template apps a prototype is stamped from have in common (docs/prototype.md): `base` here, `map` in map/."""

SHELL_DEPS = [
    "//ondevice/android/protocol",
    "//ondevice/android/prototype-compose",
    "//ondevice/android/prototype-recorder",
    "//ondevice/android/prototype-video-media3",
    "@maven//:androidx_activity_activity_compose",
    "@maven//:androidx_compose_foundation_foundation",
    "@maven//:androidx_compose_material3_material3",
    "@maven//:androidx_core_core_ktx",
    "@maven//:androidx_core_core_splashscreen",
    "@maven//:org_jetbrains_kotlinx_kotlinx_coroutines_core",
    "@maven//:org_jetbrains_kotlinx_kotlinx_serialization_json",
]

# R8's rules for both: a template holds the code a prototype can reach, not all of its libraries' (#5729).
SHELL_PROGUARD_SPECS = [
    "//ondevice/android/prototype-app-shell:shell.pro",
    "//ondevice/android/prototype-app-shell:icon_keep_rules",
]

SHELL_TEST_DEPS = [
    "@maven//:junit_junit",
    "@maven//:org_jetbrains_kotlinx_kotlinx_coroutines_test",
    "@maven//:org_robolectric_robolectric",
]
