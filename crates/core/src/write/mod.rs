//! Writing archives.
//!
//! Adding, updating, deleting and renaming are all the same thing here: a list of [`Item`]s saying
//! what the new archive holds, some of it kept from an existing one. Backends copy kept data
//! without recompressing it wherever the format allows.

mod sevenz;
mod stream;
mod tar;
mod zip;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::SystemTime;

use crate::control::{Control, Event, Host};
use crate::entry::{Entry, Link};
use crate::error::{Error, PathContext, Result};
use crate::format::Target;
use crate::read::{Archive, ArchiveReader, Sink};
use crate::sfx::SfxConfig;
use crate::source::{SplitFile, volume_path};

/// Compression method, where the format offers a choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Method {
    /// Deflate for ZIP, LZMA2 for 7z.
    #[default]
    Auto,
    Store,
    Deflate,
    Bzip2,
    Lzma,
    Lzma2,
    Zstd,
    Ppmd,
    Xz,
    Brotli,
    Lz4,
}

impl Method {
    pub fn parse(text: &str) -> Option<Method> {
        Some(match text.to_ascii_lowercase().as_str() {
            "auto" => Method::Auto,
            "store" | "copy" => Method::Store,
            "deflate" => Method::Deflate,
            "bzip2" | "bz2" => Method::Bzip2,
            "lzma" => Method::Lzma,
            "lzma2" => Method::Lzma2,
            "zstd" | "zst" => Method::Zstd,
            "ppmd" => Method::Ppmd,
            "xz" => Method::Xz,
            "brotli" | "br" => Method::Brotli,
            "lz4" => Method::Lz4,
            _ => return None,
        })
    }
    pub fn label(self) -> &'static str {
        match self {
            Method::Auto => "Automatic",
            Method::Store => "Store",
            Method::Deflate => "Deflate",
            Method::Bzip2 => "BZip2",
            Method::Lzma => "LZMA",
            Method::Lzma2 => "LZMA2",
            Method::Zstd => "Zstandard",
            Method::Ppmd => "PPMd",
            Method::Xz => "XZ",
            Method::Brotli => "Brotli",
            Method::Lz4 => "LZ4",
        }
    }
    pub fn choices(target: Target) -> &'static [Method] {
        match target {
            Target::Zip => {
                &[Method::Auto, Method::Deflate, Method::Zstd, Method::Bzip2, Method::Ppmd, Method::Xz]
            }
            Target::SevenZip => &[
                Method::Auto, Method::Lzma2, Method::Lzma, Method::Zstd, Method::Ppmd, Method::Bzip2,
                Method::Deflate, Method::Brotli, Method::Lz4,
            ],
            _ => &[Method::Auto],
        }
    }
}

#[derive(Clone, Debug)]
pub struct WriteOptions {
    pub target: Target,
    /// 0 (store) to 5 (best).
    pub level: u8,
    pub method: Method,
    pub dictionary: Option<u64>,
    pub solid: bool,
    pub password: Option<String>,
    pub encrypt_names: bool,
    /// Weak ZipCrypto instead of AES, for software that knows nothing better.
    pub legacy_zip_encryption: bool,
    pub volume: Option<u64>,
    /// 0 for one per processor.
    pub threads: usize,
    pub comment: Option<String>,
    /// Masks of files to store without compressing.
    pub store: Vec<String>,
    /// Keep the order files were given in instead of grouping similar ones.
    pub keep_order: bool,
    pub save_created: bool,
    pub save_accessed: bool,
    pub sfx: Option<Sfx>,
    /// Folder for the unfinished archive; next to the archive by default.
    pub work_dir: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct Sfx {
    pub module: PathBuf,
    pub config: SfxConfig,
}

impl Default for WriteOptions {
    fn default() -> Self {
        WriteOptions {
            target: Target::SevenZip,
            level: 3,
            method: Method::Auto,
            dictionary: None,
            solid: true,
            password: None,
            encrypt_names: false,
            legacy_zip_encryption: false,
            volume: None,
            threads: 0,
            comment: None,
            store: Vec::new(),
            keep_order: false,
            save_created: true,
            save_accessed: false,
            sfx: None,
            work_dir: None,
        }
    }
}

impl WriteOptions {
    pub fn threads(&self) -> usize {
        match self.threads {
            0 => std::thread::available_parallelism().map_or(1, |n| n.get()),
            n => n.min(256),
        }
    }

