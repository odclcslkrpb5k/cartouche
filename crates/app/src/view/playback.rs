//! Animation playback (docs/plan.md §4.5, §5): which frame is showing, when the next is due,
//! and when to stop. Plain state and arithmetic, tested on its own; the session renders and
//! presents.

use crate::decode::FrameInfo;
use std::time::{Duration, Instant};

/// An animation being played.
#[derive(Debug)]
pub(super) struct Playback {
    /// The frame showing, its delay, and the frames in a pass once known.
    pub(super) frame: u32,
    delay: Duration,
    pub(super) count: Option<u32>,
    /// Passes in all (0: forever), and passes finished.
    passes: u32,
    done: u32,
    pub(super) paused: bool,
    /// Played out: the last frame of the last pass stays.
    pub(super) stopped: bool,
    /// When the frame showing was due: the next is due its delay later (absolute deadlines,
    /// docs/plan.md §5), whenever it was in fact drawn.
    due: Instant,
}

impl Playback {
    /// Playback from the frame `shown` describes, shown at `now`.
    pub(super) fn new(shown: FrameInfo, now: Instant) -> Self {
        Self {
            frame: shown.index,
            delay: Duration::from_millis(u64::from(shown.delay_ms)),
            count: shown.count,
            passes: shown.passes,
            done: 0,
            paused: false,
            stopped: false,
            due: now,
        }
    }

    /// The frame showing, as the helper described it.
    pub(super) fn info(&self) -> FrameInfo {
        FrameInfo {
            index: self.frame,
            delay_ms: u32::try_from(self.delay.as_millis()).unwrap_or(u32::MAX),
            count: self.count,
            passes: self.passes,
        }
    }

    /// When the next frame is due, if playing.
    pub(super) fn next_due(&self) -> Option<Instant> {
        (!self.paused && !self.stopped)
            .then(|| self.due.checked_add(self.delay).unwrap_or(self.due))
    }

    /// The frame to draw ahead: the one after the frame showing.
    pub(super) fn next_index(&self) -> u32 {
        self.frame.saturating_add(1)
    }

    /// Whether `drawn`, asked for as `asked`, ends the playback: it wrapped to the start (a pass
    /// is over) and every pass has been played. Then it is not shown; the last frame stays.
    pub(super) fn ends_with(&mut self, asked: u32, drawn: FrameInfo) -> bool {
        self.count = drawn.count.or(self.count);
        let wrapped = drawn.index < asked;
        if wrapped {
            self.done = self.done.saturating_add(1);
            if self.passes != 0 && self.done >= self.passes {
                self.stopped = true;
                return true;
            }
        }
        false
    }

    /// `drawn` is showing now, at its deadline (or at `now`, if more than a frame late: a stall
    /// does not make the frames after it race to catch up).
    pub(super) fn shown(&mut self, drawn: FrameInfo, now: Instant) {
        let due = self.next_due().unwrap_or(now);
        let late = now.checked_duration_since(due).unwrap_or_default();
        self.due = if late > self.delay.max(Duration::from_millis(1)) { now } else { due };
        self.frame = drawn.index;
        self.delay = Duration::from_millis(u64::from(drawn.delay_ms));
        self.count = drawn.count.or(self.count);
    }

    /// `drawn` shows because of a step or a re-render, not the clock.
    pub(super) fn jumped(&mut self, drawn: FrameInfo, now: Instant) {
        self.frame = drawn.index;
        self.delay = Duration::from_millis(u64::from(drawn.delay_ms));
        self.count = drawn.count.or(self.count);
        self.due = now;
    }

    /// Space: paused, or playing again from the frame showing (its delay from now).
    pub(super) fn toggle_pause(&mut self, now: Instant) {
        self.paused = !self.paused;
        if !self.paused {
            self.stopped = false;
            self.done = 0;
            self.due = now;
        }
    }

