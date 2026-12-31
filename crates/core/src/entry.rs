use std::time::SystemTime;

use crate::format::Format;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// Symbolic link or junction, with its target as stored.
    Symbolic(String),
    /// Hard link to another entry of the archive.
    Hard(String),
    /// The data is identical to another entry of the archive (RAR5 `-oi`).
    Copy(String),
}

/// One file or folder in an archive.
#[derive(Clone, Debug, Default)]
pub struct Entry {
    /// `/`-separated, without a trailing slash. As stored: not safe to use as a path.
    pub path: String,
    /// The stored name as bytes, when they aren't UTF-8 and `path` could only guess at them.
    /// Unix systems can create such names as they are.
    pub raw_path: Option<Vec<u8>>,
    pub is_dir: bool,
    /// Unknown for some single-file streams.
    pub size: Option<u64>,
    pub packed: Option<u64>,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub crc32: Option<u32>,
    pub hash: Option<String>,
    pub encrypted: bool,
    pub method: String,
    /// Windows `FILE_ATTRIBUTE_*` bits.
    pub attributes: Option<u32>,
    /// Unix `st_mode`.
    pub mode: Option<u32>,
    pub link: Option<Link>,
    pub comment: Option<String>,
    pub host: &'static str,
    /// Entries with the same group must be decoded together, in order.
    pub group: usize,
}

impl Entry {
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
    pub fn parent(&self) -> &str {
        self.path.rsplit_once('/').map_or("", |(p, _)| p)
    }
    /// Packed size as a percentage of the original, the way WinRAR shows it.
    pub fn ratio(&self) -> Option<u64> {
        let (size, packed) = (self.size?, self.packed?);
        (size > 0).then(|| packed * 100 / size)
    }
    /// `ls -l` or DOS style attributes.
    pub fn attributes_text(&self) -> String {
        if let Some(mode) = self.mode.filter(|m| *m != 0) {
            let mut s = String::with_capacity(10);
            s.push(match () {
                _ if matches!(self.link, Some(Link::Symbolic(_))) => 'l',
                _ if self.is_dir => 'd',
                _ => '-',
            });
            for shift in [6, 3, 0] {
                for (bit, c) in [(4, 'r'), (2, 'w'), (1, 'x')] {
                    s.push(if mode >> shift & bit != 0 { c } else { '-' });
                }
            }
            return s;
        }
        let a = self.attributes.unwrap_or(if self.is_dir { 0x10 } else { 0 });
        [(0x2000, 'I'), (0x800, 'C'), (0x20, 'A'), (0x10, 'D'), (0x4, 'S'), (0x2, 'H'), (0x1, 'R')]
            .iter()
            .map(|&(bit, c)| if a & bit != 0 { c } else { '.' })
            .collect()
    }
}

/// Properties of the archive as a whole.
#[derive(Clone, Debug, Default)]
pub struct ArchiveInfo {
    pub format: Format,
    /// More specific than `format`, such as "RAR 5" or "TAR + zstd".
    pub description: String,
    pub comment: Option<String>,
    pub solid: bool,
    pub encrypted_names: bool,
    pub locked: bool,
    pub recovery_record: bool,
    pub volumes: usize,
    /// Size of all volumes.
    pub file_size: u64,
    /// Size of a self-extracting module before the archive.
    pub sfx_size: u64,
    /// Problems that didn't stop the archive from opening.
    pub warnings: Vec<String>,
}
