---
kind: fixed
---
On an Android AVD with `hw.lcd.vsync` above 60, `scroll`, `drag_path`, `drag_and_drop`, `pinch`, `multi_touch`, `stylus`, touchpad swipes and swipes on
a second display move at least once a frame of the display, as `swipe` already did. The emulator sends its frames to every client at the
display's rate instead of at most 60 a second, traces judge an app's frames against that rate (`refresh_hz` in the summary),
and `scene_record` takes up to 120 frames a second.
