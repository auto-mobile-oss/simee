#!/bin/sh
# The icons R8 left in a template: shrunk_icons_test.sh SCRIPT CONTRACT FILE...
# FILE... is what the android_binary builds; the signed APK among them is checked.
script=$1 contract=$2
shift 2
for f in "$@"; do
  case $f in
    *_unsigned.apk) ;;
    *.apk) exec python3 "$script" "$contract" --check "$f" ;;
    *) ;;
  esac
done
echo "no signed APK among: $*"
exit 1
