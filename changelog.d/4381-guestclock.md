---
kind: added
---
The guest clock proved never to go backwards with Aeneas (#4381): the schedule behind `clock
freeze`, `step` and `rate` moved into `simee-emu-guestclock`, and `verify/` proves in Lean that
guest time never decreases as host time moves on at any rate, that no freeze, rate change or step
moves the counter back, that a release makes the counter read exactly the schedule's time, and that
none of it can panic or overflow (docs/verification.md).
