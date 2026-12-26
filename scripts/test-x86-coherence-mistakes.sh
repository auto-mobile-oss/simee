#!/usr/bin/env bash
# x86-coherence-mistakes.sh in a small repository with a stub cargo: a mistake that is found, one that isn't, one that doesn't compile
# and one whose code has moved. And a test that finds nothing, because it fails without a mistake or isn't there.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
failed=0
check() {
  if [[ $2 == "$3" ]]; then echo "ok   $1"; else
    echo "FAIL $1: $2, not $3"
    failed=1
  fi
}

repo=$tmp/repo
mistakes=$repo/crates/emu-x86soft/tests/mistakes
mkdir -p "$repo/scripts" "$mistakes" "$tmp/bin"
cp "$root/scripts/x86-coherence-mistakes.sh" "$repo/scripts/"
printf 'good\n' >"$repo/code"
patch() { printf 'Found by: coherence remap\n\n--- a/code\n+++ b/code\n@@ -1 +1 @@\n-%s\n+%s\n' "$2" "$3" >"$mistakes/$1.patch"; }
patch found good bad
patch missed good harmless
patch broken good nonsense
patch moved old bad
sed -i.bak '1s/$/\nFound by: smp other/' "$mistakes/found.patch" && rm "$mistakes/found.patch.bak"
patch other good worse
sed -i.bak '1s/.*/Found by: emu-x86run\/groups page\nFound by: emu-x86cache\/lib tests::link/' "$mistakes/other.patch" && rm "$mistakes/other.patch.bak"
# The test fails for `bad` alone, and with PLAIN=fails always. With PLAIN=gone nothing has its name, which cargo calls a success.
cat >"$tmp/bin/cargo" <<'EOF'
#!/usr/bin/env bash
code=$(<code)
case " $* " in
  *" --no-run "*) [[ $code != nonsense ]] ;;
  *" coherence "*" --exact "*" remap "*) [[ $code != bad && $SIMEE_X86_FULL == 1 && ${PLAIN:-} != fails ]] ;;
  *" smp "*" --exact "*" other "*) [[ $code != bad ]] ;;
  *" -p simee-emu-x86run --test groups "*" --exact "*" page "*) [[ $code != worse ]] ;;
  *" -p simee-emu-x86cache --lib "*" --exact "*" tests::link "*) [[ $code != worse ]] ;;
  *) exit 9 ;;
esac || exit 1
[[ ${PLAIN:-} == gone ]] && echo "test result: ok. 0 passed; 0 failed" || echo "test result: ok. 1 passed; 0 failed"
EOF
# macOS has no `timeout`.
printf '#!/usr/bin/env bash\nshift\nexec "$@"\n' >"$tmp/bin/timeout"
chmod +x "$tmp/bin/cargo" "$tmp/bin/timeout"
git -C "$repo" init -q
git -C "$repo" add .
git -C "$repo" -c user.name=t -c user.email=t@example.com commit -qm x

run() {
  rc=0
  out=$(env -u GITHUB_STEP_SUMMARY PATH="$tmp/bin:$PATH" RUNNER_TEMP="$tmp" SHARD="${shard:-0/1}" "$repo/scripts/x86-coherence-mistakes.sh" "$@" 2>/dev/null) || rc=$?
}
row() { sed -n "s#^| $1 | ${2:-coherence remap} | \(.*\) |\$#\1#p" <<<"$out"; }

run found
check "a mistake that is found by both of its tests" "$rc $(row found) $(row found "smp other")" "0 yes yes"
run other
check "a mistake that other crates' tests find" "$rc $(row other "emu-x86run/groups page") $(row other "emu-x86cache/lib tests::link")" "0 yes yes"
run
check "one of them is not found" "$rc" 1
check "the one that is" "$(row found)" yes
check "the one that isn't" "$(row missed)" "**no**"
check "one that doesn't compile" "$(row broken)" "**it doesn't compile**"
check "one whose code has moved" "$(row moved)" "**the patch doesn't apply**"
check "the code is as it was" "$(<"$repo/code")" good
shard=0/2 run
first=$(grep -c "coherence remap" <<<"$out")
shard=1/2 run
check "two halves are all of them" "$first $(grep -c "coherence remap" <<<"$out")" "2 2"
for plain in fails gone; do
  PLAIN=$plain run found
  check "a test that finds nothing ($plain)" "$rc $(grep -c "^coherence remap doesn't pass without a mistake" <<<"$out") $(row found)" "1 1 "
  check "the other test ($plain)" "$(grep -c "^smp other doesn" <<<"$out")" "$([[ $plain == gone ]] && echo 1 || echo 0)"
done
printf 'mine\n' >"$repo/code"
run found
check "with changes that aren't committed" "$rc" 2
run --check
check "--check with changes that aren't committed" "$rc $(grep -c "^[a-z]*: error: " <<<"$out")" "1 5"
printf 'good\n' >"$repo/code"
run --check
check "--check names the one whose code has moved" "$rc $(grep -o "^moved: error: \|^1 of 5" <<<"$out" | tr -d '\n')" "1 moved: error: 1 of 5"
run --check found missed
check "--check of those that apply" "$rc $out" "0 0 of 2 patches don't apply"
exit "$failed"
