"""G4 analyser: the far end of a call against the reference clip, numpy only.

usage: analyze_voice.py <reference.wav> <far.wav> [<far.wav> ...] [--json out.json]

Each far_<variant>.wav (b's output loopback while a's mic plays the reference) gives:
  <variant>.lr_corr      peak of the normalized L/R cross-correlation (+-100 ms), 1.0 = the
                         same voice in both ears
  <variant>.lr_lag_ms    |lag| of that peak; #205 put one ear ~52 ms behind the other
  <variant>.lr_diff_db   RMS of L-R relative to L, dB (identical = -120, Opus stereo ~ -60,
                         two different signals ~ 0)
  <variant>.lr_balance_db  |L level - R level|, dB
  <variant>.identical_pct  share of speech samples equal in both ears: 100 = a mono stream
                         (Voice quality); a stereo stream decodes near 0 even from one voice,
                         so 100 in Music means the stereo path was never exercised
  <variant>.level_dbfs   RMS of (L+R)/2 over the frames where the reference speaks
  <variant>.ref_corr     correlation of the far end's 10 ms energy envelope with the
                         reference's, at the best delay: the clip came through, whole
  <variant>.ref_delay_ms that delay (record start to far-end speech; information only)
  <variant>.active_s     seconds of far-end speech above -40 dB of its loudest frame
A file with one channel, or silence, gives what it can and a note.
"""
import argparse
import json
import sys
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import wavio  # noqa: E402


def db(x):
    return float(20 * np.log10(max(float(x), 1e-6)))


def frames_rms(x, frame):
    n = len(x) // frame
    return np.sqrt(np.mean(x[:n * frame].reshape(n, frame) ** 2, axis=1))


def xcorr(a, b, maxlag):
    """Normalized cross-correlation of a and b for lags -maxlag..maxlag (+ = a later)."""
    nfft = 1 << int(np.ceil(np.log2(len(a) + len(b) + maxlag)))
    cc = np.fft.irfft(np.fft.rfft(a, nfft) * np.conj(np.fft.rfft(b, nfft)), nfft)
    cc = np.concatenate([cc[-maxlag:], cc[:maxlag + 1]])
    return cc / (np.sqrt(np.sum(a * a) * np.sum(b * b)) + 1e-12)


def analyse(ref, far, fs):
    out, notes = {}, []
    frame = fs // 100
    mid = far.mean(axis=1)
    # Reference alignment on 10 ms energy envelopes: the far end starts 0..8 s after the
    # recording does (spawn order, network, jitter buffer).
    er, ef = frames_rms(ref, frame), frames_rms(mid, frame)
    if ef.max() <= 1e-6:
        return out, ['far end silent']
    best, lag = -2.0, 0
    for d in range(0, max(1, min(800, len(ef) - len(er) // 2))):
        seg = ef[d:d + len(er)]
        r = er[:len(seg)]
        if len(seg) < len(er) // 2 or seg.std() == 0:
            break
        c = float(np.corrcoef(r, seg)[0, 1])
        if c > best:
            best, lag = c, d
    out['ref_corr'] = round(best, 4)
    out['ref_delay_ms'] = float(lag * 10)
    ref_on = er > er.max() * 10 ** (-30 / 20)
    on = np.zeros(len(ef), bool)
    on[lag:lag + len(er)] = ref_on[:max(0, min(len(er), len(ef) - lag))]
    idx = (np.nonzero(on)[0][:, None] * frame + np.arange(frame)).ravel()
    out['level_dbfs'] = round(db(np.sqrt(np.mean(mid[idx] ** 2))), 2) if len(idx) else -120.0
    out['active_s'] = round(float(np.sum(ef > ef.max() * 10 ** (-40 / 20))) / 100, 2)
    if far.shape[1] < 2:
        notes.append('mono recording: no L/R metrics')
        return out, notes
    l, r = far[idx, 0], far[idx, 1]
    rl, rr = np.sqrt(np.mean(l * l)), np.sqrt(np.mean(r * r))
    out['lr_balance_db'] = round(abs(db(rl) - db(rr)), 2)
    out['lr_diff_db'] = round(max(-120.0, db(np.sqrt(np.mean((l - r) ** 2))) - db(rl)), 2)
    out['identical_pct'] = round(float(np.mean(l == r)) * 100, 2)
    a0, a1 = lag * frame, min(len(mid), (lag + len(er)) * frame)
    cc = xcorr(far[a0:a1, 0], far[a0:a1, 1], int(0.1 * fs))
    k = int(np.argmax(np.abs(cc)))
    out['lr_corr'] = round(float(np.abs(cc[k])), 4)
    out['lr_lag_ms'] = round(abs(1000.0 * (k - int(0.1 * fs)) / fs), 2)
    return out, notes


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('reference')
    ap.add_argument('far', nargs='+')
    ap.add_argument('--json')
    a = ap.parse_args()
    ref, fs = wavio.read(a.reference)
    ref = ref.mean(axis=1)
    metrics, notes = {}, []
    for f in a.far:
        x, rate = wavio.read(f)
        name = Path(f).stem
        variant = name[4:] if name.startswith('far_') else name
        if rate != fs:
            notes.append(f'{variant}: rate {rate} differs from the reference {fs}')
            continue
        m, n = analyse(ref, x, fs)
        for key, v in m.items():
            metrics[f'{variant}.{key}'] = v
        notes += [f'{variant}: {s}' for s in n]
        print(f'{variant}: ' + ' '.join(f'{k}={v}' for k, v in m.items()) + ('' if not n else ' | ' + '; '.join(n)))
    if a.json:
        Path(a.json).write_text(json.dumps({'metrics': metrics, 'notes': notes}, indent=1))


if __name__ == '__main__':
    main()
