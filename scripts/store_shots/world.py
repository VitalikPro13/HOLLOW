#!/usr/bin/env python3
"""Stages a small server of made-up people and takes the raw captures of the store pictures.

    python3 -I scripts/store_shots/world.py solo      # the phone alone: welcome, identity, server, roles
    python3 -I scripts/store_shots/world.py friends   # boot four desktop peers and dress them
    python3 -I scripts/store_shots/world.py talk      # join, chat, verify, voice: the other captures
    python3 -I scripts/store_shots/world.py stop

Then compose.py draws the slides. README.md says what has to be ready.
"""
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from phone import PACKAGE, Phone  # noqa: E402

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
OUT = REPO / "build/store_shots"
SHOTS = OUT / "shots"
STATE = OUT / "state.json"

phone = Phone(os.environ.get("STORE_SHOTS_PHONE", "emulator-5554"))
APK = os.environ.get("STORE_SHOTS_APK")
# Where the peers' own machine finds this repo: arm_file_pick reads the picture there.
PEER_REPO = os.environ.get("STORE_SHOTS_PEER_REPO", str(REPO)).replace("\\", "/")
_letters = os.environ.get("STORE_SHOTS_PEERS", "windows:o,windows:p,windows:q,windows:r").split(",")
OTTO, MIRA, TOBI, JUNO = _letters
NAMES = {OTTO: "Otto", MIRA: "Mira", TOBI: "Tobi", JUNO: "juno"}
# A swatch of Settings, Profile, where the colour a name gets by itself repeats another's.
COLOUR = {OTTO: 2, JUNO: 6}
STATUS = {MIRA: "sea air and co-op", TOBI: "stuck on a boss"}

SERVER = "Night Owls"
TIP = "dodge left when the gears stop spinning, not when they start"


def say(text):
    print(f"[{time.strftime('%H:%M:%S')}] {text}", flush=True)


def remember(**values):
    state = json.loads(STATE.read_text()) if STATE.exists() else {}
    state.update(values)
    STATE.parent.mkdir(parents=True, exist_ok=True)
    STATE.write_text(json.dumps(state))
    return state


def shot(name):
    phone.shot(SHOTS / f"{name}.png")
    say(f"captured {name}")


def pwsh(*args):
    env = {**os.environ, "FLEET_BACKEND": os.environ.get("FLEET_BACKEND", "macos")}
    done = subprocess.run(["pwsh", "-NoProfile", "-File", *args], cwd=REPO, env=env, capture_output=True, text=True)
    if done.returncode:
        raise SystemExit(done.stdout[-3000:] + done.stderr[-2000:])
    return done.stdout


def peers(*steps):
    """Probe steps for the desktop peers, one after the other: (peer, op, {arguments})."""
    return pwsh("scripts/fleet_send.ps1", "-Command",
                json.dumps([{"peer": p, "op": op, **kw} for p, op, kw in steps], ensure_ascii=False))


def fleet(*args):
    return pwsh("scripts/fleet.ps1", *args, "-AllowProduction", "-Peers", ",".join(_letters))


def dress(p):
    name = NAMES[p]
    art = f"{PEER_REPO}/build/store_shots/art/{name.lower()}"
    steps = [(p, "wait_for", dict(provider="connection", equals="connected", timeout_ms=120000)),
             (p, "tap", dict(target="semantics:Settings", index=0)),
             (p, "tap", dict(target="text:Profile", index=0)),
             (p, "wait_for", dict(target="hint:Enter a display name", timeout_ms=20000)),
             (p, "enter_text", dict(target="hint:Enter a display name", value=name))]
    if p in STATUS:
        steps += [(p, "enter_text", dict(target="hint:What are you up to?", value=STATUS[p]))]
    if p in COLOUR:
        steps += [(p, "tap", dict(target="semantics:Use this colour", index=COLOUR[p]))]
    for what, path in [("avatar", f"{art}.png")] + [("banner", f"{art}_banner.png")] * (p == MIRA):
        steps += [(p, "arm_file_pick", dict(path=path)),
                  (p, "tap", dict(target=f"semantics:Change {what}", index=0, frames=40)),
                  (p, "wait_for", dict(target=f"text:Crop {what}", timeout_ms=20000)),
                  (p, "tap", dict(target="text:Apply", index=0, frames=40)),
                  (p, "wait_for", dict(gone=f"text:Crop {what}", timeout_ms=20000))]
    steps += [(p, "tap", dict(target="text:Save", index=0, frames=40)),
              (p, "wait_for", dict(gone="text:Save", timeout_ms=20000)),
              (p, "tap", dict(target="semantics:Close settings", index=0))]
    peers(*steps)
    say(f"{name} is dressed")


