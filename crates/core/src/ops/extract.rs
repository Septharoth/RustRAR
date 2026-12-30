//! Unpacking to disk.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::SystemTime;

use crate::control::{Control, Event, Host, OverwriteAnswer, OverwriteQuery, PasswordQuery};
use crate::entry::{Entry, Link};
use crate::error::{Error, PathContext, Result};
use crate::names;
use crate::platform;
use crate::read::{Archive, ArchiveReader, Sink};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Overwrite {
    #[default]
    Ask,
    Always,
    Never,
    /// Save under a new name.
    Rename,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Update {
    /// Extract and replace files.
    #[default]
    All,
    /// Extract new files and replace older ones.
    Newer,
    /// Only replace older files that already exist.
    Freshen,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Paths {
    /// Full paths below the destination.
    #[default]
    Full,
    /// No folders: everything directly in the destination.
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NameCase {
    #[default]
    Keep,
    Lower,
    Upper,
}

#[derive(Clone, Debug)]
pub struct ExtractOptions {
    pub overwrite: Overwrite,
    pub update: Update,
    pub paths: Paths,
    /// `-ap` and the folder open in the GUI: removed from the front of archived names.
    pub strip_prefix: String,
    pub keep_broken: bool,
    pub restore_times: bool,
    pub restore_created: bool,
    pub restore_attributes: bool,
    /// Clear the Archive attribute.
    pub clear_archive: bool,
    pub links: bool,
    /// Allow links that point outside the destination.
    pub unsafe_links: bool,
    /// Pass the "downloaded from the internet" mark on to the files.
    pub web_mark: bool,
    pub case: NameCase,
    /// 0 for automatic.
    pub threads: usize,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        ExtractOptions {
            overwrite: Overwrite::Ask,
            update: Update::All,
            paths: Paths::Full,
            strip_prefix: String::new(),
            keep_broken: false,
            restore_times: true,
            restore_created: false,
            restore_attributes: true,
            clear_archive: false,
            links: true,
            unsafe_links: false,
            web_mark: true,
            case: NameCase::Keep,
            threads: 0,
        }
    }
}

#[derive(Debug, Default)]
pub struct Extracted {
    pub files: usize,
    pub folders: usize,
    pub bytes: u64,
    pub skipped: usize,
    /// Name and message of each entry that failed.
    pub errors: Vec<(String, Error)>,
}

impl Extracted {
    /// The exit code for a script, by the most serious error.
    pub fn exit_code(&self) -> i32 {
        self.errors.iter().map(|(_, e)| e.exit_code()).max().unwrap_or(0)
    }
}

/// Unpacks the entries in `wanted` to `dest`.
pub fn extract(
    archive: &mut Archive,
    wanted: &HashSet<usize>,
    dest: &Path,
    options: &ExtractOptions,
    host: &dyn Host,
    control: &Control,
) -> Result<Extracted> {
    std::fs::create_dir_all(dest).at(dest)?;
    let entries = archive.entries().to_vec();
    let bytes: u64 = wanted.iter().filter_map(|&i| entries[i].size).sum();
    let files = wanted.iter().filter(|&&i| !entries[i].is_dir).count();
    control.begin(files as u64, bytes);
    if let Some(free) = platform::free_space(dest).filter(|&f| f < bytes) {
        let mb = |b: u64| b.div_ceil(1 << 20);
        host.event(Event::Warning(format!(
            "There may not be enough space: {} MB needed, {} MB free",
            mb(bytes),
            mb(free)
        )));
    }

    let shared = Shared {
        dest,
        options,
        host,
        control,
        web_mark: if options.web_mark { platform::read_web_mark(&archive.path) } else { None },
        state: Mutex::new(State { overwrite: options.overwrite, ..Default::default() }),
        stopped: AtomicBool::new(false),
    };
    let mut wanted = wanted.clone();
    loop {
        run(&mut *archive.reader, &entries, &wanted, &shared, options.threads)?;
        // Ask again as long as passwords are wrong, then only redo the files that failed.
        let mut state = shared.state.lock().unwrap();
        let failed: HashSet<usize> = std::mem::take(&mut state.password_failures).into_iter().collect();
        if failed.is_empty() {
            break;
        }
        drop(state);
        let retry = archive.password.is_some();
        match host.ask_password(&PasswordQuery { archive: &archive.path, retry }) {
            Some(p) if !p.is_empty() => {
                archive.set_password(Some(p));
                let redo: u64 = failed.iter().filter_map(|&i| entries[i].size).sum();
                control.total_bytes.fetch_add(redo, Relaxed);
                wanted = failed;
            }
            _ => {
                let mut state = shared.state.lock().unwrap();
                let mut failed: Vec<_> = failed.into_iter().collect();
                failed.sort_unstable();
                for index in failed {
                    let e = if retry { Error::BadPassword } else { Error::PasswordRequired };
                    shared.failed(&mut state, &entries[index].path, e);
                }
                break;
            }
        }
    }
    finish_links(archive, &entries, &shared)?;
    let mut state = shared.state.into_inner().unwrap();
    // Folders last, deepest first, since creating files in them changes their times.
    state.folders.sort_by_key(|(path, _)| std::cmp::Reverse(path.components().count()));
    for (path, index) in &state.folders {
        let _ = restore(path, &entries[*index], options);
    }
    Ok(state.report)
}

/// Decodes on as many threads as the archive's structure allows.
fn run(
    reader: &mut dyn ArchiveReader,
    entries: &[Entry],
    wanted: &HashSet<usize>,
    shared: &Shared,
    threads: usize,
) -> Result<()> {
    let threads = match threads {
        0 => std::thread::available_parallelism().map_or(1, |n| n.get()).min(16),
        n => n,
    };
    let mut order: Vec<usize> = wanted.iter().copied().collect();
    order.sort_unstable();
    let mut groups: Vec<(u64, Vec<usize>)> = Vec::new();
    let mut last = None;
    for index in order {
        if last != Some(entries[index].group) {
            last = Some(entries[index].group);
            groups.push((0, Vec::new()));
        }
        let group = groups.last_mut().unwrap();
        group.0 += entries[index].size.unwrap_or(0) + 16384;
        group.1.push(index);
    }
    let total: u64 = groups.iter().map(|g| g.0).sum();
    let forks: Vec<_> = if threads < 2 || groups.len() < 2 || total < 1 << 20 {
        Vec::new()
    } else {
        (0..threads.min(groups.len())).map_while(|_| reader.fork()).collect()
    };
    if forks.is_empty() {
        let mut sink = FileSink::new(shared);
        return reader.read(wanted, &mut sink, shared.control);
    }
    // Runs of neighbouring groups, so reading stays mostly sequential, but small enough that no
    // thread is left with all the work at the end.
    let target = (total / (forks.len() as u64 * 8)).max(1 << 18);
    let mut batches: Vec<HashSet<usize>> = Vec::new();
    let mut size = u64::MAX;
    for (weight, group) in groups {
        if size >= target {
            batches.push(HashSet::new());
            size = 0;
        }
        batches.last_mut().unwrap().extend(group);
        size += weight;
    }
    batches.reverse();
    let queue = Mutex::new(batches);
    let first_error = Mutex::new(None);
    std::thread::scope(|scope| {
        for mut fork in forks {
            let (queue, first_error) = (&queue, &first_error);
            scope.spawn(move || {
                while !shared.stopped.load(Relaxed) {
                    let Some(batch) = queue.lock().unwrap().pop() else { return };
                    let mut sink = FileSink::new(shared);
                    if let Err(e) = fork.read(&batch, &mut sink, shared.control) {
                        shared.stopped.store(true, Relaxed);
                        first_error.lock().unwrap().get_or_insert(e);
                    }
                }
            });
        }
    });
    match first_error.into_inner().unwrap() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

struct Shared<'a> {
    dest: &'a Path,
    options: &'a ExtractOptions,
    host: &'a dyn Host,
    control: &'a Control,
    web_mark: Option<Vec<u8>>,
    state: Mutex<State>,
    stopped: AtomicBool,
}

#[derive(Default)]
struct State {
    overwrite: Overwrite,
    report: Extracted,
    folders: Vec<(PathBuf, usize)>,
    /// Made at the end, so that no file can be written through a link from the archive.
    links: Vec<(PathBuf, usize, Link)>,
    /// Where each entry went, for links to it.
    placed: HashMap<usize, PathBuf>,
    /// Names in use, since two entries may end up the same.
    taken: HashSet<PathBuf>,
    password_failures: Vec<usize>,
}

impl Shared<'_> {
    fn failed(&self, state: &mut State, name: &str, error: Error) {
        self.control.file_done();
        self.host.event(Event::File { verb: "Extracting", name, result: Err(&error) });
        state.report.errors.push((name.to_string(), error));
    }

    fn skipped(&self, state: &mut State, entry: &Entry, reason: &'static str) {
        state.report.skipped += 1;
        self.control.file_done();
        self.host.event(Event::Skipped { name: &entry.path, reason });
    }

    /// Where an entry goes, before checking what is already there.
    fn target(&self, entry: &Entry) -> Option<PathBuf> {
        let mut path = entry.path.as_str();
        let prefix = self.options.strip_prefix.trim_matches('/');
        if !prefix.is_empty() {
            let same = path.get(..prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(prefix));
            if same && path.len() == prefix.len() && entry.is_dir {
                return None;
            }
            if same && path.as_bytes().get(prefix.len()) == Some(&b'/') {
                path = &path[prefix.len() + 1..];
            }
        }
        if self.options.paths == Paths::None {
            if entry.is_dir {
                return None;
            }
            path = path.rsplit(['/', '\\']).next().unwrap_or(path);
        }
        let path = match self.options.case {
            NameCase::Keep => path.to_string(),
            NameCase::Lower => path.to_lowercase(),
            NameCase::Upper => path.to_uppercase(),
        };
        Some(self.dest.join(names::safe_relative(&path)?))
    }

    /// Decides what to do about an existing file. `None` to skip the entry.
    fn resolve(&self, state: &mut State, entry: &Entry, path: PathBuf) -> Result<Option<PathBuf>> {
        let key = |p: &Path| if cfg!(windows) { PathBuf::from(p.to_string_lossy().to_lowercase()) } else { p.to_path_buf() };
        let existing = path.symlink_metadata().ok();
        let clash = state.taken.contains(&key(&path));
        let Some(meta) = existing else {
            if clash {
                // Another thread is about to create it.
                let path = names::unused(&path);
                state.taken.insert(key(&path));
                return Ok(Some(path));
            }
            if self.options.update == Update::Freshen {
                self.skipped(state, entry, "not present in the destination");
                return Ok(None);
            }
            state.taken.insert(key(&path));
            return Ok(Some(path));
        };
        if meta.is_dir() {
            return Err(Error::File(path, std::io::Error::other("A folder with this name already exists")));
        }
        if self.options.update != Update::All {
            // FAT and ZIP times are only good to two seconds.
            let slack = std::time::Duration::from_secs(2);
            let newer = match (entry.modified, meta.modified()) {
                (Some(new), Ok(old)) => new > old + slack,
                _ => true,
            };
            if !newer {
                self.skipped(state, entry, "the existing file is not older");
                return Ok(None);
            }
        }
        let path = match state.overwrite {
            Overwrite::Always => path,
            Overwrite::Never => {
                self.skipped(state, entry, "already exists");
                return Ok(None);
            }
            Overwrite::Rename => names::unused(&path),
            Overwrite::Ask => {
                let answer = self.host.ask_overwrite(&OverwriteQuery {
                    path: &path,
                    existing_size: meta.len(),
                    existing_modified: meta.modified().ok(),
                    new_size: entry.size,
                    new_modified: entry.modified,
                });
                match answer {
                    OverwriteAnswer::Yes => path,
                    OverwriteAnswer::YesToAll => {
                        state.overwrite = Overwrite::Always;
                        path
                    }
                    OverwriteAnswer::RenameAll => {
                        state.overwrite = Overwrite::Rename;
                        names::unused(&path)
                    }
                    OverwriteAnswer::Rename(name) => {
                        let renamed = path.with_file_name(names::safe_component(&name));
                        if renamed.symlink_metadata().is_ok() { names::unused(&renamed) } else { renamed }
                    }
                    OverwriteAnswer::No | OverwriteAnswer::NoToAll => {
                        if answer == OverwriteAnswer::NoToAll {
                            state.overwrite = Overwrite::Never;
                        }
                        self.skipped(state, entry, "already exists");
                        return Ok(None);
                    }
                    OverwriteAnswer::Cancel => return Err(Error::Cancelled),
                }
            }
        };
        state.taken.insert(key(&path));
        Ok(Some(path))
    }
}

/// The file being written.
struct Open {
    path: PathBuf,
    /// Where it is written until complete, when it replaces something.
    temp: Option<PathBuf>,
    file: BufWriter<File>,
    bytes: u64,
}

struct FileSink<'a> {
    shared: &'a Shared<'a>,
    open: Option<Open>,
    /// A symbolic link whose target is stored as its data.
    target: Option<(PathBuf, Vec<u8>)>,
    error: Option<Error>,
    ignore: bool,
}

