---
kind: fixed
---
Prototypes on Android (#4058): the audio `route` names the output media plays through (API 33 and
later), not any connected one, and muting the stream or switching outputs updates it; every
`proximityNear` change arrives; a second biometric call while a prompt is up answers
`too_many_in_flight`, and Android 10 takes a device PIN with no biometric enrolled; and one
cancelled piece of work no longer stops a prototype's realtime messages.
