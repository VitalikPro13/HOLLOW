//! The large send pass's metadata strip (S7, S7b): a file over the send limit that our
//! own storage node takes is cleaned on its way to the node, never read whole when it is
//! a video. [`super::media_strip`] stays THE strip (every send up to the limit); this
//! module only decides how a large file meets it:
//!
//! - a movie (ISO/QuickTime, Matroska, AVI) is planned by a walker that reads it through
//!   bounded windows ([`Doc`]) and streamed through [`ZeroingReader`]: the same in-place
//!   edits as `media_strip::strip_video`, never more than a few windows in memory;
//! - a movie of sound (m4a, m4b, any ISO file whose tracks are all sound) is planned and
//!   streamed the same way, with `media_strip::strip_sound`'s edits;
//! - any other photo or raw goes through `media_strip::strip_for_send` itself, in memory,
//!   up to [`WHOLE_MAX`]; past that it is refused;
//! - bytes no format claims keep their bytes under a name no strip lists, and are refused
//!   under a sound's name.
//!
//! The walker must answer exactly as `media_strip::strip_video` and `strip_sound` do; the
//! test build checks that on every input the strip's own tests feed them (`parity`).

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;

use super::media_strip::{
    time_header, AFTER_FTYP, AUDIO_BRANDS, DATE_KEYS, DATE_KEY_ENDING, IMAGE_EXTS, JXL_SIGNATURE, QUICKTIME_FIRST, RAW_EXTS, REFUSED,
    SOUND_DATES, SOUND_EXTS, SOUND_PLACES, SOUND_TRACKS, VIDEO_EXTS, XMP_UUID,
};

/// The largest photo or raw the pass cleans in memory (it holds the file and its cleaned
/// copy at once). Larger is refused with its own code, at staging and by the pass: no
/// strip of those formats streams.
pub(crate) const WHOLE_MAX: u64 = 256 * 1024 * 1024;

/// The most structure one strip holds at once (boxes listed, edits, ranges,
/// output pieces). No camera writes a file near it; one that needs more is
/// refused, so a crafted file cannot grow the plan without bound.
const MAX_HELD: usize = 1 << 18;
/// The deepest AVI header list walked; deeper is refused rather than recursed.
const MAX_RIFF_DEPTH: u32 = 16;
/// How much of a seekable source one read pulls in.
const WINDOW: usize = 64 * 1024;
/// The first read of a run scanned for a marker. Runs double each read up to a
/// window: a crafted file of millions of tiny scans then costs its bytes, as
/// in 0.14, not a window each.
const FIRST_READ: usize = 64;
/// How a refusal at one of the walk's own caps starts: the strip itself has none, so
/// only these may refuse a movie it cleans.
const CAP: &str = "over the walk's cap: ";

fn cap(what: &str) -> String {
    format!("{CAP}{what}")
}

type R<T> = Result<T, String>;

/// How the large pass cleans one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A movie: the walker's plan, streamed.
    Movie,
    /// A movie of sound: the walker's plan of `media_strip::strip_sound`, streamed.
    Sound,
    /// A photo or raw: `media_strip::strip_for_send`, in memory.
    Whole,
    /// Refused at any size: a sound's name over bytes no format claims (HOL-SEC-287).
    Refused,
    /// Nothing to clean.
    Plain,
}

/// A large file's cleaning, planned before anything is written.
pub(crate) enum LargeClean {
    Stream(StripPlan),
    Whole(Vec<u8>),
}

impl LargeClean {
    /// Length of the cleaned file.
    pub(crate) fn out_len(&self) -> u64 {
        match self {
            LargeClean::Stream(p) => p.out_len(),
            LargeClean::Whole(v) => v.len() as u64,
        }
    }

    /// The cleaned bytes; `src` must stand at its start (as [`large_clean`] leaves it).
    pub(crate) fn into_reader<S: Read>(self, src: S) -> CleanReader<S> {
        match self {
            LargeClean::Stream(p) => CleanReader::Stream(ZeroingReader::new(src, &p)),
            LargeClean::Whole(v) => CleanReader::Whole(io::Cursor::new(v)),
        }
    }
}

/// Reads a [`LargeClean`]'s output.
pub(crate) enum CleanReader<S> {
    Stream(ZeroingReader<S>),
    Whole(io::Cursor<Vec<u8>>),
}

impl<S: Read> CleanReader<S> {
    /// A streamed source must have ended exactly where its plan said.
    pub(crate) fn finish(&mut self) -> io::Result<()> {
        match self {
            CleanReader::Stream(z) => z.finish(),
            CleanReader::Whole(_) => Ok(()),
        }
    }
}

impl<S: Read> Read for CleanReader<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            CleanReader::Stream(z) => z.read(buf),
            CleanReader::Whole(c) => c.read(buf),
        }
    }
}

/// Plans the clean of a large file read through `src` (one handle: the plan and the pass
/// read the same file), refusing where the strip refuses, and leaves `src` at its start.
/// The kind is the one the plan was made for: the copy's re-walk takes that one, never a
/// second reading of a source that may have changed since.
pub(crate) fn large_clean(src: &mut (impl Read + Seek), ext: &str) -> Result<(Kind, LargeClean), String> {
    let read_failed = |e: io::Error| format!("Failed to read file: {e}");
    let len = src.seek(SeekFrom::End(0)).map_err(read_failed)?;
    let kind = {
        let mut w = Windowed::new(&mut *src, len);
        kind_of(&mut Doc::new(&mut w, len), ext)?
    };
    let out = match kind {
        Kind::Movie => {
            let planned = plan(&mut Windowed::new(&mut *src, len), len);
            planned.map_err(Fault::for_sender).map(LargeClean::Stream)
        }
        Kind::Sound => {
            let planned = plan_sound(&mut Windowed::new(&mut *src, len), len);
            planned.map_err(Fault::for_sender).map(LargeClean::Stream)
        }
        Kind::Refused => {
            hollow_log!("[HOLLOW-FILE] metadata strip refused a {len}-byte file: a sound name over bytes no format claims");
            Err(REFUSED.to_string())
        }
        Kind::Plain => Ok(LargeClean::Stream(StripPlan::new(whole(len), len)?)),
        Kind::Whole if len > WHOLE_MAX => {
            hollow_log!("[HOLLOW-FILE] metadata strip refused a {len}-byte file: over the in-memory clean");
            Err(super::large_send::ERR_TOO_BIG_TO_CLEAN.to_string())
        }
        Kind::Whole => {
            src.seek(SeekFrom::Start(0)).map_err(read_failed)?;
            let mut data = Vec::with_capacity(len as usize);
            src.by_ref().take(len).read_to_end(&mut data).map_err(read_failed)?;
            if data.len() as u64 != len {
                return Err(super::large_send::ERR_SOURCE_CHANGED.into());
            }
            super::media_strip::strip_for_send(ext, data).map(LargeClean::Whole).map_err(|e| {
                hollow_log!("[HOLLOW-FILE] metadata strip refused: {e}");
                REFUSED.to_string()
            })
        }
    };
    src.seek(SeekFrom::Start(0)).map_err(read_failed)?;
    out.map(|clean| (kind, clean))
}

/// A re-walk of a finished at-rest copy of a streamed file: `true` when it still reads as
/// the kind planned and holds nothing its strip removes (a plain copy: still plain, from its
/// header). A copy that no longer parses is refused. A copy cleaned in memory (`Whole`) is
/// the strip's own output of what it read, so it is not walked again.
pub(crate) fn rewalk_clean(at_rest_copy: &Path, ext: &str, kind: Kind) -> Result<bool, String> {
    if !matches!(kind, Kind::Movie | Kind::Sound | Kind::Plain) {
        return Ok(true);
    }
    let read_failed = |e: String| format!("Failed to read file: {e}");
    let mut file = super::at_rest::Reader::open(at_rest_copy).map_err(read_failed)?;
    let len = file.plain_len();
    let mut src = Windowed::new(&mut file, len);
    if kind_of(&mut Doc::new(&mut src, len), ext)? != kind {
        return Ok(false);
    }
    if kind == Kind::Plain {
        return Ok(true);
    }
    if kind == Kind::Sound {
        // The strip frees a capture key's value under a kind no key names, so stripping
        // its own output refuses: the copy is checked for what the strip removes instead.
        return sound_copy_clean(&mut src, len).map_err(Fault::for_sender);
    }
    let plan = plan(&mut src, len).map_err(Fault::for_sender)?;
    plan.changes_nothing(&mut src).map_err(|e| read_failed(e.to_string()))
}

/// Whether the large pass would refuse the file at `path` as past [`WHOLE_MAX`] (staging
/// asks before anything is admitted). A file it cannot read says no: the pass refuses that
/// on its own.
pub(crate) fn too_big_to_clean(path: &Path) -> bool {
    let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let Ok(mut file) = super::at_rest::Reader::open(path) else { return false };
    file.plain_len() > WHOLE_MAX && kind_of_file(&mut file, &ext) == Ok(Kind::Whole)
}

/// How the large pass cleans a file named with `ext`: by its bytes first, as
/// `media_strip::strip_for_send` decides, its name only for bytes no format claims.
/// Errs only on a failed read.
pub(crate) fn kind_of_file(src: &mut (impl Read + Seek), ext: &str) -> Result<Kind, String> {
    let len = src.seek(SeekFrom::End(0)).map_err(|e| format!("Failed to read file: {e}"))?;
    let kind = kind_of(&mut Doc::new(&mut Windowed::new(&mut *src, len), len), ext);
    src.seek(SeekFrom::Start(0)).map_err(|e| format!("Failed to read file: {e}"))?;
    kind
}

/// How `media_strip::strip_for_send` would clean the file, read as it reads it: its bytes
/// first, its name for bytes no format claims. Errs only on a failed read.
fn kind_of(d: &mut Doc, ext: &str) -> R<Kind> {
    let ext = ext.to_ascii_lowercase();
    let named = |list: &[&str]| list.contains(&ext.as_str());
    if named(RAW_EXTS) {
        return Ok(Kind::Whole);
    }
    let content = content_of(d);
    if let Some(e) = d.io.take() {
        return Err(format!("Failed to read file: {e}"));
    }
    Ok(match content? {
        Some(Content::Video) => Kind::Movie,
        // Under a video's name a movie of sound is cleaned as one.
        Some(Content::Sound) if named(VIDEO_EXTS) => Kind::Movie,
        Some(Content::Sound) => Kind::Sound,
        Some(Content::Movie) if named(SOUND_EXTS) => Kind::Sound,
        Some(Content::Movie) => Kind::Movie,
        Some(_) => Kind::Whole,
        None if named(VIDEO_EXTS) => Kind::Movie,
        // A movie of sound no format claims is damage the strip refuses (HOL-SEC-287); a
        // raw AAC stream is no movie.
        None if named(SOUND_EXTS) && ext != "aac" => Kind::Refused,
        // The strip refuses these, or keeps a bare JPEG XL codestream as it is.
        None if named(IMAGE_EXTS) => Kind::Whole,
        None => Kind::Plain,
    })
}

// ── the plan ────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
enum Piece {
    /// Source bytes, kept as they are.
    Copy(Range<u64>),
    Zero(u64),
    Lit(Vec<u8>),
}

impl Piece {
    fn len(&self) -> u64 {
        match self {
            Piece::Copy(r) => r.end - r.start,
            Piece::Zero(n) => *n,
            Piece::Lit(v) => v.len() as u64,
        }
    }
}

/// What a strip sends: source ranges kept in rising order, and what goes
/// between them.
#[derive(Clone, Debug)]
pub(crate) struct StripPlan {
    pieces: Vec<Piece>,
    src_len: u64,
    out_len: u64,
}

impl StripPlan {
    fn new(pieces: Vec<Piece>, src_len: u64) -> R<StripPlan> {
        let mut at = 0;
        for p in &pieces {
            if let Piece::Copy(r) = p {
                // ZeroingReader reads the source once, front to back.
                if r.start < at || r.end < r.start || r.end > src_len {
                    return Err("plan reads the source out of order".into());
                }
                at = r.end;
            }
        }
        let out_len = pieces.iter().map(Piece::len).sum();
        Ok(StripPlan { pieces, src_len, out_len })
    }

    /// Length of the cleaned file.
    pub(crate) fn out_len(&self) -> u64 {
        self.out_len
    }

    /// The cleaned bytes of `data`, the source this plan was made from.
    #[cfg(test)]
    fn apply(&self, mut data: Vec<u8>) -> Vec<u8> {
        if self.in_place() {
            let mut at = 0usize;
            for p in &self.pieces {
                let n = p.len() as usize;
                match p {
                    Piece::Copy(_) => {}
                    Piece::Zero(_) => data[at..at + n].fill(0),
                    Piece::Lit(v) => data[at..at + n].copy_from_slice(v),
                }
                at += n;
            }
            return data;
        }
        let mut out = Vec::with_capacity(self.out_len as usize);
        for p in &self.pieces {
            match p {
                Piece::Copy(r) => out.extend_from_slice(&data[r.start as usize..r.end as usize]),
                Piece::Zero(n) => out.resize(out.len() + *n as usize, 0),
                Piece::Lit(v) => out.extend_from_slice(v),
            }
        }
        out
    }

    /// Every kept byte stays where it was.
    fn in_place(&self) -> bool {
        let mut at = 0;
        for p in &self.pieces {
            if let Piece::Copy(r) = p
                && r.start != at
            {
                return false;
            }
            at += p.len();
        }
        at == self.src_len
    }

    /// True when the plan's output is its source, byte for byte.
    fn changes_nothing(&self, src: &mut dyn Source) -> io::Result<bool> {
        if !self.in_place() {
            return Ok(false);
        }
        let mut at = 0u64;
        let mut buf = Vec::new();
        for p in &self.pieces {
            let n = p.len();
            match p {
                Piece::Copy(_) => {}
                Piece::Zero(_) | Piece::Lit(_) => {
                    let mut k = 0u64;
                    while k < n {
                        let take = (n - k).min(WINDOW as u64) as usize;
                        buf.resize(take, 0);
                        src.read_at(at + k, &mut buf)?;
                        let same = match p {
                            Piece::Lit(v) => buf[..] == v[k as usize..k as usize + take],
                            _ => buf.iter().all(|b| *b == 0),
                        };
                        if !same {
                            return Ok(false);
                        }
                        k += take as u64;
                    }
                }
            }
            at += n;
        }
        Ok(true)
    }
}

/// Reads the cleaned file: `src` read once from its start, the plan's edits
/// applied on the way, one caller's buffer at a time.
pub(crate) struct ZeroingReader<R> {
    src: R,
    pieces: Vec<Piece>,
    next: usize,
    within: u64,
    pos: u64,
    src_len: u64,
    ended: bool,
}

impl<S: Read> ZeroingReader<S> {
    /// `src` must stand at the start of the file the plan was made from, as
    /// [`large_clean`] leaves it.
    pub(crate) fn new(src: S, plan: &StripPlan) -> Self {
        ZeroingReader { src, pieces: plan.pieces.clone(), next: 0, within: 0, pos: 0, src_len: plan.src_len, ended: false }
    }

    /// Checks the source ended exactly where the plan said: a file that grew
    /// or shrank while it was read is an error, never a quiet send.
    pub(crate) fn finish(&mut self) -> io::Result<()> {
        if self.ended {
            return Ok(());
        }
        self.skip_to(self.src_len)?;
        let mut probe = [0u8; 1];
        loop {
            match self.src.read(&mut probe) {
                Ok(0) => break,
                Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "the file grew while it was read")),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        self.ended = true;
        Ok(())
    }

    fn skip_to(&mut self, to: u64) -> io::Result<()> {
        if to < self.pos {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "plan reads the source out of order"));
        }
        let mut scratch = [0u8; 8192];
        while self.pos < to {
            let take = (to - self.pos).min(scratch.len() as u64) as usize;
            match self.src.read(&mut scratch[..take]) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => self.pos += n as u64,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

impl<S: Read> Read for ZeroingReader<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let Some(piece) = self.pieces.get(self.next) else {
                self.finish()?;
                return Ok(0);
            };
            let left = piece.len() - self.within;
            if left == 0 {
                self.next += 1;
                self.within = 0;
                continue;
            }
            let n = (buf.len() as u64).min(left) as usize;
            let copy_from = match piece {
                Piece::Copy(r) => Some(r.start + self.within),
                Piece::Zero(_) => {
                    buf[..n].fill(0);
                    None
                }
                Piece::Lit(v) => {
                    let w = self.within as usize;
                    buf[..n].copy_from_slice(&v[w..w + n]);
                    None
                }
            };
            let n = match copy_from {
                Some(from) => {
                    self.skip_to(from)?;
                    let got = self.src.read(&mut buf[..n])?;
                    if got == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    self.pos += got as u64;
                    got
                }
                None => n,
            };
            self.within += n as u64;
            return Ok(n);
        }
    }
}

// ── reading the source ──────────────────────────────────────────────────────

trait Source {
    /// Fills `buf` from `at`; the caller keeps the read inside the file.
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()>;
}

#[cfg(test)]
struct Mem<'a>(&'a [u8]);

#[cfg(test)]
impl Source for Mem<'_> {
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let at = at as usize;
        buf.copy_from_slice(&self.0[at..at + buf.len()]);
        Ok(())
    }
}

/// A seekable source read through a few aligned windows, the least recently
/// used one replaced. A walk that takes turns between places (a track's three
/// sample tables, a box and the table it names) keeps a window at each, so a
/// sealed source decrypts each chunk about once.
struct Windowed<S> {
    src: S,
    len: u64,
    /// (window number, its bytes), the most recently used last.
    slots: Vec<(u64, Vec<u8>)>,
}

/// Windows one source keeps.
const WINDOWS: usize = 8;

impl<S: Read + Seek> Windowed<S> {
    fn new(src: S, len: u64) -> Self {
        Windowed { src, len, slots: Vec::with_capacity(WINDOWS) }
    }

    fn window(&mut self, n: u64) -> io::Result<&[u8]> {
        if let Some(p) = self.slots.iter().position(|s| s.0 == n) {
            let hit = self.slots.remove(p);
            self.slots.push(hit);
        } else {
            let at = n * WINDOW as u64;
            let take = self.len.saturating_sub(at).min(WINDOW as u64) as usize;
            let mut win = if self.slots.len() >= WINDOWS { self.slots.remove(0).1 } else { Vec::new() };
            win.resize(take, 0);
            self.src.seek(SeekFrom::Start(at))?;
            self.src.read_exact(&mut win)?;
            self.slots.push((n, win));
        }
        Ok(self.slots.last().map(|s| s.1.as_slice()).unwrap_or_default())
    }
}

impl<S: Read + Seek> Source for Windowed<S> {
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        while done < buf.len() {
            let p = at + done as u64;
            let o = (p % WINDOW as u64) as usize;
            let win = self.window(p / WINDOW as u64)?;
            let n = win.len().saturating_sub(o).min(buf.len() - done);
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            buf[done..done + n].copy_from_slice(&win[o..o + n]);
            done += n;
        }
        Ok(())
    }
}

#[derive(Clone)]
enum Fill {
    Zero,
    Bytes(Vec<u8>),
}

struct Edit {
    end: u64,
    fill: Fill,
}

/// The file as the walker sees it: the source with the edits planned so far
/// laid over it, which is what the in-place strip always read.
struct Doc<'a> {
    src: &'a mut dyn Source,
    len: u64,
    edits: BTreeMap<u64, Edit>,
    /// The first read error: the outcome is then a failed read, not a refusal.
    io: Option<String>,
    /// One buffer for every scan of a run of bytes.
    scratch: Vec<u8>,
    /// Bytes of GPS samples, runs or metadata extents this strip may still zero.
    budget: u64,
}

enum Fault {
    Read(String),
    Parse(String),
}

impl Fault {
    #[cfg(test)]
    fn into_reason(self) -> String {
        match self {
            Fault::Read(e) | Fault::Parse(e) => e,
        }
    }

    fn for_sender(self) -> String {
        match self {
            Fault::Read(e) => format!("Failed to read file: {e}"),
            Fault::Parse(e) => {
                hollow_log!("[HOLLOW-FILE] metadata strip refused a large movie: {e}");
                REFUSED.to_string()
            }
        }
    }
}

/// The walker's plan of a movie: `media_strip::strip_video`'s edits, in place.
fn plan(src: &mut dyn Source, len: u64) -> Result<StripPlan, Fault> {
    plan_with(src, len, strip_video)
}

/// The walker's plan of a movie of sound: `media_strip::strip_sound`'s edits, in place.
fn plan_sound(src: &mut dyn Source, len: u64) -> Result<StripPlan, Fault> {
    plan_with(src, len, strip_sound)
}

fn plan_with(src: &mut dyn Source, len: u64, strip: fn(&mut Doc) -> R<()>) -> Result<StripPlan, Fault> {
    let mut d = Doc::new(src, len);
    let walked = strip(&mut d).and_then(|()| d.in_place());
    if let Some(e) = d.io.take() {
        return Err(Fault::Read(e));
    }
    StripPlan::new(walked.map_err(Fault::Parse)?, len).map_err(Fault::Parse)
}

/// Whether a cleaned copy of a movie of sound holds nothing `strip_sound` removes.
fn sound_copy_clean(src: &mut dyn Source, len: u64) -> Result<bool, Fault> {
    let mut d = Doc::new(src, len);
    let clean = sound_left_clean(&mut d);
    if let Some(e) = d.io.take() {
        return Err(Fault::Read(e));
    }
    clean.map_err(Fault::Parse)
}

fn whole(len: u64) -> Vec<Piece> {
    if len == 0 { Vec::new() } else { vec![Piece::Copy(0..len)] }
}

impl<'a> Doc<'a> {
    fn new(src: &'a mut dyn Source, len: u64) -> Self {
        let budget = len.saturating_mul(2).saturating_add(4096);
        Doc { src, len, edits: BTreeMap::new(), io: None, scratch: Vec::new(), budget }
    }

    fn fill(&mut self, at: u64, buf: &mut [u8]) -> R<()> {
        let end = at.checked_add(buf.len() as u64).filter(|e| *e <= self.len).ok_or("truncated")?;
        if buf.is_empty() {
            return Ok(());
        }
        if let Err(e) = self.src.read_at(at, buf) {
            self.io.get_or_insert_with(|| e.to_string());
            return Err("read failed".into());
        }
        for (&s, e) in self.edits.range(..end).rev() {
            if e.end <= at {
                break;
            }
            let (lo, hi) = (s.max(at), e.end.min(end));
            let dst = &mut buf[(lo - at) as usize..(hi - at) as usize];
            match &e.fill {
                Fill::Zero => dst.fill(0),
                Fill::Bytes(b) => dst.copy_from_slice(&b[(lo - s) as usize..(hi - s) as usize]),
            }
        }
        Ok(())
    }

    fn arr<const N: usize>(&mut self, at: u64) -> R<[u8; N]> {
        let mut b = [0u8; N];
        self.fill(at, &mut b)?;
        Ok(b)
    }