impl<'a> FileSink<'a> {
    fn new(shared: &'a Shared<'a>) -> Self {
        FileSink { shared, open: None, target: None, error: None, ignore: false }
    }

    fn start(&mut self, index: usize, entry: &Entry) -> Result<bool> {
        let shared = self.shared;
        let options = shared.options;
        self.ignore = true;
        let Some(path) = shared.target(entry) else { return Ok(false) };
        if entry.is_dir {
            if options.update != Update::Freshen {
                make_folder(&path)?;
                let mut state = shared.state.lock().unwrap();
                state.report.folders += 1;
                state.folders.push((path, index));
            }
            return Ok(false);
        }
        shared.control.set_current(&entry.path);
        if entry.link.is_some() && !options.links {
            let mut state = shared.state.lock().unwrap();
            shared.skipped(&mut state, entry, "links are not extracted");
            return Ok(false);
        }
        // Holding the lock while asking makes the other threads wait, so one question at a time.
        let mut state = shared.state.lock().unwrap();
        shared.control.check()?;
        let Some(path) = shared.resolve(&mut state, entry, path)? else { return Ok(false) };
        state.placed.insert(index, path.clone());
        self.ignore = false;
        if let Some(link) = &entry.link {
            if *link == Link::Symbolic(String::new()) {
                self.target = Some((path, Vec::new()));
                return Ok(true);
            }
            state.links.push((path, index, link.clone()));
            return Ok(false);
        }
        drop(state);
        make_folder(path.parent().unwrap_or(shared.dest))?;
        let temp = path.exists().then(|| {
            let mut name = path.file_name().unwrap_or_default().to_os_string();
            name.push(format!(".{:08x}.tmp", rand::random::<u32>()));
            path.with_file_name(name)
        });
        let file = File::create(temp.as_ref().unwrap_or(&path)).at(&path)?;
        // Claims the space at once: fails early when the disk is full, and avoids fragmentation.
        if let Some(size) = entry.size.filter(|s| *s > 1 << 20) {
            file.set_len(size).at(&path)?;
        }
        self.open = Some(Open { path, temp, file: BufWriter::with_capacity(1 << 18, file), bytes: 0 });
        Ok(true)
    }

