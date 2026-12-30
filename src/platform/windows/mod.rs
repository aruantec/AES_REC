//! Recording with the tools of Windows: Graphics Capture for the picture,
//! WASAPI for the sound and Media Foundation for both encoders.

mod cues;
mod encode;
mod preview;
mod screen;
mod sound;
mod system;
mod video;

pub use cues::cue;
pub use encode::codecs;
pub(crate) use preview::desktop_preview;
pub use system::{
    SYSTEM, autostart, computer, config_folder, free_space, keep_awake, network_name, now, open,
    open_window, set_autostart, stamp, videos,
};

use super::{Capture, Request, Started};
use crate::{file::Format, settings::Source};

/// Allows to hand an object to the thread that is going to use it alone.
struct Carry<T>(T);
// SAFETY: All objects in here belong to interfaces that may be used from any
// thread, and each is used by one thread after it was handed over.
unsafe impl<T> Send for Carry<T> {}

impl<T> Carry<T> {
    fn open(self) -> T {
        self.0
    }
}

fn explain(what: &str) -> impl FnOnce(windows::core::Error) -> String {
    move |error| {
        let text = error.message();
        let code = error.code().0;
        format!("{what}: {} (0x{code:08x})", text.trim())
    }
}

struct Session {
    video: video::Video,
    sounds: Vec<sound::Sound>,
}

pub fn start(request: Request) -> Result<Started, String> {
    let settings = &request.settings;
    let target = system::target(settings.source)?;
    let title = target.title.clone();
    if settings.microphone && !sound::has_microphone() {
        return Err("No microphone was found. Connect one or switch it off".into());
    }
    let (video, (width, height), stored) = video::Video::start(&request, target)?;
    let mut kinds = vec![sound::Kind::System];
    if settings.microphone {
        kinds.push(sound::Kind::Microphone);
    }
    let format = Format {
        width,
        height,
        stored,
        codec: settings.codec,
        rate: settings.rate,
        sounds: kinds.len(),
        delay: sound::DELAY,
    };
    let mut sounds = Vec::new();
    for (track, kind) in kinds.into_iter().enumerate() {
        sounds.push(sound::Sound::start(kind, track, &request)?);
    }
    Ok(Started {
        capture: Box::new(Session { video, sounds }),
        format,
        title,
    })
}

impl Capture for Session {
    fn pause(&mut self) {
        self.video.pause();
    }

    fn resume(&mut self) {
        self.video.resume();
    }

    fn finish(self: Box<Self>) -> Result<(), String> {
        let video = self.video.finish();
        for sound in self.sounds {
            sound.finish()?;
        }
        video
    }
}

/// What to record.
struct Target {
    monitor: windows::Win32::Graphics::Gdi::HMONITOR,
    /// Only this window instead of the whole screen.
    window: Option<windows::Win32::Foundation::HWND>,
    title: Option<String>,
}

impl Target {
    fn wanted(source: Source) -> bool {
        source == Source::Window
    }
}
