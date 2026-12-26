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
 "record": {"rounds": ${ROUNDS:-5}, "cores": 4, "load1_start": ${LOAD:-1.0}, "publishable": false, "not_publishable": [${NP:-}], "noisy": $([ "$4" = 1 ] && echo '["cold boot: launch until sys.boot_completed, s (emu) IQR/p50 0.30 over its budget 0.20"]' || echo '[]')},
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

ROUNDS=1 rec few "Xeon A" 99 0 14 >"$work/few.out" 2>"$work/few.err"
rc=$?
check "a 1-round run is not entered (exit 4, nothing on stdout)" "$([ "$rc" = 4 ] && [ ! -s "$work/few.out" ] && grep -q 'at least 3' "$work/few.err" && echo ok || echo no)"
LOAD=5 rec busy "Xeon A" 99 0 15 >"$work/busy.out" 2>"$work/busy.err"
rc=$?
check "a run that started on a loaded runner is not entered" "$([ "$rc" = 4 ] && grep -q 'not below 4' "$work/busy.err" && echo ok || echo no)"
# Ineligible lines in the history (1 round; started on a loaded runner) must not be baselines. Put
# three of them in, written by hand since `record` refuses to: without the filter the median of the
# last five lines is 300 s and a 45 s boot looks fine.
line() { # cpu, cold boot, rounds, load, run
  printf '{"cpu_model": "%s", "run": "%s", "rounds": %s, "load1_start": %s, "cpus": 4, "noisy": [], "medians": {"emu": {"cold boot: launch until sys.boot_completed, s": %s}}}\n' "$1" "$5" "$3" "$4" "$2"
}
{
  cat "$hist"
  line "Xeon A" 300 1 1.0 h1
  line "Xeon A" 300 5 9.0 h2
  line "Xeon A" 300 2 1.0 h3
} >"$work/hist2.jsonl"
python3 -I "$py" compare "$work/hist2.jsonl" "$work/new_slow.json" >"$work/out_h2.txt"
rc=$?
check "history lines from ineligible runs are not baselines" "$([ "$rc" = 3 ] && grep -q '| 30.00 | 45.00 |' "$work/out_h2.txt" && echo ok || echo no)"

# A regression that lasts must not become its own baseline: after four regressed nights the issue
# is still open, and only a run back near 30 s closes it.
cp "$hist" "$work/hist3.jsonl"
codes=""
for i in 1 2 3 4; do
  rec "night$i" "Xeon A" 45 0 "2$i" >"$work/night$i.json"
  python3 -I "$py" compare "$work/hist3.jsonl" "$work/night$i.json" --append >/dev/null
  codes="$codes $?"
done
check "a regression: reported once (3), then unchanged (5, 5, 5)" "$([ "$codes" = " 3 5 5 5" ] && echo ok || echo no)"
rec worse "Xeon A" 60 0 30 >"$work/worse.json"
python3 -I "$py" compare "$work/hist3.jsonl" "$work/worse.json" --append >/dev/null
rc=$?
check "a regression whose numbers moved over 10% is reported again (3)" "$([ "$rc" = 3 ] && echo ok || echo no)"
rec still "Xeon A" 45 0 31 >"$work/still.json"
python3 -I "$py" compare "$work/hist3.jsonl" "$work/still.json" >"$work/out_still.txt"
rc=$?
check "after five regressed nights the baseline is still 30 s: still regressed" "$([ "$rc" != 0 ] && grep -q '| 30.00 | 45.00 |' "$work/out_still.txt" && echo ok || echo no)"
rec back "Xeon A" 31 0 32 >"$work/back.json"
python3 -I "$py" compare "$work/hist3.jsonl" "$work/back.json" >"$work/out_back.txt"
rc=$?
check "a run back near the baseline recovers (0, 'No measure is worse')" "$([ "$rc" = 0 ] && grep -q '^No measure is worse' "$work/out_back.txt" && echo ok || echo no)"

