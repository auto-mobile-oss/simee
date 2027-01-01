# display-inventory fixtures

Copied unchanged from AutoMobile (commit `70ee1eb20e`, Apache-2.0, see `LICENSE`):
`test/fixtures/android-display/` and `test/fixtures/android-fold-displays/`, each with its own
README and `provenance.jsonc`. Captured output, not hand-written.

Left out: the two complete `dumpsys SurfaceFlinger` dumps (`fold-*-surfaceflinger-full.txt`,
115 KB); the tests read only the `--display-id` captures. Their README rows still name them.

`app-displays/` is simee's own capture (2026-12-25, an Android 16 emulator in Spanish): the logical
displays of `dumpsys display` and `dumpsys SurfaceFlinger --displays`, with an app's private virtual
display (a sample app holding a `Presentation`) and one developer overlay display.
