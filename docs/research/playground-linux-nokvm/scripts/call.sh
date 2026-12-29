#!/usr/bin/env bash
# call.sh <log.jsonl> <label> <command>...: runs one simee call, appends {label, ms, rc, bytes, head} to the log, prints the output's head.
. "$(dirname "$0")/env.sh"
log=$1 label=$2; shift 2
s=$(now_ms); timeout ${CALL_TIMEOUT:-300} "$@" >/tmp/call.out 2>&1; rc=$?; ms=$(( $(now_ms) - s ))
python3 -I - "$log" "$label" "$ms" "$rc" "$*" <<'PY'
import json,sys
log,label,ms,rc,cmd=sys.argv[1:]
o=open('/tmp/call.out','rb').read()
open(log,'a').write(json.dumps({"label":label,"ms":int(ms),"rc":int(rc),"bytes":len(o),"cmd":cmd.replace(__import__('os').environ.get('REPO',''),'$REPO'),"head":o[:int(__import__('os').environ.get('HEADN','400'))].decode('utf8','replace')})+"\n")
PY
echo "[$ms ms rc=$rc $label]"; head -c ${HEADN:-400} /tmp/call.out; echo
