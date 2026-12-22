#!/usr/bin/env python3
"""Live probe of the deployed relay: a 0.14 login (auth v3 with a session) is taken,
0.12.0 (v2 without a session) and 0.11 (v1) logins and a join without `pv:2` are turned
away, then a room, topic filtering, the subscription cap falling back to unfiltered, push
token checks. Throwaway identities only; everything it registers it removes.

    python3 relay_probe.py [wss url] [auth domain]   (defaults: the production relay)
"""
import asyncio
import base64
import hashlib
import json
import os
import ssl
import sys
import time

import nacl.signing
import websockets

URL = sys.argv[1] if len(sys.argv) > 1 else "wss://relay.anonlisten.com/ws"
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


def check(label, ok):
    results.append((label, ok))
    print(("  ok   " if ok else "  FAIL ") + label, flush=True)


async def recv_json(ws, want, timeout=5.0):
    end = time.time() + timeout
    while time.time() < end:
        try:
            m = await asyncio.wait_for(ws.recv(), timeout=max(0.05, end - time.time()))
        except asyncio.TimeoutError:
            return None
        if isinstance(m, str):
            j = json.loads(m)
            if j.get("type") in want:
                return j
    return None


async def recv_binary(ws, timeout=2.0):
    end = time.time() + timeout
    got = []
    while time.time() < end:
        try:
            m = await asyncio.wait_for(ws.recv(), timeout=max(0.05, end - time.time()))
        except asyncio.TimeoutError:
            break
        if isinstance(m, bytes):
            got.append(m)
    return got


async def connect_v2(ident, domain=DOMAIN):
    ws = await websockets.connect(URL, ssl=ssl.create_default_context(), max_size=None)
    await ws.send(json.dumps({"type": "auth_hello"}))
    ch = await recv_json(ws, {"auth_challenge", "auth_failed"})
    nonce = ch["nonce"]
    ts = int(time.time())
    msg = f"hollow-ws-auth2\n{domain}\n{nonce}\n{ident.peer}\n{ts}\nfull\n"
    await ws.send(json.dumps({"type": "auth", "app": "0.16.0", "v": 2, "peer_id": ident.peer, "public_key": ident.pub_b64,
                              "timestamp": ts, "nonce": nonce, "domain": domain, "signature": ident.sign(msg)}))
    r = await recv_json(ws, {"auth_ok", "auth_failed"})
    return ws, r or {}


async def connect_v3(ident, domain=DOMAIN):
    ws = await websockets.connect(URL, ssl=ssl.create_default_context(), max_size=None)
    await ws.send(json.dumps({"type": "auth_hello"}))
    ch = await recv_json(ws, {"auth_challenge", "auth_failed"})
    nonce = ch["nonce"]
    ts = int(time.time())
    msg = f"hollow-ws-auth3\n{domain}\n{nonce}\n{ident.peer}\n{ts}\nfull\n\nnew\n0"
    await ws.send(json.dumps({"type": "auth", "app": "0.16.0", "v": 3, "peer_id": ident.peer, "public_key": ident.pub_b64,
                              "timestamp": ts, "nonce": nonce, "domain": domain, "signature": ident.sign(msg),
                              "session": "new", "in_h": 0}))
    r = await recv_json(ws, {"auth_ok", "auth_failed"})
    return ws, (r or {}).get("type")


async def closed_as(ws, timeout=5.0):
    """The close code and reason the relay ends the socket with, None if it stays open."""
    try:
        await asyncio.wait_for(_drain_to_close(ws), timeout)
    except asyncio.TimeoutError:
        return None
    rcvd = getattr(ws, "close_rcvd", None)
    if rcvd is not None:
        return rcvd.code, rcvd.reason
    return getattr(ws, "close_code", None), getattr(ws, "close_reason", None)


async def _drain_to_close(ws):
    try:
        while True:
            await ws.recv()
    except websockets.exceptions.ConnectionClosed:
        return


