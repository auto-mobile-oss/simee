#!/usr/bin/env bash
# Tests scripts/bench/linux-history.py on fixtures; needs no device.
#
#   scripts/bench/test-linux-history.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
py="$here/linux-history.py"
work=$(mktemp -d "${TMPDIR:-/tmp}/test-linux-history.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
ok() { "$@" >/dev/null 2>&1 && echo ok || echo no; }

result() { # file, cpu, cold boot, cold boot samples noisy (0/1)
  cat >"$1" <<JSON
{"runner": {"cpu_model": "$2"},
 "record": {"rounds": 5, "noisy": $([ "$4" = 1 ] && echo '["cold boot: launch until sys.boot_completed, s (emu) IQR/p50 0.30 over its budget 0.20"]' || echo '[]')},
 "medians": {"emu": {"cold boot: launch until sys.boot_completed, s": $3, "memory: PSS of the process tree, MB": 1500, "frames rendered": 90}}}
JSON
}
rec() { # name, cpu, boot, noisy, run
  result "$work/$1.json" "$2" "$3" "$4"
  python3 -I "$py" record "$work/$1.json" --run "https://example.test/runs/$5" --sha 0123456789abcdef0123 --date 2026-01-01T00:00:00Z
}

hist="$work/history.jsonl"
: >"$hist"
for i in 1 2 3; do rec "h$i" "Xeon A" 30 0 "$i" >>"$hist"; done
rec other "Xeon B" 60 0 9 >>"$hist"

rec new_ok "Xeon A" 31 0 10 >"$work/new_ok.json"
python3 -I "$py" compare "$hist" "$work/new_ok.json" >"$work/out_ok.txt"
rc=$?
check "a boot inside the tolerance passes" "$([ "$rc" = 0 ] && echo ok || echo no)"

rec new_slow "Xeon A" 45 0 11 >"$work/new_slow.json"
python3 -I "$py" compare "$hist" "$work/new_slow.json" >"$work/out_slow.txt"
rc=$?
check "a boot 50% slower regresses (exit 3)" "$([ "$rc" = 3 ] && echo ok || echo no)"
check "the report names the measure and its baseline" "$(grep -q 'cold boot.*| 30.00 | 45.00 | +50%' "$work/out_slow.txt" && echo ok || echo no)"
check "the other CPU model's 60 s is not in the baseline" "$(grep -q 'median of the last 3 run' "$work/out_slow.txt" && echo ok || echo no)"
check "a measure that did not move is not listed" "$(grep -q 'PSS' "$work/out_slow.txt" && echo no || echo ok)"

rec new_noisy "Xeon A" 45 1 12 >"$work/new_noisy.json"
check "a noisy measure is not compared" "$(ok python3 -I "$py" compare "$hist" "$work/new_noisy.json")"

rec new_cpu "Xeon C" 90 0 13 >"$work/new_cpu.json"
python3 -I "$py" compare "$hist" "$work/new_cpu.json" >"$work/out_cpu.txt"
rc=$?
check "a CPU model with no history has no baseline and passes" "$([ "$rc" = 0 ] && grep -q 'are needed' "$work/out_cpu.txt" && echo ok || echo no)"

check "a missing history file is an empty one" "$(ok python3 -I "$py" compare "$work/none.jsonl" "$work/new_slow.json")"
cat >"$work/count.py" <<'PY'
import importlib.util, sys
s = importlib.util.spec_from_file_location('h', sys.argv[1]); m = importlib.util.module_from_spec(s); s.loader.exec_module(m)
h = [{'cpu_model': 'x', 'run': str(i), 'medians': {'emu': {'frames rendered': 100}}, 'noisy': []} for i in range(3)]
new = {'cpu_model': 'x', 'run': 'n', 'medians': {'emu': {'frames rendered': 900}}, 'noisy': []}
sys.exit(1 if m.compare(h, new)[0] else 0)
PY
check "a count (frames rendered) is never a regression" "$(ok python3 -I "$work/count.py" "$py")"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
