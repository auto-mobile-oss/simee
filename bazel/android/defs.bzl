"""Module macros for the on-device Android build.

Every module keeps AutoMobile's (Gradle's) source layout (src/main/kotlin, src/debug/kotlin, src/test/kotlin,
src/main/res, src/main/AndroidManifest.xml), so an import from AutoMobile applies as it is. Bazel
builds the debug variant.

    android_jvm_module   automobile.kotlin-common + kotlin("jvm")  a Kotlin/JVM library
    android_lib_module   automobile.android-library                an Android library
    android_app_module   automobile.android-application            an APK

Each defines the module's library as `:<directory name>` (so `//ondevice/android/protocol` is a
label) or, for an app, the APK under that name, and `:tests` when the module has unit tests: the
module's tests compiled once and run on the JUnit Platform in `shards` JVMs
(//bazel/android/testing), Robolectric on the SDKs in `robolectric_sdks`. docs/bazel.md
"On-device Android".
"""

load("@bazel_skylib//rules:write_file.bzl", "write_file")
load("@rules_android//android:rules.bzl", "android_binary", "android_library", "android_local_test")
load("@rules_java//java:defs.bzl", "java_test")
load("@rules_kotlin//kotlin:android.bzl", "kt_android_library")
load("@rules_kotlin//kotlin:core.bzl", "kt_kotlinc_options")
load("@rules_kotlin//kotlin:jvm.bzl", "kt_jvm_library")
load("@rules_shell//shell:sh_test.bzl", "sh_test")
load("@simee_version//:version.bzl", "SIMEE_VERSION")
load("//bazel/android/testing:host_art_dex.bzl", "host_art_dex")
load(":neverlink.bzl", "neverlink")

# automobile.kotlin-common's opt-ins (//bazel/android/kotlin:kotlinc_options); a module's own are
# added to these.
_OPT_INS = [
    "androidx.compose.material3.ExperimentalMaterial3Api",
    "androidx.media3.common.util.UnstableApi",
    "kotlin.time.ExperimentalTime",
    "kotlin.RequiresOptIn",
    "kotlinx.coroutines.ExperimentalCoroutinesApi",
    "kotlin.ExperimentalUnsignedTypes",
    "kotlinx.coroutines.FlowPreview",
]

_PLUGINS = {
    "compose": "//bazel/android/kotlin:compose",
    "serialization": "//bazel/android/kotlin:serialization",
}

MIN_SDK = 24
TARGET_SDK = 37

_RUNNER = "dev.simee.bazel.testing.ModuleTestRunner"

# The test JVMs' flags.
_TEST_JVM_FLAGS = [
    "-Dfile.encoding=UTF-8",
    "-Dsun.jnu.encoding=UTF-8",
    "-XX:+UseG1GC",
    "-XX:SoftRefLRUPolicyMSPerMB=1",
    "-XX:ReservedCodeCacheSize=128m",
    "-Xmx1g",
    "-Xms512m",
]

# Robolectric 4.18.1's android-all-instrumented jars:
# SDK -> (rules_robolectric repository, version).
_ROBOLECTRIC = {
    24: ("org_robolectric_android_all_instrumented_7_0_0_r1_robolectric_r1_i7", "7.0.0_r1-robolectric-r1-i7"),
    25: ("org_robolectric_android_all_instrumented_7_1_0_r7_robolectric_r1_i7", "7.1.0_r7-robolectric-r1-i7"),
    26: ("org_robolectric_android_all_instrumented_8_0_0_r4_robolectric_r1_i7", "8.0.0_r4-robolectric-r1-i7"),
    27: ("org_robolectric_android_all_instrumented_8_1_0_robolectric_4611349_i7", "8.1.0-robolectric-4611349-i7"),
    28: ("org_robolectric_android_all_instrumented_9_robolectric_4913185_2_i7", "9-robolectric-4913185-2-i7"),
    29: ("org_robolectric_android_all_instrumented_10_robolectric_5803371_i7", "10-robolectric-5803371-i7"),
    30: ("org_robolectric_android_all_instrumented_11_robolectric_6757853_i7", "11-robolectric-6757853-i7"),
    31: ("org_robolectric_android_all_instrumented_12_robolectric_7732740_i7", "12-robolectric-7732740-i7"),
    32: ("org_robolectric_android_all_instrumented_12_1_robolectric_8229987_i7", "12.1-robolectric-8229987-i7"),
    33: ("org_robolectric_android_all_instrumented_13_robolectric_9030017_i7", "13-robolectric-9030017-i7"),
    34: ("org_robolectric_android_all_instrumented_14_robolectric_10818077_i7", "14-robolectric-10818077-i7"),
    35: ("org_robolectric_android_all_instrumented_15_robolectric_14663667_2_i7", "15-robolectric-14663667-2-i7"),
}

