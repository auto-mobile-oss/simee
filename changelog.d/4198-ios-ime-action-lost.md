---
kind: fixed
---
iOS `ime_action` with the hardware keyboard connected (#4198) runs the field's action every time: it
now presses Return once the keyboard's return key is checked. The tap it sent before was lost as the
software keyboard went away again, about half the time, while the call answered as if it had worked.
