//! Microsoft Cabinet: stored, MSZIP and LZX. Quantum is not supported.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};

use super::{ArchiveReader, Sink, pump};
use crate::control::Control;
use crate::entry::{ArchiveInfo, Entry};
use crate::error::{Error, Result};
use crate::format::Format;
use crate::source::{Source, SourceReader};

struct Folder {
    data_offset: u64,
    blocks: usize,
    method: u16,
}

pub struct CabReader {
    source: Source,
    folders: Vec<Folder>,
    data_reserve: u8,
    /// Start of each file in its unpacked folder.
    offsets: Vec<u64>,
    entries: Vec<Entry>,
    info: ArchiveInfo,
}

fn u16_at(d: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([d[i], d[i + 1]])
}
fn u32_at(d: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(d[i..i + 4].try_into().unwrap())
}

fn take<const N: usize>(r: &mut SourceReader) -> Result<[u8; N]> {
    let mut buf = [0u8; N];
    r.read_exact(&mut buf).map_err(|_| Error::corrupt("the cabinet is cut short"))?;
    Ok(buf)
}

fn string(r: &mut SourceReader) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        match take::<1>(r)?[0] {
            0 => return Ok(out),
            b if out.len() < 1024 => out.push(b),
            _ => return Err(Error::corrupt("bad name in the cabinet")),
        }
    }
}

impl CabReader {
    pub fn open(source: Source) -> Result<Self> {
        let mut r = source.reader();
        let head = take::<36>(&mut r)?;
        let files_offset = u32_at(&head, 16) as u64;
        let (folder_count, file_count) = (u16_at(&head, 26), u16_at(&head, 28));
        let flags = u16_at(&head, 30);
        let (mut folder_reserve, mut data_reserve) = (0u8, 0u8);
        if flags & 4 != 0 {
            let sizes = take::<4>(&mut r)?;
            (folder_reserve, data_reserve) = (sizes[2], sizes[3]);
            r.seek(SeekFrom::Current(u16_at(&sizes, 0) as i64))?;
        }
        let mut warnings = Vec::new();
        for (bit, what) in [(1, "previous"), (2, "next")] {
            if flags & bit != 0 {
                let name = crate::names::decode(&string(&mut r)?);
                string(&mut r)?;
                warnings.push(format!("This cabinet belongs to a set; the {what} one is {name}"));
            }
        }
        let mut folders = Vec::new();
        for _ in 0..folder_count {
            let f = take::<8>(&mut r)?;
            r.seek(SeekFrom::Current(folder_reserve as i64))?;
            folders.push(Folder {
                data_offset: u32_at(&f, 0) as u64,
                blocks: u16_at(&f, 4) as usize,
                method: u16_at(&f, 6),
            });
        }
        r.seek(SeekFrom::Start(files_offset))?;
        let (mut entries, mut offsets) = (Vec::new(), Vec::new());
        for _ in 0..file_count {
            let f = take::<16>(&mut r)?;
            let name = string(&mut r)?;
            let attributes = u16_at(&f, 14);
            let name = if attributes & 0x80 != 0 {
                String::from_utf8_lossy(&name).into_owned()
            } else {
                crate::names::decode(&name)
            };
            // 0xFFFD.. mark files that continue from or into other cabinets.
            let folder = match u16_at(&f, 8) {
                0xfffd => 0,
                0xfffe | 0xffff => folders.len().saturating_sub(1),
                n => n as usize,
            };
            let method = folders.get(folder).map_or("?", |f| match f.method & 15 {
                0 => "Store",
                1 => "MSZIP",
                2 => "Quantum",
                3 => "LZX",
                _ => "?",
            });
            offsets.push(u32_at(&f, 4) as u64);
            entries.push(Entry {
                path: name.replace('\\', "/"),
                size: Some(u32_at(&f, 0) as u64),
                modified: crate::time::from_dos(u16_at(&f, 10), u16_at(&f, 12)),
                attributes: Some((attributes & 0x27) as u32),
                method: method.into(),
                group: folder,
                host: "Windows",
                ..Default::default()
            });
        }
        let info = ArchiveInfo {
            format: Format::Cab,
            description: "Microsoft Cabinet".into(),
            solid: entries.len() > folders.len(),
            volumes: 1,
            file_size: source.start() + source.len(),
            sfx_size: source.start(),
            warnings,
            ..Default::default()
        };
        Ok(CabReader { source, folders, data_reserve, offsets, entries, info })
    }
}

enum Method {
    Store,
    MsZip { window: Vec<u8> },
    Lzx(Box<lzxd::Lzxd>),
}

/// The unpacked bytes of one folder.
struct FolderReader {
    source: SourceReader,
    reserve: u8,
    blocks: usize,
    method: Method,
    out: Vec<u8>,
    pos: usize,
}

