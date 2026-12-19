---
kind: fixed
---
Android reader P3s (#4537, #4545, #4562): a window whose root read timed out says `incomplete: "root_timeout"`, not `null_root`, and one the pool couldn't start (all 8 workers stuck) says `read_busy`; the AutoMobile view's `truncation` includes the reader's own cuts, as `a11y_tree`'s does; a late active-window result is recycled; a server whose exit mark couldn't be written is still stopped for a locale restart; `locale`'s `restart_ms` leaves out the server's stop; and the host and the server write the exit file through temp files of their own.
