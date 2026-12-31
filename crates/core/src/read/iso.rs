//! ISO 9660 images, with Joliet and Rock Ridge names.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};

use chrono::{FixedOffset, NaiveDate, TimeZone};

use super::{ArchiveReader, Sink, Verify, feed};
use crate::control::Control;
use crate::entry::{ArchiveInfo, Entry, Link};
use crate::error::{Error, Result};
use crate::format::Format;
use crate::source::Source;

/// How deep folders are read.
const MAX_DEPTH: usize = 255;
const SECTOR: u64 = 2048;

pub struct IsoReader {
    source: Source,
    extents: Vec<Vec<(u64, u64)>>,
    entries: Vec<Entry>,
    info: ArchiveInfo,
}

fn u32_at(d: &[u8], i: usize) -> u64 {
    u32::from_le_bytes(d[i..i + 4].try_into().unwrap()) as u64
}

impl IsoReader {
    pub fn open(source: Source) -> Result<Self> {
        let (mut primary, mut joliet) = (None, None);
        for sector in 16..64 {
            let d = source.read_at(sector * SECTOR, SECTOR as usize)?;
            if d.len() < SECTOR as usize || &d[1..6] != b"CD001" || d[0] == 255 {
                break;
            }
            let is_joliet = matches!(&d[88..91], b"%/@" | b"%/C" | b"%/E");
            match d[0] {
                1 if primary.is_none() => primary = Some(d),
                2 if is_joliet => joliet = Some(d),
                _ => {}
            }
        }
        let primary = primary.ok_or(Error::NotArchive)?;
        let label = String::from_utf8_lossy(&primary[40..72]).trim().to_string();
        let mut warnings = Vec::new();
        if source.read_at(17 * SECTOR, 8 * SECTOR as usize)?.windows(5).any(|w| w == b"NSR02" || w == b"NSR03") {
            warnings.push("This image also has a UDF file system, which is not read; files may be missing".into());
        }
        let mut this = IsoReader {
            extents: Vec::new(),
            entries: Vec::new(),
            info: ArchiveInfo {
                format: Format::Iso,
                description: "ISO 9660".into(),
                comment: (!label.is_empty()).then(|| format!("Volume label: {label}")),
                volumes: 1,
                file_size: source.len(),
                warnings,
                ..Default::default()
            },
            source,
        };
        let root = |d: &[u8]| (u32_at(d, 158), u32_at(d, 166));
        // Rock Ridge has the original names and modes, so it is preferred to Joliet.
        let (start, size) = root(&primary);
        let first = this.source.read_at(start * SECTOR, size.min(SECTOR) as usize)?;
        let rock_ridge = first.windows(2).take(256).any(|w| w == b"SP") && first.windows(2).any(|w| w == b"RR" || w == b"PX");
        let use_joliet = joliet.is_some() && !rock_ridge;
        let (start, size) = if use_joliet { root(joliet.as_ref().unwrap()) } else { (start, size) };
        let mut visited = HashSet::new();
        this.walk(start, size, "", use_joliet, rock_ridge, &mut visited)?;
        Ok(this)
    }

