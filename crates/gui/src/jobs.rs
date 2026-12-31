//! The operations behind the commands, each run as a task.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use eframe::egui;
use rustrar_core::control::{Control, Host};
use rustrar_core::format::Target;
use rustrar_core::ops::add::{self, AddOptions};
use rustrar_core::ops::repair::Repaired;
use rustrar_core::ops::scan::{ScanOptions, scan_with};
use rustrar_core::ops::{self};
use rustrar_core::read::{self, Archive};
use rustrar_core::sfx::SfxConfig;
use rustrar_core::write::{Sfx, WriteOptions};
use rustrar_core::{Error, Result, mask, names, par2};

use crate::app::App;
use crate::browser::Opened;
use crate::dialogs::{ExtractJob, FindJob};
use crate::settings::Subfolder;
use crate::task::{Found, Outcome, Task, UiHost};

/// An archive that may already be open.
pub struct Handle {
    pub path: PathBuf,
    password: Option<String>,
    reader: Option<Archive>,
}

impl Handle {
    fn open(self, host: &dyn Host) -> Result<Archive> {
        match self.reader {
            Some(r) => Ok(r),
            None => read::open(&self.path, self.password.as_deref(), host),
        }
    }
}

fn errors(list: Vec<(String, Error)>) -> Vec<String> {
    list.into_iter().map(|(name, e)| format!("{name}: {e}")).collect()
}

/// Puts each archive in a folder of its own, or not.
fn destination(archive: &Archive, dest: &Path, subfolder: Subfolder) -> PathBuf {
    match subfolder {
        Subfolder::Never => dest.to_path_buf(),
        Subfolder::Always => dest.join(names::archive_stem(&archive.path)),
        Subfolder::Smart => ops::extract::smart_destination(archive, dest),
    }
}

impl App {
    fn passwords(&self, path: &Path) -> Vec<String> {
        let mut all: Vec<String> = self.password.iter().cloned().collect();
        all.extend(self.settings.passwords_for(&path.file_name().unwrap_or_default().to_string_lossy()));
        all
    }

    /// The archive in the window, with its reader if no other task has it.
    fn current(&mut self) -> Option<Handle> {
        let opened: &mut Opened = self.browser.archive.as_mut()?;
        Some(Handle { path: opened.path.clone(), password: opened.password.clone(), reader: opened.reader.take() })
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        title: &str,
        subject: &Path,
        work: impl FnOnce(&UiHost, &Control) -> Result<Outcome> + Send + 'static,
    ) {
        let task = Task::start(ctx, title, subject, self.passwords(subject), work);
        self.tasks.push(task);
    }

    pub fn open_archive(&mut self, ctx: &egui::Context, path: PathBuf, nested: bool) {
        if let Some(e) = crate::app::unreadable([&path]) {
            return self.fail("Open", &e);
        }
        self.nested = nested;
        let subject = path.clone();
        let work = move |host: &UiHost, _: &Control| {
            Ok(Outcome { opened: Some(read::open(&path, None, host)?), ..Default::default() })
        };
        self.tasks.push(Task::start(ctx, "Opening", &subject, self.passwords(&subject), work).quiet());
    }

    /// Reads the open archive again after a change.
    fn reopened(path: &Path, host: &UiHost, password: Option<String>) -> Option<Archive> {
        read::open(path, password.as_deref(), host).ok()
    }

