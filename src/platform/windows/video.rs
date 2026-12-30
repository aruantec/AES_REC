//! Leads the pictures from the screen through the encoder to the file.

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::Ordering,
        mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use windows::{
    Graphics::Capture::{Direct3D11CaptureFrame, GraphicsCaptureItem},
    Win32::{
        Foundation::HWND,
        Media::MediaFoundation::{MF_VERSION, MFSTARTUP_LITE, MFStartup},
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx},
        UI::WindowsAndMessaging::IsWindow,
    },
};

use super::{
    Carry, Target,
    encode::{Encoder, Plan},
    explain, now,
    screen::{self, Converter, Graphics, RING, Stream},
};
use crate::{
    av1,
    file::{Counters, Packet},
    nal::Codec,
    pacer::Pacer,
    platform::{Ending, Reason, Request},
    timeline::{SECOND, Timeline},
};

/// The number of AMD as a maker of graphics chips.
const AMD: u32 = 0x1002;

pub enum Order {
    /// Windows has a new picture.
    Picture,
    Pause,
    Resume,
    Finish,
    /// The encoder can take one more picture.
    Need,
    /// The encoder has finished a picture.
    Output,
    Drained,
    Broken(windows::core::Error),
}

pub struct Video {
    orders: Sender<Order>,
    thread: JoinHandle<Result<(), String>>,
}

impl Video {
    /// Prepares everything. Returns the size of the recording and the size of
    /// the pictures from the encoder.
    pub fn start(
        request: &Request,
        target: Target,
    ) -> Result<(Self, (u32, u32), (u32, u32)), String> {
        let (orders, inbox) = mpsc::channel();
        let (ready, wait) = mpsc::channel();
        let own = orders.clone();
        let target = Carry(target);
        let settings = request.settings.clone();
        let timeline = request.timeline.clone();
        let packets = request.packets.clone();
        let counters = request.counters.clone();
        let ending = request.ending.clone();
        let work = move || {
            let target = target.open();
            let prepared = prepare(&settings, &target, own.clone());
            let (graphics, item, converter, encoder, sizes) = match prepared {
                Ok(all) => all,
                Err(text) => {
                    let _ = ready.send(Err(text));
                    return Ok(());
                }
            };
            let _ = ready.send(Ok(sizes));
            let mut run = Run {
                graphics,
                item,
                window: target.window,
                converter,
                monitor: None,
                last_monitor: Instant::now(),
                encoder,
                orders: own,
                timeline,
                packets,
                counters,
                rate: settings.rate,
                cursor: settings.cursor,
                pacer: Pacer::new(settings.rate),
                stream: None,
                fresh: false,
                held: None,
                last: None,
                uses: [0; RING],
                queue: VecDeque::new(),
                inside: VecDeque::new(),
                credits: 0,
                waited: 0,
            };
            run.work(&inbox, &ending)
        };
        let thread = thread::Builder::new()
            .name("video".into())
            .spawn(work)
            .map_err(|error| error.to_string())?;
        let (size, stored) = wait
            .recv()
            .map_err(|_| "The video part stopped unexpectedly".to_owned())??;
        Ok((Self { orders, thread }, size, stored))
    }

    pub fn pause(&self) {
        let _ = self.orders.send(Order::Pause);
    }

    pub fn resume(&self) {
        let _ = self.orders.send(Order::Resume);
    }

    pub fn finish(self) -> Result<(), String> {
        let _ = self.orders.send(Order::Finish);
        let result = self.thread.join();
        result.unwrap_or_else(|_| Err("The video part stopped unexpectedly".into()))
    }
}

type Parts = (
    Graphics,
    GraphicsCaptureItem,
    Converter,
    Encoder,
    ((u32, u32), (u32, u32)),
);

fn prepare(
    settings: &crate::settings::Settings,
    target: &Target,
    orders: Sender<Order>,
) -> Result<Parts, String> {
    // SAFETY: Both calls prepare this thread and may be repeated.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE)
            .map_err(explain("Media Foundation is missing in this Windows"))?;
    }
    let graphics =
        Graphics::open(target.monitor).map_err(explain("The graphics card does not answer"))?;
    let item = screen::item(target).map_err(explain("Windows does not allow this recording"))?;
    let source = item
        .Size()
        .map_err(explain("The size of the picture is unknown"))?;
    let crop = screen::Crop::for_target(target, settings.exclude_taskbar)?;
    let (_, (width, height)) = crop.region(source.Width.max(1) as u32, source.Height.max(1) as u32);
    let size = settings.picture_size(width, height);
    let stored = match settings.codec {
        Codec::Av1 if graphics.maker == AMD => av1::whole_blocks(size),
        _ => size,
    };
    let converter = Converter::new(&graphics, stored, size, crop, settings.rate, false)
        .map_err(explain("The graphics card has too little memory"))?;
    let plan = Plan {
        codec: settings.codec,
        size: stored,
        rate: settings.rate,
        bits: settings.bits_per_second(size.0, size.1),
    };
    let encoder = Encoder::new(&graphics, &converter.ring, &plan, orders)?;
    Ok((graphics, item, converter, encoder, (size, stored)))
}

