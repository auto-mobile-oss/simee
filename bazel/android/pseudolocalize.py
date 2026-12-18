#!/usr/bin/env python3
"""Writes an app's pseudolocale strings, as Gradle's isPseudoLocalesEnabled has aapt2 do.

    pseudolocalize.py <en-XA out> <ar-XB out> <values/*.xml>...

en-XA ("accented") puts every letter of a translatable string in an accented form, wraps it in
brackets and lengthens it with words, so clipped or hard-coded text shows. ar-XB ("bidi") wraps
each word in right-to-left override marks, so the layout mirrors. Format specifiers (%1$s),
escapes (\\n) and markup are left as they are. It follows aapt2's Pseudolocalizer closely, not
byte for byte: the strings only need to differ from English and keep their placeholders.
"""

import re
import sys
import xml.etree.ElementTree as ET

ACCENTS = dict(zip(
    "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ",
    "åƀçðéƒĝĥîĵķļɱñöþǫŕšţûṽŵẋýžÅƁÇÐÉƑĜĤÎĴĶĻṀÑÖÞǪŔŠŢÛṼŴẊÝŽ",
))
PADDING = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen".split()
RLM, RLO, PDF = "‏", "‮", "‬"
# What a pseudolocale leaves alone: format specifiers, escapes and {placeholders}.
KEEP = re.compile(r"%(\d+\$)?[-#+ 0,(]*\d*(\.\d+)?[a-zA-Z%]|\\.|\{[^}]*\}")


def pieces(text):
    """(kept, text) runs of text."""
    out, at = [], 0
    for m in KEEP.finditer(text):
        out.append((False, text[at:m.start()]))
        out.append((True, m.group()))
        at = m.end()
    out.append((False, text[at:]))
    return out


def accent(text):
    return "".join(p if kept else "".join(ACCENTS.get(c, c) for c in p) for kept, p in pieces(text))


def bidi(text):
    def words(p):
        return re.sub(r"\S+", lambda m: RLM + RLO + m.group() + PDF + RLM, p)
    return "".join(p if kept else words(p) for kept, p in pieces(text))


def texts(element):
    """The element's text and its children's text and tails."""
    yield element, "text"
    for child in element:
        yield from texts(child)
        yield child, "tail"


def localize(element, fn):
    for node, attr in texts(element):
        value = getattr(node, attr)
        if value:
            setattr(node, attr, fn(value))


def expand(element):
    """aapt2 brackets an accented string and lengthens it by about half with padding words."""
    length = sum(len(getattr(n, a) or "") for n, a in texts(element))
    extra, words = max(1, length // 2), []
    for word in PADDING:
        if sum(len(w) + 1 for w in words) >= extra:
            break
        words.append(word)
    element.text = "[" + (element.text or "")
    last = element[-1] if len(element) else None
    if last is not None:
        last.tail = (last.tail or "") + " " + " ".join(words) + "]"
    else:
        element.text += " " + " ".join(words) + "]"


def main():
    accented_out, bidi_out, *sources = sys.argv[1:]
    accented, bidirectional = ET.Element("resources"), ET.Element("resources")
    for source in sources:
        for element in ET.parse(source).getroot():
            if element.tag not in ("string", "plurals", "string-array"):
                continue
            if element.get("translatable") == "false":
                continue
            a = ET.fromstring(ET.tostring(element))
            b = ET.fromstring(ET.tostring(element))
            a.tail = b.tail = "\n"
            if element.tag == "string":
                localize(a, accent)
                expand(a)
                localize(b, bidi)
            else:
                for item in a:
                    localize(item, accent)
                    expand(item)
                for item in b:
                    localize(item, bidi)
            accented.append(a)
            bidirectional.append(b)
    for root, path in ((accented, accented_out), (bidirectional, bidi_out)):
        root.text = "\n"
        ET.ElementTree(root).write(path, encoding="utf-8", xml_declaration=True)


if __name__ == "__main__":
    main()
