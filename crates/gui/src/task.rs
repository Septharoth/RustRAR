//! Operations that run beside the interface.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;
use rustrar_core::control::{Control, Event, Host, OverwriteAnswer, OverwriteQuery, PasswordQuery};
use rustrar_core::read::Archive;
use rustrar_core::{Error, Result};

/// Something only the user can decide. The worker waits for the reply.
pub enum Question {
    Overwrite {
        path: PathBuf,
        existing: (u64, Option<SystemTime>),
        new: (Option<u64>, Option<SystemTime>),
        reply: Sender<OverwriteAnswer>,
    },
    Password {
        archive: PathBuf,
        retry: bool,
        reply: Sender<Option<String>>,
    },
}

#[derive(Default)]
pub struct Outcome {
    pub message: String,
    pub errors: Vec<String>,
    /// To be shown in the main window.
    pub opened: Option<Archive>,
    /// Folder to open in the file manager.
    pub reveal: Option<PathBuf>,
    /// File to open with its program.
    pub launch: Option<PathBuf>,
    pub view: Option<(String, Vec<u8>)>,
    pub found: Option<Vec<Found>>,
    /// Files on disk or in the archive changed.
    pub changed: bool,
    /// Extracted to be edited: file on disk, archive, name inside.
    pub watch: Option<(PathBuf, PathBuf, String)>,
}

#[derive(Clone, Debug)]
pub struct Found {
    pub archive: PathBuf,
    pub name: String,
    pub detail: String,
}

pub struct UiHost {
    ctx: egui::Context,
    questions: Sender<Question>,
    /// Tried before asking.
    passwords: Mutex<Vec<String>>,
    /// The one that was last given, to open the archive again later.
    pub accepted: Mutex<Option<String>>,
    pub log: Arc<Mutex<Vec<String>>>,
    control: Arc<Control>,
}

impl UiHost {
    fn ask<T>(&self, question: Question, answer: Receiver<T>) -> Option<T> {
        self.questions.send(question).ok()?;
        self.ctx.request_repaint();
        loop {
            match answer.recv_timeout(Duration::from_millis(100)) {
                Ok(a) => return Some(a),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !self.control.is_cancelled() => {}
                Err(_) => return None,
            }
        }
    }
    pub fn note(&self, text: String) {
        self.log.lock().unwrap().push(text);
    }
}

impl Host for UiHost {
    fn event(&self, event: Event<'_>) {
        match event {
            Event::File { name, result: Err(e), .. } => self.note(format!("{name}: {e}")),
            Event::Warning(text) => self.note(text),
            _ => {}
        }
    }

    fn ask_overwrite(&self, q: &OverwriteQuery<'_>) -> OverwriteAnswer {
        let (reply, answer) = channel();
        let question = Question::Overwrite {
            path: q.path.to_path_buf(),
            existing: (q.existing_size, q.existing_modified),
            new: (q.new_size, q.new_modified),
            reply,
        };
        self.ask(question, answer).unwrap_or(OverwriteAnswer::Cancel)
    }

    fn ask_password(&self, q: &PasswordQuery<'_>) -> Option<String> {
        let saved = self.passwords.lock().unwrap().pop();
        let password = match saved {
            Some(p) => Some(p),
            None => {
                let (reply, answer) = channel();
                let retry = q.retry && self.accepted.lock().unwrap().is_some();
                self.ask(Question::Password { archive: q.archive.to_path_buf(), retry, reply }, answer).flatten()
            }
        };
        self.accepted.lock().unwrap().clone_from(&password);
        password
    }
}

pub struct Task {
    pub title: String,
    pub subject: String,
    pub control: Arc<Control>,
    pub log: Arc<Mutex<Vec<String>>>,
    pub started: Instant,
    pub background: bool,
    pub question: Option<Question>,
    /// Quick jobs show no window at first, so that nothing flashes up.
    pub quiet: bool,
    questions: Receiver<Question>,
    result: Receiver<(Result<Outcome>, Option<String>)>,
    paused_at: Option<Instant>,
    paused_for: Duration,
    speed: Speed,
}

