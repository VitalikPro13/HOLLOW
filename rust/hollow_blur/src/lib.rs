//! Camera background blur: finds the person, blurs the rest, mixes the picture.
//!
//! The promise is that a picture this crate hands out has always been through the filter. So
//! [`Blur::process`] answers "send the output" or "send nothing", never "use the input", and
//! whatever goes wrong with the mask blurs MORE: the whole picture.

mod kernels;
mod levels;
mod mask;
mod model;
mod picture;
mod room;
mod scale;
mod weights;

pub use kernels::{is_fast, set_plain, simd_name};
pub use levels::{Level, Levels};
pub use model::{Finder, Model, Models, Shape};
pub use picture::{Format, Picture, PictureMut, Why};
pub use weights::WeightsError;

use kernels::look;
use kernels::{blend, blend_bytes, mix_row, plain_row};
use picture::{chroma, Plane};
use room::Room;
use scale::{Axis, Rows, Shrink};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the caller may do with the output.
#[must_use = "a picture may be sent only on Answer::Send"]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The output is filtered and may be sent.
    Send(Shown),
    /// Send nothing: neither the output nor, ever, the input.
    Nothing(Why),
}

/// What a sent picture shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// The person sharp, the room blurred.
    Person,
    /// Everything blurred.
    Whole,
}

/// Why everything is blurred for longer than a moment; the person should be told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Trouble {
    None = 0,
    /// The device cannot keep up ([`Level::Whole`]).
    TooSlow = 1,
    /// The model gave no usable mask 30 pictures in a row.
    NoMask = 2,
}

/// Numbers for the app and for measuring; times in milliseconds, averages over about 30 pictures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    pub level: Level,
    pub trouble: Trouble,
    /// The camera should come down to 30 pictures a second.
    pub wants_30: bool,
    pub out_width: u32,
    pub out_height: u32,
    pub ms_avg: f32,
    /// 95 of the last 100 pictures took at most this.
    pub ms_p95: f32,
    /// [`STAGES`] in order.
    pub ms_stage: [f32; 5],
    pub sent: u64,
    /// Of `sent`, those blurred whole.
    pub whole: u64,
    pub refused: u64,
}

pub const STAGES: [&str; 5] = ["shrink", "model", "mask", "room", "mix"];

/// The side of a [`Blur`] every thread may use.
pub struct Control {
    reset: AtomicBool,
    /// Tests and the bench: stay on this level (0 = no).
    pin: AtomicU8,
    level: AtomicU8,
    trouble: AtomicU32,
    wants_30: AtomicBool,
    out: AtomicU64,
    ms: [AtomicU32; 7],
    sent: AtomicU64,
    whole: AtomicU64,
    refused: AtomicU64,
}

impl Control {
    fn new(level: Level) -> Self {
        Control {
            reset: AtomicBool::new(false),
            pin: AtomicU8::new(0),
            level: AtomicU8::new(level as u8),
            trouble: AtomicU32::new(0),
            wants_30: AtomicBool::new(false),
            out: AtomicU64::new(0),
            ms: Default::default(),
            sent: AtomicU64::new(0),
            whole: AtomicU64::new(0),
            refused: AtomicU64::new(0),
        }
    }

    /// Another lens, a camera back from a pause, blur switched on: the next picture gets a
    /// mask of its own and nothing of the masks before it.
    pub fn request_reset(&self) {
        self.reset.store(true, Relaxed);
    }

    #[doc(hidden)]
    pub fn pin_level(&self, level: Option<Level>) {
        self.pin.store(level.map_or(0, |l| l as u8), Relaxed);
    }

    fn level(&self) -> Level {
        // An unreadable level is the most careful one.
        let pin = Level::from_u8(self.pin.load(Relaxed));
        pin.unwrap_or_else(|| Level::from_u8(self.level.load(Relaxed)).unwrap_or(Level::Whole))
    }

    /// The size the next output must have for a `width` x `height` camera picture.
    pub fn output_size(&self, width: usize, height: usize) -> (usize, usize) {
        match smaller(width, height) {
            Some(s) if self.level() >= Level::Smaller => s,
            _ => (width, height),
        }
    }