def _uniq(labels):
    out = []
    for label in labels:
        if label not in out:
            out.append(label)
    return out

def _neverlink(name, deps):
    if not deps:
        return []
    neverlink(name = name, deps = deps)
    return [":" + name]

def _module_name():
    return native.package_name().split("/")[-1]

def _glob_srcs(dirs):
    return native.glob(
        [d + "/kotlin/**/*.kt" for d in dirs] + [d + "/java/**/*.kt" for d in dirs] +
        [d + "/java/**/*.java" for d in dirs],
        allow_empty = True,
    )

def _kotlinc_options(name, opt_ins):
    """The module's compiler options: the project's (//bazel/android/kotlin:kotlinc_options), with its own opt-ins added."""
    if not opt_ins:
        return None
    kt_kotlinc_options(
        name = name,
        x_lambdas = "indy",
        x_optin = _OPT_INS + opt_ins,
    )
    return ":" + name

def _plugins(compose, serialization):
    return ([_PLUGINS["compose"]] if compose else []) + ([_PLUGINS["serialization"]] if serialization else [])

def _build_config(name, package, fields = {}):
    """<package>.BuildConfig for the debug build type, as AGP generates it."""
    lines = [
        "package %s;" % package,
        "",
        "public final class BuildConfig {",
        "  public static final boolean DEBUG = true;",
        '  public static final String BUILD_TYPE = "debug";',
    ]
    for field, value in sorted(fields.items()):
        if type(value) == "int":
            lines.append("  public static final int %s = %d;" % (field, value))
        else:
            lines.append('  public static final String %s = "%s";' % (field, value))
    lines.append("}")
    write_file(
        name = name,
        out = name + "/" + package.replace(".", "/") + "/BuildConfig.java",
        content = lines + [""],
    )
    return ":" + name

def _robolectric_deps(name, sdks):
    """robolectric-deps.properties naming the module's SDK jars, relative to the file itself."""
    up = "../" * len(native.package_name().split("/")) + "../"
    labels = ["@%s//file" % _ROBOLECTRIC[sdk][0] for sdk in sdks]
    lines = []
    for sdk, label in zip(sdks, labels):
        lines.append(
            "printf '%%s=%s%%s\\n' 'org.robolectric\\:android-all-instrumented\\:%s' $(rlocationpath %s) >> $@" %
            (up, _ROBOLECTRIC[sdk][1], label),
        )
    native.genrule(
        name = name,
        testonly = True,
        srcs = labels,
        outs = [name + ".properties"],
        cmd = ": > $@\n" + "\n".join(lines),
    )
    return ":" + name, labels

def test_class_list(name, lib):
    """The classes of the test library's jar: the runner hands JUnit the top-level ones."""
    native.genrule(
        name = name,
        testonly = True,
        srcs = [lib],
        outs = [name + ".txt"],
        cmd = " ".join([
            "for j in $(locations %s); do case $$j in *-sources.jar|*.srcjar) ;; *.jar)" % lib,
            "unzip -Z1 $$j | grep '\\.class$$' | grep -v '^META-INF/' | grep -v 'module-info'",
            "| sed -e 's/\\.class$$//' -e 's#/#.#g' ;; esac; done | sort -u > $@",
        ]),
    )
    return ":" + name

