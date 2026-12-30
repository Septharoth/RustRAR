//! Reading and writing archives that may be split over several files or sit inside another one.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::{PathContext, Result};

#[derive(Clone, Debug)]
enum Part {
    File(PathBuf, u64),
    Memory(Arc<Vec<u8>>),
}

impl Part {
    fn len(&self) -> u64 {
        match self {
            Part::File(_, len) => *len,
            Part::Memory(data) => data.len() as u64,
        }
    }
}

/// Where an archive's bytes are. Cheap to clone; each [`Source::reader`] has its own position.
#[derive(Clone, Debug)]
pub struct Source {
    parts: Arc<Vec<Part>>,
    start: u64,
    len: u64,
}

impl Source {
    pub fn file(path: &Path) -> Result<Source> {
        Self::files(&[path.to_path_buf()])
    }

    pub fn files(paths: &[PathBuf]) -> Result<Source> {
        let mut parts = Vec::with_capacity(paths.len());
        for path in paths {
            let meta = std::fs::metadata(path).at(path)?;
            if meta.is_dir() {
                return Err(crate::Error::File(path.clone(), io::Error::other("This is a folder")));
            }
            parts.push(Part::File(path.clone(), meta.len()));
        }
        Ok(Self::from_parts(parts))
    }

    pub fn memory(data: Vec<u8>) -> Source {
        Self::from_parts(vec![Part::Memory(Arc::new(data))])
    }

    fn from_parts(parts: Vec<Part>) -> Source {
        let len = parts.iter().map(Part::len).sum();
        Source { parts: Arc::new(parts), start: 0, len }
    }

    /// This source up to `end`, followed by `tail`.
    pub fn with_tail(&self, end: u64, tail: Vec<u8>) -> Source {
        assert!(self.start == 0 && end <= self.len);
        let mut left = end;
        let mut parts = Vec::new();
        for part in self.parts.iter() {
            if left == 0 {
                break;
            }
            let take = part.len().min(left);
            parts.push(match part {
                Part::File(path, _) => Part::File(path.clone(), take),
                Part::Memory(data) => Part::Memory(Arc::new(data[..take as usize].to_vec())),
            });
            left -= take;
        }
        parts.push(Part::Memory(Arc::new(tail)));
        Self::from_parts(parts)
    }

    pub fn window(&self, offset: u64, len: u64) -> Source {
        let offset = offset.min(self.len);
        Source { parts: self.parts.clone(), start: self.start + offset, len: len.min(self.len - offset) }
    }

    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// Offset of the archive in the file it is embedded in.
    pub fn start(&self) -> u64 {
        self.start
    }
    pub fn volumes(&self) -> usize {
        self.parts.iter().filter(|p| matches!(p, Part::File(..))).count()
    }

    pub fn reader(&self) -> SourceReader {
        SourceReader { source: self.clone(), open: None, pos: 0, buf: Vec::new(), buf_start: 0 }
    }

    pub fn read_at(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut reader = self.reader();
        reader.seek(SeekFrom::Start(offset))?;
        let mut data = Vec::new();
        reader.take(len as u64).read_to_end(&mut data)?;
        Ok(data)
    }
}

/// Buffered, seekable, and cloneable: a clone opens the file again when first read.
pub struct SourceReader {
    source: Source,
    open: Option<(usize, File)>,
    pos: u64,
    buf: Vec<u8>,
    buf_start: u64,
}

const BUFFER: usize = 64 * 1024;

impl SourceReader {
    /// Reads at `pos` without touching the buffer. Returns at most to the end of one part.
    fn read_direct(&mut self, pos: u64, out: &mut [u8]) -> io::Result<usize> {
        let left = self.source.len.saturating_sub(pos);
        let want = out.len().min(left.min(usize::MAX as u64) as usize);
        if want == 0 {
            return Ok(0);
        }
        let mut offset = self.source.start + pos;
        for (index, part) in self.source.parts.iter().enumerate() {
            if offset >= part.len() {
                offset -= part.len();
                continue;
            }
            let want = want.min((part.len() - offset).min(usize::MAX as u64) as usize);
            return match part {
                Part::Memory(data) => {
                    out[..want].copy_from_slice(&data[offset as usize..][..want]);
                    Ok(want)
                }
                Part::File(path, _) => {
                    if self.open.as_ref().is_none_or(|(i, _)| *i != index) {
                        self.open = Some((index, File::open(path)?));
                    }
                    let file = &mut self.open.as_mut().unwrap().1;
                    file.seek(SeekFrom::Start(offset))?;
                    file.read(&mut out[..want])
                }
            };
        }
        Ok(0)
    }
}

impl Clone for SourceReader {
    fn clone(&self) -> Self {
        SourceReader { pos: self.pos, ..self.source.reader() }
    }
}

impl Read for SourceReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let buffered = self.buf_start..self.buf_start + self.buf.len() as u64;
        if !buffered.contains(&self.pos) {
            if out.len() >= BUFFER {
                let n = self.read_direct(self.pos, out)?;
                self.pos += n as u64;
                return Ok(n);
            }
            let mut buf = std::mem::take(&mut self.buf);
            buf.resize(BUFFER, 0);
            let n = self.read_direct(self.pos, &mut buf)?;
            buf.truncate(n);
            self.buf = buf;
            self.buf_start = self.pos;
        }
        let data = &self.buf[(self.pos - self.buf_start) as usize..];
        let n = data.len().min(out.len());
        out[..n].copy_from_slice(&data[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for SourceReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self.source.len.checked_add_signed(d),
        };
        self.pos = pos.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        Ok(self.pos)
    }
}