    pub fn stats(&self) -> Stats {
        let ms = |i: usize| f32::from_bits(self.ms[i].load(Relaxed));
        let out = self.out.load(Relaxed);
        Stats {
            level: self.level(),
            trouble: match self.trouble.load(Relaxed) {
                0 => Trouble::None,
                1 => Trouble::TooSlow,
                _ => Trouble::NoMask,
            },
            wants_30: self.wants_30.load(Relaxed),
            out_width: (out >> 32) as u32,
            out_height: out as u32,
            ms_avg: ms(0),
            ms_p95: ms(1),
            ms_stage: [ms(2), ms(3), ms(4), ms(5), ms(6)],
            sent: self.sent.load(Relaxed),
            whole: self.whole.load(Relaxed),
            refused: self.refused.load(Relaxed),
        }
    }
}

/// One size down: the biggest of 1080, 720 and 480 lines under the picture's own.
fn smaller(width: usize, height: usize) -> Option<(usize, usize)> {
    let (short, long) = (width.min(height), width.max(height));
    let lines = [1080, 720, 480].into_iter().find(|&l| l < short)?;
    let long = (long * lines + short) / (2 * short) * 2;
    Some(if width < height {
        (lines, long)
    } else {
        (long, lines)
    })
}

/// A camera that stood still this long starts over, whether or not anybody said so.
const STALE: Duration = Duration::from_millis(500);
/// Pictures in a row without a usable mask before the person is told.
const TELL_AFTER: u32 = 30;

/// The filter of one camera. One thread at a time calls [`Blur::process`].
pub struct Blur {
    ctl: Arc<Control>,
    finder: Box<dyn Finder>,
    brighten: mask::Brighten,
    levels: Levels,
    plan: Option<Plan>,
    last: Option<Instant>,
    born: Instant,
    no_mask: u32,
    times: Times,
}

impl Blur {
    /// Loads both models (a few milliseconds; not on the camera thread).
    pub fn new() -> Result<Self, WeightsError> {
        Ok(Self::with_finder(Box::new(Models::load()?)))
    }

    /// A filter with something else finding the person: how the tests break it.
    #[doc(hidden)]
    pub fn with_finder(finder: Box<dyn Finder>) -> Self {
        let start = if is_fast() {
            Level::Full
        } else {
            Level::Smaller
        };
        Blur {
            ctl: Arc::new(Control::new(start)),
            finder,
            brighten: mask::Brighten::new(),
            levels: Levels::new(start),
            plan: None,
            last: None,
            born: Instant::now(),
            no_mask: 0,
            times: Times::new(),
        }
    }

    pub fn control(&self) -> Arc<Control> {
        self.ctl.clone()
    }

    /// See [`Control::output_size`].
    pub fn output_size(&self, width: usize, height: usize) -> (usize, usize) {
        self.ctl.output_size(width, height)
    }

    /// Filters `input` into `output`. Allocates only when the picture's shape changes.
    pub fn process(&mut self, input: &Picture, output: &mut PictureMut) -> Answer {
        let start = Instant::now();
        let size = self.output_size(input.width, input.height);
        if let Err(why) = input.check().and_then(|()| output.check(size)) {
            self.ctl.refused.fetch_add(1, Relaxed);
            return Answer::Nothing(why);
        }
        let paused = self.last.is_none_or(|t| start - t > STALE);
        if self.ctl.reset.swap(false, Relaxed) || paused {
            self.levels.restart();
            if let Some(p) = &mut self.plan {
                p.masks.kept = false;
            }
        }
        let level = self.ctl.level();
        let key = Key::of(input, size, level);
        if self.plan.as_ref().is_none_or(|p| p.key != key) {
            self.plan = Some(Plan::new(key));
        }
        let plan = self.plan.as_mut().expect("made just above");

        let mut clock = Clock::new(start);
        let shown = plan.run(
            input,
            output,
            level,
            &mut *self.finder,
            &mut self.brighten,
            &mut clock,
        );

        let done = Instant::now();
        self.last = Some(done);
        let spent = (done - start).as_secs_f64();
        self.levels.picture((done - self.born).as_secs_f64(), spent);
        self.no_mask = match shown {
            Shown::Whole if level != Level::Whole => self.no_mask.saturating_add(1),
            _ => 0,
        };
        self.publish(shown, size, spent, &clock);
        Answer::Send(shown)
    }

