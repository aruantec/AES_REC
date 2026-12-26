//! A light gameplay recorder with a phone remote.
//!
//! Only `platform` differs between Windows, macOS and Linux. It delivers
//! finished pictures and sound blocks, everything else is shared.

pub mod av1;
pub mod control;
pub mod file;
pub mod mp4;
pub mod nal;
pub mod pacer;
pub mod platform;
pub mod server;
pub mod settings;
pub mod sound;
pub mod timeline;
