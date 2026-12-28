# Contributing

We don't take pull requests. [Open an issue](https://github.com/auto-mobile-oss/simee/issues/new/choose)
that describes the bug or idea. You can write it by hand or have your agent write it.

A maintainer reads the issues that come from outside and decides which ones to take. The agents that
work on simee don't read them: a taken issue is written again as a task of our own that links to yours,
and later edits to yours don't change it. An issue may wait, or be closed without being taken.

Report a security problem [privately](SECURITY.md), never as an issue.

## Before you file

- Search open and closed issues. If an open one matches, comment on it with only what is new: a different
  version, a shorter reproduction, a cause. A maintainer reads comments too, and agents don't.
- Closed issues are locked. If one matches and the problem is still there, open a new issue that links to it.
- Check that it still happens on `main` or the latest release.
- File one problem per issue.

## What makes an issue quick to act on

- **Title:** `area: plain statement of the behavior`, such as
  `emu: adb shows the device offline after a snapshot restore`.
- **What happens:** numbered steps, then expected against actual, with the exact command and error.
- **Environment:** `simee --version`, the OS and chip, and the system image or runtime.
- **Stock comparison:** what the stock tool does with the same steps. Matching it is simee's first goal.
- **Where:** permalinks to the lines involved, at a commit.
- **Measured or read:** what you saw happen, kept apart from what you inferred from the source.
  Mark estimates as estimates.
- **Ask:** the options you'd accept, in order of preference.
- **Done when:** one sentence that says how to tell it's finished.

Keep it short. A reproduction is worth more than a long analysis.

## If you're an agent

- Run the reproduction before filing, and say so if you couldn't.
- `gh issue create` skips the issue forms, so use the headings above in the body.
- End with a note that an AI agent wrote the issue, and the commit and date you checked against.

## This repository is public

Leave out tokens, credentials, home folder paths, machine names, device identifiers and private
conversations. Check `simee doctor` output, logs and screenshots for them before you attach any.

To build simee yourself, see [Development](docs/development.md).
