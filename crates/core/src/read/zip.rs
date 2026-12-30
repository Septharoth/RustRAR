//! ZIP and everything built on it (JAR, APK, EPUB, CBZ, ZIPX).

use std::any::Any;
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use zip::ExtraField;
use zip::result::ZipError;
use zip::{CompressionMethod, ZipArchive};

use super::{ArchiveReader, Sink, pump};
use crate::control::Control;
use crate::entry::{ArchiveInfo, Entry, Link};
use crate::error::{Error, Result};
use crate::format::Format;
use crate::source::{Source, SourceReader};

pub struct ZipReader {
    pub(crate) zip: ZipArchive<SourceReader>,
    entries: Vec<Entry>,
    info: ArchiveInfo,
    password: Option<Vec<u8>>,
}

pub(crate) fn convert(e: ZipError) -> Error {
    match e {
        ZipError::Io(e) => super::read_error(e),
        ZipError::InvalidPassword => Error::BadPassword,
        ZipError::UnsupportedArchive(m) if m.to_lowercase().contains("password") => Error::PasswordRequired,
        ZipError::UnsupportedArchive(m) => Error::unsupported(m),
        ZipError::CompressionMethodNotSupported(m) => {
            Error::unsupported(format!("ZIP compression method {m} is not supported"))
        }
        ZipError::InvalidArchive(m) => Error::corrupt(m),
        other => Error::other(other.to_string()),
    }
}

pub(crate) fn method_name(method: CompressionMethod) -> &'static str {
    match method {
        CompressionMethod::Stored => "Store",
        CompressionMethod::Deflated => "Deflate",
        CompressionMethod::Deflate64 => "Deflate64",
        CompressionMethod::Bzip2 => "BZip2",
        CompressionMethod::Zstd => "Zstd",
        CompressionMethod::Lzma => "LZMA",
        CompressionMethod::Xz => "XZ",
        CompressionMethod::Ppmd => "PPMd",
        CompressionMethod::Shrink => "Shrink",
        CompressionMethod::Reduce(_) => "Reduce",
        CompressionMethod::Implode => "Implode",
        _ => "Unknown",
    }
}

impl ZipReader {
    pub fn open(source: Source) -> Result<Self> {
        let mut zip = ZipArchive::new(source.reader()).map_err(convert)?;
        let mut entries = Vec::with_capacity(zip.len());
        for index in 0..zip.len() {
            entries.push(entry(&mut zip, index)?);
        }
        let comment = crate::names::decode(zip.comment());
        let info = ArchiveInfo {
            format: Format::Zip,
            description: "ZIP".into(),
            comment: (!comment.is_empty()).then_some(comment),
            volumes: source.volumes(),
            file_size: source.start() + source.len(),
            sfx_size: source.start(),
            ..Default::default()
        };
        Ok(ZipReader { zip, entries, info, password: None })
    }

    /// Joins `name.z01`…`name.zip` and rewrites the directory as if it had always been one file.
    pub fn open_spanned(set: &[PathBuf]) -> Result<Self> {
        let source = Source::files(set)?;
        let mut starts = Vec::with_capacity(set.len());
        let mut total = 0;
        for path in set {
            starts.push(total);
            total += path.metadata()?.len();
        }
        let tail_len = source.len().min(22 + 0xffff);
        let tail_start = source.len() - tail_len;
        let tail = source.read_at(tail_start, tail_len as usize)?;
        let at = (0..tail.len().saturating_sub(21))
            .rev()
            .find(|&i| tail[i..].starts_with(b"PK\x05\x06"))
            .ok_or_else(|| Error::corrupt("the ZIP directory was not found in the last volume"))?;
        let mut end = tail[at..].to_vec();
        let u16_at = |d: &[u8], i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
        let u32_at = |d: &[u8], i: usize| u32::from_le_bytes(d[i..i + 4].try_into().unwrap());
        let (disk, count) = (u16_at(&end, 6) as usize, u16_at(&end, 10));
        let (size, offset) = (u32_at(&end, 12) as u64, u32_at(&end, 16) as u64);
        if u16_at(&end, 4) == 0 {
            // Plain split file rather than a spanned archive: offsets are already absolute.
            return Self::open(source);
        }
        if offset == 0xffff_ffff || count == 0xffff {
            return Err(Error::unsupported("Spanned ZIP64 archives are not supported"));
        }
        let start = |disk: usize| {
            starts.get(disk).copied().ok_or_else(|| Error::corrupt("a volume of the ZIP set is missing"))
        };
        let directory_start = start(disk)? + offset;
        let mut directory = source.read_at(directory_start, size as usize)?;
        let mut pos = 0;
        while pos + 46 <= directory.len() && directory[pos..].starts_with(b"PK\x01\x02") {
            let local = start(u16_at(&directory, pos + 34) as usize)? + u32_at(&directory, pos + 42) as u64;
            let local = u32::try_from(local)
                .map_err(|_| Error::unsupported("Spanned ZIP archives over 4 GB are not supported"))?;
            directory[pos + 34..pos + 36].fill(0);
            directory[pos + 42..pos + 46].copy_from_slice(&local.to_le_bytes());
            let extra = [28, 30, 32].iter().map(|&i| u16_at(&directory, pos + i) as usize).sum::<usize>();
            pos += 46 + extra;
        }
        end[4..8].fill(0);
        end[8..10].copy_from_slice(&count.to_le_bytes());
        let offset = u32::try_from(directory_start)
            .map_err(|_| Error::unsupported("Spanned ZIP archives over 4 GB are not supported"))?;
        end[16..20].copy_from_slice(&offset.to_le_bytes());
        directory.extend_from_slice(&end);
        let volumes = set.len();
        let mut reader = Self::open(source.with_tail(directory_start, directory))?;
        reader.info.volumes = volumes;
        reader.info.file_size = total;
        Ok(reader)
    }
}

