#!/usr/bin/env python3
"""Capture device output as a test fixture with its provenance record (#4111).

  scripts/capture-fixture.py --device SERIAL --dest DIR [--summary TEXT] [--source TEXT]
                             [--adb PATH] [--date YYYY-MM-DD] -- CMD [CMD ...]
  scripts/capture-fixture.py --scrub < raw.txt > clean.txt

Each CMD runs as `adb -s SERIAL shell CMD`. Its output is scrubbed and saved as DIR/<slug>.txt
(DIR/<slug>.json when the output is JSON, which must still parse after scrubbing). DIR also gets
provenance.jsonc: the device model and Android version read from the device, each command, the
date and the source. Run with `python3 -I`. `check-fixture-provenance.py` fails a fixture
directory with no such record.

Scrubbed: the device's serial numbers (the one named and the ones it reports), email addresses,
account names (`Account {name=..., type=...}`), and the user name in a host path (`/Users/x/`,
`/home/x/`, `C:\\Users\\x\\`). Also scrubbed: iOS UDIDs, GUIDs and `android_id`. Limit: other personal data (phone numbers, IMEIs, MAC addresses, ids a method prints under other names) is not
recognized and must be read before it is committed.
"""
import argparse, datetime, json, os, re, subprocess, sys

SERIAL_PLACEHOLDER = "SERIAL0000"
EMAIL = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+")
ACCOUNT = re.compile(r"(\bname=)([^,}]+)(, type=)")
# `serial: X`, `serial number: X`, `serialno=X`, `[ro.serialno]: [X]`, `"serial":"X"`; a bare word
# `serial` with no separator (a kernel `serial console` line) is not a key.
SERIAL_KEY = re.compile(r"(?i)(\bserial(?:[\s_-]?(?:no|number))?[\"']?\]?\s*[:=]\s*[\"'\[]?)([A-Za-z0-9]{6,})")
# A user name may hold spaces (`/Users/Jane Doe/`): up to the next separator when one follows,
# else the one word. Only the drive letter's case is free: `/v1/users/42/` is a URL, not a home.
_UNIX_NAME = r"[^/\\\s\"']+(?: [^/\\\s\"']+)*(?=/)|[^/\\\s\"']+"
HOST_UNIX = re.compile(r"(/Users/|/home/)(" + _UNIX_NAME + ")")
HOST_WIN = re.compile(r"([A-Za-z]:\\{1,2}Users\\{1,2})(" + _UNIX_NAME.replace("(?=/)", r"(?=\\)") + ")")
# iOS UDIDs (`00008110-001A2B3C4D5E801E`), GUIDs (8-4-4-4-12) and Android's `android_id`.
UDID = re.compile(r"\b[0-9A-Fa-f]{8}-[0-9A-Fa-f]{16}\b")
GUID = re.compile(r"\b[0-9A-Fa-f]{8}(?:-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}\b")
ANDROID_ID = re.compile(r"(?i)(\bandroid_id\b[\"']?\s*[:=]\s*[\"']?)([0-9a-f]{16})\b")


def scrub(text, serials=()):
    """The text with serials, emails, account names and host user names replaced."""
    for s in sorted({s for s in serials if len(s) >= 4}, key=len, reverse=True):
        text = text.replace(s, SERIAL_PLACEHOLDER)
    text = SERIAL_KEY.sub(lambda m: m.group(1) + SERIAL_PLACEHOLDER, text)
    text = EMAIL.sub("user@example.com", text)
    text = ACCOUNT.sub(lambda m: m.group(1) + "account0" + m.group(3), text)
    text = HOST_UNIX.sub(lambda m: m.group(1) + "user", text)
    text = HOST_WIN.sub(lambda m: m.group(1) + "user", text)
    text = UDID.sub("00000000-0000000000000000", text)
    text = GUID.sub("00000000-0000-0000-0000-000000000000", text)
    return ANDROID_ID.sub(lambda m: m.group(1) + "0000000000000000", text)


def slug(cmd):
    s = re.sub(r"[^A-Za-z0-9]+", "-", cmd).strip("-").lower()
    return (s or "output")[:60]


def is_json(text):
    try:
        json.loads(text)
        return True
    except ValueError:
        return False


def adb(adb_bin, serial, *args):
    r = subprocess.run([adb_bin, "-s", serial, *args], capture_output=True, text=True)
    if r.returncode != 0:
        sys.exit(f"capture-fixture: `adb -s {serial} {' '.join(args)}` failed ({r.returncode}): {r.stderr.strip()}")
    return r.stdout


def prop(adb_bin, serial, name):
    return adb(adb_bin, serial, "shell", "getprop", name).strip()


def record(summary, source, device, os_, commands, date):
    lines = [
        "{",
        '  "provenance": "captured",',
        f'  "summary": {json.dumps(summary)},',
        f'  "source": {json.dumps(source)},',
        '  "capturedOn": [',
        "    {",
        f'      "device": {json.dumps(device)},',
        f'      "os": {json.dumps(os_)},',
        "    },",
        "  ],",
        f'  "commands": {json.dumps(commands)},',
        f'  "date": {json.dumps(date)},',
        "}",
    ]
    return "\n".join(lines) + "\n"


def capture(args):
    serial = args.device
    serials = {serial} | {prop(args.adb, serial, p) for p in ("ro.serialno", "ro.boot.serialno")}
    model = prop(args.adb, serial, "ro.product.model")
    release = prop(args.adb, serial, "ro.build.version.release")
    sdk = prop(args.adb, serial, "ro.build.version.sdk")
    outputs = []
    for cmd in args.commands:
        raw = adb(args.adb, serial, "shell", cmd)
        text = scrub(raw, serials)
        if is_json(raw) and not is_json(text):
            sys.exit(f"capture-fixture: scrubbing broke the JSON output of `{cmd}`; nothing written")
        outputs.append((cmd, text, is_json(text)))
    os.makedirs(args.dest, exist_ok=True)
    used = set()
    for cmd, text, as_json in outputs:
        name = slug(cmd)
        while name in used:
            name += "-2"
        used.add(name)
        path = os.path.join(args.dest, name + (".json" if as_json else ".txt"))
        with open(path, "w", newline="") as f:
            f.write(text)
        print("capture-fixture: wrote", path)
    device = f"{scrub(model, serials) or 'Android device'} ({'emulator' if serial.startswith('emulator-') else 'device'})"
    date = args.date or datetime.date.today().isoformat()
    summary = args.summary or "output of " + ", ".join(args.commands)
    with open(os.path.join(args.dest, "provenance.jsonc"), "w") as f:
        f.write(record(summary, args.source, device, f"Android {release} (API {sdk})", args.commands, date))
    print("capture-fixture: wrote", os.path.join(args.dest, "provenance.jsonc"))


def main():
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    p.add_argument("--scrub", action="store_true", help="filter stdin to stdout, scrubbed")
    p.add_argument("--device")
    p.add_argument("--dest")
    p.add_argument("--summary")
    p.add_argument("--source", default="scripts/capture-fixture.py")
    p.add_argument("--adb", default="adb")
    p.add_argument("--date")
    p.add_argument("commands", nargs="*")
    args = p.parse_args()
    if args.scrub:
        sys.stdout.write(scrub(sys.stdin.read()))
        return
    if not (args.device and args.dest and args.commands):
        p.error("--device, --dest and at least one command (after --) are required")
    capture(args)


main()
