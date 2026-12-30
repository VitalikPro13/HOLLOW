#!/usr/bin/env python3
"""Independent implementation of the hollow-blob1 format (.team/DESIGN.txt), written from the
design text only, to produce known-answer vectors for node/blob.rs and for hollow-blobd (S2).

Usage: python3 -I rust/hollow_core/tests/blob_kat.py > rust/hollow_core/tests/blob_vectors.json  (needs the `cryptography` package)
"""
import hashlib
import json
import struct
import sys

from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.hazmat.primitives.ciphers.aead import AESGCM

CHUNK = 1 << 20
TAG = 16
CT_CHUNK = CHUNK + TAG
MAX_CHUNKS = 1 << 20
MAX_SIZE = MAX_CHUNKS * CHUNK


def sha(b):
    return hashlib.sha256(b).digest()


def padded_len(size):
    """Padme (Nikitin et al., PETS 2019): E = floor(log2 L), S = floor(log2 E) + 1, round the
    low E - S bits up. L = 0 and L = 1 stay as they are."""
    if size == 0:
        return 0
    e = size.bit_length() - 1
    s = e.bit_length()
    mask = (1 << (e - s)) - 1
    return (size + mask) & ~mask


def chunks_for(stored):
    return 1 if stored == 0 else -(-stored // CHUNK)


def commit(key, prefix, stored):
    return sha(b"hollow-blob-commit1" + key + prefix + struct.pack(">Q", stored))


def aad(i, last, size):
    return b"hollow-blob1" + struct.pack(">I", i) + bytes([1 if last else 0]) + struct.pack(">Q", size)


def nonce(prefix, i):
    return prefix + struct.pack(">I", i)


def plaintext(size):
    return (bytes(range(251)) * (size // 251 + 1))[:size]


def seal(key, prefix, pt, padded=True):
    size = len(pt)
    stored = pt + bytes((padded_len(size) if padded else size) - size)
    n = chunks_for(len(stored))
    g = AESGCM(key)
    cts = []
    for i in range(n):
        piece = stored[i * CHUNK:(i + 1) * CHUNK]
        cts.append(g.encrypt(nonce(prefix, i), piece, aad(i, i == n - 1, size)))
    index = commit(key, prefix, len(stored)) + b"".join(sha(c) for c in cts)
    return cts, index, sha(index)


def blob_pin(salt, blob_id, size):
    h = hashlib.sha256()
    h.update(b"hollow-blob-pin1")
    h.update(salt)
    h.update(struct.pack("<Q", len(blob_id)))
    h.update(blob_id.encode())
    h.update(struct.pack("<Q", 8))
    h.update(struct.pack("<Q", size))
    return h.hexdigest()


def case(name, key, prefix, size, padded=True):
    pt = plaintext(size)
    cts, index, bid = seal(key, prefix, pt, padded)
    stored = padded_len(size) if padded else size
    n = len(cts)
    whole = b"".join(cts)
    out = {
        "name": name,
        "key": key.hex(),
        "nonce_prefix": prefix.hex(),
        "size": size,
        "padded": padded,
        "stored": stored,
        "chunks": n,
        "commit": commit(key, prefix, stored).hex(),
        "index": index.hex(),
        "id": bid.hex(),
        "cipher_len": len(whole),
        "cipher_sha256": sha(whole).hex(),
        "plain_sha256": sha(pt).hex(),
        "first_nonce": nonce(prefix, 0).hex(),
        "first_aad": aad(0, n == 1, size).hex(),
        "last_nonce": nonce(prefix, n - 1).hex(),
        "last_aad": aad(n - 1, True, size).hex(),
    }
    if len(whole) <= 256:
        out["ciphertext"] = whole.hex()
    return out


def geometry_from_cipher(length):
    if length == 0:
        return None
    n = -(-length // CT_CHUNK)
    last = length - (n - 1) * CT_CHUNK
    # an exact multiple of CHUNK ends on a full last chunk, never an extra empty one
    stored = length - TAG * n
    if last < TAG or chunks_for(stored) != n or n > MAX_CHUNKS:
        return None
    return {"chunks": n, "stored": stored}


def index_shape(length):
    if length % 32 != 0 or length < 64 or length > 32 * (MAX_CHUNKS + 1):
        return None
    return length // 32 - 1


def span(size, start, end):
    if start >= end or end > size:
        return None
    first, last = start // CHUNK, (end - 1) // CHUNK
    stored = padded_len(size)
    n = chunks_for(stored)
    last_len = stored - (n - 1) * CHUNK
    cend = last * CT_CHUNK + ((CHUNK if last < n - 1 else last_len) + TAG)
    return {
        "first": first,
        "last": last,
        "cipher_start": first * CT_CHUNK,
        "cipher_end": cend,
        "skip": start - first * CHUNK,
        "len": end - start,
    }


# --- a two-key ("invisible salamander") chunk: one ciphertext and tag valid under two keys ---

def _gmul(x, y):
    r = 0xE1 << 120
    z, v = 0, y
    for i in range(128):
        if (x >> (127 - i)) & 1:
            z ^= v
        v = (v >> 1) ^ r if v & 1 else v >> 1
    return z


def _gpow(x, e):
    acc = 1 << 127  # the field's one in GCM bit order
    while e:
        if e & 1:
            acc = _gmul(acc, x)
        x = _gmul(x, x)
        e >>= 1
    return acc


def _ginv(x):
    return _gpow(x, (1 << 128) - 2)


def _aes_block(key, block):
    e = Cipher(algorithms.AES(key), modes.ECB()).encryptor()
    return int.from_bytes(e.update(block) + e.finalize(), "big")


def _blocks(b):
    b = b + bytes(-len(b) % 16)
    return [int.from_bytes(b[i:i + 16], "big") for i in range(0, len(b), 16)]


def _ghash(h, a, c):
    lens = (len(a) * 8 << 64) | (len(c) * 8)
    x = 0
    for blk in _blocks(a) + _blocks(c) + [lens]:
        x = _gmul(x ^ blk, h)
    return x


def salamander(key_a, key_b, prefix, size):
    """A one-chunk blob of `size` (a multiple of 16, >= 16) whose ciphertext opens under both keys."""
    n_once = nonce(prefix, 0)
    a = aad(0, True, size)
    j0 = n_once + b"\x00\x00\x00\x01"
    ha, hb = _aes_block(key_a, bytes(16)), _aes_block(key_b, bytes(16))
    ea, eb = _aes_block(key_a, j0), _aes_block(key_b, j0)
    cblocks = [int.from_bytes(sha(b"salamander" + bytes([i]))[:16], "big")
               for i in range(size // 16)]
    free = 0  # the first ciphertext block absorbs the difference
    m = len(_blocks(a)) + len(cblocks) + 1
    power = m - (len(_blocks(a)) + free + 1) + 1
    cblocks[free] = 0
    c0 = b"".join(x.to_bytes(16, "big") for x in cblocks)
    rhs = _ghash(ha, a, c0) ^ ea ^ _ghash(hb, a, c0) ^ eb
    cblocks[free] = _gmul(rhs, _ginv(_gpow(ha, power) ^ _gpow(hb, power)))
    c = b"".join(x.to_bytes(16, "big") for x in cblocks)
    tag = (_ghash(ha, a, c) ^ ea).to_bytes(16, "big")
    assert tag == (_ghash(hb, a, c) ^ eb).to_bytes(16, "big")
    ct = c + tag
    pa = AESGCM(key_a).decrypt(n_once, ct, a)  # the library confirms both keys open it
    pb = AESGCM(key_b).decrypt(n_once, ct, a)
    assert pa != pb
    hashes = sha(ct)
    index_a = commit(key_a, prefix, size) + hashes
    index_b = commit(key_b, prefix, size) + hashes
    return {
        "key_a": key_a.hex(),
        "key_b": key_b.hex(),
        "nonce_prefix": prefix.hex(),
        "size": size,
        "ciphertext": ct.hex(),
        "plaintext_a": pa.hex(),
        "plaintext_b": pb.hex(),
        "index_a": index_a.hex(),
        "id_a": sha(index_a).hex(),
        "index_b": index_b.hex(),
        "id_b": sha(index_b).hex(),
    }


def main():
    k = lambda seed: bytes((i * 29 + seed) % 256 for i in range(32))
    p = lambda seed: bytes((i * 53 + seed) % 256 for i in range(8))
    sizes = [
        ("empty", 0),
        ("one_byte", 1),
        ("small", 100),
        ("chunk_minus_one", CHUNK - 1),
        ("one_full_chunk", CHUNK),
        ("chunk_plus_one", CHUNK + 1),
        ("three_chunks", 2 * CHUNK + 5),
        ("two_full_chunks", 2 * CHUNK),
        ("padding_crosses_into_new_chunks", 64 * CHUNK + 1),
    ]
    cases = [case(name, k(s), p(s), size) for s, (name, size) in enumerate(sizes)]
    cases.append(case("exact_small", k(40), p(40), 100, padded=False))
    cases.append(case("exact_chunk_plus_one", k(41), p(41), CHUNK + 1, padded=False))

    pad_sizes = sorted(set(list(range(0, 20)) + [63, 64, 65, 100, 127, 128, 129, 3000, 4095, 4096, 4097,
                                                  CHUNK - 1, CHUNK, CHUNK + 1, 2 * CHUNK - 1, 2 * CHUNK + 5,
                                                  64 * CHUNK, 64 * CHUNK + 1, 65 * CHUNK, 1 << 32, (1 << 32) + 1,
                                                  MAX_SIZE - CHUNK - 1, MAX_SIZE - 1, MAX_SIZE]))
    padding = []
    for size in pad_sizes:
        pad = padded_len(size)
        assert size <= pad <= MAX_SIZE and padded_len(pad) == pad
        padding.append({
            "size": size,
            "padded": pad,
            "chunks_padded": chunks_for(pad),
            "cipher_len_padded": pad + TAG * chunks_for(pad),
            "chunks_exact": chunks_for(size),
            "cipher_len_exact": size + TAG * chunks_for(size),
        })

    salt = bytes(range(16))
    pins = [{"salt": salt.hex(), "id": c["id"], "size": c["size"], "pin": blob_pin(salt, c["id"], c["size"])}
            for c in cases[:3]]

    cipher_lens = [0, 1, 15, 16, 17, 100, CT_CHUNK - 1, CT_CHUNK, CT_CHUNK + 1, CT_CHUNK + 15,
                   CT_CHUNK + 16, 2 * CT_CHUNK + 21, MAX_CHUNKS * CT_CHUNK, MAX_CHUNKS * CT_CHUNK + 16]
    geometry = []
    for length in cipher_lens:
        g = geometry_from_cipher(length)
        geometry.append({"cipher_len": length, "ok": g is not None, **(g or {})})

    index_lens = [0, 31, 32, 33, 63, 64, 65, 96, 32 * (MAX_CHUNKS + 1), 32 * (MAX_CHUNKS + 2)]
    index_shapes = []
    for length in index_lens:
        s = index_shape(length)
        index_shapes.append({"len": length, "ok": s is not None, **({"chunks": s} if s is not None else {})})

    range_inputs = [
        (0, 0, 0), (0, 0, 1), (1, 0, 1), (100, 10, 20), (100, 20, 10), (100, 10, 10), (100, 0, 101),
        (CHUNK, 0, CHUNK), (CHUNK, CHUNK - 1, CHUNK), (CHUNK + 1, CHUNK, CHUNK + 1),
        (CHUNK + 1, CHUNK - 1, CHUNK + 1), (2 * CHUNK + 5, 5, 2 * CHUNK + 5),
        (2 * CHUNK + 5, CHUNK, 2 * CHUNK), (2 * CHUNK + 5, 2 * CHUNK + 4, 2 * CHUNK + 5),
        (MAX_SIZE, MAX_SIZE - 1, MAX_SIZE),
        (64 * CHUNK + 1, 64 * CHUNK, 64 * CHUNK + 1), (64 * CHUNK + 1, 0, 64 * CHUNK + 2),
        (MAX_SIZE - 1, MAX_SIZE - 2, MAX_SIZE - 1), (100, 99, 100), (100, 100, 104),
    ]
    ranges = []
    for size, start, end in range_inputs:
        s = span(size, start, end)
        ranges.append({"size": size, "start": start, "end": end, "ok": s is not None, **(s or {})})

    good = cases[2]
    index_checks = [
        {"name": "honest", "id": good["id"], "index": good["index"], "ok": True},
        {"name": "id_of_another_blob", "id": cases[1]["id"], "index": good["index"], "ok": False},
        {"name": "one_bit_flipped",
         "id": good["id"],
         "index": good["index"][:-1] + ("0" if good["index"][-1] != "0" else "1"),
         "ok": False},
        {"name": "commitment_only", "id": sha(bytes.fromhex(good["commit"])).hex(), "index": good["commit"],
         "ok": False},
    ]

    hexes = [
        {"kind": "id", "input": "ab" * 32, "ok": True},
        {"kind": "id", "input": "AB" * 32, "ok": False},
        {"kind": "id", "input": "ab" * 31 + "a", "ok": False},
        {"kind": "id", "input": "ab" * 33, "ok": False},
        {"kind": "id", "input": "ag" * 32, "ok": False},
        {"kind": "id", "input": " " + "ab" * 31 + "a", "ok": False},
        {"kind": "key", "input": "0f" * 32, "ok": True},
        {"kind": "key", "input": "0F" * 32, "ok": False},
        {"kind": "key", "input": "", "ok": False},
        {"kind": "nonce_prefix", "input": "0123456789abcdef", "ok": True},
        {"kind": "nonce_prefix", "input": "0x23456789abcdef", "ok": False},
        {"kind": "nonce_prefix", "input": "0123456789abcde", "ok": False},
        {"kind": "salt", "input": "00" * 16, "ok": True},
        {"kind": "salt", "input": "00" * 17, "ok": False},
    ]

    doc = {
        "format": "hollow-blob1",
        "generator": ".team/kat.py (Python, cryptography AESGCM), independent of node/blob.rs",
        "chunk": CHUNK,
        "tag": TAG,
        "max_chunks": MAX_CHUNKS,
        "plaintext_rule": "byte j of a case's plaintext is j % 251",
        "cases": cases,
        "pins": pins,
        "geometry": geometry,
        "index_shapes": index_shapes,
        "index_checks": index_checks,
        "ranges": ranges,
        "hex": hexes,
        "padding": padding,
        "salamander": salamander(k(90), k(91), p(90), 64),
    }
    json.dump(doc, sys.stdout, indent=1)
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