    fn complete(&mut self, entry: &Entry) -> Result<()> {
        let Some(open) = self.open.take() else { return Ok(()) };
        let shared = self.shared;
        let file = open.file.into_inner().map_err(|e| Error::File(open.path.clone(), e.into_error()))?;
        if entry.size.is_some_and(|s| s != open.bytes) {
            file.set_len(open.bytes).at(&open.path)?;
        }
        drop(file);
        if let Some(temp) = &open.temp {
            platform::replace_file(temp, &open.path).inspect_err(|_| {
                let _ = std::fs::remove_file(temp);
            }).at(&open.path)?;
        }
        if let Some(mark) = &shared.web_mark {
            platform::write_web_mark(&open.path, mark);
        }
        if let Err(e) = restore(&open.path, entry, shared.options) {
            shared.host.event(Event::Warning(format!("Can't restore attributes of {}: {e}", open.path.display())));
        }
        shared.state.lock().unwrap().report.bytes += open.bytes;
        Ok(())
    }

    fn discard(&mut self, keep: bool) {
        let Some(open) = self.open.take() else { return };
        let bytes = open.bytes;
        let written = open.temp.unwrap_or(open.path.clone());
        if let Ok(file) = open.file.into_inner() {
            if keep {
                let _ = file.set_len(bytes);
            }
        }
        if keep {
            if written != open.path {
                let _ = platform::replace_file(&written, &open.path);
            }
        } else {
            let _ = std::fs::remove_file(written);
        }
    }
}