    /// `N` bytes at `at`, or None past the end of the file.
    fn get<const N: usize>(&mut self, at: u64) -> R<Option<[u8; N]>> {
        if at.checked_add(N as u64).is_none_or(|e| e > self.len) {
            return Ok(None);
        }
        self.arr(at).map(Some)
    }

    fn byte(&mut self, at: u64) -> R<u8> {
        Ok(self.arr::<1>(at)?[0])
    }

    fn be16(&mut self, at: u64) -> R<u16> {
        Ok(u16::from_be_bytes(self.arr(at)?))
    }

    fn be32(&mut self, at: u64) -> R<u32> {
        Ok(u32::from_be_bytes(self.arr(at)?))
    }

    fn le32(&mut self, at: u64) -> R<u32> {
        Ok(u32::from_le_bytes(self.arr(at)?))
    }

    /// A big-endian unsigned field of 0, 4 or 8 bytes, as `iloc` sizes them.
    fn be_sized(&mut self, at: u64, n: u64) -> R<u64> {
        let mut b = [0u8; 8];
        let b = b.get_mut(..n as usize).ok_or("field too wide")?;
        self.fill(at, b)?;
        Ok(b.iter().fold(0u64, |v, x| (v << 8) | *x as u64))
    }

    /// Whether the file holds `m` at `i`.
    fn at(&mut self, i: u64, m: &[u8]) -> R<bool> {
        if i.checked_add(m.len() as u64).is_none_or(|e| e > self.len) {
            return Ok(false);
        }
        let mut b = [0u8; 64];
        let b = &mut b[..m.len()];
        self.fill(i, b)?;
        Ok(b == m)
    }

    /// How many times `pat` starts in `range`.
    fn count(&mut self, range: Range<u64>, pat: &[u8]) -> R<u64> {
        let mut buf = std::mem::take(&mut self.scratch);
        let n = self.count_with(range, pat, &mut buf);
        self.scratch = buf;
        n
    }

    fn count_with(&mut self, range: Range<u64>, pat: &[u8], buf: &mut Vec<u8>) -> R<u64> {
        let k = pat.len() as u64;
        let (mut at, mut want, mut n) = (range.start, FIRST_READ.max(pat.len()), 0);
        while at + k <= range.end {
            let take = (range.end - at).min(want as u64) as usize;
            let chunk = self.scratch_fill(buf, at, take)?;
            n += chunk.windows(pat.len()).filter(|w| *w == pat).count() as u64;
            // The next read starts where the next uncounted match could.
            at += take as u64 + 1 - k;
            want = (want * 2).min(WINDOW);
        }
        Ok(n)
    }

    /// Whether `pat` occurs in `range`, ASCII case ignored.
    fn holds_ci(&mut self, range: Range<u64>, pat: &[u8]) -> R<bool> {
        let mut buf = std::mem::take(&mut self.scratch);
        let found = self.holds_with(range, pat, true, &mut buf);
        self.scratch = buf;
        found
    }

    /// Whether `pat` occurs in `range`, byte for byte.
    fn holds(&mut self, range: Range<u64>, pat: &[u8]) -> R<bool> {
        let mut buf = std::mem::take(&mut self.scratch);
        let found = self.holds_with(range, pat, false, &mut buf);
        self.scratch = buf;
        found
    }

    fn holds_with(&mut self, range: Range<u64>, pat: &[u8], ci: bool, buf: &mut Vec<u8>) -> R<bool> {
        let k = pat.len() as u64;
        let mut want = FIRST_READ.max(pat.len());
        let mut at = range.start;
        while at + k <= range.end {
            let take = (range.end - at).min(want as u64) as usize;
            let buf = self.scratch_fill(buf, at, take)?;
            if buf.windows(pat.len()).any(|w| if ci { w.eq_ignore_ascii_case(pat) } else { w == pat }) {
                return Ok(true);
            }
            // The next read starts where a match could still begin.
            at += (take as u64 + 1).saturating_sub(k).max(1);
            want = (want * 2).min(WINDOW);
        }
        Ok(false)
    }

    /// `n` bytes from `at` in `buf`, grown only as far as a read has needed.
    fn scratch_fill<'b>(&mut self, buf: &'b mut Vec<u8>, at: u64, n: usize) -> R<&'b [u8]> {
        if buf.len() < n {
            buf.resize(n, 0);
        }
        self.fill(at, &mut buf[..n])?;
        Ok(&buf[..n])
    }

    fn put(&mut self, start: u64, end: u64, fill: Fill) -> R<()> {
        if start >= end {
            return Ok(());
        }
        let hit: Vec<u64> =
            self.edits.range(..end).rev().take_while(|(_, e)| e.end > start).map(|(k, _)| *k).collect();
        for k in hit {
            let Some(e) = self.edits.remove(&k) else { continue };
            let part = |a: u64, b: u64| match &e.fill {
                Fill::Zero => Fill::Zero,
                Fill::Bytes(v) => Fill::Bytes(v[(a - k) as usize..(b - k) as usize].to_vec()),
            };
            if k < start {
                self.edits.insert(k, Edit { end: start, fill: part(k, start) });
            }
            if e.end > end {
                self.edits.insert(end, Edit { end: e.end, fill: part(end, e.end) });
            }
        }
        let (mut s, mut t) = (start, end);
        if matches!(fill, Fill::Zero) {
            if let Some((&k, e)) = self.edits.range(..s).next_back()
                && e.end == s
                && matches!(e.fill, Fill::Zero)
            {
                self.edits.remove(&k);
                s = k;
            }
            if let Some(e) = self.edits.get(&t)
                && matches!(e.fill, Fill::Zero)
            {
                let after = e.end;
                self.edits.remove(&t);
                t = after;
            }
        }
        self.edits.insert(s, Edit { end: t, fill });
        if self.edits.len() > MAX_HELD {
            return Err(cap("edits"));
        }
        Ok(())
    }

    /// Charges `n` bytes of samples or extents to zero against the file's
    /// budget. Honest ones never overlap, so they cover the file at most once;
    /// ones laid over each other could ask for terabytes (HOL-SEC-269). Twice
    /// the file is an odd but honest file's slack, as the strip allows.
    fn charge(&mut self, n: u64) -> R<()> {
        self.budget = self.budget.checked_sub(n).ok_or("the metadata to remove overlaps itself")?;
        Ok(())
    }

    fn zero(&mut self, r: Range<u64>) -> R<()> {
        if r.start > r.end || r.end > self.len {
            return Err("range outside the file".into());
        }
        self.put(r.start, r.end, Fill::Zero)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> R<()> {
        let end = at + bytes.len() as u64;
        if end > self.len {
            return Err("range outside the file".into());
        }
        self.put(at, end, Fill::Bytes(bytes.to_vec()))
    }

    /// The planned edits as a plan that keeps every byte's position.
    fn in_place(&mut self) -> R<Vec<Piece>> {
        let mut out = Vec::with_capacity(2 * self.edits.len() + 1);
        let mut at = 0;
        for (s, e) in std::mem::take(&mut self.edits) {
            if s > at {
                out.push(Piece::Copy(at..s));
            }
            out.push(match e.fill {
                Fill::Zero => Piece::Zero(e.end - s),
                Fill::Bytes(b) => Piece::Lit(b),
            });
            at = e.end;
        }
        if at < self.len {
            out.push(Piece::Copy(at..self.len));
        }
        Ok(out)
    }

    /// The first bytes of the file, up to 12, and how many there are.
    fn head(&mut self) -> R<([u8; 12], usize)> {
        let n = self.len.min(12) as usize;
        let mut b = [0u8; 12];
        self.fill(0, &mut b[..n])?;
        Ok((b, n))
    }
}

// ── dispatch ────────────────────────────────────────────────────────────────

/// A video, told apart by its bytes: the name is only the sender's label.
fn strip_video(d: &mut Doc) -> R<()> {
    let (head, n) = d.head()?;
    if n >= 4 && head[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        strip_matroska(d)
    } else if n >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"AVI " {
        strip_avi(d)
    } else {
        strip_isobmff_video(d)
    }
}

// ── ISO base media (mp4, mov, m4v) ──────────────────────────────────────────

#[derive(Clone, Copy)]
struct Bx {
    start: u64,
    /// End of the size, type and large-size fields.
    fields: u64,
    /// Start of the payload, past a `uuid` box's user type.
    body: u64,
    end: u64,
    kind: [u8; 4],
}

/// The boxes in `range`, every one checked; only those of the `all` kinds are
/// listed, and only the first of the `once` kinds (all a caller finds). The inner
/// error is a box that does not parse; the outer one the list's cap.
fn try_boxes(d: &mut Doc, range: Range<u64>, top: bool, all: &[&[u8; 4]], once: &[&[u8; 4]]) -> R<R<Vec<Bx>>> {
    let mut out: Vec<Bx> = Vec::new();
    let mut seen = 0u32;
    let mut i = range.start;
    loop {
        let b = match next_box(d, i, range.end, top) {
            Ok(Some(b)) => b,
            Ok(None) => return Ok(Ok(out)),
            Err(e) => return Ok(Err(e)),
        };
        let first_of = once.iter().position(|k| **k == b.kind).map(|p| 1u32 << p).filter(|bit| seen & bit == 0);
        if all.contains(&&b.kind) || first_of.is_some() {
            seen |= first_of.unwrap_or(0);
            if out.len() >= MAX_HELD {
                return Err(cap("boxes"));
            }
            out.push(b);
        }
        i = b.end;
    }
}

/// [`try_boxes`] where a box that does not parse refuses the file.
fn boxes(d: &mut Doc, range: Range<u64>, top: bool, all: &[&[u8; 4]], once: &[&[u8; 4]]) -> R<Vec<Bx>> {
    try_boxes(d, range, top, all, once)?
}

/// The box at `i` in a range ending at `end`, checked; None at the end.
fn next_box(d: &mut Doc, i: u64, end: u64, top: bool) -> R<Option<Bx>> {
    if i >= end {
        return Ok(None);
    }
    let left = end - i;
    if left < 8 {
        // Some writers pad the file's tail with a few zero bytes.
        let mut tail = [0u8; 8];
        if top {
            d.fill(i, &mut tail[..left as usize])?;
            if tail[..left as usize].iter().all(|b| *b == 0) {
                return Ok(None);
            }
        }
        return Err("truncated box header".into());
    }
    let kind: [u8; 4] = d.arr(i + 4)?;
    let (size, fields) = match d.be32(i)? {
        0 => (left, 8),
        1 => (d.be_sized(i + 8, 8)?, 16),
        s => (s as u64, 8),
    };
    let body = fields + if &kind == b"uuid" { 16 } else { 0 };
    if size < body || size > left {
        return Err(format!("box {} overruns its parent", String::from_utf8_lossy(&kind)));
    }
    Ok(Some(Bx { start: i, fields: i + fields, body: i + body, end: i + size, kind }))
}

/// The top-level box at `i` as the source holds it: the strip lists those boxes
/// before it changes a byte and walks them where that list put them, and a list of
/// every one would cap files it cleans.
fn raw_box(d: &mut Doc, i: u64) -> R<Option<Bx>> {
    let len = d.len;
    let mut raw = Doc::new(&mut *d.src, len);
    let b = next_box(&mut raw, i, len, true);
    if let Some(e) = raw.io.take() {
        d.io.get_or_insert(e);
    }
    b
}

fn find<'a>(list: &'a [Bx], kind: &[u8; 4]) -> Option<&'a Bx> {
    list.iter().find(|b| &b.kind == kind)
}

/// Turns a box into `free` padding of the same size.
fn to_free(d: &mut Doc, b: &Bx) -> R<()> {
    d.write(b.start + 4, b"free")?;
    d.zero(b.fields..b.end)
}

/// Zeroes the creation and modification times of an `mvhd`, `tkhd` or `mdhd`.
fn zero_times(d: &mut Doc, b: &Bx) -> R<()> {
    let span = time_span(d, b)?;
    d.zero(span)
}

/// Where an `mvhd`, `tkhd` or `mdhd` keeps its creation and modification times.
fn time_span(d: &mut Doc, b: &Bx) -> R<Range<u64>> {
    let version = d.byte(b.body).map_err(|_| "empty header box")?;
    let span = if version == 1 { 16 } else { 8 };
    if b.body + 4 + span > b.end {
        return Err("header box too short".into());
    }
    Ok(b.body + 4..b.body + 4 + span)
}

/// How an Insta360 file ends: a trailer of records (GPS, serial number,
/// firmware) after the last box, which no walk here reads.
const INSTA360_TRAILER: &[u8] = b"8db42d694ccc418790edff439fe026bf";

fn strip_isobmff_video(d: &mut Doc) -> R<()> {
    let n = INSTA360_TRAILER.len() as u64;
    if d.len >= n && d.at(d.len - n, INSTA360_TRAILER)? {
        return Err("an Insta360 trailer this cannot clean".into());
    }
    strip_movie(d)
}

/// Strips a movie laid out from the start of the file, charging what it zeroes to
/// the file's budget.
fn strip_movie(d: &mut Doc) -> R<()> {
    // Every top-level box parses before any byte changes.
    let top = boxes(d, 0..d.len, true, &[], &[b"moov", b"moof"])?;
    // A fragmented file keeps most samples in `moof` runs, which
    // `strip_fragments` walks for the timed-metadata tracks.
    let fragmented = find(&top, b"moof").is_some();
    let fragments = fragment_tracks(d, find(&top, b"moov").copied(), fragmented)?;
    let mut saw_moov = false;
    let mut i = 0;
    while let Some(b) = raw_box(d, i)? {
        i = b.end;
        match &b.kind {
            b"moov" => {
                saw_moov = true;
                strip_moov(d, &b, fragmented)?;
            }
            // Samsung's `sefd` holds the capture time and more (HOL-SEC-309); a
            // clip in a movie plays nowhere (HOL-SEC-310); `prft` holds a live encoder's
            // wall clock.
            b"uuid" | b"gps " | b"sefd" | b"mpvd" | b"prft" => to_free(d, &b)?,
            k if user_data(k) => free_meta(d, &b)?,
            _ => {}
        }
    }
    strip_fragments(d, &fragments)?;
    if saw_moov { Ok(()) } else { Err("no movie box".into()) }
}

/// Whether a track's handler marks timed metadata, where cameras keep a GPS
/// trace: `meta`, or Google's camera motion `camm` (HOL-SEC-306).
fn gps_track(handler: Option<[u8; 4]>) -> bool {
    matches!(handler, Some(h) if &h == b"meta" || &h == b"camm")
}

/// The tracks a fragmented movie's `moof` runs name, by id: (`trex` default
/// sample size, timed metadata). One lookup per track fragment, where a scan
/// of every track cost tracks times fragments.
type FragmentTracks = BTreeMap<u32, (Option<u32>, bool)>;

/// Reads, before anything is zeroed, which tracks of a fragmented movie are
/// timed metadata and the `trex` defaults that place their `moof` runs
/// (HOL-SEC-305). A movie without fragments, or without such a track, reads
/// nothing more.
fn fragment_tracks(d: &mut Doc, moov: Option<Bx>, fragmented: bool) -> R<FragmentTracks> {
    let mut tracks = FragmentTracks::new();
    let (Some(moov), true) = (moov, fragmented) else { return Ok(tracks) };
    // Every child parses before a track is read.
    let kids = boxes(d, moov.body..moov.end, false, &[], &[b"mvex"])?;
    let mut i = moov.body;
    while let Some(trak) = next_box(d, i, moov.end, false)? {
        i = trak.end;
        if &trak.kind != b"trak" {
            continue;
        }
        let tk = boxes(d, trak.body..trak.end, false, &[], &[b"tkhd", b"mdia"])?;
        let meta = match find(&tk, b"mdia").copied() {
            Some(mdia) => {
                let mk = boxes(d, mdia.body..mdia.end, false, &[], &[b"hdlr"])?;
                match find(&mk, b"hdlr") {
                    Some(h) => gps_track(d.get::<4>(h.body + 8)?),
                    None => false,
                }
            }
            None => false,
        };
        let id = match find(&tk, b"tkhd").copied() {
            Some(t) => match d.get::<1>(t.body)? {
                Some([v]) => {
                    let at = t.body + if v == 1 { 20 } else { 12 };
                    if at + 4 > t.end { None } else { d.get::<4>(at)?.map(u32::from_be_bytes) }
                }
                None => None,
            },
            None => None,
        };
        match id {
            // Two tracks giving one id: its runs are timed metadata if either is.
            Some(id) => tracks.entry(id).or_insert((None, false)).1 |= meta,
            // Its runs could not be told from another track's.
            None if meta => return Err("timed metadata track without an id".into()),
            None => {}
        }
        if tracks.len() > MAX_HELD {
            return Err(cap("tracks"));
        }
    }
    if !tracks.values().any(|t| t.1) {
        return Ok(FragmentTracks::new());
    }
    // A `trex` cut short, or an `mvex` that does not parse, gives no default:
    // only a run that needs one refuses the file.
    if let Some(mvex) = find(&kids, b"mvex").copied()
        && try_boxes(d, mvex.body..mvex.end, false, &[], &[])?.is_ok()
    {
        let mut i = mvex.body;
        while let Some(trex) = next_box(d, i, mvex.end, false)? {
            i = trex.end;
            if &trex.kind != b"trex" || trex.body + 24 > trex.end {
                continue;
            }
            let id = d.be32(trex.body + 4)?;
            if tracks.contains_key(&id) {
                let size = d.be32(trex.body + 16)?;
                tracks.entry(id).and_modify(|t| t.0 = Some(size));
            }
        }
    }
    Ok(tracks)
}

/// Zeroes the data every `moof` gives a timed-metadata track (HOL-SEC-305).
/// Each `moof`'s runs are all read before any of them is zeroed, as the strip
/// reads them from a copy.
fn strip_fragments(d: &mut Doc, tracks: &FragmentTracks) -> R<()> {
    if !tracks.values().any(|t| t.1) {
        return Ok(());
    }
    let mut i = 0;
    while let Some(b) = raw_box(d, i)? {
        i = b.end;
        if &b.kind == b"moof" {
            for r in fragment_runs(d, &b, tracks)? {
                d.charge(r.end - r.start)?;
                d.zero(r)?;
            }
        }
    }
    Ok(())
}

/// The file range of every run a timed-metadata track has in one `moof`. A
/// run's samples lie end to end, so a run is one range.
fn fragment_runs(d: &mut Doc, moof: &Bx, tracks: &FragmentTracks) -> R<Vec<Range<u64>>> {
    let mut out: Vec<Range<u64>> = Vec::new();
    // Where the previous track fragment's data ended, if it can be known.
    let mut prev_end = Some(moof.start);
    // Boxes are walked one at a time, never listed: a `moof` may hold as many
    // fragments and runs as its bytes allow.
    let mut t = moof.body;
    while let Some(traf) = next_box(d, t, moof.end, false)? {
        t = traf.end;
        if &traf.kind != b"traf" {
            continue;
        }
        // Its first `tfhd`; every child must parse.
        let mut tfhd = None;
        let mut k = traf.body;
        while let Some(b) = next_box(d, k, traf.end, false)? {
            k = b.end;
            if tfhd.is_none() && &b.kind == b"tfhd" {
                tfhd = Some(b);
            }
        }
        let tfhd = tfhd.ok_or("track fragment without tfhd")?;
        if tfhd.body + 8 > tfhd.end {
            return Err("tfhd too short".into());
        }
        let flags = d.be32(tfhd.body)? & 0x00FF_FFFF;
        let id = d.be32(tfhd.body + 4)?;
        let mut p = tfhd.body + 8;
        let mut field = |d: &mut Doc, n: u64| -> R<u64> {
            if p + n > tfhd.end {
                return Err("tfhd too short".into());
            }
            p += n;
            d.be_sized(p - n, n)
        };
        let base_offset = if flags & 0x01 != 0 { Some(field(d, 8)?) } else { None };
        if flags & 0x02 != 0 {
            field(d, 4)?;
        }
        if flags & 0x08 != 0 {
            field(d, 4)?;
        }
        let tfhd_size = if flags & 0x10 != 0 { Some(field(d, 4)?) } else { None };
        let (trex_size, meta) = tracks.get(&id).copied().unwrap_or((None, false));
        let base = match base_offset {
            Some(b) => Some(b),
            None if flags & 0x02_0000 != 0 => Some(moof.start),
            None => prev_end,
        };
        let mut next = base;
        let mut k = traf.body;
        while let Some(trun) = next_box(d, k, traf.end, false)? {
            k = trun.end;
            if &trun.kind != b"trun" {
                continue;
            }
            if trun.body + 8 > trun.end {
                return Err("trun too short".into());
            }
            let tflags = d.be32(trun.body)? & 0x00FF_FFFF;
            let count = d.be32(trun.body + 4)? as u64;
            let mut q = trun.body + 8;
            let offset = if tflags & 0x001 != 0 { Some(i64::from(d.be32(q)? as i32)) } else { None };
            q += 4 * (tflags & 0x001) as u64 + if tflags & 0x004 != 0 { 4 } else { 0 };
            let record = 4 * (tflags & 0xF00).count_ones() as u64;
            if q > trun.end || (record > 0 && count > (trun.end - q) / record) {
                return Err("trun longer than its box".into());
            }
            let start = match offset {
                Some(off) => base.and_then(|b| b.checked_add_signed(off)),
                None => next,
            };
            let total = if tflags & 0x200 != 0 {
                // The size follows the duration when a record has both.
                let size_at = q + if tflags & 0x100 != 0 { 4 } else { 0 };
                let mut sum = 0u64;
                for k in 0..count {
                    sum = sum.checked_add(u64::from(d.be32(size_at + k * record)?)).ok_or("run past the file")?;
                }
                Some(sum)
            } else {
                tfhd_size.or(trex_size.map(u64::from)).map(|s| count.saturating_mul(s))
            };
            next = start.zip(total).and_then(|(s, t)| s.checked_add(t));
            if meta {
                let (s, e) = start.zip(next).ok_or("timed metadata run whose place is unknown")?;
                match out.last_mut() {
                    Some(last) if last.end == s => last.end = e,
                    _ => {
                        if out.len() >= MAX_HELD {
                            return Err(cap("runs"));
                        }
                        out.push(s..e);
                    }
                }
            }
        }
        prev_end = next;
    }
    Ok(out)
}

fn strip_moov(d: &mut Doc, moov: &Bx, fragmented: bool) -> R<()> {
    let kinds: &[&[u8; 4]] = &[b"mvhd", b"trak", b"udta", b"meta", b"meco", b"uuid", b"gps ", b"sefd"];
    for b in boxes(d, moov.body..moov.end, false, kinds, &[])? {
        match &b.kind {
            b"mvhd" => zero_times(d, &b)?,
            b"trak" => strip_trak(d, &b, fragmented)?,
            // A dashcam's `gps ` box holds its GPS log or an index to it
            // (HOL-SEC-306).
            b"uuid" | b"gps " | b"sefd" => to_free(d, &b)?,
            k if user_data(k) => free_meta(d, &b)?,
            _ => {}
        }
    }
    Ok(())
}

