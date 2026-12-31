use std::fs::File;
use std::io::{BufRead, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustrar_core::control::{Control, Event, Host, OverwriteAnswer, OverwriteQuery, PasswordQuery};
use rustrar_core::{Error, time};

use crate::args::{Args, Password};

/// Prints what happens and asks questions.
pub struct Console {
    pub quiet: bool,
    pub names: bool,
    progress: bool,
    yes: bool,
    errors_to_stderr: bool,
    password: Password,
    log: Option<Mutex<File>>,
    pub control: Arc<Control>,
    /// The progress line on screen, to be erased before other output.
    line: Mutex<usize>,
    asking: AtomicBool,
}

impl Console {
    pub fn new(args: &Args, control: Arc<Control>) -> Result<Arc<Self>, Error> {
        let log = match &args.error_log {
            Some(p) => {
                let file = File::options().create(true).append(true).open(p).map_err(|e| Error::File(p.clone(), e))?;
                Some(Mutex::new(file))
            }
            None => None,
        };
        let attended = std::io::stderr().is_terminal() && std::io::stdout().is_terminal();
        Ok(Arc::new(Console {
            quiet: args.quiet,
            names: !args.no_file_names && !args.quiet,
            progress: attended && !args.no_progress && !args.quiet,
            yes: args.yes,
            errors_to_stderr: args.errors_to_stderr,
            password: args.password.clone(),
            log,
            control,
            line: Mutex::new(0),
            asking: AtomicBool::new(false),
        }))
    }

    /// Shows a percentage while `work` runs.
    pub fn with_progress<T>(self: &Arc<Self>, work: impl FnOnce() -> T) -> T {
        if !self.progress {
            return work();
        }
        let done = Arc::new(AtomicBool::new(false));
        let painter = {
            let (this, done) = (self.clone(), done.clone());
            std::thread::spawn(move || {
                while !done.load(Relaxed) {
                    std::thread::park_timeout(Duration::from_millis(150));
                    if !this.asking.load(Relaxed) && !done.load(Relaxed) {
                        this.paint();
                    }
                }
            })
        };
        let result = work();
        done.store(true, Relaxed);
        painter.thread().unpark();
        let _ = painter.join();
        self.erase(&mut self.line.lock().unwrap());
        result
    }

    fn paint(&self) {
        let mut line = self.line.lock().unwrap();
        // Cleaned first, so that shortening can't cut an escape code in half.
        let mut name = printable(&self.control.current()).into_owned();
        if name.chars().count() > 60 {
            let tail: Vec<char> = name.chars().rev().take(57).collect();
            name = format!("...{}", tail.into_iter().rev().collect::<String>());
        }
        let text = format!("{:3.0}%  {name}", self.control.fraction() * 100.0);
        let width = text.chars().count();
        eprint!("\r{text}{}", " ".repeat(line.saturating_sub(width)));
        *line = width;
    }

    fn erase(&self, line: &mut usize) {
        if *line > 0 {
            eprint!("\r{}\r", " ".repeat(*line));
            *line = 0;
        }
    }

    pub fn say(&self, text: impl std::fmt::Display) {
        if !self.quiet {
            let mut line = self.line.lock().unwrap();
            self.erase(&mut line);
            print_line(&text.to_string());
        }
    }

    pub fn error(&self, text: impl std::fmt::Display) {
        let mut line = self.line.lock().unwrap();
        self.erase(&mut line);
        let text = printable(&text.to_string()).into_owned();
        if let Some(log) = &self.log {
            let now = time::long(Some(std::time::SystemTime::now()));
            let _ = writeln!(log.lock().unwrap(), "{now}  {text}");
        }
        if !self.quiet || self.errors_to_stderr {
            to_stderr(&text);
        }
    }

    fn read_answer(&self, prompt: &str) -> Option<String> {
        let mut line = self.line.lock().unwrap();
        self.erase(&mut line);
        eprint!("{prompt}");
        let _ = std::io::stderr().flush();
        let mut answer = String::new();
        match std::io::stdin().lock().read_line(&mut answer) {
            Ok(n) if n > 0 => Some(answer.trim().to_string()),
            _ => None,
        }
    }

    /// Asks for a new password, twice.
    pub fn new_password(&self) -> Result<String, Error> {
        let read = |prompt: &str| {
            rpassword::prompt_password(prompt).map_err(|_| Error::other("No password was given"))
        };
        let first = read("Enter password (will not be echoed): ")?;
        if first.is_empty() {
            return Err(Error::other("No password was given"));
        }
        if read("Reenter password: ")? != first {
            return Err(Error::other("The passwords don't match"));
        }
        Ok(first)
    }
}

/// Names and comments come from the archive, and control characters in them could move the
/// cursor, change colours or hide text in a terminal. They are shown as `?`.
pub fn printable(text: &str) -> std::borrow::Cow<'_, str> {
    let hidden = |c: char| {
        c.is_control() && c != '\n' && c != '\t' || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    if text.chars().any(hidden) {
        text.chars().map(|c| if hidden(c) { '?' } else { c }).collect::<String>().into()
    } else {
        text.into()
    }
}

/// A closed pipe, such as `rustrar l x | head`, just ends the program.
pub fn print_line(text: &str) {
    if writeln!(std::io::stdout(), "{}", printable(text)).is_err() {
        std::process::exit(0);
    }
}

/// Everything for stderr goes through here, cleaned like [`print_line`].
pub fn to_stderr(text: &str) {
    eprintln!("{}", printable(text));
}

impl Host for Console {
    fn event(&self, event: Event<'_>) {
        match event {
            Event::File { verb, name, result: Ok(()) } => {
                if self.names {
                    self.say(format!("{verb:<11}{name:<50}  OK"));
                }
            }
            Event::File { verb, name, result: Err(e) } => self.error(format!("{verb:<11}{name}: {e}")),
            Event::Skipped { name, reason } => {
                if self.names {
                    self.say(format!("Skipping   {name}: {reason}"));
                }
            }
            Event::Info(text) => self.say(text),
            Event::Warning(text) => self.error(format!("Warning: {text}")),
        }
    }

    fn ask_overwrite(&self, q: &OverwriteQuery<'_>) -> OverwriteAnswer {
        if self.yes {
            return OverwriteAnswer::YesToAll;
        }
        self.asking.store(true, Relaxed);
        let size = |s: Option<u64>| s.map_or("unknown size".into(), |s| format!("{s} bytes"));
        eprintln!(
            "\nWould you like to replace the existing file {}\n{:>16}, modified on {}\nwith a new one\n{:>16}, modified on {}",
            printable(&q.path.display().to_string()),
            size(Some(q.existing_size)),
            time::long(q.existing_modified),
            size(q.new_size),
            time::long(q.new_modified),
        );
        let answer = loop {
            let Some(answer) = self.read_answer("\n[Y]es, [N]o, [A]ll, n[E]ver, [R]ename, [Q]uit ") else {
                // Nobody there to answer.
                break OverwriteAnswer::Cancel;
            };
            break match answer.to_ascii_lowercase().as_str() {
                "y" | "yes" => OverwriteAnswer::Yes,
                "n" | "no" => OverwriteAnswer::No,
                "a" | "all" => OverwriteAnswer::YesToAll,
                "e" | "never" => OverwriteAnswer::NoToAll,
                "q" | "quit" => OverwriteAnswer::Cancel,
                "r" | "rename" => match self.read_answer("Enter new name: ") {
                    Some(name) if !name.is_empty() => OverwriteAnswer::Rename(name),
                    _ => continue,
                },
                _ => continue,
            };
        };
        self.asking.store(false, Relaxed);
        answer
    }

    fn ask_password(&self, q: &PasswordQuery<'_>) -> Option<String> {
        match &self.password {
            Password::Never => return None,
            // The one given was wrong; a script must not hang on a question.
            Password::Given(_) => return None,
            _ => {}
        }
        if !std::io::stdin().is_terminal() {
            return None;
        }
        self.asking.store(true, Relaxed);
        self.erase(&mut self.line.lock().unwrap());
        if q.retry {
            eprintln!("The password is incorrect.");
        }
        let prompt = format!("Enter password (will not be echoed) for {}: ", printable(&q.archive.display().to_string()));
        let answer = rpassword::prompt_password(prompt).ok();
        self.asking.store(false, Relaxed);
        answer
    }
}