    pub fn start_extract(&mut self, ctx: &egui::Context, job: ExtractJob) {
        let ExtractJob { archives, dest, mut options, relative, subfolder, reveal } = job;
        if archives.is_empty() {
            let wanted = self.browser.chosen_entries();
            if relative && !self.browser.chosen().is_empty() {
                options.strip_prefix = self.browser.inner().to_string();
            }
            let Some(handle) = self.current() else { return };
            let subject = handle.path.clone();
            self.start(ctx, "Extracting", &subject, move |host, control| {
                let mut archive = handle.open(host)?;
                let dest = destination(&archive, &dest, subfolder);
                let done = ops::extract::extract(&mut archive, &wanted, &dest, &options, host, control)?;
                Ok(Outcome {
                    message: format!("Extracted {} files to {}", done.files, dest.display()),
                    errors: errors(done.errors),
                    opened: Some(archive),
                    reveal: reveal.then_some(dest),
                    changed: true,
                    ..Default::default()
                })
            });
            return;
        }
        let subject = archives[0].clone();
        self.start(ctx, "Extracting", &subject, move |host, control| {
            let mut all = Vec::new();
            let mut files = 0;
            let mut last = dest.clone();
            let mut seen = HashSet::new();
            for path in &archives {
                let result = (|| {
                    let mut archive = read::open(path, None, host)?;
                    // Several volumes of one set may have been selected.
                    if !seen.insert(archive.path.clone()) {
                        return Ok(None);
                    }
                    let dest = destination(&archive, &dest, subfolder);
                    let wanted = (0..archive.entries().len()).collect();
                    let done = ops::extract::extract(&mut archive, &wanted, &dest, &options, host, control)?;
                    Ok(Some((done, dest)))
                })();
                match result {
                    Ok(Some((done, dest))) => {
                        files += done.files;
                        all.extend(errors(done.errors));
                        last = dest;
                    }
                    Ok(None) => {}
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(e) if archives.len() == 1 => return Err(e),
                    Err(e) => all.push(format!("{}: {e}", path.display())),
                }
            }
            let shown = if archives.len() > 1 { dest } else { last };
            Ok(Outcome {
                message: format!("Extracted {files} files to {}", shown.display()),
                errors: all,
                reveal: reveal.then_some(shown),
                changed: true,
                ..Default::default()
            })
        });
    }

    pub fn start_test(&mut self, ctx: &egui::Context, archives: Vec<PathBuf>) {
        let current = if archives.is_empty() { self.current() } else { None };
        let Some(subject) = current.as_ref().map(|h| h.path.clone()).or_else(|| archives.first().cloned()) else { return };
        self.start(ctx, "Testing", &subject, move |host, control| {
            let from_window = current.is_some();
            let mut handles: Vec<Handle> = current.into_iter().collect();
            handles.extend(archives.into_iter().map(|path| Handle { path, password: None, reader: None }));
            let single = handles.len() == 1;
            let mut problems = Vec::new();
            let mut files = 0;
            let mut returned = None;
            for handle in handles {
                let path = handle.path.clone();
                let result = (|| {
                    let mut archive = handle.open(host)?;
                    let all = (0..archive.entries().len()).collect();
                    let tested = ops::test::test(&mut archive, &all, host, control)?;
                    Ok((archive, tested))
                })();
                match result {
                    Ok((archive, tested)) => {
                        files += tested.files;
                        problems.extend(errors(tested.errors));
                        problems.extend(archive.info().warnings.iter().cloned());
                        returned = Some(archive);
                    }
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(e) if single => return Err(e),
                    Err(e) => problems.push(format!("{}: {e}", path.display())),
                }
                if let Some(recovery) = par2::find_for(&path) {
                    let status = par2::verify(&recovery, control)?;
                    if !status.is_intact() {
                        let advice = if status.is_repairable() { "\"Repair\" can restore them" } else { "too many to repair" };
                        problems.push(format!("Recovery data: {} damaged blocks, {advice}", status.damaged_slices));
                    }
                }
            }
            Ok(Outcome {
                message: if problems.is_empty() { format!("No errors found in {files} files") } else { String::new() },
                errors: problems,
                opened: returned.filter(|_| from_window),
                ..Default::default()
            })
        });
    }