def friends():
    fleet("-Onboard", "-Fresh")
    fleet("-Live", "-IdleMinutes", "120")
    for p in _letters:
        dress(p)


def solo():
    """Everything one phone can show by itself. Wipes the app on that emulator."""
    if not APK:
        raise SystemExit("STORE_SHOTS_APK names the signed APK to install")
    OUT.mkdir(parents=True, exist_ok=True)
    phone.adb("uninstall", PACKAGE)
    if "Success" not in phone.adb("install", APK):
        raise SystemExit(f"could not install {APK}")
    phone.adb("shell", "settings put system time_12_24 24; cmd uimode night yes; "
              f"pm grant {PACKAGE} android.permission.POST_NOTIFICATIONS; "
              f"pm grant {PACKAGE} android.permission.RECORD_AUDIO")
    # One folder each: the photo picker lists folders by name and pictures only by date.
    for name in ("nova", "nightowls"):
        phone.adb("push", str(OUT / f"art/{name}.png"), f"/sdcard/Pictures/{name}/{name}.png")
    phone.adb("shell", "content call --uri content://media/external/file --method scan_volume "
              "--arg external_primary")
    phone.start()
    phone.tap("Agree and continue", seconds=120)
    phone.wait("Create an identity")
    shot("welcome")
    phone.tap("Create an identity")
    onboard()
    phone.tap("No thanks")
    phone.tap("Hide", exact=True)

    phone.tap("Settings")
    phone.tap("Name, status, avatar and banner")
    pick("Change avatar", "nova", "Crop avatar")
    phone.scroll()
    phone.write("Nova", 0)
    phone.key("BACK")
    phone.write("headphones on, mic off", 1)
    phone.key("BACK")
    phone.tap("Save")
    phone.wait("Reset", gone=True)
    phone.tap("Back")

    phone.tap("Add a server")
    phone.write(SERVER, 1)
    phone.tap("Create", exact=True)
    phone.tap(f"{SERVER}, 1 member", seconds=60)
    for kind, name in (("Text", "clips"), ("Text", "screenshots"), ("Voice", "Lounge"), ("Voice", "Game night")):
        phone.tap("Create channel")
        phone.tap(kind, exact=True)
        phone.write(name)
        phone.tap("Create", exact=True)
        phone.wait(name)
    phone.tap("Server options")
    phone.tap("Server settings")
    phone.tap("Overview")
    pick("Change icon", "nightowls", "Crop server icon")
    phone.write("Late nights, co-op runs and clips.")
    phone.key("BACK")
    phone.tap("Save")
    phone.wait("Reset", gone=True)
    phone.tap("Back")
    phone.tap("Roles")
    phone.wait("Kick and ban")
    shot("roles")
    phone.tap("Back")
    phone.tap("Back")
    phone.tap("Invite people")
    link = re.search(r"https://\S+", phone.wait("https://")[0])[0]
    phone.tap("Close")
    remember(invite=link)
    say("the server stands")


def pick(button, folder, crop):
    phone.tap(button)
    phone.tap(folder, exact=True)
    phone.tap("Photo taken on")
    phone.wait(crop)
    phone.tap("Apply")
    phone.wait(crop, gone=True)


