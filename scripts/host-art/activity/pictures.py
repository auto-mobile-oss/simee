"""How far each step's picture on host ART is from the device's, without the system bars. pictures.py HOST_OUT DEVICE_OUT"""
import sys
from PIL import Image, ImageChops
h,d=sys.argv[1:3]
for i in range(0,40):
    try: a,b=(Image.open(f"{o}/{i:02}.png").convert("RGB").crop((0,63,1080,2274)) for o in (h,d))
    except OSError: continue
    x=ImageChops.difference(a,b).convert("L"); n=a.width*a.height
    hist=x.histogram(); print(f"{i:02} identical {hist[0]/n:.1%}, off by more than 16: {sum(hist[17:])/n:.2%}, more than 64: {sum(hist[65:])/n:.2%}")
