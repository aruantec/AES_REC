//! Turns pictures that arrive at any time into a steady number per second.
//!
//! The recording has one slot for every picture. A game that runs a little
//! faster, slower or shifted against these slots must not make the recording
//! flicker between a doubled and a dropped picture. So a picture may be up to
//! three quarters of a slot early or late before one is repeated or left out.

use crate::timeline::SECOND;

pub struct Pacer {
    rate: i64,
    next: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Step {
    /// Slots that the previous picture has to fill first.
    pub repeats: i64,
    /// Whether the new picture gets a slot.
    pub take: bool,
}

impl Pacer {
    pub fn new(rate: u32) -> Self {
        Self {
            rate: rate.into(),
            next: 0,
        }
    }

    /// The slot that is filled next.
    pub fn slot(&self) -> i64 {
        self.next
    }

    pub fn picture(&mut self, at: i64) -> Step {
        // Counted in slots, with SECOND as the size of one slot.
        let at = at * self.rate;
        let latest = at - SECOND * 3 / 4;
        let repeats = (-(-latest).div_euclid(SECOND) - self.next).max(0);
        self.next += repeats;
        let take = at >= self.next * SECOND - SECOND * 3 / 4;
        self.next += i64::from(take);
        Step { repeats, take }
    }

    /// Slots to fill with the previous picture because no new one came.
    /// Two slots of patience leave room for a picture that is still on its way.
    pub fn quiet(&mut self, now: i64) -> i64 {
        let repeats = (now * self.rate / SECOND - 2 - self.next).max(0);
        self.next += repeats;
        repeats
    }

    /// Slots to fill at the end so that the picture is as long as the sound.
    pub fn finish(&mut self, length: i64) -> i64 {
        let repeats = (length * self.rate / SECOND - self.next).max(0);
        self.next += repeats;
        repeats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays `count` pictures and returns how many were repeated and left out.
    fn play(rate: u32, source: f64, count: i64, wobble: f64) -> (i64, i64) {
        let mut pacer = Pacer::new(rate);
        let (mut repeats, mut dropped) = (0, 0);
        for index in 0..count {
            let shift = if index % 2 == 0 { wobble } else { -wobble };
            let at = (index as f64 / source + 0.004 + shift) * SECOND as f64;
            let step = pacer.picture(at as i64);
            repeats += step.repeats;
            dropped += i64::from(!step.take);
        }
        (repeats, dropped)
    }

    #[test]
    fn a_steady_game_gets_a_steady_recording() {
        // An unsteady 60 loses nothing, although it crosses the slot borders.
        assert_eq!(play(60, 60.0, 6000, 0.0035), (0, 0));
        // 59.94 needs one repeat about every 17 seconds, not a flicker.
        let (repeats, dropped) = play(60, 59.94, 6000, 0.002);
        assert!((5..=7).contains(&repeats), "{repeats}");
        assert_eq!(dropped, 0);
        // From 120 every second picture is used, and the first two.
        assert_eq!(play(60, 120.0, 6000, 0.0), (0, 2999));
        // From 30 every picture is shown twice.
        let (repeats, dropped) = play(60, 30.0, 600, 0.0);
        assert!((598..=600).contains(&repeats), "{repeats}");
        assert_eq!(dropped, 0);
    }

    #[test]
    fn a_still_screen_keeps_the_time() {
        let mut pacer = Pacer::new(60);
        assert!(pacer.picture(0).take);
        assert_eq!(pacer.quiet(SECOND), 57);
        assert_eq!(pacer.finish(SECOND), 2);
        assert_eq!(pacer.slot(), 60);
    }
}
