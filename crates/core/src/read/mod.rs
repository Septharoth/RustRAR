//! Opening archives of any supported format.

pub mod arj;
mod cab;
mod iso;
mod lzh;
mod rar;
mod sevenz;
mod small;
mod stream;
mod tar;
pub mod uue;
pub mod zip;

pub use sevenz::SevenReader;
pub use stream::decoder;
pub use zip::ZipReader;

use std::any::Any;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::control::{Control, Host, PasswordQuery};
use crate::entry::{ArchiveInfo, Entry};
use crate::error::{Error, Result};
use crate::format::{Codec, Format};
use crate::source::{self, Source};

/// Receives unpacked files.
pub trait Sink {
    /// Called before a file's data. Return `false` to skip the data.
    fn begin(&mut self, index: usize, entry: &Entry) -> Result<bool>;
    fn write(&mut self, data: &[u8]) -> Result<()>;
    /// Called once for each selected entry. An `outcome` error concerns only this entry;
    /// returning an error from any method stops the operation.
    fn end(&mut self, index: usize, entry: &Entry, outcome: Result<()>) -> Result<()>;
}

pub trait ArchiveReader: Send {
    fn info(&self) -> &ArchiveInfo;
    fn entries(&self) -> &[Entry];
    /// Unpacks the entries whose indices are in `wanted`, in archive order.
    fn read(&mut self, wanted: &HashSet<usize>, sink: &mut dyn Sink, control: &Control) -> Result<()>;
    /// A second reader for another thread, if entry groups can be decoded independently.
    fn fork(&self) -> Option<Box<dyn ArchiveReader>> {
        None
    }
    fn set_password(&mut self, _password: Option<&str>) {}
    /// Access to the concrete reader, for updates that copy compressed data.
    fn as_any(&mut self) -> Option<&mut dyn Any> {
        None
    }
}

/// An open archive.
pub struct Archive {
    /// As given; for volumes, the first one.
    pub path: PathBuf,
    pub reader: Box<dyn ArchiveReader>,
    pub password: Option<String>,
}

impl Archive {
    pub fn info(&self) -> &ArchiveInfo {
        self.reader.info()
    }
    pub fn entries(&self) -> &[Entry] {
        self.reader.entries()
    }
    pub fn needs_password(&self) -> bool {
        self.password.is_none() && self.entries().iter().any(|e| e.encrypted)
    }
    pub fn set_password(&mut self, password: Option<String>) {
        self.reader.set_password(password.as_deref());
        self.password = password;
    }

    /// Unpacks one file to memory, up to `limit` bytes.
    pub fn read_to_vec(&mut self, index: usize, limit: u64, control: &Control) -> Result<Vec<u8>> {
        struct Collect(Vec<u8>, u64, Option<Error>);
        impl Sink for Collect {
            fn begin(&mut self, _: usize, _: &Entry) -> Result<bool> {
                Ok(true)
            }
            fn write(&mut self, data: &[u8]) -> Result<()> {
                if self.0.len() as u64 + data.len() as u64 > self.1 {
                    return Err(Error::other("The file is too large to open here"));
                }
                self.0.extend_from_slice(data);
                Ok(())
            }
            fn end(&mut self, _: usize, _: &Entry, outcome: Result<()>) -> Result<()> {
                self.2 = outcome.err();
                Ok(())
            }
        }
        let mut sink = Collect(Vec::new(), limit, None);
        self.reader.read(&HashSet::from([index]), &mut sink, control)?;
        match sink.2 {
            Some(e) => Err(e),
            None => Ok(sink.0),
        }
    }
}

/// Opens an archive, asking `host` for a password if its names are encrypted.
pub fn open(path: &Path, password: Option<&str>, host: &dyn Host) -> Result<Archive> {
    ask_and_open(path, password, host, open_once)
}