/// A movie's user data (`udta`), item list (`meta`) or additional item lists
/// (`meco`): what a video plays never reads them.
fn user_data(kind: &[u8; 4]) -> bool {
    matches!(kind, b"udta" | b"meta" | b"meco")
}

/// Frees a movie's `udta`, `meta` or `meco` box, first zeroing the Exif and XMP
/// items that it, or a `meta` directly inside it, names (HOL-SEC-310). A box
/// naming an item list (`iinf`) this does not read refuses the file.
fn free_meta(d: &mut Doc, b: &Bx) -> R<()> {
    let lists = d.count(b.start..b.end, b"iinf")?;
    let mut read = 0;
    if &b.kind == b"meta" {
        read += strip_meta_items(d, b)?;
    } else if let Ok(kids) = try_boxes(d, b.body..b.end, true, &[b"meta"], &[])? {
        // `top`: QuickTime ends a `udta` with a 32-bit zero.
        for m in &kids {
            read += strip_meta_items(d, m)?;
        }
    }
    if lists > read {
        return Err("an item list the movie walk does not read".into());
    }
    to_free(d, b)
}

/// Zeroes the items of a `meta` read as ISO writes it (version and flags first)
/// or as QuickTime does (boxes at once), and counts the item lists it read: 0
/// when neither layout parses to one.
fn strip_meta_items(d: &mut Doc, m: &Bx) -> R<u64> {
    for from in [m.body + 4, m.body] {
        if let Ok(items) = item_boxes(d, from.min(m.end)..m.end)?
            && let Some(iinf) = items.iinf
        {
            strip_items(d, &items, &iinf)?;
            return Ok(1);
        }
    }
    Ok(0)
}

/// What a `meta` box's children hold for its items: the first item list, table and
/// data box, and whether a second list or table follows.
#[derive(Default)]
struct ItemBoxes {
    iinf: Option<Bx>,
    iloc: Option<Bx>,
    idat: Option<Bx>,
    second: bool,
}

/// The item boxes among the boxes in `range`; the inner error is one that does not
/// parse.
fn item_boxes(d: &mut Doc, range: Range<u64>) -> R<R<ItemBoxes>> {
    let mut out = ItemBoxes::default();
    let mut i = range.start;
    loop {
        let b = match next_box(d, i, range.end, false) {
            Ok(Some(b)) => b,
            Ok(None) => return Ok(Ok(out)),
            Err(e) => return Ok(Err(e)),
        };
        i = b.end;
        let slot = match &b.kind {
            b"iinf" => &mut out.iinf,
            b"iloc" => &mut out.iloc,
            b"idat" => {
                out.idat.get_or_insert(b);
                continue;
            }
            _ => continue,
        };
        if slot.is_some() {
            out.second = true;
        } else {
            *slot = Some(b);
        }
    }
}

/// Zeroes the Exif and XMP items an item list names, wherever their extents
/// lie. Its table is read only inside its `iloc`.
fn strip_items(d: &mut Doc, items: &ItemBoxes, iinf: &Bx) -> R<()> {
    // A second list or table is read by no one here: its items would leave.
    if items.second {
        return Err("a second item table".into());
    }
    let targets = metadata_items(d, iinf)?;
    if targets.is_empty() {
        return Ok(());
    }
    let iloc = items.iloc.ok_or("metadata items without locations")?;
    // Every extent is charged and placed before any is zeroed: the zeroing may
    // reach the table itself (HOL-SEC-269).
    for r in item_extents(d, &iloc, items.idat.map(|b| b.body), &targets)? {
        d.zero(r)?;
    }
    Ok(())
}

