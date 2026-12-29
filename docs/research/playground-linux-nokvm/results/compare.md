| measure | baseline (n=3) | optimized (n=3) |
|---|---|---|
| boot to sys.boot_completed (s) | 98.3 (94.67-99.03) | 92.64 (91.62-94.9) |
| boot to launcher in front (s) | 111.6 (111.2-112.6) | 107.6 (104.8-107.7) |
| emu start to the app's first screen usable (s) | 152.2 (151.6-154.5) | 138.5 (135.3-138.8) |
| cold start, median of 3 (s) | 15.47 (15.41-15.84) | 5.614 (5.519-5.708) |
| warm start, median of 3 (s) | 5.244 (5.208-5.468) | 1.417 (1.287-1.547) |
| list scroll: frame p50 (ms) | 750 (550-900) | 81 (77-85) |
| list scroll: frame p90 (ms) | 950 (850-1200) | 117 (113-121) |
| list scroll: janky frames (%) | 100 (90.62-100) | 38.06 (32.63-43.5) |
| list scroll: frames drawn in 12 swipes (gfxinfo) | 23 (20-32) | 183.5 (177-190) |
| list scroll: fps (frames monitor, last 5 s) | 11 (11-11) | 15 (15-23) |
| screen changes: frame p50 (ms) | 750 (550-850) | 400 (400-400) |
| screen changes: frame p90 (ms) | 3450 (3400-3750) | 800 (800-800) |
| screen changes: janky frames (%) | 91.67 (83.72-91.67) | 98.34 (96.67-100) |
| observe call (ms) | 2819 (2655-2853) | 1944 (1864-1945) |
| screenshot call (ms) | 23 (21-25) | 21 (20-22) |
| tap call (ms) | 29 (28-29) | 28 (26-30) |
| explore, 10 interactions (s) | 148.1 (143.3-174.7) | 87.44 (83.12-88.25) |
| host CPU idle, app in front (emu cores) | 0.21 (0.21-0.22) | 0.23 (0.22-0.28) |
| host CPU scrolling (emu cores) | 2.06 (2.04-2.13) | 2.95 (2.92-2.96) |
| host CPU screen changes (emu cores) | 2.21 (2.2-2.23) | 1.19 (1.19-1.3) |
| host CPU exploring (emu cores) | 2.28 (2.27-2.28) | 2.06 (2.05-2.07) |
| emu RSS at the end (MiB) | 3263 (3256-3296) | 3247 (3202-3258) |
| emu peak RSS (MiB) | 3263 (3256-3296) | 3247 (3202-3258) |
| guest RAM resident (MiB, console `memory`) | 2030 (2025-2032) | 2044 (2043-2045) |
| app PSS (MiB, mem_meminfo) | 146.3 (144.7-147.9) | 121.6 (121.3-121.9) |
| host steal during boot (jiffies of 0) | 2 (2-3) | 3 (3-3) |
| host steal, idle window (cores) | 0 (0-0) | 0 (0-0) |
