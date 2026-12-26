//! Writes MP4 files that survive a crash.
//!
//! While recording, the file consists of short fragments that each describe
//! themselves. Whatever is on the disk can be played, even if the end is
//! missing. A finished recording gets one table for the whole file, because
//! many video editors cannot read fragments. Writing 16 bytes near the start
//! then hides all fragment headers behind the new table, so the file changes
//! from one valid form to the other in a single step.

use std::io::{self, Seek, SeekFrom, Write};

use crate::nal::Codec;

pub enum Kind {
    Video {
        codec: Codec,
        /// Size of the stored pictures.
        width: u32,
        height: u32,
        /// Size to show. Players stretch the stored pictures to this shape.
        shown: (u32, u32),
        /// Content of `avcC`, `hvcC` or `av1C`.
        header: Vec<u8>,
    },
    /// AAC with low complexity profile.
    Sound {
        rate: u32,
        channels: u16,
        bits_per_second: u32,
        /// Samples that the encoder puts in front of the real sound.
        delay: u32,
    },
}

pub struct Track {
    pub kind: Kind,
    /// Time steps per second.
    pub scale: u32,
}

pub struct Sample {
    pub data: Vec<u8>,
    pub duration: u32,
    pub key: bool,
}

struct State {
    track: Track,
    waiting: Vec<Sample>,
    /// Size, duration and key flag of everything that is on the disk.
    done: Vec<(u32, u32, bool)>,
    /// Position and number of samples of every piece on the disk.
    pieces: Vec<(u64, u32)>,
    time: u64,
}

pub struct Writer<W> {
    out: W,
    tracks: Vec<State>,
    /// Where the 16 bytes are that are changed at the end.
    switch: u64,
    position: u64,
    fragments: u32,
}

/// Time steps per second for the length of the whole file.
const FILE_SCALE: u32 = 1000;

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

#[derive(Default)]
struct Boxes(Vec<u8>);

impl Boxes {
    fn u8(&mut self, value: u8) -> &mut Self {
        self.0.push(value);
        self
    }
    fn u16(&mut self, value: u16) -> &mut Self {
        self.bytes(&value.to_be_bytes())
    }
    fn u32(&mut self, value: u32) -> &mut Self {
        self.bytes(&value.to_be_bytes())
    }
    fn u64(&mut self, value: u64) -> &mut Self {
        self.bytes(&value.to_be_bytes())
    }
    fn zeros(&mut self, count: usize) -> &mut Self {
        self.0.resize(self.0.len() + count, 0);
        self
    }
    fn bytes(&mut self, bytes: &[u8]) -> &mut Self {
        self.0.extend_from_slice(bytes);
        self
    }
    fn matrix(&mut self) -> &mut Self {
        MATRIX.iter().for_each(|value| {
            self.u32(*value);
        });
        self
    }

    fn open(&mut self, name: &[u8; 4], fill: impl FnOnce(&mut Self)) {
        let start = self.0.len();
        self.u32(0).bytes(name);
        fill(self);
        let size = (self.0.len() - start) as u32;
        self.0[start..start + 4].copy_from_slice(&size.to_be_bytes());
    }

    /// A box that begins with a version and flags.
    fn full(&mut self, name: &[u8; 4], version: u8, flags: u32, fill: impl FnOnce(&mut Self)) {
        self.open(name, |out| {
            out.u32(u32::from(version) << 24 | flags);
            fill(out);
        });
    }
}

impl<W: Write + Seek> Writer<W> {
    pub fn new(mut out: W, tracks: Vec<Track>) -> io::Result<Self> {
        let tracks: Vec<State> = tracks
            .into_iter()
            .map(|track| State {
                track,
                waiting: Vec::new(),
                done: Vec::new(),
                pieces: Vec::new(),
                time: 0,
            })
            .collect();

        let mut head = Boxes::default();
        head.open(b"ftyp", |out| {
            out.bytes(b"isom").u32(0x200).bytes(b"isomiso6mp41");
        });
        let switch = head.0.len() as u64;
        head.open(b"free", |out| {
            out.zeros(8);
        });
        header(&mut head, &tracks, false);
        out.write_all(&head.0)?;
        Ok(Self {
            out,
            tracks,
            switch,
            position: head.0.len() as u64,
            fragments: 0,
        })
    }

    pub fn push(&mut self, track: usize, sample: Sample) {
        self.tracks[track].waiting.push(sample);
    }

