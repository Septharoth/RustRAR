//! Single compressed files: gz, bz2, xz, lzma, zst, lz4, lz, Z.

use std::collections::HashSet;
use std::io::{self, Read};
use std::path::Path;

use super::{ArchiveReader, Sink, feed};
use crate::control::Control;
use crate::entry::{ArchiveInfo, Entry};
use crate::error::{Error, Result};
use crate::format::{Codec, Format};
use crate::source::{Source, SourceReader};

pub fn decoder(codec: Codec, source: SourceReader) -> Result<Box<dyn Read>> {
    let buffered = io::BufReader::with_capacity(1 << 16, source.clone());
    Ok(match codec {
        Codec::Gzip => Box::new(flate2::bufread::MultiGzDecoder::new(buffered)),
        Codec::Bzip2 => Box::new(bzip2::bufread::MultiBzDecoder::new(buffered)),
        Codec::Xz => Box::new(lzma_rust2::XzReader::new(source, true)),
        Codec::Lzma => {
            Box::new(lzma_rust2::LzmaReader::new_mem_limit(source, u32::MAX, None).map_err(super::read_error)?)
        }
        Codec::Zstd => {
            let mut d = zstd::stream::read::Decoder::with_buffer(buffered)?;
            d.window_log_max(31)?;
            Box::new(d)
        }
        Codec::Lz4 => Box::new(Lz4Frames { inner: Some(lz4_flex::frame::FrameDecoder::new(buffered)) }),
        Codec::Lzip => Box::new(lzma_rust2::LzipReader::new(source)),
        Codec::Lzw => Box::new(LzwReader::new(buffered)?),
    })
}

/// Reads concatenated LZ4 frames, which the decoder stops between.
struct Lz4Frames {
    inner: Option<lz4_flex::frame::FrameDecoder<io::BufReader<SourceReader>>>,
}
impl Read for Lz4Frames {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        use io::BufRead;
        if out.is_empty() {
            return Ok(0);
        }
        while let Some(decoder) = &mut self.inner {
            let n = decoder.read(out)?;
            if n > 0 {
                return Ok(n);
            }
            let mut source = self.inner.take().unwrap().into_inner();
            if !source.fill_buf()?.is_empty() {
                self.inner = Some(lz4_flex::frame::FrameDecoder::new(source));
            }
        }
        Ok(0)
    }
}

pub struct StreamReader {
    codec: Codec,
    source: Source,
    entries: Vec<Entry>,
    info: ArchiveInfo,
}

impl StreamReader {
    pub fn open(codec: Codec, source: Source, path: &Path) -> Result<Self> {
        let mut name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        name = match ext.as_str() {
            "tgz" | "tbz2" | "tbz" | "txz" | "tzst" | "tlz" => format!("{}.tar", &name[..name.len() - ext.len() - 1]),
            "gz" | "bz2" | "xz" | "zst" | "lz4" | "lz" | "lzma" | "z" => name[..name.len() - ext.len() - 1].to_string(),
            _ => format!("{name}.unpacked"),
        };
        if name.is_empty() {
            name = "data".into();
        }
        let mut entry = Entry {
            packed: Some(source.len()),
            method: codec.name().into(),
            modified: path.metadata().and_then(|m| m.modified()).ok(),
            ..Default::default()
        };
        match codec {
            Codec::Gzip => {
                let decoder = flate2::read::GzDecoder::new(source.reader());
                if let Some(header) = decoder.header() {
                    if let Some(stored) = header.filename() {
                        // Only the last component: the field is a plain file name.
                        let stored = crate::names::decode(stored);
                        if let Some(base) = stored.rsplit(['/', '\\']).next().filter(|n| !n.is_empty()) {
                            name = base.to_string();
                        }
                    }
                    if header.mtime() != 0 {
                        entry.modified = crate::time::from_unix(header.mtime() as i64, 0);
                    }
                }
                // The size field is modulo 4 GB and covers the last member only, so it is a
                // hint; it must at least be plausible.
                if source.len() >= 18 {
                    let tail = source.read_at(source.len() - 4, 4)?;
                    let size = u32::from_le_bytes(tail.try_into().unwrap()) as u64;
                    entry.size = (size * 1000 >= source.len() && source.len() < 1 << 30).then_some(size);
                }
            }
            Codec::Xz => {
                entry.size = lzma_rust2::xz_uncompressed_size(&mut source.reader()).ok();
            }
            Codec::Zstd => {
                let head = source.read_at(0, 18)?;
                entry.size = zstd::zstd_safe::get_frame_content_size(&head).ok().flatten();
            }
            _ => {}
        }
        entry.path = name;
        let info = ArchiveInfo {
            format: Format::Stream(codec),
            description: codec.name().into(),
            volumes: source.volumes(),
            file_size: source.len(),
            ..Default::default()
        };
        Ok(StreamReader { codec, source, entries: vec![entry], info })
    }
}

