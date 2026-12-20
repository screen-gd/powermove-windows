#!/usr/bin/env python3
"""Regenerates the Windows icons from the macOS ones (needs Pillow):

    python apps/native/packaging/windows/make-icons.py

bundle/icon.icns becomes powermove.ico (the exe and its shortcuts) and
bundle/document.icns becomes document.ico (.pmv files). Each .ico carries
the sizes Explorer asks for, scaled down from the largest icns image.
"""
from pathlib import Path

from PIL import Image

HERE = Path(__file__).resolve().parent
BUNDLE = HERE.parents[1] / "bundle"
SIZES = [(s, s) for s in (16, 20, 24, 32, 40, 48, 64, 96, 128, 256)]

for source, target in (("icon.icns", "powermove.ico"), ("document.icns", "document.ico")):
    image = Image.open(BUNDLE / source)
    width, height, scale = max(image.info["sizes"], key=lambda size: size[0] * size[2])
    image.size = (width, height)
    image.load(scale=scale)
    image.convert("RGBA").save(HERE / target, sizes=SIZES)
    print(HERE / target)