    /// Rejects combinations the format can't do, rather than ignoring them.
    pub fn validate(&self) -> Result<()> {
        let name = self.target.label();
        if self.password.as_deref() == Some("") {
            return Err(Error::other("The password is empty"));
        }
        if self.password.is_some() && !self.target.supports_encryption() {
            return Err(Error::unsupported(format!("{name} archives can't be encrypted. Use 7z or ZIP")));
        }
        if self.encrypt_names && !self.target.supports_header_encryption() {
            return Err(Error::unsupported(format!("{name} archives can't encrypt file names. Use 7z")));
        }
        if !Method::choices(self.target).contains(&self.method) && self.method != Method::Store {
            return Err(Error::unsupported(format!("{name} archives don't support {}", self.method.label())));
        }
        if self.volume.is_some_and(|v| v < 1024) {
            return Err(Error::other("Volumes must be at least 1 KB"));
        }
        if self.sfx.is_some() {
            if !matches!(self.target, Target::SevenZip | Target::Zip) {
                return Err(Error::unsupported("Self-extracting archives must be 7z or ZIP"));
            }
            if self.volume.is_some() {
                return Err(Error::unsupported("Self-extracting archives can't be split into volumes"));
            }
        }
        Ok(())
    }
}

/// A file or folder on disk to be added.
#[derive(Clone, Debug, Default)]
pub struct SourceFile {
    pub path: PathBuf,
    /// Name in the archive, `/`-separated.
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub attributes: Option<u32>,
    pub mode: Option<u32>,
    /// Stored as a symbolic link to this target.
    pub link: Option<String>,
    /// Contents given directly instead of a file, such as standard input.
    pub data: Option<Arc<Vec<u8>>>,
}

impl SourceFile {
    pub fn from_path(path: &Path, name: String) -> Result<SourceFile> {
        let meta = std::fs::metadata(path).at(path)?;
        // Reading a pipe would wait for ever, and a device has no end.
        if !meta.is_file() && !meta.is_dir() {
            return Err(Error::File(path.into(), io::Error::other("This is no file or folder, so it is left out")));
        }
        let (attributes, mode) = crate::platform::attributes(&meta);
        Ok(SourceFile {
            path: path.to_path_buf(),
            name,
            is_dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            modified: meta.modified().ok(),
            created: meta.created().ok(),
            accessed: meta.accessed().ok(),
            attributes,
            mode,
            link: None,
            data: None,
        })
    }

    pub(crate) fn open(&self) -> Result<Box<dyn Read + Send>> {
        if let Some(target) = &self.link {
            return Ok(Box::new(io::Cursor::new(target.clone().into_bytes())));
        }
        if let Some(data) = &self.data {
            return Ok(Box::new(io::Cursor::new(SharedBytes(data.clone()))));
        }
        Ok(Box::new(File::open(&self.path).at(&self.path)?))
    }
}

struct SharedBytes(Arc<Vec<u8>>);
impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

#[derive(Clone, Debug)]
pub enum Item {
    /// An entry of the existing archive, under this name.
    Keep(usize, String),
    Add(SourceFile),
}

impl Item {
    pub fn name(&self) -> &str {
        match self {
            Item::Keep(_, name) => name,
            Item::Add(file) => &file.name,
        }
    }
}

/// What the backends work with.
pub(crate) struct Job<'a> {
    pub options: &'a WriteOptions,
    pub existing: Option<&'a mut Archive>,
    pub host: &'a dyn Host,
    pub control: &'a Control,
    /// Files that couldn't be read, and so aren't in the archive.
    pub failed: Vec<PathBuf>,
}

impl Job<'_> {
    pub fn added(&self, name: &str) {
        self.control.file_done();
        self.host.event(Event::File { verb: "Adding", name, result: Ok(()) });
    }
    pub fn fail(&mut self, file: &SourceFile, error: &Error) {
        self.control.file_done();
        self.host.event(Event::File { verb: "Adding", name: &file.name, result: Err(error) });
        self.failed.push(file.path.clone());
    }
}

pub struct Written {
    /// The archive, or its volumes.
    pub paths: Vec<PathBuf>,
    pub size: u64,
    /// Files that couldn't be read.
    pub failed: Vec<PathBuf>,
}