impl ArchiveReader for StreamReader {
    fn info(&self) -> &ArchiveInfo {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn read(&mut self, wanted: &HashSet<usize>, sink: &mut dyn Sink, control: &Control) -> Result<()> {
        if !wanted.contains(&0) {
            return Ok(());
        }
        feed(0, &self.entries[0], sink, control, || decoder(self.codec, self.source.reader()))
    }
}

/// Decoder for Unix `compress`.
struct LzwReader<R> {
    inner: R,
    block_mode: bool,
    max_bits: u32,
    bits: u32,
    buffer: Vec<u8>,
    /// Bit position in `buffer`, and bits it holds.
    position: usize,
    available: usize,
    prefix: Vec<u16>,
    suffix: Vec<u8>,
    previous: Option<usize>,
    first: u8,
    stack: Vec<u8>,
    done: bool,
}

impl<R: Read> LzwReader<R> {
    fn new(mut inner: R) -> Result<Self> {
        let mut header = [0u8; 3];
        inner.read_exact(&mut header)?;
        let max_bits = (header[2] & 0x1f) as u32;
        if !(9..=16).contains(&max_bits) {
            return Err(Error::corrupt("bad .Z header"));
        }
        let block_mode = header[2] & 0x80 != 0;
        let mut reader = LzwReader {
            inner,
            block_mode,
            max_bits,
            bits: 9,
            buffer: Vec::new(),
            position: 0,
            available: 0,
            prefix: vec![0; 256],
            suffix: (0..=255).collect(),
            previous: None,
            first: 0,
            stack: Vec::new(),
            done: false,
        };
        if block_mode {
            reader.prefix.push(0);
            reader.suffix.push(0);
        }
        Ok(reader)
    }

    /// Codes come in groups of eight; a group is dropped whole when the code size changes.
    fn next_code(&mut self) -> io::Result<Option<usize>> {
        if self.position + self.bits as usize > self.available {
            self.buffer.clear();
            (&mut self.inner).take(self.bits as u64).read_to_end(&mut self.buffer)?;
            self.position = 0;
            self.available = self.buffer.len() * 8;
            if self.available < self.bits as usize {
                return Ok(None);
            }
        }
        let mut code = 0;
        for i in 0..self.bits as usize {
            let p = self.position + i;
            code |= (self.buffer[p / 8] as usize >> (p % 8) & 1) << i;
        }
        self.position += self.bits as usize;
        Ok(Some(code))
    }

    fn restart_group(&mut self) {
        self.position = 0;
        self.available = 0;
    }

