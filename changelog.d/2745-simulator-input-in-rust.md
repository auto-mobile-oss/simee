---
kind: fixed
---
iOS: swiping, dragging or pinching on several simulators at once no longer loses part of each gesture. simee now writes the simulator's input messages itself instead of calling SimulatorKit's builders, one of which dropped every move that came within 16 ms of the process's last one, whichever device it was for (#2745).