check "a missing history file is an empty one" "$(ok python3 -I "$py" compare "$work/none.jsonl" "$work/new_slow.json")"
cat >"$work/count.py" <<'PY'
import importlib.util, sys
s = importlib.util.spec_from_file_location('h', sys.argv[1]); m = importlib.util.module_from_spec(s); s.loader.exec_module(m)
h = [{'cpu_model': 'x', 'run': str(i), 'medians': {'emu': {'frames rendered': 100}}, 'noisy': []} for i in range(3)]
new = {'cpu_model': 'x', 'run': 'n', 'medians': {'emu': {'frames rendered': 900}}, 'noisy': []}
sys.exit(1 if m.compare(h, new)[0] else 0)
PY
check "a count (frames rendered) is never a regression" "$(ok python3 -I "$work/count.py" "$py")"

# summarize.py check's verdict decides admission, except the gate and noise every runner has.
cat >"$work/gate.json" <<'JSON'
{"runner": {"cpu_model": "Xeon A"},
 "record": {"rounds": 5, "cores": 4, "load1_start": 1.0, "noisy": [], "publishable": false,
   "not_publishable": ["the quiet gate did not run (disabled (--no-quiet-gate))", "noisy: x (emu) IQR/p50 0.30 over its budget 0.10"]},
 "medians": {"emu": {"cold boot: launch until sys.boot_completed, s": 30}}}
JSON
python3 -I "$py" record "$work/gate.json" --run r/40 --sha 0123456789ab >"$work/gate.out" 2>/dev/null
rc=$?
check "a run whose only check reasons are the gate and noise is entered, its verdict recorded" \
  "$([ "$rc" = 0 ] && grep -q '"publishable": false' "$work/gate.out" && grep -q 'quiet gate did not run' "$work/gate.out" && echo ok || echo no)"
python3 -I - "$here" "$work/gate.json" >"$work/github.json" <<'PY'
import importlib.util, json, sys
spec = importlib.util.spec_from_file_location("summarize", sys.argv[1] + "/summarize.py")
summarize = importlib.util.module_from_spec(spec)
spec.loader.exec_module(summarize)
run = json.load(open(sys.argv[2]))
run["record"]["not_publishable"].append(summarize.GITHUB_RUNNER)
print(json.dumps(run))
PY
python3 -I "$py" record "$work/github.json" --run r/43 --sha 0123456789ab >"$work/github.out" 2>/dev/null
rc=$?
check "being a GitHub runner's (#453) doesn't keep a run out" \
  "$([ "$rc" = 0 ] && grep -q 'a GitHub runner: only for' "$work/github.out" && echo ok || echo no)"
sed 's/"noisy: x[^"]*"/"thermal pressure at the end of the run (serious)"/' "$work/gate.json" >"$work/thermal.json"
python3 -I "$py" record "$work/thermal.json" --run r/41 --sha 0123456789ab >"$work/thermal.out" 2>"$work/thermal.err"
rc=$?
check "any other check reason keeps the run out (exit 4)" \
  "$([ "$rc" = 4 ] && [ ! -s "$work/thermal.out" ] && grep -q 'thermal pressure' "$work/thermal.err" && echo ok || echo no)"

