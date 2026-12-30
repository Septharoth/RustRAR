use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, SystemTime};

use crate::error::{Error, Result};

/// Shared between a running operation and whoever watches it.
#[derive(Default)]
pub struct Control {
    cancelled: AtomicBool,
    paused: AtomicBool,
    pub total_bytes: AtomicU64,
    pub done_bytes: AtomicU64,
    pub total_files: AtomicU64,
    pub done_files: AtomicU64,
    /// Bytes written to the archive so far, for the ratio.
    pub packed_bytes: AtomicU64,
    current: Mutex<String>,
}

impl Control {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Relaxed);
        self.paused.store(false, Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Relaxed);
    }
    pub fn is_paused(&self) -> bool {
        self.paused.load(Relaxed)
    }
    /// Waits while paused; fails once cancelled. Called between chunks of work.
    pub fn check(&self) -> Result<()> {
        while self.paused.load(Relaxed) && !self.is_cancelled() {
            std::thread::sleep(Duration::from_millis(40));
        }
        if self.is_cancelled() { Err(Error::Cancelled) } else { Ok(()) }
    }
    pub fn advance(&self, bytes: u64) -> Result<()> {
        self.done_bytes.fetch_add(bytes, Relaxed);
        self.check()
    }
    pub fn begin(&self, files: u64, bytes: u64) {
        self.total_files.store(files, Relaxed);
        self.total_bytes.store(bytes, Relaxed);
        self.done_files.store(0, Relaxed);
        self.done_bytes.store(0, Relaxed);
        self.packed_bytes.store(0, Relaxed);
    }
    pub fn set_current(&self, name: &str) {
        let mut current = self.current.lock().unwrap();
        current.clear();
        current.push_str(name);
    }
    pub fn current(&self) -> String {
        self.current.lock().unwrap().clone()
    }
    pub fn file_done(&self) {
        self.done_files.fetch_add(1, Relaxed);
    }
    pub fn fraction(&self) -> f32 {
        let total = self.total_bytes.load(Relaxed);
        if total == 0 {
            let files = self.total_files.load(Relaxed);
            return if files == 0 { 0.0 } else { self.done_files.load(Relaxed) as f32 / files as f32 };
        }
        (self.done_bytes.load(Relaxed) as f64 / total as f64).min(1.0) as f32
    }
}

#[derive(Debug)]
pub enum Event<'a> {
    /// Finished with a file. `verb` is what was done to it, such as "Extracting".
    File { verb: &'static str, name: &'a str, result: std::result::Result<(), &'a Error> },
    /// Left alone, and why.
    Skipped { name: &'a str, reason: &'static str },
    Info(String),
    Warning(String),
}

pub struct OverwriteQuery<'a> {
    pub path: &'a Path,
    pub existing_size: u64,
    pub existing_modified: Option<SystemTime>,
    pub new_size: Option<u64>,
    pub new_modified: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverwriteAnswer {
    Yes,
    YesToAll,
    No,
    NoToAll,
    /// Save under this file name instead.
    Rename(String),
    /// Give this and later clashes a new name automatically.
    RenameAll,
    Cancel,
}

pub struct PasswordQuery<'a> {
    pub archive: &'a Path,
    /// The last password didn't work.
    pub retry: bool,
}

/// The user interface, as the engine sees it.
pub trait Host: Send + Sync {
    fn event(&self, _event: Event<'_>) {}
    fn ask_overwrite(&self, _query: &OverwriteQuery<'_>) -> OverwriteAnswer {
        OverwriteAnswer::No
    }
    fn ask_password(&self, _query: &PasswordQuery<'_>) -> Option<String> {
        None
    }
}

/// Answers no question and reports nothing.
pub struct Quiet;
impl Host for Quiet {}
