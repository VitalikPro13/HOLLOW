# hollow_blur

The camera's background blur (issue 31): finds the person with Google's MediaPipe selfie
segmentation (Apache-2.0, see NOTICE), blurs the rest, mixes the picture. Everything runs on
the device, on the camera's own thread, before the picture reaches an encoder. Hand-written
Rust without dependencies: NEON on aarch64, AVX2+FMA chosen at run time on x86_64, plain Rust
elsewhere. `hollow_core/src/blur_ffi.rs` is its C ABI.

```rust
let mut blur = hollow_blur::Blur::new()?;             // loads both models, a few ms
let (w, h) = blur.output_size(picture.width, picture.height); // smaller while the device is slow
match blur.process(&picture, &mut output) {           // I420 or NV12 in, I420 out
    Answer::Send(_) => send(output),
    Answer::Nothing(_) => {}                          // nothing at all, never the input
}
```

## The promise

With the filter on, no picture comes out that has not been through it. `process` answers
"send" or "nothing", and what goes wrong with the mask blurs the WHOLE picture: a value that is
not a number, the same answer everywhere, a device too slow for the model. It does not promise
that nothing of the room is ever visible: the model makes mistakes, a rim of about 8 points
(at 1080 lines) around the person stays, and other people near the camera count as people.

## Per picture

1. Shrink to the model's input (256x144, or 256x256 for a picture held upright), turned
   upright. In a dim room the model's copy is cleared of haze and brightened (`mask::Brighten`).
2. The model (`model.rs`), then small islands go, a guided filter pulls the edge onto the
   outline, and the mask is smoothed over time, never above the fresh one (`mask.rs`).
3. The room: a copy 480 points long (240 when the device is slow) in which nothing that may be
   person gives colour, three box passes, sigma 4 % of the height (`room.rs`); 8 % when
   everything is blurred.
4. Mix at full size, in I420.

Too slow (more than 40 % of the time between pictures, over 2 s) gives something up, one level
at a time (`levels.rs`): first a smaller picture and a coarser room, then everything blurred.

Every picture is mixed with the mask made from that same picture, or with none. A level that made
a mask only for every second picture was built and removed: whoever moved left a sharp strip of
the room behind. Counting every point whose brightness had changed as background did not mend it.
A room as bright as the person's shirt still showed, and every second picture lost 12 to 25 % of
the person instead of 1 to 2 %, which blinks. `tests/leak.rs` holds the levels that show a person
to one measure: the same speeds, a turning camera, a slow one, the same rim.

A device too slow for the second level therefore blurs everything, and the app is told why
(`Trouble::TooSlow`). That is more than 13 ms a picture at 30 pictures a second.

## Weights

`weights/selfie_{wide,square}_f16.bin` (216 KB each) come from

```
python tools/convert_weights.py <selfie_segmenter_landscape.tflite> <selfie_segmenter.tflite> weights/
```

The converter is pinned to the SHA-256 of both sources and says where they are. The files keep
Google's own f16 values, only laid out anew.

## Checks

- `cargo test`: the masks against TFLite's, the picture against the approved look
  (`tests/golden.rs`, files made by `tools/make_golden.py`, whose `reference.py` IS the approved
  method), the leak tests (`tests/leak.rs`), sizes and strides, no allocation per picture, the
  C ABI. The pictures are drawn; no photo is in the repository.
- `cargo run --release --example bench` times every size and level (`-- 300 plain` for the
  portable kernels); `--example still` filters raw I420 files for looking at.
