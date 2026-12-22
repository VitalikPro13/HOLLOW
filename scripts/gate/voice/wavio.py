"""WAV read/write for the G4 voice gate: PCM 16/24/32 and float 32/64, numpy only."""
import struct

import numpy as np


def read(path):
    """Returns (samples as float64 [frames, channels], rate)."""
    with open(path, 'rb') as f:
        b = f.read()
    if b[:4] != b'RIFF' or b[8:12] != b'WAVE':
        raise ValueError(f'{path}: not a RIFF/WAVE file')
    fmt = ch = rate = bits = None
    data = None
    p = 12
    while p + 8 <= len(b):
        cid, n = b[p:p + 4], struct.unpack('<I', b[p + 4:p + 8])[0]
        body = b[p + 8:p + 8 + n]
        if cid == b'fmt ':
            fmt, ch, rate = struct.unpack('<HHI', body[:8])
            bits = struct.unpack('<H', body[14:16])[0]
            if fmt == 0xFFFE:
                fmt = struct.unpack('<H', body[24:26])[0]
        elif cid == b'data':
            data = body
        p += 8 + n + (n & 1)
    if fmt is None or data is None:
        raise ValueError(f'{path}: no fmt or data chunk')
    if fmt == 3 and bits in (32, 64):
        x = np.frombuffer(data[:len(data) // (bits // 8) * (bits // 8)], '<f%d' % (bits // 8)).astype(np.float64)
    elif fmt == 1 and bits == 16:
        x = np.frombuffer(data[:len(data) // 2 * 2], '<i2') / 32768.0
    elif fmt == 1 and bits == 32:
        x = np.frombuffer(data[:len(data) // 4 * 4], '<i4') / 2147483648.0
    elif fmt == 1 and bits == 24:
        u = np.frombuffer(data[:len(data) // 3 * 3], np.uint8).reshape(-1, 3).astype(np.int32)
        v = u[:, 0] | (u[:, 1] << 8) | (u[:, 2] << 16)
        x = np.where(v >= 1 << 23, v - (1 << 24), v) / 8388608.0
    else:
        raise ValueError(f'{path}: WAV format {fmt}/{bits} bits not supported')
    x = x[:len(x) // ch * ch].reshape(-1, ch)
    return x, rate


def write_float(path, x, rate):
    """Writes float32 WAV; x is [frames] or [frames, channels]."""
    x = np.asarray(x, np.float32)
    if x.ndim == 1:
        x = x[:, None]
    ch = x.shape[1]
    data = x.astype('<f4').tobytes()
    hdr = b'RIFF' + struct.pack('<I', 36 + len(data)) + b'WAVE'
    hdr += b'fmt ' + struct.pack('<IHHIIHH', 16, 3, ch, rate, rate * 4 * ch, 4 * ch, 32)
    hdr += b'data' + struct.pack('<I', len(data))
    with open(path, 'wb') as f:
        f.write(hdr + data)