/// Ids of the items holding Exif or XMP, sorted, each once. A version 0 or 1
/// entry names only a content type, so XMP there is told by it alone.
fn metadata_items(d: &mut Doc, iinf: &Bx) -> R<Vec<u32>> {
    let version = d.byte(iinf.body).map_err(|_| "empty iinf")?;
    let first = iinf.body + 4 + if version == 0 { 2 } else { 4 };
    let mut out = Vec::new();
    let mut i = first;
    while let Some(infe) = next_box(d, i, iinf.end, false)? {
        i = infe.end;
        if &infe.kind != b"infe" {
            continue;
        }
        let v = d.byte(infe.body).map_err(|_| "empty infe")?;
        let (id, item_type, rest) = if v < 2 {
            (d.be16(infe.body + 4)? as u32, *b"mime", (infe.body + 8).min(infe.end))
        } else {
            let (id, after_id) =
                if v == 2 { (d.be16(infe.body + 4)? as u32, infe.body + 6) } else { (d.be32(infe.body + 4)?, infe.body + 8) };
            let item_type = d.get::<4>(after_id + 2)?.ok_or("truncated infe")?;
            (id, item_type, (after_id + 6).min(infe.end))
        };
        let is_xmp = &item_type == b"mime" && d.holds_ci(rest..infe.end, b"rdf+xml")?;
        if &item_type == b"Exif" || is_xmp {
            if out.len() >= MAX_HELD {
                return Err(cap("items"));
            }
            out.push(id);
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// File ranges of the given items' data, from an `iloc` read only inside its
/// own box: a movie may hold many lists, and each read on to the file's end.
/// `ids` is sorted; `idat` is where an `idat` box's payload starts.
fn item_extents(d: &mut Doc, iloc: &Bx, idat: Option<u64>, ids: &[u32]) -> R<Vec<Range<u64>>> {
    let lim = iloc.end;
    let field = |d: &mut Doc, at: u64, n: u64| -> R<u64> {
        if at.checked_add(n).is_none_or(|e| e > lim) {
            return Err("truncated".into());
        }
        d.be_sized(at, n)
    };
    let at = iloc.body;
    let version = field(d, at, 1).map_err(|_| "empty iloc")?;
    let sizes = field(d, at + 4, 1).map_err(|_| "truncated iloc")?;
    let more = field(d, at + 5, 1).map_err(|_| "truncated iloc")?;
    let (offset_size, length_size) = (sizes >> 4, sizes & 0x0F);
    let base_size = more >> 4;
    let index_size = if version >= 1 { more & 0x0F } else { 0 };
    if [offset_size, length_size, base_size, index_size].iter().any(|s| ![0, 4, 8].contains(s)) {
        return Err("iloc field size".into());
    }
    let mut i = at + 6;
    let count = if version < 2 {
        i += 2;
        field(d, i - 2, 2)?
    } else {
        i += 4;
        field(d, i - 4, 4)?
    };
    let mut located = vec![false; ids.len()];
    let mut out: Vec<Range<u64>> = Vec::new();
    for _ in 0..count {
        let id = if version < 2 {
            i += 2;
            field(d, i - 2, 2)? as u32
        } else {
            i += 4;
            field(d, i - 4, 4)? as u32
        };
        let method = if version >= 1 {
            i += 2;
            field(d, i - 2, 2)? & 0x0F
        } else {
            0
        };
        i += 2; // data_reference_index
        let base = field(d, i, base_size)?;
        i += base_size;
        let extents = field(d, i, 2)?;
        i += 2;
        let wanted = ids.binary_search(&id).ok();
        if let Some(k) = wanted {
            located[k] = true;
        }
        // An extent with no fields takes no bytes, so an item may list 65535 of
        // them for free; each reads as offset 0, length 0 (HOL-SEC-269).
        if index_size + offset_size + length_size == 0 {
            if wanted.is_some() && extents > 0 {
                return Err("metadata item runs to the end of the file".into());
            }
            continue;
        }
        for _ in 0..extents {
            i += index_size;
            let off = field(d, i, offset_size)?;
            i += offset_size;
            let len = field(d, i, length_size)?;
            i += length_size;
            if wanted.is_none() {
                continue;
            }
            if len == 0 {
                return Err("metadata item runs to the end of the file".into());
            }
            let origin = match method {
                0 => 0u64,
                1 => idat.ok_or("idat item without idat")?,
                _ => return Err("metadata item built from other items".into()),
            };
            let start = origin.checked_add(base).and_then(|s| s.checked_add(off)).ok_or("extent overflow")?;
            let end = start.checked_add(len).filter(|e| *e <= d.len).ok_or("extent past the file")?;
            d.charge(len)?;
            match out.last_mut() {
                Some(last) if last.end == start => last.end = end,
                _ => {
                    if out.len() >= MAX_HELD {
                        return Err(cap("extents"));
                    }
                    out.push(start..end);
                }
            }
        }
    }
    // An item no entry places keeps its bytes wherever they are.
    if located.contains(&false) {
        return Err("a metadata item without a location".into());
    }
    Ok(out)
}

fn strip_trak(d: &mut Doc, trak: &Bx, fragmented: bool) -> R<()> {
    let kids = boxes(d, trak.body..trak.end, false, &[b"tkhd", b"uuid", b"udta", b"meta", b"meco"], &[b"mdia"])?;
    if let Some(mdia) = find(&kids, b"mdia").copied() {
        let mkids = boxes(d, mdia.body..mdia.end, false, &[b"udta", b"meta", b"meco"], &[b"hdlr", b"mdhd", b"minf"])?;
        let handler = match find(&mkids, b"hdlr") {
            Some(h) => d.get::<4>(h.body + 8)?,
            None => None,
        };
        // A timed-metadata track is where action cameras and phones keep a GPS
        // trace: its samples go, and the whole track unless `moof` runs name
        // it. A fragmented file may still list samples in the track's own
        // tables, as ffmpeg's first fragment does (HOL-SEC-305).
        if gps_track(handler) {
            if !fragmented || lists_samples(d, &mkids)? {
                for r in sample_ranges(d, &mkids)? {
                    d.zero(r)?;
                }
            }
            if !fragmented {
                for b in kids.iter().chain(&mkids).filter(|b| user_data(&b.kind)) {
                    free_meta(d, b)?;
                }
                return to_free(d, trak);
            }
        }
        if let Some(mdhd) = find(&mkids, b"mdhd") {
            zero_times(d, mdhd)?;
        }
        for b in mkids.iter().filter(|b| user_data(&b.kind)) {
            free_meta(d, b)?;
        }
    }
    for b in &kids {
        match &b.kind {
            b"tkhd" => zero_times(d, b)?,
            b"uuid" => to_free(d, b)?,
            k if user_data(k) => free_meta(d, b)?,
            _ => {}
        }
    }
    Ok(())
}

/// Whether a track's `mdia` holds a `minf` with an `stbl`.
fn lists_samples(d: &mut Doc, mdia_kids: &[Bx]) -> R<bool> {
    let Some(minf) = find(mdia_kids, b"minf").copied() else { return Ok(false) };
    Ok(find(&boxes(d, minf.body..minf.end, false, &[], &[b"stbl"])?, b"stbl").is_some())
}

/// Where a track's samples sit in the file, from its sample tables; touching
/// ranges come back merged. Tables are read where they lie, never copied.
fn sample_ranges(d: &mut Doc, mdia_kids: &[Bx]) -> R<Vec<Range<u64>>> {
    let len = d.len;
    let minf = *find(mdia_kids, b"minf").ok_or("track without minf")?;
    let minf_kids = boxes(d, minf.body..minf.end, false, &[], &[b"stbl"])?;
    let stbl = *find(&minf_kids, b"stbl").ok_or("track without stbl")?;
    let st = boxes(d, stbl.body..stbl.end, false, &[], &[b"stsz", b"stsc", b"stco", b"co64"])?;

    // Each table must lie whole inside its own box before any sample is placed.
    let stsz = *find(&st, b"stsz").ok_or("track without stsz")?;
    let fixed = d.be32(stsz.body + 4)?;
    let count = d.be32(stsz.body + 8)? as u64;
    if count > len {
        return Err("sample count past the file".into());
    }
    if fixed == 0 {
        table_fits(&stsz, stsz.body + 12, 4, count)?;
    }

    let stsc = *find(&st, b"stsc").ok_or("track without stsc")?;
    let runs = d.be32(stsc.body + 4)? as u64;
    if runs > len {
        return Err("chunk runs past the file".into());
    }
    table_fits(&stsc, stsc.body + 8, 12, runs)?;

    let (co, wide) = match find(&st, b"stco") {
        Some(co) => (*co, false),
        None => (*find(&st, b"co64").ok_or("track without chunk offsets")?, true),
    };
    let chunks = d.be32(co.body + 4)? as u64;
    if chunks > len {
        return Err("chunk count past the file".into());
    }
    let width = if wide { 8 } else { 4 };
    table_fits(&co, co.body + 8, width, chunks)?;

    let mut out: Vec<Range<u64>> = Vec::new();
    let mut sample = 0u64;
    for k in 0..runs {
        let first = d.be32(stsc.body + 8 + 12 * k)?;
        let per_chunk = d.be32(stsc.body + 12 + 12 * k)?;
        if first == 0 {
            return Err("chunk numbers start at one".into());
        }
        let last = if k + 1 < runs { d.be32(stsc.body + 8 + 12 * (k + 1))?.saturating_sub(1) } else { chunks as u32 };
        if per_chunk == 0 {
            // Runs may name the same chunks again, so walking an empty one
            // would cost runs times chunks; it only has to name chunks the
            // offset table holds (HOL-SEC-269).
            if first <= last && last as u64 > chunks {
                return Err("chunk past the offset table".into());
            }
            continue;
        }
        for chunk in first..=last {
            if chunk as u64 > chunks {
                return Err("chunk past the offset table".into());
            }
            let slot = co.body + 8 + width * (chunk as u64 - 1);
            let mut at = if wide { d.be_sized(slot, 8)? } else { d.be32(slot)? as u64 };
            for _ in 0..per_chunk {
                if sample >= count {
                    return Ok(out);
                }
                let n = if fixed != 0 { fixed as u64 } else { d.be32(stsz.body + 12 + 4 * sample)? as u64 };
                sample += 1;
                let end = at.checked_add(n).filter(|e| *e <= len).ok_or("sample past the file")?;
                d.charge(n)?;
                match out.last_mut() {
                    Some(last) if last.end == at => last.end = end,
                    _ if at == end => {}
                    _ => {
                        if out.len() >= MAX_HELD {
                            return Err(cap("sample ranges"));
                        }
                        out.push(at..end);
                    }
                }
                at = end;
            }
        }
    }
    Ok(out)
}

/// `n` entries of `width` bytes from `from` lie inside the table's own box: a
/// count reaching further read other boxes' bytes again for every track
/// (HOL-SEC-302).
fn table_fits(b: &Bx, from: u64, width: u64, n: u64) -> R<()> {
    if n > b.end.saturating_sub(from) / width {
        return Err(format!("{} table runs past its box", String::from_utf8_lossy(&b.kind)));
    }
    Ok(())
}

// ── Matroska and WebM ───────────────────────────────────────────────────────

const EBML_HEADER: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const CLUSTER: u32 = 0x1F43_B675;
const INFO: u32 = 0x1549_A966;
const TAGS: u32 = 0x1254_C367;
const DATE_UTC: u32 = 0x4461;
const TITLE: u32 = 0x7BA9;
const ATTACHMENTS: u32 = 0x1941_A469;
const CHAPTERS: u32 = 0x1043_A770;
const ATTACHED_FILE: u32 = 0x61A7;
const FILE_NAME: u32 = 0x466E;
const FILE_MEDIA_TYPE: u32 = 0x4660;
const CRC_32: u32 = 0xBF;
/// Elements that sit directly in a Segment, so one of them ends an
/// unknown-size Cluster.
const SEGMENT_LEVEL: &[u32] =
    &[0x114D_9B74, INFO, 0x1654_AE6B, CLUSTER, 0x1C53_BB6B, ATTACHMENTS, CHAPTERS, TAGS];

fn element_id(d: &mut Doc, i: u64) -> R<(u32, u64)> {
    let b = d.byte(i).map_err(|_| "truncated element")?;
    let len = b.leading_zeros() as u64 + 1;
    if len > 4 {
        return Err("element id too long".into());
    }
    let mut raw = [0u8; 4];
    d.fill(i, &mut raw[..len as usize]).map_err(|_| "truncated element id")?;
    Ok((raw[..len as usize].iter().fold(0u32, |v, x| (v << 8) | *x as u32), len))
}

/// An element size: its value, its width, and whether it is the "unknown" marker.
fn element_size(d: &mut Doc, i: u64) -> R<(u64, u64, bool)> {
    let b = d.byte(i).map_err(|_| "truncated size")?;
    let len = b.leading_zeros() as u64 + 1;
    if len > 8 {
        return Err("element size too long".into());
    }
    let mut raw = [0u8; 8];
    let raw = &mut raw[..len as usize];
    d.fill(i, raw).map_err(|_| "truncated size")?;
    let first = if len == 8 { 0 } else { (raw[0] as u64) & ((1u64 << (8 - len)) - 1) };
    let v = raw[1..].iter().fold(first, |v, x| (v << 8) | *x as u64);
    Ok((v, len, v == (1u64 << (7 * len)) - 1))
}

/// Header of the element at `i`: id, payload start, and payload end (None for
/// an unknown size).
fn element(d: &mut Doc, i: u64, limit: u64) -> R<(u32, u64, Option<u64>)> {
    let (id, il) = element_id(d, i)?;
    let (size, sl, unknown) = element_size(d, i + il)?;
    let body = i + il + sl;
    if unknown {
        return Ok((id, body, None));
    }
    let end = body.checked_add(size).filter(|e| *e <= limit).ok_or("element overruns its parent")?;
    Ok((id, body, Some(end)))
}

/// Overwrites an element with a Void element of the same length.
fn void(d: &mut Doc, start: u64, end: u64) -> R<()> {
    let width = (end - start - 1).min(8);
    let payload = end - start - 1 - width;
    let mut head = vec![0xEC];
    for k in 0..width {
        head.push((payload >> (8 * (width - 1 - k))) as u8);
    }
    head[1] |= 1u8 << (8 - width);
    d.write(start, &head)?;
    d.zero(start + 1 + width..end)
}

fn strip_matroska(d: &mut Doc) -> R<()> {
    let (id, _, end) = element(d, 0, d.len)?;
    if id != EBML_HEADER {
        return Err("no EBML header".into());
    }
    let mut i = end.ok_or("EBML header of unknown size")?;
    let mut saw_segment = false;
    while i < d.len {
        let (id, body, end) = element(d, i, d.len)?;
        let end = end.unwrap_or(d.len);
        if id == SEGMENT {
            saw_segment = true;
            strip_segment(d, body, end)?;
        }
        i = end;
    }
    if saw_segment { Ok(()) } else { Err("no segment".into()) }
}

fn strip_segment(d: &mut Doc, from: u64, to: u64) -> R<()> {
    let mut i = from;
    while i < to {
        let (id, body, end) = element(d, i, to)?;
        let end = match end {
            Some(e) => e,
            None if id == CLUSTER => cluster_end(d, body, to)?,
            None => return Err("element of unknown size".into()),
        };
        match id {
            TAGS => void(d, i, end)?,
            ATTACHMENTS => strip_attachments(d, body, end)?,
            INFO => {
                let mut k = body;
                while k < end {
                    let (child, _, child_end) = element(d, k, end)?;
                    let child_end = child_end.ok_or("info child of unknown size")?;
                    if child == DATE_UTC || child == TITLE {
                        void(d, k, child_end)?;
                    }
                    k = child_end;
                }
            }
            _ => {}
        }
        i = end;
    }
    Ok(())
}

/// Voids every attached file but a font: a picture keeps its own Exif
/// (HOL-SEC-306), and subtitles need their fonts, which hold no capture
/// details. Chapters stay too (Vitalik's call), titles and all. A CRC-32 of
/// the list goes once it no longer matches.
fn strip_attachments(d: &mut Doc, from: u64, to: u64) -> R<()> {
    let mut voided = false;
    let mut k = from;
    while k < to {
        let (id, body, end) = element(d, k, to)?;
        let end = end.ok_or("attachment of unknown size")?;
        if id == ATTACHED_FILE && !is_font(d, body, end)? {
            void(d, k, end)?;
            voided = true;
        }
        k = end;
    }
    let mut k = from;
    while voided && k < to {
        let (id, _, end) = element(d, k, to)?;
        let end = end.ok_or("attachment of unknown size")?;
        if id == CRC_32 {
            void(d, k, end)?;
        }
        k = end;
    }
    Ok(())
}

/// Media types Matroska and players take for a font, besides `font/*`.
const FONT_TYPES: &[&[u8]] = &[
    b"application/x-truetype-font",
    b"application/x-font-ttf",
    b"application/x-font-otf",
    b"application/x-font-opentype",
    b"application/x-font",
    b"application/vnd.ms-opentype",
    b"application/font-sfnt",
    b"application/font-woff",
];
const FONT_NAMES: &[&[u8]] = &[b".ttf", b".otf", b".ttc", b".otc", b".woff", b".woff2"];

/// Whether an attached file is a font: by its media type, or by its name
/// when the type says nothing (none, or `application/octet-stream`). A file
/// typed as anything else is not one, whatever its name.
fn is_font(d: &mut Doc, from: u64, to: u64) -> R<bool> {
    let (mut name, mut mime) = (None, None);
    let mut k = from;
    while k < to {
        let (id, body, end) = element(d, k, to)?;
        let end = end.ok_or("attached file part of unknown size")?;
        match id {
            // An EBML string may be padded with zero bytes.
            FILE_NAME if name.is_none() => name = Some(ends(d, body, end, b"\0")?),
            FILE_MEDIA_TYPE if mime.is_none() => mime = Some(ends(d, body, end, b"\0;")?),
            _ => {}
        }
        k = end;
    }
    let (head, _, len) = mime.unwrap_or_default();
    let is = |t: &[u8]| len == t.len() as u64 && head.eq_ignore_ascii_case(t);
    if head.get(..5).is_some_and(|t| t.eq_ignore_ascii_case(b"font/")) || FONT_TYPES.iter().any(|t| is(t)) {
        return Ok(true);
    }
    let says_nothing = len == 0 || is(b"application/octet-stream");
    let (_, tail, len) = name.unwrap_or_default();
    Ok(says_nothing
        && FONT_NAMES.iter().any(|x| len >= x.len() as u64 && tail[tail.len() - x.len()..].eq_ignore_ascii_case(x)))
}

/// The string in `body..end` cut at the first of the `stop` bytes and
/// trimmed of ASCII whitespace: its first 64 bytes, its last 8 and its
/// length. Scanned, never copied whole: a crafted name may be huge.
fn ends(d: &mut Doc, body: u64, end: u64, stop: &[u8]) -> R<(Vec<u8>, Vec<u8>, u64)> {
    let mut buf = std::mem::take(&mut d.scratch);
    let found = ends_with(d, body, end, stop, &mut buf);
    d.scratch = buf;
    found
}

fn ends_with(d: &mut Doc, body: u64, end: u64, stop: &[u8], buf: &mut Vec<u8>) -> R<(Vec<u8>, Vec<u8>, u64)> {
    let (mut cut, mut want) = (body, FIRST_READ);
    while cut < end {
        let n = (end - cut).min(want as u64) as usize;
        let chunk = d.scratch_fill(buf, cut, n)?;
        if let Some(p) = chunk.iter().position(|b| stop.contains(b)) {
            cut += p as u64;
            break;
        }
        cut += n as u64;
        want = (want * 2).min(WINDOW);
    }
    let (mut s, mut want) = (body, FIRST_READ);
    while s < cut {
        let n = (cut - s).min(want as u64) as usize;
        let chunk = d.scratch_fill(buf, s, n)?;
        match chunk.iter().position(|b| !b.is_ascii_whitespace()) {
            Some(p) => {
                s += p as u64;
                break;
            }
            None => s += n as u64,
        }
        want = (want * 2).min(WINDOW);
    }
    let (mut e, mut want) = (cut, FIRST_READ);
    while e > s {
        let n = (e - s).min(want as u64) as usize;
        let chunk = d.scratch_fill(buf, e - n as u64, n)?;
        match chunk.iter().rposition(|b| !b.is_ascii_whitespace()) {
            Some(p) => {
                e = e - n as u64 + p as u64 + 1;
                break;
            }
            None => e -= n as u64,
        }
        want = (want * 2).min(WINDOW);
    }
    let mut head = vec![0u8; (e - s).min(64) as usize];
    d.fill(s, &mut head)?;
    let mut tail = vec![0u8; (e - s).min(8) as usize];
    d.fill(e - tail.len() as u64, &mut tail)?;
    Ok((head, tail, e - s))
}

/// Where a Cluster written without a size ends: at the next Segment-level
/// element, or at the end of the Segment.
fn cluster_end(d: &mut Doc, from: u64, to: u64) -> R<u64> {
    let mut i = from;
    while i < to {
        let (id, _) = element_id(d, i)?;
        if SEGMENT_LEVEL.contains(&id) {
            return Ok(i);
        }
        let (_, _, end) = element(d, i, to)?;
        i = end.ok_or("cluster child of unknown size")?;
    }
    Ok(to)
}

// ── AVI ─────────────────────────────────────────────────────────────────────

fn strip_avi(d: &mut Doc) -> R<()> {
    let end = 8u64.checked_add(d.le32(4)? as u64).filter(|e| *e <= d.len).ok_or("truncated RIFF")?;
    strip_riff_chunks(d, 12, end, 0)
}

/// Turns the INFO list and the capture date into JUNK chunks of the same size.
fn strip_riff_chunks(d: &mut Doc, from: u64, to: u64, depth: u32) -> R<()> {
    if depth > MAX_RIFF_DEPTH {
        return Err("header lists nested too deep".into());
    }
    let mut i = from;
    while i + 8 <= to {
        let len = d.le32(i + 4)? as u64;
        let end = (i + 8).checked_add(len).filter(|e| *e <= to).ok_or("chunk overruns its list")?;
        let tag: [u8; 4] = d.arr(i)?;
        let list = if &tag == b"LIST" { d.get::<4>(i + 8)? } else { None };
        if list == Some(*b"INFO") || &tag == b"IDIT" {
            d.write(i, b"JUNK")?;
            d.zero(i + 8..end)?;
        } else if list == Some(*b"hdrl") {
            strip_riff_chunks(d, i + 12, end, depth + 1)?;
        }
        i = (end + (len & 1)).min(to);
    }
    Ok(())
}


// ── a movie of sound (`media_strip::strip_sound`) ──────────────────────────

/// Strips a movie of sound of where and when it was recorded and on what, as
/// `media_strip::strip_sound` does: `©xyz` and `loci` freed, the `mdta` capture keys
/// blanked and their values freed, the date boxes, XMP packets and wall clocks freed, the
/// movie, track and media header times zeroed, its tags kept. A walk that fails refuses
/// the file (HOL-SEC-287); a recording cut short in its `mdat` keeps its bytes but its
/// dates only while it names no place.
fn strip_sound(d: &mut Doc) -> R<()> {
    let (found, dated, cut_short) = sound_places(d)?;
    if cut_short && !found.is_empty() {
        return Err("a recording cut short names a place".into());
    }
    for b in &found {
        if &b.kind == b"meta" {
            strip_capture_keys(d, b)?;
        } else {
            to_free(d, b)?;
        }
    }
    for b in &dated {
        if time_header(&b.kind) {
            zero_times(d, b)?;
        } else {
            to_free(d, b)?;
        }
    }
    if names_a_place(d)? {
        return Err("a location where the sound clean does not look".into());
    }
    Ok(())
}

/// Whether a cleaned movie of sound holds nothing [`strip_sound`] removes: no `©xyz` or
/// `loci` where its walk looks, no capture key left in a recorder's key list, no date box,
/// no header time, and no place where it does not look. A copy whose walk fails errs.
fn sound_left_clean(d: &mut Doc) -> R<bool> {
    let (found, dated, cut_short) = sound_places(d)?;
    if cut_short && !found.is_empty() {
        return Ok(false);
    }
    for b in &dated {
        if !time_header(&b.kind) {
            return Ok(false);
        }
        let span = time_span(d, b)?;
        if !all_zero(d, span)? {
            return Ok(false);
        }
    }
    for b in &found {
        if &b.kind != b"meta" {
            return Ok(false);
        }
        // Keys the strip blanked: their values must be gone too, or a plan made from one
        // reading streamed over another (review F1).
        let (mut left, mut blanked) = (false, Vec::new());
        let (count, ilst) = each_key(d, b, |d, (index, name), captured| {
            left |= captured;
            if !captured && name.start < name.end && all_zero(d, name)? {
                if blanked.len() >= MAX_HELD {
                    return Err(cap("keys"));
                }
                blanked.push(index);
            }
            Ok(())
        })?;
        if left {
            return Ok(false);
        }
        let Some(ilst) = ilst else { continue };
        let mut i = ilst.body;
        while let Some(item) = next_box(d, i, ilst.end, false)? {
            i = item.end;
            if &item.kind == b"free" {
                continue;
            }
            let index = u32::from_be_bytes(item.kind);
            // `blanked` rises with the index.
            if !(1..=count).contains(&index) || blanked.binary_search(&index).is_ok() {
                return Ok(false);
            }
        }
    }
    Ok(!names_a_place(d)?)
}

/// Whether every byte in `r` is zero.
fn all_zero(d: &mut Doc, r: Range<u64>) -> R<bool> {
    let mut buf = std::mem::take(&mut d.scratch);
    let mut zero = Ok(true);
    let mut at = r.start;
    while at < r.end && zero == Ok(true) {
        let n = (r.end - at).min(WINDOW as u64) as usize;
        zero = d.scratch_fill(&mut buf, at, n).map(|c| c.iter().all(|b| *b == 0));
        at += n as u64;
    }
    d.scratch = buf;
    zero
}

/// The `©xyz` and `loci` boxes and the `mdta` key lists of a movie of sound (user data at
/// the top level, in a `moov` and in its tracks), its `mvhd`, `tkhd` and `mdhd` headers
/// where `strip_moov` zeroes a video's times and the boxes freed for the date they hold,
/// read before any is changed, and whether its last box is an `mdat` cut short: the walk
/// never reads a sound's samples, so it is still whole. Every box the strip lists must
/// parse; which fails first does not matter, as any refuses the file.
fn sound_places(d: &mut Doc) -> R<(Vec<Bx>, Vec<Bx>, bool)> {
    let len = d.len;
    let mut walked = 0;
    let failed = loop {
        match next_box(d, walked, len, true) {
            Ok(Some(b)) => walked = b.end,
            Ok(None) => break None,
            Err(e) => break Some(e),
        }
    };
    let (end, cut_short) = match failed {
        None => (len, false),
        Some(e) => {
            if !cut_mdat(d, walked)? {
                return Err(e);
            }
            (walked, true)
        }
    };
    let (mut found, mut dated) = (Vec::new(), Vec::new());
    let mut saw_moov = false;
    let mut i = 0;
    while let Some(b) = next_box(d, i, end, true)? {
        i = b.end;
        if user_data(&b.kind) {
            sound_holder(d, &b, &mut found, &mut dated)?;
        } else if &b.kind == b"prft" || xmp_box(d, &b)? {
            hold(&mut dated, b, "dates")?;
        } else if &b.kind == b"moov" {
            saw_moov = true;
            let mut j = b.body;
            while let Some(k) = next_box(d, j, b.end, false)? {
                j = k.end;
                if user_data(&k.kind) {
                    sound_holder(d, &k, &mut found, &mut dated)?;
                } else if &k.kind == b"mvhd" || xmp_box(d, &k)? {
                    hold(&mut dated, k, "dates")?;
                } else if &k.kind == b"trak" {
                    // As `strip_trak`: every `tkhd`, the first `mdia`'s first `mdhd`.
                    let mut saw_mdia = false;
                    let mut t = k.body;
                    while let Some(u) = next_box(d, t, k.end, false)? {
                        t = u.end;
                        if user_data(&u.kind) {
                            sound_holder(d, &u, &mut found, &mut dated)?;
                        } else if &u.kind == b"tkhd" || xmp_box(d, &u)? {
                            hold(&mut dated, u, "dates")?;
                        } else if &u.kind == b"mdia" && !saw_mdia {
                            saw_mdia = true;
                            let (mut m, mut mdhd) = (u.body, None);
                            while let Some(x) = next_box(d, m, u.end, false)? {
                                m = x.end;
                                if &x.kind == b"mdhd" {
                                    mdhd.get_or_insert(x);
                                }
                            }
                            if let Some(x) = mdhd {
                                hold(&mut dated, x, "dates")?;
                            }
                        }
                    }
                }
            }
        }
    }
    // Only a movie walked before the cut proves the rest is samples.
    if cut_short && !saw_moov {
        return Err("a recording cut short before its movie".into());
    }
    Ok((found, dated, cut_short))
}

/// Adds `b` to `list`, which holds `what`, up to the list's cap.
fn hold(list: &mut Vec<Bx>, b: Bx, what: &str) -> R<()> {
    if list.len() >= MAX_HELD {
        return Err(cap(what));
    }
    list.push(b);
    Ok(())
}

/// Whether a box holds an XMP packet; a sound keeps every other `uuid`, as
/// `media_strip::strip_sound` does.
fn xmp_box(d: &mut Doc, b: &Bx) -> R<bool> {
    Ok(&b.kind == b"uuid" && d.arr::<16>(b.fields)? == XMP_UUID)
}

/// Adds the places a user data box `h` names to `found`, itself when it is a recorder's
/// key list, else its `©xyz`, `loci` and key list children, and its date boxes to `dated`.
fn sound_holder(d: &mut Doc, h: &Bx, found: &mut Vec<Bx>, dated: &mut Vec<Bx>) -> R<()> {
    if &h.kind == b"meta" {
        if recorder_keys(d, h)?.is_some() {
            hold(found, *h, "places")?;
        }
        return Ok(());
    }
    // `top`: QuickTime ends a `udta` with a 32-bit zero.
    let mut i = h.body;
    while let Some(k) = next_box(d, i, h.end, true)? {
        i = k.end;
        if SOUND_PLACES.contains(&&k.kind) || (&k.kind == b"meta" && recorder_keys(d, &k)?.is_some()) {
            hold(found, k, "places")?;
        } else if SOUND_DATES.contains(&&k.kind) {
            hold(dated, k, "dates")?;
        }
    }
    Ok(())
}

/// Whether the box at `at` is an `mdat` whose size runs past the file's end.
fn cut_mdat(d: &mut Doc, at: u64) -> R<bool> {
    let size = match d.get::<4>(at)?.map(u32::from_be_bytes) {
        Some(1) => d.get::<8>(at + 8)?.map(u64::from_be_bytes),
        s => s.map(u64::from),
    };
    Ok(d.at(at + 4, b"mdat")? && size.is_some_and(|s| s > d.len - at))
}

/// The first `hdlr` and every `keys` and `ilst` of a `meta` holding QuickTime's key list
/// (`mdta`), laid out as ISO or as QuickTime writes it; None for iTunes tags (`mdir`). An
/// error when no layout parses to a handler: what it holds is unknown.
fn recorder_keys(d: &mut Doc, m: &Bx) -> R<Option<Vec<Bx>>> {
    let mut known = false;
    for from in [m.body + 4, m.body] {
        let Ok(kids) = try_boxes(d, from.min(m.end)..m.end, false, &[b"keys", b"ilst"], &[b"hdlr"])? else { continue };
        let Some(hdlr) = find(&kids, b"hdlr").copied() else { continue };
        if d.get::<4>(hdlr.body + 8)? == Some(*b"mdta") {
            return Ok(Some(kids));
        }
        known = true;
    }
    if known { Ok(None) } else { Err("a meta box without a readable handler".into()) }
}

/// Walks the key list of the recorder's `meta` box `m`, calling `each` with every key's
/// index, the range of its name and whether it is a capture key; the key count.
fn each_key(d: &mut Doc, m: &Bx, mut each: impl FnMut(&mut Doc, (u32, Range<u64>), bool) -> R<()>) -> R<(u32, Option<Bx>)> {
    let kids = recorder_keys(d, m)?.ok_or("no key list")?;
    let keys = find(&kids, b"keys").copied().ok_or("no keys")?;
    // A second key or value list would go unread.
    if [b"keys", b"ilst"].iter().any(|k| kids.iter().filter(|b| &b.kind == *k).count() > 1) {
        return Err("a key list with two key or value lists".into());
    }
    let count = d.be32(keys.body + 4)?;
    let mut at = keys.body + 8;
    for index in 1..=count {
        let size = u64::from(d.be32(at)?);
        let end = at.checked_add(size).filter(|e| size >= 8 && *e <= keys.end).ok_or("a key overruns its list")?;
        let captured = capture_key(d, at + 8..end)?;
        each(d, (index, at + 8..end), captured)?;
        at = end;
    }
    Ok((count, find(&kids, b"ilst").copied()))
}

/// Blanks the capture keys of an `mdta` key list and frees their values.
fn strip_capture_keys(d: &mut Doc, m: &Bx) -> R<()> {
    let mut gone: Vec<u32> = Vec::new();
    let (count, ilst) = each_key(d, m, |d, (index, name), captured| {
        if captured {
            if gone.len() >= MAX_HELD {
                return Err(cap("keys"));
            }
            d.zero(name)?;
            gone.push(index);
        }
        Ok(())
    })?;
    // Blanked names whose values cannot be found, or a value naming no key, would leave a
    // value the walk cannot place.
    let Some(ilst) = ilst else {
        return if gone.is_empty() { Ok(()) } else { Err("capture keys without their values".into()) };
    };
    let mut i = ilst.body;
    while let Some(item) = next_box(d, i, ilst.end, false)? {
        i = item.end;
        let index = u32::from_be_bytes(item.kind);
        if !(1..=count).contains(&index) {
            return Err("a value naming no key".into());
        }
        // `gone` rises with the index.
        if gone.binary_search(&index).is_ok() {
            to_free(d, &item)?;
        }
    }
    Ok(())
}

/// A key a recorder writes about the capture rather than the recording: a location, a date,
/// or Apple's make and model, as `media_strip::capture_key` reads one.
fn capture_key(d: &mut Doc, name: Range<u64>) -> R<bool> {
    const APPLE: &[u8] = b"com.apple.quicktime.";
    if d.holds(name.clone(), b"location")? {
        return Ok(true);
    }
    let n = name.end - name.start;
    let ending = DATE_KEY_ENDING.len() as u64;
    if n >= ending && d.arr::<12>(name.end - ending)?.eq_ignore_ascii_case(DATE_KEY_ENDING) {
        return Ok(true);
    }
    // Longer than every name below.
    let mut b = [0u8; 32];
    if n > b.len() as u64 {
        return Ok(false);
    }
    let b = &mut b[..n as usize];
    d.fill(name.start, b)?;
    let apple = b.strip_prefix(APPLE).unwrap_or(b"");
    Ok([&b"make"[..], b"model"].contains(&apple) || DATE_KEYS.iter().any(|k| b.eq_ignore_ascii_case(k)))
}

/// The furthest past its start a place the byte scan looks for runs: an `mdta` key list
/// entry of up to 256 bytes.
const PLACE_REACH: u64 = 256;

/// Whether the file still names a place anywhere in its bytes, as
/// `media_strip::names_a_place` reads them: Apple's ISO 6709 key, a `©xyz` or `loci` box
/// header, or a key list entry naming a location. Scans the whole file, a window at a time.
fn names_a_place(d: &mut Doc) -> R<bool> {
    let mut buf = std::mem::take(&mut d.scratch);
    let found = names_a_place_with(d, &mut buf);
    d.scratch = buf;
    found
}

fn names_a_place_with(d: &mut Doc, buf: &mut Vec<u8>) -> R<bool> {
    const APPLE_LOCATION: &[u8] = b"com.apple.quicktime.location";
    let len = d.len;
    let (mut at, mut want) = (0u64, FIRST_READ as u64);
    while at < len {
        // Each read judges `starts` positions and holds the bytes each may need after it.
        let starts = (len - at).min(want);
        let take = (len - at).min(starts + PLACE_REACH) as usize;
        let chunk = d.scratch_fill(buf, at, take)?;
        for k in 0..starts as usize {
            let w = &chunk[k..];
            let Some(head) = w.get(..8) else { break };
            if w.starts_with(APPLE_LOCATION) {
                return Ok(true);
            }
            let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
            let named = match &head[4..] {
                b"\xA9xyz" => (12..=256).contains(&size),
                b"loci" => (12..=0x1_0000).contains(&size),
                b"mdta" => (9..=256).contains(&size) && w.get(8..size).is_some_and(|n| n.windows(8).any(|x| x == b"location")),
                _ => false,
            };
            if named {
                return Ok(true);
            }
        }
        at += starts;
        want = (want * 2).min(WINDOW as u64);
    }
    Ok(false)
}

// ── what a file is (`media_strip::content_of`, read through windows) ────────

#[derive(Clone, Copy, PartialEq)]
enum Content {
    Video,
    Sound,
    /// A damaged movie whose bytes show no track.
    Movie,
    Image,
    Raw,
}

/// The photo, video or raw format the file holds; None for anything else, which
/// the name then decides. Every check is `media_strip::content_of`'s, and only a
/// failed read errs.
fn content_of(d: &mut Doc) -> R<Option<Content>> {
    if d.at(0, &[0x1A, 0x45, 0xDF, 0xA3])? {
        return Ok(matroska_header(d)?.then_some(Content::Video));
    }
    if d.at(0, b"RIFF")? {
        return Ok(if d.at(8, b"AVI ")? && d.at(12, b"LIST")? && d.at(20, b"hdrl")? {
            Some(Content::Video)
        } else if d.at(8, b"WEBP")? && (d.at(12, b"VP8 ")? || d.at(12, b"VP8L")? || d.at(12, b"VP8X")?) {
            Some(Content::Image)
        } else {
            None
        });
    }
    let image = if d.at(0, &[0xFF, 0xD8])? {
        jpeg_header(d)?
    } else if d.at(0, b"\x89PNG\r\n\x1a\n")? {
        d.get::<4>(8)?.map(u32::from_be_bytes) == Some(13) && d.at(12, b"IHDR")?
    } else if d.at(0, b"GIF87a")? || d.at(0, b"GIF89a")? {
        gif_header(d)?
    } else if d.at(0, b"II*\0")? || d.at(0, b"MM\0*")? {
        tiff_ifd_in_file(d)?
    } else if d.at(0, b"II+\0")? || d.at(0, b"MM\0+")? {
        bigtiff_ifd_in_file(d)?
    } else if d.at(0, JXL_SIGNATURE)? {
        d.at(16, b"ftyp")? && d.at(20, b"jxl ")?
    } else if d.at(0, b"8BPS")? {
        psd_header(d)?
    } else {
        false
    };
    if image {
        return Ok(Some(Content::Image));
    }
    if d.at(4, b"ftyp")? {
        // A whole `ftyp` (its brands in fours) and a known box after it.
        let size = d.get::<4>(0)?.map_or(0, u32::from_be_bytes) as u64;
        if size < 16 || !size.is_multiple_of(4) || !known_box(d, size, AFTER_FTYP)? {
            return Ok(None);
        }
        let brand = d.get::<4>(8)?;
        return Ok(Some(if brand == Some(*b"crx ") {
            Content::Raw
        } else if is_heif(d)? {
            Content::Image
        } else {
            movie_kind(d, AUDIO_BRANDS.iter().any(|b| Some(**b) == brand))?
        }));
    }
    let mut quicktime = false;
    for k in QUICKTIME_FIRST {
        quicktime |= d.at(4, &k[..])?;
    }
    if quicktime {
        // A first box that fits the file, then the file's end or a known box.
        let fits = match d.get::<4>(0)?.map(u32::from_be_bytes) {
            Some(1) => d.get::<8>(8)?.map(u64::from_be_bytes).filter(|n| *n >= 16),
            Some(n) if n >= 8 => Some(n as u64),
            _ => None,
        };
        let Some(n) = fits.filter(|n| *n <= d.len) else { return Ok(None) };
        let known = n == d.len || known_box(d, n, QUICKTIME_FIRST)? || known_box(d, n, AFTER_FTYP)?;
        return Ok(if known { Some(movie_kind(d, false)?) } else { None });
    }
    // Olympus and Panasonic raws are TIFFs under their own magic.
    if (d.at(0, b"IIRO")? || d.at(0, b"IIRS")? || d.at(0, b"MMOR")?) && tiff_ifd_in_file(d)? {
        return Ok(Some(Content::Raw));
    }
    let maker_raw = (d.at(0, b"IIU\0")? && tiff_ifd_in_file(d)?)
        || (d.at(0, b"FUJIFILMCCD-RAW ")? && raf_preview(d)?)
        || (d.at(0, b"FOVb")? && x3f_version(d)?)
        || (d.at(0, b"\0MRM")? && d.at(8, b"\0PRD")?)
        || (d.at(0, b"II\x1a\0\0\0HEAPCCDR")? && crw_directory(d)?);
    Ok(maker_raw.then_some(Content::Raw))
}

fn is_heif(d: &mut Doc) -> R<bool> {
    const BRANDS: [&[u8; 4]; 9] = [b"heic", b"heix", b"hevc", b"heim", b"heis", b"mif1", b"msf1", b"avif", b"avis"];
    if !d.at(4, b"ftyp")? {
        return Ok(false);
    }
    let brand = d.get::<4>(8)?;
    Ok(BRANDS.iter().any(|b| Some(**b) == brand))
}

/// A JPEG's first segment: a payload a cut file still shows (it alone tells a JPEG whose
/// marker bytes are damaged), or a marker, then a length the file holds and the next
/// marker after it.
fn jpeg_header(d: &mut Doc) -> R<bool> {
    for m in [&b"Exif\0"[..], b"JFIF\0", b"JFXX\0", b"http://ns.adobe.com/xap/1.0/\0", b"ICC_PROFILE\0", b"MPF\0"] {
        if d.at(6, m)? {
            return Ok(true);
        }
    }
    let (Some([0xFF]), Some([marker]), Some(len)) = (d.get::<1>(2)?, d.get::<1>(3)?, d.get::<2>(4)?.map(u16::from_be_bytes)) else {
        return Ok(false);
    };
    Ok((0xC0..=0xFE).contains(&marker) && !(0xD0..=0xD9).contains(&marker) && len >= 2 && d.get::<1>(4 + len as u64)? == Some([0xFF]))
}

/// A GIF's screen descriptor and colour table, then a whole first block.
fn gif_header(d: &mut Doc) -> R<bool> {
    let table = |p: u8| if p & 0x80 != 0 { 3u64 << ((p & 0x07) + 1) } else { 0 };
    let byte = |d: &mut Doc, at: u64| -> R<Option<u8>> { Ok(d.get::<1>(at)?.map(|[b]| b)) };
    let Some(packed) = byte(d, 10)? else { return Ok(false) };
    let i = 13 + table(packed);
    Ok(match (byte(d, i)?, byte(d, i + 1)?, byte(d, i + 2)?) {
        (Some(0x2C), ..) => {
            let Some(flags) = byte(d, i + 9)? else { return Ok(false) };
            byte(d, i + 10 + table(flags))?.is_some_and(|c| (2..=8).contains(&c))
        }
        (Some(0x21), Some(0xF9), Some(4)) | (Some(0x21), Some(0xFF), Some(11)) | (Some(0x21), Some(0x01), Some(12)) => true,
        (Some(0x21), Some(0xFE), Some(_)) => true,
        _ => false,
    })
}

/// A TIFF-shaped header whose first IFD lies in the file.
fn tiff_ifd_in_file(d: &mut Doc) -> R<bool> {
    let le = d.get::<1>(0)? == Some(*b"I");
    let off = d.get::<4>(4)?.map(|b| if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) });
    Ok(off.is_some_and(|o| (8..d.len).contains(&(o as u64))))
}

/// A BigTIFF header: 8-byte offsets, and a first IFD past the header in the file.
fn bigtiff_ifd_in_file(d: &mut Doc) -> R<bool> {
    let le = d.get::<1>(0)? == Some(*b"I");
    let half = |b: [u8; 2]| if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) };
    let (h4, h6) = (d.get::<2>(4)?.map(half), d.get::<2>(6)?.map(half));
    let first = d.get::<8>(8)?.map(|b| if le { u64::from_le_bytes(b) } else { u64::from_be_bytes(b) });
    Ok(h4 == Some(8) && h6 == Some(0) && first.is_some_and(|o| (16..d.len).contains(&o)))
}

