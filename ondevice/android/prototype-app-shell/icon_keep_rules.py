"""R8 and the icons a prototype may name.

`PrototypeIcons` finds an icon's getter by reflection, which R8 can't see. The names are the contract's
`iconName`; each is a class in five styles.

  icon_keep_rules.py CONTRACT             the rules that keep them, on stdout
  icon_keep_rules.py CONTRACT --check APK fails when a shrunk APK lacks one, or still has the ones no spec can name
"""

import json
import struct
import sys
import zipfile

STYLES = ("filled", "outlined", "rounded", "sharp", "twotone")
PACKAGE = "androidx.compose.material.icons."


def icons(contract):
    with open(contract, encoding="utf-8") as f:
        names = json.load(f)["definitions"]["iconName"]["values"]
    for name in names:
        pascal = "".join(part[:1].upper() + part[1:] for part in name.split("_"))
        for style in STYLES:
            yield f"{PACKAGE}{style}.{pascal}Kt", f"get{pascal}"


def classes(dex):
    """The names of the classes a dex file defines (its header's string, type and class tables)."""

    def u32(at):
        return struct.unpack_from("<I", dex, at)[0]

    strings, types, count, defs = u32(60), u32(68), u32(96), u32(100)
    for i in range(count):
        at = u32(strings + 4 * u32(types + 4 * u32(defs + 32 * i)))
        while dex[at] & 0x80:
            at += 1
        yield dex[at + 1 : dex.index(0, at)].decode("utf-8", "replace")[1:-1].replace("/", ".")


def check(contract, apk):
    with zipfile.ZipFile(apk) as z:
        have = {c for n in z.namelist() if n.endswith(".dex") for c in classes(z.read(n))}
    wanted = {owner for owner, _ in icons(contract)}
    lost = sorted(wanted - have)
    styled = tuple(PACKAGE + style + "." for style in STYLES)
    extra = {c for c in have if c.startswith(styled)} - wanted
    if lost:
        print(f"{apk} lacks {len(lost)} icons a spec may name, {lost[0]} for one")
    # The code draws a few of its own by name in Kotlin.
    if len(extra) > 200:
        print(f"{apk} has {len(extra)} icons no spec can name: R8 didn't shrink it")
    return 1 if lost or len(extra) > 200 else 0


def main():
    if sys.argv[2:3] == ["--check"]:
        return check(sys.argv[1], sys.argv[3])
    for owner, getter in icons(sys.argv[1]):
        print(f"-keep class {owner} {{ public static *** {getter}(...); }}")
    return 0


sys.exit(main())