impl Drop for FileSink<'_> {
    /// Cancelled in the middle of a file.
    fn drop(&mut self) {
        self.discard(false);
    }
}

impl Sink for FileSink<'_> {
    fn begin(&mut self, index: usize, entry: &Entry) -> Result<bool> {
        self.error = None;
        match self.start(index, entry) {
            Ok(wanted) => Ok(wanted),
            Err(Error::Cancelled) => Err(Error::Cancelled),
            // Only this file is affected, such as by a name that is too long.
            Err(e) => {
                self.error = Some(e);
                self.ignore = false;
                Ok(false)
            }
        }
    }

    fn write(&mut self, data: &[u8]) -> Result<()> {
        if let Some((_, target)) = &mut self.target {
            if target.len() + data.len() <= 32768 {
                target.extend_from_slice(data);
            }
        } else if let Some(open) = &mut self.open {
            // A full disk won't get better with the next file, so stop.
            open.file.write_all(data).at(&open.path)?;
            open.bytes += data.len() as u64;
        }
        Ok(())
    }

    fn end(&mut self, index: usize, entry: &Entry, outcome: Result<()>) -> Result<()> {
        let shared = self.shared;
        if let Err(e) = outcome {
            if matches!(e, Error::Cancelled) {
                return Err(e);
            }
            let mut state = shared.state.lock().unwrap();
            if e.is_password() {
                self.discard(false);
                self.target = None;
                state.placed.remove(&index);
                state.password_failures.push(index);
                // Free the name for the next attempt.
                if let Some(path) = shared.target(entry) {
                    let lower = PathBuf::from(path.to_string_lossy().to_lowercase());
                    state.taken.remove(&lower);
                    state.taken.remove(&path);
                }
                return Ok(());
            }
            self.discard(shared.options.keep_broken);
            self.target = None;
            shared.failed(&mut state, &entry.path, e);
            return Ok(());
        }
        let result = match self.error.take() {
            Some(e) => Err(e),
            None => self.complete(entry),
        };
        let mut state = shared.state.lock().unwrap();
        if let Err(e) = result {
            shared.failed(&mut state, &entry.path, e);
            return Ok(());
        }
        if let Some((path, target)) = self.target.take() {
            state.links.push((path, index, Link::Symbolic(names::decode(&target))));
        }
        if !self.ignore {
            state.report.files += 1;
            shared.control.file_done();
            shared.host.event(Event::File { verb: "Extracting", name: &entry.path, result: Ok(()) });
        }
        Ok(())
    }
}

