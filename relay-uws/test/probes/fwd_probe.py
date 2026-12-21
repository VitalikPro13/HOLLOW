#!/usr/bin/env python3
"""Live probe of session 33's relay changes, throwaway identities only: a forwarder's
room `fwd:{F}` pairs each member with F alone (HOL-SEC-126), and a ring catch-up asked
with `end` is marked behind its last frame (HOL-SEC-121).

Usage: fwd_probe.py [wss url] [auth domain]   (defaults: the canary on 8443)
"""
import asyncio
import base64
import json
import os
import ssl
import sys
import time

import nacl.signing
import websockets

URL = sys.argv[1] if len(sys.argv) > 1 else "wss://relay.anonlisten.com:8443/ws"
DOMAIN = sys.argv[2] if len(sys.argv) > 2 else "relay.anonlisten.com"
B58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
results = []


def b58(data: bytes) -> str:
    n = int.from_bytes(data, "big")
    out = ""
    while n:
        n, r = divmod(n, 58)
        out = B58[r] + out
    pad = len(data) - len(data.lstrip(b"\0"))
    return "1" * pad + out


class Ident:
    def __init__(self):
        self.sk = nacl.signing.SigningKey.generate()
        proto = bytes([0x08, 0x01, 0x12, 0x20]) + bytes(self.sk.verify_key)
        self.pub_b64 = base64.b64encode(proto).decode()
        self.peer = b58(bytes([0x00, 0x24]) + proto)

    def sign(self, msg: str) -> str:
        return base64.b64encode(self.sk.sign(msg.encode()).signature).decode()


class Sock:
    def __init__(self, ident, ws):
        self.ident, self.ws = ident, ws
        self.inbox = []

    async def send(self, obj):
        await self.ws.send(json.dumps(obj) if isinstance(obj, dict) else obj)

    async def drain(self, secs):
        end = time.time() + secs
        while time.time() < end:
            try:
                m = await asyncio.wait_for(self.ws.recv(), timeout=max(0.05, end - time.time()))
            except asyncio.TimeoutError:
                break
            self.inbox.append(json.loads(m) if isinstance(m, str) else m)
        got, self.inbox = self.inbox, []
        return got


def check(label, ok):
    results.append((label, ok))
    print(("  ok   " if ok else "  FAIL ") + label, flush=True)


async def connect(ident):
    ws = await websockets.connect(URL, ssl=ssl.create_default_context(), max_size=None)
    await ws.send(json.dumps({"type": "auth_hello"}))
    ch = json.loads(await ws.recv())
    nonce = ch["nonce"]
    ts = int(time.time())
    # A full login asks for a session, as every app since 0.12.1 does: a 0.15 relay refuses one without.
    msg = f"hollow-ws-auth3\n{DOMAIN}\n{nonce}\n{ident.peer}\n{ts}\nfull\n\nnew\n0"
    await ws.send(json.dumps({"type": "auth", "app": "0.16.0", "v": 3, "peer_id": ident.peer, "public_key": ident.pub_b64,
                              "timestamp": ts, "nonce": nonce, "domain": DOMAIN, "signature": ident.sign(msg),
                              "session": "new", "in_h": 0}))
    r = json.loads(await ws.recv())
    assert r.get("type") == "auth_ok", r
    return Sock(ident, ws)


def direct(room, target, payload):
    return bytes([0x04]) + room.encode() + b"\0" + target.encode() + b"\0" + payload


def flat(events):
    """A `presence` batch (pv:2) read as the single peer_joined/peer_left frames it carries."""
    out = []
    for e in events:
        if isinstance(e, dict) and e.get("type") == "presence":
            for ev in e.get("ev", []):
                out.append({"type": "peer_joined" if ev[:1] == "+" else "peer_left", "room": e.get("room"),
                            "peer_id": ev[1:]})
        else:
            out.append(e)
    return out


def of(events, kind, room=None):
    return [e for e in flat(events) if isinstance(e, dict) and e.get("type") == kind and (room is None or e.get("room") == room)]


def carries(events, payload):
    return any(isinstance(e, bytes) and payload in e for e in events)


async def main():
    fwd, viewer, stranger = Ident(), Ident(), Ident()
    room = f"fwd:{fwd.peer}"
    print(f"forwarder room probe on {URL}")
    f = await connect(fwd)
    await f.send({"type": "join", "room": room, "pv": 2})
    await f.drain(1.0)
    v = await connect(viewer)
    await v.send({"type": "join", "room": room, "pv": 2})
    v_join = await v.drain(1.0)
    check("a viewer is shown the forwarder", any(fwd.peer in m.get("peers", []) for m in of(v_join, "members", room)))
    await asyncio.sleep(1.2)  # the relay takes 10 new connections a minute per address
    s = await connect(stranger)
    await s.send({"type": "join", "room": room, "pv": 2})
    s_join = await s.drain(1.5)
    peers = [p for m in of(s_join, "members", room) for p in m.get("peers", [])]
    check("a stranger is shown the forwarder", fwd.peer in peers)
    check("a stranger is not shown the viewer", viewer.peer not in peers)
    f_ev, v_ev = await f.drain(1.0), await v.drain(1.0)
    check("the forwarder is told the stranger came",
          any(e.get("peer_id") == stranger.peer for e in of(f_ev, "peer_joined", room)))
    check("the viewer is not told the stranger came",
          not any(e.get("peer_id") == stranger.peer for e in of(v_ev, "peer_joined", room)))

    await s.send(direct(room, viewer.peer, b"probe-to-viewer"))
    await s.send(direct(room, fwd.peer, b"probe-to-forwarder"))
    f_ev, v_ev = await f.drain(1.5), await v.drain(1.5)
    check("a stranger's direct reaches the forwarder", carries(f_ev, b"probe-to-forwarder"))
    check("a stranger's direct never reaches the viewer", not carries(v_ev, b"probe-to-viewer"))
    await s.send({"type": "check_peers", "peers": [viewer.peer, fwd.peer]})
    s_ev = await s.drain(1.5)
    answer = json.dumps([e for e in s_ev if isinstance(e, dict)])
    check("check_peers tells a stranger of the forwarder", fwd.peer in answer)
    check("check_peers tells a stranger nothing of the viewer", viewer.peer not in answer)

    await s.ws.close()
    v_ev, f_ev = await v.drain(1.5), await f.drain(1.5)
    check("the viewer is not told the stranger left",
          not any(e.get("peer_id") == stranger.peer for e in of(v_ev, "peer_left", room)))
    check("the forwarder is told the stranger left",
          any(e.get("peer_id") == stranger.peer for e in of(f_ev, "peer_left", room)))

    print("catch-up end mark")
    plain_room = os.urandom(16).hex()
    await v.send({"type": "join", "room": plain_room, "pv": 2})
    await v.drain(1.0)
    await v.send({"type": "topic_catchup", "room": plain_room, "channel": "~join", "max_age_secs": 0, "end": True})
    got = await v.drain(1.5)
    check("an asked catch-up is marked even with no ring",
          any(e.get("channel") == "~join" for e in of(got, "topic_catchup_done", plain_room)))
    await v.send({"type": "topic_catchup", "room": plain_room, "channel": "~join", "max_age_secs": 0})
    got = await v.drain(1.5)
    check("an unasked catch-up is never marked", not of(got, "topic_catchup_done"))

    for sock in (f, v):
        await sock.ws.close()
    failed = [l for l, ok in results if not ok]
    print(f"{len(results) - len(failed)}/{len(results)} passed")
    sys.exit(1 if failed else 0)


asyncio.run(main())
