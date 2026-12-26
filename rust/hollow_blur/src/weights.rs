//! The weight files written by `tools/convert_weights.py`: named f16 tensors.

use std::collections::HashMap;

/// Errors from [`Weights::parse`]; the file is never trusted to be well formed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WeightsError {
    Truncated,
    BadMagic,
    BadVersion(u32),
    BadDtype(String),
    /// A weight that is not a finite number.
    BadValue(String),
    Missing(String),
    Shape(String),
}

impl std::fmt::Display for WeightsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Truncated => write!(f, "weight file is truncated"),
            Self::BadMagic => write!(f, "not a hollow_blur weight file"),
            Self::BadVersion(v) => write!(f, "unsupported weight file version {v}"),
            Self::BadDtype(n) => write!(f, "tensor {n} has an unknown dtype"),
            Self::BadValue(n) => write!(f, "tensor {n} holds a value that is not finite"),
            Self::Missing(n) => write!(f, "tensor {n} is missing"),
            Self::Shape(n) => write!(f, "tensor {n} has the wrong shape"),
        }
    }
}

impl std::error::Error for WeightsError {}

/// A parsed weight file, values widened to f32.
pub(crate) struct Weights {
    tensors: HashMap<String, (Vec<usize>, Vec<f32>)>,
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
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, WeightsError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
}

/// IEEE 754 binary16 to binary32, exact (subnormals, infinities and NaN included).
fn f16_to_f32(h: u16) -> f32 {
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

impl Weights {
    /// Parses a weight file; every length and offset is checked, nothing panics on bad input.
    pub fn parse(bytes: &[u8]) -> Result<Self, WeightsError> {
        let mut r = Reader { b: bytes, p: 0 };
        if r.take(4)? != b"HBLR" {
            return Err(WeightsError::BadMagic);
        }
        let version = r.u32()?;
        if version != 1 {
            return Err(WeightsError::BadVersion(version));
        }
        let count = r.u32()? as usize;
        r.take(32)?; // SHA-256 of the source model
        let mut heads = Vec::new();
        for _ in 0..count {
            let nl = r.u16()? as usize;
            let name = String::from_utf8_lossy(r.take(nl)?).into_owned();
            if r.u8()? != 1 {
                return Err(WeightsError::BadDtype(name));
            }
            let ndim = r.u8()? as usize;
            let mut shape = Vec::with_capacity(ndim);
            for _ in 0..ndim {
                shape.push(r.u32()? as usize);
            }
            heads.push((name, shape));
        }
        let mut tensors = HashMap::with_capacity(heads.len());
        for (name, shape) in heads {
            r.p =
                r.p.checked_next_multiple_of(64)
                    .ok_or(WeightsError::Truncated)?;
            let bytes = shape
                .iter()
                .try_fold(2usize, |a, &d| a.checked_mul(d))
                .ok_or(WeightsError::Truncated)?;
            let data: Vec<f32> = r
                .take(bytes)?
                .chunks_exact(2)
                .map(|c| f16_to_f32(u16::from_le_bytes([c[0], c[1]])))
                .collect();
            if data.iter().any(|v| !v.is_finite()) {
                return Err(WeightsError::BadValue(name));
            }
            tensors.insert(name, (shape, data));
        }
        Ok(Weights { tensors })
    }

    /// Takes the values of `name`, which must have exactly `shape`.
    pub fn take(&mut self, name: &str, shape: &[usize]) -> Result<Vec<f32>, WeightsError> {
        let (got, data) = self
            .tensors
            .remove(name)
            .ok_or_else(|| WeightsError::Missing(name.into()))?;
        if got != shape {
            return Err(WeightsError::Shape(name.into()));
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves_widen_exactly() {
        for (h, v) in [
            (0x0000u16, 0.0f32),
            (0x3c00, 1.0),
            (0xc000, -2.0),
            (0x0001, 5.960_464_5e-8),
            (0x03ff, 6.097_555e-5),
            (0x0400, 6.103_515_6e-5),
            (0x3555, 0.333_251_95),
            (0x7bff, 65504.0),
            (0x7c00, f32::INFINITY),
        ] {
            assert_eq!(f16_to_f32(h), v, "{h:#06x}");
        }
        assert!(f16_to_f32(0x7e00).is_nan());
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        let whole = crate::model::WIDE_WEIGHTS;
        assert!(Weights::parse(whole).is_ok());
        let err = |b: &[u8]| Weights::parse(b).err();
        assert_eq!(err(b""), Some(WeightsError::Truncated));
        assert_eq!(err(b"NOPE0000"), Some(WeightsError::BadMagic));
        assert_eq!(
            err(&whole[..whole.len() - 1]),
            Some(WeightsError::Truncated)
        );
        let mut b = whole.to_vec();
        b[4] = 9;
        assert_eq!(err(&b), Some(WeightsError::BadVersion(9)));
        let mut b = whole.to_vec();
        b[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(err(&b).is_some());
        // The last bias as NaN: refused at load, not found out on a picture.
        let mut b = whole.to_vec();
        let n = b.len();
        b[n - 2..].copy_from_slice(&0x7e00u16.to_le_bytes());
        assert!(matches!(err(&b), Some(WeightsError::BadValue(_))));
    }
}