/// Name of volume `index` (from 0) of `name.7z`: `name.7z.001`.
pub fn volume_path(base: &Path, index: usize) -> PathBuf {
    let mut name = base.as_os_str().to_owned();
    name.push(format!(".{:03}", index + 1));
    PathBuf::from(name)
}

/// Finds the whole `.001`, `.002`… set that `path` belongs to.
pub fn numbered_set(path: &Path) -> Option<Vec<PathBuf>> {
    let ext = path.extension()?.to_str()?;
    if ext.len() < 3 || !ext.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let base = path.with_extension("");
    let width = ext.len();
    let name = |n: usize| {
        let mut s = base.as_os_str().to_owned();
        s.push(format!(".{n:0width$}"));
        PathBuf::from(s)
    };
    let first = if name(1).exists() { 1 } else { return None };
    Some((first..).map(name).take_while(|p| p.exists()).collect())
}

/// Finds `name.z01`, `name.z02`… that go with `name.zip`.
pub fn spanned_zip_set(path: &Path) -> Option<Vec<PathBuf>> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let is_part = ext.len() >= 3 && ext.starts_with('z') && ext[1..].bytes().all(|b| b.is_ascii_digit());
    if ext != "zip" && ext != "zipx" && !is_part {
        return None;
    }
    let mut set: Vec<PathBuf> =
        (1..).map(|n| path.with_extension(format!("z{n:02}"))).take_while(|p| p.exists()).collect();
    if set.is_empty() {
        return None;
    }
    let last = if is_part { path.with_extension("zip") } else { path.to_path_buf() };
    if !last.exists() {
        return None;
    }
    set.push(last);
    Some(set)
}

/// Output that is a single file, or a set of volumes of `volume` bytes, and can seek either way.
pub struct SplitFile {
    base: PathBuf,
    volume: Option<u64>,
    files: Vec<(PathBuf, File)>,
    pos: u64,
    len: u64,
}

impl SplitFile {
    pub fn create(base: &Path, volume: Option<u64>) -> Result<SplitFile> {
        let mut out = SplitFile { base: base.to_path_buf(), volume, files: Vec::new(), pos: 0, len: 0 };
        out.add_file().at(base)?;
        Ok(out)
    }

    fn add_file(&mut self) -> io::Result<()> {
        let path = match self.volume {
            Some(_) => volume_path(&self.base, self.files.len()),
            None => self.base.clone(),
        };
        let mut open = OpenOptions::new();
        open.read(true).write(true).create(true).truncate(true);
        // Private while it is written; it gets its rights once it is complete.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let file = open.open(&path)?;
        self.files.push((path, file));
        Ok(())
    }

    fn locate(&self, pos: u64) -> (usize, u64, u64) {
        match self.volume {
            Some(size) => ((pos / size) as usize, pos % size, size - pos % size),
            None => (0, pos, u64::MAX),
        }
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.files.iter().map(|(p, _)| p.clone()).collect()
    }
    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Drops anything past the current position.
    pub fn truncate_here(&mut self) -> io::Result<()> {
        let (index, offset, _) = self.locate(self.pos);
        if index < self.files.len() {
            self.files[index].1.set_len(offset)?;
            for (path, file) in self.files.drain(index + 1..) {
                drop(file);
                std::fs::remove_file(path)?;
            }
        }
        self.len = self.pos;
        Ok(())
    }

    pub fn sync(&mut self) -> io::Result<()> {
        self.files.iter().try_for_each(|(_, f)| f.sync_all())
    }
}

impl Write for SplitFile {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let (index, offset, room) = self.locate(self.pos);
        while index >= self.files.len() {
            self.add_file()?;
        }
        let n = data.len().min(room.min(usize::MAX as u64) as usize);
        let file = &mut self.files[index].1;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(&data[..n])?;
        self.pos += n as u64;
        self.len = self.len.max(self.pos);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for SplitFile {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let (index, offset, room) = self.locate(self.pos);
        let left = self.len.saturating_sub(self.pos).min(room).min(out.len() as u64) as usize;
        if left == 0 {
            return Ok(0);
        }
        let file = &mut self.files[index].1;
        file.seek(SeekFrom::Start(offset))?;
        let n = file.read(&mut out[..left])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for SplitFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
        };
        self.pos = pos.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_file_round_trips_across_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("a.7z");
        let data: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        let mut out = SplitFile::create(&base, Some(300)).unwrap();
        out.seek(SeekFrom::Start(10)).unwrap();
        out.write_all(&data[10..]).unwrap();
        out.seek(SeekFrom::Start(0)).unwrap();
        out.write_all(&data[..10]).unwrap();
        assert_eq!(out.paths().len(), 4);
        drop(out);
        let set = numbered_set(&dir.path().join("a.7z.003")).unwrap();
        assert_eq!(set.len(), 4);
        let mut back = Vec::new();
        Source::files(&set).unwrap().reader().read_to_end(&mut back).unwrap();
        assert_eq!(back, data);
    }

    #[test]
    fn source_window_and_tail() {
        let source = Source::memory((0..100).collect());
        let mut out = Vec::new();
        source.window(10, 5).reader().read_to_end(&mut out).unwrap();
        assert_eq!(out, [10, 11, 12, 13, 14]);
        out.clear();
        source.with_tail(3, vec![9, 9]).reader().read_to_end(&mut out).unwrap();
        assert_eq!(out, [0, 1, 2, 9, 9]);
    }
}
