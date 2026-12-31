//! Turning archived names into safe file names, and generating new ones.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

const RESERVED: &[&str] = &["con", "prn", "aux", "nul", "conin$", "conout$"];

/// Makes an archived path safe to create below a folder: never absolute, never above it, and
/// valid on this system. `None` when nothing is left.
pub fn safe_relative(path: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for (index, part) in path.split(['/', '\\']).enumerate() {
        // Also drops the drive of "C:/x".
        let drive = index == 0 && part.len() == 2 && part.ends_with(':');
        if part.is_empty() || part == "." || part == ".." || drive {
            continue;
        }
        out.push(safe_component(part));
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

pub fn safe_component(part: &str) -> String {
    if !cfg!(windows) {
        // A typed name may hold `/`; archived names are split there before.
        return part.replace(['\0', '/'], "_");
    }
    let mut name: String = part
        .chars()
        .map(|c| if c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\') { '_' } else { c })
        .collect();
    // Windows silently drops trailing dots and spaces, which would make names collide.
    let trimmed = name.trim_end_matches(['.', ' ']).len();
    if trimmed < name.len() {
        let extra = name.len() - trimmed;
        name.truncate(trimmed);
        name.extend(std::iter::repeat_n('_', extra));
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_lowercase();
    let numbered = stem.strip_prefix("com").or(stem.strip_prefix("lpt"));
    let device = numbered.is_some_and(|n| {
        let mut chars = n.chars();
        matches!((chars.next(), chars.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
    });
    if RESERVED.contains(&stem.as_str()) || device {
        name.insert(0, '_');
    }
    name
}

/// [`safe_relative`] for a name kept as bytes, on systems whose names are bytes.
#[cfg(unix)]
pub fn safe_relative_bytes(path: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut out = PathBuf::new();
    for (index, part) in path.split(|&b| b == b'/' || b == b'\\').enumerate() {
        let drive = index == 0 && part.len() == 2 && part[1] == b':';
        if part.is_empty() || part == b"." || part == b".." || drive {
            continue;
        }
        let part: Vec<u8> = part.iter().map(|&b| if b == 0 { b'_' } else { b }).collect();
        out.push(std::ffi::OsStr::from_bytes(&part));
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// A stored name without a leading `./` or a closing `/`, as [`crate::Entry::path`] has it.
pub fn trim_raw(mut bytes: &[u8]) -> &[u8] {
    while let Some(rest) = bytes.strip_prefix(b"./") {
        bytes = rest;
    }
    while let Some(rest) = bytes.strip_suffix(b"/") {
        bytes = rest;
    }
    bytes
}

/// `file.txt` → `file(1).txt`, the first that doesn't exist.
pub fn unused(path: &Path) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (1u64..)
        .map(|n| path.with_file_name(format!("{stem}({n}){ext}")))
        .find(|p| p.symlink_metadata().is_err())
        .unwrap()
}

/// Name for the folder an archive unpacks to: without `.tar.gz`, `.part1.rar`, `.7z.001`.
pub fn archive_stem(path: &Path) -> String {
    let mut name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut strip = |test: &dyn Fn(&str) -> bool| {
        if let Some((stem, ext)) = name.rsplit_once('.') {
            if !stem.is_empty() && test(&ext.to_lowercase()) {
                name = stem.to_string();
                return true;
            }
        }
        false
    };
    let numeric = |e: &str| e.len() >= 3 && e.bytes().all(|b| b.is_ascii_digit());
    strip(&numeric);
    strip(&|e| !numeric(e));
    strip(&|e| {
        e == "tar" || e.strip_prefix("part").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    });
    // `...zip` would give `..`: a folder of its own that is the one above.
    if name.trim_matches(['.', ' ']).is_empty() {
        return "archive".into();
    }
    name
}

/// Appends a date to an archive name the way `-ag` does: `backup` → `backup20261229170300`.
///
/// `Y` `M` `D` `H` `S` are date fields, an `M` after an `H` is minutes, `W` is the week, `A` the
/// day of the week, `E` the day of the year, `N` a counter; `{text}` is literal, and a leading
/// `+` puts the date before the name.
pub fn date_name(path: &Path, format: &str, now: SystemTime, exists: &dyn Fn(&Path) -> bool) -> PathBuf {
    let format = if format.is_empty() { "YYYYMMDDHHMMSS" } else { format };
    let (before, format) = match format.strip_prefix('+') {
        Some(rest) => (true, rest),
        None => (false, format),
    };
    let time = crate::time::local(now);
    let mut number = 1u64;
    loop {
        let mut text = String::new();
        let mut chars = format.chars().peekable();
        let mut after_hours = false;
        let mut counter = false;
        while let Some(c) = chars.next() {
            if c == '{' {
                text.extend(chars.by_ref().take_while(|&c| c != '}'));
                continue;
            }
            let mut run = 1;
            while chars.next_if(|n| n.eq_ignore_ascii_case(&c)).is_some() {
                run += 1;
            }
            let f = |s: &str| time.format(s).to_string();
            match c.to_ascii_uppercase() {
                'Y' => {
                    let year = f("%Y");
                    text += &year[year.len().saturating_sub(run)..];
                }
                'M' if after_hours => {
                    text += &f("%M");
                    after_hours = false;
                }
                'M' if run >= 3 => text += &f("%b"),
                'M' => text += &f("%m"),
                'D' => text += &f("%d"),
                'H' => {
                    text += &f("%H");
                    after_hours = true;
                }
                'I' => text += &f("%M"),
                'S' => text += &f("%S"),
                'W' => text += &f("%V"),
                'A' => text += &f("%u"),
                'E' => text += &f("%j"),
                'N' => {
                    counter = true;
                    text += &format!("{number:0run$}");
                }
                _ => text.extend(std::iter::repeat_n(c, run)),
            }
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let (stem, ext) = match crate::Target::from_path(path) {
            Some(t) if name.to_lowercase().ends_with(&format!(".{}", t.extension())) => {
                name.split_at(name.len() - t.extension().len() - 1)
            }
            _ => (name.as_str(), ""),
        };
        let name = if before { format!("{text}{stem}{ext}") } else { format!("{stem}{text}{ext}") };
        let candidate = path.with_file_name(name);
        if !counter || !exists(&candidate) {
            return candidate;
        }
        number += 1;
    }
}

/// Decodes a name of unknown encoding: UTF-8 if it is valid, else the system's DOS code page.
pub fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => crate::platform::decode_oem(bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_are_neutralised() {
        assert_eq!(safe_relative("../../etc/passwd"), Some(PathBuf::from("etc").join("passwd")));
        assert_eq!(safe_relative("/abs/x"), Some(PathBuf::from("abs").join("x")));
        assert_eq!(safe_relative("C:\\Windows\\x"), Some(PathBuf::from("Windows").join("x")));
        assert_eq!(safe_relative("..\\.."), None);
        assert_eq!(safe_relative("a/./b//c"), Some(PathBuf::from("a").join("b").join("c")));
    }
    #[cfg(unix)]
    #[test]
    fn names_as_bytes_stay_inside() {
        use std::os::unix::ffi::OsStrExt;
        let made = safe_relative_bytes(b"../a\xff/./b\\c").unwrap();
        assert_eq!(made.as_os_str().as_bytes(), b"a\xff/b/c");
        assert_eq!(safe_relative_bytes(b"/.."), None);
        assert_eq!(trim_raw(b"./x\xff/"), b"x\xff");
    }
    #[test]
    fn a_typed_name_stays_in_its_folder() {
        assert!(!safe_component("../x").contains('/'));
        assert!(!safe_component("a/b").contains('/'));
    }
    #[cfg(windows)]
    #[test]
    fn windows_names() {
        assert_eq!(safe_component("nul.txt"), "_nul.txt");
        assert_eq!(safe_component("COM1"), "_COM1");
        assert_eq!(safe_component("com10"), "com10");
        assert_eq!(safe_component("a:b"), "a_b");
        assert_eq!(safe_component("dots.."), "dots__");
        assert_eq!(safe_component("console.log"), "console.log");
    }
    #[test]
    fn stems() {
        for (name, stem) in [
            ("a.tar.gz", "a"), ("b.part01.rar", "b"), ("c.7z.001", "c"), ("d.zip", "d"), ("e.v1.2.zip", "e.v1.2"),
            ("noext", "noext"), ("...zip", "archive"), ("..zip", "archive"), ("...tar.gz", "archive"),
            ("...part1.rar", "archive"), ("...", "archive"), (".. .zip", "archive"),
        ] {
            assert_eq!(archive_stem(Path::new(name)), stem);
        }
    }
    #[test]
    fn dated_names() {
        let t = crate::time::parse_date("20240305070809").unwrap();
        let name = |f: &str| date_name(Path::new("b.tar.gz"), f, t, &|_| false);
        assert_eq!(name(""), Path::new("b20240305070809.tar.gz"));
        assert_eq!(name("-YY-MM{x}"), Path::new("b-24-03x.tar.gz"));
        assert_eq!(name("+HHMM_"), Path::new("0708_b.tar.gz"));
        let taken = |p: &Path| p == Path::new("b01.zip");
        assert_eq!(date_name(Path::new("b.zip"), "NN", t, &taken), Path::new("b02.zip"));
    }
}
