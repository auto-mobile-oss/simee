# Scoop manifest for the desktop

The Windows release zip carries `simee-desktop.exe` beside `simee.exe` and `emu.exe` (#2013).
The bucket, `kaeawc/scoop-simee`, is a separate repository that `release.yml` does not update;
after the first release with the desktop, change `bucket/simee.json` there:

```diff
-    "bin": ["simee.exe", "emu.exe"],
+    "bin": ["simee.exe", "emu.exe"],
+    "shortcuts": [["simee-desktop.exe", "simee"]],
```

`bin` stays as it is (the CLI and the emulator). `shortcuts` adds a "simee" entry to the Start
menu that opens the desktop, and `scoop uninstall simee` removes it. `autoupdate` and `hash`
need no change: the zip keeps its name and layout, and the desktop is inside it. If the manifest
lists files in `bin` by a `simee-v$version-x86_64-pc-windows-msvc` subdirectory, the shortcut
target takes the same `extract_dir`-relative path as `simee.exe`.

The desktop is not signed, so SmartScreen may warn on first run; winget, MSIX and code signing
are a separate decision (#2013).
