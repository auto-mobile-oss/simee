#!/bin/bash
# Disassembles runtime functions from a live run of the app without fakes: disas.sh NAME...
cd "$(dirname "$0")" || exit 1
. ./env.sh
LAUNCH_TIMEOUT=40 "$O/launch" "$R" "$H" "$O/view" "$O" pause >"$O/d.log" 2>&1 &
sleep 5
p=$(sed -n 's/^launch: pid //p' "$O/d.log")
args=()
for n in "$@"; do args+=(-o "disassemble -n '$n'"); done
timeout 33 xcrun lldb -b -p "$p" "${args[@]}" -o detach -o quit 2>&1 | grep -E '; |bl |^\(lldb\)|error'
wait
