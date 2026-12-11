---
kind: fixed
---
iOS boot can't hang silently (#2380): the simulator service calls have a deadline, boot reports per-stage progress, and a timeout names the stage; a device stuck in Creating, Shutting Down or Unknown has a way out (#2381).
