---
kind: changed
---
simee's lavapipe is now `lavapipe-26.2.8-14` for hosts and `android-lavapipe-26.2.8-2` for Android in a container. A pipeline keeps
less memory: with `-backend container -gpu lavapipe`, Android's compositor takes about 300 MB in CI instead of about 690 MB (#210).