def onboard():
    phone.wait("Your recovery phrase", 90)
    words, number = {}, None
    for label, *_ in phone.look():
        for part in re.split(r"[|\n]", label):
            whole = re.fullmatch(r"(\d{1,2}) ([a-z]+)", part)
            if whole:
                words[int(whole[1])] = whole[2]
            elif re.fullmatch(r"\d{1,2}", part):
                number = int(part)
            elif number and re.fullmatch(r"[a-z]{3,8}", part):
                words[number], number = part, None
    if len(words) != 24:
        raise SystemExit(f"read {len(words)} of the 24 words")
    phone.tap("I've written it down")
    phone.wait("Check your copy")
    asked = dict.fromkeys(int(n) for label, *_ in phone.look() for n in re.findall(r"Word (\d+)", label))
    for field, number in enumerate(asked):
        phone.write(words[number], field)
    phone.key("BACK")
    phone.tap("Check", exact=True)
    phone.wait("Chats", 120)


def post(p, text, channel="general"):
    peers((p, "seed_channel", dict(server=SERVER, channel=channel, text=text)))
    if channel == "general":
        phone.wait(text)


def reply(text):
    phone.write(text)
    phone.tap("Send message")
    phone.wait(text)


def befriend(p):
    """The phone asks `p` from the profile card. Friends see each other's whole profile at once: the
    banner, the status and the name colour."""
    phone.tap(NAMES[p], index=-1, exact=True)
    phone.tap("Add friend")
    peers((p, "tap", dict(target="semantics:Add friend", index=0)),
          (p, "tap", dict(target="text:Requests", index=0)),
          (p, "wait_for", dict(target="semantics:Accept friend request", timeout_ms=60000)),
          (p, "tap", dict(target="semantics:Accept friend request", index=0)),
          (p, "wait", dict(ms=1500)),
          (p, "tap", dict(target="type:_FriendsManager > semantics:Close", index=0)))
    phone.wait("Friend", 60)
    time.sleep(3)
    phone.key("BACK")


def open_dm(p):
    peers((p, "tap", dict(target="semantics:Nova", index=0)), (p, "wait", dict(ms=1500)))


def dm(p, text):
    peers((p, "enter_text", dict(target="field", value=text)), (p, "key", dict(value="enter")))
    phone.wait(text)


