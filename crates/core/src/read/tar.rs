//! TAR, plain or compressed.

use std::collections::HashSet;
use std::io::Read;

use tar::{Archive as Tar, EntryType};

use super::{ArchiveReader, Sink, decoder, pump, read_error};
use crate::control::Control;
use crate::entry::{ArchiveInfo, Entry, Link};
use crate::error::Result;
use crate::format::{Codec, Format};
use crate::source::Source;

pub struct TarReader {
    source: Source,
    codec: Option<Codec>,
    entries: Vec<Entry>,
    info: ArchiveInfo,
}

impl TarReader {
    pub fn open(source: Source, codec: Option<Codec>) -> Result<Self> {
        let mut entries = Vec::new();
        let mut warnings = Vec::new();
        {
            let mut scan = |entry: std::io::Result<Entry>| match entry {
                Ok(e) => {
                    entries.push(e);
                    true
                }
                Err(e) => {
                    warnings.push(format!("The archive is damaged or cut short: {e}"));
                    false
                }
            };
            match codec {
                // Seeking over the data makes listing instant.
                None => {
                    let mut tar = Tar::new(source.reader());
                    for e in tar.entries_with_seek()? {
                        if !scan(e.and_then(|e| convert(&e))) {
                            break;
                        }
                    }
                }
                Some(c) => {
                    let mut tar = Tar::new(decoder(c, source.reader())?);
                    for e in tar.entries()? {
                        if !scan(e.and_then(|e| convert(&e))) {
                            break;
                        }
                    }
                }
            }
        }
        let description = match codec {
            Some(c) => format!("TAR + {}", c.name()),
            None => "TAR".into(),
        };
        for e in &mut entries {
            e.method = codec.map_or("Store", Codec::name).into();
            if codec.is_some() {
                e.packed = None;
            }
        }
        let info = ArchiveInfo {
            format: Format::Tar,
            description,
            solid: codec.is_some(),
            volumes: source.volumes(),
            file_size: source.start() + source.len(),
            sfx_size: source.start(),
            warnings,
            ..Default::default()
        };
        Ok(TarReader { source, codec, entries, info })
    }
}

fn convert<R: Read>(e: &tar::Entry<'_, R>) -> std::io::Result<Entry> {
    let header = e.header();
    let bytes = e.path_bytes();
    let path = crate::names::decode(&bytes);
    let kind = header.entry_type();
    let target = || e.link_name_bytes().map(|b| crate::names::decode(&b)).unwrap_or_default();
    let is_dir = kind == EntryType::Directory || path.ends_with('/');
    let size = if kind.is_file() || kind == EntryType::GNUSparse || kind == EntryType::Continuous { e.size() } else { 0 };
    Ok(Entry {
        path: path.trim_start_matches("./").trim_end_matches('/').to_string(),
        raw_path: std::str::from_utf8(&bytes).is_err().then(|| crate::names::trim_raw(&bytes).to_vec()),
        is_dir,
        size: Some(size),
        packed: Some(size),
        modified: header.mtime().ok().and_then(|t| crate::time::from_unix(t as i64, 0)),
        mode: header.mode().ok(),
        link: match kind {
            EntryType::Symlink => Some(Link::Symbolic(target())),
            EntryType::Link => Some(Link::Hard(target().trim_start_matches("./").to_string())),
            _ => None,
        },
        host: "Unix",
        ..Default::default()
    })
}

impl ArchiveReader for TarReader {
    fn info(&self) -> &ArchiveInfo {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn fork(&self) -> Option<Box<dyn ArchiveReader>> {
        None
    }
    fn read(&mut self, wanted: &HashSet<usize>, sink: &mut dyn Sink, control: &Control) -> Result<()> {
        let Some(&last) = wanted.iter().max() else { return Ok(()) };
        let mut step = |index: usize, data: &mut dyn Read| -> Result<bool> {
            if wanted.contains(&index) {
                let entry = &self.entries[index];
                let outcome = if sink.begin(index, entry)? && !entry.is_dir && entry.link.is_none() {
                    pump(data, sink, control)?
                } else {
                    Ok(())
                };
                sink.end(index, entry, outcome)?;
            } else {
                control.check()?;
            }
            Ok(index < last)
        };
        match self.codec {
            None => {
                let mut tar = Tar::new(self.source.reader());
                for (index, e) in tar.entries_with_seek()?.enumerate() {
                    if index >= self.entries.len() || !step(index, &mut e.map_err(read_error)?)? {
                        break;
                    }
                }
            }
            Some(c) => {
                let mut tar = Tar::new(decoder(c, self.source.reader())?);
                for (index, e) in tar.entries()?.enumerate() {
                    if index >= self.entries.len() || !step(index, &mut e.map_err(read_error)?)? {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}