    pub fn start_add(
        &mut self,
        ctx: &egui::Context,
        path: PathBuf,
        files: Vec<PathBuf>,
        options: AddOptions,
        scan_options: ScanOptions,
    ) {
        let mut options = options;
        if options.write.password.is_none() && options.write.target.supports_encryption() {
            options.write.password.clone_from(&self.password);
        }
        let showing = self.release(&path);
        let subject = path.clone();
        self.start(ctx, "Creating archive", &subject, move |host, control| {
            let list: Option<Vec<String>> = files.iter().map(|f| f.to_str().map(String::from)).collect();
            let list = list.ok_or_else(|| Error::other(crate::app::unreadable(&files).unwrap_or_default()))?;
            let (found, left_out) = scan_with(&list, &scan_options, host, control)?;
            if found.is_empty() {
                return Err(Error::other("There are no files to add"));
            }
            let password = options.write.password.clone();
            let done = add::add(&path, found, &options, host, control)?;
            let problems = host.log.lock().unwrap().clone();
            let volumes = if done.paths.len() > 1 { format!(", {} volumes", done.paths.len()) } else { String::new() };
            let message = if done.unchanged {
                "The archive is up to date".to_string()
            } else {
                format!("{} added, {}{volumes}", done.added, crate::browser::size_text(done.size))
            };
            // Said in the message too, not only in the list below it.
            let message = match left_out {
                0 => message,
                n => format!("{message}; {n} couldn't be added"),
            };
            Ok(Outcome {
                message,
                errors: problems,
                opened: if showing { Self::reopened(&path, host, password) } else { None },
                changed: true,
                ..Default::default()
            })
        });
    }

    /// Closes the archive in the window if a task is about to write it.
    fn release(&mut self, path: &Path) -> bool {
        match &mut self.browser.archive {
            Some(a) if ops::scan::same_file(&a.path, path) => {
                a.reader = None;
                true
            }
            _ => false,
        }
    }

    /// Changes the archive in the window.
    fn start_change(
        &mut self,
        ctx: &egui::Context,
        title: &str,
        change: impl FnOnce(Archive, &WriteOptions, &UiHost, &Control) -> Result<String> + Send + 'static,
    ) {
        let Some(handle) = self.current() else { return };
        let subject = handle.path.clone();
        self.start(ctx, title, &subject, move |host, control| {
            let path = handle.path.clone();
            let archive = handle.open(host)?;
            let mut password = archive.password.clone();
            if password.is_none() && archive.entries().iter().any(|e| e.encrypted) {
                password = host.ask_password(&rustrar_core::PasswordQuery { archive: &path, retry: false });
            }
            let options = WriteOptions {
                encrypt_names: archive.info().encrypted_names,
                password: password.clone(),
                ..Default::default()
            };
            let message = change(archive, &options, host, control)?;
            Ok(Outcome { message, opened: Self::reopened(&path, host, password), changed: true, ..Default::default() })
        });
    }

    pub fn start_delete(&mut self, ctx: &egui::Context) {
        let wanted = self.browser.chosen_entries();
        self.start_change(ctx, "Deleting", move |archive, options, host, control| {
            let n = add::delete(archive, &wanted, options, host, control)?;
            Ok(format!("Deleted {n}"))
        });
    }

    pub fn start_rename(&mut self, ctx: &egui::Context, from: String, to: String) {
        self.start_change(ctx, "Renaming", move |archive, options, host, control| {
            add::rename(archive, &[(from, to)], options, host, control).map(|_| String::new())
        });
    }

    pub fn start_comment(&mut self, ctx: &egui::Context, text: String) {
        self.start_change(ctx, "Writing the comment", move |archive, options, host, control| {
            add::comment(archive, &text, options, host, control).map(|_| String::new())
        });
    }

    pub fn start_sfx(&mut self, ctx: &egui::Context, config: SfxConfig) {
        let Some(handle) = self.current() else { return };
        let subject = handle.path.clone();
        self.start(ctx, "Converting", &subject, move |host, control| {
            let module = rustrar_core::sfx::module(None, false)?;
            let made = add::to_sfx(handle.open(host)?, Sfx { module, config }, host, control)?;
            Ok(Outcome { message: format!("Created {}", made.display()), changed: true, ..Default::default() })
        });
    }

    pub fn start_protect(&mut self, ctx: &egui::Context, path: PathBuf, percent: u32) {
        let subject = path.clone();
        self.start(ctx, "Adding recovery data", &subject, move |_, control| {
            let volumes = read::volumes(&path);
            let out = par2::path_for(&volumes[0]);
            par2::create(&volumes, &out, percent, control)?;
            Ok(Outcome { message: format!("Created {}", out.display()), changed: true, ..Default::default() })
        });
    }