/// Writes `items` to `dest`. The old archive, if any, is only replaced once the new one is complete.
pub fn write(
    dest: &Path,
    items: Vec<Item>,
    mut existing: Option<Archive>,
    options: &WriteOptions,
    host: &dyn Host,
    control: &Control,
) -> Result<Written> {
    options.validate()?;
    // An archive reached through a link is changed where it really is, and keeps its rights.
    #[cfg(unix)]
    let real = match dest.symlink_metadata() {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(dest).unwrap_or(dest.into()),
        _ => dest.to_path_buf(),
    };
    #[cfg(unix)]
    let dest = real.as_path();
    #[cfg(unix)]
    let rights = std::fs::metadata(dest).ok().map(|m| m.permissions());
    if options.target.is_single_file() {
        let files = items.iter().filter(|i| !matches!(i, Item::Add(f) if f.is_dir)).count();
        if files != 1 || items.len() != 1 {
            let name = options.target.label();
            return Err(Error::unsupported(format!(
                "{name} holds a single file. To pack several, use TAR.{name}, 7z or ZIP"
            )));
        }
    }
    let bytes = items.iter().map(|i| match i {
        Item::Add(f) => f.size,
        Item::Keep(..) => 0,
    });
    let count = items.iter().filter(|i| matches!(i, Item::Add(_))).count();
    control.begin(count as u64, bytes.sum());

    let folder = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder).at(folder)?;
    let work = options.work_dir.as_deref().unwrap_or(folder);
    let name = dest.file_name().ok_or_else(|| Error::other("The archive needs a name"))?;
    let temp = work.join(format!("{}.{:08x}.tmp", name.to_string_lossy(), rand::random::<u32>()));

    let out = SplitFile::create(&temp, options.volume)?;
    let mut cleanup = Cleanup { base: temp.clone(), split: options.volume.is_some(), armed: true };
    let mut out = BufWriter::with_capacity(1 << 20, out);
    let prefix = match &options.sfx {
        Some(sfx) => {
            let mut module = File::open(&sfx.module).at(&sfx.module)?;
            io::copy(&mut module, &mut out)?
        }
        None => 0,
    };
    let mut job = Job { options, existing: existing.as_mut(), host, control, failed: Vec::new() };
    {
        let mut inner = Offset { inner: &mut out, start: prefix };
        match options.target {
            Target::Zip => zip::write(&mut inner, items, &mut job)?,
            Target::SevenZip => sevenz::write(&mut inner, items, &mut job)?,
            t if t.is_tar() => tar::write(&mut inner, items, &mut job)?,
            _ => stream::write(&mut inner, items, &mut job)?,
        }
    }
    control.check()?;
    let failed = job.failed;
    out.seek(SeekFrom::End(0))?;
    if let Some(sfx) = &options.sfx {
        let end = out.stream_position()?;
        crate::sfx::write_footer(&mut out, prefix, end - prefix, &sfx.config)?;
    }
    out.flush()?;
    let mut split = out.into_inner().map_err(|e| Error::Io(e.into_error()))?;
    split.sync()?;
    let size = split.len();
    let temps = split.paths();
    drop(split);
    // Windows won't replace a file that is still open.
    drop(existing);

    // One volume needs no number.
    let mut paths = Vec::new();
    for (index, from) in temps.iter().enumerate() {
        let to = if options.volume.is_some() && temps.len() > 1 { volume_path(dest, index) } else { dest.to_path_buf() };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let usual = || std::fs::Permissions::from_mode(0o666 & !crate::platform::umask());
            let _ = std::fs::set_permissions(from, rights.clone().unwrap_or_else(usual));
        }
        if options.work_dir.is_some() {
            move_file(from, &to)?;
        } else {
            crate::platform::replace_file(from, &to).at(&to)?;
        }
        paths.push(to);
    }
    if temps.len() > 1 {
        // Volumes left from a longer set would look like part of this one.
        for index in temps.len().. {
            if std::fs::remove_file(volume_path(dest, index)).is_err() {
                break;
            }
        }
    }
    cleanup.armed = false;
    Ok(Written { paths, size, failed })
}

/// Moves a file, copying it if it is on another drive.
fn move_file(from: &Path, to: &Path) -> Result<()> {
    if crate::platform::replace_file(from, to).is_ok() {
        return Ok(());
    }
    let near = crate::platform::temp_beside(to);
    let copied = crate::platform::create_new(&near).and_then(|mut out| {
        // The copy gets the rights before it gets the data.
        out.set_permissions(std::fs::metadata(from)?.permissions())?;
        io::copy(&mut File::open(from)?, &mut out)
    });
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&near);
        return Err(Error::File(near, e));
    }
    crate::platform::replace_file(&near, to).at(to)?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