/// Creates a folder, replacing nothing: a file in the way is an error.
fn make_folder(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).at(path)
}

fn restore(path: &Path, entry: &Entry, options: &ExtractOptions) -> std::io::Result<()> {
    let time = |t: Option<SystemTime>, on: bool| t.filter(|_| on);
    let mut attributes = entry.attributes.filter(|_| options.restore_attributes);
    if options.clear_archive {
        attributes = Some(attributes.unwrap_or(0) & !platform::ARCHIVE);
    }
    platform::set_metadata(
        path,
        time(entry.modified, options.restore_times),
        time(entry.created, options.restore_created),
        None,
        attributes,
        entry.mode.filter(|_| options.restore_attributes),
    )
}

/// Creates links once all files are in place.
fn finish_links(archive: &mut Archive, entries: &[Entry], shared: &Shared) -> Result<()> {
    let links = std::mem::take(&mut shared.state.lock().unwrap().links);
    if links.is_empty() {
        return Ok(());
    }
    let by_name: HashMap<&str, usize> =
        entries.iter().enumerate().filter(|(_, e)| e.link.is_none()).map(|(i, e)| (e.path.as_str(), i)).collect();
    for (path, index, link) in links {
        shared.control.check()?;
        let entry = &entries[index];
        let result = make_link(archive, &by_name, shared, &path, entry, &link);
        if let Err(e) = result {
            let mut state = shared.state.lock().unwrap();
            state.report.files = state.report.files.saturating_sub(1);
            shared.failed(&mut state, &entry.path, e);
        }
    }
    Ok(())
}

