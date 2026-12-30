//! What the user chose, and the phones that may control the recorder.

use std::{fmt::Write, fs, io, path::PathBuf, sync::Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{nal::Codec, platform};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// The screen that shows the front window.
    #[default]
    Screen,
    /// Only the front window. Messages from other programs stay out.
    Window,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    Small,
    #[default]
    Good,
    Best,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub folder: PathBuf,
    pub source: Source,
    pub codec: Codec,
    pub quality: Quality,
    /// Pictures per second.
    pub rate: u32,
    /// Greatest height of the recording. Zero keeps the size of the source.
    pub height: u32,
    pub cursor: bool,
    pub microphone: bool,
    /// Screen capture only. Use the monitor's work area at the start of a take.
    pub exclude_taskbar: bool,
    pub sounds: bool,
    pub keep_phone_awake: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            folder: platform::videos().join("AruanREC"),
            source: Source::default(),
            codec: Codec::default(),
            quality: Quality::default(),
            rate: 60,
            height: 0,
            cursor: false,
            microphone: false,
            exclude_taskbar: false,
            sounds: true,
            keep_phone_awake: true,
        }
    }
}

impl Settings {
    /// Brings values from a file or a phone into the supported range.
    pub fn checked(mut self) -> Self {
        if ![30, 60, 120].contains(&self.rate) {
            self.rate = 60;
        }
        if self.height != 0 {
            self.height = self.height.clamp(360, 4320);
        }
        self
    }

    /// The size of the recording. Both sides are even, as the encoder needs it.
    pub fn picture_size(&self, width: u32, height: u32) -> (u32, u32) {
        let (width, height) = (width.max(2), height.max(2));
        // H.264 ends at 4096, which only matters for very wide screens.
        let widest = match self.codec {
            Codec::H264 => 4096,
            Codec::Hevc | Codec::Av1 => 7680,
        };
        let mut scale = (f64::from(widest) / f64::from(width)).min(1.0);
        if self.height != 0 {
            scale = scale.min(f64::from(self.height) / f64::from(height));
        }
        let even = |side: u32| ((f64::from(side) * scale / 2.0).round() as u32 * 2).max(128);
        (even(width), even(height))
    }

    pub fn bits_per_second(&self, width: u32, height: u32) -> u32 {
        let mut bits = match self.quality {
            Quality::Small => 0.07,
            Quality::Good => 0.13,
            Quality::Best => 0.22,
        };
        bits *= match self.codec {
            Codec::H264 => 1.0,
            Codec::Hevc => 0.65,
            Codec::Av1 => 0.5,
        };
        // Twice the pictures do not need twice the data.
        let rate = 60.0 * (f64::from(self.rate) / 60.0).powf(0.7);
        let bits = f64::from(width) * f64::from(height) * rate * bits;
        bits.clamp(2e6, 200e6) as u32
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Phone {
    pub name: String,
    /// Hash of the key. The key itself is only on the phone.
    pub key: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub settings: Settings,
    /// Whether phones in the home network can connect.
    pub remote: bool,
    pub port: u16,
    pub phones: Vec<Phone>,
    /// Key of the page on this computer.
    pub key: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            settings: Settings::default(),
            remote: true,
            port: 47_110,
            phones: Vec::new(),
            key: String::new(),
        }
    }
}

/// The settings together with the file that keeps them.
pub struct Store {
    path: PathBuf,
    config: Mutex<Config>,
}

impl Store {
    pub fn open(path: PathBuf) -> Self {
        let read = fs::read(&path).ok();
        let config = read.and_then(|data| serde_json::from_slice(&data).ok());
        let mut config: Config = config.unwrap_or_default();
        config.settings = config.settings.checked();
        if config.key.is_empty() {
            config.key = random_key();
        }
        let store = Self {
            path,
            config: Mutex::new(config),
        };
        // A read-only disk is no reason not to record.
        let _ = store.change(|_| ());
        store
    }

    pub fn get(&self) -> Config {
        self.config.lock().unwrap().clone()
    }

    pub fn change<T>(&self, change: impl FnOnce(&mut Config) -> T) -> io::Result<T> {
        let mut config = self.config.lock().unwrap();
        let result = change(&mut config);
        if let Some(folder) = self.path.parent() {
            fs::create_dir_all(folder)?;
        }
        // The old file stays complete until the new one is.
        let fresh = self.path.with_extension("new");
        fs::write(&fresh, serde_json::to_vec_pretty(&*config)?)?;
        fs::rename(&fresh, &self.path)?;
        Ok(result)
    }
}

pub fn random_key() -> String {
    let mut bytes = [0; 24];
    getrandom::fill(&mut bytes).expect("the system has no random numbers");
    hex(&bytes)
}

pub fn hash(key: &str) -> String {
    hex(&Sha256::digest(key.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}
