//! RAR 1.3 to 7, read-only.

use std::cell::Cell;
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{SyncSender, sync_channel};

use rars::volume_name;
use rars::{
    Archive as Volume, ArchiveFamily, ArchiveMember, ArchiveMemberDetail, ArchiveMemberHash, ArchiveReadOptions,
    ErrorKind, ExtractionDecision, ExtractionErrorAction, VolumeMembers,
};

use super::{ArchiveReader, Sink};
use crate::control::Control;
use crate::entry::{ArchiveInfo, Entry, Link};
use crate::error::{Error, Result};
use crate::format::Format;
use crate::source::Source;

#[derive(Clone)]
pub struct RarReader {
    volumes: Vec<Volume>,
    /// First and last volume of each entry.
    places: Vec<(usize, usize)>,
    entries: Vec<Entry>,
    info: ArchiveInfo,
    password: Option<Vec<u8>>,
    solid: bool,
}

fn convert(e: rars::Error) -> Error {
    match e.kind() {
        ErrorKind::PasswordRequired => Error::PasswordRequired,
        ErrorKind::BadPassword => Error::BadPassword,
        ErrorKind::ChecksumMismatch => Error::Checksum,
        ErrorKind::Cancelled => Error::Cancelled,
        ErrorKind::Io => Error::Io(io::Error::other(e.to_string())),
        ErrorKind::InvalidArchive => Error::Corrupt(e.root_cause().to_string()),
        _ => Error::Unsupported(e.to_string()),
    }
}

impl RarReader {
    pub fn open(path: &Path, source: &Source, password: Option<&str>) -> Result<Self> {
        let password = password.map(|p| p.as_bytes().to_vec());
        let mut options = ArchiveReadOptions::with_optional_password(password.as_deref());
        // With a handler, a truncated archive still opens and lists what is there.
        let keep_going = |_: &ArchiveMember, _: &rars::Error| Ok(ExtractionErrorAction::Continue);
        options = options.with_member_error_handler(&keep_going);

        let mut warnings = Vec::new();
        let paths = volume_name::find_set(path);
        let mut volumes: Vec<Volume> = Vec::new();
        let mut names: Vec<PathBuf> = Vec::new();
        for p in &paths {
            let volume = rars::ArchiveReader::read_path_with_options(p, options).map_err(convert)?;
            if !volume.is_volume() {
                // A lone archive that merely has a volume's name.
                if p == path {
                    volumes = vec![volume];
                    names = vec![p.clone()];
                    break;
                }
                continue;
            }
            volumes.push(volume);
            names.push(p.clone());
        }
        let first = volumes.first().ok_or(Error::NotArchive)?;
        if first.is_volume() {
            // Stop at the first gap; what comes after can't be joined up.
            let mut usable = 1;
            for i in 1..volumes.len() {
                let index = |p: &Path| volume_name::parse(p).and_then(|n| n.index);
                match (index(&names[i - 1]), index(&names[i])) {
                    (Some(a), Some(b)) if b != a + 1 => break,
                    _ => usable += 1,
                }
            }
            volumes.truncate(usable);
            names.truncate(usable);
            if volumes.last().unwrap().has_next_volume() == Some(true) {
                let missing = match volume_name::parse(&names[0]).and_then(|n| n.index) {
                    Some(0) => volumes[0].volume_path(&names[0], usable),
                    _ => None,
                };
                let missing = missing.map_or("the next volume".into(), |p| p.display().to_string());
                warnings.push(format!("Missing volume: {missing}. Files that continue there can't be unpacked."));
            }
            if volumes[0].is_first_volume() == Some(false) || volumes[0].volume_index().is_some_and(|i| i > 0) {
                warnings.push("The first volume is missing. Files that begin there can't be unpacked.".into());
                rars::drop_leading_fragment(&mut volumes[0]);
            }
            let dropped = rars::drop_incomplete_members(&mut volumes);
            for member in &dropped {
                let _ = member;
            }
        }

        let mut set = VolumeMembers::new();
        for volume in &volumes {
            set.push(volume).map_err(convert)?;
        }
        let last = volumes.len() - 1;
        let places: Vec<_> =
            set.places().iter().map(|p| (p.first_volume, p.last_volume.unwrap_or(last))).collect();
        let first = &volumes[0];
        let encoding = first.detect_legacy_name_encoding();
        let solid = first.is_solid();
        let mut entries: Vec<Entry> = set
            .members()
            .iter()
            .enumerate()
            .map(|(i, m)| Entry { group: if solid { 0 } else { i }, ..entry(m, encoding) })
            .collect();

        // RAR 4 and older store a symbolic link's target as its data.
        if volumes.len() == 1 && !solid {
            for (index, e) in entries.iter_mut().enumerate() {
                if e.link == Some(Link::Symbolic(String::new())) && (password.is_some() || !e.encrypted) {
                    if let Ok(Some(target)) = first.read_member_at(index, password.as_deref()) {
                        e.link = Some(Link::Symbolic(String::from_utf8_lossy(&target).into_owned()));
                    }
                }
            }
        }

        for volume in &volumes {
            if volume.truncation().is_some() {
                warnings.push("Unexpected end of archive".into());
            }
            if !volume.header_damage().is_empty() {
                warnings.push("Some file headers are damaged".into());
            }
        }
        let comment = match first.comment(password.as_deref()) {
            Ok(c) => c.map(|c| crate::names::decode(&c).trim_end_matches('\0').to_string()),
            Err(_) => {
                warnings.push("The archive comment is damaged".into());
                None
            }
        };
        let description = match first.family() {
            ArchiveFamily::Rar13 => "RAR 1.x",
            ArchiveFamily::Rar15To40 => "RAR 4",
            ArchiveFamily::Rar50Plus => {
                // Version 1 of the algorithm came with RAR 7, for dictionaries over 4 GB.
                let v7 = set.members().iter().any(|m| {
                    matches!(m.detail, ArchiveMemberDetail::Rar50Plus { compression_info, .. } if compression_info & 0x3f == 1)
                });
                if v7 { "RAR 7" } else { "RAR 5" }
            }
            _ => "RAR",
        };
        let file_size = names.iter().filter_map(|p| p.metadata().ok()).map(|m| m.len()).sum();
        let info = ArchiveInfo {
            format: Format::Rar,
            description: description.into(),
            comment: comment.filter(|c| !c.is_empty()),
            solid,
            encrypted_names: first.has_encrypted_headers(),
            locked: first.is_locked(),
            recovery_record: first.has_recovery_record(),
            volumes: volumes.len(),
            file_size: if file_size == 0 { source.len() } else { file_size },
            sfx_size: first.sfx_offset() as u64,
            warnings,
        };
        Ok(RarReader { volumes, places, entries, info, password, solid })
    }

