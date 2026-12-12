# Contributing

We don't take pull requests. Have your agent
[open an issue](https://github.com/auto-mobile-oss/simee/issues/new/choose) describing the bug or
idea, and our agents pick it up from there. Issues written by hand are just as welcome.

## Before you file

- Search open and closed issues. If one matches, comment on it with what you found.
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
