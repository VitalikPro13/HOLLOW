#!/usr/bin/env python3
"""Convert MediaPipe's two selfie segmentation models into hollow_blur's weight files.

Usage:
    python convert_weights.py <selfie_segmenter_landscape.tflite> <selfie_segmenter.tflite> <out_dir>

Writes <out_dir>/selfie_wide_f16.bin (256x144) and <out_dir>/selfie_square_f16.bin (256x256).

Sources (Google, Apache-2.0, see NOTICE):
    https://storage.googleapis.com/mediapipe-models/image_segmenter/selfie_segmenter_landscape/float16/latest/selfie_segmenter_landscape.tflite
    https://storage.googleapis.com/mediapipe-models/image_segmenter/selfie_segmenter/float16/latest/selfie_segmenter.tflite
Layers are picked by their order in the graph, so the script refuses any other file (sha256
pin). Needs numpy and ai-edge-litert.

File format (little endian), the one hollow_dpdf uses under another magic:
    b"HBLR", u32 version=1, u32 tensor count, 32 bytes sha256 of the source file,
    per tensor: u16 name length, name (utf-8), u8 dtype (always 1 = f16), u8 ndim, u32 dims[ndim];
    then every tensor's data, each starting on a 64-byte boundary from the file start.
The Rust loader (src/weights.rs) checks every name and shape against its own list.
"""
import hashlib
import struct
import sys
from pathlib import Path

import numpy as np
from ai_edge_litert import schema_py_generated as schema

PINS = {
    "wide": "490e9ea734313e0de10fa0cd9e3c6133e36ea4db2b7a49bde9ef019f72796b8e",
    "square": "191ac9529ae506ee0beefa6b2c945a172dab9d07d1e802a290a4e4038226658b",
}


def layers():
    """(name, kind, taps, channels in, channels out) in graph order; both models share it."""
    out = [("stem", "conv", 9, 3, 16)]

    def block(name, cin, mid, cout, taps, se):
        out.append((f"{name}.expand", "conv", 1, cin, mid))
        out.append((f"{name}.dw", "dw", taps, mid, mid))
        if se:
            out.append((f"{name}.se0", "conv", 1, mid, se))
            out.append((f"{name}.se1", "conv", 1, se, mid))
        out.append((f"{name}.project", "conv", 1, mid, cout))

    block("b1", 16, 16, 16, 9, 8)
    block("b2", 16, 72, 24, 9, 0)
    block("b3", 24, 88, 24, 9, 0)
    block("b4", 24, 96, 32, 25, 24)
    block("b5", 32, 128, 32, 25, 32)
    block("b6", 32, 128, 32, 25, 32)
    block("b7", 32, 96, 32, 25, 24)
    block("b8", 32, 96, 32, 25, 24)
    out.append(("head.conv", "conv", 1, 32, 128))
    out.append(("head.gate", "conv", 1, 32, 128))
    for name, cin, c in (("up1", 128, 24), ("up2", 24, 16), ("up3", 16, 16)):
        out.append((f"{name}.in", "conv", 1, cin, c))
        out.append((f"{name}.se0", "conv", 1, c, c))
        out.append((f"{name}.se1", "conv", 1, c, c))
        out.append((f"{name}.mix", "conv", 1, c, c))
        out.append((f"{name}.dw", "dw", 9, c, c))
    out.append(("last", "last", 4, 16, 1))
    return out


def convert(raw):
    model = schema.ModelT.InitFromObj(schema.Model.GetRootAs(raw, 0))
    graph = model.subgraphs[0]
    names = {v: k for k, v in vars(schema.BuiltinOperator).items() if isinstance(v, int)}

    def kind(op):
        code = model.operatorCodes[op.opcodeIndex]
        if code.customCode:
            return code.customCode.decode()
        return names[max(code.builtinCode, code.deprecatedBuiltinCode)]

    made_by = {int(t): op for op in graph.operators for t in op.outputs}

    def const(t):
        # Weights are stored f16 behind a DEQUANTIZE node.
        op = made_by[int(t)]
        assert kind(op) == "DEQUANTIZE"
        tensor = graph.tensors[op.inputs[0]]
        assert tensor.type == schema.TensorType.FLOAT16
        data = np.frombuffer(bytes(model.buffers[tensor.buffer].data), "<f2")
        return data.reshape(tensor.shape)

    ops = [op for op in graph.operators
           if kind(op) in ("CONV_2D", "DEPTHWISE_CONV_2D", "Convolution2DTransposeBias")]
    plan = layers()
    assert len(ops) == len(plan), f"{len(ops)} layers, expected {len(plan)}"
    tensors = []
    for op, (name, what, taps, cin, cout) in zip(ops, plan):
        w, b = const(op.inputs[1]), const(op.inputs[2])
        side = round(taps ** 0.5)
        if what == "conv":
            assert kind(op) == "CONV_2D" and w.shape == (cout, side, side, cin), (name, w.shape)
            w = w.reshape(cout, taps * cin).T  # [taps * in][out], the GEMM's layout
        elif what == "dw":
            assert kind(op) == "DEPTHWISE_CONV_2D" and w.shape == (1, side, side, cin), (name, w.shape)
            w = w.reshape(taps, cin)
        else:
            assert kind(op) == "Convolution2DTransposeBias" and w.shape == (1, 2, 2, cin), (name, w.shape)
            w = w.reshape(taps, cin).T
        assert b.shape == (cout,), (name, b.shape)
        tensors += [(f"{name}.w", w), (f"{name}.b", b)]
    return tensors


def serialize(tensors, digest):
    head = bytearray(b"HBLR" + struct.pack("<II", 1, len(tensors)) + digest)
    for name, arr in tensors:
        nb = name.encode()
        head += struct.pack("<H", len(nb)) + nb + struct.pack("<BB", 1, arr.ndim)
        head += struct.pack(f"<{arr.ndim}I", *arr.shape)
    out = bytearray(head)
    for _, arr in tensors:
        out += b"\0" * ((-len(out)) % 64)
        out += np.ascontiguousarray(arr).astype("<f2").tobytes()
    return bytes(out)


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    out_dir = Path(sys.argv[3])
    for which, src in (("wide", sys.argv[1]), ("square", sys.argv[2])):
        raw = Path(src).read_bytes()
        digest = hashlib.sha256(raw).hexdigest()
        if digest != PINS[which]:
            sys.exit(f"unexpected {which} model (sha256 {digest}); this converter is pinned to {PINS[which]}")
        tensors = convert(raw)
        blob = serialize(tensors, bytes.fromhex(digest))
        path = out_dir / f"selfie_{which}_f16.bin"
        path.write_bytes(blob)
        print(f"{path}: {len(tensors)} tensors, {sum(a.size for _, a in tensors)} values, "
              f"{len(blob)} bytes, sha256 {hashlib.sha256(blob).hexdigest()}")


if __name__ == "__main__":
    main()
