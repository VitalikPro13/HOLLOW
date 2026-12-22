#!/usr/bin/env python3
"""Golden vectors for the crate's unit tests (tests/data/), from ONNX Runtime and dpdfnet.StreamEnhancer.

Usage:
    python make_golden.py <dpdfnet2_48khz_hr.onnx> <take.wav> <out_dir>

Takes 0.3 s of channel 0 starting at 5 s, then writes (raw little-endian f32):
    golden_spec.f32 / golden_spece.f32  24 graph frames from the initial state ([24][481][2] each)
    golden_in.f32 / golden_out.f32      the same audio through StreamEnhancer (process + flush)
"""
import sys
from pathlib import Path

import numpy as np
import soundfile as sf
from dpdfnet.audio import vorbis_window
from dpdfnet.onnx_backend import build_runtime_model
from dpdfnet.stream import StreamEnhancer

FRAMES = 24


def main():
    onnx_path, take, out = sys.argv[1], sys.argv[2], Path(sys.argv[3])
    x, sr = sf.read(take, dtype="float32", always_2d=True)
    assert sr == 48000
    x = np.ascontiguousarray(x[5 * sr:5 * sr + (FRAMES + 1) * 480, 0])
    rt = build_runtime_model(onnx_path)
    win = vorbis_window(960)
    state = rt.init_state.copy()
    spec = np.empty((FRAMES, 481, 2), np.float32)
    spece = np.empty_like(spec)
    for t in range(FRAMES):
        c = np.fft.rfft(x[t * 480:t * 480 + 960] * win, n=960)
        spec[t, :, 0] = c.real.astype(np.float32)
        spec[t, :, 1] = c.imag.astype(np.float32)
        o, state = rt.session.run([rt.out_spec_name, rt.out_state_name],
                                  {rt.in_spec_name: spec[t][None, None], rt.in_state_name: state})
        spece[t] = o[0, 0]
    enh = StreamEnhancer(model="dpdfnet2_48khz_hr", onnx_path=onnx_path)
    y = np.concatenate([enh.process(x, sample_rate=48000), enh.flush()]).astype(np.float32)
    out.mkdir(parents=True, exist_ok=True)
    spec.tofile(out / "golden_spec.f32")
    spece.tofile(out / "golden_spece.f32")
    x.tofile(out / "golden_in.f32")
    y.tofile(out / "golden_out.f32")
    print(f"{FRAMES} frames, {len(x)} samples in, {len(y)} out")


if __name__ == "__main__":
    main()
