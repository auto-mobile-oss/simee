---
kind: fixed
---
Android's `notification` taps and dismisses with `backend: stock`, and on API 30 with both backends (#5745). By the stock path it failed with "the screen doesn't show them" over an open shade, and on API 30 it found no row. A row partly under the shade's shelf is now swiped above it, so dismissing the last one shown works.
