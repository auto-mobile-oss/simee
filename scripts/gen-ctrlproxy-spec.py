#!/usr/bin/env python3
"""Regenerates sim-core's CtrlProxy message tables and fixtures from AutoMobile's Android protocol module.

    scripts/gen-ctrlproxy-spec.py <protocol-src-dir>

<protocol-src-dir> holds WebSocketRequest.kt, WebSocketResponse.kt and the `WebSocket*Test.kt` files
of `android/protocol` (auto-mobile-oss/auto-mobile; `src/main/kotlin/.../protocol` and
`src/test/kotlin/.../protocol` copied side by side). It writes, under crates/sim-core:

  src/ctrlproxy/spec.rs                  every `@SerialName` message class and its required fields
  testdata/ctrlproxy/kotlin-types.json   the message type names, read by a plain scan of the sources
  testdata/ctrlproxy/payloads.json       the JSON literals the Kotlin tests decode or expect
  testdata/ctrlproxy/synthesized.json    for each type no test literal covers, a minimal payload built from
                                         its required fields (what the tests never spell out)

A message class is a data class whose header ends in `: WebSocketRequest()` or `: WebSocketResponse()`;
its constructor parameters are read with a bracket-aware splitter, not line by line.
"""

import json
import re
import sys
from pathlib import Path

OUT = Path(__file__).resolve().parent.parent / "crates/sim-core"


def strip_comments(src):
    src = re.sub(r"/\*.*?\*/", "", src, flags=re.S)
    return re.sub(r"(?m)(^|\s)//.*$", "", src)


def balanced(src, open_at):
    """The index just past the bracket matching src[open_at]."""
    pairs = {"(": ")", "[": "]", "{": "}", "<": ">"}
    depth = 0
    i = open_at
    in_str = False
    while i < len(src):
        c = src[i]
        if in_str:
            if c == "\\":
                i += 1
            elif c == '"':
                in_str = False
        elif c == '"':
            in_str = True
        elif c in "([{":
            depth += 1
        elif c in ")]}":
            depth -= 1
            if depth == 0:
                return i + 1
        i += 1
    raise ValueError("unbalanced bracket")


def split_top(params):
    """Splits on commas outside brackets, generics and strings."""
    out, depth, cur, in_str, i = [], 0, "", False, 0
    while i < len(params):
        c = params[i]
        if in_str:
            cur += c
            if c == "\\":
                i += 1
                cur += params[i]
            elif c == '"':
                in_str = False
        elif c == '"':
            in_str = True
            cur += c
        elif c in "([{<":
            depth += 1
            cur += c
        elif c in ")]}>":
            depth -= 1
            cur += c
        elif c == "," and depth == 0:
            out.append(cur)
            cur = ""
        else:
            cur += c
        i += 1
    if cur.strip():
        out.append(cur)
    return out


def top_level_eq(s):
    depth = 0
    for i, c in enumerate(s):
        if c in "([{<":
            depth += 1
        elif c in ")]}>":
            depth -= 1
        elif c == "=" and depth == 0:
            return i
    return -1


def enum_names(*sources):
    return {m for s in sources for m in re.findall(r"\benum\s+class\s+(\w+)", s)}


def data_names(*sources):
    return {m for s in sources for m in re.findall(r"\bdata\s+class\s+(\w+)", s)}


def kind_of(ty, custom, enums, objects):
    ty = ty.strip()
    if custom or ty.endswith("?"):
        # A nullable parameter without a default must be present but may be `null`.
        return "Any"
    base = ty.split("<")[0]
    table = {
        "String": "Str",
        "Int": "Int",
        "Long": "Int",
        "Short": "Int",
        "Double": "Num",
        "Float": "Num",
        "Boolean": "Bool",
        "List": "Array",
        "Set": "Array",
        "Array": "Array",
        "JsonArray": "Array",
        "Map": "Object",
        "JsonObject": "Object",
    }
    if base in table:
        return table[base]
    if base in enums:
        return "Str"
    if base in objects:
        return "Object"
    # JsonElement, enums and classes of other files: any JSON value.
    return "Any"


def messages(src, parent, enums, objects):
    """[(wire name, class name, correlated, [(field, kind)])] of every `parent` subclass."""
    found = []
    pat = re.compile(r'@SerialName\("([^"]+)"\)\s*((?:@\w+(?:\([^)]*\))?\s*)*)(?:data\s+)?class\s+(\w+)\s*\(')
    for m in pat.finditer(src):
        end = balanced(src, m.end() - 1)
        tail = src[end : end + 160]
        if not re.match(r"\s*:\s*" + parent + r"\(\)", tail):
            continue
        required, correlated = [], False
        for p in split_top(src[m.end() : end - 1]):
            p = p.strip()
            custom = bool(re.search(r"@Serializable\(\s*with\s*=", p))
            p = re.sub(r"@\w+(\((?:[^()]|\([^()]*\))*\))?\s*", "", p)
            eq = top_level_eq(p)
            head, default = (p, None) if eq < 0 else (p[:eq], p[eq + 1 :])
            pm = re.match(r"(?:override\s+)?val\s+(\w+)\s*:\s*(.+)$", head.strip(), re.S)
            if not pm:
                raise ValueError(f"unreadable parameter of {m.group(3)}: {p!r}")
            name, ty = pm.group(1), pm.group(2)
            if name == "requestId":
                correlated = True
                continue
            if default is None:
                required.append((name, kind_of(ty, custom, enums, objects)))
        found.append((m.group(1), m.group(3), correlated, required))
    return found


