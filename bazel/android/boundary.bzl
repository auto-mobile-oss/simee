"""What an on-device module may package: a test that fails when a dependency crosses the line."""

load(":notices.bzl", "PackagedInfo", "packaged")

def _dependency_boundary_test_impl(ctx):
    info = ctx.attr.dep[PackagedInfo]
    allowed = [m.label.package for m in ctx.attr.modules] + [ctx.label.package]
    found = ["//" + p for p in info.packages.to_list() if p.startswith("ondevice/") and p not in allowed]
    unused = {a: True for a in ctx.attr.allowed_artifacts}
    for artifact in info.coordinates.to_list():
        name = ":".join(artifact.split(":")[:2])
        if name in ctx.attr.allowed_artifacts:
            unused.pop(name, None)
        elif [g for g in ctx.attr.forbidden_groups if artifact.startswith(g + ":")]:
            found.append(artifact)
    script = ctx.actions.declare_file(ctx.label.name + ".sh")
    lines = ["#!/bin/sh"]
    lines += ["echo '%s packages %s, which it must not (docs/bazel.md)'" % (ctx.attr.dep.label, f) for f in sorted(found)]
    lines += ["echo '%s no longer packages %s: take it out of allowed_artifacts'" % (ctx.attr.dep.label, a) for a in sorted(unused)]
    ctx.actions.write(script, "\n".join(lines + ["exit %d" % (1 if found or unused else 0), ""]), is_executable = True)
    return [DefaultInfo(executable = script)]

dependency_boundary_test = rule(
    implementation = _dependency_boundary_test_impl,
    attrs = {
        "allowed_artifacts": attr.string_list(doc = "`group:artifact` of forbidden groups that it may package, and must: one it doesn't is a failure too."),
        "dep": attr.label(mandatory = True, aspects = [packaged], doc = "The module's library."),
        "forbidden_groups": attr.string_list(doc = "Maven groups it must not package, however deep."),
        "modules": attr.label_list(doc = "The other modules of ondevice/ it may package, however deep."),
    },
    test = True,
    doc = "Fails when `dep` packages a module that `modules` doesn't list or an artifact of a forbidden group.",
)
