#!/usr/bin/env python3
"""Live probe of the relay's kill list after D5, throwaway identities only: an order the
target identity's phrase signs survives a junk flood from the same address that pushes
out every opaque entry; an order under a forged recovery key does not; a half ack (stamp
alone) removes nothing; an ack naming issuer + stamp removes only that signal; the bare
ack clears the rest.

    python3 kill_probe.py [host] [port] [domain]
"""
import asyncio
import base64
import json
import ssl
import sys
import time

import nacl.signing
import websockets

HOST = sys.argv[1] if len(sys.argv) > 1 else "relay.anonlisten.com"
PORT = int(sys.argv[2]) if len(sys.argv) > 2 else 8443
DOMAIN = sys.argv[3] if len(sys.argv) > 3 else "relay.anonlisten.com"
B58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
PER_TARGET = 8
results = []


def b58(data: bytes) -> str:
    n = int.from_bytes(data, "big")
    out = ""
    while n:
        n, r = divmod(n, 58)
        out = B58[r] + out
    pad = len(data) - len(data.lstrip(b"\0"))
    return "1" * pad + out


class Key:
    def __init__(self):
        self.sk = nacl.signing.SigningKey.generate()
        self.raw = bytes(self.sk.verify_key)
        proto = bytes([0x08, 0x01, 0x12, 0x20]) + self.raw
        self.pub_b64 = base64.b64encode(proto).decode()
        self.id = b58(bytes([0x00, 0x24]) + proto)

    def sign(self, msg: str) -> str:
        return base64.b64encode(self.sk.sign(msg.encode()).signature).decode()


def check(label, ok):
    results.append((label, ok))
    print(("  ok   " if ok else "  FAIL ") + label, flush=True)


def consent(m, d):
    return {"device": d.id, "sig": d.sign(f"hollow-id1-join:{m.id}:{d.id}")}


def recovery(m, r, at, keep):
    keep = sorted(set(keep))
    r_pub = base64.b64encode(r.raw).decode()
    p = f"hollow-id1-recovery:{m.id}:{r_pub}:{at}:{','.join(keep)}"
    return r_pub, {"at_ms": at, "keep": keep, "sig_r": r.sign(p), "sig_m": m.sign(p)}


def order_blob(m, r, at, targets=()):
    """A DestroyIdentity as node/crypto_handler.rs builds it, base64 of its JSON."""
    targets = sorted(targets)
    p = f"hollow-destroy2:{m.id}:{at}:{','.join(targets)}:false"
    o = {"master_pubkey_b64": m.pub_b64, "master_peer_id": m.id, "issued_at_ms": at, "targets": targets,
         "notify_friends": False, "sig_b64": m.sign(p),
         "r_pub": base64.b64encode(r.raw).decode() if r else "", "sig_r": r.sign(p) if r else ""}
    return base64.b64encode(json.dumps(o).encode()).decode()


class Sock:
    def __init__(self, ws, key):
        self.ws, self.key, self.texts = ws, key, []

    async def drain(self, secs):
        end = time.time() + secs
        while time.time() < end:
            try:
                m = await asyncio.wait_for(self.ws.recv(), timeout=max(0.05, end - time.time()))
            except asyncio.TimeoutError:
                break
            if not isinstance(m, bytes):
                self.texts.append(json.loads(m))

    def kills(self):
        return [t for t in self.texts if t.get("type") == "kill_signal"]

    def stored(self):
        got = [t["stored"] for t in self.texts if t.get("type") == "kill_deposited"]
        self.texts = []
        return got[-1] if got else None


CONNECTS = []


async def pace():
    """The relay takes 10 new connections a minute from one address."""
    while len([c for c in CONNECTS if time.time() - c < 61]) >= 9:
        await asyncio.sleep(1)
    CONNECTS.append(time.time())


async def connect(key):
    await pace()
    ctx = ssl.create_default_context()
    ws = await websockets.connect(f"wss://{HOST}:{PORT}/ws", ssl=ctx, server_hostname=DOMAIN, max_size=None)
    await ws.send(json.dumps({"type": "auth_hello"}))
    nonce = json.loads(await ws.recv())["nonce"]
    ts = int(time.time())
    # A full login asks for a session, as every app since 0.12.1 does: a 0.15 relay refuses one without.
    msg = f"hollow-ws-auth3\n{DOMAIN}\n{nonce}\n{key.id}\n{ts}\nfull\n\nnew\n0"
    await ws.send(json.dumps({"type": "auth", "app": "0.16.0", "v": 3, "peer_id": key.id, "public_key": key.pub_b64,
                              "timestamp": ts, "nonce": nonce, "domain": DOMAIN, "signature": key.sign(msg),
                              "session": "new", "in_h": 0}))
    ok = json.loads(await ws.recv()).get("type") == "auth_ok"
    s = Sock(ws, key)
    await s.drain(0.8)
    return s, ok


