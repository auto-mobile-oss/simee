#!/usr/bin/env bash
# The PreToolUse hook .claude/settings.json runs on every shell command and page load: it passes the few
# that could read GitHub issue or comment text to scripts/issue_gate.py, which decides, and lets the
# rest through at once (no Python started). docs/development.md "Issues from outside".
#
# It always exits 0: a hook that fails must not stop unrelated work, and exit 2 would block the call.
input=$(cat)
case $input in
  *"gh "*issue* | *"gh "*pull* | *"gh "*graphql* | *"gh "*"pr view"* | *"gh search "* | *github.com*simee* | *issues.py* | *'"mcp__'*github*) ;;
  *) exit 0 ;;
esac
here=${BASH_SOURCE[0]%/*}
[[ -f $here/issue_gate.py ]] || exit 0
# -B: a scripts/__pycache__ would fail scripts/check-map.py. A version manager's python3 shim costs 0.2 s a call, so a plain one goes first.
for python in /opt/homebrew/bin/python3 /usr/bin/python3 python3; do
  command -v "$python" >/dev/null 2>&1 && break
done
printf '%s' "$input" | "$python" -I -B "$here/issue_gate.py" || true
exit 0