/// A Photoshop header: version 1 (PSD) or 2 (PSB) and values Photoshop writes.
fn psd_header(d: &mut Doc) -> R<bool> {
    let be16 = |d: &mut Doc, at: u64| -> R<Option<u16>> { Ok(d.get::<2>(at)?.map(u16::from_be_bytes)) };
    let be32 = |d: &mut Doc, at: u64| -> R<Option<u32>> { Ok(d.get::<4>(at)?.map(u32::from_be_bytes)) };
    let (Some(version), Some(channels), Some(h), Some(w), Some(depth), Some(mode)) =
        (be16(d, 4)?, be16(d, 12)?, be32(d, 14)?, be32(d, 18)?, be16(d, 22)?, be16(d, 24)?)
    else {
        return Ok(false);
    };
    let side = if version == 1 { 30_000 } else { 300_000 };
    Ok(matches!(version, 1 | 2)
        && d.get::<6>(6)? == Some([0; 6])
        && (1..=56).contains(&channels)
        && (1..=side).contains(&h)
        && (1..=side).contains(&w)
        && matches!(depth, 1 | 8 | 16 | 32)
        && matches!(mode, 0..=4 | 7..=9))
}

/// A Fujifilm RAF header whose preview pointer names a JPEG in the file.
fn raf_preview(d: &mut Doc) -> R<bool> {
    let (Some(at), Some(len)) = (d.get::<4>(84)?, d.get::<4>(88)?) else { return Ok(false) };
    let (at, len) = (u32::from_be_bytes(at) as u64, u32::from_be_bytes(len) as u64);
    Ok(at >= 92 && at + len <= d.len && d.at(at, &[0xFF, 0xD8, 0xFF])?)
}

/// A Canon CRW heap whose last word places its directory inside it.
fn crw_directory(d: &mut Doc) -> R<bool> {
    let Some(last) = d.len.checked_sub(4) else { return Ok(false) };
    let off = u32::from_le_bytes(d.arr(last)?) as u64;
    Ok(26 + off + 2 <= last)
}

/// A Sigma X3F version: major 2 to 5, minor under 10.
fn x3f_version(d: &mut Doc) -> R<bool> {
    Ok(d.get::<4>(4)?.is_some_and(|v| (2..=5).contains(&u16::from_le_bytes([v[2], v[3]])) && u16::from_le_bytes([v[0], v[1]]) < 10))
}

/// A box header at `i` of one of `kinds` whose size fits the file. A movie's `moov` or
/// `mdat` may run past a cut file's end: still a movie, which its walk refuses; any other
/// kind past the end is no box.
fn known_box(d: &mut Doc, i: u64, kinds: &[&[u8; 4]]) -> R<bool> {
    let Some(kind) = i.checked_add(4).map(|at| d.get::<4>(at)).transpose()?.flatten() else { return Ok(false) };
    if !kinds.iter().any(|k| **k == kind) {
        return Ok(false);
    }
    let len = d.len;
    // A size the sum would wrap past is no box that fits.
    let fits = |n: u64| &kind == b"moov" || &kind == b"mdat" || i.checked_add(n).is_some_and(|end| end <= len);
    Ok(match d.get::<4>(i)?.map(u32::from_be_bytes) {
        Some(0) => true,
        Some(1) => d.get::<8>(i + 8)?.map(u64::from_be_bytes).is_some_and(|n| n >= 16 && fits(n)),
        Some(n) => n >= 8 && fits(u64::from(n)),
        None => false,
    })
}

/// An EBML header naming its document type, then the Segment.
fn matroska_header(d: &mut Doc) -> R<bool> {
    let len = d.len;
    let Ok((EBML_HEADER, body, Some(end))) = element(d, 0, len) else { return Ok(false) };
    let (mut i, mut typed) = (body, false);
    while i < end {
        let Ok((id, _, Some(next))) = element(d, i, end) else { return Ok(false) };
        typed |= id == 0x4282;
        i = next;
    }
    Ok(typed && element_id(d, end).is_ok_and(|(id, _)| id == SEGMENT))
}

/// A movie's tracks decide whether it is sound or a video: the handlers its `moov`
/// names, or in a damaged file whatever handler boxes its bytes still show; with
/// none, a sound brand, else the file's name.
fn movie_kind(d: &mut Doc, sound_brand: bool) -> R<Content> {
    let (any, sound) = match movie_handlers(d)? {
        Some((n, sound)) if n > 0 => (true, sound),
        _ => handlers_left(d)?,
    };
    Ok(match (any, sound) {
        (true, true) => Content::Sound,
        (true, false) => Content::Video,
        (false, _) if sound_brand => Content::Sound,
        (false, _) => Content::Movie,
    })
}

/// How many tracks the first `moov` among the top-level boxes that parse names,
/// and whether all of them are sound; None when it does not name them all.
fn movie_handlers(d: &mut Doc) -> R<Option<(u64, bool)>> {
    let len = d.len;
    let mut i = 0;
    let moov = loop {
        match next_box(d, i, len, true) {
            Ok(Some(b)) if &b.kind == b"moov" => break b,
            Ok(Some(b)) => i = b.end,
            _ => return Ok(None),
        }
    };
    if try_boxes(d, moov.body..moov.end, false, &[], &[])?.is_err() {
        return Ok(None);
    }
    let (mut n, mut sound) = (0u64, true);
    let mut i = moov.body;
    while let Some(trak) = next_box(d, i, moov.end, false)? {
        i = trak.end;
        if &trak.kind != b"trak" {
            continue;
        }
        let Ok(tk) = try_boxes(d, trak.body..trak.end, false, &[], &[b"mdia"])? else { return Ok(None) };
        let Some(mdia) = find(&tk, b"mdia").copied() else { return Ok(None) };
        let Ok(mk) = try_boxes(d, mdia.body..mdia.end, false, &[], &[b"hdlr"])? else { return Ok(None) };
        let Some(hdlr) = find(&mk, b"hdlr").copied() else { return Ok(None) };
        let Some(handler) = d.get::<4>(hdlr.body + 8)? else { return Ok(None) };
        n += 1;
        sound &= SOUND_TRACKS.iter().any(|k| **k == handler);
    }
    Ok(Some((n, sound)))
}

/// Whether the file's bytes hold any track handler box (tag lists' aside), and
/// whether every one is sound. Scans the whole file, a window at a time.
fn handlers_left(d: &mut Doc) -> R<(bool, bool)> {
    let mut buf = std::mem::take(&mut d.scratch);
    let found = handlers_left_with(d, &mut buf);
    d.scratch = buf;
    found
}

fn handlers_left_with(d: &mut Doc, buf: &mut Vec<u8>) -> R<(bool, bool)> {
    let (mut any, mut sound) = (false, true);
    let (mut at, mut want) = (0u64, FIRST_READ);
    while at + 4 <= d.len {
        let take = (d.len - at).min(want as u64) as usize;
        let chunk = d.scratch_fill(buf, at, take)?;
        for (k, w) in chunk.windows(4).enumerate() {
            if w != b"hdlr" {
                continue;
            }
            if let Some(h) = d.get::<4>(at + k as u64 + 12)?
                && !matches!(&h, b"mdir" | b"mdta" | b"ID32")
            {
                any = true;
                sound &= SOUND_TRACKS.iter().any(|t| **t == h);
            }
        }
        at += take as u64 - 3;
        want = (want * 2).min(WINDOW);
    }
    Ok((any, sound))
}

#[cfg(test)]
pub(crate) mod parity {
    //! Test builds only: every movie `media_strip::strip_video` strips and every movie of
    //! sound `media_strip::strip_sound` strips is walked here too, and every
    //! `media_strip::strip_for_send` checks that [`super::kind_of`] names the strip it took.
    //! The base strip is the reference; the hooks only assert.

    use super::{kind_of, plan, plan_sound, sound_copy_clean, Doc, Fault, Kind, Mem, CAP};
    use std::cell::Cell;

    thread_local! {
        /// Set on a thread that re-runs the base strip for a check, so it is not checked again.
        static CHECKING: Cell<bool> = const { Cell::new(false) };
        /// The strip `strip_for_send` took on this thread: None is one in memory.
        static TOOK: Cell<Option<Kind>> = const { Cell::new(None) };
    }

    /// Runs `f` on a thread of its own: tests that bound the strip's heap count their
    /// own thread only, and a check must not show up in them.
    fn aside<T: Send>(f: impl FnOnce() -> T + Send) -> T {
        std::thread::scope(|s| {
            let joined = std::thread::Builder::new().stack_size(16 << 20).spawn_scoped(s, f).expect("spawn").join();
            joined.unwrap_or_else(|p| std::panic::resume_unwind(p))
        })
    }

    /// `media_strip::strip_video`'s hook: the walker's plan of `input` must clean exactly
    /// as the strip does, or refuse where it refuses; past a cap it may refuse alone.
    pub(crate) fn movie(input: &[u8]) {
        check(input, Kind::Movie);
    }

    /// `media_strip::strip_sound`'s hook, as [`movie`]; a recording the walker cleans must
    /// also re-walk clean, as the large pass's copy does.
    pub(crate) fn sound(input: &[u8]) {
        check(input, Kind::Sound);
    }

    fn check(input: &[u8], kind: Kind) {
        TOOK.set(Some(kind));
        if CHECKING.get() {
            return;
        }
        aside(|| {
            CHECKING.set(true);
            let mut want = input.to_vec();
            let len = input.len() as u64;
            let (base, walked) = if kind == Kind::Sound {
                (super::super::media_strip::strip_sound(&mut want), plan_sound(&mut Mem(input), len))
            } else {
                (super::super::media_strip::strip_video(&mut want), plan(&mut Mem(input), len))
            };
            match (base, walked) {
                (Ok(()), Ok(p)) => {
                    let got = p.apply(input.to_vec());
                    if got != want {
                        let at = got.iter().zip(&want).position(|(a, b)| a != b).unwrap_or(got.len().min(want.len()));
                        panic!("the walker's {kind:?} clean differs from the strip's at byte {at} of {} ({} out)", input.len(), got.len());
                    }
                    if kind == Kind::Sound {
                        let again = sound_copy_clean(&mut Mem(&got), len).map_err(Fault::into_reason);
                        assert_eq!(again, Ok(true), "a cleaned {}-byte recording does not re-walk clean", input.len());
                    }
                }
                (Err(_), Err(_)) => {}
                (Ok(()), Err(f)) => {
                    let e = f.into_reason();
                    assert!(e.starts_with(CAP), "the walker refuses a {}-byte {kind:?} the strip cleans: {e}", input.len());
                }
                (Err(e), Ok(_)) => panic!("the walker cleans a {}-byte {kind:?} the strip refuses: {e}", input.len()),
            }
        })
    }

    /// `media_strip::strip_for_send` keeps the bytes as they are, cleaning nothing.
    pub(crate) fn took(kind: Kind) {
        TOOK.set(Some(kind));
    }

    /// Held over one `media_strip::strip_for_send`: on drop, the strip it took must be
    /// the one `kind_of` named. Every kind must match exactly, but in memory is also right
    /// for bytes the strip keeps.
    pub(crate) struct Dispatch {
        kind: Kind,
        before: Option<Kind>,
        ext: String,
        len: usize,
    }

    impl Dispatch {
        pub(crate) fn begin(ext: &str, data: &[u8]) -> Dispatch {
            let kind = aside(|| kind_of(&mut Doc::new(&mut Mem(data), data.len() as u64), ext).expect("an in-memory read"));
            Dispatch { kind, before: TOOK.replace(None), ext: ext.to_string(), len: data.len() }
        }
    }

