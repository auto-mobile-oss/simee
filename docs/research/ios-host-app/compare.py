"""compare.py HOST.png SIM.png [DIFF.png]: how far a host picture is from a simulator's screenshot of the same screen.
Leaves out the status bar and the home bar (SpringBoard draws both). Differences are per channel, 0-255."""
import io
import os
import sys
import numpy as np
from PIL import Image, ImageCms


def load(p):
    im = Image.open(p)
    icc = im.info.get("icc_profile")
    gray = im.mode in ("L", "LA")
    im = im.convert("RGB")
    if icc and not gray:  # a simulator's screenshot is tagged with the display's color space
        im = ImageCms.profileToProfile(im, ImageCms.ImageCmsProfile(io.BytesIO(icc)), ImageCms.createProfile("sRGB"))
    return np.asarray(im).astype(int)


a, b = load(sys.argv[1]), load(sys.argv[2])
if a.shape != b.shape:
    sys.exit(f"sizes differ: {a.shape} {b.shape}")
d = np.abs(a - b).max(axis=2)
d[:190] = 0
foot = int(os.environ.get("FOOT", 120))  # rows left out at the bottom: 340 also leaves out a tab bar
d[-foot:] = 0
body = d[190:-foot]
print(f"{sys.argv[1].split('/')[-1]:22} mean {body.mean():6.2f}  over 8: {(body > 8).mean() * 100:6.2f}%  over 32: {(body > 32).mean() * 100:6.2f}%  max {body.max()}")
if len(sys.argv) > 3:
    Image.fromarray(np.clip(d * 4, 0, 255).astype("uint8")).save(sys.argv[3])
