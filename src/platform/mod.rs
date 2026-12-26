//! The parts that every system does in its own way.

use std::sync::{Arc, mpsc::SyncSender};

use crate::{
    file::{Counters, Format, Packet},
    settings::Settings,
    timeline::Timeline,
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(not(windows))]
mod missing;
#[cfg(not(windows))]
pub use missing::*;

/// The option for a start without a window, together with the computer.
pub const BACKGROUND: &str = "--background";

/// Tells the control that the recording has to end, and why.
pub type Ending = Arc<dyn Fn(Reason) + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The recorded window or screen is gone.
    SourceClosed,
    DiskFull,
    Failed(String),
}

pub struct Request {
    pub settings: Settings,
    pub timeline: Arc<Timeline>,
    pub packets: SyncSender<Packet>,
    pub counters: Arc<Counters>,
    pub ending: Ending,
}

pub struct Started {
    /// Waits in the paused state for the first `resume`.
    pub capture: Box<dyn Capture>,
    pub format: Format,
    /// Name of the recorded game, if there is one.
    pub title: Option<String>,
}

pub trait Capture: Send {
    fn pause(&mut self);
    fn resume(&mut self);
    /// Delivers everything that is still on its way.
    fn finish(self: Box<Self>) -> Result<(), String>;
}
