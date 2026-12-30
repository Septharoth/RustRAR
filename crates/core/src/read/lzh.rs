//! LZH and LHA.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};

use delharc::{LhaDecodeReader, LhaHeader};

use super::{ArchiveReader, Sink, feed};
use crate::control::Control;
use crate::entry::{ArchiveInfo, Entry};
use crate::error::{Error, Result};
use crate::format::Format;
use crate::source::Source;

pub struct LzhReader {
    source: Source,
    offsets: Vec<u64>,
    entries: Vec<Entry>,
    info: ArchiveInfo,
}

impl LzhReader {
    pub fn open(source: Source) -> Result<Self> {
        let mut reader = source.reader();
        let (mut entries, mut offsets, mut warnings) = (Vec::new(), Vec::new(), Vec::new());
        loop {
            let offset = reader.stream_position()?;
            let header = match LhaHeader::read(&mut reader) {
                Ok(Some(h)) => h,
                Ok(None) => break,
                Err(e) if entries.is_empty() => return Err(Error::corrupt(e.to_string())),
                Err(_) => {
                    warnings.push("Unexpected end of archive".into());
                    break;
                }
            };
            let path = header.parse_pathname_to_str().replace('\\', "/");
            let modified = header.parse_last_modified();
            let modified = match modified.to_utc() {
                Some(t) => Some(t.into()),
                None => modified.to_naive_local().and_then(crate::time::from_local),
            };
            offsets.push(offset);
            entries.push(Entry {
                path: path.trim_matches('/').to_string(),
                is_dir: header.is_directory(),
                size: Some(header.original_size),
                packed: Some(header.compressed_size),
                modified,
                method: String::from_utf8_lossy(&header.compression).trim_matches('-').to_string(),
                mode: header.parse_unix_permissions().map(|p| p.bits() as u32),
                comment: header.parse_comment().map(|c| c.into_owned()),
                group: entries.len(),
                host: match header.parse_os_type() {
                    Ok(delharc::OsType::Unix) => "Unix",
                    Ok(delharc::OsType::MsDos) => "MS DOS",
                    _ => "",
                },
                ..Default::default()
            });
            reader.seek(SeekFrom::Current(header.compressed_size as i64))?;
        }
        let info = ArchiveInfo {
            format: Format::Lzh,
            description: "LZH".into(),
            volumes: 1,
            file_size: source.start() + source.len(),
            sfx_size: source.start(),
            warnings,
            ..Default::default()
        };
        Ok(LzhReader { source, offsets, entries, info })
    }
}

struct Checked(LhaDecodeReader<crate::source::SourceReader>);
impl Read for Checked {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let n = Read::read(&mut self.0, out)?;
        if n == 0 && !out.is_empty() && !self.0.crc_is_ok() {
            return Err(Error::Checksum.into());
        }
        Ok(n)
    }
}

impl ArchiveReader for LzhReader {
    fn info(&self) -> &ArchiveInfo {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn read(&mut self, wanted: &HashSet<usize>, sink: &mut dyn Sink, control: &Control) -> Result<()> {
        let mut order: Vec<usize> = wanted.iter().copied().collect();
        order.sort_unstable();
        for index in order {
            feed(index, &self.entries[index], sink, control, || {
                let mut reader = self.source.reader();
                reader.seek(SeekFrom::Start(self.offsets[index]))?;
                let decoder = LhaDecodeReader::new(reader).map_err(|e| Error::corrupt(e.to_string()))?;
                if !decoder.is_decoder_supported() {
                    let method = &self.entries[index].method;
                    return Err(Error::unsupported(format!("LZH method {method} is not supported")));
                }
                Ok(Box::new(Checked(decoder)))
            })?;
        }
        Ok(())
    }
}
