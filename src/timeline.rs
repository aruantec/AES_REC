//! Maps the clock of the computer to the time inside the recording.
//!
//! Every pause is cut out, so picture and sound continue without a gap. The
//! spans are kept: a picture or a sound block that arrives late still lands at
//! the right place, even if the recording has been paused in the meantime.

use std::sync::Mutex;

/// All times are counted in steps of 100 nanoseconds.
pub const SECOND: i64 = 10_000_000;

#[derive(Default)]
pub struct Timeline(Mutex<Vec<Span>>);

#[derive(Clone, Copy)]
struct Span {
    from: i64,
    to: Option<i64>,
}

/// The part of a block that belongs into the recording.
#[derive(Debug, PartialEq, Eq)]
pub struct Part {
    /// Where the part begins inside the block.
    pub offset: i64,
    /// Where the part begins inside the recording.
    pub at: i64,
    pub length: i64,
}

impl Timeline {
    pub fn resume(&self, now: i64) {
        let mut spans = self.0.lock().unwrap();
        let from = match spans.last() {
            Some(Span { to: None, .. }) => return,
            Some(Span { to: Some(end), .. }) => now.max(*end),
            None => now,
        };
        spans.push(Span { from, to: None });
    }

    pub fn pause(&self, now: i64) {
        if let Some(span) = self.0.lock().unwrap().last_mut()
            && span.to.is_none()
        {
            span.to = Some(now.max(span.from));
        }
    }

    /// The time inside the recording, or nothing during a pause.
    pub fn place(&self, time: i64) -> Option<i64> {
        let mut before = 0;
        for span in self.0.lock().unwrap().iter() {
            if time < span.from {
                return None;
            }
            match span.to {
                Some(to) if time >= to => before += to - span.from,
                _ => return Some(before + time - span.from),
            }
        }
        None
    }

    pub fn clip(&self, time: i64, length: i64) -> Vec<Part> {
        let mut parts = Vec::new();
        let mut before = 0;
        for span in self.0.lock().unwrap().iter() {
            let from = time.max(span.from);
            let to = (time + length).min(span.to.unwrap_or(i64::MAX));
            if from < to {
                parts.push(Part {
                    offset: from - time,
                    at: before + from - span.from,
                    length: to - from,
                });
            }
            before += span.to.unwrap_or(span.from) - span.from;
        }
        parts
    }

    /// How long the recording is at this moment.
    pub fn length(&self, now: i64) -> i64 {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|span| (span.to.unwrap_or(now) - span.from).max(0))
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_are_cut_out() {
        let timeline = Timeline::default();
        assert_eq!(timeline.place(50), None);
        timeline.resume(100);
        timeline.pause(200);
        timeline.resume(500);

        assert_eq!(timeline.place(150), Some(50));
        assert_eq!(timeline.place(300), None);
        assert_eq!(timeline.place(500), Some(100));
        assert_eq!(timeline.length(600), 200);

        // A block that reaches over the pause keeps both of its ends.
        let part = |offset, at, length| Part { offset, at, length };
        assert_eq!(
            timeline.clip(190, 400),
            [part(0, 90, 10), part(310, 100, 90)]
        );
        assert_eq!(timeline.clip(250, 100), []);
    }
}