# The stock arm: android-boot.sh's result, emu against the pinned SDK emulator in the same job.
stock() { # file, rounds, sdk cold boot, emu cold boot, noisy measure entry (or empty)
  cat >"$1" <<JSON
{"record": {"rounds": $2, "cores": 4, "load1_start": ${STOCKLOAD:-1.0}, "noisy": [${5:+\"$5\"}], "publishable": false,
   "not_publishable": ["the quiet gate did not run (disabled (--no-quiet-gate))"$([ "$2" -lt 3 ] && echo ', "1 round (publishing needs 3 or more, and --quick is a smoke test)"')]},
 "medians": {"emu": {"cold: launch until sys.boot_completed, s": $4},
             "SDK emulator": {"cold: launch until sys.boot_completed, s": $3}}}
JSON
}
srec() { # name, run, sdk boot, emu boot, rounds, noisy
  result "$work/$1.json" "Xeon S" 30 0
  stock "$work/$1-stock.json" "${5:-3}" "$3" "$4" "${6:-}"
  python3 -I "$py" record "$work/$1.json" --stock "$work/$1-stock.json" --run "r/$2" --sha 0123456789ab
}
: >"$work/hs.jsonl"
for i in 1 2 3; do srec "s$i" "5$i" 28 25 >>"$work/hs.jsonl"; done
check "the stock arm's medians are recorded as 'stock arm: <arm>'" \
  "$(grep -q '"stock arm: SDK emulator"' "$work/hs.jsonl" && grep -q '"stock arm: emu"' "$work/hs.jsonl" && echo ok || echo no)"
srec sdkslow 60 56 25 >"$work/sdkslow.json"
python3 -I "$py" compare "$work/hs.jsonl" "$work/sdkslow.json" >"$work/out_sdk.txt"
rc=$?
check "the SDK emulator is a control: twice as slow is a note, not a regression" \
  "$([ "$rc" = 0 ] && grep -q "control: the pinned SDK emulator's cold: launch until sys.boot_completed, s was 56 against a baseline of 28 (+100%)" "$work/out_sdk.txt" && echo ok || echo no)"
srec emuslow 61 28 40 >"$work/emuslow.json"
python3 -I "$py" compare "$work/hs.jsonl" "$work/emuslow.json" >"$work/out_semu.txt"
rc=$?
check "emu slower in the stock arm regresses" \
  "$([ "$rc" = 3 ] && grep -q '| stock arm: emu | cold: launch until sys.boot_completed, s | 25.00 | 40.00 |' "$work/out_semu.txt" && echo ok || echo no)"
srec emunoisy 62 28 40 3 "cold: launch until sys.boot_completed, s (emu) IQR/p50 0.30 over its budget 0.10" >"$work/emunoisy.json"
check "a noisy stock-arm measure is not compared" "$(ok python3 -I "$py" compare "$work/hs.jsonl" "$work/emunoisy.json")"
srec few 63 28 40 1 >"$work/stockfew.json"
python3 -I "$py" compare "$work/hs.jsonl" "$work/stockfew.json" >"$work/out_sfew.txt"
rc=$?
check "a 1-round stock arm is left out of the record and the report says why" \
  "$([ "$rc" = 0 ] && grep -q '"stock_left_out"' "$work/stockfew.json" && ! grep -q '"stock arm: emu"' "$work/stockfew.json" && grep -q 'stock arm not recorded' "$work/out_sfew.txt" && echo ok || echo no)"
python3 -I "$py" record "$work/s1.json" --stock "$work/none.json" --run r/64 --sha 0123456789ab >"$work/nostock.json" 2>/dev/null
check "a missing stock result is left out, not fatal" \
  "$(grep -q '"stock_left_out": "unreadable' "$work/nostock.json" && echo ok || echo no)"

STOCKLOAD=5 srec loaded 65 28 40 >"$work/loaded.json"
check "a stock arm that started on a loaded runner is left out, with the load as the reason" \
  "$(grep -q '"stock_left_out": "1-minute load 5 at the start' "$work/loaded.json" && ! grep -q '"stock arm: emu"' "$work/loaded.json" && echo ok || echo no)"

# A measure noisy in a baseline run is skipped as a baseline value: three baselines hold a stock
# emu boot of 100 s marked noisy, so only the three quiet ones (25 s) form the baseline.
: >"$work/hn.jsonl"
for i in 1 2 3; do srec "n$i" "7$i" 28 25 >>"$work/hn.jsonl"; done
for i in 4 5; do
  srec "n$i" "7$i" 28 100 3 "cold: launch until sys.boot_completed, s (emu) IQR/p50 0.30 over its budget 0.10" >>"$work/hn.jsonl"
done
srec nnew 79 28 40 >"$work/nnew.json"
python3 -I "$py" compare "$work/hn.jsonl" "$work/nnew.json" >"$work/out_hn.txt"
rc=$?
check "a stock measure noisy in a baseline run is skipped when forming the baseline" \
  "$([ "$rc" = 3 ] && grep -q '| stock arm: emu | cold: launch until sys.boot_completed, s | 25.00 | 40.00 |' "$work/out_hn.txt" && echo ok || echo no)"

python3 -I "$py" record "$work/s1.json" --run r/80 --sha 0123456789ab >"$work/absent.json" 2>/dev/null
python3 -I "$py" record "$work/s1.json" --stock-missing "the stock step failed" --run r/81 --sha 0123456789ab >"$work/absent2.json" 2>/dev/null
python3 -I "$py" compare "$work/hs.jsonl" "$work/absent.json" >"$work/out_abs.txt"
check "an absent stock arm is recorded and the report says so" \
  "$(grep -q '"stock_left_out": "no result file"' "$work/absent.json" && grep -q 'stock arm not recorded: no result file' "$work/out_abs.txt" && grep -q '"stock_left_out": "the stock step failed"' "$work/absent2.json" && echo ok || echo no)"

# N straight skips raise the noise alert; a quiet run resets the count.
: >"$work/hz.jsonl"
for i in 1 2 3; do rec "z$i" "Xeon A" 30 0 "9$i" >>"$work/hz.jsonl"; done
codes=""
for i in 1 2 3 4 5; do
  rec "zn$i" "Xeon A" 30 1 "10$i" >"$work/zn$i.json"
  python3 -I "$py" compare "$work/hz.jsonl" "$work/zn$i.json" --append >"$work/out_zn$i.txt"
  codes="$codes $?"
done
check "four noisy skips in a row raise no alert, the fifth does" \
  "$(! grep -q 'Noise alert' "$work/out_zn4.txt" && grep -q 'Noise alert: measure cold boot: launch until sys.boot_completed, s has been too noisy to compare for 5 runs' "$work/out_zn5.txt" && echo ok || echo no)"
rec zq "Xeon A" 30 0 110 >"$work/zq.json"
python3 -I "$py" compare "$work/hz.jsonl" "$work/zq.json" --append >/dev/null
rec zn6 "Xeon A" 30 1 111 >"$work/zn6.json"
python3 -I "$py" compare "$work/hz.jsonl" "$work/zn6.json" >"$work/out_zn6.txt"
check "a quiet run resets the count" "$(grep -q 'Noise alert' "$work/out_zn6.txt" && echo no || echo ok)"

NP='"5 rounds (publishing needs 3 or more, and --quick is a smoke test)"' rec quick "Xeon A" 30 0 120 >"$work/quick.out" 2>"$work/quick.err"
rc=$?
check "--quick with 5 rounds is refused (exit 4)" \
  "$([ "$rc" = 4 ] && [ ! -s "$work/quick.out" ] && grep -q -- '--quick' "$work/quick.err" && echo ok || echo no)"

# A record from before the verdict was recorded has no not_publishable (or noisy_streak).
cat >"$work/legacy.json" <<'JSON'
{"runner": {"cpu_model": "Xeon A"}, "record": {"rounds": 5, "cores": 4, "load1_start": 1.0},
 "medians": {"emu": {"cold boot: launch until sys.boot_completed, s": 30}}}
JSON
python3 -I "$py" record "$work/legacy.json" --run r/130 --sha 0123456789ab >"$work/legacy.out" 2>/dev/null
rc=$?
{
  cat "$hist"
  printf '{"cpu_model": "Xeon A", "run": "old", "rounds": 5, "load1_start": 1.0, "cpus": 4, "medians": {"emu": {"cold boot: launch until sys.boot_completed, s": 30}}}\n'
} >"$work/hl.jsonl"
check "a legacy record without not_publishable is read without crashing" \
  "$([ "$rc" = 0 ] && python3 -I "$py" compare "$work/hl.jsonl" "$work/new_ok.json" --append >/dev/null 2>&1 && echo ok || echo no)"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
