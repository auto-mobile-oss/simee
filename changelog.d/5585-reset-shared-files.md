---
kind: changed
---
Android's `reset` removes the files that came to /sdcard's DCIM, Pictures, Movies, Download and Documents since the
capture, with their media store rows, and lists them in `files_removed` (#5585). That includes files put there by hand
after the capture; `reset` with action `status` lists them first. A baseline captured before this
release holds no file names, and a reset to it removes none: capture it again.
