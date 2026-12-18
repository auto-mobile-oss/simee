"""compileOnly: compile against dependencies without packaging them."""

load("@rules_java//java/common:java_common.bzl", "java_common")
load("@rules_java//java/common:java_info.bzl", "JavaInfo")

def _neverlink_impl(ctx):
    infos = []
    for dep in ctx.attr.deps:
        for jar in dep[JavaInfo].transitive_compile_time_jars.to_list():
            infos.append(JavaInfo(output_jar = jar, compile_jar = jar, neverlink = True))
    return [java_common.merge(infos)] if infos else []

neverlink = rule(
    implementation = _neverlink_impl,
    attrs = {"deps": attr.label_list(providers = [JavaInfo])},
    doc = "The compile-time jars of `deps` (transitively), as a dependency that isn't packaged: Gradle's compileOnly.",
)
