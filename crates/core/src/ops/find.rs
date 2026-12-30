//! Searching archives by name and by content.

use std::collections::HashSet;

use crate::control::Control;
use crate::entry::Entry;
use crate::error::{Error, Result};
use crate::read::{Archive, Sink};

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub text: String,
    pub case_sensitive: bool,
    /// `text` is bytes in hexadecimal.
    pub hex: bool,
    /// Also look for the text in UTF-16 and the system's code pages.
    pub all_encodings: bool,
}

#[derive(Clone, Debug)]
pub struct Match {
    pub index: usize,
    pub path: String,
    pub offset: u64,
    /// Printable text around the match.
    pub context: String,
}

struct Pattern {
    bytes: Vec<u8>,
    wide: bool,
}

impl Query {
    fn patterns(&self) -> Result<Vec<Pattern>> {
        if self.hex {
            let digits: Vec<u32> = self
                .text
                .chars()
                .filter(|c| !c.is_whitespace())
                .map(|c| c.to_digit(16).ok_or_else(|| Error::other("The hexadecimal string has other characters")))
                .collect::<Result<_>>()?;
            if digits.is_empty() || digits.len() % 2 != 0 {
                return Err(Error::other("The hexadecimal string must have two digits for each byte"));
            }
            let bytes = digits.chunks(2).map(|d| (d[0] * 16 + d[1]) as u8).collect();
            return Ok(vec![Pattern { bytes, wide: false }]);
        }
        if self.text.is_empty() {
            return Err(Error::other("Nothing to search for"));
        }
        let text = if self.case_sensitive { self.text.clone() } else { self.text.to_lowercase() };
        let mut out = vec![Pattern { bytes: text.clone().into_bytes(), wide: false }];
        if self.all_encodings {
            out.push(Pattern { bytes: text.encode_utf16().flat_map(u16::to_le_bytes).collect(), wide: true });
            let (ansi, _, lossy) = encoding_rs::WINDOWS_1252.encode(&text);
            if !lossy && ansi != text.as_bytes() {
                out.push(Pattern { bytes: ansi.into_owned(), wide: false });
            }
        }
        Ok(out)
    }
}

struct Searcher<'a> {
    patterns: Vec<Pattern>,
    fold: bool,
    overlap: usize,
    window: Vec<u8>,
    window_start: u64,
    /// One match per file is enough.
    found: bool,
    on_match: &'a mut dyn FnMut(Match),
    on_error: &'a mut dyn FnMut(&str, Error),
    index: usize,
    path: String,
    control: &'a Control,
}

impl Searcher<'_> {
    fn search(&mut self) {
        let folded;
        let hay: &[u8] = if self.fold {
            folded = self.window.to_ascii_lowercase();
            &folded
        } else {
            &self.window
        };
        for p in &self.patterns {
            if let Some(at) = find(hay, &p.bytes) {
                self.found = true;
                let from = at.saturating_sub(40);
                let to = (at + p.bytes.len() + 60).min(self.window.len());
                let around = &self.window[from..to];
                let text: String = if p.wide {
                    let around = &self.window[at - at.min(40) / 2 * 2..to];
                    let units: Vec<u16> = around.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                    String::from_utf16_lossy(&units)
                } else {
                    String::from_utf8_lossy(around).into_owned()
                };
                let context = text.chars().map(|c| if c.is_control() || c == '\u{fffd}' { ' ' } else { c }).collect();
                (self.on_match)(Match {
                    index: self.index,
                    path: self.path.clone(),
                    offset: self.window_start + at as u64,
                    context,
                });
                return;
            }
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    let mut from = 0;
    while let Some(at) = hay[from..].iter().position(|&b| b == first) {
        let at = from + at;
        if hay[at..].starts_with(needle) {
            return Some(at);
        }
        from = at + 1;
    }
    None
}

impl Sink for Searcher<'_> {
    fn begin(&mut self, index: usize, entry: &Entry) -> Result<bool> {
        self.window.clear();
        self.window_start = 0;
        self.found = false;
        self.index = index;
        self.path.clone_from(&entry.path);
        self.control.set_current(&entry.path);
        Ok(!entry.is_dir)
    }
    fn write(&mut self, data: &[u8]) -> Result<()> {
        if !self.found {
            let drop = self.window.len().saturating_sub(self.overlap);
            self.window.drain(..drop);
            self.window_start += drop as u64;
            self.window.extend_from_slice(data);
            self.search();
        }
        Ok(())
    }
    fn end(&mut self, _: usize, entry: &Entry, outcome: Result<()>) -> Result<()> {
        self.control.file_done();
        match outcome {
            Err(Error::Cancelled) => Err(Error::Cancelled),
            Err(e) => {
                (self.on_error)(&entry.path, e);
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }
}

/// Reports the first match in each of the `wanted` files.
pub fn search(
    archive: &mut Archive,
    wanted: &HashSet<usize>,
    query: &Query,
    control: &Control,
    on_match: &mut dyn FnMut(Match),
    on_error: &mut dyn FnMut(&str, Error),
) -> Result<()> {
    let patterns = query.patterns()?;
    let longest = patterns.iter().map(|p| p.bytes.len()).max().unwrap_or(1);
    let bytes = wanted.iter().filter_map(|&i| archive.entries()[i].size).sum();
    control.begin(wanted.len() as u64, bytes);
    let mut searcher = Searcher {
        patterns,
        fold: !query.case_sensitive && !query.hex,
        overlap: longest + 40,
        window: Vec::new(),
        window_start: 0,
        found: false,
        on_match,
        on_error,
        index: 0,
        path: String::new(),
        control,
    };
    archive.reader.read(wanted, &mut searcher, control)
}

/// Looks in a plain file. Returns the text around the first match.
pub fn search_file(path: &std::path::Path, query: &Query, control: &Control) -> Result<Option<String>> {
    use crate::error::PathContext;
    let mut context = None;
    let patterns = query.patterns()?;
    let overlap = patterns.iter().map(|p| p.bytes.len()).max().unwrap_or(1) + 40;
    let mut on_match = |m: Match| context = Some(m.context.trim().to_string());
    let mut searcher = Searcher {
        patterns,
        fold: !query.case_sensitive && !query.hex,
        overlap,
        window: Vec::new(),
        window_start: 0,
        found: false,
        on_match: &mut on_match,
        on_error: &mut |_, _| {},
        index: 0,
        path: String::new(),
        control,
    };
    let mut file = std::fs::File::open(path).at(path)?;
    let mut buf = vec![0u8; 256 << 10];
    while !searcher.found {
        control.check()?;
        let n = std::io::Read::read(&mut file, &mut buf).at(path)?;
        if n == 0 {
            break;
        }
        searcher.write(&buf[..n])?;
    }
    drop(searcher);
    Ok(context)
}