    impl Drop for Dispatch {
        fn drop(&mut self) {
            let took = TOOK.replace(self.before).unwrap_or(Kind::Whole);
            if std::thread::panicking() {
                return;
            }
            let right = match took {
                Kind::Plain => matches!(self.kind, Kind::Plain | Kind::Whole),
                took => self.kind == took,
            };
            assert!(right, "kind_of names {:?} for a {}-byte .{} file the strip cleans as {took:?}", self.kind, self.len, self.ext);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::media_strip::fixtures::*;
    use crate::node::media_strip::{hol277, hol278, strip_for_send};
    use std::io::Cursor;

    fn holds(d: &[u8], needle: &[u8]) -> bool {
        d.windows(needle.len()).any(|w| w == needle)
    }

    /// The base strip of `bytes` read as a movie.
    fn base(bytes: &[u8]) -> Result<Vec<u8>, String> {
        let mut v = bytes.to_vec();
        crate::node::media_strip::strip_video(&mut v).map(|()| v)
    }

    /// The walker's clean of `bytes` read through `src`.
    fn walked(src: &mut dyn Source, bytes: &[u8]) -> Result<Vec<u8>, String> {
        plan(src, bytes.len() as u64).map(|p| p.apply(bytes.to_vec())).map_err(Fault::into_reason)
    }

    /// The walker, through memory and through windows, cleans `bytes` exactly as the
    /// base strip does, refuses where it refuses, and refuses alone only at a cap.
    /// True when the strip cleans it.
    fn agree(bytes: &[u8]) -> bool {
        let want = base(bytes);
        let len = bytes.len() as u64;
        for got in [walked(&mut Mem(bytes), bytes), walked(&mut Windowed::new(Cursor::new(bytes), len), bytes)] {
            match (&want, &got) {
                (Ok(w), Ok(g)) => assert!(w == g, "the walker's clean differs ({} bytes)", bytes.len()),
                (Err(_), Err(_)) => {}
                (Ok(_), Err(e)) => assert!(e.starts_with(CAP), "the walker refuses what the strip cleans: {e}"),
                (Err(e), Ok(_)) => panic!("the walker cleans what the strip refuses: {e}"),
            }
        }
        want.is_ok()
    }

    const STAMP: [u8; 4] = [0xE1, 0x23, 0x45, 0x67];

    fn track(id: u8, handler: &[u8; 4], sample_offset: u32, sample_len: u32) -> Vec<u8> {
        let tkhd = full(b"tkhd", 0, &[&STAMP[..], &STAMP, &[0, 0, 0, id], &[0; 68]].concat());
        let mdhd = full(b"mdhd", 0, &[&STAMP[..], &STAMP, &[0, 0, 0x03, 0xE8, 0, 0, 0x03, 0xE8, 0x55, 0xC4, 0, 0]].concat());
        let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], handler, &[0; 12], b"Handler\0"].concat());
        let stsc = full(b"stsc", 0, &[0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1]);
        let stsz = full(b"stsz", 0, &[&[0u8; 4][..], &[0, 0, 0, 1], &sample_len.to_be_bytes()].concat());
        let stco = full(b"stco", 0, &[&[0, 0, 0, 1][..], &sample_offset.to_be_bytes()].concat());
        let stbl = bx(b"stbl", &[full(b"stsd", 0, &[0, 0, 0, 0]), stsc, stsz, stco].concat());
        bx(b"trak", &[tkhd, bx(b"mdia", &[mdhd, hdlr, bx(b"minf", &stbl)].concat())].concat())
    }

    fn meta_trak(stbl: Vec<u8>) -> Vec<u8> {
        let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"meta", &[0; 12]].concat());
        bx(b"trak", &bx(b"mdia", &[hdlr, bx(b"minf", &bx(b"stbl", &stbl))].concat()))
    }

    /// A fragmented mp4 the way a phone writes one: a video track and a timed GPS
    /// track in `moov` with empty tables, the GPS samples in a `moof` run.
    fn fragmented_mp4_with_gps() -> Vec<u8> {
        let be = |v: &[u32]| v.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<u8>>();
        let gps = [b"GPS ".as_slice(), LOCATION].concat();
        let ftyp = bx(b"ftyp", b"iso6\0\0\x02\0iso6mp41");
        let mvex = bx(b"mvex", &[full(b"trex", 0, &be(&[1, 1, 0, 0, 0])), full(b"trex", 0, &be(&[2, 1, 0, 0, 0]))].concat());
        let moov = bx(b"moov", &[full(b"mvhd", 0, &[0u8; 96]), track(1, b"vide", 0, 0), track(2, b"meta", 0, 0), mvex].concat());
        let traf = |id: u32, data_offset: u32, size: u32| {
            let tfhd = bx(b"tfhd", &[&[0, 2, 0, 0][..], &id.to_be_bytes()].concat());
            bx(b"traf", &[tfhd, bx(b"trun", &[&[0, 0, 2, 1][..], &be(&[1, data_offset, size])].concat())].concat())
        };
        let video = b"VIDEO-SAMPLE-BYTES";
        let moof = |a: u32, b: u32| {
            bx(b"moof", &[full(b"mfhd", 0, &be(&[1])), traf(1, a, video.len() as u32), traf(2, b, gps.len() as u32)].concat())
        };
        let base = moof(0, 0).len() as u32 + 8;
        [ftyp, moov, moof(base, base + video.len() as u32), bx(b"mdat", &[video.as_slice(), &gps].concat())].concat()
    }

    /// A WebM whose one SimpleBlock is `block` bytes long, its Info holding a date
    /// and title and its Tags after the block: the head before the block's bytes
    /// and the tail after them.
    fn webm_with_big_block(block: u64) -> (Vec<u8>, Vec<u8>) {
        let header = ebml(&[0x1A, 0x45, 0xDF, 0xA3], &ebml(&[0x42, 0x82], b"webm"));
        let info = ebml(&[0x15, 0x49, 0xA9, 0x66], &[ebml(&[0x44, 0x61], &[1, 2, 3, 4, 5, 6, 7, 8]), ebml(&[0x7B, 0xA9], b"Holiday")].concat());
        let tracks = ebml(&[0x16, 0x54, 0xAE, 0x6B], &ebml(&[0xAE], &ebml(&[0xD7], &[1])));
        let unknown = [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
        let mut size = block.to_be_bytes();
        size[0] = 0x01;
        let head = [&header[..], &[0x18, 0x53, 0x80, 0x67], &unknown, &info, &tracks, &[0x1F, 0x43, 0xB6, 0x75], &unknown, &ebml(&[0xE7], &[0]), &[0xA3], &size]
            .concat();
        let tag = ebml(&[0x73, 0x73], &ebml(&[0x67, 0xC8], &[ebml(&[0x45, 0xA3], b"LOCATION"), ebml(&[0x44, 0x87], LOCATION)].concat()));
        (head, ebml(&[0x12, 0x54, 0xC3, 0x67], &tag))
    }

    /// A plain mp4 carrying an item list where `at` says.
    fn video_with_items(at: ItemsIn) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"isom\0\0\0\0isommp41");
        let rest = movie_with_items(ftyp.len(), at);
        [ftyp, rest].concat()
    }

    fn real(name: &str) -> Vec<u8> {
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/image_check_fixtures").join(name)).expect("fixture")
    }

    /// Every movie the strip's own tests build or carry, as (extension, file).
    fn movies() -> Vec<(&'static str, Vec<u8>)> {
        let mut quicktime = mp4_with_location();
        quicktime[4..8].copy_from_slice(b"free");
        let mut padded = mp4_with_location_padded(70_000);
        padded.resize(padded.len() + 70_000, 0);
        let (head, tail) = webm_with_big_block(70_000);
        let mut v = vec![
            ("mp4", mp4_with_location()),
            ("mp4", padded),
            ("mov", quicktime),
            ("mp4", samsung_mp4()),
            ("mp4", fragmented_mp4_with_gps()),
            ("mp4", mp4_with_empty_chunk_runs(16, 16)),
            ("mp4", mp4_with_one_byte_samples(4096)),
            ("mp4", sound_with_tags(b"M4A ", true)),
            ("mp4", sound_with_tags(b"mp42", false)),
            ("webm", webm_with_location()),
            ("webm", [head, vec![0u8; 70_000], tail].concat()),
            ("avi", avi_with_location()),
            ("avi", avi_nested(3)),
            ("avi", avi_nested(17)),
        ];
        for at in [
            ItemsIn::Top,
            ItemsIn::QuickTimeTop,
            ItemsIn::Moov,
            ItemsIn::Trak,
            ItemsIn::Mdia,
            ItemsIn::GpsTrak,
            ItemsIn::Udta,
            ItemsIn::UdtaTop,
            ItemsIn::Meco,
        ] {
            v.push(("mp4", video_with_items(at)));
        }
        for name in ["font_and_cover.mkv", "fonts_chapters.mkv", "frag_keyframe_gps.mov", "frag_keyframe.mp4", "sound_located_qt.mov", "video_isom_keys.mp4", "video_prft.mp4"] {
            v.push((name.rsplit('.').next().unwrap_or_default(), real(name)));
        }
        v
    }

    /// Every other file the strip's tests build: none of them a movie, each a
    /// strip_video refusal or a clean the walker must match.
    fn others() -> Vec<(&'static str, Vec<u8>)> {
        let mut v = vec![
            ("jpg", jpeg_with_gps(6)),
            ("png", png_with_gps()),
            ("webp", webp_with_gps(1)),
            ("heic", heic_with_gps()),
            ("heic", heif_sequence(ItemsIn::Moov)),
            ("gif", gif_with_location()),
            ("m4a", sound_with_tags(b"M4A ", true)),
            ("tif", hol277::tiff_photo_with_gps()),
            ("dng", hol277::dng_with_gps()),
            ("cr3", hol278::cr3_with_location()),
            ("orf", hol278::orf(true)),
        ];
        v.extend(hol278::cameras().into_iter().map(|(ext, file, _)| (ext, file)));
        for name in ["androidx_sample_MP.heic", "motion_photo.heic", "motion_photo.jpg", "sound_isom_cover.m4a", "sound_mdta_keys.m4a", "sound_mp42_cover.m4a"] {
            v.push((name.rsplit('.').next().unwrap_or_default(), real(name)));
        }
        v.push(("txt", b"just some text".to_vec()));
        v
    }

    /// The walker answers as the base strip on every movie and every other file
    /// the strip's tests build, through memory and through windows.
    #[test]
    fn the_walker_cleans_every_fixture_as_the_strip_does() {
        let movies = movies();
        let cleaned = movies.iter().filter(|(_, bytes)| agree(bytes)).count();
        for (_, bytes) in others() {
            agree(&bytes);
        }
        // Too deep a header list is the one movie fixture the strip refuses.
        assert_eq!(cleaned, movies.len() - 1);
    }

    /// A deterministic stream of numbers for the mutations below.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n.max(1) as u64) as usize
        }
    }

    /// One to three edits of the kinds that break containers: a byte, a size
    /// field, a cut, a lost or doubled slice.
    fn mutate(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
        let mut v = base.to_vec();
        for _ in 0..1 + rng.below(3) {
            if v.is_empty() {
                break;
            }
            let at = rng.below(v.len());
            match rng.below(6) {
                0 => v[at] = rng.next() as u8,
                1 => v[at] ^= 1 << rng.below(8),
                2 => {
                    let n = v.len() as u32;
                    let pick = [0, 1, 7, 8, 9, 12, 16, 0xFF, 0xFFFF, 0x7FFF_FFFF, 0xFFFF_FFFF, n, n.wrapping_sub(at as u32), rng.next() as u32];
                    let val = pick[rng.below(pick.len())];
                    let bytes = if rng.below(2) == 0 { val.to_be_bytes() } else { val.to_le_bytes() };
                    let end = (at + 4).min(v.len());
                    v[at..end].copy_from_slice(&bytes[..end - at]);
                }
                3 => v.truncate(at),
                4 => {
                    let end = (at + 1 + rng.below(16)).min(v.len());
                    v.drain(at..end);
                }
                _ => {
                    let end = (at + 1 + rng.below(16)).min(v.len());
                    let slice = v[at..end].to_vec();
                    v.splice(at..at, slice);
                }
            }
        }
        v
    }

    /// The walker matches the strip on every cut of the small movie fixtures and on
    /// thousands of broken ones.
    #[test]
    fn the_walker_matches_on_cut_and_mutated_movies() {
        let mut rng = Rng(0x5EED_0016);
        let (mut cases, mut accepted) = (0, 0);
        for (_, bytes) in movies().into_iter().filter(|(_, b)| b.len() < 16 << 10) {
            for cut in 0..bytes.len() {
                agree(&bytes[..cut]);
                cases += 1;
            }
            for _ in 0..600 {
                accepted += agree(&mutate(&mut rng, &bytes)) as usize;
                cases += 1;
            }
        }
        assert!(accepted > cases / 20, "the mutations still reach the strip's insides ({accepted} of {cases} cleaned)");
    }

    /// The large pass names the strip `media_strip::strip_for_send` takes for every
    /// fixture, under every name it lists and none, cut and broken: the hook in
    /// `strip_for_send` checks each call, and windows read as memory does.
    #[test]
    fn the_large_pass_reads_every_file_as_the_strip_does() {
        use crate::node::media_strip::{IMAGE_EXTS, RAW_EXTS, SOUND_EXTS, VIDEO_EXTS};
        let mut names: Vec<&str> = [VIDEO_EXTS, IMAGE_EXTS, SOUND_EXTS].concat();
        names.extend(["", "bin", "txt", "pdf", "MP4", "nef", RAW_EXTS[0]]);
        let mut rng = Rng(0x0C0F_FEE5);
        let files: Vec<Vec<u8>> = movies().into_iter().chain(others()).map(|(_, b)| b).collect();
        // Past 64 bytes a head reaches the box after an `ftyp` (HOL-SEC-287's `moov` past the end).
        let heads = files.iter().flat_map(|f| (0..f.len().min(72)).map(|n| f[..n].to_vec()));
        let broken: Vec<Vec<u8>> = files.iter().flat_map(|f| (0..12).map(|_| mutate(&mut Rng(rng.next()), f)).collect::<Vec<_>>()).collect();
        let few = ["mp4", "mov", "webm", "m4a", "jpg", "heic", "jxl", "tif", "", "bin", "nef", "cr3"];
        let cases = files.iter().map(|f| (f.clone(), &names[..])).chain(heads.chain(broken).map(|f| (f, &few[..])));
        for (f, exts) in cases {
            for ext in exts {
                let _ = strip_for_send(ext, f.clone());
                let windowed = kind_of_file(&mut Cursor::new(&f[..]), ext).expect("reads");
                let mem = kind_of(&mut Doc::new(&mut Mem(&f), f.len() as u64), ext).expect("reads");
                assert_eq!(windowed, mem);
            }
        }
    }

    /// Every real file the strip's tests carry, cut at about a hundred places, reads and
    /// cleans in the large pass as the strip does under every name a format goes by: the
    /// cuts land inside boxes and blocks deep in the file that the heads above never reach.
    #[test]
    fn every_cut_of_a_real_file_reads_and_cleans_as_the_strip_does() {
        let names = [
            "mp4", "mov", "m4v", "webm", "mkv", "avi", "3gp", "m4a", "m4b", "aac", "3ga", "jpg", "jfif", "heic", "avif", "tif", "dng", "jxl",
            "png", "gif", "psd", "bmp", "mjpeg", "nef", "cr3", "", "bin", "MP4", "M4A",
        ];
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/image_check_fixtures");
        let mut files: Vec<_> = std::fs::read_dir(dir).expect("fixtures").flatten().map(|e| e.path()).collect();
        files.sort();
        let (mut cases, mut cleaned, mut streamed) = (0, 0, 0);
        for path in files {
            let f = std::fs::read(&path).expect("fixture");
            let step = (f.len() / 97).max(1);
            for cut in (0..f.len()).step_by(step).chain([f.len()]) {
                let c = &f[..cut];
                for ext in names {
                    cases += 1;
                    match (strip_for_send(ext, c.to_vec()), large_output(c, ext)) {
                        (Ok(want), Ok((kind, got))) => {
                            assert!(want == got, "{}: cut at {cut}, .{ext} ({kind:?}): the large pass sent other bytes", path.display());
                            cleaned += 1;
                            streamed += (kind != Kind::Whole) as usize;
                        }
                        (Err(_), Err(_)) => {}
                        (Ok(_), Err(e)) => assert!(e.starts_with(CAP), "{}: cut at {cut}, .{ext}: refused alone: {e}", path.display()),
                        (Err(e), Ok((kind, _))) => panic!("{}: cut at {cut}, .{ext}: sent ({kind:?}) what the strip refuses: {e}", path.display()),
                    }
                }
            }
        }
        assert!(cleaned > cases / 20 && streamed > cases / 200, "the cuts still reach the strips ({cleaned} cleaned, {streamed} streamed of {cases})");
    }

    /// A `free` box at a top-level box boundary, sized so the boxes after it straddle the
    /// 64 KiB windows and overflow the 8-window cache.
    fn pad_across_windows(rng: &mut Rng, v: &mut Vec<u8>) {
        let mut bounds = vec![0usize];
        let mut i = 0usize;
        while i + 8 <= v.len() {
            let size = u32::from_be_bytes(v[i..i + 4].try_into().unwrap()) as usize;
            if size < 8 || i + size > v.len() {
                break;
            }
            i += size;
            bounds.push(i);
        }
        let at = bounds[rng.below(bounds.len())];
        let size = WINDOW * (1 + rng.below(9)) - rng.below(80) + 8;
        let mut pad = (size as u32).to_be_bytes().to_vec();
        pad.extend_from_slice(b"free");
        pad.resize(size, 0);
        v.splice(at..at, pad);
    }

    /// What the large pass sends for `f` under `ext`, read the way the pass reads it.
    fn large_output(f: &[u8], ext: &str) -> Result<(Kind, Vec<u8>), String> {
        let mut c = Cursor::new(f.to_vec());
        let (kind, clean) = large_clean(&mut c, ext)?;
        assert_eq!(kind_of_file(&mut c, ext), Ok(kind), "the plan's kind is the file's");
        let n = clean.out_len();
        let mut r = clean.into_reader(c);
        let mut out = Vec::new();
        r.read_to_end(&mut out).map_err(|e| e.to_string())?;
        r.finish().map_err(|e| e.to_string())?;
        assert_eq!(out.len() as u64, n, "out_len names what is read");
        Ok((kind, out))
    }

    /// The review's differential (seeded, bounded): on every fixture and thousands of broken
    /// ones, some padded so their boxes cross window edges, the large pass sends exactly what
    /// `strip_for_send` sends, refuses where it refuses (or at its own caps), and a streamed
    /// movie's copy re-walks with nothing left to strip or is refused (fail closed).
    #[test]
    fn the_large_pass_sends_what_the_strip_sends() {
        const CASES: usize = 3_000;
        let (dir, _g) = at_rest_root();
        let copy = dir.path().join("copy.bin");
        let few = ["mp4", "mov", "m4a", "mkv", "webm", "avi", "3gp", "jpg", "heic", "bin", "", "aac", "tif", "m4v", "m4b", "3ga", "f4a"];
        let files: Vec<(&str, Vec<u8>)> = movies().into_iter().chain(others()).chain(recordings()).collect();
        let mut rng = Rng(0xD1FF_0016);
        let mut cases: Vec<(String, Vec<u8>)> = Vec::new();
        for (ext, f) in &files {
            cases.push((ext.to_string(), f.clone()));
            cases.extend(few.iter().map(|e| (e.to_string(), f.clone())));
        }
        for n in 0..CASES {
            let (ext, f) = &files[rng.below(files.len())];
            let mut v = if n % 2 == 0 { f.clone() } else { mutate(&mut rng, f) };
            if n % 2 == 0 || rng.below(4) == 0 {
                pad_across_windows(&mut rng, &mut v);
            }
            let ext = if rng.below(3) == 0 { few[rng.below(few.len())] } else { ext };
            cases.push((ext.to_string(), v));
        }
        let (mut same, mut streamed, mut sounds) = (0, 0, 0);
        for (ext, f) in &cases {
            match (strip_for_send(ext, f.clone()), large_output(f, ext)) {
                (Ok(want), Ok((kind, got))) => {
                    assert!(want == got, "the large pass sent other bytes ({kind:?}, .{ext}, {} bytes)", f.len());
                    same += 1;
                    if matches!(kind, Kind::Movie | Kind::Sound) {
                        std::fs::write(&copy, &got).unwrap();
                        let clean = rewalk_clean(&copy, ext, kind).is_ok_and(|clean| clean) as usize;
                        streamed += clean;
                        sounds += clean * (kind == Kind::Sound) as usize;
                    }
                }
                (Err(_), Err(_)) => {}
                (Ok(_), Err(e)) => assert!(e.starts_with(CAP), "the large pass refuses what the strip cleans: {e} (.{ext})"),
                (Err(e), Ok((kind, _))) => panic!("the large pass sends ({kind:?}) what the strip refuses: {e} (.{ext})"),
            }
        }
        assert!(same > cases.len() / 4 && streamed > CASES / 20, "the cases still reach the strips ({same} same, {streamed} streamed of {})", cases.len());
        assert!(sounds > CASES / 50, "recordings still stream ({sounds} of {})", cases.len());
    }

    fn sha(r: &mut impl Read) -> (String, u64) {
        use sha2::Digest;
        let mut h = sha2::Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut n = 0u64;
        loop {
            let k = r.read(&mut buf).expect("read");
            if k == 0 {
                return (hex::encode(h.finalize()), n);
            }
            h.update(&buf[..k]);
            n += k as u64;
        }
    }

    const LARGE: u64 = 64 << 20;

    /// Writes `head`, then `hole` zero bytes left sparse, then `tail`.
    fn sparse_file(path: &Path, head: &[u8], hole: u64, tail: &[u8]) {
        use std::io::Write;
        let mut f = std::fs::File::create(path).expect("create");
        f.write_all(head).unwrap();
        f.seek(SeekFrom::Start(head.len() as u64 + hole)).unwrap();
        f.write_all(tail).unwrap();
        f.set_len(head.len() as u64 + hole + tail.len() as u64).unwrap();
    }

    /// The large pass over a 64 MiB video holds a few windows, never the file, and
    /// gives the strip's exact bytes.
    #[test]
    fn a_large_video_streams_through_the_strip_in_bounded_memory() {
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        let mp4 = dir.path().join("big.mp4");
        sparse_file(&mp4, &mp4_with_location_padded(LARGE as u32), LARGE, &[]);
        let webm = dir.path().join("big.webm");
        let (head, tail) = webm_with_big_block(LARGE);
        sparse_file(&webm, &head, LARGE, &tail);
        for (path, ext) in [(&mp4, "mp4"), (&webm, "webm")] {
            let ((digest, len), peak) = crate::test_alloc::peak_during(|| {
                let mut f = std::fs::File::open(path).unwrap();
                assert_eq!(kind_of_file(&mut f, ext), Ok(Kind::Movie));
                let (_, clean) = large_clean(&mut f, ext).expect("a large video strips");
                let mut r = clean.into_reader(f);
                let out = sha(&mut r);
                r.finish().expect("the source ended where planned");
                out
            });
            assert!(peak < 3 << 20, "{ext}: the strip held {peak} bytes at once");
            let whole = strip_for_send(ext, std::fs::read(path).unwrap()).unwrap();
            assert_eq!(len, whole.len() as u64);
            assert_eq!(digest, sha(&mut Cursor::new(&whole)).0, "{ext}: the strip's bytes");
            assert!(!holds(&whole, LOCATION));
        }
    }

    fn at_rest_root() -> (crate::test_tmp::TestDir, std::sync::MutexGuard<'static, ()>) {
        let g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        crate::node::at_rest::reset_for_test();
        crate::node::at_rest::init(&dir.path().join("messages.db").to_string_lossy(), &"3d".repeat(32)).expect("init ring");
        (dir, g)
    }

    /// The finished copy is walked again and must have nothing left to strip; a
    /// copy that still carries metadata or no longer parses is refused.
    #[test]
    fn rewalk_refuses_a_copy_with_metadata_left() {
        let (dir, _g) = at_rest_root();
        for (k, (ext, raw)) in movies().into_iter().enumerate() {
            let Ok(clean) = base(&raw) else { continue };
            let copy = dir.path().join(format!("copy{k}.{ext}"));
            crate::node::at_rest::write_all(&copy, &clean).unwrap();
            assert_eq!(rewalk_clean(&copy, ext, Kind::Movie), Ok(true), "{k} ({ext}): a stripped copy walks clean");
            if clean != raw {
                crate::node::at_rest::write_all(&copy, &raw).unwrap();
                assert_eq!(rewalk_clean(&copy, ext, Kind::Movie), Ok(false), "{k} ({ext}): an unstripped copy is caught");
            }
        }
        let broken = dir.path().join("broken.mov");
        crate::node::at_rest::write_all(&broken, b"not a movie").unwrap();
        assert_eq!(rewalk_clean(&broken, "mov", Kind::Movie), Err(REFUSED.to_string()));
        let doc = dir.path().join("notes.pdf");
        crate::node::at_rest::write_all(&doc, LOCATION).unwrap();
        assert_eq!(rewalk_clean(&doc, "pdf", Kind::Plain), Ok(true), "other files are not walked");
        // One changed byte past the plan's reach: a zeroed time put back.
        let mut stripped = base(&mp4_with_location()).unwrap();
        let mvhd = stripped.windows(4).position(|w| w == b"mvhd").unwrap() + 8;
        stripped[mvhd] = 0x55;
        crate::node::at_rest::write_all(&dir.path().join("t.mp4"), &stripped).unwrap();
        assert_eq!(rewalk_clean(&dir.path().join("t.mp4"), "mp4", Kind::Movie), Ok(false));
        // Only a box type left: an empty udta becomes free with nothing to zero.
        let lit_only = [base(&mp4_with_location()).unwrap(), bx(b"udta", &[])].concat();
        crate::node::at_rest::write_all(&dir.path().join("u.mp4"), &lit_only).unwrap();
        assert_eq!(rewalk_clean(&dir.path().join("u.mp4"), "mp4", Kind::Movie), Ok(false));
        crate::node::at_rest::reset_for_test();
    }

    /// A source that is not the one planned is an error, never a quiet send.
    #[test]
    fn a_source_that_changes_after_the_plan_is_caught() {
        let raw = mp4_with_location();
        let plan = plan(&mut Mem(&raw), raw.len() as u64).map_err(Fault::into_reason).unwrap();
        let mut out = Vec::new();
        let short = ZeroingReader::new(Cursor::new(raw[..raw.len() - 1].to_vec()), &plan).read_to_end(&mut out);
        assert_eq!(short.map_err(|e| e.kind()), Err(io::ErrorKind::UnexpectedEof));
        let mut grown = raw.clone();
        grown.push(0);
        let mut z = ZeroingReader::new(Cursor::new(grown), &plan);
        let mut first = vec![0u8; raw.len()];
        z.read_exact(&mut first).unwrap();
        assert_eq!(z.finish().map_err(|e| e.kind()), Err(io::ErrorKind::InvalidData));
        let mut z = ZeroingReader::new(Cursor::new(raw.clone()), &plan);
        let mut all = Vec::new();
        assert_eq!(z.read_to_end(&mut all).unwrap() as u64, plan.out_len());
        z.finish().expect("the planned source ends where planned");
        assert_eq!(all, base(&raw).unwrap());
    }

    /// The n-th place `needle` starts in `hay`.
    fn nth(hay: &[u8], needle: &[u8], n: usize) -> usize {
        hay.windows(needle.len()).enumerate().filter(|(_, w)| *w == needle).nth(n).expect("needle").0
    }

    /// A GPS track whose samples cover boxes walked after it, and an item list
    /// whose Exif covers its own table: the walk reads them as the in-place strip
    /// did, already zeroed.
    #[test]
    fn edits_are_seen_by_later_reads() {
        for case in 0..2 {
            let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isommp41");
            let build = |at: u32, len: u32| {
                let mvhd = full(b"mvhd", 0, &[0u8; 96]);
                let moov = [mvhd, track(2, b"meta", at, len), track(1, b"vide", 0, 4), bx(b"udta", &[]), full(b"meta", 0, LOCATION)];
                [ftyp.clone(), bx(b"moov", &moov.concat())].concat()
            };
            let probe = build(0, 0);
            let (at, len) = if case == 0 { (nth(&probe, b"mdia", 1) - 4, 8) } else { (nth(&probe, b"udta", 0) - 4, 16) };
            assert!(agree(&build(at as u32, len)), "case {case} strips");
        }
        let mut items = video_with_items(ItemsIn::Udta);
        let iloc = nth(&items, b"iloc", 0) - 4;
        let exif = nth(&items, b"\0\0\0\x06Exif", 0);
        // The Exif item's extent now starts at its own `iloc`, and runs to its old end.
        let entry = nth(&items[iloc..], &(exif as u32).to_be_bytes(), 0) + iloc;
        let len = u32::from_be_bytes(items[entry + 4..entry + 8].try_into().unwrap()) as usize + exif - iloc;
        items[entry..entry + 4].copy_from_slice(&(iloc as u32).to_be_bytes());
        items[entry + 4..entry + 8].copy_from_slice(&(len as u32).to_be_bytes());
        agree(&items);
    }

    /// The walk's own caps refuse a movie the strip cleans, and only there: no list,
    /// edit set or range set grows past `MAX_HELD`.
    #[test]
    fn every_structure_cap_refuses() {
        let capped = |file: &[u8]| {
            assert!(base(file).is_ok(), "the strip cleans it");
            let e = plan(&mut Mem(file), file.len() as u64).map(|_| ()).map_err(Fault::into_reason).unwrap_err();
            assert!(e.starts_with(CAP), "{e}");
            assert_eq!(large_clean(&mut Cursor::new(file), "mp4").err(), Some(REFUSED.to_string()));
        };
        let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isommp41");
        let empties = |n: usize| bx(b"udta", &[]).repeat(n);
        let mvhd = full(b"mvhd", 0, &[0u8; 96]);
        // One list too long.
        capped(&[ftyp.clone(), bx(b"moov", &[mvhd.clone(), empties(MAX_HELD + 1)].concat())].concat());
        // Two lists inside the cap whose edits together pass it.
        let half = MAX_HELD / 2 + 1;
        capped(&[ftyp.clone(), empties(half), bx(b"moov", &[mvhd.clone(), empties(half)].concat())].concat());
        assert!(agree(&[ftyp.clone(), bx(b"moov", &[mvhd.clone(), empties(MAX_HELD / 2 - 2)].concat())].concat()), "inside the cap");
        // A GPS track of more separate samples than the cap.
        let n = MAX_HELD as u32 + 1;
        let mut stco = n.to_be_bytes().to_vec();
        for k in 0..n {
            stco.extend_from_slice(&(2 * k).to_be_bytes());
        }
        let stsz = full(b"stsz", 0, &[1u32, n].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>());
        let stsc = full(b"stsc", 0, &[1u32, 1, 1, 1].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>());
        let trak = meta_trak([stsz, stsc, full(b"stco", 0, &stco)].concat());
        capped(&[ftyp.clone(), bx(b"moov", &trak), vec![0u8; 2 * n as usize]].concat());
    }

    /// A long top-level list is walked, never held: past the cap it still strips.
    #[test]
    fn a_long_top_level_list_holds_nothing() {
        let tail = [bx(b"moof", &[]), bx(b"free", &[])].concat().repeat(MAX_HELD);
        assert!(agree(&[mp4_with_location(), tail.clone()].concat()));
        assert!(agree(&[fragmented_mp4_with_gps(), tail].concat()));
    }

    /// A GPS track of millions of separate samples is refused once it lists the
    /// cap, before its ranges outgrow it.
    #[test]
    fn sample_ranges_stop_at_the_cap_before_growing() {
        let n = 8 * MAX_HELD as u32;
        let mut stco = n.to_be_bytes().to_vec();
        for k in 0..n {
            stco.extend_from_slice(&(2 * k).to_be_bytes());
        }
        let stsz = full(b"stsz", 0, &[1u32, n].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>());
        let stsc = full(b"stsc", 0, &[1u32, 1, 1, 1].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>());
        let file = [bx(b"ftyp", b"isom\0\0\x02\0isommp41"), bx(b"moov", &meta_trak([stsz, stsc, full(b"stco", 0, &stco)].concat())), vec![0u8; 2 * n as usize]].concat();
        let (planned, peak) = crate::test_alloc::peak_during(|| plan(&mut Mem(&file), file.len() as u64).is_ok());
        assert!(!planned, "more separate samples than the cap");
        assert!(peak < 12 << 20, "held {peak} bytes");
    }

    /// A plan is refused before it could read the source backwards or past its end.
    #[test]
    fn a_plan_that_reads_backwards_or_past_the_end_is_refused() {
        assert!(StripPlan::new(vec![Piece::Copy(5..6), Piece::Copy(0..1)], 10).is_err());
        assert!(StripPlan::new(vec![Piece::Copy(0..11)], 10).is_err());
        assert!(StripPlan::new(vec![Piece::Copy(0..4), Piece::Lit(b"x".to_vec()), Piece::Copy(4..10)], 10).is_ok());
    }

    /// The walk scans with one buffer that grows only as far as its reads went.
    #[test]
    fn a_scan_buffer_grows_only_as_far_as_its_reads() {
        let bytes = [b"xxxxrdf+xmliinf".as_slice(), &[0u8; 100]].concat();
        let mut src = Mem(&bytes);
        let mut d = Doc::new(&mut src, bytes.len() as u64);
        for _ in 0..3 {
            assert!(d.holds_ci(0..11, b"RDF+XML").unwrap());
            assert_eq!(d.count(0..15, b"iinf").unwrap(), 1);
        }
        assert!(!d.holds_ci(11..bytes.len() as u64, b"rdf+xml").unwrap());
        assert!(d.scratch.capacity() <= 2 * FIRST_READ, "scans grew it to {}", d.scratch.capacity());
        // A count over many reads finds every match once, across read edges.
        let many = b"iinfx".repeat(10_000);
        let mut src = Mem(&many);
        let mut d = Doc::new(&mut src, many.len() as u64);
        assert_eq!(d.count(0..many.len() as u64, b"iinf").unwrap(), 10_000);
        assert_eq!(d.count(1..many.len() as u64 - 1, b"iinf").unwrap(), 9_999);
    }

    /// A source that counts the bytes read from it.
    struct Counted<S> {
        src: S,
        read: u64,
    }

    impl<S: Read> Read for Counted<S> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.src.read(buf)?;
            self.read += n as u64;
            Ok(n)
        }
    }

    impl<S: Seek> Seek for Counted<S> {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.src.seek(to)
        }
    }

    /// A GPS track whose size and offset tables lie in different chunks, each
    /// several windows long: the walk takes turns between them for every sample,
    /// yet reads the source about once and decrypts each sealed chunk once.
    #[test]
    fn a_walk_between_far_tables_reads_each_chunk_once() {
        let (dir, _g) = at_rest_root();
        let chunk = crate::node::at_rest::DEFAULT_CHUNK_SIZE as usize;
        let n: u32 = 65_536;
        let be = |v: &[u32]| v.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<u8>>();
        let stsz = full(b"stsz", 0, &[be(&[0, n]), vec![0u8; 4 * n as usize]].concat());
        let stsc = full(b"stsc", 0, &be(&[1, 1, 1, 1]));
        let stco = full(b"stco", 0, &[be(&[n]), vec![0u8; 4 * n as usize]].concat());
        let mp4 = [bx(b"ftyp", b"isom\0\0\x02\0isommp41"), bx(b"moov", &meta_trak([stsz, bx(b"free", &vec![0u8; chunk]), stsc, stco].concat()))].concat();
        let len = mp4.len() as u64;
        let mut plain = Counted { src: Cursor::new(&mp4[..]), read: 0 };
        let want = plan(&mut Windowed::new(&mut plain, len), len).map_err(Fault::into_reason).expect("strips");
        assert!(plain.read < 2 * len, "read {} bytes of a {len} byte file", plain.read);
        assert_eq!(want.apply(mp4.clone()), base(&mp4).unwrap());

        let src = dir.path().join("far.mp4");
        crate::node::at_rest::write_all(&src, &mp4).unwrap();
        let mut sealed = crate::node::at_rest::Reader::open(&src).unwrap();
        let opened = || crate::node::at_rest::READER_CHUNKS_OPENED.with(|n| n.get());
        let before = opened();
        let got = plan(&mut Windowed::new(&mut sealed, len), len).map_err(Fault::into_reason).expect("strips");
        let chunks = mp4.len().div_ceil(chunk) as u64;
        assert!(opened() - before <= chunks, "decrypted {} chunks of {chunks}", opened() - before);
        assert_eq!(got.pieces, want.pieces);
        crate::node::at_rest::reset_for_test();
    }

    /// Runs `f` on a thread of its own; None when it is still running after `secs`.
    fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .stack_size(8 << 20)
            .spawn(move || {
                let _ = tx.send(f());
            })
            .expect("spawn");
        rx.recv_timeout(std::time::Duration::from_secs(secs)).ok()
    }

    /// The large pass over a sealed at-rest copy of `raw`: its output, or its error.
    fn pass_sealed(path: &Path, raw: &[u8], ext: &str) -> Result<Vec<u8>, String> {
        crate::node::at_rest::write_all(path, raw).unwrap();
        let mut f = crate::node::at_rest::Reader::open(path)?;
        let (_, clean) = large_clean(&mut f, ext)?;
        let mut r = clean.into_reader(f);
        let mut out = Vec::new();
        r.read_to_end(&mut out).map_err(|e| e.to_string())?;
        r.finish().map_err(|e| e.to_string())?;
        Ok(out)
    }

    /// Every movie and every other file of the strip's tests, sealed at rest past
    /// its first chunk, walks through windows over the sealed file to the base
    /// strip's bytes (or its refusal), and the whole pass sends what
    /// `strip_for_send` sends, in about one pass each.
    #[test]
    fn every_movie_fixture_of_the_strip_streams_from_a_sealed_file() {
        let (dir, _g) = at_rest_root();
        let chunk = crate::node::at_rest::DEFAULT_CHUNK_SIZE as usize;
        let mut cases = movies();
        let mut late = mp4_with_location_padded(chunk as u32 + 4099);
        late.resize(late.len() + chunk + 4099, 0);
        cases.push(("mp4", late));
        let (head, tail) = webm_with_big_block(chunk as u64 + 77);
        cases.push(("webm", [head, vec![0u8; chunk + 77], tail].concat()));
        cases.push(("mp4", [mp4_with_location(), bx(b"free", &vec![0u8; chunk]), bx(b"udta", LOCATION)].concat()));
        cases.extend(others());
        let mut movies_cleaned = 0;
        for (k, (ext, raw)) in cases.into_iter().enumerate() {
            let path = dir.path().join(format!("in{k}.{ext}"));
            crate::node::at_rest::write_all(&path, &raw).unwrap();
            let len = raw.len() as u64;
            let walked = {
                let mut f = crate::node::at_rest::Reader::open(&path).unwrap();
                plan(&mut Windowed::new(&mut f, len), len).map(|p| p.apply(raw.clone())).map_err(Fault::into_reason)
            };
            match (base(&raw), walked) {
                (Ok(w), Ok(g)) => {
                    assert!(w == g, "case {k} ({ext}) differs");
                    movies_cleaned += 1;
                }
                (Err(_), Err(_)) => {}
                (w, g) => panic!("case {k} ({ext}): the strip {:?}, the walker {:?}", w.map(|_| ()), g.map(|_| ())),
            }
            let t = std::time::Instant::now();
            let (p, r) = (path.clone(), raw.clone());
            let got = within(30, move || pass_sealed(&p, &r, ext)).unwrap_or_else(|| panic!("case {k} ({ext}) still running"));
            match strip_for_send(ext, raw.clone()) {
                Ok(want) => assert!(got.as_ref() == Ok(&want), "case {k} ({ext}): the pass differs: {:?}", got.err()),
                Err(_) => assert_eq!(got, Err(REFUSED.to_string()), "case {k} ({ext})"),
            }
            assert!(t.elapsed() < std::time::Duration::from_secs(2), "case {k} ({ext}) took {:?}", t.elapsed());
        }
        assert!(movies_cleaned >= 30);
        crate::node::at_rest::reset_for_test();
    }

    /// A GPS track whose size table and offset table sit in different at-rest
    /// chunks streams in about one pass.
    #[test]
    fn gps_tables_stream_from_an_at_rest_file_in_one_pass() {
        let (dir, _g) = at_rest_root();
        let n: u32 = 16_384;
        let be = |v: &[u32]| v.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<u8>>();
        let stsz = full(b"stsz", 0, &[be(&[0, n]), vec![0u8; 4 * n as usize]].concat());
        let gap = bx(b"free", &vec![0u8; crate::node::at_rest::DEFAULT_CHUNK_SIZE as usize]);
        let stsc = full(b"stsc", 0, &be(&[1, 1, 1, 1]));
        let stco = full(b"stco", 0, &[be(&[n]), vec![0u8; 4 * n as usize]].concat());
        let mp4 = [bx(b"ftyp", b"isom\0\0\x02\0isommp41"), bx(b"moov", &[full(b"mvhd", 0, &[0u8; 96]), meta_trak([stsz, gap, stsc, stco].concat())].concat())].concat();
        let want = strip_for_send("mp4", mp4.clone()).expect("strips");
        let t = std::time::Instant::now();
        let path = dir.path().join("gps.mp4");
        let got = within(30, move || pass_sealed(&path, &mp4, "mp4")).expect("finishes");
        assert_eq!(got, Ok(want));
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "took {:?}", t.elapsed());
        crate::node::at_rest::reset_for_test();
    }

    /// HOL-SEC-310 in the walker: a movie's item list naming Exif and XMP in `mdat`
    /// loses them, wherever the list sits; a list the walk cannot read refuses.
    #[test]
    fn a_movies_items_lose_their_exif_and_xmp() {
        for at in [ItemsIn::Top, ItemsIn::QuickTimeTop, ItemsIn::Moov, ItemsIn::Trak, ItemsIn::Mdia, ItemsIn::GpsTrak, ItemsIn::Udta, ItemsIn::UdtaTop, ItemsIn::Meco] {
            let file = video_with_items(at);
            let got = walked(&mut Mem(&file), &file).unwrap_or_else(|e| panic!("{at:?}: {e}"));
            assert!(!holds(&got, XMP_PACKET) && !holds(&got, b"\0\0\0\x06Exif"), "{at:?}: the items' bytes went");
        }
        // An `iinf` no meta box reads: refused.
        let file = [video_with_items(ItemsIn::Top), bx(b"udta", &bx(b"junk", b"iinf"))].concat();
        assert!(walked(&mut Mem(&file), &file).is_err());
        assert!(base(&file).is_err());
    }

    /// An Insta360 trailer, a top-level clip or Samsung's `sefd` box: the walk
    /// answers as the strip.
    #[test]
    fn the_strips_later_rules_hold_in_the_walk() {
        let insta = [mp4_with_location(), INSTA360_TRAILER.to_vec()].concat();
        assert!(walked(&mut Mem(&insta), &insta).is_err() && base(&insta).is_err());
        let clip = [mp4_with_location(), bx(b"mpvd", &mp4_with_location())].concat();
        let got = walked(&mut Mem(&clip), &clip).unwrap();
        assert!(!holds(&got, LOCATION) && got == base(&clip).unwrap());
        let meco = [mp4_with_location(), bx(b"meco", LOCATION)].concat();
        assert!(!holds(&walked(&mut Mem(&meco), &meco).unwrap(), LOCATION));
        let sef = samsung_mp4();
        assert!(!holds(&walked(&mut Mem(&sef), &sef).unwrap(), SEF_TIME));
    }

    /// A box after `ftyp` whose 64-bit size would wrap the sum past the file's end claims
    /// nothing in the classifier either: the bytes stay unclaimed, as the strip reads them.
    #[test]
    fn a_box_size_that_wraps_claims_nothing_in_the_walk() {
        for back in [0u64, 7, 15] {
            let mut d = 16u32.to_be_bytes().to_vec();
            d.extend_from_slice(b"ftypisom\0\0\0\0");
            d.extend_from_slice(&1u32.to_be_bytes());
            d.extend_from_slice(b"free");
            d.extend_from_slice(&(u64::MAX - back).to_be_bytes());
            d.extend_from_slice(b"hdlr\0\0\0\0\0\0\0\0vide");
            assert_eq!(kind_of(&mut Doc::new(&mut Mem(&d), d.len() as u64), "bin"), Ok(Kind::Plain), "MAX-{back}");
            assert_eq!(strip_for_send("bin", d.clone()).as_deref(), Ok(d.as_slice()), "MAX-{back}");
        }
    }

    /// A top-level recorder key list (`mdta`) naming `keys`, holding `values` (index, value)
    /// in `lists` value lists.
    fn recorder_meta(keys: &[&[u8]], values: &[(u32, &[u8])], lists: usize) -> Vec<u8> {
        let names: Vec<u8> = keys.iter().flat_map(|k| bx(b"mdta", k)).collect();
        let keys = full(b"keys", 0, &[&(keys.len() as u32).to_be_bytes()[..], &names].concat());
        let data = |v: &[u8]| bx(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], v].concat());
        let ilst = |v: &[(u32, &[u8])]| bx(b"ilst", &v.iter().flat_map(|(k, v)| bx(&k.to_be_bytes(), &data(v))).collect::<Vec<u8>>());
        let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"mdta", &[0; 13]].concat());
        let mut kids = vec![hdlr, keys];
        if lists == 1 {
            kids.push(ilst(values));
        } else {
            kids.extend(values.iter().map(|v| ilst(std::slice::from_ref(v))));
        }
        full(b"meta", 0, &kids.concat())
    }

    /// A 3GPP `loci` box naming `LOCATION`.
    fn loci() -> Vec<u8> {
        full(b"loci", 0, &[&[0x15, 0xC7][..], LOCATION, &[0, 0], &[0; 12], b"earth\0"].concat())
    }

    /// A located recording whose `mdat` holds `pad` more bytes than its head carries (the
    /// caller writes them), and a top-level `udta` naming a place to follow them: the head
    /// and the tail.
    fn big_song(pad: u64) -> (Vec<u8>, Vec<u8>) {
        let mut head = sound_with_tags(b"M4A ", true);
        let mdat = head.windows(4).rposition(|w| w == b"mdat").expect("mdat") - 4;
        let size = u32::from_be_bytes(head[mdat..mdat + 4].try_into().unwrap()) as u64 + pad;
        head[mdat..mdat + 4].copy_from_slice(&u32::try_from(size).expect("a 32-bit mdat").to_be_bytes());
        (head, bx(b"udta", &loci()))
    }

    /// Every recording the sound strip must answer for: music and recordings under every
    /// sound brand, located or not, the real files, a QuickTime recording, places at the top
    /// level and past window edges, and a recording laid out `mdat` first.
    fn recordings() -> Vec<(&'static str, Vec<u8>)> {
        let mut v = Vec::new();
        for brand in [b"M4A ", b"M4B ", b"isom", b"mp42", b"dash", b"qt  "] {
            v.push(("m4a", sound_with_tags(brand, false)));
            v.push(("m4a", sound_with_tags(brand, true)));
        }
        for name in [
            "sound_isom_cover.m4a",
            "sound_mdta_keys.m4a",
            "sound_mp42_cover.m4a",
            "sound_located_qt.mov",
            "sound_apple_date.m4a",
            "sound_qt_day.m4a",
            "sound_3gpp_yrrc.3ga",
            "sound_mdta_dates.m4a",
            "sound_prft.m4a",
            "sound_song_tags.m4a",
        ] {
            v.push(("m4a", real(name)));
        }
        v.extend(dated_recordings().into_iter().map(|(_, d, _)| ("m4a", d)));
        let song = sound_with_tags(b"M4A ", true);
        v.push(("m4b", [song.clone(), bx(b"udta", &loci())].concat()));
        let (head, tail) = big_song(150_000);
        v.push(("m4a", [head, vec![0x21; 150_000], tail].concat()));
        let at = |kind: &[u8; 4]| {
            let k = song.windows(4).position(|w| w == kind).expect("box") - 4;
            k..k + u32::from_be_bytes(song[k..k + 4].try_into().unwrap()) as usize
        };
        v.push(("m4a", [&song[at(b"ftyp")], &song[at(b"mdat")], &song[at(b"moov")]].concat()));
        // Places in a track's and the movie's user data, one too long for the byte scan.
        let plain = sound_with_tags(b"M4A ", false);
        let big_loci = full(b"loci", 0, &[&[0x15, 0xC7][..], LOCATION, &[0; 14], &vec![b'n'; 70_000], b"\0"].concat());
        for place in [loci(), big_loci] {
            v.push(("m4a", put_in(&plain, &[b"moov", b"trak"], &bx(b"udta", &place))));
            v.push(("m4a", put_in(&plain, &[b"moov", b"udta"], &place)));
        }
        v
    }

    /// A recording with one date box at each level the walk reads, and that box's place.
    fn dated_recordings() -> Vec<(String, Vec<u8>, Range<usize>)> {
        let song = sound_with_user_data();
        let mut v = Vec::new();
        for (what, date, places) in date_boxes() {
            for path in places {
                let d = put_in(&song, &path, &date);
                let at = d.windows(date.len()).position(|w| w == date).expect("the date box");
                v.push((format!("{what} in {path:?}"), d, at..at + date.len()));
            }
        }
        v
    }

    /// The sound walker, through memory and through windows, cleans `bytes` exactly as
    /// `media_strip::strip_sound` does, refuses where it refuses, and refuses alone only at
    /// a cap. True when the strip cleans it.
    fn agree_sound(bytes: &[u8]) -> bool {
        let mut want = bytes.to_vec();
        let want = crate::node::media_strip::strip_sound(&mut want).map(|()| want);
        let len = bytes.len() as u64;
        let walk = |src: &mut dyn Source| plan_sound(src, len).map(|p| p.apply(bytes.to_vec())).map_err(Fault::into_reason);
        for got in [walk(&mut Mem(bytes)), walk(&mut Windowed::new(Cursor::new(bytes), len))] {
            match (&want, &got) {
                (Ok(w), Ok(g)) => assert!(w == g, "the sound walker's clean differs ({} bytes)", bytes.len()),
                (Err(_), Err(_)) => {}
                (Ok(_), Err(e)) => assert!(e.starts_with(CAP), "the sound walker refuses what the strip cleans: {e}"),
                (Err(e), Ok(_)) => panic!("the sound walker cleans what the strip refuses: {e}"),
            }
        }
        want.is_ok()
    }

    /// The sound walker answers as `strip_sound` on every recording, cut anywhere and broken
    /// thousands of ways, and a recording it cleans loses its place and keeps its tags.
    #[test]
    fn the_sound_walker_matches_on_every_cut_and_broken_recording() {
        let mut rng = Rng(0x500D_0016);
        let (mut cases, mut cleaned) = (0, 0);
        for (_, bytes) in recordings() {
            if agree_sound(&bytes) && holds(&bytes, LOCATION) {
                let got = plan_sound(&mut Mem(&bytes), bytes.len() as u64).map_err(Fault::into_reason).unwrap().apply(bytes.clone());
                assert!(!holds(&got, LOCATION) && !holds(&got, b"PHONE-MODEL"), "the place and the device go");
            }
            let small = bytes.len() < 16 << 10;
            let step = if small { 1 } else { bytes.len() / 300 };
            for cut in (0..bytes.len()).step_by(step) {
                cleaned += agree_sound(&bytes[..cut]) as usize;
                cases += 1;
            }
            for _ in 0..if small { 400 } else { 40 } {
                cleaned += agree_sound(&mutate(&mut rng, &bytes)) as usize;
                cases += 1;
            }
        }
        assert!(cleaned > cases / 40, "the cases still reach the strip's insides ({cleaned} of {cases} cleaned)");
    }

    /// The byte scan for a place reads in runs that double from 64 bytes: a place that
    /// starts anywhere, a run's last bytes included, is still seen (each run holds the 256
    /// bytes after its last start), through memory and through windows.
    #[test]
    fn the_place_scan_sees_a_place_across_every_read_edge() {
        let song = sound_with_tags(b"M4A ", false);
        let key = bx(b"mdta", b"com.example.capture.location.here");
        let hidden = [key.clone(), b"com.apple.quicktime.location".to_vec(), bx(b"\xA9xyz", LOCATION)];
        for place in &hidden {
            for pad in 0..1_100 {
                let d = [song.clone(), bx(b"free", &[vec![0x20; pad], place.clone()].concat())].concat();
                assert!(!agree_sound(&d), "a place {pad} bytes in left with the file");
            }
        }
    }

    /// A movie of sound goes to the streaming walker by its bytes, under a sound's name or
    /// none; a video's name keeps the movie strip, and a sound's name over bytes no format
    /// claims is refused at any size.
    #[test]
    fn a_movie_of_sound_takes_the_streaming_sound_strip() {
        let kind = |d: &[u8], ext: &str| kind_of_file(&mut Cursor::new(d), ext).unwrap();
        let song = sound_with_tags(b"M4A ", true);
        for ext in ["m4a", "m4b", "aac", "3ga", "bin", "", "M4A"] {
            assert_eq!(kind(&song, ext), Kind::Sound, ".{ext}");
        }
        assert_eq!(kind(&song, "mp4"), Kind::Movie, "under a video's name, cleaned as one");
        assert_eq!(kind(&song, "3gp"), Kind::Movie);
        // A movie whose bytes show no track: its name tells sound from video.
        let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isommp41");
        let lost = [ftyp, bx(b"mdat", &[0x21; 64])[..40].to_vec()].concat();
        assert_eq!(kind(&lost, "m4a"), Kind::Sound);
        assert_eq!(kind(&lost, "bin"), Kind::Movie);
        let junk = b"not a recording at all".to_vec();
        assert_eq!(kind(&junk, "m4a"), Kind::Refused);
        assert_eq!(large_clean(&mut Cursor::new(&junk), "m4a").err(), Some(REFUSED.to_string()));
        assert_eq!(kind(&[0xFF, 0xF1, 0x50, 0x80, 0x02, 0x1F, 0xFC, 1, 2, 3], "aac"), Kind::Plain, "a raw AAC stream");
        let (got_kind, got) = large_output(&song, "m4a").expect("cleans");
        assert_eq!(got_kind, Kind::Sound);
        assert!(got == strip_for_send("m4a", song.clone()).unwrap() && !holds(&got, LOCATION) && holds(&got, SONG_TITLE));
    }

    /// A finished copy of a recording is walked again: a cleaned one passes, one that still
    /// names a place, or no longer reads as sound or parses, is refused.
    #[test]
    fn rewalk_refuses_a_recording_with_a_place_left() {
        let (dir, _g) = at_rest_root();
        let copy = dir.path().join("copy.m4a");
        let (mut clean_ones, mut caught) = (0, 0);
        for (ext, raw) in recordings() {
            let Ok(clean) = strip_for_send(ext, raw.clone()) else { continue };
            if kind_of_file(&mut Cursor::new(&raw), ext) != Ok(Kind::Sound) {
                continue;
            }
            crate::node::at_rest::write_all(&copy, &clean).unwrap();
            assert_eq!(rewalk_clean(&copy, ext, Kind::Sound), Ok(true), "a cleaned recording walks clean");
            clean_ones += 1;
            if clean != raw {
                crate::node::at_rest::write_all(&copy, &raw).unwrap();
                assert_eq!(rewalk_clean(&copy, ext, Kind::Sound), Ok(false), "an uncleaned recording is caught");
                caught += 1;
            }
        }
        assert!(clean_ones > 10 && caught > 5, "{clean_ones} clean, {caught} caught");
        // A place where the walk does not look, or a capture key left in a key list.
        let song = strip_for_send("m4a", sound_with_tags(b"M4A ", true)).unwrap();
        // A `loci` too long for the byte scan: only the walk sees it.
        let big_loci = full(b"loci", 0, &[&[0x15, 0xC7][..], LOCATION, &[0; 14], &vec![b'n'; 70_000], b"\0"].concat());
        let only_walked = [song.clone(), bx(b"udta", &big_loci)].concat();
        for left in [[song.clone(), bx(b"free", &loci())].concat(), [song.clone(), bx(b"udta", &loci())].concat(), only_walked] {
            crate::node::at_rest::write_all(&copy, &left).unwrap();
            assert_eq!(rewalk_clean(&copy, "m4a", Kind::Sound), Ok(false));
        }
        // The model key's name, blanked by the strip, written back: no byte scan sees it.
        let mut key_left = song.clone();
        let model = b"com.apple.quicktime.model";
        let blank = nth(&key_left, b"mdta", 2) + 4;
        key_left[blank..blank + model.len()].copy_from_slice(model);
        crate::node::at_rest::write_all(&copy, &key_left).unwrap();
        assert_eq!(rewalk_clean(&copy, "m4a", Kind::Sound), Ok(false), "a capture key left");
        // Cut short in its samples while it still holds a recorder's key list: the strip
        // refuses such a source, so such a copy is no clean one.
        crate::node::at_rest::write_all(&copy, &song[..song.len() - 5]).unwrap();
        assert_eq!(rewalk_clean(&copy, "m4a", Kind::Sound), Ok(false), "cut short with a key list");
        crate::node::at_rest::write_all(&copy, b"not a recording at all").unwrap();
        assert_eq!(rewalk_clean(&copy, "m4a", Kind::Sound), Ok(false), "no longer sound");
        // Review F1: the key names blanked, the values they named left in place (what a plan
        // made from one reading streams over another).
        let raw = sound_with_tags(b"M4A ", true);
        let ilst = song.windows(4).rposition(|w| w == b"ilst").unwrap() - 4;
        let end = ilst + u32::from_be_bytes(song[ilst..ilst + 4].try_into().unwrap()) as usize;
        let mut values_left = song.clone();
        values_left[ilst..end].copy_from_slice(&raw[ilst..end]);
        assert!(holds(&values_left, LOCATION) && holds(&values_left, b"PHONE-MODEL"), "premise: the values are back");
        crate::node::at_rest::write_all(&copy, &values_left).unwrap();
        assert_eq!(rewalk_clean(&copy, "m4a", Kind::Sound), Ok(false), "a blanked key's value left");
        // A value naming no key, kept.
        let mut stray = song.clone();
        let first = ilst + 8;
        stray[first + 4..first + 8].copy_from_slice(&9u32.to_be_bytes());
        crate::node::at_rest::write_all(&copy, &stray).unwrap();
        assert_eq!(rewalk_clean(&copy, "m4a", Kind::Sound), Ok(false), "a value naming no key");
        // Review residual: a second value list in a recorder's key list.
        let second = [song.clone(), recorder_meta(&[b"title"], &[(1, SONG_TITLE), (1, LOCATION)], 2)].concat();
        crate::node::at_rest::write_all(&copy, &second).unwrap();
        assert!(rewalk_clean(&copy, "m4a", Kind::Sound) != Ok(true), "a second value list");
        // Review F2: a plain copy is judged again: still plain, or refused.
        crate::node::at_rest::write_all(&copy, &raw).unwrap();
        assert_eq!(rewalk_clean(&copy, "bin", Kind::Plain), Ok(false), "a recording is no plain copy");
        crate::node::at_rest::write_all(&copy, b"just some text").unwrap();
        assert_eq!(rewalk_clean(&copy, "bin", Kind::Plain), Ok(true));
        let mut broken = song;
        let trak = nth(&broken, b"trak", 0) - 4;
        broken[trak..trak + 4].copy_from_slice(&0x7FFF_FFFFu32.to_be_bytes());
        crate::node::at_rest::write_all(&copy, &broken).unwrap();
        assert_eq!(rewalk_clean(&copy, "m4a", Kind::Sound), Err(REFUSED.to_string()), "a walk that fails");
        crate::node::at_rest::reset_for_test();
    }

    /// The large pass over a 64 MiB recording holds a few windows, never the file, finds a
    /// place past its samples, and gives the strip's exact bytes.
    #[test]
    fn a_large_recording_streams_through_the_strip_in_bounded_memory() {
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        let path = dir.path().join("book.m4b");
        let (head, tail) = big_song(LARGE);
        sparse_file(&path, &head, LARGE, &tail);
        let ((digest, len), peak) = crate::test_alloc::peak_during(|| {
            let mut f = std::fs::File::open(&path).unwrap();
            let (kind, clean) = large_clean(&mut f, "m4b").expect("a large recording strips");
            assert_eq!(kind, Kind::Sound);
            let mut r = clean.into_reader(f);
            let out = sha(&mut r);
            r.finish().expect("the source ended where planned");
            out
        });
        assert!(peak < 3 << 20, "the strip held {peak} bytes at once");
        let whole = strip_for_send("m4b", std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(len, whole.len() as u64);
        assert_eq!(digest, sha(&mut Cursor::new(&whole)).0, "the strip's bytes");
        assert!(!holds(&whole, LOCATION) && !holds(&whole, b"PHONE-MODEL") && holds(&whole, SONG_TITLE));
    }

    /// The sound walker zeroes a recording's header times exactly where the strip does,
    /// through memory and through windows: a version 1 header's 64-bit times and a real
    /// ffmpeg recording's included, its title and samples kept.
    #[test]
    fn the_sound_walker_zeroes_a_recordings_header_times() {
        for (ext, raw) in [("m4a", sound_with_tags(b"M4A ", false)), ("m4b", sound_with_tags(b"M4B ", true)), ("m4a", real("sound_dated.m4a"))] {
            assert!(header_times(&raw).iter().all(|r| raw[r.clone()].iter().any(|b| *b != 0)), "premise: dated");
            let len = raw.len() as u64;
            for got in [plan_sound(&mut Mem(&raw), len), plan_sound(&mut Windowed::new(Cursor::new(&raw), len), len)] {
                let got = got.map_err(Fault::into_reason).expect("plans").apply(raw.clone());
                assert!(header_times(&got).iter().all(|r| got[r.clone()].iter().all(|b| *b == 0)), "{ext}: every time zeroed");
                assert!(holds(&got, SONG_TITLE) && got.len() == raw.len(), "{ext}");
            }
            let (kind, sent) = large_output(&raw, ext).expect("cleans");
            assert_eq!(kind, Kind::Sound);
            assert_eq!(sent, strip_for_send(ext, raw.clone()).unwrap(), "{ext}: the large pass sends the strip's bytes");
        }
        let plain = sound_with_tags(b"M4A ", false);
        let got = plan_sound(&mut Mem(&plain), plain.len() as u64).map_err(Fault::into_reason).unwrap().apply(plain.clone());
        assert_eq!(got, undated(&plain), "nothing but the times changes");
        // A second media box in a track, a second media header in one: as a video's walk,
        // only the first media box's first header is zeroed.
        let mdhd = full(b"mdhd", 0, &[&[0x44; 8][..], &[0, 0, 0x03, 0xE8, 0, 0, 0x03, 0xE8, 0x55, 0xC4, 0, 0]].concat());
        for extra in [put_in(&plain, &[b"moov", b"trak"], &bx(b"mdia", &mdhd)), put_in(&plain, &[b"moov", b"trak", b"mdia"], &mdhd)] {
            assert!(agree_sound(&extra), "cleans");
            let got = plan_sound(&mut Mem(&extra), extra.len() as u64).map_err(Fault::into_reason).unwrap().apply(extra.clone());
            assert!(holds(&got, &[0x44; 8]) && !holds(&got, &STAMP), "only the first header of the first media box");
        }
    }

    /// A recording's copy re-walks with its header times zeroed, as a movie's copy does:
    /// one time byte left in any header is caught, and a header too short for its times
    /// refuses the copy.
    #[test]
    fn rewalk_refuses_a_recording_with_a_date_left() {
        let (dir, _g) = at_rest_root();
        let copy = dir.path().join("copy.m4a");
        for raw in [sound_with_tags(b"M4A ", true), real("sound_dated.m4a")] {
            let clean = strip_for_send("m4a", raw.clone()).unwrap();
            crate::node::at_rest::write_all(&copy, &clean).unwrap();
            assert_eq!(rewalk_clean(&copy, "m4a", Kind::Sound), Ok(true), "a cleaned recording walks clean");
            for r in header_times(&clean) {
                for at in [r.start, r.end - 1] {
                    let mut dated = clean.clone();
                    dated[at] = 0x55;
                    crate::node::at_rest::write_all(&copy, &dated).unwrap();
                    assert_eq!(rewalk_clean(&copy, "m4a", Kind::Sound), Ok(false), "a time byte left at {at}");
                }
            }
        }
        // An `mdhd` cut to 7 bytes after its version, a `free` box filling the rest.
        let clean = strip_for_send("m4a", sound_with_tags(b"M4A ", false)).unwrap();
        let at = nth(&clean, b"mdhd", 0) - 4;
        let len = u32::from_be_bytes(clean[at..at + 4].try_into().unwrap()) as usize;
        let short = full(b"mdhd", 0, &[0; 7]);
        let pad = len - short.len();
        let free = [&(pad as u32).to_be_bytes()[..], b"free", &vec![0; pad - 8]].concat();
        let bad = [&clean[..at], &short, &free, &clean[at + len..]].concat();
        crate::node::at_rest::write_all(&copy, &bad).unwrap();
        assert_eq!(rewalk_clean(&copy, "m4a", Kind::Sound), Err(REFUSED.to_string()), "no whole time to judge");
        crate::node::at_rest::reset_for_test();
    }

    /// Every date box a recording may carry is freed by the walker, whichever way its
    /// header falls across a window's edge, and nothing else but the header times changes.
    #[test]
    fn the_sound_walker_frees_every_date_box_across_window_edges() {
        let piff = bx(b"uuid", &[0xD0; 40]);
        for (what, d, at) in dated_recordings() {
            let moov = nth(&d, b"moov", 0) - 4;
            for back in 0..(at.len() + 9).min(48) {
                // A box before the movie puts the date `back` bytes before the edge.
                let pad = WINDOW - back - at.start;
                let f = [&d[..moov], &bx(b"skip", &vec![0; pad - 8]), &d[moov..]].concat();
                let start = at.start + pad;
                let len = f.len() as u64;
                let mut want = undated(&f);
                want[start..start + at.len()].copy_from_slice(&freed(&d[at.clone()]));
                let got = plan_sound(&mut Windowed::new(Cursor::new(&f), len), len).map_err(Fault::into_reason).expect("plans").apply(f.clone());
                assert!(got == want, "{what}, {back} bytes before the edge");
                assert_eq!(strip_for_send("m4a", f), Ok(want), "{what}");
            }
        }
        // A `uuid` box that is no XMP packet stays.
        let kept = [sound_with_tags(b"M4A ", false), piff].concat();
        let got = plan_sound(&mut Mem(&kept), kept.len() as u64).map_err(Fault::into_reason).expect("plans").apply(kept.clone());
        assert_eq!(got, undated(&kept));
    }

    /// A finished copy with one date box left, or a date key's value, is refused: in a
    /// recording at each level the strip frees it, in a video its wall clock (review F1, F2).
    #[test]
    fn rewalk_refuses_a_copy_with_a_date_box_left() {
        let (dir, _g) = at_rest_root();
        let copy = dir.path().join("copy.m4a");
        let walk = |d: &[u8], kind| {
            crate::node::at_rest::write_all(&copy, d).unwrap();
            rewalk_clean(&copy, if kind == Kind::Sound { "m4a" } else { "mp4" }, kind)
        };
        for (what, d, at) in dated_recordings() {
            let mut clean = strip_for_send("m4a", d.clone()).unwrap();
            assert_eq!(walk(&clean, Kind::Sound), Ok(true), "{what}");
            clean[at.clone()].copy_from_slice(&d[at]);
            assert_eq!(walk(&clean, Kind::Sound), Ok(false), "{what} left");
        }
        let clean = strip_for_send("m4a", sound_with_tags(b"M4A ", false)).unwrap();
        for name in [&b"creation_time"[..], b"date", b"Date", b"com.example.creationdate"] {
            let left = [clean.clone(), recorder_meta(&[name], &[(1, DAY)], 1)].concat();
            assert_eq!(walk(&left, Kind::Sound), Ok(false), "{}", String::from_utf8_lossy(name));
        }
        let kept = [clean, bx(b"uuid", &[0xD0; 40]), recorder_meta(&[b"title"], &[(1, SONG_TITLE)], 1)].concat();
        assert_eq!(walk(&kept, Kind::Sound), Ok(true), "a player's box and a title stay");
        let video = strip_for_send("mp4", real("video_prft.mp4")).unwrap();
        assert_eq!(walk(&video, Kind::Movie), Ok(true));
        let clock = date_boxes().pop().expect("prft").1;
        assert_eq!(walk(&[video, clock].concat(), Kind::Movie), Ok(false), "a video's wall clock left");
        crate::node::at_rest::reset_for_test();
    }
}