    /// Decodes on this thread, sending the results to `tx`.
    fn decode(&self, wanted: &HashSet<usize>, tx: &SyncSender<Message>) -> rars::Result<()> {
        let Some(&last) = wanted.iter().max() else { return Ok(()) };
        let first = *wanted.iter().min().unwrap();
        let opened = Rc::new(Cell::new(None::<usize>));
        // The handler has to be Sync, so it gets its own copy of the index.
        let current = std::sync::atomic::AtomicUsize::new(usize::MAX);
        let failed_tx = tx.clone();
        let handler = |_: &ArchiveMember, error: &rars::Error| {
            let index = current.load(std::sync::atomic::Ordering::Relaxed);
            if matches!(error.kind(), ErrorKind::Io | ErrorKind::Cancelled) {
                return Ok(ExtractionErrorAction::Abort);
            }
            if wanted.contains(&index) {
                let _ = failed_tx.send(Message::End(index, Err(convert(error.clone()))));
            }
            Ok(ExtractionErrorAction::Continue)
        };
        let options = ArchiveReadOptions::with_optional_password(self.password.as_deref())
            .with_member_error_handler(&handler);
        let writer = |index: usize| -> Box<dyn Write> {
            opened.set(Some(index));
            Box::new(Pipe { index, tx: tx.clone() })
        };

        if self.volumes.len() == 1 {
            let mut next = 0;
            self.volumes[0].extract_with_control(options, |member| {
                let index = next;
                next += 1;
                current.store(index, std::sync::atomic::Ordering::Relaxed);
                Ok(if index > last {
                    ExtractionDecision::Stop
                } else if !member.meta.has_payload() {
                    ExtractionDecision::Skip
                } else if wanted.contains(&index) {
                    ExtractionDecision::Extract(writer(index))
                } else if self.solid {
                    ExtractionDecision::Extract(Box::new(io::sink()))
                } else {
                    ExtractionDecision::Skip
                })
            })?;
            return Ok(());
        }

        // Without solid data, only the volumes that hold the wanted files matter.
        let mut volumes = self.volumes.clone();
        let mut base = 0;
        if !self.solid {
            let from = self.places[first].0;
            let to = wanted.iter().map(|&i| self.places[i].1).max().unwrap();
            volumes.truncate(to + 1);
            volumes.drain(..from);
            if from > 0 {
                rars::drop_leading_fragment(&mut volumes[0]);
                base = self.places.iter().position(|p| p.0 >= from).unwrap_or(first);
            }
            rars::drop_incomplete_members(&mut volumes);
        }
        // Links aren't offered here, so they don't count.
        let mut order = (base..self.entries.len()).filter(|&i| self.entries[i].link.is_none());
        let mut finished = false;
        let result = rars::extract_volumes_to_with_options(&volumes, options, |_| {
            let index = order.next().unwrap_or(usize::MAX);
            current.store(index, std::sync::atomic::Ordering::Relaxed);
            if index > last {
                finished = true;
                return Err(rars::Error::Cancelled);
            }
            Ok(if wanted.contains(&index) && !self.entries[index].is_dir {
                writer(index)
            } else {
                Box::new(io::sink())
            })
        });
        if finished { Ok(()) } else { result }
    }
}

