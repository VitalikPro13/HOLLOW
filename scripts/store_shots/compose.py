#!/usr/bin/env python3
"""Draws the store pictures from the raw captures.

    python3 -I scripts/store_shots/compose.py art              # avatars and banner, to build/store_shots/art
    python3 -I scripts/store_shots/compose.py graphic          # featureGraphic.png
    python3 -I scripts/store_shots/compose.py slides <shots>   # phoneScreenshots/1.png to 8.png

<shots> holds the captures world.py takes. macOS only: the pages are drawn by the system WebKit.
"""
import json
import re
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
IMAGES = REPO / "fastlane/metadata/android/en-US/images"
ART = REPO / "build/store_shots/art"

# capture, headline, the line under it, the part shown larger (x, y, w, h, scale in capture pixels)
SLIDES = [
    ("chat", "Your group's own server", "It lives on the members' devices.", (30, 1200, 1020, 352, 1.12)),
    ("voice", "Drop into voice", "Voice, video and screen share, encrypted end to end.", None),
    ("welcome", "No account to make", "No email or phone number. Your identity is made on your device.", None),
    ("verify", "Know it's really them", "Compare safety numbers once. Hollow warns you if their devices change.", (20, 1066, 1040, 200, 1.12)),
    ("home", "See who's around", "Join a voice room without calling anyone.", (28, 522, 1024, 180, 1.14)),
    ("profile", "Dress up your profile", "Pick an avatar, a banner and a status.", None),
    ("archive", "Every message, on your device", "Search, browse and export your whole history.", None),
    ("roles", "Set the rules", "Choose what admins, mods and members can do.", None),
]


def png_size(path):
    return struct.unpack(">II", path.read_bytes()[16:24])


def slides(shots):
    pages = []
    for n, (shot, headline, sub, pull) in enumerate(SLIDES, 1):
        path = shots / f"{shot}.png"
        w, h = png_size(path)
        page = dict(out=f"phoneScreenshots/{n}.png", page="slide.html", w=1080, h=2340,
                    imagePath=str(path), imgW=w, imgH=h, headline=headline, sub=sub)
        if pull:
            page["pull"] = dict(zip(("x", "y", "w", "h", "scale"), pull))
        pages.append(page)
    return pages


def graphic():
    mark = (REPO / "assets/branding/hollow_mark.svg").read_text(encoding="utf-8")
    return [dict(out="featureGraphic.png", page="feature_graphic.html", w=1024, h=500,
                 mark=re.search(r' d="([^"]+)"', mark).group(1))]


def art():
    pages = []
    for path in sorted((HERE / "art").glob("*.svg")):
        svg = path.read_text(encoding="utf-8")
        w, h = map(int, re.search(r'width="(\d+)" height="(\d+)"', svg).groups())
        pages.append(dict(out=f"{path.stem}.png", page="art.html", w=w, h=h, svg=svg))
    return pages


def main():
    args = sys.argv[1:]
    out = IMAGES
    if args == ["art"]:
        pages, out = art(), ART
    elif args == ["graphic"]:
        pages = graphic()
    elif len(args) == 2 and args[0] == "slides":
        pages = slides(Path(args[1]).resolve())
    else:
        sys.exit(__doc__)
    with tempfile.NamedTemporaryFile("w", suffix=".json") as f:
        json.dump(pages, f)
        f.flush()
        subprocess.run(["swift", HERE / "render.swift", f.name, out], check=True)


if __name__ == "__main__":
    main()
