//! ARJ.

use std::collections::HashSet;
use std::io::{self, Read, Seek, SeekFrom};

use delharc::decode::{Decoder, Lh7Decoder};

use super::{ArchiveReader, Sink, Verify, feed};
use crate::control::Control;
use crate::entry::{ArchiveInfo, Entry};
use crate::error::{Error, Result};
use crate::format::Format;
use crate::source::{Source, SourceReader};

const GARBLED: u8 = 1;

/// Checks the header CRC as well: the two-byte signature alone proves nothing.
pub fn is_arj(head: &[u8]) -> bool {
    if head.len() < 12 || !head.starts_with(&[0x60, 0xea]) {
        return false;
    }
    let size = u16::from_le_bytes([head[2], head[3]]) as usize;
    (30..=2600).contains(&size)
        && head.len() >= size + 8
        && crc32fast::hash(&head[4..4 + size]) == u32::from_le_bytes(head[4 + size..8 + size].try_into().unwrap())
}

pub struct ArjReader {
    source: Source,
    offsets: Vec<u64>,
    methods: Vec<u8>,
    /// Added to each password byte of a garbled file.
    modifiers: Vec<u8>,
    entries: Vec<Entry>,
    info: ArchiveInfo,
    password: Option<Vec<u8>>,
}

/// Reads one header; `None` at the end mark.
fn header(r: &mut SourceReader) -> Result<Option<Vec<u8>>> {
    let bad = |_| Error::corrupt("unexpected end of the ARJ archive");
    let mut start = [0u8; 4];
    r.read_exact(&mut start).map_err(bad)?;
    if start[..2] != [0x60, 0xea] {
        return Err(Error::corrupt("bad ARJ header"));
    }
    let size = u16::from_le_bytes([start[2], start[3]]) as usize;
    if size == 0 {
        return Ok(None);
    }
    let mut data = vec![0u8; size + 4];
    r.read_exact(&mut data).map_err(bad)?;
    let crc = u32::from_le_bytes(data[size..].try_into().unwrap());
    data.truncate(size);
    if size < 30 || crc32fast::hash(&data) != crc {
        return Err(Error::corrupt("bad ARJ header checksum"));
    }
    // Extended headers: skip them.
    loop {
        let mut len = [0u8; 2];
        r.read_exact(&mut len).map_err(bad)?;
        match u16::from_le_bytes(len) {
            0 => return Ok(Some(data)),
            n => r.seek(SeekFrom::Current(n as i64 + 4))?,
        };
    }
}

fn strings(header: &[u8]) -> (String, String) {
    let mut parts = header.get(header[0] as usize..).unwrap_or(&[]).split(|&b| b == 0);
    let mut next = || crate::names::decode(parts.next().unwrap_or(&[]));
    (next(), next())
}

impl ArjReader {
    pub fn open(source: Source) -> Result<Self> {
        let mut r = source.reader();
        let main = header(&mut r)?.ok_or(Error::NotArchive)?;
        let (_, comment) = strings(&main);
        let mut this = ArjReader {
            offsets: Vec::new(),
            methods: Vec::new(),
            modifiers: Vec::new(),
            entries: Vec::new(),
            info: ArchiveInfo {
                format: Format::Arj,
                description: "ARJ".into(),
                comment: (!comment.is_empty()).then_some(comment),
                volumes: 1,
                file_size: source.start() + source.len(),
                sfx_size: source.start(),
                ..Default::default()
            },
            password: None,
            source,
        };
        loop {
            let h = match header(&mut r) {
                Ok(Some(h)) => h,
                Ok(None) => break,
                Err(e) => {
                    this.info.warnings.push(e.to_string());
                    break;
                }
            };
            let u32_at = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
            let u16_at = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]);
            let (name, comment) = strings(&h);
            let (os, flags, method, kind) = (h[3], h[4], h[5], h[6]);
            let packed = u32_at(12) as u64;
            this.offsets.push(r.stream_position()?);
            this.methods.push(method);
            this.modifiers.push(h[7]);
            this.entries.push(Entry {
                path: name.replace('\\', "/").trim_matches('/').to_string(),
                is_dir: kind == 3,
                size: Some(u32_at(16) as u64),
                packed: Some(packed),
                modified: crate::time::from_dos(u16_at(10), u16_at(8)),
                crc32: Some(u32_at(20)),
                encrypted: flags & GARBLED != 0,
                method: format!("m{method}"),
                attributes: matches!(os, 0 | 11).then_some(u16_at(26) as u32 & 0x3f),
                mode: (os == 2).then_some(u16_at(26) as u32),
                comment: (!comment.is_empty()).then_some(comment),
                group: this.entries.len(),
                host: match os {
                    0 => "MS DOS",
                    2 => "Unix",
                    11 => "Windows",
                    _ => "",
                },
                ..Default::default()
            });
            r.seek(SeekFrom::Current(packed as i64))?;
        }
        Ok(this)
    }
}

