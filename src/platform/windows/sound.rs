//! Records what the computer plays, and the microphone if it is wanted.

use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Media::{Audio::*, MediaFoundation::*},
        System::{
            Com::{
                CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance,
                CoInitializeEx, CoTaskMemFree,
            },
            Threading::{CreateEventW, WaitForSingleObject},
        },
    },
    core::Result,
};

use super::{encode, explain, now};
use crate::{
    file::{Packet, SOUND_BITS},
    platform::Request,
    sound::{BLOCK, CHANNELS, RATE, Track},
    timeline::{SECOND, Timeline},
};

/// Samples that the encoder of Windows puts in front of the sound. Measured
/// with noise: what comes out begins exactly where it went in.
pub const DELAY: u32 = 0;
/// Sound may arrive this late. Only older holes are filled with silence.
const PATIENCE: i64 = SECOND / 5;
/// How often to look whether the user has chosen another device.
const LOOK: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    System,
    Microphone,
}

impl Kind {
    fn flow(self) -> EDataFlow {
        match self {
            Self::System => eRender,
            Self::Microphone => eCapture,
        }
    }
}

pub struct Sound {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Result<()>>,
}

pub fn has_microphone() -> bool {
    // SAFETY: Prepares the thread, then asks for a device.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        default(Kind::Microphone).is_ok()
    }
}

impl Sound {
    pub fn start(kind: Kind, track: usize, request: &Request) -> std::result::Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let timeline = request.timeline.clone();
        let packets = request.packets.clone();
        let thread = thread::Builder::new()
            .name("sound".into())
            .spawn(move || record(kind, track, &timeline, &packets, &flag))
            .map_err(|error| error.to_string())?;
        Ok(Self { stop, thread })
    }

    pub fn finish(self) -> std::result::Result<(), String> {
        self.stop.store(true, Ordering::Release);
        match self.thread.join() {
            Ok(result) => result.map_err(explain("The sound is incomplete")),
            Err(_) => Err("The sound part stopped unexpectedly".into()),
        }
    }
}

fn record(
    kind: Kind,
    index: usize,
    timeline: &Timeline,
    packets: &SyncSender<Packet>,
    stop: &AtomicBool,
) -> Result<()> {
    // SAFETY: Prepares this thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
    }
    let encoder = Encoder::new()?;
    let mut track = Track::default();
    let send = |track: &mut Track, encoder: &Encoder| -> Result<()> {
        while let Some(block) = track.block() {
            for data in encoder.encode(&block)? {
                let _ = packets.send(Packet::Sound { track: index, data });
            }
        }
        Ok(())
    };

    let mut device = Device::open(kind).ok();
    let mut looked = Instant::now();
    loop {
        let stopping = stop.load(Ordering::Acquire);
        let works = match &device {
            Some(device) => device.read(timeline, &mut track).is_ok(),
            None => {
                thread::sleep(Duration::from_millis(100));
                true
            }
        };
        if let Some(at) = timeline.place(now() - PATIENCE) {
            track.quiet(at);
        }
        send(&mut track, &encoder)?;
        if stopping {
            break;
        }
        // Headphones that are plugged in or out continue in the same track.
        if !works || looked.elapsed() >= LOOK {
            looked = Instant::now();
            let same = device
                .as_ref()
                .is_some_and(|device| works && name(kind).is_ok_and(|n| n == device.name));
            if !same {
                drop(device.take());
                device = Device::open(kind).ok();
            }
        }
    }
    track.quiet(timeline.length(now()));
    // One more block pushes the end out of the encoder.
    track.quiet(timeline.length(now()) + 2 * BLOCK as i64 * SECOND / i64::from(RATE));
    send(&mut track, &encoder)
}

unsafe fn default(kind: Kind) -> Result<IMMDevice> {
    unsafe {
        let list: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        list.GetDefaultAudioEndpoint(kind.flow(), eConsole)
    }
}

fn name(kind: Kind) -> Result<Vec<u16>> {
    // SAFETY: The text is copied and then freed as documented.
    unsafe {
        let text = default(kind)?.GetId()?;
        let name = text.as_wide().to_vec();
        CoTaskMemFree(Some(text.0 as *const _));
        Ok(name)
    }
}

struct Device {
    name: Vec<u16>,
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: HANDLE,
}

impl Device {
    fn open(kind: Kind) -> Result<Self> {
        let bytes = (CHANNELS * size_of::<i16>()) as u16;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * u32::from(bytes),
            nBlockAlign: bytes,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        // Windows converts from whatever the device uses.
        let mut flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if kind == Kind::System {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        let name = name(kind)?;
        // SAFETY: Creation calls in the documented order. The event is closed
        // together with the device.
        unsafe {
            let client: IAudioClient = default(kind)?.Activate(CLSCTX_ALL, None)?;
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                SECOND / 5,
                0,
                &format,
                None,
            )?;
            let capture = client.GetService()?;
            let device = Self {
                name,
                client,
                capture,
                event: CreateEventW(None, false, false, None)?,
            };
            device.client.SetEventHandle(device.event)?;
            device.client.Start()?;
            Ok(device)
        }
    }

