# iPad pencil probe

Logs each touch and hover it receives, with force and angles, to `pen.log` in its temporary
directory ([../ipad-pencil.md](../ipad-pencil.md)). To build and run it on a booted iPad simulator:

```bash
mkdir -p Pen.app && cp Info.plist Pen.app/
xcrun -sdk iphonesimulator swiftc -parse-as-library -target arm64-apple-ios18.0-simulator main.swift -o Pen.app/Pen
codesign -s - -f Pen.app
xcrun simctl install <udid> Pen.app && xcrun simctl launch <udid> dev.simee.penprobe
simee stylus <udid> 400 600 --to 900 600 --pressure 200 --tilt 0.6
cat "$(xcrun simctl get_app_container <udid> dev.simee.penprobe data)/tmp/pen.log"
```
