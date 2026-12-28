"""A module's unit tests as the dex `simee host-test` runs on host ART (docs/host-test.md).

Three jars, on the classpath in this order, each an action of its own so an edit dexes only what it
reached: `tests.jar` (the test classes), `project.jar` (the workspace's own code) and `libraries.jar` (what
comes from other repositories). `host_test` in crates/sim-api names them.
"""

load("@rules_java//java:defs.bzl", "JavaInfo", "java_common")

def _host_art_dex_impl(ctx):
    test = ctx.attr.test
    if java_common.JavaRuntimeClasspathInfo in test:
        classpath = test[java_common.JavaRuntimeClasspathInfo].runtime_classpath
    else:
        # All android_local_test says.
        classpath = test[JavaInfo].transitive_runtime_jars

    # What the test library needs and the test's own R classes. Not the runner and its JUnit engines, which
    # change how JUnit 4 reports, nor the mockable android.jar: host ART has a runner and a framework.
    # By owner: android_local_test builds its dependencies in a configuration of its own.
    owners = {jar.owner: True for jar in ctx.attr.test_lib[JavaInfo].transitive_runtime_jars.to_list()}
    owners[test.label] = True
    jars = {"tests": [], "project": [], "libraries": []}
    for jar in classpath.to_list():
        if jar.owner not in owners:
            continue
        if jar.owner == ctx.attr.test_lib.label:
            jars["tests"].append(jar)
        else:
            jars["libraries" if jar.owner.repo_name else "project"].append(jar)

    outs = []
    for name, inputs in jars.items():
        out = ctx.actions.declare_file("%s/%s.jar" % (ctx.label.name, name))
        outs.append(out)
        args = ctx.actions.args()
        args.use_param_file("@%s", use_always = True)
        args.set_param_file_format("multiline")
        args.add_all(["tests" if name == "tests" else "needs", ctx.attr.api])
        args.add_all([ctx.file._android_jar, out])
        args.add_all(inputs)
        ctx.actions.run(
            executable = ctx.executable._dexer,
            arguments = [args],
            inputs = inputs + [ctx.file._android_jar],
            outputs = [out],
            mnemonic = "HostArtDex",
            progress_message = "Dexing %s of %%{label}" % name,
        )
    return [DefaultInfo(files = depset(outs))]

host_art_dex = rule(
    implementation = _host_art_dex_impl,
    attrs = {
        "api": attr.int(default = 35, doc = "The API level of simee's host ART."),
        "test": attr.label(mandatory = True, doc = "The JVM test whose runtime classpath is dexed."),
        "test_lib": attr.label(mandatory = True, doc = "The library on it that holds the test classes."),
        "_android_jar": attr.label(default = "@rules_android//tools/android:android_jar", allow_single_file = True),
        "_dexer": attr.label(default = "//bazel/android/testing:host_art_dexer", executable = True, cfg = "exec"),
    },
)