    /// Waits for sound and takes everything that is there.
    fn read(&self, timeline: &Timeline, track: &mut Track) -> Result<()> {
        // SAFETY: The data is valid until it is released, and it is copied
        // before that. Its length comes from the same call.
        unsafe {
            WaitForSingleObject(self.event, 100);
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut count, mut flags) = (std::ptr::null_mut(), 0, 0);
                let mut time = 0;
                self.capture
                    .GetBuffer(&mut data, &mut count, &mut flags, None, Some(&mut time))?;
                let length = i64::from(count) * SECOND / i64::from(RATE);
                let flag = |wanted: _AUDCLNT_BUFFERFLAGS| flags & wanted.0 as u32 != 0;
                let time = if flag(AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR) {
                    now() - length
                } else {
                    time as i64
                };
                let samples = count as usize * CHANNELS;
                let silence;
                let sound = if flag(AUDCLNT_BUFFERFLAGS_SILENT) || data.is_null() {
                    silence = vec![0; samples];
                    &silence[..]
                } else {
                    std::slice::from_raw_parts(data.cast::<i16>(), samples)
                };
                for part in timeline.clip(time, length) {
                    let from = crate::sound::samples(part.offset) as usize;
                    let to = from + crate::sound::samples(part.length) as usize;
                    let to = to.min(count as usize);
                    if from < to {
                        track.push(part.at, &sound[from * CHANNELS..to * CHANNELS]);
                    }
                }
                self.capture.ReleaseBuffer(count)?;
            }
            Ok(())
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: The event is ours and is not used after the stop.
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}

/// The AAC encoder of Windows. It runs on the processor, but needs less than a
/// thousandth of it.
struct Encoder {
    transform: IMFTransform,
    blocks: Cell<i64>,
}

impl Encoder {
    fn new() -> Result<Self> {
        // SAFETY: Creation calls and two lists of values.
        unsafe {
            let transform: IMFTransform =
                CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)?;
            let input = MFCreateMediaType()?;
            let output = MFCreateMediaType()?;
            for (kind, format) in [(&input, MFAudioFormat_PCM), (&output, MFAudioFormat_AAC)] {
                kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                kind.SetGUID(&MF_MT_SUBTYPE, &format)?;
                kind.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                kind.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
                kind.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS as u32)?;
            }
            output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, SOUND_BITS / 8)?;
            transform.SetInputType(0, &input, 0)?;
            transform.SetOutputType(0, &output, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            Ok(Self {
                transform,
                blocks: Cell::new(0),
            })
        }
    }

    fn encode(&self, block: &[i16]) -> Result<Vec<Vec<u8>>> {
        let size = size_of_val(block) as u32;
        // SAFETY: The buffer has exactly the size of the block, and it is only
        // written while it is locked. Samples are taken out once.
        unsafe {
            let buffer = MFCreateMemoryBuffer(size)?;
            let mut start = std::ptr::null_mut();
            buffer.Lock(&mut start, None, None)?;
            std::ptr::copy_nonoverlapping(block.as_ptr().cast(), start, size as usize);
            buffer.Unlock()?;
            buffer.SetCurrentLength(size)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            let step = BLOCK as i64 * SECOND / i64::from(RATE);
            sample.SetSampleTime(self.blocks.get() * step)?;
            sample.SetSampleDuration(step)?;
            self.blocks.set(self.blocks.get() + 1);
            self.transform.ProcessInput(0, &sample, 0)?;

            let mut out = Vec::new();
            let room = self.transform.GetOutputStreamInfo(0)?.cbSize.max(8192);
            loop {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(room)?)?;
                let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                    pSample: std::mem::ManuallyDrop::new(Some(sample)),
                    ..Default::default()
                }];
                let mut status = 0;
                let result = self.transform.ProcessOutput(0, &mut buffers, &mut status);
                let sample = std::mem::ManuallyDrop::take(&mut buffers[0].pSample);
                drop(std::mem::ManuallyDrop::take(&mut buffers[0].pEvents));
                match result {
                    Ok(()) => {
                        let mut data = Vec::new();
                        if let Some(sample) = sample {
                            encode::copy(&sample, &mut data)?;
                        }
                        if !data.is_empty() {
                            out.push(data);
                        }
                    }
                    Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        return Ok(out);
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }
}
