"""Info.plist files written from Starlark dicts.

Xcode generates Info.plist keys from `INFOPLIST_KEY_*` build settings (project.yml's
GENERATE_INFOPLIST_FILE); rules_apple has no equivalent, so a BUILD file declares the keys as a
dict and this writes them as an XML plist rules_apple merges (`infoplists`).
"""

load("@bazel_skylib//rules:write_file.bzl", "write_file")

def info_plist(name, values, **kwargs):
    """Declares `<name>.plist` with the given keys.

    Args:
        name: the target; the output is `<name>.plist`.
        values: the Info.plist keys and values (strings, booleans, numbers, lists, dicts).
        **kwargs: common attributes such as `visibility`.
    """
    write_file(
        name = name + "_json",
        out = name + ".plist.json",
        content = [json.encode_indent(values, indent = "  ")],
        **kwargs
    )

    # plutil reads JSON and ships with macOS, where Apple bundles build.
    native.genrule(
        name = name,
        srcs = [name + "_json"],
        outs = [name + ".plist"],
        cmd = "/usr/bin/plutil -convert xml1 -o $@ $<",
        **kwargs
    )
