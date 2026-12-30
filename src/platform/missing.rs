//! Stands in for systems that have no recording part yet.

use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use super::{Request, Started};

pub fn start(_: Request) -> Result<Started, String> {
    Err("Recording is not available on this system yet".into())
}

pub fn now() -> i64 {
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    time.map_or(0, |time| time.as_nanos() as i64 / 100)
}

pub fn stamp() -> String {
    format!("{}", now() / crate::timeline::SECOND)
}

pub fn free_space(_: &Path) -> Option<u64> {
    None
}

pub fn videos() -> PathBuf {
    std::env::home_dir().unwrap_or_default().join("Videos")
}

pub fn config_folder() -> PathBuf {
    std::env::home_dir()
        .unwrap_or_default()
        .join(".config/aruanrec")
}

pub fn computer() -> String {
    "Computer".into()
}

pub fn codecs() -> &'static [crate::nal::Codec] {
    &[]
}

pub fn open(_: &str) {}

pub fn cue(_: bool) {}

pub const SYSTEM: &str = "the computer";

pub fn network_name() -> Option<String> {
    None
}

pub fn autostart() -> bool {
    false
}

pub fn set_autostart(_: bool) -> Result<(), String> {
    Err("Not available on this system yet".into())
}

pub fn keep_awake(_: bool) {}