    fn publish(&mut self, shown: Shown, size: (usize, usize), spent: f64, clock: &Clock) {
        let c = &self.ctl;
        c.level.store(self.levels.level() as u8, Relaxed);
        c.wants_30.store(self.levels.wants_30(), Relaxed);
        let trouble = if self.no_mask >= TELL_AFTER {
            Trouble::NoMask
        } else if c.level() == Level::Whole {
            Trouble::TooSlow
        } else {
            Trouble::None
        };
        c.trouble.store(trouble as u32, Relaxed);
        c.out.store((size.0 as u64) << 32 | size.1 as u64, Relaxed);
        c.sent.fetch_add(1, Relaxed);
        if shown == Shown::Whole {
            c.whole.fetch_add(1, Relaxed);
        }
        self.times.add(spent as f32 * 1e3, &clock.ms);
        let t = &self.times;
        for (slot, v) in c.ms.iter().zip([t.avg, t.p95].iter().chain(&t.stage)) {
            slot.store(v.to_bits(), Relaxed);
        }
    }
}

/// Splits one picture's time over the stages.
struct Clock {
    last: Instant,
    ms: [f32; 5],
}

impl Clock {
    fn new(start: Instant) -> Self {
        Clock {
            last: start,
            ms: [0.0; 5],
        }
    }

    fn lap(&mut self, stage: usize) {
        let now = Instant::now();
        self.ms[stage] += (now - self.last).as_secs_f32() * 1e3;
        self.last = now;
    }
}

const HISTORY: usize = 100;

struct Times {
    avg: f32,
    p95: f32,
    stage: [f32; 5],
    ring: [f32; HISTORY],
    n: usize,
}

impl Times {
    fn new() -> Self {
        Times {
            avg: 0.0,
            p95: 0.0,
            stage: [0.0; 5],
            ring: [0.0; HISTORY],
            n: 0,
        }
    }

    fn add(&mut self, ms: f32, stage: &[f32; 5]) {
        self.ring[self.n % HISTORY] = ms;
        self.n += 1;
        let share = 1.0 / self.n.min(30) as f32;
        self.avg += (ms - self.avg) * share;
        for (a, v) in self.stage.iter_mut().zip(stage) {
            *a += (v - *a) * share;
        }
        // Sorting is cheap, but not every picture needs it.
        if self.n < 10 || self.n.is_multiple_of(10) {
            let n = self.n.min(HISTORY);
            let mut s = self.ring;
            s[..n].sort_unstable_by(f32::total_cmp);
            self.p95 = s[(n * 95).div_ceil(100) - 1];
        }
    }
}

/// Everything a [`Plan`] depends on.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    size: (usize, usize),
    out: (usize, usize),
    rotation: u32,
    format: Format,
    /// From [`Level::Smaller`] on: the room is blurred from a coarser copy.
    coarse: bool,
}

impl Key {
    fn of(p: &Picture, out: (usize, usize), level: Level) -> Key {
        Key {
            coarse: level >= Level::Smaller,
            size: (p.width, p.height),
            out,
            rotation: p.rotation,
            format: p.format,
        }
    }
}

/// Planes of our own: the camera's picture made smaller, or its colours taken apart.
struct Own {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

/// Sizes, tables and memory for one shape of camera picture.
struct Plan {
    key: Key,
    split: Option<Own>,
    small: Option<(Own, Reduce)>,
    masks: Masks,
    room: Room,
    mix: Mix,
}

/// From the picture to the person.
struct Masks {
    shape: Shape,
    rotation: u32,
    /// The mask's width as the camera holds the picture.
    width: usize,
    shrink_luma: Shrink,
    shrink_chroma: Shrink,
    /// The model's picture as the camera holds it: Y, U and V in turns.
    raw: Vec<f32>,
    rgb: Vec<f32>,
    answer: Vec<f32>,
    /// The answer turned back, islands removed; and the brightness that guides its edge.
    clean: Vec<f32>,
    light: Vec<f32>,
    fresh: Vec<f32>,
    /// The mask carried from picture to picture; worth something only while `kept`.
    person: Vec<f32>,
    kept: bool,
    islands: mask::Islands,
    guided: mask::Guided,
}

fn plane(data: &[u8], stride: usize, width: usize) -> Plane<'_> {
    Plane {
        data,
        stride,
        width,
    }
}