    pub fn start_repair(&mut self, ctx: &egui::Context, path: PathBuf) {
        let subject = path.clone();
        self.start(ctx, "Repairing", &subject, move |host, control| {
            let folder = path.parent().unwrap_or(Path::new(".")).to_path_buf();
            let message = match ops::repair::repair(&path, &folder, None, host, control)? {
                Repaired::NotDamaged => "The archive is not damaged".to_string(),
                Repaired::Fixed(paths) => {
                    let names: Vec<_> =
                        paths.iter().map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
                    format!("Restored completely: {}", names.join(", "))
                }
                Repaired::Rebuilt { path, files, lost } => {
                    format!("Saved {files} files and folders to {}. {lost} could not be saved", path.display())
                }
            };
            Ok(Outcome { message, errors: host.log.lock().unwrap().clone(), changed: true, ..Default::default() })
        });
    }

    pub fn start_convert(&mut self, ctx: &egui::Context, archives: Vec<PathBuf>, target: Target, level: u8, remove: bool) {
        let Some(subject) = archives.first().cloned() else { return };
        self.start(ctx, "Converting", &subject, move |host, control| {
            let mut problems = Vec::new();
            let mut done = 0;
            for path in &archives {
                let to = path.with_file_name(format!("{}.{}", names::archive_stem(path), target.extension()));
                let mut options = AddOptions::default();
                options.write.target = target;
                options.write.level = level;
                options.test_after = remove;
                // Opened first, as this may ask for the password.
                let result = read::open(path, None, host).and_then(|a| {
                    let password = a.password.clone();
                    if a.entries().iter().any(|e| e.encrypted) {
                        if !target.supports_encryption() {
                            let why = format!("It is encrypted, and {} archives can't be. Choose 7Z or ZIP", target.label());
                            return Err(Error::unsupported(why));
                        }
                        options.write.password.clone_from(&password);
                    }
                    ops::convert::convert(path, &to, password.as_deref(), &options, false, host, control)
                });
                match result {
                    Ok((_, lost)) => {
                        done += 1;
                        // The original goes only when nothing of it was left behind.
                        if remove && lost == 0 {
                            for volume in read::volumes(path) {
                                if let Err(e) = trash::delete(&volume) {
                                    problems.push(format!("{}: {e}", volume.display()));
                                }
                            }
                        }
                    }
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(e) => problems.push(format!("{}: {e}", path.display())),
                }
            }
            Ok(Outcome { message: format!("Converted {done} archives"), errors: problems, changed: true, ..Default::default() })
        });
    }

