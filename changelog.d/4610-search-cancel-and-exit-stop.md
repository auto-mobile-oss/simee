---
kind: fixed
---
A canceled `lookFor` search says what it really did (#4610): "nothing was sent" when no swipe went out, "may have landed" for a swipe that failed unsure, the cut swipe's own error (an alert button it pressed included), and "has scrolled" only after a swipe was answered. A recording stop that panics while the server exits no longer holds the exit for the full 600 s.