fn entry(zip: &mut ZipArchive<SourceReader>, index: usize) -> Result<Entry> {
    let file = zip.by_index_raw(index).map_err(convert)?;
    let flags_utf8 = file.name_raw().is_ascii();
    let name = match std::str::from_utf8(file.name_raw()) {
        Ok(s) => s.to_string(),
        // Not UTF-8. A Unicode name in an extra field wins over the system's DOS code page.
        Err(_) => match file.name() {
            Ok(n) if !flags_utf8 && file.extra_data_fields().any(|f| matches!(f, ExtraField::UnicodePath(_))) => {
                n.into_owned()
            }
            _ => crate::names::decode(file.name_raw()),
        },
    };
    // Some Windows tools wrote backslashes, against the specification.
    let name = if name.contains('/') { name } else { name.replace('\\', "/") };
    let is_dir = file.is_dir() || name.ends_with('/');
    let mut modified = file.last_modified().and_then(|d| crate::time::from_dos(d.datepart(), d.timepart()));
    let (mut created, mut accessed) = (None, None);
    for field in file.extra_data_fields() {
        let unix = |t: Option<u32>| t.and_then(|t| crate::time::from_unix(t as i32 as i64, 0));
        match field {
            ExtraField::Ntfs(t) => {
                modified = crate::time::from_filetime(t.mtime()).or(modified);
                created = crate::time::from_filetime(t.ctime());
                accessed = crate::time::from_filetime(t.atime());
                break;
            }
            ExtraField::ExtendedTimestamp(t) => {
                modified = unix(t.mod_time()).or(modified);
                created = unix(t.cr_time());
                accessed = unix(t.ac_time());
            }
            _ => {}
        }
    }
    let external = file.external_attributes();
    let unix = matches!(file.system(), zip::System::Unix | zip::System::OsDarwin);
    let mode = (unix && external >> 16 != 0).then_some(external >> 16);
    let symlink = file.is_symlink();
    let method = method_name(file.compression());
    let mut entry = Entry {
        path: name.trim_end_matches('/').to_string(),
        is_dir,
        size: Some(file.size()),
        packed: Some(file.compressed_size()),
        modified,
        created,
        accessed,
        crc32: (!is_dir).then(|| file.crc32()),
        encrypted: file.encrypted(),
        method: method.into(),
        attributes: (external & 0xff != 0).then_some(external & 0xff),
        mode,
        comment: (!file.comment().is_empty()).then(|| crate::names::decode(file.comment_raw())),
        host: if unix { "Unix" } else { "Windows" },
        group: index,
        ..Default::default()
    };
    drop(file);
    if symlink && entry.encrypted {
        // The target is the data, and can only be read with the password.
        entry.link = Some(Link::Symbolic(String::new()));
    } else if symlink && entry.size.is_some_and(|s| s < 32768) {
        let mut target = String::new();
        if let Ok(mut f) = zip.by_index(index) {
            if f.read_to_string(&mut target).is_ok() {
                entry.link = Some(Link::Symbolic(target));
            }
        }
    }
    Ok(entry)
}

impl ArchiveReader for ZipReader {
    fn info(&self) -> &ArchiveInfo {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn set_password(&mut self, password: Option<&str>) {
        self.password = password.map(|p| p.as_bytes().to_vec());
    }
    fn fork(&self) -> Option<Box<dyn ArchiveReader>> {
        Some(Box::new(ZipReader {
            zip: self.zip.clone(),
            entries: self.entries.clone(),
            info: self.info.clone(),
            password: self.password.clone(),
        }))
    }
    fn as_any(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }

    fn read(&mut self, wanted: &HashSet<usize>, sink: &mut dyn Sink, control: &Control) -> Result<()> {
        let mut order: Vec<usize> = wanted.iter().copied().collect();
        order.sort_unstable();
        for index in order {
            let entry = &self.entries[index];
            if !sink.begin(index, entry)? || entry.is_dir || entry.link.is_some() && !entry.encrypted {
                sink.end(index, entry, Ok(()))?;
                continue;
            }
            let file = if entry.encrypted {
                match &self.password {
                    Some(p) => self.zip.by_index_decrypt(index, p),
                    None => {
                        sink.end(index, entry, Err(Error::PasswordRequired))?;
                        continue;
                    }
                }
            } else {
                self.zip.by_index(index)
            };
            let outcome = match file {
                Ok(mut file) => pump(&mut file, sink, control)?,
                Err(e) => Err(convert(e)),
            };
            // ZipCrypto checks only one byte of the password, so one wrong password in 256
            // gets through and shows up as damaged data.
            sink.end(index, entry, outcome)?;
        }
        Ok(())
    }
}

/// Finds the files of a ZIP whose directory is damaged, by looking for their local headers.
/// Returns the offset, name and header length of each.
pub(crate) fn scan_local_headers(source: &Source) -> Result<Vec<u64>> {
    let mut reader = source.reader();
    let mut found = Vec::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut base = 0u64;
    let mut kept = 0usize;
    reader.seek(SeekFrom::Start(0))?;
    loop {
        let n = reader.read(&mut buf[kept..])?;
        if n == 0 {
            return Ok(found);
        }
        let len = kept + n;
        for i in 0..len.saturating_sub(3) {
            if &buf[i..i + 4] == b"PK\x03\x04" {
                found.push(base + i as u64);
            }
        }
        kept = len.min(3);
        buf.copy_within(len - kept..len, 0);
        base += (len - kept) as u64;
    }
}
