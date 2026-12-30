//! Short recorder feedback, independent of the microphone and the MP4 writer.
use windows::{
    Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC},
    core::PCWSTR,
};

/// Run on the control thread, before opening or after closing the timeline.
/// A small silent tail lets the endpoint clear its last buffer.
pub fn cue(start: bool) {
    let (a, b) = if start { (515., 930.) } else { (820., 395.) };
    const RATE: u32 = 48_000;
    const SAMPLES: u32 = RATE / 5;
    let bytes = SAMPLES * 2;
    let mut wav = Vec::with_capacity(44 + bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend((36 + bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes()); // PCM
    wav.extend(1u16.to_le_bytes()); // mono
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 2).to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend(bytes.to_le_bytes());
    let mut phase = 0f32;
    for i in 0..SAMPLES {
        let t = i as f32 / RATE as f32;
        let freq = a + (b - a) * (t / 0.125).min(1.);
        phase += std::f32::consts::TAU * freq / RATE as f32;
        let envelope = (t / 0.008).min(1.) * (1. - t / 0.17).max(0.).powi(2);
        wav.extend(((phase.sin() * envelope * 5900.) as i16).to_le_bytes());
    }
    // SAFETY: SND_MEMORY expects a complete in-memory WAV. Synchronous playback
    // finishes using the buffer before it goes out of scope.
    unsafe {
        let _ = PlaySoundW(
            PCWSTR(wav.as_ptr().cast()),
            None,
            SND_MEMORY | SND_SYNC | SND_NODEFAULT,
        );
    }
}
