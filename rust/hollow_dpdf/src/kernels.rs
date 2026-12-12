//! Dense math kernels. Activations are row-major `[rows][channels]` (channels-last).

/// `out[m][n] = bias[n] + sum_k a[m][k] * w[k][n]`, optionally ReLU'd.
pub fn gemm(a: &[f32], m: usize, k: usize, w: &[f32], n: usize, bias: Option<&[f32]>, out: &mut [f32], relu: bool) {
    debug_assert!(a.len() >= m * k && w.len() >= k * n && out.len() >= m * n);
    for i in 0..m {
        let o = &mut out[i * n..(i + 1) * n];
        match bias {
            Some(b) => o.copy_from_slice(&b[..n]),
            None => o.fill(0.0),
        }
        let row = &a[i * k..(i + 1) * k];
        for (kk, &av) in row.iter().enumerate() {
            let wr = &w[kk * n..(kk + 1) * n];
            for (ov, &wv) in o.iter_mut().zip(wr) {
                *ov += av * wv;
            }
        }
        if relu {
            for v in o.iter_mut() {
                *v = v.max(0.0);
            }
        }
    }
}

/// Grouped linear layer: `out[g*O + o] = b[g*O + o] + sum_i x[g*I + i] * w[g][i][o]`.
pub fn grouped_linear(x: &[f32], w: &[f32], b: &[f32], groups: usize, inp: usize, outp: usize, out: &mut [f32], relu: bool) {
    for g in 0..groups {
        gemm(&x[g * inp..(g + 1) * inp], 1, inp, &w[g * inp * outp..(g + 1) * inp * outp], outp, Some(&b[g * outp..(g + 1) * outp]), &mut out[g * outp..(g + 1) * outp], relu);
    }
}

/// Depthwise 3-tap conv along rows, zero padding 1: `out[f][c] = sum_k taps[k][c] * x[f*stride + k - 1][c]`.
pub fn dw_conv3(x: &[f32], rows: usize, ch: usize, taps: &[f32], stride: usize, out: &mut [f32]) {
    let out_rows = (rows + 2 - 3) / stride + 1;
    for f in 0..out_rows {
        let o = &mut out[f * ch..(f + 1) * ch];
        o.fill(0.0);
        for k in 0..3 {
            let src = (f * stride + k) as isize - 1;
            if src < 0 || src as usize >= rows {
                continue;
            }
            let xr = &x[src as usize * ch..(src as usize + 1) * ch];
            let t = &taps[k * ch..(k + 1) * ch];
            for c in 0..ch {
                o[c] += t[c] * xr[c];
            }
        }
    }
}

pub fn layer_norm(x: &mut [f32], g: &[f32], b: &[f32]) {
    let n = x.len() as f32;
    let mean = x.iter().sum::<f32>() / n;
    let var = x.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / n;
    let inv = 1.0 / (var + 1e-5).sqrt();
    for ((v, &gg), &bb) in x.iter_mut().zip(g).zip(b) {
        *v = (*v - mean) * inv * gg + bb;
    }
}

#[inline(always)]
pub fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

/// GRU gates for one step; `gi` = x W_ih + b_ih and `gh` = h W_hh + b_hh, both `[r | z | n]`.
/// `h` is updated in place: h' = (h - n) * z + n.
pub fn gru_gates(gi: &[f32], gh: &[f32], h: &mut [f32]) {
    let hs = h.len();
    for j in 0..hs {
        let r = sigmoid(gh[j] + gi[j]);
        let z = sigmoid(gh[hs + j] + gi[hs + j]);
        let n = (gi[2 * hs + j] + gh[2 * hs + j] * r).tanh();
        h[j] = (h[j] - n) * z + n;
    }
}
