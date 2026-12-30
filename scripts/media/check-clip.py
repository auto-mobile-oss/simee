#!/usr/bin/env python3
"""Check a rendered clip with ffprobe and one pinned frame (#3658).

    python3 -I scripts/media/check-clip.py CLIP.mp4 --ffprobe PATH --ffmpeg PATH \
        --frames 11 --codec h264 --pin scripts/media/pins/demo-render-linux.txt
    python3 -I scripts/media/check-clip.py CLIP.mp4 ... --write-pin FILE   # record a pin

ffprobe must report the codec, the frame count and a size that doesn't change. The pin is one frame
(its index is in the pin file) shrunk to 8x8 by area averaging: a software adapter's rasterizer
differs by a few levels a pixel between Mesa releases and between WARP and lavapipe, so the pin
holds for one host family (the file name says which) within a tolerance, and a clip that moves
must differ between its first and last frame. Standard library only.
"""
import argparse
import json
import subprocess
import sys

GRID = 8
MEAN_TOLERANCE = 10.0  # mean absolute difference over the 192 values, out of 255
MAX_TOLERANCE = 48  # the largest single value's difference


def run(cmd, binary=False):
    out = subprocess.run(cmd, capture_output=True, check=False)
    if out.returncode != 0:
        sys.exit(f"check-clip: {' '.join(cmd)} exited {out.returncode}: {out.stderr.decode(errors='replace')[-600:]}")
    return out.stdout if binary else out.stdout.decode()


def probe(args):
    info = json.loads(run([args.ffprobe, "-v", "error", "-count_frames", "-select_streams", "v:0", "-show_streams", "-of", "json", args.clip]))
    streams = info.get("streams", [])
    if len(streams) != 1:
        sys.exit(f"check-clip: want one video stream, ffprobe found {len(streams)}")
    return streams[0]


def thumb(args, index):
    """The frame at `index`, as GRID x GRID RGB averaged by area."""
    cmd = [args.ffmpeg, "-v", "error", "-i", args.clip, "-vf", f"select=eq(n\\,{index}),scale={GRID}:{GRID}:flags=area", "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]
    data = run(cmd, binary=True)
    if len(data) != GRID * GRID * 3:
        sys.exit(f"check-clip: frame {index} came back as {len(data)} bytes, want {GRID * GRID * 3}")
    return list(data)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("clip")
    p.add_argument("--ffprobe", required=True)
    p.add_argument("--ffmpeg", required=True)
    p.add_argument("--frames", type=int, required=True)
    p.add_argument("--codec", default="h264")
    p.add_argument("--pin")
    p.add_argument("--write-pin")
    p.add_argument("--pin-frame", type=int, default=5)
    args = p.parse_args()

    stream = probe(args)
    problems = []
    if stream.get("codec_name") != args.codec:
        problems.append(f"codec {stream.get('codec_name')}, want {args.codec}")
    if int(stream.get("nb_read_frames", -1)) != args.frames:
        problems.append(f"{stream.get('nb_read_frames')} frames, want {args.frames}")
    if stream.get("pix_fmt") != "yuv420p":
        problems.append(f"pixel format {stream.get('pix_fmt')}, want yuv420p")
    print(f"ffprobe: {stream.get('codec_name')} {stream.get('width')}x{stream.get('height')} {stream.get('nb_read_frames')} frames {stream.get('pix_fmt')}")

    first, last = thumb(args, 0), thumb(args, args.frames - 1)
    if first == last:
        problems.append("the first and last frames match: the clip doesn't move")
    pinned = thumb(args, args.pin_frame)
    if max(pinned) - min(pinned) < 16:
        problems.append("the pinned frame is flat")

    if args.write_pin:
        with open(args.write_pin, "w", encoding="utf-8") as f:
            json.dump({"frame": args.pin_frame, "grid": GRID, "size": [stream.get("width"), stream.get("height")], "rgb": pinned}, f)
            f.write("\n")
        print(f"pin written to {args.write_pin}")
    elif args.pin:
        try:
            with open(args.pin, encoding="utf-8") as f:
                pin = json.load(f)
        except FileNotFoundError:
            sys.exit(f"check-clip: no pin at {args.pin}; this host's frame {args.pin_frame} is " + json.dumps({"frame": args.pin_frame, "grid": GRID, "size": [stream.get("width"), stream.get("height")], "rgb": pinned}))
        if pin["frame"] != args.pin_frame:
            problems.append(f"the pin is frame {pin['frame']}, not {args.pin_frame}")
        if pin["size"] != [stream.get("width"), stream.get("height")]:
            problems.append(f"size {stream.get('width')}x{stream.get('height')}, the pin's is {pin['size']}")
        diffs = [abs(a - b) for a, b in zip(pinned, pin["rgb"])]
        mean = sum(diffs) / len(diffs)
        print(f"pin: frame {args.pin_frame} mean difference {mean:.2f} (limit {MEAN_TOLERANCE}), largest {max(diffs)} (limit {MAX_TOLERANCE})")
        if mean > MEAN_TOLERANCE or max(diffs) > MAX_TOLERANCE:
            problems.append("the pinned frame differs from the pin; this run's values: " + json.dumps(pinned))
    else:
        problems.append("give --pin or --write-pin")

    if problems:
        sys.exit("check-clip: " + "; ".join(problems))
    print("check-clip: ok")


main()