def type_names(src, parent):
    """The wire names, by a scan that doesn't parse parameters: each `@SerialName` and the first
    `: Parent()` after it that no other `@SerialName` precedes."""
    names, pending = [], None
    for m in re.finditer(r'@SerialName\("([^"]+)"\)|:\s*' + parent + r"\(\)", src):
        if m.group(1):
            pending = m.group(1)
        elif pending:
            names.append(pending)
            pending = None
    return names


def rust_spec(name, correlated, required):
    fields = ", ".join(f'("{n}", Kind::{k})' for n, k in required)
    one = f'    MessageSpec {{ name: "{name}", correlated: {str(correlated).lower()}, required: &[{fields}] }},\n'
    if len(one) <= 140:
        return one
    return (
        f'    MessageSpec {{\n        name: "{name}",\n        correlated: {str(correlated).lower()},\n'
        f"        required: &[{fields}],\n    }},\n"
    )


LITERAL = re.compile(r'"""(.*?)"""', re.S)


def payloads(path):
    """[{test, json, accepted}]: the JSON object literals of one Kotlin test file.

    `$name` is replaced by an earlier literal bound to `val name`; a literal whose text still holds
    `$` is skipped. `accepted` is false for a literal a test expects the decoder to refuse."""
    src = path.read_text()
    bound, out = {}, []
    tests = [m.start() for m in re.finditer(r"@Test", src)] + [len(src)]
    for m in LITERAL.finditer(src):
        text = m.group(1).strip()
        bind = re.search(r"val\s+(\w+)\s*=\s*$", src[: m.start()])
        if bind:
            bound[bind.group(1)] = text
        for k, v in bound.items():
            text = text.replace("$" + k, v)
        if "$" in text or not text.startswith("{"):
            continue
        try:
            value = json.loads(text)
        except ValueError:
            continue
        if not isinstance(value, dict) or not isinstance(value.get("type"), str):
            continue
        before = src[max(0, m.start() - 90) : m.start()]
        nxt = min(t for t in tests if t > m.start())
        after = src[m.end() : nxt]
        refused = "assertFailsWith" in before
        if not refused and "assertFailsWith" in after:
            first = re.search(r"assertFailsWith|assertEquals|assertIs|assertTrue|assertNull", after)
            refused = bool(first) and first.group(0) == "assertFailsWith"
        out.append({"test": path.name, "json": value, "accepted": not refused})
    return out


SAMPLE = {"Str": "x", "Int": 1, "Num": 1.5, "Bool": True, "Array": [], "Object": {}, "Any": {}}


def synthesize(messages, covered):
    out = {}
    for name, _, correlated, required in messages:
        if name in covered:
            continue
        body = {"type": name}
        if correlated:
            body["requestId"] = "r1"
        body.update({field: SAMPLE[kind] for field, kind in required})
        out[name] = body
    return out


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    root = Path(sys.argv[1])
    req_src = strip_comments((root / "WebSocketRequest.kt").read_text())
    res_src = strip_comments((root / "WebSocketResponse.kt").read_text())
    enums = enum_names(req_src, res_src)
    objects = data_names(req_src, res_src)
    reqs = messages(req_src, "WebSocketRequest", enums, objects)
    ress = messages(res_src, "WebSocketResponse", enums, objects)
    req_names, res_names = type_names(req_src, "WebSocketRequest"), type_names(res_src, "WebSocketResponse")
    assert [r[0] for r in reqs] == req_names, "the class parser and the name scan disagree on requests"
    assert [r[0] for r in ress] == res_names, "the class parser and the name scan disagree on responses"

    spec = (
        "// Generated by scripts/gen-ctrlproxy-spec.py from the `@SerialName` message classes of AutoMobile's\n"
        "// `android/protocol` (`WebSocketRequest.kt`, `WebSocketResponse.kt`; auto-mobile-oss/auto-mobile): each\n"
        "// message type with the fields its Kotlin class declares without a default. Do not edit by hand.\n\n"
        "use super::{Kind, MessageSpec};\n\n"
        "/// Every request type CtrlProxy decodes.\npub const REQUESTS: &[MessageSpec] = &[\n"
    )
    for name, _, _, required in reqs:
        spec += rust_spec(name, True, required)
    spec += "];\n\n/// Every response and push event type CtrlProxy sends.\npub const RESPONSES: &[MessageSpec] = &[\n"
    for name, _, correlated, required in ress:
        spec += rust_spec(name, correlated, required)
    spec += "];\n"
    (OUT / "src/ctrlproxy/spec.rs").write_text(spec)

    data = OUT / "testdata/ctrlproxy"
    data.mkdir(parents=True, exist_ok=True)
    (data / "kotlin-types.json").write_text(
        json.dumps({"requests": sorted(req_names), "responses": sorted(res_names)}, indent=2) + "\n"
    )
    found = []
    for f in sorted(root.glob("WebSocket*Test.kt")):
        found += payloads(f)
    (data / "payloads.json").write_text(json.dumps(found, indent=1) + "\n")
    covered = {p["json"]["type"] for p in found if p["accepted"]}
    synthesized = {"requests": synthesize(reqs, covered), "responses": synthesize(ress, covered)}
    (data / "synthesized.json").write_text(json.dumps(synthesized, indent=1) + "\n")
    print(f"{len(reqs)} requests, {len(ress)} responses, {len(found)} test payloads")


if __name__ == "__main__":
    main()
