---
kind: fixed
---
x86 machine: a guest that asks the HPET or the PIT for a period of a few ticks no longer keeps emu's timer thread busy: periods under 100 µs are served at most every 100 µs. The timers' arithmetic is proved in Lean for every register value and uptime (#4816).
