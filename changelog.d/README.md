# Changelog fragments

A change that belongs in the release notes adds one file here and never edits `CHANGELOG.md`:
two PRs that insert at the same line of a shared list conflict even when they touch unrelated
code, and two PRs adding two files don't.

`changelog.d/<issue-or-pr number>-<slug>.md`:

```markdown
---
kind: added
---
`network` links (#427): `link {devices, kind: "network"}` joins 2 to 16 devices. Wrap the text
as you would in CHANGELOG.md; write it as a plain paragraph, with no leading `- `.
```

- `kind` is one of `added`, `changed`, `deprecated`, `removed`, `fixed`, `security`.
- The name is the issue or PR number, then a lowercase slug (`427-network-links.md`). Several
  fragments for one issue differ by slug.
- `scripts/release.sh` (through `scripts/release-changelog.py`) moves every fragment into the new
  version's section, under its kind, by number, and deletes the files in the release PR.
- `scripts/release-changelog.py check` (run by `scripts/test-release-changelog.sh`, so by
  `scripts/check.sh` and CI) fails on a bad name, kind or empty entry.

Entries already under `## [Unreleased]` in `CHANGELOG.md` stay there and are released with the
fragments.