impl FolderReader {
    fn new(cab: &CabReader, folder: &Folder) -> Result<Self> {
        let method = match folder.method & 15 {
            0 => Method::Store,
            1 => Method::MsZip { window: Vec::new() },
            3 => {
                use lzxd::WindowSize::*;
                let size = match folder.method >> 8 & 31 {
                    15 => KB32,
                    16 => KB64,
                    17 => KB128,
                    18 => KB256,
                    19 => KB512,
                    20 => MB1,
                    21 => MB2,
                    _ => return Err(Error::corrupt("bad LZX window size")),
                };
                Method::Lzx(Box::new(lzxd::Lzxd::new(size)))
            }
            2 => return Err(Error::unsupported("Quantum compression in CAB files is not supported")),
            _ => return Err(Error::corrupt("unknown CAB compression")),
        };
        let mut source = cab.source.reader();
        source.seek(SeekFrom::Start(folder.data_offset))?;
        Ok(FolderReader { source, reserve: cab.data_reserve, blocks: folder.blocks, method, out: Vec::new(), pos: 0 })
    }

    fn next_block(&mut self) -> Result<bool> {
        if self.blocks == 0 {
            return Ok(false);
        }
        self.blocks -= 1;
        let head = take::<8>(&mut self.source)?;
        let mut reserve = vec![0u8; self.reserve as usize];
        self.source.read_exact(&mut reserve)?;
        let (packed, unpacked) = (u16_at(&head, 4) as usize, u16_at(&head, 6) as usize);
        let mut data = vec![0u8; packed];
        self.source.read_exact(&mut data).map_err(|_| Error::corrupt("the cabinet is cut short"))?;
        let stored = u32_at(&head, 0);
        if stored != 0 && stored != checksum(&head[4..8], &reserve, &data) {
            return Err(Error::Checksum);
        }
        if unpacked == 0 {
            return Err(Error::MissingVolume("the next cabinet of the set".into()));
        }
        self.pos = 0;
        match &mut self.method {
            Method::Store => self.out = data,
            Method::MsZip { window } => {
                if !data.starts_with(b"CK") {
                    return Err(Error::corrupt("bad MSZIP block"));
                }
                let mut inflate = flate2::Decompress::new(false);
                if !window.is_empty() {
                    inflate.set_dictionary(window).map_err(|e| Error::corrupt(e.to_string()))?;
                }
                let mut out = Vec::with_capacity(unpacked);
                inflate
                    .decompress_vec(&data[2..], &mut out, flate2::FlushDecompress::Finish)
                    .map_err(|e| Error::corrupt(e.to_string()))?;
                window.extend_from_slice(&out);
                let extra = window.len().saturating_sub(32768);
                window.drain(..extra);
                self.out = out;
            }
            Method::Lzx(lzx) => {
                let out = lzx.decompress_next(&mut data, unpacked).map_err(|e| Error::corrupt(e.to_string()))?;
                self.out = out.to_vec();
            }
        }
        if self.out.len() != unpacked {
            return Err(Error::corrupt("a block unpacked to the wrong size"));
        }
        Ok(true)
    }
}

fn checksum(sizes: &[u8], reserve: &[u8], data: &[u8]) -> u32 {
    let xor = |seed: u32, bytes: &[u8]| {
        let (words, rest) = bytes.as_chunks::<4>();
        let sum = words.iter().fold(seed, |s, w| s ^ u32::from_le_bytes(*w));
        // The odd bytes count from the most significant down.
        sum ^ rest.iter().fold(0u32, |s, &b| s << 8 | b as u32)
    };
    let sum = xor(0, data);
    let mut head = sizes.to_vec();
    head.extend_from_slice(reserve);
    xor(sum, &head)
}

impl Read for FolderReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.pos == self.out.len() {
            if !self.next_block()? {
                return Ok(0);
            }
        }
        let n = out.len().min(self.out.len() - self.pos);
        out[..n].copy_from_slice(&self.out[self.pos..][..n]);
        self.pos += n;
        Ok(n)
    }
}

impl ArchiveReader for CabReader {
    fn info(&self) -> &ArchiveInfo {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn read(&mut self, wanted: &HashSet<usize>, sink: &mut dyn Sink, control: &Control) -> Result<()> {
        for (number, folder) in self.folders.iter().enumerate() {
            let mut mine: Vec<usize> = wanted.iter().copied().filter(|&i| self.entries[i].group == number).collect();
            mine.sort_unstable_by_key(|&i| self.offsets[i]);
            if mine.is_empty() {
                continue;
            }
            let mut reader = FolderReader::new(self, folder);
            let mut at = 0u64;
            for index in mine {
                let entry = &self.entries[index];
                if !sink.begin(index, entry)? {
                    sink.end(index, entry, Ok(()))?;
                    continue;
                }
                let outcome = match &mut reader {
                    Err(e) => Err(Error::other(e.to_string())),
                    // Files that overlap an earlier one need the folder decoded again.
                    Ok(_) if self.offsets[index] < at => Err(Error::unsupported("overlapping files in a cabinet")),
                    Ok(r) => {
                        let gap = self.offsets[index] - at;
                        let size = entry.size.unwrap_or(0);
                        match std::io::copy(&mut r.by_ref().take(gap), &mut std::io::sink()) {
                            Err(e) => Err(super::read_error(e)),
                            Ok(_) => {
                                at += gap + size;
                                let mut data = super::Verify::new(r.by_ref(), None, Some(size));
                                pump(&mut data, sink, control)?
                            }
                        }
                    }
                };
                sink.end(index, entry, outcome)?;
            }
        }
        Ok(())
    }
}
