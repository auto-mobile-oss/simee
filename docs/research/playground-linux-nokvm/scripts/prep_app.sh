#!/usr/bin/env bash
# prep_app.sh <avd>: from a fresh install, past the Playground's onboarding and login as a guest, so its deep links and
# screens work (waits for each element; uses only simee calls).
. "$(dirname "$0")/env.sh"
avd=$1
"$SIMEE" launch "$avd" "$PKG" --wait-foreground >/dev/null
for t in Skip "Continue as Guest"; do
  for _ in $(seq 40); do
    "$SIMEE" tap "$avd" --on "$t" >/dev/null 2>&1 && break
    sleep 2
  done
  sleep 3
done
for _ in $(seq 30); do "$SIMEE" observe "$avd" 2>/dev/null | grep -q '"Discover"' && { echo "home reached"; exit 0; }; sleep 2; done
echo "home NOT reached"; exit 1
