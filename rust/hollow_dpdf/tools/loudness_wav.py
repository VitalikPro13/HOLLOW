#!/usr/bin/env python3
"""Write raw f32 mono 48 kHz audio as a 24-bit WAV at a target integrated loudness (pyloudnorm, BS.1770).

Usage:
    python loudness_wav.py <in.f32> <out.wav> [target_lufs=-20]

Matches the listening set in ~/dev/audio_ref/mv6/listen/ (-20 LUFS, PCM_24, mono).
"""
import sys

import numpy as np
import pyloudnorm as pyln
import soundfile as sf


def main():
    x = np.fromfile(sys.argv[1], dtype="<f4").astype(np.float64)
    target = float(sys.argv[3]) if len(sys.argv) > 3 else -20.0
    lufs = pyln.Meter(48000).integrated_loudness(x)
    y = x * 10 ** ((target - lufs) / 20)
    peak = np.max(np.abs(y))
    sf.write(sys.argv[2], y, 48000, subtype="PCM_24")
    print(f"{sys.argv[2]}: {lufs:.2f} -> {target:.1f} LUFS, peak {20 * np.log10(peak):.1f} dBFS")


if __name__ == "__main__":
    main()
