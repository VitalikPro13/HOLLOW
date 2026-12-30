"""Drives a release APK on an Android emulator by what its screen says (adb and uiautomator),
so the pictures show the very app F-Droid ships and no probe build is needed."""
import os
import re
import struct
import subprocess
import time
import zlib
import xml.etree.ElementTree as ET
from pathlib import Path

ADB = os.path.expanduser("~/Library/Android/sdk/platform-tools/adb")
PACKAGE = "com.anonlisten.hollow"
ACCENT = b"\x00\xbf\xa6\xff"


def png(screen):
    """screencap's raw RGBA (16 bytes of header) as an opaque PNG."""
    w, h = struct.unpack_from("<II", screen)
    rgb = bytearray(w * h * 3)
    for channel in range(3):
        rgb[channel::3] = screen[16 + channel:16 + w * h * 4:4]
    rows = b"".join(b"\0" + rgb[y * w * 3:(y + 1) * w * 3] for y in range(h))

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


class Phone:
    def __init__(self, serial):
        self.serial = serial

    def adb(self, *args, raw=False):
        out = subprocess.run([ADB, "-s", self.serial, *args], capture_output=True, timeout=600).stdout
        return out if raw else out.decode("utf8", "replace")

    def look(self):
        """What is on screen: (label, x1, y1, x2, y2, is a text field)."""
        for _ in range(8):
            self.adb("shell", "rm -f /sdcard/ui.xml; uiautomator dump /sdcard/ui.xml")
            xml = self.adb("exec-out", "cat", "/sdcard/ui.xml")
            if "<hierarchy" in xml:
                break
            time.sleep(1)
        else:
            raise SystemExit("the screen could not be read")
        seen = []
        for n in ET.fromstring(xml[xml.index("<"):]).iter("node"):
            field = n.get("class", "").endswith("EditText")
            label = "|".join(v for v in (n.get("text"), n.get("content-desc"), n.get("hint") if field else "") if v)
            if label or field:
                seen.append((label, *map(int, re.findall(r"-?\d+", n.get("bounds"))), field))
        return seen

    def find(self, text, index=0, exact=False):
        """The element whose label, or one line of it, is `text`; else one that contains it."""
        seen = self.look()
        hits = [n for n in seen if text in re.split(r"[|\n]", n[0])]
        if not hits and not exact:
            hits = [n for n in seen if text.lower() in n[0].lower()]
        return hits[index] if len(hits) > index else None

    def wait(self, text, seconds=60, gone=False):
        end = time.time() + seconds
        while time.time() < end:
            hit = self.find(text)
            if bool(hit) != gone:
                return hit
            time.sleep(1)
        self.shot(Path("build/store_shots/failed.png"))
        raise SystemExit(f"{text!r} {'stayed' if gone else 'never showed'} for {seconds} s: "
                         f"{[n[0][:60] for n in self.look()]}")

    def tap(self, text, index=0, seconds=30, long=False, soft=False, exact=False):
        end = time.time() + seconds
        while not (hit := self.find(text, index, exact)):
            if soft:
                return False
            if time.time() > end:
                self.wait(text, 1)
            time.sleep(1)
        self.tap_at((hit[1] + hit[3]) // 2, (hit[2] + hit[4]) // 2, long)
        return True

    def tap_at(self, x, y, long=False):
        xy = (str(x), str(y))
        self.adb("shell", "input", "swipe", *xy, *xy, "900" if long else "60")
        time.sleep(1.5)

    def write(self, text, field=-1):
        """Types ASCII into the nth text field on screen, replacing what it holds."""
        fields = [n for n in self.look() if n[5]]
        _, x1, y1, x2, y2, _ = fields[field]
        self.tap_at((x1 + x2) // 2, (y1 + y2) // 2)
        self.adb("shell", "input keycombination 113 29; input keyevent 67")  # Ctrl+A, delete
        self.adb("shell", "input text '" + text.replace("'", "'\\''").replace(" ", "%s") + "'")
        time.sleep(1)

    def key(self, name):
        self.adb("shell", "input", "keyevent", f"KEYCODE_{name}")
        time.sleep(1.2)

    def scroll(self, up=True):
        a, b = ("1700", "900") if up else ("900", "1700")
        self.adb("shell", "input", "swipe", "540", a, "540", b, "400")
        time.sleep(1)

    def start(self):
        self.adb("shell", "am", "start", "-W", "-n", f"{PACKAGE}/.MainActivity")

    def shot(self, path):
        """The screen at its own pixels, under a calm status bar that shows the real minute."""
        demo = "am broadcast -a com.android.systemui.demo -e command "
        self.adb("shell", "settings put global sysui_demo_allowed 1; " + "; ".join(demo + c for c in (
            "enter", f"clock -e hhmm {time.strftime('%H%M')}", "battery -e level 100 -e plugged false",
            "network -e wifi show -e level 4 -e fully true", "network -e mobile hide")))
        for key in self.adb("shell", "cmd notification list").split():
            self.adb("shell", f"cmd notification snooze --for 7200000 '{key}'")
        time.sleep(1)
        path.parent.mkdir(parents=True, exist_ok=True)
        # A field may hold a blinking caret: of a few captures, the one with the least accent has none.
        takes = []
        for _ in range(7):
            takes.append(self.adb("exec-out", "screencap", raw=True))
            time.sleep(0.17)
        path.write_bytes(png(min(takes, key=lambda take: take.count(ACCENT))))
        self.adb("shell", demo + "exit")