enum Message {
    Data(usize, Vec<u8>),
    End(usize, Result<()>),
}

/// Sends one member's data to the consuming thread.
struct Pipe {
    index: usize,
    tx: SyncSender<Message>,
}

impl Write for Pipe {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.tx
            .send(Message::Data(self.index, data.to_vec()))
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(data.len())
    }
    /// Called once the member is complete and its checksum matched.
    fn flush(&mut self) -> io::Result<()> {
        self.tx
            .send(Message::End(self.index, Ok(())))
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
    }
}

impl ArchiveReader for RarReader {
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
        (!self.solid).then(|| Box::new(self.clone()) as _)
    }

    fn read(&mut self, wanted: &HashSet<usize>, sink: &mut dyn Sink, control: &Control) -> Result<()> {
        // Folders and links carry no data. Everything the sink declines is dropped as well.
        let mut data = HashSet::new();
        let mut pending: Vec<usize> = wanted.iter().copied().collect();
        pending.sort_unstable();
        for &index in &pending {
            let entry = &self.entries[index];
            if entry.is_dir || entry.link.is_some() {
                sink.begin(index, entry)?;
                sink.end(index, entry, Ok(()))?;
            } else {
                data.insert(index);
            }
        }
        pending.retain(|i| data.contains(i));

        let this = &*self;
        let mut started: Option<usize> = None;
        let mut skip: Option<usize> = None;
        let mut ended = HashSet::new();
        let outcome = std::thread::scope(|scope| {
            let (tx, rx) = sync_channel::<Message>(32);
            let data = &data;
            let worker = scope.spawn(move || this.decode(data, &tx));
            let mut begin = |index: usize, sink: &mut dyn Sink, skip: &mut Option<usize>| -> Result<()> {
                if started != Some(index) {
                    started = Some(index);
                    if !sink.begin(index, &this.entries[index])? {
                        *skip = Some(index);
                    }
                }
                Ok(())
            };
            let consumed = (|| -> Result<()> {
                for message in &rx {
                    match message {
                        Message::Data(index, bytes) => {
                            begin(index, sink, &mut skip)?;
                            if skip != Some(index) {
                                sink.write(&bytes)?;
                            }
                            control.advance(bytes.len() as u64)?;
                        }
                        Message::End(index, outcome) => {
                            begin(index, sink, &mut skip)?;
                            ended.insert(index);
                            sink.end(index, &this.entries[index], outcome)?;
                        }
                    }
                }
                Ok(())
            })();
            // Unblocks the decoder if we stopped early: its next send fails.
            drop(rx);
            let decoded = worker.join().unwrap_or_else(|_| {
                Err(rars::Error::InvalidHeader("the decoder failed on damaged data"))
            });
            consumed.map(|()| decoded)
        })?;

        // The decoder gave up. Say so for each file that didn't make it.
        if let Err(error) = outcome {
            let error = convert(error);
            if matches!(error, Error::Io(_) | Error::Cancelled) {
                return Err(error);
            }
            let mut error = Some(error);
            for index in pending.into_iter().filter(|i| !ended.contains(i)) {
                if started != Some(index) {
                    sink.begin(index, &self.entries[index])?;
                }
                let e = error.take().unwrap_or_else(|| Error::corrupt("an earlier error in the archive"));
                sink.end(index, &self.entries[index], Err(e))?;
            }
        }
        Ok(())
    }
}