def _test_srcs(extra_dirs, excludes):
    dirs = ["src/test", "src/testDebug"] + extra_dirs
    return native.glob(
        [d + "/kotlin/**/*.kt" for d in dirs] + [d + "/java/**/*.kt" for d in dirs] + [d + "/java/**/*.java" for d in dirs],
        exclude = excludes,
        allow_empty = True,
    )

def _test_resources():
    return native.glob(["src/test/resources/**"], allow_empty = True)

def _main_files():
    # A module's main sources and manifest, for another module's tests that read them.
    native.filegroup(
        name = "main_files",
        srcs = native.glob(["src/main/**"], allow_empty = True),
        visibility = ["//ondevice/android:__subpackages__"],
    )

def _unit_tests(
        library,
        deps,
        plugins,
        kotlinc_opts,
        android,
        custom_package = None,
        test_deps = [],
        test_srcs_dirs = [],
        test_srcs = [],
        test_excludes = [],
        min_sdk = MIN_SDK,
        manifest = None,
        manifest_values = {},
        return_default_values = False,
        associates = [],
        robolectric_sdks = [],
        test_data = [],
        jvm_flags = [],
        shards = 1,
        manual = False,
        junit_platform = False,
        size = "medium"):
    srcs = _test_srcs(test_srcs_dirs, test_excludes) + test_srcs
    if not srcs:
        return

    # kotlin.test's @Test is a typealias in kotlin-test-junit5 or kotlin-test-junit, which the
    # Kotlin Gradle plugin adds by the test task's framework (useJUnitPlatform or JUnit 4).
    if "@maven//:org_jetbrains_kotlin_kotlin_test" in test_deps:
        test_deps = test_deps + ["@maven//:org_jetbrains_kotlin_kotlin_test_junit5" if junit_platform else "@maven//:org_jetbrains_kotlin_kotlin_test_junit"]
    resources = _test_resources()
    kt_jvm_library(
        name = "test_lib",
        testonly = True,
        srcs = srcs,
        resources = resources,
        resource_strip_prefix = native.package_name() + "/src/test/resources" if resources else None,
        associates = [library] + associates,
        plugins = plugins,
        kotlinc_opts = kotlinc_opts,
        # rules_kotlin refuses a module that is both an associate and a dependency.
        deps = [d for d in _uniq(deps + test_deps + (["//bazel/android:android_jar_neverlink"] if android else [])) if d not in associates],
    )
    classes = test_class_list("test_classes", ":test_lib")

    flags = _TEST_JVM_FLAGS + ["-Dsimee.test.classes=$(rlocationpath %s)" % classes] + jvm_flags
    data = [classes, "//:ondevice_test_data"] + native.glob(["**"], exclude = ["build/**", "BUILD.bazel"]) + test_data
    tags = ["manual"] if manual else []
    if android:
        props, jars = _robolectric_deps("robolectric_deps", robolectric_sdks or [MIN_SDK])
        android_local_test(
            name = "tests_jvm",
            size = size,
            custom_package = custom_package,
            data = data + jars + [props],
            # rules_android names the properties file relative to the runfiles root, but the tests
            # run in the module's directory: the later flag wins.
            jvm_flags = flags + ["-Drobolectric-deps.properties=$${TEST_SRCDIR}/$(rlocationpath %s)" % props],
            # The merged test manifest takes the module's minSdk (an adaptive icon needs 26).
            # An app's tests run against its own manifest (its Application class), as Gradle's do.
            manifest = manifest,
            manifest_values = dict(manifest_values, minSdkVersion = str(min_sdk)),
            robolectric_properties_file = props,
            tags = ["manual"],
            # android_local_test runs only Bazel's own JUnit 4 runner; in_module_dir.sh puts
            # _RUNNER in front of it, which runs the tests instead.
            test_class = _RUNNER,
            # Not test_deps (which :test_lib carries): Gradle's unit tests run against the main
            # variant's merged manifest, without the test libraries' (androidx.test's REORDER_TASKS).
            deps = _uniq([":test_lib", "//bazel/android/testing:runner", library] + deps),
            # runtime_deps go on the classpath ahead of the SDK's stub android.jar. The tests come first,
            # as in Gradle: one may define an android.* class of its own.
            runtime_deps = [":test_lib", "//bazel/android/testing:mockable_android" + ("_defaults" if return_default_values else "")],
        )
    else:
        java_test(
            name = "tests_jvm",
            size = size,
            data = data,
            jvm_flags = flags,
            main_class = _RUNNER,
            tags = ["manual"],
            use_testrunner = False,
            runtime_deps = [":test_lib", "//bazel/android/testing:runner"],
        )

    # Gradle runs a module's tests with the module as the working directory: they read files
    # beside it (src/main/AndroidManifest.xml, ../../test/fixtures) by relative path.
    sh_test(
        name = "tests",
        size = size,
        srcs = ["//bazel/android/testing:in_module_dir.sh"],
        args = ["$(rlocationpath :tests_jvm)", "_main/" + native.package_name()] + (["--android", _RUNNER] if android else []),
        data = [":tests_jvm"],
        shard_count = shards if shards > 1 else None,
        # On grotz a machine runs 16 actions at once whatever each needs. These JVMs keep up to two cores busy
        # (2026-12-28, docs/bazel.md), so each takes two of the 16 places.
        exec_properties = {"min-cores": "2"} if android else {},
        # On this machine Bazel runs only as many at once as fit its memory: each took 1.1 to 2.2 GB, and Bazel
        # counts 100 MB for a test that says nothing.
        tags = tags + (["resources:memory:2000"] if android else []),
    )

    # The same tests as dex, which `simee host-test` builds to run them on host ART.
    host_art_dex(
        name = "tests_dex",
        testonly = True,
        tags = ["manual"],
        test = ":tests_jvm",
        test_lib = ":test_lib",
    )