impl Plan {
    fn new(key: Key) -> Self {
        let turned = !key.rotation.is_multiple_of(180);
        let (w, h) = key.out;
        let shape = if turned {
            Shape::of(h, w)
        } else {
            Shape::of(w, h)
        };
        let mask = match (shape.size(), turned) {
            ((a, b), false) => (a, b),
            ((a, b), true) => (b, a),
        };
        let own = |(w, h): (usize, usize)| Own {
            y: vec![0; w * h],
            u: vec![0; chroma(w) * chroma(h)],
            v: vec![0; chroma(w) * chroma(h)],
        };
        let room = room::size_for(
            key.out,
            if key.coarse {
                room::LONG_SIDE_SLOW
            } else {
                room::LONG_SIDE
            },
        );
        let n = mask.0 * mask.1;
        let f = |n: usize| vec![0f32; n];
        Plan {
            key,
            split: (key.format == Format::Nv12).then(|| own(key.size)),
            small: (key.out != key.size).then(|| (own(key.out), Reduce::new(key.size, key.out))),
            masks: Masks {
                shape,
                rotation: key.rotation,
                width: mask.0,
                shrink_luma: Shrink::new((w, h), mask),
                shrink_chroma: Shrink::new((chroma(w), chroma(h)), mask),
                raw: f(3 * n),
                rgb: f(3 * n),
                answer: f(n),
                clean: f(n),
                light: f(n),
                fresh: f(n),
                person: f(n),
                kept: false,
                islands: mask::Islands::new(n),
                guided: mask::Guided::new(n),
            },
            room: Room::new((w, h), mask, room, turned),
            mix: Mix::new((w, h), mask, room),
        }
    }

    fn run(
        &mut self,
        input: &Picture,
        output: &mut PictureMut,
        level: Level,
        finder: &mut dyn Finder,
        brighten: &mut mask::Brighten,
        clock: &mut Clock,
    ) -> Shown {
        let (w, h) = self.key.size;
        let (cw, ch) = (chroma(w), chroma(h));
        let luma = plane(input.y, input.stride_y, w);
        let mut planes = match &mut self.split {
            Some(own) => {
                let both = plane(input.u, input.stride_u, 2 * cw);
                for y in 0..ch {
                    let (u, v) = (&mut own.u[y * cw..][..cw], &mut own.v[y * cw..][..cw]);
                    for ((uv, u), v) in both.row(y).chunks_exact(2).zip(u).zip(v) {
                        (*u, *v) = (uv[0], uv[1]);
                    }
                }
                [luma, plane(&own.u, cw, cw), plane(&own.v, cw, cw)]
            }
            None => [
                luma,
                plane(input.u, input.stride_u, cw),
                plane(input.v, input.stride_v, cw),
            ],
        };
        if let Some((own, reduce)) = &mut self.small {
            reduce.luma.run(planes[0], &mut own.y);
            reduce.chroma.run(planes[1], &mut own.u);
            reduce.chroma.run(planes[2], &mut own.v);
            let w = self.key.out.0;
            let cw = chroma(w);
            planes = [
                plane(&own.y, w, w),
                plane(&own.u, cw, cw),
                plane(&own.v, cw, cw),
            ];
        }

        clock.lap(0);

        // Every picture is mixed with its own mask or with none.
        let masks = &mut self.masks;
        let found =
            level != Level::Whole && masks.find(planes, input.full_range, finder, brighten, clock);
        masks.kept = found;
        let person = found.then_some(&masks.person[..]);
        clock.lap(2);
        self.room.run(planes, person.map(|_| &masks.clean[..]));
        clock.lap(3);
        self.mix.run(planes, person, &self.room, output);
        clock.lap(4);
        if person.is_some() {
            Shown::Person
        } else {
            Shown::Whole
        }
    }
}