fn entry(m: &ArchiveMember, encoding: Option<rars::filename::LegacyNameEncoding>) -> Entry {
    let meta = &m.meta;
    let name = match m.decoded_name(encoding) {
        Ok(name) => crate::names::decode(&name),
        Err(_) => crate::names::decode(&meta.name),
    };
    let path = match meta.family {
        ArchiveFamily::Rar50Plus => name,
        _ => name.replace('\\', "/"),
    };
    let time = |t: Option<rars::Timestamp>| t.and_then(|t| crate::time::from_unix(t.unix_seconds(), t.nanoseconds()));
    let times = m.times().unwrap_or_default();
    let (mut attributes, mut mode) = (None, None);
    match meta.attr_source() {
        rars::AttrSource::Dos => attributes = Some(meta.file_attr as u32),
        rars::AttrSource::Unix => mode = Some(meta.file_attr as u32),
        _ => {}
    }
    let mut hash = None;
    let method = match &m.detail {
        ArchiveMemberDetail::Rar50Plus { compression_info, hash: h, .. } => {
            if let Some(ArchiveMemberHash::Blake2sp(h)) = h {
                hash = Some(h.iter().map(|b| format!("{b:02x}")).collect());
            }
            let level = compression_info >> 7 & 7;
            let base: u64 = 128 << 10;
            let dictionary = if compression_info & 0x3f == 0 {
                base << (compression_info >> 10 & 15)
            } else {
                let size = base << (compression_info >> 10 & 31);
                size + size / 32 * (compression_info >> 15 & 31)
            };
            if level == 0 { "m0".into() } else { format!("m{level}:{}", size_suffix(dictionary)) }
        }
        ArchiveMemberDetail::Rar15To40 { method, .. } | ArchiveMemberDetail::Rar13 { method, .. } => {
            format!("m{}", method.checked_sub(0x30).unwrap_or(*method))
        }
        _ => String::new(),
    };
    let link = match m.readable_redirection() {
        Some(r) => {
            let target = String::from_utf8_lossy(&r.target_name).replace('\\', "/");
            Some(match r.redirection_type {
                4 => Link::Hard(target),
                5 => Link::Copy(target),
                _ => Link::Symbolic(target.trim_start_matches("/??/").to_string()),
            })
        }
        None if mode.is_some_and(|m| m & 0o170000 == 0o120000) => Some(Link::Symbolic(String::new())),
        None => None,
    };
    let host = match (meta.family, meta.host_os) {
        (ArchiveFamily::Rar50Plus, Some(0)) => "Windows",
        (ArchiveFamily::Rar50Plus, Some(1)) => "Unix",
        (ArchiveFamily::Rar15To40, Some(0)) => "MS DOS",
        (ArchiveFamily::Rar15To40, Some(1)) => "OS/2",
        (ArchiveFamily::Rar15To40, Some(2)) => "Windows",
        (ArchiveFamily::Rar15To40, Some(3)) => "Unix",
        (ArchiveFamily::Rar15To40, Some(4)) => "Mac OS",
        (ArchiveFamily::Rar15To40, Some(5)) => "BeOS",
        (ArchiveFamily::Rar13, _) => "MS DOS",
        _ => "",
    };
    Entry {
        path: path.trim_end_matches('/').to_string(),
        is_dir: meta.is_directory,
        size: Some(if meta.is_directory { 0 } else { meta.unpacked_size }),
        packed: Some(meta.packed_size),
        modified: time(times.modified),
        created: time(times.created),
        accessed: time(times.accessed),
        crc32: if meta.is_directory { None } else { m.crc32() },
        hash,
        encrypted: meta.is_encrypted,
        method,
        attributes,
        mode,
        link,
        host,
        ..Default::default()
    }
}

fn size_suffix(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 && b % (1 << 30) == 0 => format!("{}g", b >> 30),
        b if b >= 1 << 20 => format!("{}m", b >> 20),
        b => format!("{}k", b >> 10),
    }
}