    /// Writes everything that is waiting as one fragment.
    pub fn flush(&mut self) -> io::Result<()> {
        if self.tracks.iter().all(|track| track.waiting.is_empty()) {
            return Ok(());
        }
        self.fragments += 1;

        // The header holds positions that depend on its own size, so it is
        // built twice. Both have the same size.
        let size = self.fragment(0).0.len() as u32;
        let head = self.fragment(size + 8);
        let content: usize = self
            .tracks
            .iter()
            .flat_map(|track| &track.waiting)
            .map(|sample| sample.data.len())
            .sum();
        self.out.write_all(&head.0)?;
        self.out.write_all(&(content as u32 + 8).to_be_bytes())?;
        self.out.write_all(b"mdat")?;
        self.position += u64::from(size) + 8;

        for state in &mut self.tracks {
            if state.waiting.is_empty() {
                continue;
            }
            let count = state.waiting.len() as u32;
            state.pieces.push((self.position, count));
            for sample in state.waiting.drain(..) {
                self.out.write_all(&sample.data)?;
                let size = sample.data.len() as u32;
                self.position += u64::from(size);
                state.time += u64::from(sample.duration);
                state.done.push((size, sample.duration, sample.key));
            }
        }
        self.out.flush()
    }

    fn fragment(&self, content: u32) -> Boxes {
        let mut head = Boxes::default();
        let mut offset = content;
        head.open(b"moof", |out| {
            out.full(b"mfhd", 0, 0, |out| {
                out.u32(self.fragments);
            });
            for (index, state) in self.tracks.iter().enumerate() {
                if state.waiting.is_empty() {
                    continue;
                }
                out.open(b"traf", |out| {
                    // Positions count from the start of this fragment.
                    out.full(b"tfhd", 0, 0x20000, |out| {
                        out.u32(index as u32 + 1);
                    });
                    out.full(b"tfdt", 1, 0, |out| {
                        out.u64(state.time);
                    });
                    out.full(b"trun", 0, 0x701, |out| {
                        out.u32(state.waiting.len() as u32).u32(offset);
                        for sample in &state.waiting {
                            let size = sample.data.len() as u32;
                            out.u32(sample.duration).u32(size);
                            out.u32(if sample.key { 0x200_0000 } else { 0x101_0000 });
                            offset += size;
                        }
                    });
                });
            }
        });
        head
    }

    /// Writes the table for the whole file and returns the output.
    pub fn finish(mut self) -> io::Result<W> {
        self.flush()?;
        let mut table = Boxes::default();
        header(&mut table, &self.tracks, true);
        self.out.write_all(&table.0)?;
        self.out.flush()?;

        // Everything between here and the table becomes plain content.
        let mut switch = Boxes::default();
        switch
            .u32(1)
            .bytes(b"mdat")
            .u64(self.position - self.switch);
        self.out.seek(SeekFrom::Start(self.switch))?;
        self.out.write_all(&switch.0)?;
        self.out.flush()?;
        Ok(self.out)
    }

    pub fn size(&self) -> u64 {
        self.position
    }

    pub fn get(&self) -> &W {
        &self.out
    }
}

/// The table of all tracks, either empty for fragments or for the whole file.
fn header(out: &mut Boxes, tracks: &[State], whole: bool) {
    let length = |state: &State| {
        state.time.saturating_sub(state.delay()) * u64::from(FILE_SCALE)
            / u64::from(state.track.scale)
    };
    let longest = tracks.iter().map(length).max().unwrap_or(0);
    out.open(b"moov", |out| {
        out.full(b"mvhd", 1, 0, |out| {
            out.zeros(16).u32(FILE_SCALE).u64(longest);
            out.u32(0x10000).u16(0x100).zeros(10).matrix().zeros(24);
            out.u32(tracks.len() as u32 + 1);
        });
        let mut sounds = 0;
        for (index, state) in tracks.iter().enumerate() {
            let sound = matches!(state.track.kind, Kind::Sound { .. });
            sounds += u32::from(sound);
            // Players start with the first sound track, the others are off.
            let flags = if sounds > 1 && sound { 2 } else { 3 };
            out.open(b"trak", |out| {
                out.full(b"tkhd", 1, flags, |out| {
                    out.zeros(16).u32(index as u32 + 1).zeros(4);
                    out.u64(length(state)).zeros(8).zeros(2);
                    out.u16(u16::from(sound));
                    out.u16(if sound { 0x100 } else { 0 }).zeros(2).matrix();
                    match state.track.kind {
                        Kind::Video { shown, .. } => out.u32(shown.0 << 16).u32(shown.1 << 16),
                        Kind::Sound { .. } => out.zeros(8),
                    };
                });
                if state.delay() > 0 {
                    out.open(b"edts", |out| {
                        out.full(b"elst", 1, 0, |out| {
                            out.u32(1).u64(length(state));
                            out.u64(state.delay()).u32(0x10000);
                        });
                    });
                }
                out.open(b"mdia", |out| state.media(out, whole));
            });
        }
        if !whole {
            out.open(b"mvex", |out| {
                for index in 0..tracks.len() as u32 {
                    out.full(b"trex", 0, 0, |out| {
                        out.u32(index + 1).u32(1).zeros(12);
                    });
                }
            });
        }
    });
}