def android_jvm_module(
        name = None,
        deps = [],
        exports = [],
        neverlink_deps = [],
        serialization = False,
        resources = [],
        resource_strip_prefix = None,
        opt_ins = [],
        test_deps = [],
        test_data = [],
        test_jvm_flags = [],
        junit_platform = False,
        shards = 1,
        tests_manual = False,
        visibility = ["//visibility:public"]):
    """A Kotlin/JVM module.

    Args:
      name: the library's name; defaults to the package's directory name.
      deps: implementation dependencies.
      exports: api dependencies (also compiled against).
      neverlink_deps: compileOnly dependencies.
      serialization: whether the kotlinx.serialization compiler plugin applies.
      resources: Java resources (src/main/resources is always included).
      resource_strip_prefix: the prefix stripped from `resources`.
      opt_ins: the module's own opt-ins (Kotlin's optIn).
      test_deps: testImplementation dependencies.
      test_data: files outside the module its tests read.
      test_jvm_flags: extra JVM flags for the tests.
      junit_platform: whether Gradle's test task uses the JUnit Platform (useJUnitPlatform()),
        which picks kotlin-test's JUnit 5 flavor.
      shards: how many JVMs run the tests.
      tests_manual: run the tests only when named (CI doesn't).
      visibility: who may depend on the library.
    """
    name = name or _module_name()
    plugins = _plugins(False, serialization)
    _main_files()
    opts = _kotlinc_options(name + "_kotlinc_options", opt_ins)
    main_resources = native.glob(["src/main/resources/**"], allow_empty = True)
    kt_jvm_library(
        name = name,
        srcs = _glob_srcs(["src/main"]),
        resources = main_resources + resources,
        resource_strip_prefix = resource_strip_prefix or (native.package_name() + "/src/main/resources" if main_resources else None),
        plugins = plugins,
        kotlinc_opts = opts,
        exports = exports,
        deps = _uniq(deps + exports) + _neverlink(name + "_compile_only", neverlink_deps),
        visibility = visibility,
    )
    _unit_tests(
        ":" + name,
        deps + exports,
        plugins,
        opts,
        android = False,
        test_deps = test_deps,
        test_data = test_data,
        jvm_flags = test_jvm_flags,
        junit_platform = junit_platform,
        shards = shards,
        manual = tests_manual,
    )

