#!/usr/bin/env python3
"""Live probe of the relay's inbox gate (design ID-1R) with throwaway identities:
a 0.11 master-signed list opens no inbox, a 0.12 roster opens it for a
member only, the master key alone opens a protected inbox in no form, a removal
takes the removed device's inbox at once and an older roster does not give it back.

    python3 inbox_probe.py [host] [port] [domain]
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

HOST = sys.argv[1] if len(sys.argv) > 1 else "relay.anonlisten.com"
PORT = int(sys.argv[2]) if len(sys.argv) > 2 else 443
DOMAIN = sys.argv[3] if len(sys.argv) > 3 else "relay.anonlisten.com"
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


# -- Statements, byte for byte identity/roster.rs --

def consent(m, d):
    return {"device": d.id, "sig": d.sign(f"hollow-id1-join:{m.id}:{d.id}")}


def legacy(m, d):
    return {"device": d.id, "sig_m": m.sign(f"hollow-id1-legacy:{m.id}:{d.id}")}


def recovery(m, r, at, keep):
    keep = sorted(set(keep))
    r_pub = base64.b64encode(r.raw).decode()
    p = f"hollow-id1-recovery:{m.id}:{r_pub}:{at}:{','.join(keep)}"
    return r_pub, {"at_ms": at, "keep": keep, "sig_r": r.sign(p), "sig_m": m.sign(p)}


def base_of(m, r_pub, rec):
    p = f"hollow-id1-recovery:{m.id}:{r_pub}:{rec['at_ms']}:{','.join(rec['keep'])}"
    return hashlib.sha256(p.encode()).hexdigest()[:32]


def vouch(m, by, base, d):
    return {"base": base, "device": d.id, "by": by.id, "sig": by.sign(f"hollow-id1-admit:{m.id}:{base}:{d.id}")}


def pending(m, base, d):
    return {"base": base, "device": d.id, "sig_m": m.sign(f"hollow-id1-pending:{m.id}:{base}:{d.id}")}


def removal(m, by, base, d, keep=()):
    keep = sorted(set(keep))
    p = f"hollow-id1-remove:{m.id}:{base}:{d.id}:{','.join(keep)}"
    return {"base": base, "device": d.id, "by": by.id, "keep_vouched": keep, "sig": by.sign(p)}


def roster(m, **kw):
    r = {"master": m.id, "r_pub": "", "recoveries": [], "phrase_admits": [], "consents": [], "vouches": [],
         "pendings": [], "legacy": [], "removals": []}
    r.update(kw)
    return r


def device_list(m, version, devices, revoked=()):
    devices, revoked = sorted(devices), sorted(revoked)
    p = f"hollow-devices:{m.id}:{version}:{','.join(devices)}:{','.join(revoked)}"
    return {"master_pubkey_b64": m.pub_b64, "master_peer_id": m.id, "devices": devices, "revoked": revoked,
            "version": version, "sig_b64": m.sign(p)}


# -- The wire --

class Sock:
    def __init__(self, ws, key):
        self.ws, self.key, self.frames, self.texts = ws, key, [], []

    async def drain(self, secs):
        end = time.time() + secs
        while time.time() < end:
            try:
                m = await asyncio.wait_for(self.ws.recv(), timeout=max(0.05, end - time.time()))
            except asyncio.TimeoutError:
                break
            if isinstance(m, bytes):
                self.frames.append(m)
            else:
                self.texts.append(json.loads(m))

    def payloads(self):
        out = [f.split(b"\0", 2)[-1] for f in self.frames if f[:1] == b"\x06"]
        self.frames = []
        return out

    def members(self, room):
        got = [t["peers"] for t in self.texts if t.get("type") == "members" and t.get("room") == room]
        return got[-1] if got else None

    def left(self, room, who):
        return any(t.get("type") == "peer_left" and t.get("room") == room and t.get("peer_id") == who
                   for t in flat(self.texts))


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


async def connect(key):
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
    return Sock(ws, key), ok


async def join(s, room, **proof):
    msg = {"type": "join", "room": room, "pv": 2}
    msg.update(proof)
    await s.ws.send(json.dumps(msg))
    await s.drain(1.2)


async def deposit(s, room, target, payload):
    await s.ws.send(b"\x04" + room.encode() + b"\0" + target.encode() + b"\0" + payload)
    await asyncio.sleep(0.4)


async def main():
    m, r, fake_r = Key(), Key(), Key()
    a_k, b_k, t_k, s_k = Key(), Key(), Key(), Key()
    inbox = f"inbox:{m.id}"
    socks = []
    for k in (a_k, b_k, t_k, s_k):
        s, ok = await connect(k)
        check(f"login {len(socks)}", ok)
        socks.append(s)
    a, b, t, s = socks

    # A 0.11 client: the master-signed list opens no inbox.
    await join(a, inbox, inbox_proof=device_list(m, 1, [a_k.id]))
    await join(s, inbox)
    await deposit(s, inbox, m.id, b"req1")
    await a.drain(1.0)
    check("a 0.11 list gets no deposit live", b"req1" not in a.payloads())

    # A 0.12 roster: a member owns the inbox and is replayed the mailbox.
    leg = roster(m, consents=[consent(m, a_k), consent(m, b_k)], legacy=[legacy(m, a_k)])
    leg["vouches"] = [vouch(m, a_k, "legacy", b_k)]
    await join(a, inbox, inbox_roster=leg)
    check("a member's roster replays the mailbox", b"req1" in a.payloads())
    await join(b, inbox, inbox_roster=leg)
    check("a vouched device owns the inbox and sees its sibling", sorted(b.members(inbox) or []) == sorted([a_k.id, b_k.id]))
    check("and is replayed the mailbox", b"req1" in b.payloads())

    # The phrase makes it protected.
    now = int(time.time() * 1000)
    r_pub, rec = recovery(m, r, now - 5000, [a_k.id, b_k.id])
    base = base_of(m, r_pub, rec)
    prot = roster(m, r_pub=r_pub, recoveries=[rec], consents=[consent(m, a_k), consent(m, b_k)])
    await join(a, inbox, inbox_roster=prot)
    check("a protected roster keeps its member", a.members(inbox) is not None and a_k.id in a.members(inbox))
    a.payloads()

    # The master key alone, in every form, owns nothing now.
    await join(t, inbox, inbox_proof=device_list(m, 10**12, [t_k.id]))
    check("a master-signed list opens no protected inbox", t.members(inbox) == [t_k.id] and not t.payloads())
    stolen = dict(prot)
    stolen["consents"] = prot["consents"] + [consent(m, t_k)]
    stolen["legacy"] = [legacy(m, t_k)]
    stolen["pendings"] = [pending(m, base, t_k)]
    stolen["vouches"] = [vouch(m, t_k, base, t_k)]
    await join(t, inbox, inbox_roster=stolen)
    check("a backup holder's roster owns nothing", t.members(inbox) == [t_k.id] and not t.payloads())
    f_pub, f_rec = recovery(m, fake_r, now, [t_k.id])
    forged = roster(m, r_pub=f_pub, recoveries=[f_rec], consents=[consent(m, t_k)])
    await join(t, inbox, inbox_roster=forged)
    check("a recovery key the backup holder minted owns nothing", t.members(inbox) == [t_k.id] and not t.payloads())
    await deposit(s, inbox, m.id, b"req2")
    await a.drain(1.0)
    await t.drain(0.5)
    check("the owner still gets deposits live", b"req2" in a.payloads())
    check("the backup holder gets none", not t.payloads())

    # A removal takes the inbox at once; an older roster does not give it back.
    b.texts = []
    a.texts = []
    removing = dict(prot)
    removing["removals"] = [removal(m, a_k, base, b_k)]
    await join(a, inbox, inbox_roster=removing)
    await b.drain(0.5)
    check("the owners left see the removed device leave", a.left(inbox, b_k.id))
    b.payloads()
    await deposit(s, inbox, m.id, b"req3")
    await a.drain(1.0)
    await b.drain(0.5)
    check("the removed device gets no deposit", b"req3" not in b.payloads())
    check("the remover does", b"req3" in a.payloads())
    await join(b, inbox, inbox_roster=prot)
    check("an older roster gives the removed device nothing back", b.members(inbox) == [b_k.id] and not b.payloads())

    for x in socks:
        await x.ws.close()
    failed = [l for l, ok in results if not ok]
    print("PROBE", "PASSED" if not failed else f"FAILED ({len(failed)})")
    sys.exit(1 if failed else 0)


asyncio.run(main())