    /// The frame a step goes to: `.` the next, `,` the previous (`None` before frame 0 while the
    /// count is not yet known).
    pub(super) fn step_target(&self, forward: bool) -> Option<u32> {
        if forward {
            return Some(self.frame.saturating_add(1));
        }
        match (self.frame, self.count) {
            (0, Some(count)) => Some(count.saturating_sub(1)),
            (0, None) => None,
            (n, _) => Some(n.saturating_sub(1)),
        }
    }

    /// The title's part while paused: `paused 3/17` (1-based), or `paused 3` before the count is
    /// known; nothing while playing (the title is never updated per frame, docs/plan.md §4.6).
    pub(super) fn title(&self) -> Option<String> {
        if !self.paused {
            return None;
        }
        let at = self.frame.saturating_add(1);
        Some(match self.count {
            Some(count) => format!("paused {at}/{count}"),
            None => format!("paused {at}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Playback;
    use crate::decode::FrameInfo;
    use std::time::{Duration, Instant};

    fn f(index: u32, delay_ms: u32) -> FrameInfo {
        FrameInfo { index, delay_ms, count: None, passes: 2 }
    }

    #[test]
    fn deadlines_are_absolute_and_a_stall_resyncs() {
        let t0 = Instant::now();
        let ms = |n| Duration::from_millis(n);
        let mut p = Playback::new(f(0, 100), t0);
        assert_eq!(p.next_due(), Some(t0 + ms(100)));
        // Drawn 7 ms late: the next is still due on the grid, not 100 ms after the late one.
        p.shown(f(1, 50), t0 + ms(107));
        assert_eq!(p.next_due(), Some(t0 + ms(150)));
        // Exactly a frame late (150 + 50): still on the grid.
        p.shown(f(2, 40), t0 + ms(200));
        assert_eq!(p.next_due(), Some(t0 + ms(190)));
        assert_eq!(p.next_index(), 3, "the frame after the one showing");
        // A stall of more than a frame: the grid restarts from now, no catching up.
        p.shown(f(3, 40), t0 + ms(400));
        assert_eq!(p.next_due(), Some(t0 + ms(440)));
        assert_eq!(p.next_index(), 4);
    }

    #[test]
    fn the_last_pass_ends_on_its_last_frame() {
        let t0 = Instant::now();
        let mut p = Playback::new(f(0, 100), t0);
        let wrap = FrameInfo { count: Some(3), ..f(0, 100) };
        assert!(!p.ends_with(1, f(1, 100)));
        assert!(!p.ends_with(3, wrap), "the first pass is over; one more to play");
        assert_eq!(p.count, Some(3));
        assert!(p.ends_with(3, wrap), "the second pass is over: stop");
        assert!(p.stopped);
        assert_eq!(p.next_due(), None);
        // Forever never stops.
        let mut forever = Playback::new(FrameInfo { passes: 0, ..f(0, 100) }, t0);
        for _ in 0..10 {
            assert!(!forever.ends_with(3, wrap));
        }
    }

    #[test]
    fn pause_steps_and_the_title() {
        let t0 = Instant::now();
        let mut p = Playback::new(f(0, 100), t0);
        assert_eq!(p.title(), None, "nothing while playing");
        p.toggle_pause(t0);
        assert_eq!(p.next_due(), None);
        assert_eq!(p.title().as_deref(), Some("paused 1"));
        assert_eq!(p.step_target(false), None, "before frame 0 with no count yet");
        assert_eq!(p.step_target(true), Some(1));
        p.jumped(FrameInfo { count: Some(17), ..f(2, 100) }, t0);
        assert_eq!(p.title().as_deref(), Some("paused 3/17"));
        p.jumped(FrameInfo { count: Some(17), ..f(0, 100) }, t0);
        assert_eq!(p.step_target(false), Some(16), "back from 0 wraps once the count is known");
        p.toggle_pause(t0 + Duration::from_millis(5));
        assert_eq!(p.next_due(), Some(t0 + Duration::from_millis(105)));
    }
}