/// Opens the archive inside a self-extracting file made by RustRAR. Knows only the formats that
/// can be in one, which keeps the others out of the self-extracting modules.
pub fn open_embedded(path: &Path, password: Option<&str>, host: &dyn Host) -> Result<Archive> {
    ask_and_open(path, password, host, |path, password| {
        let source = Source::file(path)?;
        let embedded = crate::sfx::find_own(&source)?.ok_or(Error::NotArchive)?;
        let window = source.window(embedded.offset, embedded.len);
        let mut reader: Box<dyn ArchiveReader> = match Format::detect(&window.read_at(0, 32)?) {
            Some(Format::SevenZip) => Box::new(SevenReader::open(window, password)?),
            Some(Format::Zip) => Box::new(ZipReader::open(window)?),
            _ => return Err(Error::NotArchive),
        };
        reader.set_password(password);
        Ok(Archive { path: path.to_path_buf(), reader, password: password.map(str::to_string) })
    })
}

fn ask_and_open(
    path: &Path,
    password: Option<&str>,
    host: &dyn Host,
    open: impl Fn(&Path, Option<&str>) -> Result<Archive>,
) -> Result<Archive> {
    let mut password = password.map(str::to_string);
    let mut asked = false;
    loop {
        match open(path, password.as_deref()) {
            Err(e) if e.is_password() => {
                let retry = asked || password.is_some();
                match host.ask_password(&PasswordQuery { archive: path, retry }) {
                    Some(p) if !p.is_empty() => password = Some(p),
                    _ => return Err(if retry { Error::BadPassword } else { Error::PasswordRequired }),
                }
                asked = true;
            }
            other => return other,
        }
    }
}

fn open_once(path: &Path, password: Option<&str>) -> Result<Archive> {
    let (first, reader) = open_reader(path, password)?;
    let mut reader = reader;
    reader.set_password(password);
    Ok(Archive { path: first, reader, password: password.map(str::to_string) })
}

fn open_reader(path: &Path, password: Option<&str>) -> Result<(PathBuf, Box<dyn ArchiveReader>)> {
    if let Some(set) = source::numbered_set(path) {
        let source = Source::files(&set)?;
        return Ok((set[0].clone(), open_source(&source, path, password)?));
    }
    if let Some(set) = source::spanned_zip_set(path) {
        let reader = ZipReader::open_spanned(&set)?;
        return Ok((path.to_path_buf(), Box::new(reader)));
    }
    let source = Source::file(path)?;
    let reader = open_source(&source, path, password)?;
    let first = match reader.info() {
        i if i.format == Format::Rar && i.volumes > 1 => volumes(path).swap_remove(0),
        _ => path.to_path_buf(),
    };
    Ok((first, reader))
}

/// The files that make up an archive, by their names: all its volumes, or just itself.
pub fn volumes(path: &Path) -> Vec<PathBuf> {
    if let Some(set) = source::numbered_set(path).or_else(|| source::spanned_zip_set(path)) {
        return set;
    }
    let set = rars::volume_name::find_set(path);
    if set.is_empty() { vec![path.to_path_buf()] } else { set }
}

fn open_source(source: &Source, path: &Path, password: Option<&str>) -> Result<Box<dyn ArchiveReader>> {
    let head = source.read_at(0, 0x8800)?;
    if let Some(format) = Format::detect(&head) {
        return open_format(format, source, path, password);
    }
    if let Some(embedded) = crate::sfx::find(source)? {
        let window = source.window(embedded.offset, embedded.len);
        let head = window.read_at(0, 0x8800)?;
        let format = Format::detect(&head).ok_or(Error::NotArchive)?;
        return open_format(format, &window, path, password);
    }
    if let Some(format) = Format::from_extension(path) {
        return open_format(format, source, path, password);
    }
    Err(Error::NotArchive)
}

