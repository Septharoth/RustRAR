//! Simple containers that store files one after another: AR (`.deb`, `.a`) and CPIO.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};

use super::{ArchiveReader, Sink, Verify, feed};
use crate::control::Control;
use crate::entry::{ArchiveInfo, Entry, Link};
use crate::error::{Error, Result};
use crate::format::Format;
use crate::source::Source;

pub struct StoredReader {
    source: Source,
    offsets: Vec<u64>,
    entries: Vec<Entry>,
    info: ArchiveInfo,
}

impl StoredReader {
    fn new(source: Source, format: Format) -> Self {
        let info = ArchiveInfo {
            format,
            description: format.name().into(),
            volumes: 1,
            file_size: source.start() + source.len(),
            sfx_size: source.start(),
            ..Default::default()
        };
        StoredReader { source, offsets: Vec::new(), entries: Vec::new(), info }
    }
    fn push(&mut self, offset: u64, entry: Entry) {
        self.offsets.push(offset);
        self.entries.push(Entry {
            packed: entry.size,
            method: "Store".into(),
            host: "Unix",
            group: self.entries.len(),
            ..entry
        });
    }
}

impl ArchiveReader for StoredReader {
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
            let entry = &self.entries[index];
            feed(index, entry, sink, control, || {
                let mut r = self.source.reader();
                r.seek(SeekFrom::Start(self.offsets[index]))?;
                Ok(Box::new(Verify::new(r, None, entry.size)))
            })?;
        }
        Ok(())
    }
}

fn number(field: &[u8], radix: u32) -> Option<u64> {
    let text = std::str::from_utf8(field).ok()?.trim();
    if text.is_empty() { Some(0) } else { u64::from_str_radix(text, radix).ok() }
}

pub fn open_ar(source: Source) -> Result<StoredReader> {
    let mut r = source.reader();
    let mut this = StoredReader::new(source, Format::Ar);
    let mut long_names = Vec::new();
    let mut pos = 8u64;
    loop {
        r.seek(SeekFrom::Start(pos))?;
        let mut h = [0u8; 60];
        if r.read_exact(&mut h).is_err() {
            break;
        }
        if &h[58..] != b"`\n" {
            this.info.warnings.push("A file header is damaged".into());
            break;
        }
        let mut size = number(&h[48..58], 10).ok_or_else(|| Error::corrupt("bad AR header"))?;
        let mut data = pos + 60;
        pos = data + size + size % 2;
        let mut name = crate::names::decode(&h[..16]).trim_end().to_string();
        match name.as_str() {
            "/" | "/SYM64/" | "__.SYMDEF" => continue,
            "//" => {
                long_names = this.source.read_at(data, size.min(1 << 24) as usize)?;
                continue;
            }
            _ => {}
        }
        if let Some(offset) = name.strip_prefix('/').and_then(|n| n.parse::<usize>().ok()) {
            // GNU: the name is in the "//" table.
            let rest = long_names.get(offset..).unwrap_or(&[]);
            let end = rest.iter().position(|&b| b == b'\n' || b == 0).unwrap_or(rest.len());
            name = crate::names::decode(&rest[..end]);
        } else if let Some(len) = name.strip_prefix("#1/").and_then(|n| n.parse::<u64>().ok()) {
            // BSD: the name comes before the data.
            let len = len.min(size);
            name = crate::names::decode(&this.source.read_at(data, len as usize)?).trim_end_matches('\0').to_string();
            data += len;
            size -= len;
        }
        this.push(data, Entry {
            path: name.trim_end_matches('/').to_string(),
            size: Some(size),
            modified: number(&h[16..28], 10).and_then(|t| crate::time::from_unix(t as i64, 0)),
            mode: number(&h[40..48], 8).map(|m| m as u32),
            ..Default::default()
        });
    }
    Ok(this)
}

pub fn open_cpio(source: Source) -> Result<StoredReader> {
    let mut r = source.reader();
    let mut this = StoredReader::new(source, Format::Cpio);
    let mut pos = 0u64;
    loop {
        r.seek(SeekFrom::Start(pos))?;
        let mut magic = [0u8; 6];
        if r.read_exact(&mut magic).is_err() {
            this.info.warnings.push("Unexpected end of archive".into());
            break;
        }
        let bad = || Error::corrupt("bad CPIO header");
        let new = &magic == b"070701" || &magic == b"070702";
        if !new && &magic != b"070707" {
            return Err(bad());
        }
        let mut h = vec![0u8; if new { 104 } else { 70 }];
        r.read_exact(&mut h).map_err(|_| bad())?;
        // (mode, mtime, size, name length)
        let (mode, mtime, size, name_len) = if new {
            let f = |i: usize| number(&h[i * 8..i * 8 + 8], 16).ok_or_else(bad);
            (f(1)?, f(5)?, f(6)?, f(11)?)
        } else {
            let f = |a: usize, b: usize| number(&h[a..b], 8).ok_or_else(bad);
            (f(12, 18)?, f(42, 53)?, f(59, 70)?, f(53, 59)?)
        };
        if name_len > 65536 {
            return Err(bad());
        }
        let header = 6 + h.len() as u64;
        let mut name = vec![0u8; name_len as usize];
        r.read_exact(&mut name).map_err(|_| bad())?;
        let name = crate::names::decode(&name).trim_end_matches('\0').to_string();
        let align = |n: u64| if new { n.next_multiple_of(4) } else { n };
        let data = align(pos + header + name_len);
        pos = align(data + size);
        if name == "TRAILER!!!" {
            break;
        }
        let kind = mode & 0o170000;
        let link = (kind == 0o120000 && size < 65536)
            .then(|| this.source.read_at(data, size as usize))
            .transpose()?
            .map(|t| Link::Symbolic(crate::names::decode(&t)));
        let path = name.trim_start_matches("./").trim_end_matches('/').to_string();
        if path.is_empty() || path == "." {
            continue;
        }
        this.push(data, Entry {
            path,
            is_dir: kind == 0o040000,
            size: Some(if kind == 0o040000 { 0 } else { size }),
            modified: crate::time::from_unix(mtime as i64, 0),
            mode: Some(mode as u32),
            link,
            ..Default::default()
        });
    }
    Ok(this)
}
