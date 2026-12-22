#!/usr/bin/env python3
"""Convert Ceva's DPDFNet-2 48 kHz HR streaming ONNX graph into hollow_dpdf's weight file.

Usage:
    python convert_weights.py <dpdfnet2_48khz_hr.onnx> <out_dir>

Writes <out_dir>/dpdfnet2_48khz_hr_f32.bin and <out_dir>/dpdfnet2_48khz_hr_f16.bin.

The ONNX file is the upstream T=1 streaming export (Hugging Face Ceva-IP/DPDFNet,
onnx/dpdfnet2_48khz_hr.onnx, Apache-2.0). Tensors are picked by node index, so the
script refuses any other file (sha256 pin). Needs numpy and onnx.

File format (little endian):
    b"HDPF", u32 version=1, u32 tensor count, 32 bytes sha256 of the source ONNX,
    per tensor: u16 name length, name (utf-8), u8 dtype (0 f32, 1 f16), u8 ndim, u32 dims[ndim];
    then every tensor's data, each starting on a 64-byte boundary from the file start.
The Rust loader (src/weights.rs) checks every name and shape against its own list.
"""
import hashlib
import struct
import sys
from pathlib import Path

import numpy as np
import onnx
from onnx import numpy_helper

ONNX_SHA256 = "7f0575a5cec0ba4ffd8f8bd657e06d007e4ccdd955d76faab922b9d3291dc14b"
# Tensors this small stay f32 in the f16 file: biases, norms, depthwise taps.
F16_MIN_ELEMS = 1024


