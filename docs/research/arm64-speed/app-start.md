# App start and install on simee's own arm64 CPU (#6235)

One lane of the arm64 speed campaign: what an app start and an app install make the guest do. Shared `ubuntu-24.04-arm`
runners, so none of these numbers are publishable; compare only within one job (runners differ by up to 1.7 times).

## How it is measured

`soft-arm-boot.yml` with `starts=1` runs `scripts/soft-arm-starts.sh` after `boot completed`, in one guest session:

| Part | What it does |
|---|---|
| `early` | cold starts of Messaging and Settings at once after adb answers, with the boot's own work still running |
| `census` | guest properties, dexopt state, disks (read-ahead, page size), CPU time by process over 30 s, pressure, load |
| `trace` | Perfetto (scheduling, binder, page cache, block I/O, atrace `am wm view res dalvik pm`) of Settings' first start, a second cold start, and Messaging's first start; traces are artifacts |
| `filters` | Settings and Messaging under `reset`, `extract`, `verify`, `speed-profile`, `speed`: compile time, the compiled files the process maps, three settled cold starts each |
| `knobs` | framework restarts with zygote settings (USAP pool, JIT thresholds, heap, JIT off, GC), three settled cold starts each; the first and last set are the image's own, to show drift |
| `install` | `adb install -r` and `pm install -r` of Settings' own APK, and the cold starts after |

Starts are labelled `early` (load average still high) or measured after the one-minute load average is under 2.
`boots` entries take `parts` and `knobs` (`a|b|c`, see the script) to choose what runs.

## Results

Not measured yet.