impl State {
    fn delay(&self) -> u64 {
        match self.track.kind {
            Kind::Sound { delay, .. } => delay.into(),
            Kind::Video { .. } => 0,
        }
    }

    fn media(&self, out: &mut Boxes, whole: bool) {
        let sound = matches!(self.track.kind, Kind::Sound { .. });
        out.full(b"mdhd", 1, 0, |out| {
            // The language is undetermined.
            out.zeros(16).u32(self.track.scale).u64(self.time);
            out.u16(0x55c4).u16(0);
        });
        out.full(b"hdlr", 0, 0, |out| {
            out.zeros(4).bytes(if sound { b"soun" } else { b"vide" });
            out.zeros(12)
                .bytes(if sound { b"Sound\0" } else { b"Video\0" });
        });
        out.open(b"minf", |out| {
            if sound {
                out.full(b"smhd", 0, 0, |out| {
                    out.zeros(4);
                });
            } else {
                out.full(b"vmhd", 0, 1, |out| {
                    out.zeros(8);
                });
            }
            out.open(b"dinf", |out| {
                out.full(b"dref", 0, 0, |out| {
                    out.u32(1);
                    out.full(b"url ", 0, 1, |_| {});
                });
            });
            out.open(b"stbl", |out| {
                out.full(b"stsd", 0, 0, |out| {
                    out.u32(1);
                    self.track.description(out);
                });
                self.samples(out, whole);
            });
        });
    }

    fn samples(&self, out: &mut Boxes, whole: bool) {
        let (done, pieces) = if whole {
            (&self.done[..], &self.pieces[..])
        } else {
            (&[][..], &[][..])
        };
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for (_, duration, _) in done {
            match runs.last_mut() {
                Some((count, same)) if same == duration => *count += 1,
                _ => runs.push((1, *duration)),
            }
        }
        out.full(b"stts", 0, 0, |out| {
            out.u32(runs.len() as u32);
            for (count, duration) in &runs {
                out.u32(*count).u32(*duration);
            }
        });
        if done.iter().any(|(_, _, key)| !key) {
            let keys: Vec<u32> = (1..)
                .zip(done)
                .filter_map(|(number, (_, _, key))| key.then_some(number))
                .collect();
            out.full(b"stss", 0, 0, |out| {
                out.u32(keys.len() as u32);
                for number in &keys {
                    out.u32(*number);
                }
            });
        }
        let mut sizes: Vec<(u32, u32)> = Vec::new();
        for (number, (_, count)) in (1..).zip(pieces) {
            if sizes.last().is_none_or(|(_, same)| same != count) {
                sizes.push((number, *count));
            }
        }
        out.full(b"stsc", 0, 0, |out| {
            out.u32(sizes.len() as u32);
            for (number, count) in &sizes {
                out.u32(*number).u32(*count).u32(1);
            }
        });
        out.full(b"stsz", 0, 0, |out| {
            out.u32(0).u32(done.len() as u32);
            for (size, _, _) in done {
                out.u32(*size);
            }
        });
        out.full(b"co64", 0, 0, |out| {
            out.u32(pieces.len() as u32);
            for (position, _) in pieces {
                out.u64(*position);
            }
        });
    }
}