def main():
    src, out_dir = Path(sys.argv[1]), Path(sys.argv[2])
    raw = src.read_bytes()
    digest = hashlib.sha256(raw).hexdigest()
    if digest != ONNX_SHA256:
        sys.exit(f"unexpected ONNX file (sha256 {digest}); this converter is pinned to {ONNX_SHA256}")
    model = onnx.load_from_string(raw)
    g = model.graph
    inits = {t.name: numpy_helper.to_array(t).astype(np.float32) for t in g.initializer
             if t.data_type == onnx.TensorProto.FLOAT}
    nodes = list(g.node)
    meta = {p.key: p.value for p in model.metadata_props}

    def winputs(idx, op):
        n = nodes[idx]
        if n.op_type != op:
            sys.exit(f"node {idx} is {n.op_type}, expected {op}")
        return [inits[x] for x in n.input if x in inits]

    def w(idx, op, pos=0):
        return winputs(idx, op)[pos]

    tensors = []

    def put(name, arr):
        tensors.append((name, np.ascontiguousarray(arr, dtype=np.float32)))

    put("erb_norm_init", np.array([float(x) for x in meta["erb_norm_init"].split(",")]))
    put("spec_norm_init", np.array([float(x) for x in meta["spec_norm_init"].split(",")]))

    # Encoder ERB path; activations are channels-last [F][64], so 1x1 weights go [in][out].
    put("erb_conv0.w", w(46, "Conv").reshape(64, 9).T)
    put("erb_conv0.b", w(46, "Conv", 1))
    for name, dw, pw in (("erb_conv1", 48, 49), ("erb_conv2", 51, 52), ("erb_conv3", 54, 55)):
        put(f"{name}.dw", w(dw, "Conv").reshape(64, 3).T)
        put(f"{name}.pw", w(pw, "Conv").reshape(64, 64).T)
        put(f"{name}.pwb", w(pw, "Conv", 1))

    def onnx_gru_dir(idx, d):
        wgt, rec, bias, h0 = winputs(idx, "GRU")
        assert not h0.any(), "intra GRU must start from zeros"
        # ONNX gate order z, r, h -> PyTorch order r, z, n.
        def reorder(m):
            return np.concatenate([m[64:128], m[0:64], m[128:192]], axis=0)
        return (reorder(wgt[d]).T, reorder(rec[d]).T,
                reorder(bias[d, :192]), reorder(bias[d, 192:]))

    def dprnn(prefix, gru, mm, add, ln1, gih, ghh, fc, ln2):
        for d, dn in ((0, "fwd"), (1, "bwd")):
            wih, whh, bih, bhh = onnx_gru_dir(gru, d)
            put(f"{prefix}.intra.{dn}.wih", wih)
            put(f"{prefix}.intra.{dn}.whh", whh)
            put(f"{prefix}.intra.{dn}.bih", bih)
            put(f"{prefix}.intra.{dn}.bhh", bhh)
        put(f"{prefix}.fc_intra.w", w(mm, "MatMul"))
        put(f"{prefix}.fc_intra.b", w(add, "Add"))
        put(f"{prefix}.ln_intra.g", w(ln1, "LayerNormalization", 0))
        put(f"{prefix}.ln_intra.b", w(ln1, "LayerNormalization", 1))
        put(f"{prefix}.inter.wih", w(gih, "Gemm").T)
        put(f"{prefix}.inter.bih", w(gih, "Gemm", 1))
        put(f"{prefix}.inter.whh", w(ghh, "Gemm").T)
        put(f"{prefix}.inter.bhh", w(ghh, "Gemm", 1))
        put(f"{prefix}.fc_inter.w", w(fc, "Gemm").T)
        put(f"{prefix}.fc_inter.b", w(fc, "Gemm", 1))
        put(f"{prefix}.ln_inter.g", w(ln2, "LayerNormalization", 0))
        put(f"{prefix}.ln_inter.b", w(ln2, "LayerNormalization", 1))

    dprnn("dprnn_erb.0", 60, 64, 65, 66, 74, 76, 89, 90)
    dprnn("dprnn_erb.1", 97, 101, 102, 103, 111, 113, 126, 127)

    # Encoder DF path: grouped first conv (real, imag), each 1 -> 32 channels.
    put("df_conv0.w", np.stack([w(141, "Conv").reshape(32, 9).T, w(142, "Conv").reshape(32, 9).T]))
    put("df_conv0.pw", w(144, "Conv").reshape(64, 64).T)
    put("df_conv0.pwb", w(144, "Conv", 1))
    put("df_conv1.dw", w(146, "Conv").reshape(64, 3).T)
    put("df_conv1.pw", w(147, "Conv").reshape(64, 64).T)
    put("df_conv1.pwb", w(147, "Conv", 1))
    dprnn("dprnn_df.0", 152, 156, 157, 158, 166, 168, 181, 182)
    dprnn("dprnn_df.1", 189, 193, 194, 195, 203, 205, 218, 219)

    # Grouped linears keep the ONNX layout [groups][in][out].
    put("df_fc_emb.w", w(227, "MatMul"))
    put("df_fc_emb.b", w(230, "Add"))
    put("erb_fc_emb.w", w(236, "MatMul"))
    put("erb_fc_emb.b", w(239, "Add"))

    def gru_cell(prefix, gih, ghh):
        put(f"{prefix}.wih", w(gih, "Gemm").T)
        put(f"{prefix}.bih", w(gih, "Gemm", 1))
        put(f"{prefix}.whh", w(ghh, "Gemm").T)
        put(f"{prefix}.bhh", w(ghh, "Gemm", 1))

    put("enc_gru.lin_in.w", w(244, "MatMul"))
    put("enc_gru.lin_in.b", w(247, "Add"))
    gru_cell("enc_gru.gru0", 251, 253)
    put("enc_gru.lin_out.w", w(268, "MatMul"))
    put("enc_gru.lin_out.b", w(271, "Add"))

    # ERB decoder.
    put("erbdec_gru.lin_in.w", w(275, "MatMul"))
    put("erbdec_gru.lin_in.b", w(278, "Add"))
    gru_cell("erbdec_gru.gru0", 282, 284)
    gru_cell("erbdec_gru.gru1", 299, 301)
    put("erbdec_gru.lin_out.w", w(316, "MatMul"))
    put("erbdec_gru.lin_out.b", w(319, "Add"))
    put("erbdec_fc_emb.w", w(323, "MatMul"))
    put("erbdec_fc_emb.b", w(326, "Add"))

    def pathway(name, idx):
        put(f"{name}.s", w(idx, "Conv").reshape(64))
        put(f"{name}.b", w(idx, "Conv", 1))

    def subpixel(name, convs, pw):
        put(f"{name}.dw", np.stack([w(i, "Conv").reshape(64, 3).T for i in convs]))
        put(f"{name}.pw", w(pw, "Conv").reshape(64, 64).T)
        put(f"{name}.pwb", w(pw, "Conv", 1))

    pathway("conv3p", 330)
    subpixel("convt3", (333, 334), 339)
    pathway("conv2p", 341)
    subpixel("convt2", (344, 345), 350)
    pathway("conv1p", 352)
    subpixel("convt1", (355, 356, 357), 362)
    pathway("conv0p", 364)
    put("conv0_out.w", w(367, "Conv").reshape(64, 3).T)
    put("conv0_out.b", w(367, "Conv", 1))

    # DF decoder.
    put("dfdec_gru.lin_in.w", w(372, "MatMul"))
    put("dfdec_gru.lin_in.b", w(375, "Add"))
    gru_cell("dfdec_gru.gru0", 379, 381)
    gru_cell("dfdec_gru.gru1", 396, 398)
    put("df_skip.w", w(411, "MatMul"))
    put("df_skip.b", w(414, "Add"))
    # Pathway conv over 5 frames, two groups of 32 channels -> 5 outputs each: [group][tap][in][out].
    put("df_convp.w", np.stack([w(i, "Conv")[:, :, :, 0].transpose(2, 1, 0) for i in (426, 427)]))
    put("df_convp.pw", w(429, "Conv").reshape(10, 10).T)
    put("df_convp.pwb", w(429, "Conv", 1))
    put("df_out.w", w(434, "MatMul"))
    put("df_out.b", w(437, "Add"))

    total = sum(a.size for _, a in tensors)
    out_dir.mkdir(parents=True, exist_ok=True)
    for kind in ("f32", "f16"):
        path = out_dir / f"dpdfnet2_48khz_hr_{kind}.bin"
        path.write_bytes(serialize(tensors, kind == "f16", bytes.fromhex(digest)))
        print(f"{path}: {len(tensors)} tensors, {total} values, {path.stat().st_size} bytes")


def serialize(tensors, half, digest):
    head = bytearray(b"HDPF" + struct.pack("<II", 1, len(tensors)) + digest)
    blobs = []
    for name, arr in tensors:
        use16 = half and arr.size >= F16_MIN_ELEMS
        data = arr.astype(np.float16) if use16 else arr
        nb = name.encode()
        head += struct.pack("<H", len(nb)) + nb + struct.pack("<BB", 1 if use16 else 0, arr.ndim)
        head += struct.pack(f"<{arr.ndim}I", *arr.shape)
        blobs.append(data.astype("<f2" if use16 else "<f4").tobytes())
    out = bytearray(head)
    for b in blobs:
        out += b"\0" * ((-len(out)) % 64)
        out += b
    return bytes(out)


if __name__ == "__main__":
    main()