/// Deletes the unfinished archive when writing fails.
struct Cleanup {
    base: PathBuf,
    split: bool,
    armed: bool,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.split {
            for index in 0.. {
                if std::fs::remove_file(volume_path(&self.base, index)).is_err() {
                    break;
                }
            }
        } else {
            let _ = std::fs::remove_file(&self.base);
        }
    }
}

/// Hides the self-extracting module in front of the archive.
pub(crate) struct Offset<'a> {
    inner: &'a mut BufWriter<SplitFile>,
    start: u64,
}
impl Write for Offset<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.inner.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
impl Seek for Offset<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let to = match to {
            SeekFrom::Start(p) => SeekFrom::Start(p + self.start),
            other => other,
        };
        self.inner.seek(to)?.checked_sub(self.start).ok_or_else(|| io::Error::other("seek before the start"))
    }
}

/// Counts progress and stops when cancelled.
pub(crate) struct Tracked<'a, R> {
    pub inner: R,
    pub control: &'a Control,
}
impl<R: Read> Read for Tracked<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(out)?;
        self.control.advance(n as u64)?;
        Ok(n)
    }
}

/// Runs `work` for `0..count` on several threads and hands the results to `consume` in order.
/// `weight` is the memory a result takes; at most `budget` of it is in flight at once.
pub(crate) fn ordered<T: Send>(
    count: usize,
    threads: usize,
    budget: u64,
    weight: &(dyn Fn(usize) -> u64 + Sync),
    work: &(dyn Fn(usize) -> T + Sync),
    mut consume: impl FnMut(usize, T) -> Result<()>,
) -> Result<()> {
    struct State<T> {
        next: usize,
        in_flight: u64,
        results: HashMap<usize, T>,
    }
    let threads = threads.min(count).max(1);
    let state = Mutex::new(State { next: 0, in_flight: 0, results: HashMap::new() });
    let changed = Condvar::new();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                // If `work` panics, wake the consumer instead of leaving it waiting forever.
                struct Alarm<'a>(&'a AtomicBool, &'a Condvar);
                impl Drop for Alarm<'_> {
                    fn drop(&mut self) {
                        if std::thread::panicking() {
                            self.0.store(true, Relaxed);
                            self.1.notify_all();
                        }
                    }
                }
                let _alarm = Alarm(&stop, &changed);
                loop {
                    let mut s = state.lock().unwrap();
                    let index = loop {
                        if stop.load(Relaxed) || s.next >= count {
                            return;
                        }
                        let w = weight(s.next);
                        if s.in_flight == 0 || s.in_flight + w <= budget {
                            s.in_flight += w;
                            s.next += 1;
                            break s.next - 1;
                        }
                        s = changed.wait(s).unwrap();
                    };
                    drop(s);
                    let result = work(index);
                    state.lock().unwrap().results.insert(index, result);
                    changed.notify_all();
                }
            });
        }
        let mut consume_all = || {
            for index in 0..count {
                let mut s = state.lock().unwrap();
                let result = loop {
                    if let Some(r) = s.results.remove(&index) {
                        break r;
                    }
                    if stop.load(Relaxed) {
                        return Err(Error::other("Internal error while compressing"));
                    }
                    s = changed.wait(s).unwrap();
                };
                drop(s);
                let consumed = consume(index, result);
                state.lock().unwrap().in_flight -= weight(index);
                changed.notify_all();
                consumed?;
            }
            Ok(())
        };
        let result = consume_all();
        stop.store(true, Relaxed);
        changed.notify_all();
        result
    })
}

/// Turns an archive reader, which pushes data, into readers one can pull from.
pub(crate) fn pull<T>(
    reader: &mut dyn ArchiveReader,
    wanted: &HashSet<usize>,
    control: &Control,
    body: impl FnOnce(&Pulled) -> Result<T>,
) -> Result<T> {
    std::thread::scope(|scope| {
        let (tx, rx) = sync_channel(32);
        let worker = scope.spawn(move || {
            let mut sink = Push(tx.clone());
            if let Err(e) = reader.read(wanted, &mut sink, control) {
                let _ = tx.send(Piece::Failed(e));
            }
        });
        let pulled = Pulled(Arc::new(Mutex::new(PulledState { rx: Some(rx), current: None })));
        let result = body(&pulled);
        // Makes the worker's next send fail if it is still going.
        pulled.0.lock().unwrap().rx = None;
        let _ = worker.join();
        result
    })
}

