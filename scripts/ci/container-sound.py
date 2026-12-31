#!/usr/bin/env python3
"""Checks the sound of a device in a container (#210), from what container-boot.sh left in DIR: `recorded.txt`,
`silence.txt` and `switched.txt` (what an app recorded while emu's microphone was a 660 Hz tone, nothing, and a tone
that began after the recording did), and `played.raw` (what emu captured, 48000 Hz stereo s16, while an app played
440 Hz for two seconds). Says everything that is wrong, not only the first."""

import array
import pathlib
import re
import sys

RATE = 48000


def heard(path):
    """The peak and pitch an app recorded; nothing at all is a peak of -1."""
    found = re.search(r"heard peak (\d+) hz (\d+)", path.read_text())
    return (int(found[1]), int(found[2])) if found else (-1, 0)


def near(hz, want):
    return abs(hz - want) <= want * 0.03


def played(data):
    """What is wrong with the capture, if anything."""
    pcm = array.array("h")
    pcm.frombytes(data[: len(data) // 4 * 4])
    if sys.byteorder == "big":
        pcm.byteswap()
    left = pcm[0::2]
    peak = max(map(abs, left), default=0)
    loud = [i for i, v in enumerate(left) if abs(v) > 1000]
    if not loud:
        return f"emu heard nothing louder than {peak} in {len(left) / RATE:.2f} s of what the device played"
    tone = left[loud[0] : loud[-1] + 1]
    seconds = len(tone) / RATE
    hz = sum(1 for a, b in zip(tone, tone[1:]) if a < 0 <= b) / seconds
    print(f"captured {seconds:.2f} s of {hz:.0f} Hz, peak {peak}")
    if peak < 15000:
        return f"emu heard the tone at {peak}, not at the 16000 the app played"
    if not near(hz, 440) or not 1.8 <= seconds <= 2.2:
        return "emu didn't hear two seconds of 440 Hz"
    return None


def main():
    out = pathlib.Path(sys.argv[1])
    wrong = []
    for name, when in (("recorded.txt", ""), ("switched.txt", " that began after the recording")):
        peak, hz = heard(out / name)
        if not near(hz, 660) or peak < 3000:
            wrong.append(f"an app records {hz} Hz with peak {peak}, not the microphone's 660 Hz{when}")
    peak = heard(out / "silence.txt")[0]
    if not 0 <= peak <= 10:
        wrong.append(f"an app that records with the microphone off hears a peak of {peak}, not silence")
    wrong.append(played((out / "played.raw").read_bytes()))
    wrong = [w for w in wrong if w]
    for w in wrong:
        print(f"::error::{w}")
    if wrong:
        sys.exit(1)
    print("sound goes both ways")


if __name__ == "__main__":
    main()
