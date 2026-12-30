---
kind: added
---
`simee tooling xcode install 27.2 --xip <file|folder>` (`tooling_xcode {action: "install"}`) installs a final Xcode release from a `.xip` downloaded from Apple, with no Homebrew, `xcodes` or Apple ID on the host. It reads only its own private copy, checks the digest (`--xip-sha256`), Apple's signature, the archive's checksums and the app's code signature, replaces nothing, and leaves nothing behind when it fails or is canceled. `--backend native|stock|auto` picks simee's own reader or `xip --expand`; the answer says what of the license and first launch is left for `simee tooling xcode prepare` (#3662).
