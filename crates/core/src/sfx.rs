//! Self-extracting archives: a module, the archive, its settings, and a footer to find them.

use std::io::Write;

use crate::error::Result;
use crate::format::Format;
use crate::source::Source;

const MAGIC: &[u8; 8] = b"RRSFX\x01\r\n";
const FOOTER: u64 = 8 + 8 + 4 + 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SfxOverwrite {
    #[default]
    Ask,
    Overwrite,
    Skip,
}

/// What the self-extracting module shows and does.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SfxConfig {
    pub title: String,
    pub text: String,
    /// Shown first, and has to be accepted.
    pub license: String,
    /// Suggested folder. `%VAR%` is expanded.
    pub path: String,
    /// Unpack to a temporary folder that is deleted once `run_after` ends.
    pub temporary: bool,
    /// Command to run in the destination afterwards.
    pub run_after: String,
    /// Don't show the start dialog.
    pub silent: bool,
    pub overwrite: SfxOverwrite,
}

impl SfxConfig {
    /// Reads a WinRAR SFX script, as given to `-z`: `Path=`, `Setup=`, `Title=`, `Text { … }`.
    pub fn parse_script(script: &str) -> SfxConfig {
        let mut config = SfxConfig::default();
        let mut lines = script.lines();
        while let Some(line) = lines.next() {
            let line = line.trim();
            if line.starts_with(';') {
                continue;
            }
            let block = |lines: &mut std::str::Lines| {
                let mut out = Vec::new();
                for l in lines.by_ref() {
                    match l.trim() {
                        "{" => {}
                        "}" => break,
                        _ => out.push(l),
                    }
                }
                out.join("\n")
            };
            let lower = line.to_ascii_lowercase();
            if lower == "text" {
                config.text = block(&mut lines);
                continue;
            }
            if lower.starts_with("license") {
                config.license = block(&mut lines);
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                if lower == "tempmode" {
                    config.temporary = true;
                }
                continue;
            };
            let value = value.trim().to_string();
            match key.trim().to_ascii_lowercase().as_str() {
                "title" => config.title = value,
                "path" => config.path = value,
                "setup" => config.run_after = value,
                "silent" => config.silent = value != "0",
                "tempmode" => config.temporary = true,
                "overwrite" => {
                    config.overwrite = match value.as_str() {
                        "1" => SfxOverwrite::Overwrite,
                        "2" => SfxOverwrite::Skip,
                        _ => SfxOverwrite::Ask,
                    }
                }
                _ => {}
            }
        }
        config
    }
}

/// Why self-extracting archives can't be made here.
pub const WINDOWS_ONLY: &str = "New self-extracting archives can be made on Windows only for now";

/// Finds a module next to the program: `rustrar-sfx` with a window, `rustrar-sfx-console` without.
pub fn module(name: Option<&str>, console: bool) -> Result<std::path::PathBuf> {
    if !cfg!(windows) {
        return Err(crate::error::Error::unsupported(WINDOWS_ONLY));
    }
    let extension = std::env::consts::EXE_SUFFIX;
    let default = if console { "rustrar-sfx-console" } else { "rustrar-sfx" };
    let file = match name {
        Some(n) if n.contains('.') => n.to_string(),
        Some(n) => format!("{n}{extension}"),
        None => format!("{default}{extension}"),
    };
    let direct = std::path::PathBuf::from(&file);
    if name.is_some() && direct.is_file() {
        return Ok(direct);
    }
    let beside = std::env::current_exe()?.with_file_name(&file);
    if beside.is_file() {
        return Ok(beside);
    }
    Err(crate::Error::other(format!("The self-extracting module {file} is not in the program folder")))
}

pub struct Embedded {
    pub offset: u64,
    pub len: u64,
    pub config: Option<SfxConfig>,
}

pub(crate) fn write_footer(out: &mut impl Write, offset: u64, len: u64, config: &SfxConfig) -> Result<()> {
    let config = serde_json::to_vec(config).expect("plain data");
    out.write_all(&config)?;
    out.write_all(&offset.to_le_bytes())?;
    out.write_all(&len.to_le_bytes())?;
    out.write_all(&(config.len() as u32).to_le_bytes())?;
    out.write_all(MAGIC)?;
    Ok(())
}

