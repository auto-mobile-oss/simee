---
kind: fixed
---
`observe` and settings changes on Android no longer fail with a bare "No such file or directory" when `java` is a placeholder or `JAVA_HOME` names a JDK that is gone (#5575). simee builds its on-device programs with the first JDK that works (`SIMEE_JAVAC`, `JAVA_HOME`, the PATH, Android Studio's), and with none the error names each one tried and what is wrong with it. `simee doctor` has a row for the JDK.