enum Piece {
    Begin(usize),
    Data(Vec<u8>),
    End(Result<()>),
    Failed(Error),
}

struct Push(SyncSender<Piece>);
impl Push {
    fn send(&self, piece: Piece) -> Result<()> {
        self.0.send(piece).map_err(|_| Error::Cancelled)
    }
}
impl Sink for Push {
    fn begin(&mut self, index: usize, _: &Entry) -> Result<bool> {
        self.send(Piece::Begin(index))?;
        Ok(true)
    }
    fn write(&mut self, data: &[u8]) -> Result<()> {
        self.send(Piece::Data(data.to_vec()))
    }
    fn end(&mut self, _: usize, _: &Entry, outcome: Result<()>) -> Result<()> {
        self.send(Piece::End(outcome))
    }
}

#[derive(Clone)]
pub(crate) struct Pulled(Arc<Mutex<PulledState>>);
struct PulledState {
    rx: Option<Receiver<Piece>>,
    current: Option<usize>,
}

impl Pulled {
    fn next_piece(&self) -> Result<Option<Piece>> {
        let state = self.0.lock().unwrap();
        match state.rx.as_ref().and_then(|rx| rx.recv().ok()) {
            Some(Piece::Failed(e)) => Err(e),
            other => Ok(other),
        }
    }
    /// Moves to the next entry and returns its index.
    pub fn next(&self) -> Result<Option<usize>> {
        while let Some(piece) = self.next_piece()? {
            if let Piece::Begin(index) = piece {
                self.0.lock().unwrap().current = Some(index);
                return Ok(Some(index));
            }
        }
        Ok(None)
    }
    /// Reads entry `index`, which must come after everything read so far.
    pub fn entry(&self, index: usize) -> PulledEntry {
        PulledEntry { from: self.clone(), index, data: Vec::new(), pos: 0, done: false }
    }
}

pub(crate) struct PulledEntry {
    from: Pulled,
    index: usize,
    data: Vec<u8>,
    pos: usize,
    done: bool,
}
impl Read for PulledEntry {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let current = self.from.0.lock().unwrap().current;
        if current != Some(self.index) && !self.done {
            while self.from.next()?.ok_or_else(|| Error::corrupt("a file is missing from the old archive"))? != self.index {}
        }
        while self.pos == self.data.len() {
            if self.done {
                return Ok(0);
            }
            match self.from.next_piece()? {
                Some(Piece::Data(d)) => (self.data, self.pos) = (d, 0),
                Some(Piece::End(outcome)) => {
                    self.done = true;
                    outcome?;
                }
                _ => return Err(Error::corrupt("the old archive ended early").into()),
            }
        }
        let n = out.len().min(self.data.len() - self.pos);
        out[..n].copy_from_slice(&self.data[self.pos..][..n]);
        self.pos += n;
        Ok(n)
    }
}

/// Describes a kept entry as if it were a file, for formats that write it anew.
pub(crate) fn describe(entry: &Entry, name: &str) -> SourceFile {
    SourceFile {
        name: name.to_string(),
        is_dir: entry.is_dir,
        size: entry.size.unwrap_or(0),
        modified: entry.modified,
        created: entry.created,
        accessed: entry.accessed,
        attributes: entry.attributes,
        mode: entry.mode,
        link: match &entry.link {
            Some(Link::Symbolic(target)) if !target.is_empty() => Some(target.clone()),
            _ => None,
        },
        ..Default::default()
    }
}

/// Whether compressing this file would be a waste of time, judged by samples of it.
pub(crate) fn is_incompressible(file: &SourceFile, options: &WriteOptions) -> bool {
    if options.store.iter().any(|m| crate::mask::selects(m, &file.name, true)) {
        return true;
    }
    if file.data.is_some() || file.link.is_some() || file.size < 64 << 10 || options.level >= 5 {
        return false;
    }
    let sample = || -> io::Result<bool> {
        let mut f = File::open(&file.path)?;
        let mut data = vec![0u8; 32 << 10];
        // The start is often a compressible header, so skip it.
        for part in [1, 2, 3] {
            f.seek(SeekFrom::Start(file.size / 4 * part))?;
            let n = f.read(&mut data)?;
            let packed = zstd::bulk::compress(&data[..n], 1)?;
            if packed.len() * 100 < n * 98 {
                return Ok(false);
            }
        }
        Ok(true)
    };
    sample().unwrap_or(false)
}
