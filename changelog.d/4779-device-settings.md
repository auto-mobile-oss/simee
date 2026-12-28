---
kind: added
---
More device settings: `locale` sets the 12 or 24 hour clock (`hour_cycle`), `clock {host: true}` returns to the host's time, `screen_lock` takes a `pattern`, `fault doze` takes `light: true`, `location {clear: true}` takes the simulated location away, and `setprop` sets an Android system property and reads it back. On a leased device the clock, the screen lock and system properties are now journaled (#4779).
