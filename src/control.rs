//! Starts, pauses and stops recordings, no matter who asks for it.

use std::{
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::Ordering,
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use serde::Serialize;

use crate::{
    file::{self, Counters, Format, Job},
    platform::{self, Capture, Reason, Request, Started},
    settings::Store,
    timeline::{SECOND, Timeline},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    Idle,
    Starting,
    Recording,
    Paused,
    Stopping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Start,
    Pause,
    Resume,
    Stop,
}

enum Message {
    Command(Command),
    /// Comes from the recording with this number.
    Ending(u64, Reason),
    Quit(Sender<()>),
}

/// What the page and the tray icon show.
#[derive(Clone, Default, Serialize)]
pub struct Status {
    /// Grows with every change.
    pub version: u64,
    pub phase: Phase,
    pub seconds: f64,
    pub bytes: u64,
    pub free: Option<u64>,
    /// Pictures that the graphics card could not deliver in time.
    pub lost: u64,
    pub width: u32,
    pub height: u32,
    pub rate: u32,
    /// Snapshot of the format in use, even if the next take's settings change.
    pub source: crate::settings::Source,
    pub codec: crate::nal::Codec,
    pub exclude_taskbar: bool,
    pub cursor: bool,
    /// The running or the latest recording.
    pub file: Option<PathBuf>,
    /// Something the user should know about the latest recording.
    pub notice: Option<Notice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Notice {
    Saved,
    /// The recording is saved, but it ended by itself.
    SourceClosed,
    DiskFull,
    Failed(String),
}

#[derive(Default)]
struct Shared {
    status: Mutex<(Status, Option<(Arc<Timeline>, Arc<Counters>)>)>,
    changed: Condvar,
}

#[derive(Clone)]
pub struct Recorder {
    shared: Arc<Shared>,
    messages: Sender<Message>,
    store: Arc<Store>,
}

impl Recorder {
    /// `notify` runs after every change of the phase.
    pub fn new(store: Arc<Store>, notify: impl Fn(Phase) + Send + 'static) -> Self {
        let (messages, inbox) = mpsc::channel();
        let recorder = Self {
            shared: Arc::default(),
            messages,
            store,
        };
        let control = Control {
            recorder: recorder.clone(),
            notify: Box::new(notify),
            active: None,
            count: 0,
        };
        thread::Builder::new()
            .name("control".into())
            .spawn(move || control.run(inbox))
            .expect("the system cannot start threads");
        recorder
    }

    pub fn send(&self, command: Command) {
        let _ = self.messages.send(Message::Command(command));
    }

    /// Avoid the disk-space query in status() for each desktop preview frame.
    #[cfg(windows)]
    pub(crate) fn monitor(&self, budget: Duration) -> (Phase, Option<Vec<u8>>) {
        let shared = self.shared.status.lock().unwrap();
        let phase = shared.0.phase;
        if phase == Phase::Recording
            && let Some((_, counters)) = &shared.1
        {
            // Only the local socket thread waits. Never hold the control lock
            // across a frame or block the recording worker on a slow client.
            let counters = counters.clone();
            drop(shared);
            let slot = counters.monitor.lock().unwrap();
            counters.want_monitor.store(true, Ordering::Relaxed);
            let (mut slot, _) = counters
                .monitor_ready
                .wait_timeout_while(slot, budget, |frame| frame.is_none())
                .unwrap();
            return (phase, slot.take());
        }
        (phase, None)
    }

    #[cfg(windows)]
    pub(crate) fn preview_source(&self) -> (crate::settings::Source, bool, bool) {
        let shared = self.shared.status.lock().unwrap();
        if shared.0.phase == Phase::Paused {
            let s = &shared.0;
            return (s.source, s.exclude_taskbar, s.cursor);
        }
        drop(shared);
        let s = self.store.get().settings;
        (s.source, s.exclude_taskbar, s.cursor)
    }

    /// Saves a running recording and ends.
    pub fn quit(&self) {
        let (done, wait) = mpsc::channel();
        if self.messages.send(Message::Quit(done)).is_ok() {
            let _ = wait.recv();
        }
    }

    pub fn status(&self) -> Status {
        let shared = self.shared.status.lock().unwrap();
        let mut status = shared.0.clone();
        if let Some((timeline, counters)) = &shared.1 {
            let length = timeline.length(platform::now());
            status.seconds = length as f64 / SECOND as f64;
            status.bytes = counters.bytes.load(Ordering::Relaxed);
            status.lost = counters.lost.load(Ordering::Relaxed);
        }
        drop(shared);
        status.free = platform::free_space(&self.store.get().settings.folder);
        status
    }

    /// Waits until something differs from the known version.
    pub fn wait(&self, version: u64, limit: Duration) -> Status {
        let shared = self.shared.status.lock().unwrap();
        let same = |shared: &mut (Status, _)| shared.0.version == version;
        drop(self.shared.changed.wait_timeout_while(shared, limit, same));
        self.status()
    }

    /// Tells all pages that something else, like the settings, has changed.
    pub fn refresh(&self) {
        self.update(|_| ());
    }

    fn update(&self, change: impl FnOnce(&mut Status)) {
        let mut shared = self.shared.status.lock().unwrap();
        change(&mut shared.0);
        shared.0.version += 1;
        self.shared.changed.notify_all();
    }
}

struct Active {
    number: u64,
    paused: bool,
    capture: Box<dyn Capture>,
    timeline: Arc<Timeline>,
    counters: Arc<Counters>,
    writer: JoinHandle<std::io::Result<bool>>,
}

struct Control {
    recorder: Recorder,
    notify: Box<dyn Fn(Phase) + Send>,
    active: Option<Active>,
    count: u64,
}

impl Control {
    fn run(mut self, inbox: Receiver<Message>) {
        for message in inbox {
            match message {
                Message::Command(command) => self.command(command),
                Message::Ending(number, reason) => {
                    if self.active.as_ref().is_some_and(|a| a.number == number) {
                        self.stop(match reason {
                            Reason::SourceClosed => Notice::SourceClosed,
                            Reason::DiskFull => Notice::DiskFull,
                            Reason::Failed(text) => Notice::Failed(text),
                        });
                    }
                }
                Message::Quit(done) => {
                    self.stop(Notice::Saved);
                    let _ = done.send(());
                    return;
                }
            }
        }
    }

    fn command(&mut self, command: Command) {
        match (command, &mut self.active) {
            (Command::Start, None) => self.start(),
            // Start continues a paused recording, it never begins a second one.
            (Command::Resume | Command::Start, Some(active)) if active.paused => {
                active.paused = false;
                active.timeline.resume(platform::now());
                active.capture.resume();
                self.phase(Phase::Recording, |_| ());
            }
            (Command::Pause, Some(active)) if !active.paused => {
                active.paused = true;
                active.timeline.pause(platform::now());
                active.capture.pause();
                self.phase(Phase::Paused, |_| ());
            }
            (Command::Stop, Some(_)) => self.stop(Notice::Saved),
            _ => {}
        }
    }

    fn phase(&self, phase: Phase, change: impl FnOnce(&mut Status)) {
        self.recorder.update(|status| {
            status.phase = phase;
            change(status);
        });
        (self.notify)(phase);
    }

    fn start(&mut self) {
        self.phase(Phase::Starting, |status| {
            *status = Status {
                phase: Phase::Starting,
                version: status.version,
                ..Status::default()
            };
        });
        if let Err(text) = self.begin() {
            self.phase(Phase::Idle, |status| {
                status.notice = Some(Notice::Failed(text));
            });
        }
    }

    fn begin(&mut self) -> Result<(), String> {
        let settings = self.recorder.store.get().settings;
        self.count += 1;
        let number = self.count;
        let timeline = Arc::new(Timeline::default());
        let counters = Arc::new(Counters::default());
        // About 15 seconds of data can wait for a slow disk.
        let (sender, packets) = mpsc::sync_channel(2048);
        let messages = self.recorder.messages.clone();
        let ending: platform::Ending = Arc::new(move |reason| {
            let _ = messages.send(Message::Ending(number, reason));
        });

        let Started {
            capture,
            format,
            title,
        } = platform::start(Request {
            settings: settings.clone(),
            timeline: timeline.clone(),
            packets: sender,
            counters: counters.clone(),
            ending: ending.clone(),
        })?;

        let title = title.map(|title| file::plain_name(&title));
        let name = match title.filter(|title| !title.is_empty()) {
            Some(title) => format!("{} {title}", platform::stamp()),
            None => platform::stamp(),
        };
        let created = file::create(&settings.folder, &name);
        let (path, output) = created
            .map_err(|error| format!("Cannot write to {}: {error}", settings.folder.display()))?;
        let job = Job {
            path: path.clone(),
            file: output,
            format: format.clone(),
            packets,
            counters: counters.clone(),
            full: {
                let ending = ending.clone();
                Box::new(move || ending(Reason::DiskFull))
            },
        };
        let writer = thread::Builder::new().name("file".into()).spawn(move || {
            file::write(job).inspect_err(|error| {
                ending(Reason::Failed(format!("Cannot write the file: {error}")));
            })
        });
        let mut active = Active {
            number,
            paused: false,
            capture,
            timeline: timeline.clone(),
            counters: counters.clone(),
            writer: writer.map_err(|error| error.to_string())?,
        };

        platform::keep_awake(true);
        if settings.sounds {
            platform::cue(true);
        }
        timeline.resume(platform::now());
        active.capture.resume();
        self.active = Some(active);
        self.recorder.shared.status.lock().unwrap().1 = Some((timeline, counters));
        let Format {
            width,
            height,
            rate,
            ..
        } = format;
        self.phase(Phase::Recording, |status| {
            status.file = Some(path);
            status.source = settings.source;
            status.codec = settings.codec;
            status.exclude_taskbar = settings.exclude_taskbar;
            status.cursor = settings.cursor;
            (status.width, status.height, status.rate) = (width, height, rate);
        });
        Ok(())
    }

    fn stop(&mut self, mut notice: Notice) {
        let Some(active) = self.active.take() else {
            return;
        };
        let end = platform::now();
        active.timeline.pause(end);
        self.phase(Phase::Stopping, |_| ());
        let captured = active.capture.finish();
        let written = active.writer.join();
        platform::keep_awake(false);
        if self.recorder.store.get().settings.sounds {
            platform::cue(false);
        }

        // The first trouble is the interesting one.
        let trouble = match (captured, written) {
            (Err(text), _) => Some(text),
            (_, Ok(Err(error))) => Some(format!("Cannot write the file: {error}")),
            (_, Err(_)) => Some("The file writer stopped unexpectedly".into()),
            (_, Ok(Ok(false))) => Some("No picture arrived, nothing was saved".into()),
            (_, Ok(Ok(true))) => None,
        };
        if let Some(text) = trouble
            && !matches!(notice, Notice::Failed(_))
        {
            notice = Notice::Failed(text);
        }
        let seconds = active.timeline.length(end) as f64 / SECOND as f64;
        self.recorder.shared.status.lock().unwrap().1 = None;
        self.phase(Phase::Idle, |status| {
            status.seconds = seconds;
            status.bytes = active.counters.bytes.load(Ordering::Relaxed);
            status.lost = active.counters.lost.load(Ordering::Relaxed);
            status.notice = Some(notice);
        });
    }
}
