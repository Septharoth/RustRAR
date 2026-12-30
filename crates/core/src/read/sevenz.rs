//! 7z.

use std::any::Any;
use std::collections::HashSet;

use sevenz_rust2::{Archive as Seven, ArchiveEntry, BlockDecoder, EncoderMethod, Password};

use super::{ArchiveReader, Sink, pump};
use crate::control::Control;
use crate::entry::{ArchiveInfo, Entry, Link};
use crate::error::{Error, Result};
use crate::format::Format;
use crate::source::Source;

#[derive(Clone)]
pub struct SevenReader {
    pub(crate) source: Source,
    pub(crate) archive: Seven,
    entries: Vec<Entry>,
    info: ArchiveInfo,
    password: Password,
    has_password: bool,
}

pub(crate) fn password(text: Option<&str>) -> Password {
    text.map_or_else(Password::empty, Password::from)
}

pub(crate) fn convert(e: sevenz_rust2::Error, encrypted: bool) -> Error {
    use sevenz_rust2::Error as E;
    match e {
        // Data decrypted with the wrong key can only be told by its checksum.
        E::ChecksumVerificationFailed if encrypted => Error::BadPassword,
        E::ChecksumVerificationFailed => Error::Checksum,
        E::PasswordRequired => Error::PasswordRequired,
        E::MaybeBadPassword(_) => Error::BadPassword,
        E::Io(e, _) => match super::read_error(e) {
            Error::Checksum | Error::Corrupt(_) if encrypted => Error::BadPassword,
            other => other,
        },
        E::UnsupportedCompressionMethod(m) => Error::unsupported(format!("7z method {m} is not supported")),
        E::Unsupported(m) => Error::unsupported(m),
        other => Error::corrupt(other.to_string()),
    }
}

fn method_name(id: &[u8]) -> String {
    match EncoderMethod::by_id(id).map(|m| m.name()) {
        Some(name) => name.to_string(),
        None => id.iter().map(|b| format!("{b:02X}")).collect(),
    }
}

impl SevenReader {
    pub fn open(source: Source, pass: Option<&str>) -> Result<Self> {
        let password = password(pass);
        let archive = Seven::read(&mut source.reader(), &password).map_err(|e| {
            let wrong = pass.is_some() && header_is_encrypted(&source);
            convert(e, wrong)
        })?;
        let pack_sizes = archive.pack_sizes();
        let firsts = archive.stream_map.block_first_pack_stream_index();
        // Blocks are compressed as a whole; the packed size is shown on their first file.
        let packed = |block: usize| -> u64 {
            let start = firsts.get(block).copied().unwrap_or(0);
            let end = firsts.get(block + 1).copied().unwrap_or(pack_sizes.len());
            pack_sizes.get(start..end).map_or(0, |s| s.iter().sum())
        };
        let mut previous = None;
        let blocks = archive.blocks.len();
        let entries: Vec<Entry> = archive
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| {
                let block = archive.stream_map.file_block_index.get(index).copied().flatten();
                let block = block.filter(|_| file.has_stream);
                let mut e = entry(file);
                e.group = block.unwrap_or(blocks);
                if let Some(b) = block {
                    let coders = &archive.blocks[b].coders;
                    let names: Vec<String> = coders
                        .iter()
                        .map(|c| c.encoder_method_id())
                        .filter(|id| *id != EncoderMethod::ID_AES256_SHA256)
                        .map(method_name)
                        .collect();
                    e.method = names.join(" ");
                    e.encrypted = archive.is_file_encrypted(index);
                    e.packed = (previous != Some(b)).then(|| packed(b));
                    previous = Some(b);
                } else {
                    e.packed = Some(0);
                }
                e
            })
            .collect();
        let info = ArchiveInfo {
            format: Format::SevenZip,
            description: "7-Zip".into(),
            solid: archive.is_solid,
            encrypted_names: pass.is_some() && header_is_encrypted(&source),
            volumes: source.volumes(),
            file_size: source.start() + source.len(),
            sfx_size: source.start(),
            ..Default::default()
        };
        Ok(SevenReader { source, archive, entries, info, password, has_password: pass.is_some() })
    }
}

/// Whether the names are encrypted. The packed header says so by listing the AES coder.
fn header_is_encrypted(source: &Source) -> bool {
    let Ok(start) = source.read_at(12, 20) else { return false };
    if start.len() < 20 {
        return false;
    }
    let number = |i: usize| u64::from_le_bytes(start[i..i + 8].try_into().unwrap());
    let size = u32::from_le_bytes(start[16..20].try_into().unwrap()).min(4096);
    let Some(offset) = number(0).checked_add(32) else { return false };
    source.read_at(offset, size as usize).is_ok_and(|header| {
        header.first() == Some(&0x17) && header.windows(4).any(|w| w == EncoderMethod::ID_AES256_SHA256)
    })
}