async def deposit(s, target, at, blob):
    await s.ws.send(json.dumps({"type": "kill_deposit", "targets": [target], "issued_at_ms": at, "blob": blob}))
    await s.drain(0.6)
    return s.stored()


async def flood(target, at, n):
    """Junk from `n` throwaway issuers on this one address, sockets kept for reuse."""
    socks = []
    for _ in range(n):
        j = Key()
        js, _ = await connect(j)
        await deposit(js, target, at, order_blob(j, None, at))
        socks.append(js)
    return socks


async def visit(b_k):
    b, ok = await connect(b_k)
    await b.drain(1.0)
    return b, ok


async def main():
    m, r, fake_r = Key(), Key(), Key()
    a_k, b_k = Key(), Key()
    a, ok = await connect(a_k)
    check("the issuer logs in", ok)
    now = int(time.time() * 1000)
    r_pub, rec = recovery(m, r, now - 5000, [a_k.id, b_k.id])
    prot = {"master": m.id, "r_pub": r_pub, "recoveries": [rec], "phrase_admits": [],
            "consents": [consent(m, a_k), consent(m, b_k)], "vouches": [], "pendings": [], "legacy": [], "removals": []}
    await a.ws.send(json.dumps({"type": "join", "room": f"inbox:{m.id}", "pv": 2, "inbox_roster": prot}))
    await a.drain(1.0)

    # The phrase-signed order goes in first, so in a shared pool it would be the oldest.
    t = now
    genuine = order_blob(m, r, t)
    check("the phrase-signed order is parked", await deposit(a, b_k.id, t, genuine) == 1)
    check("the same order again is refused", await deposit(a, b_k.id, t, genuine) == 0)
    junk_socks = await flood(b_k.id, t, PER_TARGET + 1)
    b, ok = await visit(b_k)
    check("the target logs in", ok)
    kills = b.kills()
    check("the target is handed the order first", bool(kills) and kills[0]["blob"] == genuine)
    check("it names its issuer and stamp", bool(kills) and kills[0].get("issuer") == a_k.id and kills[0]["issued_at_ms"] == t)
    check("the junk flood kept only its own cap", len(kills) == PER_TARGET + 1)
    junk = [k for k in kills if k["blob"] != genuine]

    # Acks: half of a signal answers nothing; issuer + stamp answers one.
    await b.ws.send(json.dumps({"type": "kill_ack", "issued_at_ms": t}))
    await b.ws.send(json.dumps({"type": "kill_ack", "issuer": junk[0]["issuer"], "issued_at_ms": t}))
    await b.drain(0.5)
    await b.ws.close()
    b, _ = await visit(b_k)
    kills = b.kills()
    check("a stamp alone removes nothing, issuer + stamp removes one junk",
          len(kills) == PER_TARGET and kills[0]["blob"] == genuine and junk[0]["issuer"] not in [k["issuer"] for k in kills])
    await b.ws.send(json.dumps({"type": "kill_ack", "issuer": a_k.id, "issued_at_ms": t}))
    await b.drain(0.5)
    await b.ws.close()
    b, _ = await visit(b_k)
    check("the order's own ack removes it", genuine not in [k["blob"] for k in b.kills()])

    # A forged recovery key earns no protected slot: once it is the oldest opaque entry,
    # one more junk issuer pushes it out.
    held = {k["issuer"] for k in b.kills()}
    forged = order_blob(m, fake_r, t + 1)
    check("a forged order is parked opaque", await deposit(a, b_k.id, t + 1, forged) == 1)
    for js in junk_socks:
        if js.key.id in held:
            await deposit(js, b_k.id, t + 2, order_blob(js.key, None, t + 2))
    late = next(js for js in junk_socks if js.key.id not in held)
    await deposit(late, b_k.id, t + 2, order_blob(late.key, None, t + 2))
    await b.ws.close()
    b, _ = await visit(b_k)
    check("one more junk issuer pushed the forged order out",
          forged not in [k["blob"] for k in b.kills()] and len(b.kills()) == PER_TARGET)

    await b.ws.send(json.dumps({"type": "kill_ack"}))
    await b.drain(0.5)
    await b.ws.close()
    b, _ = await visit(b_k)
    check("the bare ack clears the rest", not b.kills())

    for x in [a, b] + junk_socks:
        await x.ws.close()
    failed = [l for l, ok in results if not ok]
    print("PROBE", "PASSED" if not failed else f"FAILED ({len(failed)})")
    sys.exit(1 if failed else 0)


asyncio.run(main())