struct Ungarble<R> {
    inner: R,
    key: Vec<u8>,
    pos: usize,
}
impl<R: Read> Read for Ungarble<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(out)?;
        for b in &mut out[..n] {
            *b ^= self.key[self.pos % self.key.len()];
            self.pos += 1;
        }
        Ok(n)
    }
}

/// Methods 1 to 3 are LZH's `-lh6-` with a smaller window, which the `-lh7-` decoder reads too.
struct Lh<R> {
    decoder: Lh7Decoder<R>,
    left: u64,
}
impl<R: Read> Read for Lh<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.left.min(out.len() as u64) as usize;
        if n > 0 {
            self.decoder.fill_buffer(&mut out[..n]).map_err(|e| Error::corrupt(e.to_string()))?;
            self.left -= n as u64;
        }
        Ok(n)
    }
}

/// Method 4: LZ77 with fixed variable-length codes.
fn decode_fastest(mut data: impl Read, size: usize) -> Result<Vec<u8>> {
    let mut packed = Vec::new();
    data.read_to_end(&mut packed)?;
    let mut pos = 0usize;
    let mut bit = || -> Result<usize> {
        let byte = packed.get(pos / 8).ok_or_else(|| Error::corrupt("unexpected end of data"))?;
        let b = byte >> (7 - pos % 8) & 1;
        pos += 1;
        Ok(b as usize)
    };
    // A unary prefix picks how many bits follow.
    let mut number = |from: u32, to: u32| -> Result<usize> {
        let (mut base, mut width) = (0usize, from);
        while width < to && bit()? == 1 {
            base += 1 << width;
            width += 1;
        }
        let mut value = 0;
        for _ in 0..width {
            value = value << 1 | bit()?;
        }
        Ok(base + value)
    };
    let mut out = Vec::with_capacity(size.min(1 << 24));
    while out.len() < size {
        let len = number(0, 7)?;
        if len == 0 {
            // An eight-bit literal: a fixed-width number.
            out.push(number(8, 8)? as u8);
        } else {
            let distance = number(9, 13)? + 1;
            if distance > out.len() {
                return Err(Error::corrupt("bad match distance"));
            }
            for _ in 0..len + 2 {
                out.push(out[out.len() - distance]);
            }
        }
    }
    out.truncate(size);
    Ok(out)
}

impl ArchiveReader for ArjReader {
    fn info(&self) -> &ArchiveInfo {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn set_password(&mut self, password: Option<&str>) {
        self.password = password.map(|p| p.as_bytes().to_vec());
    }
    fn read(&mut self, wanted: &HashSet<usize>, sink: &mut dyn Sink, control: &Control) -> Result<()> {
        let mut order: Vec<usize> = wanted.iter().copied().collect();
        order.sort_unstable();
        for index in order {
            let entry = &self.entries[index];
            feed(index, entry, sink, control, || {
                let mut source = self.source.reader();
                source.seek(SeekFrom::Start(self.offsets[index]))?;
                let mut data: Box<dyn Read> = Box::new(source.take(entry.packed.unwrap_or(0)));
                if entry.encrypted {
                    let password = self.password.as_ref().ok_or(Error::PasswordRequired)?;
                    let key = password.iter().map(|b| b.wrapping_add(self.modifiers[index])).collect();
                    data = Box::new(Ungarble { inner: data, key, pos: 0 });
                }
                let size = entry.size.unwrap_or(0);
                let data: Box<dyn Read> = match self.methods[index] {
                    0 => data,
                    1..=3 => Box::new(Lh { decoder: Lh7Decoder::new(data), left: size }),
                    4 => Box::new(io::Cursor::new(decode_fastest(data, size as usize)?)),
                    m => return Err(Error::unsupported(format!("ARJ method {m} is not supported"))),
                };
                Ok(Box::new(Verify::new(data, entry.crc32, Some(size))))
            })?;
        }
        Ok(())
    }
}