def _manifest_for(package, min_sdk):
    return [
        '<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="%s">' % package,
        '    <uses-sdk android:minSdkVersion="%d" />' % min_sdk,
        "</manifest>",
        "",
    ]

def _debug_manifest_lib(name, package, min_sdk, deps):
    """src/debug's manifest (and resources), merged into the APK like a library's."""
    manifest = native.glob(["src/debug/AndroidManifest.xml"], allow_empty = True)
    res = native.glob(["src/debug/res/**"], allow_empty = True)
    if not manifest and not res:
        return []
    if not manifest:
        write_file(name = name + "_manifest", out = name + "/AndroidManifest.xml", content = _manifest_for(package, min_sdk))
        manifest = [":" + name + "_manifest"]
    android_library(
        name = name,
        custom_package = package,
        manifest = manifest[0],
        exports_manifest = 1,
        resource_files = res,
        deps = deps,
    )
    return [":" + name]

def android_lib_module(
        package,
        name = None,
        deps = [],
        exports = [],
        neverlink_deps = [],
        compose = False,
        serialization = False,
        build_config = False,
        opt_ins = [],
        extra_srcs = [],
        assets = [],
        assets_dir = None,
        test_deps = [],
        test_srcs_dirs = [],
        test_srcs = [],
        test_associates = [],
        robolectric_sdks = [],
        test_return_default_values = False,
        test_data = [],
        test_jvm_flags = [],
        shards = 1,
        tests_manual = False,
        visibility = ["//visibility:public"]):
    """An Android library module.

    Args:
      package: the module's namespace (its R and BuildConfig package).
      name: the library's name; defaults to the package's directory name.
      deps: implementation dependencies.
      exports: api dependencies (also compiled against).
      neverlink_deps: compileOnly dependencies.
      compose: whether the Compose compiler applies.
      serialization: whether the kotlinx.serialization compiler plugin applies.
      build_config: whether the module has a BuildConfig (buildFeatures.buildConfig).
      opt_ins: the module's own opt-ins.
      extra_srcs: sources outside src/main and src/debug (a sourceSets directory).
      assets: asset files.
      assets_dir: the directory `assets` are relative to.
      test_deps: testImplementation dependencies.
      test_srcs_dirs: test source directories besides src/test and src/testDebug.
      test_srcs: test sources from other packages (a sourceSets directory outside the module).
      test_associates: other modules whose internals the tests may use (Gradle friend paths).
      robolectric_sdks: the SDKs the module's Robolectric tests run on.
      test_return_default_values: android.jar's methods return defaults in plain JVM tests
        (testOptions.unitTests.isReturnDefaultValues).
      test_data: files outside the module its tests read.
      test_jvm_flags: extra JVM flags for the tests.
      shards: how many JVMs run the tests.
      tests_manual: run the tests only when named (CI doesn't).
      visibility: who may depend on the library.
    """
    name = name or _module_name()
    plugins = _plugins(compose, serialization)
    opts = _kotlinc_options(name + "_kotlinc_options", opt_ins)
    srcs = _glob_srcs(["src/main", "src/debug"]) + extra_srcs
    _main_files()
    if build_config:
        srcs = srcs + [_build_config("build_config", package, {"LIBRARY_PACKAGE_NAME": package})]
    manifest = native.glob(["src/main/AndroidManifest.xml"], allow_empty = True)
    if not manifest:
        write_file(name = "manifest", out = "generated/AndroidManifest.xml", content = _manifest_for(package, MIN_SDK))
        manifest = [":manifest"]
    debug = _debug_manifest_lib(name + "_debug_manifest", package, MIN_SDK, [])
    main_assets = native.glob(["src/main/assets/**"], allow_empty = True)
    kt_android_library(
        name = name,
        srcs = srcs,
        custom_package = package,
        manifest = manifest[0],
        exports_manifest = 1,
        resource_files = native.glob(["src/main/res/**"], allow_empty = True),
        assets = main_assets + assets,
        assets_dir = assets_dir or ("src/main/assets" if main_assets else None),
        plugins = plugins,
        kotlinc_opts = opts,
        exports = exports + debug,
        deps = _uniq(deps + exports) + _neverlink(name + "_compile_only", neverlink_deps),
        visibility = visibility,
    )
    _unit_tests(
        ":" + name,
        deps + exports,
        plugins,
        opts,
        android = True,
        custom_package = package,
        test_deps = test_deps + neverlink_deps,
        test_srcs_dirs = test_srcs_dirs,
        test_srcs = test_srcs,
        associates = test_associates,
        robolectric_sdks = robolectric_sdks,
        return_default_values = test_return_default_values,
        test_data = test_data,
        jvm_flags = test_jvm_flags,
        shards = shards,
        manual = tests_manual,
    )