/// Bytes per second over the last seconds, rather than since the beginning.
#[derive(Default)]
struct Speed {
    samples: std::collections::VecDeque<(Instant, u64)>,
}
impl Speed {
    fn update(&mut self, done: u64) -> f64 {
        let now = Instant::now();
        if self.samples.back().is_none_or(|(t, _)| now - *t > Duration::from_millis(250)) {
            self.samples.push_back((now, done));
        }
        while self.samples.len() > 2 && now - self.samples[0].0 > Duration::from_secs(8) {
            self.samples.pop_front();
        }
        let Some(&(then, before)) = self.samples.front() else { return 0.0 };
        let seconds = (now - then).as_secs_f64();
        if seconds < 0.3 { 0.0 } else { done.saturating_sub(before) as f64 / seconds }
    }
}

impl Task {
    pub fn start(
        ctx: &egui::Context,
        title: &str,
        subject: &Path,
        mut passwords: Vec<String>,
        work: impl FnOnce(&UiHost, &Control) -> Result<Outcome> + Send + 'static,
    ) -> Task {
        let control = Arc::new(Control::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let (question_tx, questions) = channel();
        let (result_tx, result) = channel();
        // Taken from the end.
        passwords.reverse();
        let host = UiHost {
            ctx: ctx.clone(),
            questions: question_tx,
            passwords: Mutex::new(passwords),
            accepted: Mutex::new(None),
            log: log.clone(),
            control: control.clone(),
        };
        let worker_control = control.clone();
        std::thread::spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&host, &worker_control)))
                .unwrap_or_else(|_| Err(Error::other("Something went wrong inside RustRAR. The operation was stopped")));
            let accepted = host.accepted.lock().unwrap().clone();
            let _ = result_tx.send((outcome, accepted));
            host.ctx.request_repaint();
        });
        Task {
            title: title.to_string(),
            subject: subject.file_name().map_or_else(|| subject.display().to_string(), |n| n.to_string_lossy().into()),
            control,
            log,
            started: Instant::now(),
            background: false,
            question: None,
            quiet: false,
            questions,
            result,
            paused_at: None,
            paused_for: Duration::ZERO,
            speed: Speed::default(),
        }
    }

    pub fn quiet(mut self) -> Self {
        self.quiet = true;
        self
    }

    /// The result, once there is one, with the password that was used.
    pub fn poll(&mut self) -> Option<(Result<Outcome>, Option<String>)> {
        if self.question.is_none() {
            self.question = self.questions.try_recv().ok();
        }
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            // The work ended without a word, such as by a crash: it isn't running any more.
            Err(TryRecvError::Disconnected) => Some((Err(Error::other("The operation stopped unexpectedly")), None)),
        }
    }

    pub fn is_visible(&self) -> bool {
        !self.background && (!self.quiet || self.started.elapsed() > Duration::from_millis(400))
    }

    pub fn toggle_pause(&mut self) {
        match self.paused_at.take() {
            Some(since) => {
                self.paused_for += since.elapsed();
                self.control.set_paused(false);
            }
            None => {
                self.paused_at = Some(Instant::now());
                self.control.set_paused(true);
            }
        }
    }

    pub fn elapsed(&self) -> Duration {
        let paused = self.paused_for + self.paused_at.map_or(Duration::ZERO, |t| t.elapsed());
        self.started.elapsed().saturating_sub(paused)
    }

    /// Speed in bytes per second, and the time left.
    pub fn estimate(&mut self) -> (f64, Option<Duration>) {
        let done = self.control.done_bytes.load(Relaxed);
        let total = self.control.total_bytes.load(Relaxed);
        let speed = self.speed.update(done);
        let left = (speed > 1.0 && total > done)
            .then(|| Duration::from_secs_f64(((total - done) as f64 / speed).min(3.0e6)));
        (speed, left)
    }
}
