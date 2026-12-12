#!/usr/bin/env python3
"""Reference outputs from ONNX Runtime and the `dpdfnet` package, for hollow_dpdf's parity checks.

Usage:
    python make_reference.py graph <onnx> <out_dir> <name> <take.wav> [<take.wav> ...]
        Concatenates the takes (channel 0), frames them exactly like dpdfnet.StreamEnhancer
        (960-sample Vorbis window, hop 480, f32 rfft) and runs the T=1 graph frame by frame:
        <name>_spec.f32 (frames x 481 x 2), <name>_spece.f32 (same shape), <name>_states.f32
        (state_out after every 1000th frame and after the last one, 56436 floats each).
    python make_reference.py e2e <onnx> <out_dir> <take.wav> [...]
        Runs dpdfnet.StreamEnhancer over each take (channel 0, 48 kHz): <stem>_in.f32 and
        <stem>_out.f32 (process() of the whole take, then flush()).
Raw little-endian f32 files; needs numpy, soundfile, onnxruntime and the dpdfnet package.
"""
import sys
from pathlib import Path

import numpy as np
import soundfile as sf


def load_mono(path):
    x, sr = sf.read(path, dtype="float32", always_2d=True)
    assert sr == 48000, f"{path}: {sr} Hz"
    return np.ascontiguousarray(x[:, 0])


def graph(onnx_path, out_dir, name, takes):
    from dpdfnet.audio import vorbis_window
    from dpdfnet.onnx_backend import build_runtime_model

    rt = build_runtime_model(onnx_path)
    x = np.concatenate([load_mono(t) for t in takes])
    win = vorbis_window(960)
    frames = (len(x) - 960) // 480 + 1
    spec = np.empty((frames, 481, 2), np.float32)
    spece = np.empty_like(spec)
    state = rt.init_state.copy()
    snaps = []
    for t in range(frames):
        c = np.fft.rfft(x[t * 480:t * 480 + 960] * win, n=960)
        spec[t, :, 0] = c.real.astype(np.float32)
        spec[t, :, 1] = c.imag.astype(np.float32)
        out, state = rt.session.run(
            [rt.out_spec_name, rt.out_state_name],
            {rt.in_spec_name: spec[t][None, None], rt.in_state_name: state},
        )
        spece[t] = out[0, 0]
        if (t + 1) % 1000 == 0 or t == frames - 1:
            snaps.append(state.copy())
    out_dir.mkdir(parents=True, exist_ok=True)
    spec.tofile(out_dir / f"{name}_spec.f32")
    spece.tofile(out_dir / f"{name}_spece.f32")
    np.stack(snaps).astype(np.float32).tofile(out_dir / f"{name}_states.f32")
    print(f"{name}: {frames} frames, {len(snaps)} state snapshots")


def e2e(onnx_path, out_dir, takes):
    from dpdfnet.stream import StreamEnhancer

    out_dir.mkdir(parents=True, exist_ok=True)
    for t in takes:
        x = load_mono(t)
        enh = StreamEnhancer(model="dpdfnet2_48khz_hr", onnx_path=onnx_path)
        y = np.concatenate([enh.process(x, sample_rate=48000), enh.flush()]).astype(np.float32)
        stem = Path(t).stem
        x.tofile(out_dir / f"{stem}_in.f32")
        y.tofile(out_dir / f"{stem}_out.f32")
        print(f"{stem}: in {len(x)} out {len(y)}")


if __name__ == "__main__":
    mode, onnx_path, out_dir = sys.argv[1], sys.argv[2], Path(sys.argv[3])
    if mode == "graph":
        graph(onnx_path, out_dir, sys.argv[4], sys.argv[5:])
    else:
        e2e(onnx_path, out_dir, sys.argv[4:])
