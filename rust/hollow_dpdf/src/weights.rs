//! The weight file written by `tools/convert_weights.py`: named tensors, f32 or f16.

use std::collections::HashMap;

/// Errors from [`Weights::parse`]; the file is never trusted to be well formed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WeightsError {
    Truncated,
    BadMagic,
    BadVersion(u32),
    BadDtype(String),
    Missing(String),
    Shape {
        name: String,
        want: Vec<usize>,
        got: Vec<usize>,
    },
}

impl std::fmt::Display for WeightsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Truncated => write!(f, "weight file is truncated"),
            Self::BadMagic => write!(f, "not a hollow_dpdf weight file"),
            Self::BadVersion(v) => write!(f, "unsupported weight file version {v}"),
            Self::BadDtype(n) => write!(f, "tensor {n} has an unknown dtype"),
            Self::Missing(n) => write!(f, "tensor {n} is missing"),
            Self::Shape { name, want, got } => {
                write!(f, "tensor {name} is {got:?}, expected {want:?}")
            }
        }
    }
}

impl std::error::Error for WeightsError {}

/// One stored tensor: its values widened to f32, plus the f16 bits when the file stored it as f16.
#[derive(Clone)]
pub(crate) struct Tensor {
    pub shape: Vec<usize>,
    pub data: Vec<f32>,
    pub half: Option<Vec<u16>>,
}

/// A parsed weight file.
#[derive(Clone)]
pub struct Weights {
    tensors: HashMap<String, Tensor>,
    /// SHA-256 of the ONNX file the weights came from.
    pub source_sha256: [u8; 32],
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], WeightsError> {
        let end = self.p.checked_add(n).ok_or(WeightsError::Truncated)?;
        let s = self.b.get(self.p..end).ok_or(WeightsError::Truncated)?;
        self.p = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, WeightsError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, WeightsError> {
        let s = self.take(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Result<u32, WeightsError> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
}

/// IEEE 754 binary16 to binary32, exact (subnormals, infinities and NaN included).
pub(crate) fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h as u32) & 0x8000) << 16;
    let exp = ((h >> 10) & 0x1f) as u32;
    let man = (h & 0x3ff) as u32;
    let bits = match (exp, man) {
        (0, 0) => sign,
        (0, _) => {
            // Subnormal: normalise the mantissa.
            let shift = man.leading_zeros() - 21;
            let m = (man << shift) & 0x3ff;
            sign | ((113 - shift) << 23) | (m << 13)
        }
        (0x1f, _) => sign | 0x7f80_0000 | (man << 13),
        _ => sign | ((exp + 112) << 23) | (man << 13),
    };
    f32::from_bits(bits)
}

/// binary32 to binary16, round to nearest even (for kernels that keep activations in f16).
#[allow(dead_code)]
pub(crate) fn f32_to_f16(x: f32) -> u16 {
    let b = x.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let exp = ((b >> 23) & 0xff) as i32;
    let man = b & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = man | 0x80_0000;
        let shift = (14 - e) as u32;
        let half = 1u32 << (shift - 1);
        let rest = m & ((1 << shift) - 1);
        let mut r = m >> shift;
        if rest > half || (rest == half && r & 1 == 1) {
            r += 1;
        }
        return sign | r as u16;
    }
    let mut r = ((e as u32) << 10) | (man >> 13);
    let rest = man & 0x1fff;
    if rest > 0x1000 || (rest == 0x1000 && r & 1 == 1) {
        r += 1;
    }
    sign | r as u16
}

impl Weights {
    /// Parses a weight file; every length and offset is checked, nothing panics on bad input.
    pub fn parse(bytes: &[u8]) -> Result<Self, WeightsError> {
        let mut r = Reader { b: bytes, p: 0 };
        if r.take(4)? != b"HDPF" {
            return Err(WeightsError::BadMagic);
        }
        let version = r.u32()?;
        if version != 1 {
            return Err(WeightsError::BadVersion(version));
        }
        let count = r.u32()? as usize;
        let mut source_sha256 = [0u8; 32];
        source_sha256.copy_from_slice(r.take(32)?);
        let mut heads = Vec::new();
        for _ in 0..count.min(4096) {
            let nl = r.u16()? as usize;
            let name = String::from_utf8_lossy(r.take(nl)?).into_owned();
            let dtype = r.u8()?;
            let ndim = r.u8()? as usize;
            let mut shape = Vec::with_capacity(ndim);
            for _ in 0..ndim {
                shape.push(r.u32()? as usize);
            }
            if dtype > 1 {
                return Err(WeightsError::BadDtype(name));
            }
            heads.push((name, dtype, shape));
        }
        if heads.len() != count {
            return Err(WeightsError::Truncated);
        }
        let mut tensors = HashMap::with_capacity(count);
        for (name, dtype, shape) in heads {
            r.p =
                r.p.checked_add((64 - r.p % 64) % 64)
                    .ok_or(WeightsError::Truncated)?;
            let n = shape
                .iter()
                .try_fold(1usize, |a, &d| a.checked_mul(d))
                .ok_or(WeightsError::Truncated)?;
            let t = if dtype == 1 {
                let raw = r.take(n.checked_mul(2).ok_or(WeightsError::Truncated)?)?;
                let half: Vec<u16> = raw
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                Tensor {
                    shape,
                    data: half.iter().map(|&h| f16_to_f32(h)).collect(),
                    half: Some(half),
                }
            } else {
                let raw = r.take(n.checked_mul(4).ok_or(WeightsError::Truncated)?)?;
                let data = raw
                    .chunks_exact(4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
                Tensor {
                    shape,
                    data,
                    half: None,
                }
            };
            tensors.insert(name, t);
        }
        Ok(Weights {
            tensors,
            source_sha256,
        })
    }

    /// The f32 values of `name`, which must have exactly `shape`.
    pub(crate) fn get(&self, name: &str, shape: &[usize]) -> Result<&Tensor, WeightsError> {
        let t = self
            .tensors
            .get(name)
            .ok_or_else(|| WeightsError::Missing(name.into()))?;
        if t.shape != shape {
            return Err(WeightsError::Shape {
                name: name.into(),
                want: shape.to_vec(),
                got: t.shape.clone(),
            });
        }
        Ok(t)
    }

    /// True when the big matrices were stored as f16.
    pub fn is_half(&self) -> bool {
        self.tensors.values().any(|t| t.half.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_round_trip_is_exact_for_every_finite_half() {
        for h in 0u16..=0xffff {
            let x = f16_to_f32(h);
            if x.is_nan() {
                continue;
            }
            assert_eq!(f32_to_f16(x), h, "half {h:#06x} -> {x}");
        }
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        assert_eq!(Weights::parse(b"").err(), Some(WeightsError::Truncated));
        assert_eq!(
            Weights::parse(b"NOPE0000").err(),
            Some(WeightsError::BadMagic)
        );
        let mut b = b"HDPF".to_vec();
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&u32::MAX.to_le_bytes());
        b.extend_from_slice(&[0; 32]);
        assert_eq!(Weights::parse(&b).err(), Some(WeightsError::Truncated));
    }
}
