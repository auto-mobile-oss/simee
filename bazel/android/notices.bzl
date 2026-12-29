"""An app's third-party notices, from the Maven artifacts its Bazel build packages (#4732)."""

_PREFIX = "maven_coordinates="

PackagedInfo = provider(
    "What a target brings to an app that packages it.",
    fields = {
        "coordinates": "depset of the Maven artifacts, `group:artifact:version` with the packaging after an @",
        "packages": "depset of this repository's packages",
    },
)

def _collect_impl(target, ctx):
    own = [tag[len(_PREFIX):] for tag in ctx.rule.attr.tags if tag.startswith(_PREFIX)]
    if getattr(ctx.rule.attr, "neverlink", False):
        return [PackagedInfo(coordinates = depset(), packages = depset())]
    deps = []
    for name in ["deps", "exports", "runtime_deps", "actual"]:
        value = getattr(ctx.rule.attr, name, None) or []
        deps += value if type(value) == "list" else [value]
    # A `neverlink` target is only compiled against, so not packaged (neverlink.bzl).
    infos = [] if ctx.rule.kind == "neverlink" else [d[PackagedInfo] for d in deps if type(d) == "Target" and PackagedInfo in d]
    return [PackagedInfo(
        coordinates = depset(own, transitive = [i.coordinates for i in infos]),
        packages = depset([] if target.label.workspace_name else [target.label.package], transitive = [i.packages for i in infos]),
    )]

packaged = aspect(
    implementation = _collect_impl,
    attr_aspects = ["deps", "exports", "runtime_deps", "actual"],
)

def _maven_artifacts_impl(ctx):
    out = ctx.actions.declare_file(ctx.label.name + ".txt")
    lines = depset(transitive = [d[PackagedInfo].coordinates for d in ctx.attr.deps]).to_list()
    ctx.actions.write(out, "".join([line + "\n" for line in sorted(lines)]))
    return [DefaultInfo(files = depset([out]))]

maven_artifacts = rule(
    implementation = _maven_artifacts_impl,
    attrs = {"deps": attr.label_list(aspects = [packaged])},
    doc = "A text file of the Maven artifacts `deps` package, one coordinate a line.",
)

def third_party_notices(name, deps, notices, licenses, text_of = None, out = None):
    """`<name>/res/raw/aboutlibraries.json`, the notices ProtoViewer's licenses screen reads, or a text file.

    The build fails when `notices` isn't exactly the artifacts the app packages, or one has a
    license `licenses` doesn't have: a dependency nobody reviewed never ships.

    Args:
      name: the target, a resource file.
      deps: what the app packages (its library).
      notices: each artifact's name, owner and license, as scripts/ondevice-bazel-pin.py writes them.
      licenses: the reviewed licenses, one JSON file each with the full text.
      text_of: what the app is, for a text file of its libraries and their license texts instead.
      out: that text file.
    """
    maven_artifacts(name = name + "_artifacts", deps = deps)
    native.genrule(
        name = name,
        srcs = [":" + name + "_artifacts", notices, "//ondevice/android:maven.MODULE.bazel"] + licenses,
        outs = [out or name + "/res/raw/aboutlibraries.json"],
        cmd = " ".join([
            "python3 $(location //bazel/android:notices.py) --out $@",
            "--artifacts $(location :%s_artifacts) --pins $(location //ondevice/android:maven.MODULE.bazel)" % name,
            "--notices $(location %s)" % notices,
            "--license",
        ] + ["$(locations %s)" % f for f in licenses] + (["--text '%s'" % text_of] if text_of else [])),
        tools = ["//bazel/android:notices.py"],
    )