struct Run {
    graphics: Graphics,
    item: GraphicsCaptureItem,
    /// The recorded window, if it is not the whole screen.
    window: Option<HWND>,
    converter: Converter,
    monitor: Option<screen::Thumbnail>,
    last_monitor: Instant,
    encoder: Encoder,
    orders: Sender<Order>,
    timeline: Arc<Timeline>,
    packets: SyncSender<Packet>,
    counters: Arc<Counters>,
    rate: u32,
    cursor: bool,
    pacer: Pacer,
    stream: Option<Stream>,
    /// The next picture is the first one after a start or a pause.
    fresh: bool,
    /// The newest picture, if it got no slot. On a screen that stops moving
    /// it is the one to repeat.
    held: Option<Direct3D11CaptureFrame>,
    /// Place of the latest converted picture.
    last: Option<usize>,
    /// How often every place is still needed.
    uses: [u32; RING],
    /// Places and slots that wait for the encoder.
    queue: VecDeque<(usize, i64)>,
    /// Places and slots inside the encoder.
    inside: VecDeque<(usize, i64)>,
    credits: u32,
    /// How long the encoder has held us up since the last picture.
    waited: i64,
}

impl Run {
    fn work(&mut self, inbox: &Receiver<Order>, ending: &Ending) -> Result<(), String> {
        let mut trouble = None;
        let mut complain = |what: &str, error| {
            if trouble.is_none() {
                let text = explain(what)(error);
                ending(Reason::Failed(text.clone()));
                trouble = Some(text);
            }
        };
        // Records until the end is ordered, even after an error. The control
        // answers an error with that order.
        loop {
            if let Some(monitor) = &mut self.monitor {
                if self.last_monitor.elapsed() > Duration::from_millis(500) {
                    self.monitor = None;
                    self.counters.monitor.lock().unwrap().take();
                } else if let Some(pixels) = monitor.poll(&self.graphics)
                    && let Ok(mut latest) = self.counters.monitor.try_lock()
                {
                    *latest = Some(pixels);
                    self.counters.monitor_ready.notify_one();
                }
            }
            let order = match inbox.recv_timeout(Duration::from_millis(50)) {
                Ok(order) => order,
                Err(RecvTimeoutError::Timeout) => {
                    // Without pictures, the game may have been closed.
                    // SAFETY: Any handle is allowed here.
                    let gone = |window| !unsafe { IsWindow(Some(window)) }.as_bool();
                    if self.window.take_if(|window| gone(*window)).is_some() {
                        ending(Reason::SourceClosed);
                    }
                    if self.stream.is_some()
                        && let Some(at) = self.timeline.place(now())
                    {
                        self.repeat_due(at);
                    }
                    self.feed()
                        .unwrap_or_else(|error| complain("Encoder", error));
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            };
            match order {
                Order::Finish => break,
                Order::Picture => self
                    .picture()
                    .unwrap_or_else(|error| complain("The picture was lost", error)),
                Order::Pause => {
                    self.held = None;
                    self.stream = None;
                    self.monitor = None;
                    self.counters.want_monitor.store(false, Ordering::Relaxed);
                    self.counters.monitor.lock().unwrap().take();
                }
                Order::Resume => self
                    .open()
                    .unwrap_or_else(|error| complain("The recording cannot begin", error)),
                other => self
                    .encoder(other)
                    .map(|_| ())
                    .unwrap_or_else(|error| complain("Encoder", error)),
            }
        }
        self.held = None;
        self.stream = None;
        if let Some(text) = trouble {
            return Err(text);
        }

        // The end: the picture gets as long as the sound, then the encoder
        // gives out what it still holds.
        let length = self.timeline.length(now());
        let from = self.pacer.slot();
        let due = self.pacer.finish(length);
        self.repeat(from, due);
        let mut draining = false;
        let limit = Instant::now() + Duration::from_secs(10);
        loop {
            self.feed().map_err(explain("Encoder"))?;
            if self.queue.is_empty() && !draining {
                draining = true;
                self.encoder.drain().map_err(explain("Encoder"))?;
            }
            let rest = limit.saturating_duration_since(Instant::now());
            let Ok(order) = inbox.recv_timeout(rest) else {
                return Err("The encoder did not finish".into());
            };
            if self.encoder(order).map_err(explain("Encoder"))? {
                return Ok(());
            }
        }
    }

    fn open(&mut self) -> windows::core::Result<()> {
        if self.stream.is_none() {
            let orders = self.orders.clone();
            self.fresh = true;
            self.stream = Some(Stream::start(
                &self.graphics,
                &self.item,
                self.rate,
                self.cursor,
                move || {
                    let _ = orders.send(Order::Picture);
                },
            )?);
        }
        Ok(())
    }

    /// Handles an event of the encoder. Returns whether it was the last one.
    fn encoder(&mut self, order: Order) -> windows::core::Result<bool> {
        match order {
            Order::Need => self.credits += 1,
            Order::Output => {
                if let Some(picture) = self.encoder.output()? {
                    while let Some((place, slot)) = self.inside.front().copied()
                        && slot <= picture.slot
                    {
                        self.inside.pop_front();
                        self.uses[place] -= 1;
                    }
                    // Without a writer, the control already knows the reason.
                    let _ = self.packets.send(Packet::Picture {
                        slot: picture.slot,
                        key: picture.key,
                        data: picture.data,
                    });
                }
            }
            Order::Drained => return Ok(true),
            Order::Broken(error) => return Err(error),
            _ => return Ok(false),
        }
        self.feed()?;
        Ok(false)
    }

    fn feed(&mut self) -> windows::core::Result<()> {
        while self.credits > 0
            && let Some((place, slot)) = self.queue.pop_front()
        {
            self.credits -= 1;
            self.inside.push_back((place, slot));
            let begun = now();
            self.encoder.input(place, slot)?;
            self.waited += now() - begun;
        }
        Ok(())
    }

    fn picture(&mut self) -> windows::core::Result<()> {
        let Some(frame) = self.stream.as_ref().and_then(Stream::next) else {
            return Ok(());
        };
        let size = frame.ContentSize()?;
        let time = frame.SystemRelativeTime()?.Duration;
        let first = std::mem::take(&mut self.fresh);
        if let Some(at) = self.timeline.place(time) {
            let from = self.pacer.slot();
            let step = self.pacer.picture(at);
            self.repeat(from, step.repeats);
            if step.take {
                self.held = None;
                if self.convert(&frame)? {
                    self.submit(from + step.repeats);
                }
            } else {
                self.held = Some(frame);
            }
        } else if first {
            // On a still screen, no other picture comes for a long time.
            self.convert(&frame)?;
        }
        if let Some(stream) = &mut self.stream {
            stream.follow(&self.graphics, size)?;
        }
        self.feed()
    }

    fn repeat_due(&mut self, at: i64) {
        let from = self.pacer.slot();
        let due = self.pacer.quiet(at);
        if due > 0
            && let Some(frame) = self.held.take()
        {
            // An error here comes back with the next picture.
            let _ = self.convert(&frame);
        }
        self.repeat(from, due);
    }

    /// Fills slots with the latest picture.
    ///
    /// If the encoder has held us up for most of that time, the slots belong to
    /// lost pictures and not to a screen that stood still. Then they stay empty,
    /// so the picture before them lasts longer and the encoder gets a rest.
    fn repeat(&mut self, from: i64, count: i64) {
        let waited = std::mem::take(&mut self.waited) * i64::from(self.rate);
        if count > 0 && waited * 2 >= count * SECOND {
            self.counters
                .lost
                .fetch_add(count as u64, Ordering::Relaxed);
            return;
        }
        for slot in from..from + count {
            if self.queue.len() < RING {
                self.submit(slot);
            }
        }
    }

    fn submit(&mut self, slot: i64) {
        if let Some(place) = self.last {
            self.uses[place] += 1;
            self.queue.push_back((place, slot));
        }
    }

    /// Brings a picture into the ring, if there is room.
    fn convert(&mut self, frame: &Direct3D11CaptureFrame) -> windows::core::Result<bool> {
        let Some(place) = self.uses.iter().position(|uses| *uses == 0) else {
            self.counters.lost.fetch_add(1, Ordering::Relaxed);
            return Ok(false);
        };
        self.converter.convert(frame, place)?;
        // The visible PC viewer requests one frame at a time. Never start a
        // second capture or touch the socket on the recording thread.
        if self.counters.want_monitor.load(Ordering::Relaxed) {
            self.counters.want_monitor.store(false, Ordering::Relaxed);
            self.last_monitor = Instant::now();
            if self.monitor.is_none() {
                self.monitor = screen::Thumbnail::new(
                    &self.graphics,
                    self.converter.crop,
                    screen::Thumbnail::DESKTOP,
                )
                .ok();
            }
            if let Some(monitor) = &mut self.monitor {
                let _ = monitor.capture(&self.graphics, frame);
            }
        }
        if let Some(before) = self.last.replace(place) {
            self.uses[before] -= 1;
        }
        self.uses[place] += 1;
        Ok(true)
    }
}
