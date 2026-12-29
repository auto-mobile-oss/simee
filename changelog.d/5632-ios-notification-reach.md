---
kind: fixed
---
iOS: `notification` scrolls to a row before it touches it when the row lies in the pile at the bottom edge or under the status bar. A swipe there could dismiss another notification. It no longer takes the buttons of iOS's own question "Keep receiving notifications?" for the row's either, nor the list's own `Clear`, which made a reply fail once older notifications were listed (#5632).
