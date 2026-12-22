# hollow_dpdf

Streaming DPDFNet-2 48 kHz HR speech enhancement in pure Rust (Ceva's model, Apache-2.0, see
NOTICE). A standalone prototype: nothing in Hollow depends on it yet.

```rust
let w = hollow_dpdf::Weights::parse(&std::fs::read("weights/dpdfnet2_48khz_hr_f16.bin")?)?;
let mut d = hollow_dpdf::Denoiser::new(hollow_dpdf::Model::new(&w)?);
d.process_frame(&input_480, &mut output_480); // 10 ms at 48 kHz, mono f32
```

Output lags input by `LATENCY_SAMPLES` (2400 = 50 ms: one hop of framing plus the model's own
four-hop look-ahead). `Denoiser::process_spec` runs one frame of the network on a spectrum, the
same contract as the ONNX graph (`spec [481][re, im]` + state); `export_state`/`import_state`
use the graph's flat 56436-float state layout.

## Weights

The f16 weight file (`weights/dpdfnet2_48khz_hr_f16.bin`, 5.2 MB, sha256
`bebc168aa3a74879f8dda6b371950d205a1a6d1e387c254d378ddf35a972a250`) is committed: it is
the shipping weight set. The f32 file stays generated, not committed. Both come from:

```
python tools/convert_weights.py <dpdfnet2_48khz_hr.onnx> weights/
```

The converter is pinned to the upstream ONNX file's sha256 (Hugging Face `Ceva-IP/DPDFNet`,
`onnx/dpdfnet2_48khz_hr.onnx`) and writes `_f32.bin` (10.3 MB) and `_f16.bin` (5.2 MB; matrices
of 1024+ values stored as f16). Needs numpy and onnx.

## Precision

- `F32`: f32 everywhere.
- `F16` (default for the f16 file): f32 math, f16-stored weights streamed by the 256-unit GRUs.
- `F16Math`: fp16 multiply-accumulate in the dual-path RNNs and 1x1 convs on aarch64 with
  FEAT_FP16 (faster on Apple M-series, slower on the A15).

## Checks

- `cargo test --release`: unit tests plus golden vectors from ONNX Runtime and
  `dpdfnet.StreamEnhancer` (`tests/data`, made by `tools/make_golden.py`).
- `tools/make_reference.py` makes long references; `examples/parity.rs` (graph level) and
  `examples/e2e.rs` (whole takes) compare against them.
- `examples/bench.rs` times `process_frame` (`--features profile` adds a per-stage split),
  `examples/kbench.rs` times the kernels, `examples/render.rs` writes aligned output.
