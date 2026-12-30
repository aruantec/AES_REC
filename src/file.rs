//! Collects encoded pictures and sound and writes them to the disk.

use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{self, BufWriter},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::Receiver,
    },
    time::{Duration, Instant},
};

use crate::{
    mp4::{Kind, Sample, Track, Writer},
    nal::{self, Codec},
    platform,
    sound::{BLOCK, CHANNELS, RATE},
};

pub const SOUND_BITS: u32 = 192_000;
/// The recording ends by itself before the disk is completely full.
pub const RESERVE: u64 = 2 << 30;
/// Divisible by all supported numbers of pictures per second.
const VIDEO_SCALE: u32 = 90_000;
/// How often data is forced onto the disk. A power cut costs this much.
const SAFETY: Duration = Duration::from_secs(4);

pub enum Packet {
    Picture { slot: i64, key: bool, data: Vec<u8> },
    Sound { track: usize, data: Vec<u8> },
}

#[derive(Clone)]
pub struct Format {
    pub width: u32,
    pub height: u32,
    /// Size of the pictures from the encoder, which may need whole blocks.
    pub stored: (u32, u32),
    pub codec: Codec,
    /// Pictures per second.
    pub rate: u32,
    /// Number of sound tracks.
    pub sounds: usize,
    /// Samples the sound encoder puts in front.
    pub delay: u32,
}

/// Numbers that others may read while a recording runs.
#[derive(Default)]
pub struct Counters {
    pub bytes: AtomicU64,
    pub lost: AtomicU64,
    /// The local viewer takes one scaled frame. Never queue behind a slow UI.
    pub want_monitor: AtomicBool,
    pub monitor: Mutex<Option<Vec<u8>>>,
    pub monitor_ready: Condvar,
}

/// Creates a new file and never touches an existing one.
pub fn create(folder: &Path, name: &str) -> io::Result<(PathBuf, File)> {
    fs::create_dir_all(folder)?;
    for number in 1..100 {
        let name = match number {
            1 => format!("{name}.mp4"),
            _ => format!("{name} ({number}).mp4"),
        };
        let path = folder.join(name);
        match File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Turns a window title into a part of a file name.
pub fn plain_name(title: &str) -> String {
    let name: String = title
        .chars()
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let words: Vec<&str> = name.split_whitespace().collect();
    let name: String = words.join(" ").chars().take(60).collect();
    name.trim_matches(|c| c == ' ' || c == '.').to_owned()
}

pub struct Job {
    pub path: PathBuf,
    pub file: File,
    pub format: Format,
    pub packets: Receiver<Packet>,
    pub counters: Arc<Counters>,
    /// Called once when the disk is almost full.
    pub full: Box<dyn Fn() + Send>,
}

/// Runs until all senders are gone. Returns whether anything was recorded.
pub fn write(job: Job) -> io::Result<bool> {
    let step = VIDEO_SCALE / job.format.rate;
    let mut output = Some(BufWriter::with_capacity(1 << 20, job.file));
    let mut writer: Option<Writer<BufWriter<File>>> = None;
    let mut early = VecDeque::new();
    // The length of a picture is only known when the next one arrives.
    let mut last: Option<(i64, Sample)> = None;
    let mut flushed = 0;
    let mut safe = Instant::now();
    let mut warned = false;

    let add = |writer: &mut Writer<_>, track, data| {
        writer.push(
            track + 1,
            Sample {
                data,
                duration: BLOCK as u32,
                key: true,
            },
        );
    };
    for packet in &job.packets {
        let (slot, key, data) = match packet {
            Packet::Picture { slot, key, data } => (slot, key, data),
            Packet::Sound { track, data } => {
                match &mut writer {
                    Some(writer) => add(writer, track, data),
                    None => early.push_back((track, data)),
                }
                continue;
            }
        };
        if writer.is_none() {
            let Some(header) = nal::header(job.format.codec, &data) else {
                continue;
            };
            let output = output.take().expect("the file is opened once");
            let mut fresh = Writer::new(output, tracks(&job.format, header))?;
            for (track, data) in early.drain(..) {
                add(&mut fresh, track, data);
            }
            writer = Some(fresh);
        }
        let writer = writer.as_mut().expect("it was just created");
        let fresh = Sample {
            data: nal::picture(job.format.codec, &data),
            duration: step,
            key,
        };
        // The first picture is shown from the beginning, even if it was late.
        let mut from = 0;
        if let Some((before, mut sample)) = last.take() {
            sample.duration = (slot - before).max(1) as u32 * step;
            writer.push(0, sample);
            from = slot;
        }
        last = Some((from, fresh));

        if slot - flushed >= i64::from(job.format.rate) {
            flushed = slot;
            writer.flush()?;
            job.counters.bytes.store(writer.size(), Ordering::Relaxed);
            if safe.elapsed() >= SAFETY {
                writer.get().get_ref().sync_data()?;
                safe = Instant::now();
                let free = platform::free_space(&job.path);
                if !warned && free.is_some_and(|free| free < RESERVE) {
                    warned = true;
                    (job.full)();
                }
            }
        }
    }

    let Some(mut writer) = writer else {
        // Only the empty file from above is removed here.
        drop(output);
        fs::remove_file(&job.path)?;
        return Ok(false);
    };
    if let Some((_, sample)) = last {
        writer.push(0, sample);
    }
    let output = writer.finish()?;
    let file = output.into_inner().map_err(io::Error::from)?;
    file.sync_all()?;
    job.counters
        .bytes
        .store(file.metadata()?.len(), Ordering::Relaxed);
    Ok(true)
}

fn tracks(format: &Format, header: Vec<u8>) -> Vec<Track> {
    let video = Track {
        kind: Kind::Video {
            codec: format.codec,
            width: format.stored.0,
            height: format.stored.1,
            shown: (format.width, format.height),
            header,
        },
        scale: VIDEO_SCALE,
    };
    let sound = (0..format.sounds).map(|_| Track {
        kind: Kind::Sound {
            rate: RATE,
            channels: CHANNELS as u16,
            bits_per_second: SOUND_BITS,
            delay: format.delay,
        },
        scale: RATE,
    });
    [video].into_iter().chain(sound).collect()
}