def join_server():
    link = json.loads(STATE.read_text())["invite"]
    for n, p in enumerate(_letters, start=2):
        peers((p, "seed_join", dict(invite=link)),
              (p, "wait_for", dict(target=f"server:{SERVER}", timeout_ms=120000)),
              (p, "open_server", dict(name=SERVER)),
              (p, "wait_for", dict(target="channel:general", timeout_ms=60000)),
              (p, "open_channel", dict(name="general")))
        phone.wait(f"{n} members", 120)
        say(f"{NAMES[p]} joined")
    phone.tap("Server options")
    phone.tap("Server settings")
    phone.tap("Members")
    # The row and its menu button read as one element; the button is at the right edge.
    _, _, top, right, bottom, _ = phone.wait(f"More for {NAMES[MIRA]}")
    phone.tap_at(right - 58, (top + bottom) // 2)
    phone.tap("Make moderator")
    phone.wait(f"Make {NAMES[MIRA]} a moderator?")
    phone.tap("Make moderator")
    phone.wait("Moderators\n1")
    phone.tap("Back")
    phone.tap("Back")


def react(p, emoji, text):
    peers((p, "wait_for", dict(target=f"text:{text}", timeout_ms=60000)),
          (p, "right_click", dict(target=f"text:{text}")),
          (p, "tap", dict(target=f"menu > semantics:React {emoji}", index=0)))


def talk():
    join_server()
    phone.tap("general", exact=True)
    phone.wait("Message #general")
    post(JUNO, "posted last night's run in #clips")
    post(OTTO, "that jump at 2:10 is ridiculous")
    post(TOBI, "still stuck on that boss")
    post(MIRA, "saving that one")
    for p in _letters:
        befriend(p)
    say("everyone is a friend")
    post(MIRA, "anyone up for a round later?")
    post(TOBI, "after 9, still stuck on this boss \U0001F629")
    post(OTTO, "which one")
    boss = "the clockwork one. third phase keeps one-shotting me"
    post(TOBI, boss)
    phone.tap(boss, long=True)
    phone.tap("Reply")
    reply(TIP)
    post(TOBI, "...that's it? two hours of my life")
    post(OTTO, "lmao")
    post(JUNO, "Lounge is open, I'll stream mine")
    post(MIRA, "omw")
    for p, emoji in ((OTTO, "👏"), (MIRA, "👏"), (TOBI, "👏"), (JUNO, "😂"), (OTTO, "😂")):
        react(p, emoji, TIP)
    phone.wait("Reaction 👏, 3")
    phone.wait("Reaction 😂, 2")
    # Out and in again: the field keeps its focus border otherwise.
    phone.tap("Back to channels")
    phone.tap("general", exact=True)
    phone.wait("omw")
    shot("chat")

    phone.tap(NAMES[MIRA], index=-1, exact=True)
    phone.wait(STATUS[MIRA])
    time.sleep(1)
    shot("profile")
    phone.tap("Message", exact=True)
    phone.wait("Message Mira")
    open_dm(MIRA)
    dm(MIRA, "you left your headset in voice again")
    reply("it's fine, I'll hear you anyway")
    dm(MIRA, "that is not how headsets work")
    reply("fine. grabbing it now")
    phone.key("BACK")
    phone.tap("Profile of Mira")
    phone.tap("More", exact=True)
    phone.tap("Verify contact")
    # Both sides see the same number, so the phone's own stands for the one Mira would send.
    phone.wait("Safety number")
    number = " ".join(re.findall(r"\d{5}", next(n[0] for n in phone.look() if re.match(r"\d{5} ", n[0]))))
    phone.write(number)
    phone.key("BACK")
    phone.wait("Numbers match.")
    phone.tap("Mark verified")
    phone.wait("You verified Mira.")
    time.sleep(4)
    shot("verify")
    for _ in range(3):
        phone.tap("Back")
    phone.tap("Back to servers", soft=True)
    say("Mira is verified")

    for p, text in ((TOBI, "rematch tomorrow?"), (JUNO, "clip is up"), (OTTO, "sent you the mod list for tonight")):
        open_dm(p)
        peers((p, "enter_text", dict(target="field", value=text)), (p, "key", dict(value="enter")))
    post(JUNO, "the boss fight, 40 seconds of pure panic", "clips")
    post(TOBI, "I'm in this and I hate it", "clips")
    post(OTTO, "sunrise from the top of the tower", "screenshots")
    for p in _letters:
        peers((p, "open_server", dict(name=SERVER)),
              (p, "open_channel", dict(name="Lounge")),
              (p, "wait_for", dict(target="semantics:Leave the room", timeout_ms=60000)))
    peers((TOBI, "tap", dict(target="semantics:Mute", index=0)))
    phone.tap("Chats")
    phone.wait("Otto, Mira and 2 more")
    shot("home")
    phone.tap("Join", exact=True)
    phone.wait("Leave the room", 60)
    time.sleep(12)
    shot("voice")
    phone.tap("Leave the room")
    for p in _letters:
        peers((p, "tap", dict(target="semantics:Leave the room", index=0)))
    phone.wait("Leave the room", gone=True)
    # Leaving ends in the room's own chat.
    for way in ("Back to channels", "Back to servers"):
        phone.tap(way, soft=True)
    phone.tap("Chats")
    phone.tap("Archive", exact=True)
    phone.wait("screenshots")
    shot("archive")


def stop():
    phone.adb("uninstall", PACKAGE)
    phone.adb("shell", "rm -r /sdcard/Pictures/nova /sdcard/Pictures/nightowls")
    fleet("-Stop")


if __name__ == "__main__":
    phases = {"friends": friends, "solo": solo, "talk": talk, "stop": stop}
    if not sys.argv[1:] or not set(sys.argv[1:]) <= set(phases):
        sys.exit(__doc__)
    for phase in sys.argv[1:]:
        say(f"phase {phase}")
        phases[phase]()
