#!/usr/bin/env python3
"""The CHANGELOG's release step for scripts/release.sh, and the lint for its fragments.

    release-changelog.py <version> <date> [CHANGELOG.md [FRAGMENT_DIR]]
    release-changelog.py check [FRAGMENT_DIR]

A change adds `changelog.d/<issue-or-pr>-<slug>.md` instead of editing CHANGELOG.md, so two PRs
never insert at the same line (changelog.d/README.md). A release moves what is under
"## [Unreleased]" and every fragment under a new "## [<version>] - <date>" heading: a fragment's
bullet goes at the end of its kind's "### " section, kinds in Keep a Changelog's order, fragments
in number order, and the fragment files are deleted. The "## [Unreleased]" heading keeps its
place; only a line that is exactly the heading counts, since the intro may mention it in prose or
backticks. `check` fails on a fragment with a bad name, kind or body.
"""
import pathlib
import re
import sys

HEADING = re.compile(r"^## \[Unreleased\]$", re.MULTILINE)
NEXT_RELEASE = re.compile(r"^## \[", re.MULTILINE)
# Keep a Changelog's order of sections.
KINDS = ["added", "changed", "deprecated", "removed", "fixed", "security"]
NAME = re.compile(r"^(\d+)-[a-z0-9]+(-[a-z0-9]+)*\.md$")
FRAGMENT_DIR = "changelog.d"


class Fragment:
    def __init__(self, path: pathlib.Path, kind: str, number: int, text: str):
        self.path, self.kind, self.number, self.text = path, kind, number, text

    def bullet(self) -> str:
        lines = self.text.splitlines()
        return "\n".join(["- " + lines[0]] + [("  " + l) if l else l for l in lines[1:]])


def parse(path: pathlib.Path) -> "Fragment | str":
    """A fragment, or what is wrong with the file."""
    m = NAME.match(path.name)
    if m is None:
        return f"{path}: name must be <issue-or-pr number>-<lowercase-slug>.md"
    lines = path.read_text().splitlines()
    if len(lines) < 3 or lines[0] != "---":
        return f"{path}: must start with a '---' front matter holding 'kind: <{'|'.join(KINDS)}>'"
    try:
        end = lines.index("---", 1)
    except ValueError:
        return f"{path}: front matter has no closing '---'"
    fields = {}
    for l in lines[1:end]:
        k, sep, v = l.partition(":")
        if not sep:
            return f"{path}: front matter line {l!r} is not 'key: value'"
        fields[k.strip()] = v.strip()
    if set(fields) != {"kind"}:
        return f"{path}: front matter has exactly one field, 'kind' (got {sorted(fields)})"
    if fields["kind"] not in KINDS:
        return f"{path}: kind {fields['kind']!r} is not one of {', '.join(KINDS)}"
    text = "\n".join(lines[end + 1 :]).strip()
    if not text:
        return f"{path}: no entry text after the front matter"
    if text.startswith(("- ", "#")):
        return f"{path}: write the entry as plain text, without a leading '- ' or heading"
    return Fragment(path, fields["kind"], int(m.group(1)), text)


def collect(directory: pathlib.Path) -> "tuple[list[Fragment], list[str]]":
    """Every fragment in number order (ties by name), and the problems found."""
    frags, problems, seen = [], [], {}
    for p in sorted(directory.glob("*.md")) if directory.is_dir() else []:
        if p.name.lower() == "readme.md":
            continue
        if p.name.lower() in seen:
            problems.append(f"{p}: differs from {seen[p.name.lower()]} only by case")
        seen[p.name.lower()] = p
        r = parse(p)
        if isinstance(r, str):
            problems.append(r)
        else:
            frags.append(r)
    frags.sort(key=lambda f: (KINDS.index(f.kind), f.number, f.path.name))
    return frags, problems


def merge(body: str, frags: "list[Fragment]") -> str:
    """The Unreleased body with each fragment's bullet at the end of its kind's section."""
    parts = re.split(r"^(### .*)$", body, flags=re.MULTILINE)
    preamble, sections = parts[0], {}
    for title, text in zip(parts[1::2], parts[2::2]):
        sections[title[4:].strip().lower()] = text.strip("\n")
    for f in frags:
        have = sections.get(f.kind, "")
        sections[f.kind] = (have + "\n" if have else "") + f.bullet()
    order = [k for k in KINDS if k in sections] + [k for k in sections if k not in KINDS]
    out = preamble.strip("\n")
    for k in order:
        out += ("\n\n" if out else "") + f"### {k.capitalize()}\n\n{sections[k]}"
    return out


def release(text: str, version: str, day: str, frags: "list[Fragment]" = ()) -> str:
    m = HEADING.search(text)
    if m is None:
        sys.exit("CHANGELOG.md has no '## [Unreleased]' section")
    rest = text[m.end() :]
    n = NEXT_RELEASE.search(rest)
    body, after = (rest[: n.start()], rest[n.start() :]) if n else (rest, "")
    body = merge(body, list(frags)) if frags else body.strip("\n")
    section = f"## [{version}] - {day}" + (f"\n\n{body}" if body else "")
    return text[: m.end()] + f"\n\n{section}\n" + (f"\n{after}" if after else "")


def main(argv: "list[str]") -> int:
    if argv[:1] == ["check"]:
        _, problems = collect(pathlib.Path(argv[1] if len(argv) > 1 else FRAGMENT_DIR))
        for p in problems:
            print(p, file=sys.stderr)
        return 1 if problems else 0
    version, day = argv[0], argv[1]
    p = pathlib.Path(argv[2] if len(argv) > 2 else "CHANGELOG.md")
    frags, problems = collect(pathlib.Path(argv[3] if len(argv) > 3 else FRAGMENT_DIR))
    if problems:
        sys.exit("\n".join(problems))
    p.write_text(release(p.read_text(), version, day, frags))
    for f in frags:
        f.path.unlink()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