async def connect_v1(ident):
    ws = await websockets.connect(URL, ssl=ssl.create_default_context(), max_size=None)
    ts = int(time.time())
    await ws.send(json.dumps({"type": "auth", "peer_id": ident.peer, "public_key": ident.pub_b64,
                              "timestamp": ts, "signature": ident.sign(f"hollow-ws-auth:{ident.peer}:{ts}")}))
    r = await recv_json(ws, {"auth_ok", "auth_failed"})
    return ws, (r or {}).get("type")


def topic_frame(room, topic, payload):
    return bytes([0x07]) + room.encode() + b"\0" + topic.encode() + b"\0" + payload


async def main():
    a, b = Ident(), Ident()
    wa, ra = await connect_v3(a)
    check("a 0.14 login (auth v3, a new session) is taken", ra == "auth_ok")
    wv1, rv1 = await connect_v1(Ident())
    check("a 0.11 login (auth v1) is refused", rv1 != "auth_ok")
    await wv1.close()
    wv2, rv2 = await connect_v2(Ident())
    check("a 0.12.0 login (auth v2, no session) is turned away as outdated",
          rv2.get("type") == "auth_failed" and rv2.get("error") == "client_outdated")
    await wv2.close()
    wb, rb = await connect_v3(b)
    check("a second 0.14 login is taken", rb == "auth_ok")
    wx, rx = await connect_v3(Ident(), domain="evil.example")
    check("a login signed for another domain is refused", rx == "auth_failed")
    await wx.close()

    room = "probe-" + os.urandom(6).hex()
    wo, ro = await connect_v3(Ident())
    await wo.send(json.dumps({"type": "join", "room": room}))
    shut = await closed_as(wo)
    check("a 0.13 join (no pv:2) closes its socket as outdated",
          ro == "auth_ok" and shut is not None and shut[0] == 1008 and shut[1] == "client_outdated")
    for ws in (wa, wb):
        await ws.send(json.dumps({"type": "join", "room": room, "pv": 2}))
    await asyncio.sleep(1.0)

    await wb.send(json.dumps({"type": "subscribe", "room": room, "topics": ["t1"]}))
    await asyncio.sleep(0.5)
    await recv_binary(wb, 0.3)
    await wa.send(topic_frame(room, "t1", b"one"))
    await wa.send(topic_frame(room, "t2", b"two"))
    got = await recv_binary(wb, 2.0)
    payloads = [f.split(b"\0")[-1] for f in got if f[:1] == b"\x08"]
    check("a subscribed topic arrives", b"one" in payloads)
    check("an unsubscribed topic is filtered", b"two" not in payloads)

    await wb.send(json.dumps({"type": "subscribe", "room": room, "topics": [f"x{i}" for i in range(20000)]}))
    await asyncio.sleep(0.5)
    await wa.send(topic_frame(room, "t2", b"three"))
    got = await recv_binary(wb, 2.0)
    payloads = [f.split(b"\0")[-1] for f in got if f[:1] == b"\x08"]
    check("a subscription past the cap leaves the room unfiltered, never silent", b"three" in payloads)

    await wa.send(json.dumps({"type": "register_push_token", "token": "probe-token", "platform": "android"}))
    r = await recv_json(wa, {"push_token_registered"}, 3.0)
    check("a push token for a real platform registers", r is not None)
    await wa.send(json.dumps({"type": "register_push_token", "token": "probe-token", "platform": "bogus"}))
    r = await recv_json(wa, {"push_token_registered"}, 1.5)
    check("an unknown platform is not registered", r is None)
    await wa.send(json.dumps({"type": "unregister_push_token"}))
    await asyncio.sleep(0.3)

    for ws in (wa, wb):
        await ws.send(json.dumps({"type": "leave", "room": room}))
        await ws.close()
    failed = [l for l, ok in results if not ok]
    print("PROBE", "PASSED" if not failed else f"FAILED ({len(failed)})")
    sys.exit(1 if failed else 0)


asyncio.run(main())
