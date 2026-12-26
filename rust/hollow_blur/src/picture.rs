//! The pictures that cross the crate's edge, and the checks they pass before a byte is read.

/// How the colour planes lie in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Three planes.
    I420,
    /// `u` holds both colours in turns (U first), `v` is empty.
    Nv12,
}

/// A camera picture, as the platform hands it over.
#[derive(Clone, Copy)]
pub struct Picture<'a> {
    pub format: Format,
    pub width: usize,
    pub height: usize,
    /// Degrees clockwise the picture must be turned to stand upright: 0, 90, 180 or 270.
    pub rotation: u32,
    /// Luma uses 0..255 instead of 16..235.
    pub full_range: bool,
    pub y: &'a [u8],
    pub u: &'a [u8],
    pub v: &'a [u8],
    pub stride_y: usize,
    pub stride_u: usize,
    pub stride_v: usize,
}

/// Where the filtered picture goes: I420, turned and ranged like the input.
pub struct PictureMut<'a> {
    pub width: usize,
    pub height: usize,
    pub y: &'a mut [u8],
    pub u: &'a mut [u8],
    pub v: &'a mut [u8],
    pub stride_y: usize,
    pub stride_u: usize,
    pub stride_v: usize,
}

/// Why no picture may be sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Zero, tiny or absurd size, or a rotation that is not a quarter turn.
    Size,
    /// A plane is shorter than its size and stride say.
    Short,
    /// The output is not the size [`crate::Blur::output_size`] asked for.
    OutputSize,
}

pub const MIN_SIDE: usize = 16;
/// Also keeps the shrink's u16 column sums in range.
pub const MAX_SIDE: usize = 4096;

pub fn chroma(n: usize) -> usize {
    n.div_ceil(2)
}

fn fits(len: usize, stride: usize, row: usize, rows: usize) -> bool {
    stride >= row
        && stride
            .checked_mul(rows - 1)
            .and_then(|n| n.checked_add(row))
            .is_some_and(|n| n <= len)
}

impl Picture<'_> {
    pub(crate) fn check(&self) -> Result<(), Why> {
        let side = MIN_SIDE..=MAX_SIDE;
        if !side.contains(&self.width)
            || !side.contains(&self.height)
            || !matches!(self.rotation, 0 | 90 | 180 | 270)
        {
            return Err(Why::Size);
        }
        let (cw, ch) = (chroma(self.width), chroma(self.height));
        let colours = match self.format {
            Format::I420 => {
                fits(self.u.len(), self.stride_u, cw, ch)
                    && fits(self.v.len(), self.stride_v, cw, ch)
            }
            Format::Nv12 => fits(self.u.len(), self.stride_u, 2 * cw, ch),
        };
        if colours && fits(self.y.len(), self.stride_y, self.width, self.height) {
            Ok(())
        } else {
            Err(Why::Short)
        }
    }
}

impl PictureMut<'_> {
    pub(crate) fn check(&self, want: (usize, usize)) -> Result<(), Why> {
        if (self.width, self.height) != want {
            return Err(Why::OutputSize);
        }
        let (cw, ch) = (chroma(self.width), chroma(self.height));
        if fits(self.y.len(), self.stride_y, self.width, self.height)
            && fits(self.u.len(), self.stride_u, cw, ch)
            && fits(self.v.len(), self.stride_v, cw, ch)
        {
            Ok(())
        } else {
            Err(Why::Short)
        }
    }
}

/// One plane to read.
#[derive(Clone, Copy)]
pub(crate) struct Plane<'a> {
    pub data: &'a [u8],
    pub stride: usize,
    pub width: usize,
}

impl<'a> Plane<'a> {
    pub fn row(&self, y: usize) -> &'a [u8] {
        &self.data[y * self.stride..][..self.width]
    }
}