/// Finds an archive inside a self-extracting file, ours or another program's.
pub fn find(source: &Source) -> Result<Option<Embedded>> {
    if let Some(own) = find_own(source)? {
        return Ok(Some(own));
    }
    // A ZIP is found from its end, and may follow any amount of other data.
    let tail_len = source.len().min(22 + 0xffff);
    let tail = source.read_at(source.len() - tail_len, tail_len as usize)?;
    if let Some(at) = tail.windows(4).rposition(|w| w == b"PK\x05\x06") {
        if let Some(end) = tail.get(at..at + 22) {
            let field = |i: usize| u32::from_le_bytes(end[i..i + 4].try_into().unwrap()) as u64;
            let directory_end = source.len() - tail_len + at as u64;
            let start = directory_end.checked_sub(field(12)).and_then(|p| p.checked_sub(field(16)));
            if let Some(start) = start.filter(|&s| s > 0) {
                if source.read_at(start, 4)?.starts_with(b"PK") {
                    return Ok(Some(Embedded { offset: start, len: source.len() - start, config: None }));
                }
            }
        }
    }
    // Others start with a signature. Look for it only in executables, or any file that
    // happens to contain one would open as an archive.
    if !source.read_at(0, 2)?.starts_with(b"MZ") && !source.read_at(0, 4)?.starts_with(b"\x7fELF") {
        return Ok(None);
    }
    let scan = source.read_at(0, source.len().min(16 << 20) as usize)?;
    for at in 1..scan.len().saturating_sub(32) {
        let rest = &scan[at..];
        let hit = match rest[0] {
            b'7' => rest.starts_with(b"7z\xbc\xaf\x27\x1c") && {
                let stored = u32::from_le_bytes(rest[8..12].try_into().unwrap());
                crc32fast::hash(&rest[12..32]) == stored
            },
            b'R' => rest.starts_with(b"Rar!\x1a\x07\x00") || rest.starts_with(b"Rar!\x1a\x07\x01\x00"),
            b'M' => rest.starts_with(b"MSCF\0\0\0\0"),
            _ => false,
        };
        if hit && Format::detect(rest).is_some() {
            return Ok(Some(Embedded { offset: at as u64, len: source.len() - at as u64, config: None }));
        }
    }
    Ok(None)
}

/// Finds only what RustRAR made.
pub fn find_own(source: &Source) -> Result<Option<Embedded>> {
    let Some(footer_at) = source.len().checked_sub(FOOTER) else { return Ok(None) };
    let footer = source.read_at(footer_at, FOOTER as usize)?;
    if !footer.ends_with(MAGIC) {
        return Ok(None);
    }
    let offset = u64::from_le_bytes(footer[..8].try_into().unwrap());
    let len = u64::from_le_bytes(footer[8..16].try_into().unwrap());
    let config_len = u32::from_le_bytes(footer[16..20].try_into().unwrap()) as u64;
    if offset.checked_add(len).and_then(|e| e.checked_add(config_len)) != Some(footer_at) {
        return Ok(None);
    }
    let config = source.read_at(footer_at - config_len, config_len as usize)?;
    Ok(Some(Embedded { offset, len, config: serde_json::from_slice(&config).ok() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts() {
        let c = SfxConfig::parse_script(
            ";comment\nPath=%ProgramFiles%\\X\nSetup=run.exe /s\nSilent=1\nOverwrite=2\nTitle=Hi\nText\n{\na\nb\n}\nTempMode\n",
        );
        assert_eq!(c.path, "%ProgramFiles%\\X");
        assert_eq!(c.run_after, "run.exe /s");
        assert_eq!(c.text, "a\nb");
        assert!(c.silent && c.temporary);
        assert_eq!(c.overwrite, SfxOverwrite::Skip);
    }

    #[test]
    fn footer_round_trips() {
        let mut data = b"MZ module".to_vec();
        let start = data.len() as u64;
        data.extend_from_slice(b"archive!");
        let config = SfxConfig { title: "T".into(), ..Default::default() };
        write_footer(&mut data, start, 8, &config).unwrap();
        let found = find(&Source::memory(data)).unwrap().unwrap();
        assert_eq!((found.offset, found.len), (start, 8));
        assert_eq!(found.config, Some(config));
    }
}
