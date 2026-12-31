#!/usr/bin/env python3
"""Checks the sound of a device in a container (#210), from what container-boot.sh left in DIR: `recorded.txt` and
`silence.txt` (what an app recorded while emu's microphone was a 660 Hz tone, and nothing), and `played.raw` (what emu
captured, 48000 Hz stereo s16, while an app played 440 Hz for two seconds)."""

import array
import pathlib
import re
import sys

RATE = 48000


def heard(path):
    found = re.search(r"heard peak (\d+) hz (\d+)", path.read_text())
    if not found:
        sys.exit(f"::error::{path.name}: the app recorded nothing")
    return int(found[1]), int(found[2])


def near(hz, want):
    return abs(hz - want) <= want * 0.03


def main():
    out = pathlib.Path(sys.argv[1])
    peak, hz = heard(out / "recorded.txt")
    if not near(hz, 660) or peak < 3000:
        sys.exit(f"::error::an app records {hz} Hz with peak {peak}, not the microphone's 660 Hz")
    if (peak := heard(out / "silence.txt")[0]) > 10:
        sys.exit(f"::error::an app records sound (peak {peak}) with the microphone off")
    pcm = array.array("h")
    data = (out / "played.raw").read_bytes()
    pcm.frombytes(data[: len(data) // 4 * 4])
    if sys.byteorder == "big":
        pcm.byteswap()
    left = pcm[0::2]
    loud = [i for i, v in enumerate(left) if abs(v) > 1000]
    if not loud:
        sys.exit(f"::error::emu heard nothing in {len(left) / RATE:.2f} s of what the device played")
    tone = left[loud[0] : loud[-1] + 1]
    seconds = len(tone) / RATE
    hz = sum(1 for a, b in zip(tone, tone[1:]) if a < 0 <= b) / seconds
    print(f"captured {seconds:.2f} s of {hz:.0f} Hz, peak {max(tone)}")
    if not near(hz, 440) or not 1.8 <= seconds <= 2.2:
        sys.exit("::error::emu didn't hear two seconds of 440 Hz")
    print("sound goes both ways")


if __name__ == "__main__":
    main()