impl Masks {
    /// Makes this picture's own mask in `clean` and `person`; false when the model's answer
    /// is not usable.
    fn find(
        &mut self,
        planes: [Plane; 3],
        full_range: bool,
        finder: &mut dyn Finder,
        brighten: &mut mask::Brighten,
        clock: &mut Clock,
    ) -> bool {
        let (shape, rotation) = (self.shape, self.rotation);
        self.shrink_luma.run(planes[0], &mut self.raw, 0, 3);
        self.shrink_chroma.run(planes[1], &mut self.raw, 1, 3);
        self.shrink_chroma.run(planes[2], &mut self.raw, 2, 3);
        let (raw, rgb) = (&self.raw, &mut self.rgb);
        mask::upright(shape, rotation, |up, cam| {
            let p = [raw[3 * cam], raw[3 * cam + 1], raw[3 * cam + 2]];
            rgb[3 * up..3 * up + 3].copy_from_slice(&to_rgb(p, full_range));
        });
        // `answer` holds the upright brightness until the model writes its answer there.
        mask::brightness(rgb, &mut self.answer);
        let (light, answer) = (&mut self.light, &self.answer);
        mask::upright(shape, rotation, |up, cam| light[cam] = answer[up]);
        brighten.run(rgb, answer);
        look!("the model's picture", rgb);
        look!("brightness", light);
        clock.lap(0);

        // Whatever the finder leaves unwritten must not read as an answer.
        self.answer.fill(f32::NAN);
        finder.find(shape, &self.rgb, &mut self.answer);
        clock.lap(1);
        look!("the model's answer", &self.answer);
        if mask::is_broken(&self.answer) {
            return false;
        }
        let (answer, clean) = (&self.answer, &mut self.clean);
        mask::upright(shape, rotation, |up, cam| clean[cam] = no_dust(answer[up]));
        self.islands.run(clean, self.width);
        look!("islands", clean);
        self.guided
            .run(&self.light, clean, self.width, &mut self.fresh);
        for v in &mut self.fresh {
            *v = no_dust(*v);
        }
        if self.kept {
            mask::smooth(&mut self.person, &self.fresh);
        } else {
            self.person.copy_from_slice(&self.fresh);
        }
        look!("the mask", &self.person);
        true
    }
}

/// A sure "background" is a number like 1e-37, and what the next stages make of it falls
/// below 1e-38. There x86 takes a detour of 100 cycles or more for every point, which was
/// most of a picture's time. Zero means the same; NaN stays.
fn no_dust(v: f32) -> f32 {
    if v.abs() < 1e-20 {
        0.0
    } else {
        v
    }
}

/// BT.601, as every I420 picture in WebRTC is read.
fn to_rgb(p: [f32; 3], full_range: bool) -> [f32; 3] {
    let (y, c) = if full_range {
        (p[0] / 255.0, 1.0 / 255.0)
    } else {
        ((p[0] - 16.0) / 219.0, 1.0 / 224.0)
    };
    let (u, v) = ((p[1] - 128.0) * c, (p[2] - 128.0) * c);
    [
        y + 1.402 * v,
        y - 0.344_136 * u - 0.714_136 * v,
        y + 1.772 * u,
    ]
    .map(|v| v.clamp(0.0, 1.0))
}

/// One plane made a little smaller (at most about half), bilinear.
struct ReducePlane {
    x: Axis,
    y: Axis,
    /// One row between two of the camera's, then the same at the new width.
    between: Vec<f32>,
    narrow: Vec<f32>,
}

struct Reduce {
    luma: ReducePlane,
    chroma: ReducePlane,
}

impl Reduce {
    fn new(from: (usize, usize), to: (usize, usize)) -> Self {
        let half = |(w, h)| (chroma(w), chroma(h));
        Reduce {
            luma: ReducePlane::new(from, to),
            chroma: ReducePlane::new(half(from), half(to)),
        }
    }
}