fn make_link(
    archive: &mut Archive,
    by_name: &HashMap<&str, usize>,
    shared: &Shared,
    path: &Path,
    entry: &Entry,
    link: &Link,
) -> Result<()> {
    make_folder(path.parent().unwrap_or(shared.dest))?;
    match link {
        Link::Symbolic(target) => {
            if !shared.options.unsafe_links && !stays_inside(&entry.path, target) {
                return Err(Error::unsupported(format!(
                    "Skipped a link that points outside the destination folder: {target}"
                )));
            }
            if path.symlink_metadata().is_ok() {
                std::fs::remove_file(path).at(path)?;
            }
            let is_dir = path.parent().is_some_and(|p| p.join(target).is_dir());
            platform::symlink(target, path, is_dir || entry.is_dir).map_err(|e| match e.raw_os_error() {
                Some(1314) if cfg!(windows) => Error::other(
                    "Creating symbolic links needs Developer Mode, or running as administrator",
                ),
                _ => Error::File(path.to_path_buf(), e),
            })
        }
        Link::Hard(target) | Link::Copy(target) => {
            let source = by_name.get(target.as_str()).copied();
            let placed = source.and_then(|i| shared.state.lock().unwrap().placed.get(&i).cloned());
            if path.symlink_metadata().is_ok() {
                platform::clear_read_only(path);
                std::fs::remove_file(path).at(path)?;
            }
            match (placed.filter(|p| p.is_file()), source) {
                (Some(file), _) => {
                    let hard = matches!(link, Link::Hard(_));
                    if !hard || std::fs::hard_link(&file, path).is_err() {
                        std::fs::copy(&file, path).at(path)?;
                        let _ = restore(path, entry, shared.options);
                    }
                    Ok(())
                }
                // The original wasn't selected, so unpack it here instead.
                (None, Some(index)) => {
                    let data = archive.read_to_vec(index, u32::MAX as u64, shared.control)?;
                    std::fs::write(path, data).at(path)?;
                    let _ = restore(path, entry, shared.options);
                    Ok(())
                }
                (None, None) => Err(Error::corrupt(format!("the original file is missing: {target}"))),
            }
        }
    }
}

/// Whether following `target` from the folder of `from` stays within the destination.
fn stays_inside(from: &str, target: &str) -> bool {
    let target = target.replace('\\', "/");
    if target.starts_with('/') || target.contains(':') {
        return false;
    }
    let mut depth = from.split('/').filter(|p| !p.is_empty() && *p != ".").count() as i64 - 1;
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => depth -= 1,
            _ => depth += 1,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

/// The folder "Extract here (smart)" should use: a new one, unless the archive already has a
/// single item at the top.
pub fn smart_destination(archive: &Archive, folder: &Path) -> PathBuf {
    let mut tops = archive.entries().iter().map(|e| e.path.split('/').next().unwrap_or(""));
    let first = tops.next();
    if first.is_none() || tops.all(|t| Some(t) == first) {
        return folder.to_path_buf();
    }
    folder.join(names::archive_stem(&archive.path))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_targets() {
        assert!(stays_inside("a/b", "c"));
        assert!(stays_inside("a/b", "../c"));
        assert!(!stays_inside("a/b", "../../c"));
        assert!(!stays_inside("a", "../c"));
        assert!(!stays_inside("a", "/etc/passwd"));
        assert!(!stays_inside("a", "C:\\x"));
        assert!(!stays_inside("a/b", "x/../../../y"));
    }
}
