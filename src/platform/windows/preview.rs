//! A loopback-only preview tied to the lifetime of the visible Main page.

use std::{
    io::{self, Write},
    net::TcpStream,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use super::{
    Target,
    screen::{self, Crop, Graphics, Stream, Thumbnail},
    system,
};
use crate::{
    control::{Phase, Recorder},
    settings::Source,
};

pub(super) const FPS: u32 = 60;
const PERIOD: Duration = Duration::from_micros(1_000_000 / FPS as u64);

/// No file, sound device, encoder or full-size CPU copy for a standby preview.
struct Standby {
    stream: Stream,
    thumbnail: Thumbnail,
    graphics: Graphics,
    target: Target,
    options: (Source, bool, bool),
}

impl Standby {
    fn open(target: Target, options: (Source, bool, bool)) -> Option<Self> {
        let graphics = Graphics::open(target.monitor).ok()?;
        let item = screen::item(&target).ok()?;
        let crop = Crop::for_target(&target, options.1).ok()?;
        let thumbnail = Thumbnail::new(&graphics, crop, Thumbnail::DESKTOP).ok()?;
        // Let Stream apply its own timing margin once. The viewer controls
        // the output cadence, including on high-refresh displays.
        let stream = Stream::start(&graphics, &item, FPS, options.2, || {}).ok()?;
        Some(Self {
            stream,
            thumbnail,
            graphics,
            target,
            options,
        })
    }

    fn frame(&mut self) -> windows::core::Result<Option<Vec<u8>>> {
        let mut newest = None;
        for _ in 0..4 {
            let Some(frame) = self.stream.next() else {
                break;
            };
            newest = Some(frame);
        }
        if let Some(frame) = newest {
            let size = frame.ContentSize()?;
            self.thumbnail.capture(&self.graphics, &frame)?;
            drop(frame);
            self.stream.follow(&self.graphics, size)?;
            return Ok(self.thumbnail.standby_frame(&self.graphics));
        }
        Ok(None)
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: This guard exists only after a successful CoInitializeEx.
        unsafe { CoUninitialize() }
    }
}

pub(crate) fn desktop_preview(recorder: &Recorder, mut socket: &TcpStream) -> io::Result<()> {
    // SAFETY: The page request runs on its own thread. Drop capture before COM.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }.map_err(io::Error::other)?;
    let _apartment = Apartment;
    let mut standby: Option<Standby> = None;
    let mut check_target = Instant::now();
    let mut next = Instant::now();
    let mut previous = Phase::Starting;
    while !system::controls_hidden() {
        let (phase, mut pixels) = recorder.monitor(PERIOD);
        if phase != previous {
            standby = None;
            check_target = Instant::now();
            previous = phase;
        }
        let mut unavailable = false;
        if matches!(phase, Phase::Idle | Phase::Paused) {
            if Instant::now() >= check_target {
                check_target = Instant::now() + Duration::from_millis(600);
                let options = recorder.preview_source();
                match system::target(options.0) {
                    Ok(target)
                        if standby.as_ref().is_some_and(|s| {
                            s.options == options
                                && s.target.window == target.window
                                && s.target.monitor == target.monitor
                        }) => {}
                    Ok(target) => {
                        drop(standby.take());
                        standby = Standby::open(target, options);
                    }
                    Err(_) => standby = None,
                }
            }
            if let Some(source) = &mut standby {
                match source.frame() {
                    Ok(frame) => pixels = frame,
                    Err(_) => standby = None,
                }
            }
            unavailable = standby.is_none();
        }
        // One byte then, for type 3, 960 x 540 NV12. Heartbeats also
        // detect disconnects on a completely static desktop. No frame backlog.
        if let Some(pixels) = pixels {
            socket.write_all(&[3])?;
            socket.write_all(&pixels)?;
        } else {
            socket.write_all(&[if unavailable { 2 } else { 0 }])?;
        }
        next += PERIOD;
        if let Some(delay) = next.checked_duration_since(Instant::now()) {
            thread::sleep(delay);
        } else {
            next = Instant::now();
        }
    }
    Ok(())
}