impl ReducePlane {
    fn new(from: (usize, usize), to: (usize, usize)) -> Self {
        ReducePlane {
            x: Axis::new(from.0, to.0),
            y: Axis::new(from.1, to.1),
            between: vec![0.0; from.0],
            narrow: vec![0.0; to.0],
        }
    }

    fn run(&mut self, p: Plane, out: &mut [u8]) {
        for (row, out) in out.chunks_exact_mut(self.narrow.len()).enumerate() {
            let (a, b, f) = self.y.at(row);
            blend_bytes(p.row(a), p.row(b), f, &mut self.between);
            self.x.stretch(&self.between, &mut self.narrow);
            plain_row(&self.narrow, out);
        }
    }
}

/// Mixes the sharp person with the blurred room at full size.
struct Mix {
    size: (usize, usize),
    mask_y: [Axis; 2],
    mask_x: [Axis; 2],
    room_y: [Axis; 2],
    room_x: [Axis; 2],
    mask_rows: [Rows; 2],
    room_rows: [Rows; 2],
    person: Vec<f32>,
    back: Vec<f32>,
}

impl Mix {
    fn new(size: (usize, usize), mask: (usize, usize), room: (usize, usize)) -> Self {
        let half = (chroma(size.0), chroma(size.1));
        let x = |from: usize| [Axis::new(from, size.0), Axis::new(from, half.0)];
        let y = |from: usize| [Axis::new(from, size.1), Axis::new(from, half.1)];
        let rows = |from: usize| [Rows::new(from, size.0), Rows::new(from, half.0)];
        Mix {
            size,
            mask_x: x(mask.0),
            mask_y: y(mask.1),
            room_x: x(room.0),
            room_y: y(room.1),
            mask_rows: rows(mask.0),
            room_rows: rows(room.0),
            person: vec![0.0; size.0],
            back: vec![0.0; size.0],
        }
    }

