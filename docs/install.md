# Installing simee

Each [release](https://github.com/kaeawc/simee/releases) carries the command-line tools and the
desktop window for every host it supports. Every file has a `.sha256` beside it
(`shasum -a 256 -c <file>.sha256` checks it).

Homebrew and Scoop install the desktop window with the command line, and `simee ui` opens it:

```sh
brew install kaeawc/tap/simee && simee ui     # macOS (Apple silicon), Linux x86_64
scoop install simee && simee ui               # Windows
```

| Host | Command line (`simee`, `emu`) and desktop | Other downloads |
| --- | --- | --- |
| macOS, Apple silicon | `brew install kaeawc/tap/simee` | `simee-v<version>-aarch64-apple-darwin.tar.gz` (command line), `simee-v<version>-aarch64-apple-darwin.dmg` (desktop), or `brew install --cask kaeawc/tap/simee-desktop` for the app in `/Applications` |
| macOS, Intel | `simee-v<version>-x86_64-apple-darwin.tar.gz` | `simee-v<version>-x86_64-apple-darwin.dmg` (desktop) |
| Linux x86_64 | `brew install kaeawc/tap/simee` | `simee-v<version>-x86_64-unknown-linux-gnu.tar.gz`, `simee-desktop-v<version>-x86_64-unknown-linux-gnu.tar.gz` |
| Linux arm64 | `brew install kaeawc/tap/simee` (no desktop yet) | `simee-v<version>-aarch64-unknown-linux-gnu.tar.gz` |
| Windows x86_64 (Android only) | `scoop install simee` (and a "simee" Start menu entry) | `simee-v<version>-x86_64-pc-windows-msvc.zip`, or `simee-v<version>-x86_64-pc-windows-msvc.msi` |

`simee ui` looks for the desktop beside the CLI first (where Homebrew and Scoop put it), then in
`/Applications` and `~/Applications` on macOS. The `simee-desktop-v<version>-<target>` archives
(`.tar.gz`, `.zip` on Windows) hold the desktop alone, at the archive's root: `simee.app` on
macOS, `simee-desktop` on Linux, `simee-desktop.exe` on Windows; you rarely need them by hand.

## macOS: the disk image

Open the `.dmg` and drag `simee` onto the Applications folder beside it.

Releases are not yet signed with an Apple Developer ID or notarized, so the first launch is
blocked. On macOS 15 and later:

1. Open `simee` from Applications. macOS says it can't verify the developer; choose **Done**.
2. Open **System Settings → Privacy & Security**, scroll to Security, and choose **Open Anyway**
   beside the message about `simee`. Confirm with your password.
3. Open `simee` again and choose **Open**. macOS remembers the choice.

macOS 14 and earlier also accept Control-click → **Open** in Finder. A Homebrew cask install skips
none of this while the app is unsigned; the formula's copy (`brew install kaeawc/tap/simee`, opened
with `simee ui`) is not quarantined, so it opens without asking. The command-line `emu` from a tarball can need the same
Open Anyway the first time it runs (it is ad-hoc signed with the hypervisor entitlement), or
`xattr -d com.apple.quarantine emu` on the extracted file.

## Windows: the installer

The `.msi` installs for the current user only, with no administrator prompt, into
`%LOCALAPPDATA%\Programs\simee`: `simee.exe`, `emu.exe`, `emulator\emu.exe` and
`simee-desktop.exe`. It adds that folder to your user `PATH` (open a new terminal to pick it up)
and a **simee** entry to the Start menu, which opens the desktop. A newer `.msi` replaces the
installed version; **Settings → Apps → Installed apps → simee → Uninstall** removes it, its
Start menu entry and its `PATH` entry. Uninstalling (the MSI or `scoop uninstall simee`) leaves
`%LOCALAPPDATA%\simee`, simee's state folder (your devices' records, recordings, the desktop's
settings): delete it by hand to remove everything. CI installs, opens and uninstalls each release
both ways on a fresh Windows runner ([development.md](development.md#developing-on-windows)).

The installer and the programs are not yet code-signed, so SmartScreen stops the first run with
"Windows protected your PC": choose **More info**, then **Run anyway**. The same applies to
`simee-desktop.exe` from the zip.

Scoop installs the same programs from the zip; don't install both ways, or two `simee` folders
end up on `PATH`.

## Linux: the desktop

Extract `simee-desktop` and run it. It needs Vulkan and xkbcommon at run time (Debian and
Ubuntu: `libvulkan1 libxkbcommon0`, and a Vulkan driver such as `mesa-vulkan-drivers`).

How releases are built, signed and published to Homebrew and Scoop:
[release-packages.md](release-packages.md).