    fn walk(
        &mut self,
        start: u64,
        size: u64,
        parent: &str,
        joliet: bool,
        rock_ridge: bool,
        visited: &mut HashSet<u64>,
    ) -> Result<()> {
        // A folder that contains itself would never end.
        if !visited.insert(start) || size > 1 << 28 {
            return Ok(());
        }
        // A made-up image can nest folders deeply enough to run out of stack. No system can
        // create paths that deep anyway.
        if parent.matches('/').count() >= MAX_DEPTH {
            let warning = format!("Folders nested deeper than {MAX_DEPTH} levels are left out");
            if !self.info.warnings.contains(&warning) {
                self.info.warnings.push(warning);
            }
            return Ok(());
        }
        let data = self.source.read_at(start * SECTOR, size as usize)?;
        let mut pos = 0;
        let mut continues = false;
        while pos < data.len() {
            let len = data[pos] as usize;
            if len == 0 {
                // Records don't cross sectors.
                pos = (pos / SECTOR as usize + 1) * SECTOR as usize;
                continue;
            }
            let Some(record) = data.get(pos..pos + len).filter(|r| r.len() >= 34) else {
                self.info.warnings.push("A folder record is damaged".into());
                break;
            };
            pos += len;
            let name_len = record[32] as usize;
            let Some(raw) = record.get(33..33 + name_len) else { continue };
            if raw == [0] || raw == [1] {
                continue;
            }
            let flags = record[25];
            let is_dir = flags & 2 != 0;
            let extent = (u32_at(record, 2) * SECTOR, u32_at(record, 10));
            if continues {
                // Files over 4 GB are split over several records.
                if let (Some(last), Some(e)) = (self.extents.last_mut(), self.entries.last_mut()) {
                    last.push(extent);
                    e.size = e.size.map(|s| s + extent.1);
                    e.packed = e.size;
                }
                continues = flags & 0x80 != 0;
                continue;
            }
            continues = flags & 0x80 != 0;
            let mut name = if joliet {
                let wide: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|b| u16::from_be_bytes(*b)).collect();
                String::from_utf16_lossy(&wide)
            } else {
                crate::names::decode(raw)
            };
            if let Some((base, version)) = name.rsplit_once(';') {
                if version.bytes().all(|b| b.is_ascii_digit()) {
                    name = base.trim_end_matches('.').to_string();
                }
            }
            let (mut mode, mut link) = (None, None);
            let mut child = None;
            if rock_ridge {
                let area = 33 + name_len + (name_len + 1) % 2;
                let rr = self.rock_ridge(record.get(area..).unwrap_or(&[]))?;
                if let Some(n) = rr.name {
                    name = n;
                }
                mode = rr.mode;
                link = rr.link.map(Link::Symbolic);
                child = rr.child;
                if rr.relocated {
                    continue;
                }
            }
            let path = if parent.is_empty() { name } else { format!("{parent}/{name}") };
            let d = &record[18..25];
            let modified = NaiveDate::from_ymd_opt(1900 + d[0] as i32, d[1] as u32, d[2] as u32)
                .and_then(|x| x.and_hms_opt(d[3] as u32, d[4] as u32, d[5] as u32))
                .and_then(|x| FixedOffset::east_opt(d[6] as i8 as i32 * 900)?.from_local_datetime(&x).single())
                .map(Into::into);
            let is_dir = is_dir || child.is_some();
            let size = if is_dir { 0 } else { extent.1 };
            self.extents.push(vec![extent]);
            self.entries.push(Entry {
                path: path.clone(),
                is_dir,
                size: Some(size),
                packed: Some(size),
                modified,
                mode,
                link,
                method: "Store".into(),
                group: self.entries.len(),
                host: if rock_ridge { "Unix" } else { "" },
                ..Default::default()
            });
            if is_dir {
                let (start, size) = match child {
                    Some(sector) => {
                        // The size of a relocated folder is in its own "." record.
                        let own = self.source.read_at(sector * SECTOR, 34)?;
                        (sector, if own.len() == 34 { u32_at(&own, 10) } else { 0 })
                    }
                    None => (extent.0 / SECTOR, extent.1),
                };
                self.walk(start, size, &path, joliet, rock_ridge, visited)?;
            }
        }
        Ok(())
    }

    fn rock_ridge(&self, area: &[u8]) -> Result<RockRidge> {
        let mut rr = RockRidge::default();
        let mut area = area.to_vec();
        let mut target = String::new();
        let mut hops = 0;
        loop {
            let mut next = None;
            let mut pos = 0;
            while pos + 4 <= area.len() {
                let len = area[pos + 2] as usize;
                let Some(field) = area.get(pos..pos + len).filter(|_| len >= 4) else { break };
                pos += len;
                match &field[..2] {
                    b"NM" if len > 5 && field[4] & 6 == 0 => {
                        rr.name.get_or_insert_default().push_str(&crate::names::decode(&field[5..]));
                    }
                    b"PX" if len >= 12 => rr.mode = Some(u32_at(field, 4) as u32),
                    b"SL" if len > 5 => {
                        let mut parts = &field[5..];
                        while parts.len() >= 2 {
                            let n = parts[1] as usize;
                            let Some(text) = parts.get(2..2 + n) else { break };
                            if !target.is_empty() && !target.ends_with('/') {
                                target.push('/');
                            }
                            match parts[0] & 14 {
                                2 => target.push('.'),
                                4 => target.push_str(".."),
                                8 => target.push('/'),
                                _ => target.push_str(&crate::names::decode(text)),
                            }
                            parts = &parts[2 + n..];
                        }
                        rr.link = Some(target.clone());
                    }
                    b"CL" if len >= 12 => rr.child = Some(u32_at(field, 4)),
                    b"RE" => rr.relocated = true,
                    b"CE" if len >= 28 => next = Some((u32_at(field, 4), u32_at(field, 12), u32_at(field, 20))),
                    _ => {}
                }
            }
            hops += 1;
            match next {
                Some((sector, offset, len)) if hops < 32 && len < 1 << 16 => {
                    area = self.source.read_at(sector * SECTOR + offset, len as usize)?;
                }
                _ => return Ok(rr),
            }
        }
    }
}

#[derive(Default)]
struct RockRidge {
    name: Option<String>,
    mode: Option<u32>,
    link: Option<String>,
    child: Option<u64>,
    relocated: bool,
}

impl ArchiveReader for IsoReader {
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
                let mut data: Box<dyn Read> = Box::new(std::io::empty());
                for &(offset, len) in &self.extents[index] {
                    let mut r = self.source.reader();
                    r.seek(SeekFrom::Start(offset))?;
                    data = Box::new(data.chain(r.take(len)));
                }
                Ok(Box::new(Verify::new(data, None, entry.size)))
            })?;
        }
        Ok(())
    }
}