    fn run(
        &mut self,
        planes: [Plane; 3],
        person: Option<&[f32]>,
        room: &Room,
        out: &mut PictureMut,
    ) {
        let outs = [
            (&mut *out.y, out.stride_y),
            (&mut *out.u, out.stride_u),
            (&mut *out.v, out.stride_v),
        ];
        for (i, (out, stride)) in outs.into_iter().enumerate() {
            // Luma at full size, both colours at half.
            let k = i.min(1);
            let (w, h) = if k == 0 {
                self.size
            } else {
                (chroma(self.size.0), chroma(self.size.1))
            };
            let (mask_rows, room_rows) = (&mut self.mask_rows[k], &mut self.room_rows[k]);
            mask_rows.restart();
            room_rows.restart();
            for row in 0..h {
                let out = &mut out[row * stride..][..w];
                let (a, b, f) =
                    room_rows.get(&room.colour()[i], &self.room_x[k], &self.room_y[k], row);
                let back = &mut self.back[..w];
                blend(a, b, f, back);
                look!("the stretched room", back);
                match person {
                    None => plain_row(back, out),
                    Some(m) => {
                        let (a, b, f) = mask_rows.get(m, &self.mask_x[k], &self.mask_y[k], row);
                        let person = &mut self.person[..w];
                        blend(a, b, f, person);
                        look!("the stretched mask", person);
                        mix_row(planes[i].row(row), person, back, out);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
extern crate self as hollow_blur;
#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernels::seen;

    #[test]
    fn an_unreadable_level_is_the_most_careful_one() {
        let c = Control::new(Level::Full);
        assert_eq!(c.level(), Level::Full);
        c.level.store(9, Relaxed);
        assert_eq!(c.level(), Level::Whole);
    }

    fn film(level: Level, rotation: u32, pictures: impl IntoIterator<Item = common::Planes>) {
        let mut blur = common::real(level);
        for p in pictures {
            common::send(&mut blur, &p, rotation);
        }
    }

    fn flat(w: usize, h: usize, y: impl FnMut(usize) -> u8) -> common::Planes {
        let mut p = common::Planes::new(w, h);
        p.y = (0..w * h).map(y).collect();
        p.u.fill(128);
        p.v.fill(128);
        p
    }

    /// x86 takes 100 cycles and more for a subnormal number, an M4 none, so only a count shows
    /// it here: no stage may hand one on, whatever the camera sees.
    #[test]
    fn no_stage_hands_on_a_subnormal_number() {
        let noise = |i: usize| (i as u32).wrapping_mul(2_654_435_761) >> 27;
        for level in [Level::Full, Level::Smaller, Level::Whole] {
            for (w, h) in [(1280, 720), (720, 1280)] {
                seen::take();
                for k in 0..common::FIGURES.len() {
                    film(level, 0, [common::Scene::figure(w, h, k).planes(0); 1]);
                }
                film(level, 90, [common::Scene::figure(w, h, 0).planes(90)]);
                // The bench's picture, then black (both ranges), white, and a noisy dark one.
                film(
                    level,
                    0,
                    [flat(w, h, |i| {
                        let near = (i % w).abs_diff(w / 2) * 3 < w.min(h) && i / w * 5 > h;
                        (if near { 150 } else { 90 }) + noise(i) as u8
                    })],
                );
                for y in [0, 16, 235, 255] {
                    film(level, 0, [flat(w, h, |_| y)]);
                }
                film(level, 0, [flat(w, h, |i| 16 + noise(i) as u8 / 4)]);
                // Somebody walks out, and the room stays empty for a while.
                let (w, h) = if w > h { (640, 480) } else { (480, 640) };
                film(
                    level,
                    0,
                    (0..60).map(|i| {
                        let mut s = common::Scene::figure(w, h, 0);
                        s.centre = 500 + 25 * i;
                        s.planes(0)
                    }),
                );
                let counts = seen::take();
                assert!(
                    counts.len() > if level == Level::Whole { 10 } else { 25 },
                    "{counts:?}"
                );
                for (stage, (points, bad)) in counts {
                    assert_eq!(bad, 0, "{level:?} {w}x{h}, {stage}: {bad} of {points}");
                }
            }
        }
    }

    #[test]
    fn dust_becomes_background_and_nothing_else_changes() {
        for v in [1e-21f32, -1e-21, 1e-39, 0.0, -0.0] {
            assert_eq!(no_dust(v).to_bits() << 1, 0, "{v}");
        }
        for v in [1.1e-20f32, -1.1e-20, 0.35, 1.0, -3.0, f32::INFINITY] {
            assert_eq!(no_dust(v), v);
        }
        assert!(
            no_dust(f32::NAN).is_nan(),
            "a broken point must stay visible"
        );
    }

    /// The edge step averages, so out of points just over the cut it makes smaller ones.
    #[test]
    fn the_edge_step_leaves_no_dust() {
        struct Specks;
        impl Finder for Specks {
            fn find(&mut self, _: Shape, _: &[f32], mask: &mut [f32]) {
                mask.fill(0.0);
                mask.iter_mut().step_by(97).for_each(|v| *v = 1.1e-20);
            }
        }
        let mut blur = Blur::with_finder(Box::new(Specks));
        let _ = common::send(&mut blur, &common::Scene::figure(640, 480, 0).planes(0), 0);
        let mask = &blur.plan.as_ref().unwrap().masks.person;
        let dust = mask.iter().filter(|v| **v != 0.0 && v.abs() < 1e-20);
        assert_eq!(dust.count(), 0);
    }

    /// The cut comes after the judgement: an answer broken in one point is still refused.
    #[test]
    fn a_broken_answer_is_judged_before_the_cut() {
        struct Broken;
        impl Finder for Broken {
            fn find(&mut self, _: Shape, _: &[f32], mask: &mut [f32]) {
                mask.fill(1e-30);
                mask[100..5000].fill(0.9);
                mask[7] = f32::NAN;
            }
        }
        let mut blur = Blur::with_finder(Box::new(Broken));
        let (shown, _) = common::send(&mut blur, &common::Scene::figure(640, 480, 0).planes(0), 0);
        assert_eq!(shown, Shown::Whole);
    }
}
