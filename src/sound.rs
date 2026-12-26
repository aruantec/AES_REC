//! Keeps recorded sound in step with the picture.
//!
//! The sound card runs on its own clock and delivers nothing while no program
//! plays anything. Holes are filled with silence. A small drift is corrected by
//! one sample at a time, which cannot be heard.

use crate::timeline::SECOND;

pub const RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// Samples per channel in one block of the sound encoder.
pub const BLOCK: usize = 1024;

/// A difference from here on is a hole or a jump, not drift. 40 milliseconds.
const JUMP: i64 = RATE as i64 / 25;
/// One millisecond of drift is left alone.
const DRIFT: i64 = RATE as i64 / 1000;

#[derive(Default)]
pub struct Track {
    /// Samples per channel since the start of the recording.
    written: i64,
    waiting: Vec<i16>,
}

pub fn samples(time: i64) -> i64 {
    (time * i64::from(RATE) + SECOND / 2) / SECOND
}

impl Track {
    /// Adds sound that begins at the given time inside the recording.
    pub fn push(&mut self, at: i64, mut sound: &[i16]) {
        let mut ahead = samples(at) - self.written;
        if ahead > JUMP {
            self.silence(ahead);
            ahead = 0;
        } else if ahead < -JUMP {
            let skip = (-ahead as usize * CHANNELS).min(sound.len());
            sound = &sound[skip..];
            ahead = 0;
        }
        if sound.is_empty() {
            return;
        }
        if ahead < -DRIFT {
            sound = &sound[CHANNELS..];
        }
        self.waiting.extend_from_slice(sound);
        if ahead > DRIFT {
            self.waiting
                .extend_from_within(self.waiting.len() - CHANNELS..);
            self.written += 1;
        }
        self.written += (sound.len() / CHANNELS) as i64;
    }

    /// Fills up with silence to the given time inside the recording.
    pub fn quiet(&mut self, until: i64) {
        self.silence(samples(until) - self.written);
    }

    fn silence(&mut self, count: i64) {
        let count = count.max(0);
        self.waiting
            .resize(self.waiting.len() + count as usize * CHANNELS, 0);
        self.written += count;
    }

    pub fn block(&mut self) -> Option<Vec<i16>> {
        (self.waiting.len() >= BLOCK * CHANNELS)
            .then(|| self.waiting.drain(..BLOCK * CHANNELS).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_stays_in_step_over_drift_and_holes() {
        let mut track = Track::default();
        let packet = [1i16; 480 * CHANNELS];
        // Ten minutes from a card that runs 0.02 percent too fast.
        let real = |index: i64| index * SECOND / 100 * 9998 / 10_000;
        for index in 0..60_000 {
            track.push(real(index), &packet);
            let off = track.written - samples(real(index + 1));
            assert!(off.abs() <= DRIFT + 2, "packet {index} is off by {off}");
            while let Some(block) = track.block() {
                assert!(block.iter().all(|sample| *sample == 1));
            }
        }

        // Nothing plays for a second, then sound comes back at its own time.
        let back = real(60_000) + SECOND;
        track.push(back, &packet);
        assert_eq!(track.written, samples(back) + 480);
    }
}
