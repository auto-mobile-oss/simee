---
kind: fixed
---
iOS: the first `tap` by selector after a `launch` waits until the element holds still (0.5 s, 4 s at most) and answers `after_launch`; it could be dropped, or press the row that had moved there. A tap by `x` and `y` doesn't wait.
