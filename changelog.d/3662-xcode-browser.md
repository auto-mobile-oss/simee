---
kind: added
---
`simee tooling xcode install 27.2` with no `--xip` gets Xcode through your browser: simee opens the release's page at developer.apple.com, you sign in there, and simee installs the `.xip` from your Downloads folder with the same checks as before. `simee tooling setup --xcode` does that by default and no longer installs Homebrew, `xcodes` or `aria2`; `--backend stock` uses an `xcodes` you already have, and `xcode install --backend stock` also `mas` for the newest release. When the file isn't there yet, or no browser can open, the answer is `needs_download` with the address, and the same call goes on. A setup plan saved before this that installs Homebrew has to be reviewed again (#3662).
