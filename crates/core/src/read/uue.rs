//! UUEncoded and Base64 text, as once posted to mailing lists.

use std::collections::HashSet;

use super::{ArchiveReader, Sink, feed};
use crate::control::Control;
use crate::entry::{ArchiveInfo, Entry};
use crate::error::{Error, Result};
use crate::format::Format;
use crate::source::Source;

pub struct UueReader {
    files: Vec<Vec<u8>>,
    damaged: Vec<bool>,
    entries: Vec<Entry>,
    info: ArchiveInfo,
}

fn begin(line: &str) -> Option<(u32, String, bool)> {
    let (rest, base64) = match line.strip_prefix("begin ") {
        Some(r) => (r, false),
        None => (line.strip_prefix("begin-base64 ")?, true),
    };
    let (mode, name) = rest.split_once(' ')?;
    let mode = (mode.len() == 3 || mode.len() == 4).then(|| u32::from_str_radix(mode, 8).ok())??;
    (!name.trim().is_empty()).then(|| (mode, name.trim().to_string(), base64))
}

pub fn is_uue(head: &[u8]) -> bool {
    let text = String::from_utf8_lossy(&head[..head.len().min(16384)]);
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if let Some((_, _, base64)) = begin(line) {
            return lines.next().is_some_and(|l| {
                let l = l.trim_end();
                if base64 { !l.is_empty() } else { l == "`" || l.is_empty() || decode_line(l.as_bytes()).is_some() }
            });
        }
    }
    false
}

fn decode_line(line: &[u8]) -> Option<Vec<u8>> {
    let value = |b: u8| (32..=96).contains(&b).then(|| (b - 32) & 63);
    let len = value(*line.first()?)? as usize;
    let mut out = Vec::with_capacity(len + 2);
    // Mail systems strip trailing spaces, which stand for zeros.
    let mut chars = line[1..].iter().copied().chain(std::iter::repeat(b' '));
    if line.len() > 1 + len.div_ceil(3) * 4 + 1 {
        return None;
    }
    while out.len() < len {
        let mut group = 0u32;
        for _ in 0..4 {
            group = group << 6 | value(chars.next()?)? as u32;
        }
        out.extend_from_slice(&group.to_be_bytes()[1..]);
    }
    out.truncate(len);
    Some(out)
}

fn decode_base64(line: &str, out: &mut Vec<u8>) -> bool {
    let (mut group, mut bits) = (0u32, 0);
    for b in line.bytes().take_while(|&b| b != b'=') {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return false,
        };
        group = group << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((group >> bits) as u8);
        }
    }
    true
}

pub fn open(source: Source) -> Result<UueReader> {
    if source.len() > 1 << 30 {
        return Err(Error::unsupported("UUE files over 1 GB are not supported"));
    }
    let data = source.read_at(0, source.len() as usize)?;
    let text = String::from_utf8_lossy(&data);
    let mut this = UueReader {
        files: Vec::new(),
        damaged: Vec::new(),
        entries: Vec::new(),
        info: ArchiveInfo {
            format: Format::Uue,
            description: "UUEncoded text".into(),
            volumes: 1,
            file_size: source.len(),
            ..Default::default()
        },
    };
    let mut current: Option<bool> = None;
    for line in text.lines() {
        if let Some((mode, name, base64)) = begin(line) {
            current = Some(base64);
            this.files.push(Vec::new());
            this.damaged.push(true);
            this.entries.push(Entry {
                path: name.replace('\\', "/"),
                mode: Some(mode),
                method: if base64 { "Base64" } else { "UUE" }.into(),
                group: this.entries.len(),
                ..Default::default()
            });
            continue;
        }
        let Some(base64) = current else { continue };
        let line = line.trim_end();
        if line == if base64 { "====" } else { "end" } {
            *this.damaged.last_mut().unwrap() = false;
            current = None;
            continue;
        }
        let out = this.files.last_mut().unwrap();
        if base64 {
            decode_base64(line, out);
        } else if let Some(bytes) = decode_line(line.as_bytes()) {
            out.extend(bytes);
        }
    }
    for (entry, file) in this.entries.iter_mut().zip(&this.files) {
        entry.size = Some(file.len() as u64);
        entry.packed = Some(file.len() as u64 * 4 / 3);
    }
    Ok(this)
}

impl ArchiveReader for UueReader {
    fn info(&self) -> &ArchiveInfo {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn read(&mut self, wanted: &HashSet<usize>, sink: &mut dyn Sink, control: &Control) -> Result<()> {
        for index in 0..self.files.len() {
            if wanted.contains(&index) {
                feed(index, &self.entries[index], sink, control, || {
                    if self.damaged[index] {
                        return Err(Error::corrupt("the text ends before the file does"));
                    }
                    Ok(Box::new(std::io::Cursor::new(self.files[index].clone())))
                })?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_uue_and_base64() {
        let text = "Hello!\nbegin 644 cat.txt\n#0V%T\n`\nend\nbegin-base64 644 b.txt\nQ2F0cw==\n====\n";
        assert!(is_uue(text.as_bytes()));
        let r = open(Source::memory(text.as_bytes().to_vec())).unwrap();
        assert_eq!(r.files, [b"Cat".to_vec(), b"Cats".to_vec()]);
        assert_eq!(r.damaged, [false, false]);
        assert!(!is_uue(b"begin with a story\nof text"));
    }
}