fn entry(file: &ArchiveEntry) -> Entry {
    let time = |has: bool, t: sevenz_rust2::NtTime| {
        has.then(|| crate::time::from_filetime(u64::from(t))).flatten()
    };
    let attributes = file.has_windows_attributes.then_some(file.windows_attributes);
    // p7zip keeps the Unix mode in the upper half.
    let mode = attributes.filter(|a| a & 0x8000 != 0).map(|a| a >> 16);
    Entry {
        path: file.name.replace('\\', "/").trim_end_matches('/').to_string(),
        is_dir: file.is_directory,
        size: Some(file.size),
        modified: time(file.has_last_modified_date, file.last_modified_date),
        created: time(file.has_creation_date, file.creation_date),
        accessed: time(file.has_access_date, file.access_date),
        crc32: (file.has_crc && file.has_stream).then_some(file.crc as u32),
        attributes: attributes.map(|a| a & 0x7fff),
        mode,
        link: mode.is_some_and(|m| m & 0o170000 == 0o120000).then(|| Link::Symbolic(String::new())),
        host: if mode.is_some() { "Unix" } else { "Windows" },
        ..Default::default()
    }
}

impl ArchiveReader for SevenReader {
    fn info(&self) -> &ArchiveInfo {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn set_password(&mut self, text: Option<&str>) {
        self.password = password(text);
        self.has_password = text.is_some();
    }
    fn fork(&self) -> Option<Box<dyn ArchiveReader>> {
        (self.archive.blocks.len() > 1).then(|| Box::new(self.clone()) as _)
    }
    fn as_any(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }

    fn read(&mut self, wanted: &HashSet<usize>, sink: &mut dyn Sink, control: &Control) -> Result<()> {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()) as u32;
        let mut source = self.source.reader();
        let mut order: Vec<usize> = wanted.iter().copied().collect();
        order.sort_unstable();
        // Files without data belong to no block.
        for &index in &order {
            let entry = &self.entries[index];
            if !self.archive.files[index].has_stream {
                sink.begin(index, entry)?;
                sink.end(index, entry, Ok(()))?;
            }
        }
        order.retain(|&i| self.archive.files[i].has_stream);

        let mut rest = &order[..];
        while let Some(&first) = rest.first() {
            let block = self.entries[first].group;
            let split = rest.iter().position(|&i| self.entries[i].group != block).unwrap_or(rest.len());
            let (mine, others) = rest.split_at(split);
            rest = others;
            let encrypted = self.entries[first].encrypted;
            if encrypted && !self.has_password {
                for &index in mine {
                    sink.begin(index, &self.entries[index])?;
                    sink.end(index, &self.entries[index], Err(Error::PasswordRequired))?;
                }
                continue;
            }
            let last = *mine.last().unwrap();
            let mut index = self.archive.stream_map.block_first_file_index[block];
            let mut done = 0;
            let mut started = false;
            let mut fatal: Option<Error> = None;
            let decoder = BlockDecoder::new(threads, block, &self.archive, &self.password, &mut source);
            let result = decoder.for_each_entries(&mut |_, data| {
                let this = index;
                index += 1;
                if mine.get(done) == Some(&this) {
                    started = true;
                    let entry = &self.entries[this];
                    let mut step = || -> Result<Result<()>> {
                        if !sink.begin(this, entry)? {
                            return Ok(Ok(()));
                        }
                        pump(data, sink, control)
                    };
                    match step() {
                        Ok(Ok(())) => {
                            started = false;
                            done += 1;
                            if let Err(e) = sink.end(this, entry, Ok(())) {
                                fatal = Some(e);
                                return Err(sevenz_rust2::Error::Other("stopped".into()));
                            }
                        }
                        // Damage: reported below, for this file and the rest of the block.
                        Ok(Err(e)) => return Err(sevenz_rust2::Error::Io(e.into(), "".into())),
                        Err(e) => {
                            fatal = Some(e);
                            return Err(sevenz_rust2::Error::Other("stopped".into()));
                        }
                    }
                } else {
                    // Needed to decode what follows in a solid block.
                    let mut buf = [0u8; 65536];
                    while data.read(&mut buf)? > 0 {
                        if let Err(e) = control.check() {
                            fatal = Some(e);
                            return Err(sevenz_rust2::Error::Other("stopped".into()));
                        }
                    }
                }
                Ok(this < last)
            });
            if let Some(e) = fatal {
                return Err(e);
            }
            if let Err(e) = result {
                let mut error = Some(convert(e, encrypted));
                let bad_password = matches!(error, Some(Error::BadPassword));
                for &index in &mine[done..] {
                    if !std::mem::take(&mut started) {
                        sink.begin(index, &self.entries[index])?;
                    }
                    let e = error.take().unwrap_or(match bad_password {
                        true => Error::BadPassword,
                        false => Error::corrupt("an earlier error in the same solid block"),
                    });
                    sink.end(index, &self.entries[index], Err(e))?;
                }
            }
        }
        Ok(())
    }
}