    fn decode(&mut self) -> io::Result<()> {
        while self.stack.is_empty() {
            // Grow as soon as the next code wouldn't fit.
            if self.prefix.len() > (1 << self.bits) - 1 && self.bits < self.max_bits {
                if self.prefix.len() == 1 << self.bits {
                    self.bits += 1;
                    self.restart_group();
                }
            }
            let Some(code) = self.next_code()? else {
                self.done = true;
                return Ok(());
            };
            if self.block_mode && code == 256 {
                self.prefix.truncate(257);
                self.suffix.truncate(257);
                self.bits = 9;
                self.restart_group();
                self.previous = None;
                continue;
            }
            let Some(previous) = self.previous else {
                if code > 255 {
                    return Err(Error::corrupt("bad LZW code").into());
                }
                self.first = code as u8;
                self.stack.push(code as u8);
                self.previous = Some(code);
                continue;
            };
            let mut walk = code;
            if code >= self.prefix.len() {
                if code > self.prefix.len() {
                    return Err(Error::corrupt("bad LZW code").into());
                }
                self.stack.push(self.first);
                walk = previous;
            }
            while walk > 255 {
                self.stack.push(self.suffix[walk]);
                walk = self.prefix[walk] as usize;
            }
            self.first = walk as u8;
            self.stack.push(self.first);
            if self.prefix.len() < 1 << self.max_bits {
                self.prefix.push(previous as u16);
                self.suffix.push(self.first);
            }
            self.previous = Some(code);
        }
        Ok(())
    }
}

impl<R: Read> Read for LzwReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        while n < out.len() {
            if self.stack.is_empty() {
                if self.done {
                    break;
                }
                self.decode()?;
                continue;
            }
            out[n] = self.stack.pop().unwrap();
            n += 1;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plain `compress` encoder, to check the decoder against.
    fn compress(data: &[u8], max_bits: u32) -> Vec<u8> {
        use std::collections::HashMap;
        let mut out = vec![0x1f, 0x9d, 0x80 | max_bits as u8];
        let mut dictionary: HashMap<(usize, u8), usize> = HashMap::new();
        let (mut next, mut bits) = (257usize, 9u32);
        let mut group: Vec<usize> = Vec::new();
        let flush = |group: &mut Vec<usize>, bits: u32, pad: bool, out: &mut Vec<u8>| {
            let mut bytes = vec![0u8; bits as usize];
            for (i, code) in group.iter().enumerate() {
                for b in 0..bits as usize {
                    let p = i * bits as usize + b;
                    bytes[p / 8] |= ((code >> b & 1) as u8) << (p % 8);
                }
            }
            if !pad {
                bytes.truncate((group.len() * bits as usize).div_ceil(8));
            }
            out.extend(bytes);
            group.clear();
        };
        let mut current = data[0] as usize;
        let emit = |code: usize, group: &mut Vec<usize>, bits: u32, out: &mut Vec<u8>| {
            group.push(code);
            if group.len() == 8 {
                flush(group, bits, true, out);
            }
        };
        for &byte in &data[1..] {
            if let Some(&code) = dictionary.get(&(current, byte)) {
                current = code;
                continue;
            }
            emit(current, &mut group, bits, &mut out);
            if next < 1 << max_bits {
                dictionary.insert((current, byte), next);
                next += 1;
                // The decoder is one entry behind.
                if next - 1 == 1 << bits && bits < max_bits {
                    if !group.is_empty() {
                        while group.len() < 8 {
                            group.push(0);
                        }
                        let mut bytes = vec![0u8; bits as usize];
                        for (i, code) in group.iter().enumerate() {
                            for b in 0..bits as usize {
                                let p = i * bits as usize + b;
                                bytes[p / 8] |= ((code >> b & 1) as u8) << (p % 8);
                            }
                        }
                        out.extend(bytes);
                        group.clear();
                    }
                    bits += 1;
                }
            }
            current = byte as usize;
        }
        emit(current, &mut group, bits, &mut out);
        let mut bytes = vec![0u8; (group.len() * bits as usize).div_ceil(8)];
        for (i, code) in group.iter().enumerate() {
            for b in 0..bits as usize {
                let p = i * bits as usize + b;
                bytes[p / 8] |= ((code >> b & 1) as u8) << (p % 8);
            }
        }
        out.extend(bytes);
        out
    }

    #[test]
    fn lzw_round_trips() {
        let mut seed = 1u32;
        let data: Vec<u8> = (0..200_000)
            .map(|i| {
                seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                if i % 7 < 4 { b'a' + (i % 5) as u8 } else { (seed >> 16) as u8 & 31 }
            })
            .collect();
        for bits in [9, 12, 16] {
            let packed = compress(&data, bits);
            let mut out = Vec::new();
            LzwReader::new(&packed[..]).unwrap().read_to_end(&mut out).unwrap();
            assert!(out == data, "{bits} bits");
        }
    }
}