impl Track {
    fn description(&self, out: &mut Boxes) {
        match &self.kind {
            Kind::Video {
                codec,
                width,
                height,
                shown,
                header,
            } => {
                let (name, config) = match codec {
                    Codec::H264 => (b"avc1", b"avcC"),
                    Codec::Hevc => (b"hvc1", b"hvcC"),
                    Codec::Av1 => (b"av01", b"av1C"),
                };
                out.open(name, |out| {
                    out.zeros(6).u16(1).zeros(16);
                    out.u16(*width as u16).u16(*height as u16);
                    out.u32(0x48_0000).u32(0x48_0000).zeros(4).u16(1);
                    out.zeros(32).u16(24).u16(0xffff);
                    out.open(config, |out| {
                        out.bytes(header);
                    });
                    // Colours of BT.709 with limited range.
                    out.open(b"colr", |out| {
                        out.bytes(b"nclx").u16(1).u16(1).u16(1).u8(0);
                    });
                    if *shown != (*width, *height) {
                        // Width and height of one stored point.
                        let (across, down) = (shown.0 * height, shown.1 * width);
                        let (mut common, mut rest) = (across, down);
                        while rest > 0 {
                            (common, rest) = (rest, common % rest);
                        }
                        out.open(b"pasp", |out| {
                            out.u32(across / common).u32(down / common);
                        });
                    }
                });
            }
            Kind::Sound {
                rate,
                channels,
                bits_per_second,
                ..
            } => out.open(b"mp4a", |out| {
                out.zeros(6).u16(1).zeros(8).u16(*channels).u16(16);
                out.zeros(4).u32(rate << 16);
                out.full(b"esds", 0, 0, |out| {
                    const RATES: [u32; 13] = [
                        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000,
                        11025, 8000, 7350,
                    ];
                    let index = RATES.iter().position(|known| known == rate);
                    let index = index.unwrap_or(3) as u16;
                    // Low complexity, rate, channels.
                    let config = 2 << 11 | index << 7 | channels << 3;
                    out.u8(3).u8(25).u16(0).u8(0);
                    out.u8(4).u8(17).u8(0x40).u8(0x15).zeros(3);
                    out.u32(*bits_per_second).u32(*bits_per_second);
                    out.u8(5).u8(2).u16(config);
                    out.u8(6).u8(1).u8(2);
                });
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn boxes(data: &[u8]) -> Vec<(String, usize, usize)> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < data.len() {
            let word =
                |at: usize| u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            let (head, size) = match word(at) {
                1 => (16, word(at + 8) << 32 | word(at + 12)),
                size => (8, size),
            };
            assert!(size >= head && at + size <= data.len(), "broken box");
            let name = String::from_utf8_lossy(&data[at + 4..at + 8]).into();
            out.push((name, at + head, at + size));
            at += size;
        }
        out
    }

    fn find<'a>(mut data: &'a [u8], path: &str) -> &'a [u8] {
        for name in path.split('/') {
            let list = boxes(data);
            let (_, from, to) = list.iter().find(|entry| entry.0 == name).unwrap();
            data = &data[*from..*to];
        }
        data
    }

    #[test]
    fn a_file_is_valid_during_and_after_the_recording() {
        let tracks = vec![
            Track {
                kind: Kind::Video {
                    codec: Codec::H264,
                    width: 64,
                    height: 32,
                    shown: (64, 32),
                    header: vec![1, 2, 3],
                },
                scale: 90_000,
            },
            Track {
                kind: Kind::Sound {
                    rate: 48_000,
                    channels: 2,
                    bits_per_second: 192_000,
                    delay: 1024,
                },
                scale: 48_000,
            },
        ];
        let mut writer = Writer::new(Cursor::new(Vec::new()), tracks).unwrap();
        for index in 0..6u8 {
            let sample = |data: Vec<u8>, duration, key| Sample {
                data,
                duration,
                key,
            };
            let video = vec![index; 10 + usize::from(index)];
            writer.push(0, sample(video, 1500, index % 3 == 0));
            writer.push(1, sample(vec![100 + index; 5], 1024, true));
            if index % 3 == 2 {
                writer.flush().unwrap();
            }
        }

        // This is what a crash leaves behind.
        let crashed = writer.get().get_ref().clone();
        let names: Vec<String> = boxes(&crashed).into_iter().map(|b| b.0).collect();
        let fragments = ["ftyp", "free", "moov", "moof", "mdat", "moof", "mdat"];
        assert_eq!(names, fragments);
        assert_eq!(find(&crashed, "moov/trak/mdia/minf/stbl/stsz")[8..], [0; 4]);

        let done = writer.finish().unwrap().into_inner();
        let names: Vec<String> = boxes(&done).into_iter().map(|b| b.0).collect();
        assert_eq!(names, ["ftyp", "mdat", "moov"]);

        // Every position in the table leads to the first sample of its piece.
        let table = find(&done, "moov/trak/mdia/minf/stbl/co64");
        assert_eq!(table[4..8], 2u32.to_be_bytes());
        for (piece, first) in [(0, 0u8), (1, 3)] {
            let at = 8 + piece * 8;
            let at = u64::from_be_bytes(table[at..at + 8].try_into().unwrap());
            let at = at as usize;
            let size = 10 + usize::from(first);
            assert_eq!(done[at..at + size], vec![first; size]);
            assert_eq!(done[at + size], first + 1);
        }
        let keys = find(&done, "moov/trak/mdia/minf/stbl/stss");
        assert_eq!(keys[4..], [0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 4]);
    }
}