def android_app_module(
        package,
        application_id,
        name = None,
        min_sdk = MIN_SDK,
        version_code = 1,
        application_id_suffix = "",
        debuggable = True,
        proguard_specs = [],
        deps = [],
        neverlink_deps = [],
        compose = False,
        serialization = False,
        build_config = False,
        opt_ins = [],
        extra_srcs = [],
        manifest = "src/main/AndroidManifest.xml",
        res = [],
        pseudo_locales = False,
        assets = [],
        assets_dir = None,
        test_deps = [],
        test_srcs_dirs = [],
        test_srcs = [],
        test_associates = [],
        robolectric_sdks = [],
        test_data = [],
        test_jvm_flags = [],
        shards = 1,
        tests_manual = False):
    """An application module (automobile.android-application): its debug APK and unit tests.

    Defines :lib (the app's code and resources), :<name> (the APK, versionName simee's version)
    and :tests.

    Args:
      package: the app's namespace.
      application_id: the applicationId.
      name: the APK's name; defaults to the package's directory name.
      min_sdk: minSdk.
      version_code: versionCode.
      application_id_suffix: the debug build type's applicationIdSuffix.
      debuggable: the debug build type's isDebuggable.
      proguard_specs: R8 rule files; with any, R8 shrinks the APK's code (never its resources).
      deps: implementation dependencies.
      neverlink_deps: compileOnly dependencies.
      compose: whether the Compose compiler applies.
      serialization: whether the kotlinx.serialization compiler plugin applies.
      build_config: whether the app has a BuildConfig.
      opt_ins: the module's own opt-ins.
      extra_srcs: sources outside src/main and src/debug (a sourceSets directory).
      manifest: the app's manifest.
      res: resource files besides src/main/res (what a Gradle plugin generates), in a res directory.
      pseudo_locales: the en-XA and ar-XB pseudolocales (the debug build type's isPseudoLocalesEnabled).
      assets: asset files besides src/main/assets.
      assets_dir: the directory `assets` are relative to.
      test_deps: testImplementation dependencies.
      test_srcs_dirs: test source directories besides src/test and src/testDebug.
      test_srcs: test sources from other packages (a sourceSets directory outside the module).
      test_associates: other modules whose internals the tests may use.
      robolectric_sdks: the SDKs the Robolectric tests run on.
      test_data: files outside the module its tests read.
      test_jvm_flags: extra JVM flags for the tests.
      shards: how many JVMs run the tests.
      tests_manual: run the tests only when named (CI doesn't).
    """
    name = name or _module_name()
    plugins = _plugins(compose, serialization)
    opts = _kotlinc_options("lib_kotlinc_options", opt_ins)
    _main_files()
    full_id = application_id + application_id_suffix
    srcs = _glob_srcs(["src/main", "src/debug"]) + extra_srcs
    if build_config:
        srcs = srcs + [_build_config("build_config", package, {
            "APPLICATION_ID": full_id,
            "VERSION_CODE": version_code,
            "VERSION_NAME": SIMEE_VERSION,
        })]

    if pseudo_locales:
        native.genrule(
            name = "pseudo_locales",
            srcs = native.glob(["src/main/res/values/*.xml"]),
            outs = ["pseudo/res/values-en-rXA/strings.xml", "pseudo/res/values-ar-rXB/strings.xml"],
            cmd = "python3 $(location //bazel/android:pseudolocalize.py) $(OUTS) $(SRCS)",
            tools = ["//bazel/android:pseudolocalize.py"],
        )
        res = res + [":pseudo_locales"]
    # The app's code and resources; its manifest only declares minSdk, `manifest` is the APK's.
    write_file(name = "lib_manifest", out = "lib/AndroidManifest.xml", content = _manifest_for(package, min_sdk))
    debug = _debug_manifest_lib("debug_manifest", package, min_sdk, [])
    main_assets = native.glob(["src/main/assets/**"], allow_empty = True)
    kt_android_library(
        name = "lib",
        srcs = srcs,
        custom_package = package,
        manifest = ":lib_manifest",
        resource_files = native.glob(["src/main/res/**"], allow_empty = True) + res,
        assets = main_assets + assets,
        assets_dir = assets_dir or ("src/main/assets" if main_assets else None),
        plugins = plugins,
        kotlinc_opts = opts,
        exports = debug,
        deps = deps + _neverlink("lib_compile_only", neverlink_deps),
        visibility = ["//visibility:private"],
    )
    # AGP resolves a manifest's relative class names (.ProtoViewerApplication) against the
    # namespace; the merger does against the package attribute, or else the applicationId, which a
    # suffix (.dev) makes another package. The APK's manifest names the namespace as its package.
    native.genrule(
        name = "app_manifest",
        srcs = [manifest],
        outs = ["app/AndroidManifest.xml"],
        cmd = "sed '1,/<manifest/s|<manifest|<manifest package=\"%s\"|' $< > $@" % package,
    )
    manifest_values = {
        "applicationId": full_id,
        "debuggable": "true" if debuggable else "false",
        "minSdkVersion": str(min_sdk),
        "targetSdkVersion": str(TARGET_SDK),
        "versionCode": str(version_code),
        "versionName": SIMEE_VERSION,
    }

    # The app's resources again, as the APK's own: Gradle's app module overrides its libraries'
    # resources (playground's app_name), which Bazel does only for the binary's.
    android_binary(
        name = name,
        custom_package = package,
        manifest = ":app_manifest",
        resource_files = native.glob(["src/main/res/**"], allow_empty = True) + res,
        manifest_values = manifest_values,
        proguard_specs = proguard_specs,
        deps = [":lib"],
        visibility = ["//visibility:public"],
    )
    _unit_tests(
        ":lib",
        deps,
        plugins,
        opts,
        android = True,
        custom_package = package,
        test_deps = test_deps + neverlink_deps,
        min_sdk = min_sdk,
        manifest = ":app_manifest",
        manifest_values = manifest_values,
        test_srcs_dirs = test_srcs_dirs,
        test_srcs = test_srcs,
        associates = test_associates,
        robolectric_sdks = robolectric_sdks,
        test_data = test_data,
        jvm_flags = test_jvm_flags,
        shards = shards,
        manual = tests_manual,
    )