fn open_format(
    format: Format,
    source: &Source,
    path: &Path,
    password: Option<&str>,
) -> Result<Box<dyn ArchiveReader>> {
    Ok(match format {
        Format::Rar => Box::new(rar::RarReader::open(path, source, password)?),
        Format::Zip => Box::new(ZipReader::open(source.clone())?),
        Format::SevenZip => Box::new(SevenReader::open(source.clone(), password)?),
        Format::Tar => Box::new(tar::TarReader::open(source.clone(), None)?),
        Format::Stream(codec) => open_stream(codec, source, path)?,
        Format::Cab => Box::new(cab::CabReader::open(source.clone())?),
        Format::Lzh => Box::new(lzh::LzhReader::open(source.clone())?),
        Format::Arj => Box::new(arj::ArjReader::open(source.clone())?),
        Format::Iso => Box::new(iso::IsoReader::open(source.clone())?),
        Format::Ar => Box::new(small::open_ar(source.clone())?),
        Format::Cpio => Box::new(small::open_cpio(source.clone())?),
        Format::Uue => Box::new(uue::open(source.clone())?),
    })
}

/// A compressed TAR opens as the TAR; anything else as one file.
fn open_stream(codec: Codec, source: &Source, path: &Path) -> Result<Box<dyn ArchiveReader>> {
    let mut head = Vec::new();
    // Errors here are reported when the data is actually read.
    let _ = decoder(codec, source.reader()).and_then(|r| Ok(r.take(1024).read_to_end(&mut head)?));
    if crate::format::is_tar(&head) {
        return Ok(Box::new(tar::TarReader::open(source.clone(), Some(codec))?));
    }
    Ok(Box::new(stream::StreamReader::open(codec, source.clone(), path)?))
}

/// Copies one entry into the sink, keeping apart errors of the entry and errors that end everything.
pub(crate) fn pump(data: &mut dyn Read, sink: &mut dyn Sink, control: &Control) -> Result<Result<()>> {
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        control.check()?;
        match data.read(&mut buf) {
            Ok(0) => return Ok(Ok(())),
            Ok(n) => {
                sink.write(&buf[..n])?;
                control.advance(n as u64)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Ok(Err(read_error(e))),
        }
    }
}

/// Decoders report damage as plain I/O errors; tell it apart from a failing disk.
pub(crate) fn read_error(e: std::io::Error) -> Error {
    use std::io::ErrorKind::*;
    let e = match Error::from(e) {
        Error::Io(e) => e,
        other => return other,
    };
    let text = e.to_string();
    let lower = text.to_lowercase();
    if lower.contains("checksum") || lower.contains("crc") {
        return Error::Checksum;
    }
    match e.kind() {
        InvalidData | InvalidInput | UnexpectedEof | Other => Error::Corrupt(text),
        _ => Error::Io(e),
    }
}

/// Runs one entry through the sink.
pub(crate) fn feed(
    index: usize,
    entry: &Entry,
    sink: &mut dyn Sink,
    control: &Control,
    open: impl FnOnce() -> Result<Box<dyn Read>>,
) -> Result<()> {
    if !sink.begin(index, entry)? || entry.is_dir {
        return sink.end(index, entry, Ok(()));
    }
    let outcome = match open() {
        Ok(mut data) => pump(&mut *data, sink, control)?,
        Err(e) => Err(e),
    };
    sink.end(index, entry, outcome)
}

/// Verifies a CRC-32 at the end of the data, and that the size is as declared.
pub(crate) struct Verify<R> {
    inner: R,
    hasher: crc32fast::Hasher,
    expected: Option<u32>,
    left: Option<u64>,
}

impl<R: Read> Verify<R> {
    pub fn new(inner: R, crc: Option<u32>, size: Option<u64>) -> Self {
        Verify { inner, hasher: crc32fast::Hasher::new(), expected: crc, left: size }
    }
}

impl<R: Read> Read for Verify<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let limit = self.left.map_or(out.len(), |l| l.min(out.len() as u64) as usize);
        let n = if limit == 0 { 0 } else { self.inner.read(&mut out[..limit])? };
        if n == 0 {
            if self.left.is_some_and(|l| l > 0) {
                return Err(Error::corrupt("unexpected end of data").into());
            }
            if self.expected.is_some_and(|crc| crc != self.hasher.clone().finalize()) {
                return Err(Error::Checksum.into());
            }
            return Ok(0);
        }
        self.hasher.update(&out[..n]);
        if let Some(left) = &mut self.left {
            *left -= n as u64;
        }
        Ok(n)
    }
}
