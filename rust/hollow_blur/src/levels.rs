//! What to give up when the device is too slow. Time decides, so a hot, throttled phone shows
//! up by itself.

/// How much is given up. There is no level that reuses a mask: one picture later it shows the
/// room beside whoever moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Level {
    Full = 1,
    /// The picture goes out one size smaller (1080, 720, 480 lines) where there is one, and
    /// the room is blurred from a coarser copy.
    Smaller = 2,
    /// No mask at all: the whole picture blurred, and the person is told.
    Whole = 3,
}

impl Level {
    pub(crate) fn from_u8(v: u8) -> Option<Level> {
        [Level::Full, Level::Smaller, Level::Whole]
            .into_iter()
            .find(|l| *l as u8 == v)
    }
}

const WINDOW: f64 = 2.0;
/// Share of the frame interval the filter may take.
const TOO_MUCH: f64 = 0.40;
/// Under this share for `CALM` seconds, one level comes back.
const LITTLE: f64 = 0.20;
const CALM: f64 = 30.0;
/// A picture that keeps changing its mind is worse than a smaller one.
const MAX_UPS: u8 = 2;
/// More pictures a second than this and the camera is asked for 30 before anything is given up.
const FAST: f64 = 45.0;
/// How long the camera gets to come down to 30.
const GRACE: f64 = 6.0;

/// Watches the time each picture takes and picks the level.
pub struct Levels {
    level: Level,
    window: Option<f64>,
    spent: f64,
    pictures: u32,
    calm_since: Option<f64>,
    asked_30: Option<f64>,
    ups: u8,
}

impl Levels {
    pub fn new(start: Level) -> Self {
        Levels {
            level: start,
            window: None,
            spent: 0.0,
            pictures: 0,
            calm_since: None,
            asked_30: None,
            ups: 0,
        }
    }

    pub fn level(&self) -> Level {
        self.level
    }

    /// True once 60 pictures a second proved too many for this device.
    pub fn wants_30(&self) -> bool {
        self.asked_30.is_some()
    }

    /// Forgets the running window (the camera stood still); the level stays.
    pub fn restart(&mut self) {
        self.window = None;
        self.calm_since = None;
    }

    /// One picture done at `now`, after `spent` (both in seconds).
    pub fn picture(&mut self, now: f64, spent: f64) {
        let Some(start) = self.window else {
            // The window opens with this picture's end, so its own time stays out.
            self.window = Some(now);
            (self.spent, self.pictures) = (0.0, 0);
            return;
        };
        self.spent += spent;
        self.pictures += 1;
        let took = now - start;
        if took < WINDOW {
            return;
        }
        let share = self.spent / took;
        let rate = self.pictures as f64 / took;
        self.window = Some(now);
        (self.spent, self.pictures) = (0.0, 0);
        if share > TOO_MUCH {
            self.calm_since = None;
            if rate > FAST {
                let asked = *self.asked_30.get_or_insert(now);
                if now - asked < GRACE {
                    return;
                }
            }
            self.level = match self.level {
                Level::Full => Level::Smaller,
                Level::Smaller | Level::Whole => Level::Whole,
            };
        } else if share < LITTLE && self.level != Level::Full && self.ups < MAX_UPS {
            let since = *self.calm_since.get_or_insert(start);
            if now - since >= CALM {
                self.level = match self.level {
                    Level::Whole => Level::Smaller,
                    Level::Smaller | Level::Full => Level::Full,
                };
                self.ups += 1;
                self.calm_since = None;
            }
        } else {
            self.calm_since = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `secs` seconds at `fps` with every picture taking `ms`.
    fn run(l: &mut Levels, t: &mut f64, fps: f64, ms: f64, secs: f64) {
        let n = (secs * fps).round() as usize;
        for _ in 0..n {
            *t += 1.0 / fps;
            l.picture(*t, ms / 1e3);
        }
    }

    #[test]
    fn too_slow_goes_down_level_by_level_and_not_back_soon() {
        let (mut l, mut t) = (Levels::new(Level::Full), 0.0);
        run(&mut l, &mut t, 30.0, 13.0, 20.0);
        assert_eq!(l.level(), Level::Full, "39 % is allowed");
        l.restart();
        run(&mut l, &mut t, 30.0, 14.0, 2.1);
        assert_eq!(l.level(), Level::Smaller, "42 % is not");
        run(&mut l, &mut t, 30.0, 14.0, 2.1);
        assert_eq!(l.level(), Level::Whole);
        run(&mut l, &mut t, 30.0, 30.0, 20.0);
        assert_eq!(l.level(), Level::Whole, "there is nothing below");
        run(&mut l, &mut t, 30.0, 10.0, 60.0);
        assert_eq!(l.level(), Level::Whole, "30 % is no reason to go up");
        assert!(!l.wants_30());
    }

    #[test]
    fn a_calm_half_minute_brings_one_level_back_twice_at_most() {
        let (mut l, mut t) = (Levels::new(Level::Whole), 0.0);
        run(&mut l, &mut t, 30.0, 2.0, 28.0);
        assert_eq!(l.level(), Level::Whole);
        run(&mut l, &mut t, 30.0, 10.0, 2.1);
        run(&mut l, &mut t, 30.0, 2.0, 28.0);
        assert_eq!(
            l.level(),
            Level::Whole,
            "a busy moment starts the wait again"
        );
        run(&mut l, &mut t, 30.0, 2.0, 6.0);
        assert_eq!(l.level(), Level::Smaller);
        run(&mut l, &mut t, 30.0, 2.0, 34.0);
        assert_eq!(l.level(), Level::Full);
        l.restart();
        run(&mut l, &mut t, 30.0, 14.0, 2.1);
        assert_eq!(l.level(), Level::Smaller);
        run(&mut l, &mut t, 30.0, 2.0, 120.0);
        assert_eq!(l.level(), Level::Smaller, "twice is enough");
    }

    #[test]
    fn at_60_the_camera_is_asked_for_30_first() {
        let (mut l, mut t) = (Levels::new(Level::Full), 0.0);
        run(&mut l, &mut t, 60.0, 9.0, 4.0);
        assert!(l.wants_30());
        assert_eq!(l.level(), Level::Full);
        // It came down: 9 ms is fine at 30.
        run(&mut l, &mut t, 30.0, 9.0, 30.0);
        assert_eq!(l.level(), Level::Full);
        // One that cannot come down gives up something else.
        let (mut l, mut t) = (Levels::new(Level::Full), 0.0);
        run(&mut l, &mut t, 60.0, 9.0, 9.0);
        assert_eq!(l.level(), Level::Smaller);
    }

    #[test]
    fn time_standing_still_is_not_calm() {
        let (mut l, mut t) = (Levels::new(Level::Smaller), 0.0);
        run(&mut l, &mut t, 30.0, 2.0, 5.0);
        l.restart();
        t += 600.0;
        run(&mut l, &mut t, 30.0, 2.0, 20.0);
        assert_eq!(l.level(), Level::Smaller);
    }
}