    pub fn start_find(&mut self, ctx: &egui::Context, job: FindJob) {
        let current = if job.here { self.current() } else { None };
        let subject = current.as_ref().map_or_else(|| job.folder.clone(), |h| h.path.clone());
        self.start(ctx, "Searching", &subject, move |host, control| {
            let from_window = current.is_some();
            let mut found = Vec::new();
            let mut problems = Vec::new();
            let mut opened = None;
            let mut search = |archive: &mut Archive, found: &mut Vec<Found>| -> Result<()> {
                let path = archive.path.clone();
                let hit = |name: &str| job.names.iter().any(|m| mask::matches(m, name));
                let named: HashSet<usize> =
                    archive.entries().iter().enumerate().filter(|(_, e)| hit(e.name())).map(|(i, _)| i).collect();
                let Some(query) = &job.query else {
                    let mut named: Vec<_> = named.into_iter().collect();
                    named.sort_unstable();
                    found.extend(named.into_iter().map(|i| Found {
                        archive: path.clone(),
                        name: archive.entries()[i].path.clone(),
                        detail: String::new(),
                    }));
                    return Ok(());
                };
                if archive.needs_password() {
                    let password = host.ask_password(&rustrar_core::PasswordQuery { archive: &path, retry: false });
                    archive.set_password(password);
                }
                ops::find::search(
                    archive,
                    &named,
                    query,
                    control,
                    &mut |m| found.push(Found { archive: path.clone(), name: m.path, detail: m.context.trim().into() }),
                    &mut |name, e| problems.push(format!("{}: {name}: {e}", path.display())),
                )
            };
            if let Some(handle) = current {
                let mut archive = handle.open(host)?;
                search(&mut archive, &mut found)?;
                opened = Some(archive);
            } else {
                let mut folders = vec![job.folder.clone()];
                let mut failed = Vec::new();
                while let Some(folder) = folders.pop() {
                    control.check()?;
                    for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
                        let (path, name) = (entry.path(), entry.file_name().to_string_lossy().into_owned());
                        let Ok(kind) = entry.file_type() else { continue };
                        if kind.is_dir() {
                            if job.subfolders {
                                folders.push(path);
                            }
                            continue;
                        }
                        control.set_current(&path.display().to_string());
                        if job.names.iter().any(|m| mask::matches(m, &name)) {
                            let detail = match &job.query {
                                None => Some(String::new()),
                                Some(q) => in_file(&path, q, control)?,
                            };
                            found.extend(detail.map(|detail| Found { archive: path.clone(), name: String::new(), detail }));
                        }
                        if job.in_archives && rustrar_core::format::looks_like_archive(&path) {
                            let result = read::open(&path, None, host).and_then(|mut a| search(&mut a, &mut found));
                            match result {
                                Err(Error::Cancelled) => return Err(Error::Cancelled),
                                Err(e) => failed.push(format!("{}: {e}", path.display())),
                                Ok(()) => {}
                            }
                        }
                    }
                }
                problems.extend(failed);
            }
            Ok(Outcome {
                errors: problems,
                opened: opened.filter(|_| from_window),
                found: Some(found),
                ..Default::default()
            })
        });
    }

    /// Unpacks what is selected to a temporary folder while a drag waits. Returns the folder.
    pub fn unpack_for(&mut self, folder: &Path) -> bool {
        let wanted = self.browser.chosen_entries();
        let inner = self.browser.inner().to_string();
        let Some(handle) = self.current() else { return false };
        let control = std::sync::Arc::new(Control::new());
        let worker = {
            let (control, folder) = (control.clone(), folder.to_path_buf());
            std::thread::spawn(move || {
                let mut archive = handle.open(&rustrar_core::Quiet)?;
                let options = ops::extract::ExtractOptions { strip_prefix: inner, ..Default::default() };
                let done = ops::extract::extract(&mut archive, &wanted, &folder, &options, &rustrar_core::Quiet, &control)?;
                Ok::<_, Error>((archive, errors(done.errors)))
            })
        };
        let mut progress = None;
        let start = std::time::Instant::now();
        while !worker.is_finished() {
            std::thread::sleep(std::time::Duration::from_millis(30));
            if start.elapsed().as_millis() < 500 {
                continue;
            }
            use std::sync::atomic::Ordering::Relaxed;
            let window = progress.get_or_insert_with(|| crate::transfer::Progress::new("Extracting"));
            if !window.update(&control.current(), control.done_bytes.load(Relaxed), control.total_bytes.load(Relaxed)) {
                control.cancel();
            }
        }
        match worker.join() {
            Ok(Ok((archive, problems))) => {
                if let Some(a) = &mut self.browser.archive {
                    a.reader = Some(archive);
                }
                if !problems.is_empty() {
                    self.report("Extracting", "Some files could not be extracted", problems);
                    return false;
                }
                true
            }
            Ok(Err(Error::Cancelled)) => false,
            Ok(Err(e)) => {
                if let Some(a) = self.browser.archive.as_mut().filter(|_| e.is_password()) {
                    a.set_password(None);
                }
                self.fail("Extracting", &e.to_string());
                false
            }
            Err(_) => false,
        }
    }

    /// Where the selected files are, or will be once `unpack_for` has run for this folder.
    pub fn chosen_paths(&self, folder: &Path) -> Vec<PathBuf> {
        let chosen = self.browser.chosen();
        let names = chosen.iter().filter(|r| !r.is_up);
        if self.browser.in_archive() {
            names.filter_map(|r| names::safe_relative(&r.name)).map(|n| folder.join(n)).collect()
        } else {
            names.map(|r| r.path.clone().into()).collect()
        }
    }

    /// Nothing can be asked during a drag.
    fn lacks_password(&mut self) -> bool {
        let lacks = self.browser.in_archive()
            && self.browser.archive.as_ref().is_some_and(|a| a.password.is_none() && a.entries.iter().any(|e| e.encrypted));
        if lacks {
            self.ask_archive_password();
        }
        lacks
    }

    pub fn drag_out(&mut self) {
        if self.lacks_password() {
            return;
        }
        if !self.browser.in_archive() {
            let paths = self.chosen_paths(Path::new(""));
            crate::transfer::drag(&paths, true, || true);
            return self.refresh();
        }
        let folder = match self.temp_folder() {
            Ok(f) => f,
            Err(e) => return self.fail("Can't create a temporary folder", &e.to_string()),
        };
        let paths = self.chosen_paths(&folder);
        crate::transfer::drag(&paths, false, || self.unpack_for(&folder));
    }

    pub fn copy_files(&mut self) {
        if self.lacks_password() {
            return;
        }
        let mut folder = PathBuf::new();
        if self.browser.in_archive() {
            folder = match self.temp_folder() {
                Ok(f) => f,
                Err(e) => return self.fail("Can't create a temporary folder", &e.to_string()),
            };
            if !self.unpack_for(&folder) {
                return;
            }
        }
        let paths = self.chosen_paths(&folder);
        let text = match crate::transfer::copy(&paths) {
            // The desktop asks RustRAR for the files when they are pasted, from its own folder.
            true if cfg!(windows) => "Copied. Paste the files where you need them",
            true => "Copied. Paste the files before closing RustRAR: they come from it",
            false => "The clipboard is not available",
        };
        self.say(text);
    }

    /// Unpacks one file to a temporary folder to show or open it.
    pub fn start_view(&mut self, ctx: &egui::Context, name: String, viewer: bool) {
        // Programs and pages need the files around them.
        let extension = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        let with_others = !viewer && matches!(extension.as_str(), "exe" | "msi" | "bat" | "cmd" | "htm" | "html");
        let Some(archive) = &self.browser.archive else { return };
        let Some(index) = archive.entries.iter().position(|e| e.path == name) else { return };
        let wanted: HashSet<usize> = if with_others { (0..archive.entries.len()).collect() } else { HashSet::from([index]) };
        let folder = match self.temp_folder() {
            Ok(f) => f,
            Err(e) => return self.fail("Can't create a temporary folder", &e.to_string()),
        };
        let web_mark = self.settings.web_mark;
        let Some(handle) = self.current() else { return };
        let subject = PathBuf::from(&name);
        let source = handle.path.clone();
        let mut task = Task::start(ctx, "Unpacking", &subject, self.passwords(&source), move |host, control| {
            let mut archive = handle.open(host)?;
            let options = ops::extract::ExtractOptions { web_mark, ..Default::default() };
            let done = ops::extract::extract(&mut archive, &wanted, &folder, &options, host, control)?;
            let failed = errors(done.errors);
            let file = names::safe_relative(&name).map(|n| folder.join(n)).filter(|p| p.is_file());
            let Some(file) = file else {
                return Err(Error::Other(failed.into_iter().next().unwrap_or("The file could not be unpacked".into())));
            };
            let mut outcome = Outcome { opened: Some(archive), ..Default::default() };
            let is_archive = !viewer && rustrar_core::format::looks_like_archive(&file);
            if is_archive {
                outcome.message = "nested".into();
                outcome.launch = Some(file);
            } else if viewer {
                let size = file.metadata()?.len();
                if size > 256 << 20 {
                    return Err(Error::other("The file is too large for the viewer"));
                }
                let short = name.rsplit('/').next().unwrap_or(&name).to_string();
                outcome.view = Some((short, std::fs::read(&file)?));
            } else {
                outcome.watch = Some((file.clone(), source, name));
                outcome.launch = Some(file);
            }
            Ok(outcome)
        });
        task.quiet = true;
        self.tasks.push(task);
    }

    /// Whether anything is still running.
    pub fn is_busy(&self) -> bool {
        !self.tasks.is_empty()
    }

}

/// Looks for the text in a plain file.
fn in_file(path: &Path, query: &ops::find::Query, control: &Control) -> Result<Option<String>> {
    ops::find::search_file(path, query, control).or_else(|e| match e {
        Error::Cancelled => Err(e),
        // Locked or not ours to read.
        _ => Ok(None),
    })
}