#[cfg(test)]
mod sound_fuzz {
    //! The hostile review's structured recordings (B/rev-sound, Dec 11): shuffled boxes, both
    //! key list layouts, 64-bit sizes, window-crossing samples, cut anywhere.
    use super::*;
    use crate::node::media_strip::fixtures::*;
    use std::io::Cursor;

    struct Rng(u64);
    impl Rng {
        fn n(&mut self, m: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % m.max(1)
        }
        fn b(&mut self) -> bool {
            self.n(2) == 0
        }
    }

    fn bx64(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&1u32.to_be_bytes()[..], kind, &((body.len() + 16) as u64).to_be_bytes(), body].concat()
    }

    fn boxed(r: &mut Rng, kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        if r.n(5) == 0 { bx64(kind, body) } else { bx(kind, body) }
    }

    fn hdlr(h: &[u8; 4]) -> Vec<u8> {
        full(b"hdlr", 0, &[&[0u8; 4][..], h, &[0; 12], b"H\0"].concat())
    }

    fn data(v: &[u8]) -> Vec<u8> {
        bx(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], v].concat())
    }

    fn recorder(r: &mut Rng) -> Vec<u8> {
        let names: [&[u8]; 10] = [
            b"creation_time",
            b"date",
            b"DATE",
            b"com.example.creationDate",
            b"com.apple.quicktime.location.ISO6709",
            b"com.apple.quicktime.make",
            b"com.apple.quicktime.model",
            b"com.apple.quicktime.creationdate",
            b"com.apple.quicktime.title",
            b"com.android.capture.fps",
        ];
        let n = 1 + r.n(5) as usize;
        let mut ks = Vec::new();
        let mut items = Vec::new();
        for i in 0..n {
            ks.push(bx(b"mdta", names[r.n(10) as usize]));
            if r.n(6) != 0 {
                items.push(bx(&((i + 1) as u32).to_be_bytes(), &data(b"VALUE-SECRET")));
            }
        }
        if r.b() {
            items.reverse();
        }
        let keys = full(b"keys", 0, &[&(n as u32).to_be_bytes()[..], &ks.concat()].concat());
        let ilst = boxed(r, b"ilst", &items.concat());
        let mut kids = [hdlr(b"mdta"), keys, ilst];
        if r.n(4) == 0 {
            kids.swap(1, 2);
        }
        if r.n(3) == 0 {
            // QuickTime layout: no version/flags.
            bx(b"meta", &kids.concat())
        } else {
            full(b"meta", 0, &kids.concat())
        }
    }

    fn place(r: &mut Rng) -> Vec<u8> {
        match r.n(3) {
            0 => bx(b"\xA9xyz", &[&[0, LOCATION.len() as u8 + 1, 0x15, 0xC7][..], LOCATION, b"/"].concat()),
            1 => full(b"loci", 0, &[&[0x15, 0xC7][..], LOCATION, &[0, 0], &[0; 12], b"earth\0"].concat()),
            _ => bx(b"\xA9xyz", &[&[0, 200, 0x15, 0xC7][..], &vec![b'9'; 200 + r.n(400) as usize]].concat()),
        }
    }

    /// A date box, or a `uuid` box that is no XMP packet.
    fn date(r: &mut Rng) -> Vec<u8> {
        let mut all = date_boxes();
        let k = r.n(all.len() as u64 + 1) as usize;
        if k == all.len() { bx(b"uuid", &[0xD0; 40]) } else { all.swap_remove(k).1 }
    }

    fn udta(r: &mut Rng) -> Vec<u8> {
        let mut kids = Vec::new();
        for _ in 0..r.n(4) {
            kids.push(match r.n(5) {
                0 | 1 => place(r),
                2 => recorder(r),
                3 => date(r),
                _ => full(b"meta", 0, &[hdlr(b"mdir"), bx(b"ilst", &bx(b"\xA9nam", &data(SONG_TITLE)))].concat()),
            });
        }
        let mut body = kids.concat();
        if r.b() {
            body.extend([0, 0, 0, 0]);
        }
        boxed(r, b"udta", &body)
    }

    fn trak(r: &mut Rng) -> Vec<u8> {
        let mdia = bx(b"mdia", &[full(b"mdhd", 0, &[0; 20]), hdlr(if r.n(5) == 0 { b"text" } else { b"soun" })].concat());
        let mut kids = vec![full(b"tkhd", 0, &[0; 80]), mdia];
        if r.b() {
            kids.push(udta(r));
        }
        if r.n(4) == 0 {
            kids.push(recorder(r));
        }
        if r.n(4) == 0 {
            kids.push(date(r));
        }
        boxed(r, b"trak", &kids.concat())
    }

    fn recording(r: &mut Rng) -> Vec<u8> {
        let ftyp = bx(b"ftyp", &[if r.b() { &b"M4A "[..] } else { b"isom" }, &[0, 0, 2, 0], b"isomM4A "].concat());
        let mut moov_kids = vec![full(b"mvhd", 0, &[0; 96])];
        for _ in 0..1 + r.n(3) {
            moov_kids.push(trak(r));
        }
        for _ in 0..r.n(3) {
            moov_kids.push(match r.n(3) {
                0 => udta(r),
                1 => recorder(r),
                _ => date(r),
            });
        }
        let moov = boxed(r, b"moov", &moov_kids.concat());
        let pad = [0usize, 100, 65_000, 65_530, 131_000, 200_000][r.n(6) as usize] + r.n(300) as usize;
        let mdat = boxed(r, b"mdat", &vec![0x21; pad]);
        let mut top = vec![moov, mdat];
        for _ in 0..r.n(3) {
            top.push(match r.n(4) {
                0 => udta(r),
                1 => recorder(r),
                2 => date(r),
                _ => bx(b"free", &vec![0; r.n(70_000) as usize]),
            });
        }
        // Shuffle the boxes after ftyp.
        for i in (1..top.len()).rev() {
            let j = r.n(i as u64 + 1) as usize;
            top.swap(i, j);
        }
        let mut out = [vec![ftyp], top].concat().concat();
        if r.n(8) == 0 {
            // A last box sized 0 (to the end).
            let k = out.windows(4).rposition(|w| w == b"mdat").unwrap() - 4;
            if u32::from_be_bytes(out[k..k + 4].try_into().unwrap()) != 1 && k + u32::from_be_bytes(out[k..k + 4].try_into().unwrap()) as usize == out.len() {
                out[k..k + 4].copy_from_slice(&0u32.to_be_bytes());
            }
        }
        out
    }

    fn agree(bytes: &[u8]) -> (bool, bool) {
        let mut want = bytes.to_vec();
        let want = crate::node::media_strip::strip_sound(&mut want).map(|()| want);
        let len = bytes.len() as u64;
        let walk = |src: &mut dyn Source| plan_sound(src, len).map(|p| p.apply(bytes.to_vec())).map_err(Fault::into_reason);
        for got in [walk(&mut Mem(bytes)), walk(&mut Windowed::new(Cursor::new(bytes), len))] {
            match (&want, &got) {
                (Ok(w), Ok(g)) => assert!(w == g, "differs ({} bytes)", bytes.len()),
                (Err(_), Err(_)) => {}
                (Ok(_), Err(e)) => assert!(e.starts_with(CAP), "walker refuses what strip cleans: {e}"),
                (Err(e), Ok(_)) => panic!("walker cleans what strip refuses: {e}"),
            }
        }
        if let Ok(w) = &want {
            let c = sound_copy_clean(&mut Mem(w), len).map_err(Fault::into_reason);
            assert_eq!(c, Ok(true), "a cleaned recording does not re-walk clean");
            return (true, w.windows(LOCATION.len()).any(|x| x == LOCATION));
        }
        (false, false)
    }

    /// Every structured recording and its cuts: the walker answers as the strip, and every
    /// recording it cleans re-walks clean.
    #[test]
    fn the_sound_walker_matches_on_structured_recordings() {
        let mut r = Rng(0x1234_5678_9ABC_DEF1);
        let (mut n, mut ok, mut loc_left) = (0, 0, 0);
        for _ in 0..1500 {
            let rec = recording(&mut r);
            let (cleaned, left) = agree(&rec);
            n += 1;
            ok += cleaned as usize;
            loc_left += left as usize;
            // Cuts across window edges.
            for _ in 0..3 {
                let cut = r.n(rec.len() as u64) as usize;
                agree(&rec[..cut]);
            }
        }
        assert!(ok > 100, "{n} recordings, {ok} cleaned, {loc_left} with the location's bytes left");
    }
}
