//! RAR's command line syntax: `<command> -<switches> <archive> <files> <folder\>`.

use std::path::{Path, PathBuf};

use rustrar_core::format::Target;
use rustrar_core::ops::add::{AddMode, AddOptions, ArchiveTime, DeleteAfter};
use rustrar_core::ops::extract::{ExtractOptions, NameCase, Overwrite, Paths, Update};
use rustrar_core::ops::scan::{Recurse, ScanOptions, StorePaths};
use rustrar_core::write::Method;
use rustrar_core::{Error, Result, names, time};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryVolumes {
    Count(u32),
    Percent(u32),
}

#[derive(Debug, Default)]
pub struct Args {
    pub command: String,
    pub archive: Option<PathBuf>,
    pub files: Vec<String>,
    /// Folder to extract to.
    pub dest: Option<PathBuf>,
    pub add: AddOptions,
    pub scan: ScanOptions,
    pub extract: ExtractOptions,
    pub format: Option<Target>,
    pub password: Password,
    pub encrypt_names: bool,
    pub yes: bool,
    pub quiet: bool,
    pub no_file_names: bool,
    pub no_progress: bool,
    pub no_done: bool,
    /// `-c-`
    pub hide_comment: bool,
    pub errors_to_stderr: bool,
    pub error_log: Option<PathBuf>,
    pub comment_file: Option<PathBuf>,
    pub stdin_name: Option<String>,
    pub sfx: Option<Option<String>>,
    pub sfx_console: bool,
    pub date_name: Option<String>,
    pub append_archive_name: bool,
    pub recovery_volumes: Option<RecoveryVolumes>,
    pub smart: bool,
    /// Said once, before starting.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Password {
    #[default]
    AskIfNeeded,
    /// `-p` without a value.
    Ask,
    Never,
    Given(String),
}

fn usage(message: impl Into<String>) -> Error {
    Error::Unsupported(message.into())
}

/// Reads a size such as `100m`. RAR counts lower-case units in 1024s and upper-case in 1000s.
pub fn size(text: &str, default_unit: u64) -> Result<u64> {
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = match &text[digits.len()..] {
        "" => default_unit,
        "b" | "B" => 1,
        "k" => 1 << 10,
        "K" => 1000,
        "m" => 1 << 20,
        "M" => 1_000_000,
        "g" => 1 << 30,
        "G" => 1_000_000_000,
        "t" => 1 << 40,
        "T" => 1_000_000_000_000,
        _ => return Err(usage(format!("Invalid size: {text}"))),
    };
    let number: f64 = digits.parse().map_err(|_| usage(format!("Invalid size: {text}")))?;
    let bytes = number * unit as f64;
    if !bytes.is_finite() || bytes < 0.0 {
        return Err(usage(format!("Invalid size: {text}")));
    }
    Ok(bytes as u64)
}

/// Lines of a list file, in UTF-8, UTF-16 or the system's code page. `;` starts a comment line.
fn list_file(path: &str) -> Result<Vec<String>> {
    let bytes = if path.is_empty() {
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut std::io::stdin(), &mut data)?;
        data
    } else {
        std::fs::read(path).map_err(|e| Error::File(path.into(), e))?
    };
    Ok(decode_text(&bytes)
        .lines()
        .map(|l| l.trim().trim_matches('"').to_string())
        .filter(|l| !l.is_empty() && !l.starts_with(';'))
        .collect())
}

pub fn decode_text(bytes: &[u8]) -> String {
    match bytes {
        [0xff, 0xfe, rest @ ..] => {
            String::from_utf16_lossy(&rest.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>())
        }
        [0xfe, 0xff, rest @ ..] => {
            String::from_utf16_lossy(&rest.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect::<Vec<_>>())
        }
        [0xef, 0xbb, 0xbf, rest @ ..] => names::decode(rest),
        _ => names::decode(bytes),
    }
}

/// Attributes as a number or as letters: `-ehs`, `-e+r`.
fn attributes(text: &str) -> Result<u32> {
    let number = match text.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    };
    if let Some(n) = number {
        return Ok(n);
    }
    text.to_ascii_lowercase().chars().try_fold(0, |sum, c| {
        Ok(sum
            | match c {
                'r' => 1,
                'h' => 2,
                's' => 4,
                'd' => 0x10,
                'a' => 0x20,
                'i' => 0x2000,
                _ => return Err(usage(format!("Unknown attribute: {c}"))),
            })
    })
}

/// Splits `RUSTRAR="-m5 -s"` into switches.
pub fn split_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let (mut quoted, mut any) = (false, false);
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any || !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
                any = false;
            }
            c => word.push(c),
        }
    }
    if any || !word.is_empty() {
        out.push(word);
    }
    out
}

impl Args {
    pub fn parse(arguments: &[String], defaults: Option<&str>) -> Result<Args> {
        let mut args = Args::default();
        args.extract.overwrite = Overwrite::Ask;
        args.add.write.solid = true;
        if let Some(defaults) = defaults.filter(|_| !arguments.iter().any(|a| a.eq_ignore_ascii_case("-cfg-"))) {
            for word in split_words(defaults) {
                args.switch(&word)?;
            }
        }
        let mut switches = true;
        let mut lists = true;
        let mut plain = Vec::new();
        for a in arguments {
            if switches && a == "--" {
                switches = false;
            } else if switches && a == "-@" {
                lists = false;
            } else if switches && a == "-@+" {
                lists = true;
            } else if switches && a.len() > 1 && a.starts_with('-') {
                args.switch(a)?;
            } else if lists && a.starts_with('@') && plain.len() >= 2 {
                plain.extend(list_file(&a[1..])?);
            } else {
                plain.push(a.clone());
            }
        }
        let mut plain = plain.into_iter();
        args.command = plain.next().unwrap_or_default();
        args.archive = plain.next().map(|a| PathBuf::from(native(&a)));
        args.files = plain.collect();
        let lower = args.command.to_ascii_lowercase();
        if matches!(lower.as_str(), "x" | "e") {
            // A folder is told from a file name by its closing slash.
            if args.files.last().is_some_and(|f| f.ends_with(['/', '\\'])) {
                args.dest = args.files.pop().map(|f| native_folder(&f));
            }
            if lower == "e" {
                args.extract.paths = Paths::None;
            }
        }
        Ok(args)
    }

    fn switch(&mut self, full: &str) -> Result<()> {
        if let Some(long) = full.strip_prefix("--") {
            return self.long_switch(long);
        }
        // Values such as passwords and names keep their case; switch names don't have one.
        let s = &full[1..];
        let lower = s.to_ascii_lowercase();
        let after = |n: usize| s.get(n..).unwrap_or("");
        let is = |name: &str| lower == name;
        let unsupported = |why: &str| Err(usage(format!("{full}: {why}")));
        const RAR_ONLY: &str = "applies only to creating RAR archives, and was ignored";

        // Longest names first, as one may begin another.
        if let Some(rest) = lower.strip_prefix("cfg") {
            if rest != "-" {
                return Err(usage(format!("Unknown switch: {full}")));
            }
        } else if is("ac") {
            self.add.clear_archive_attribute = true;
            self.extract.clear_archive = true;
        } else if is("ad") || is("ad1") {
            self.append_archive_name = true;
        } else if lower.starts_with("af") {
            self.format = Some(parse_format(after(2))?);
        } else if lower.starts_with("ag") {
            self.date_name = Some(if after(2).is_empty() { "YYYYMMDDHHMMSS".into() } else { after(2).into() });
        } else if is("ai") {
            self.extract.restore_attributes = false;
        } else if is("ao") {
            self.scan.archive_attribute_only = true;
        } else if lower.starts_with("ap") {
            self.scan.prefix = after(2).into();
            self.extract.strip_prefix = after(2).replace('\\', "/");
        } else if is("as") {
            self.add.synchronize = true;
        } else if is("cl") || is("cu") {
            let case = if is("cl") { NameCase::Lower } else { NameCase::Upper };
            self.scan.case = case;
            self.extract.case = case;
        } else if is("c-") {
            self.hide_comment = true;
        } else if is("df") {
            self.add.delete_after = DeleteAfter::Delete;
        } else if is("dr") {
            self.add.delete_after = DeleteAfter::RecycleBin;
        } else if is("dw") {
            self.add.delete_after = DeleteAfter::Wipe;
        } else if is("dh") {
            // Files open elsewhere are always read if Windows allows it.
        } else if is("ds") {
            self.add.write.keep_order = true;
        } else if is("ed") {
            self.scan.no_folders = true;
        } else if is("ep") {
            self.scan.paths = StorePaths::None;
            self.extract.paths = Paths::None;
        } else if is("ep1") {
            self.scan.paths = StorePaths::WithoutBase;
        } else if is("ep2") {
            self.scan.paths = StorePaths::Full;
        } else if is("ep3") {
            self.scan.paths = StorePaths::FullWithDrive;
        } else if is("ee") || is("en") {
            self.notes.push(format!("{full} {RAR_ONLY}"));
        } else if lower.starts_with("e+") {
            self.scan.require_attributes |= attributes(after(2))?;
        } else if lower.starts_with('e') && s.len() > 1 {
            self.scan.exclude_attributes |= attributes(after(1))?;
        } else if is("f") {
            self.add.mode = AddMode::Freshen;
            self.extract.update = Update::Freshen;
        } else if lower.starts_with("hp") {
            self.encrypt_names = true;
            self.password = if after(2).is_empty() { Password::Ask } else { Password::Given(after(2).into()) };
        } else if lower.starts_with("ht") {
            self.notes.push(format!("{full} {RAR_ONLY}"));
        } else if lower.starts_with("ieml") {
            return unsupported("sending by email isn't supported");
        } else if is("ierr") {
            self.errors_to_stderr = true;
        } else if lower.starts_with("ilog") {
            self.error_log = Some(if after(4).is_empty() { "rustrar.log".into() } else { after(4).into() });
        } else if is("inul") {
            self.quiet = true;
        } else if lower.starts_with("ioff") {
            return unsupported("turning the computer off isn't supported");
        } else if is("isnd") || is("isnd-") {
            self.notes.push(format!("{full}: there are no sounds, so it was ignored"));
        } else if is("iver") {
            println!("RustRAR {}", rustrar_core::VERSION);
            std::process::exit(0);
        } else if let Some(what) = lower.strip_prefix("id") {
            for c in what.chars() {
                match c {
                    'c' => self.hide_comment = true,
                    'd' => self.no_done = true,
                    'p' => self.no_progress = true,
                    'n' => self.no_file_names = true,
                    'q' => {
                        self.no_done = true;
                        self.no_file_names = true;
                        self.no_progress = true;
                    }
                    _ => return Err(usage(format!("Unknown switch: {full}"))),
                }
            }
        } else if is("kb") {
            self.extract.keep_broken = true;
        } else if is("k") {
            return unsupported("only RAR archives can be locked");
        } else if lower.starts_with("log") {
            return unsupported("isn't supported. Redirect the output, or use -ilog for errors");
        } else if lower.starts_with("ma") || lower.starts_with("mc") {
            self.notes.push(format!("{full} {RAR_ONLY}"));
        } else if lower.starts_with("md") {
            self.add.write.dictionary = Some(size(after(2), 1 << 20)?);
        } else if lower.starts_with("ms") {
            let list = after(2);
            if list.is_empty() {
                self.add.write.store.extend(
                    "7z;ace;arj;bz2;cab;gz;jpeg;jpg;lha;lz;lzh;mp3;mp4;mkv;png;rar;taz;tgz;xz;z;zip;zipx;zst"
                        .split(';')
                        .map(|e| format!("*.{e}")),
                );
            }
            for mask in list.split(';').filter(|m| !m.is_empty()) {
                // Bare extensions are allowed.
                let bare = !mask.contains(['*', '?', '.']);
                self.add.write.store.push(if bare { format!("*.{mask}") } else { mask.into() });
            }
        } else if lower.starts_with("mt") {
            let n = after(2).parse().map_err(|_| usage(format!("Invalid number of threads: {full}")))?;
            self.add.write.threads = n;
            self.extract.threads = n;
        } else if lower.starts_with('m') {
            self.add.write.level = match after(1).parse() {
                Ok(n @ 0..=5) => n,
                _ => return Err(usage("Compression levels are -m0 to -m5")),
            };
        } else if let Some(list) = s.strip_prefix("n@") {
            let masks = list_file(list)?;
            self.scan.selection.only.extend(masks);
        } else if lower.starts_with('n') && s.len() > 1 {
            self.scan.selection.only.push(after(1).into());
        } else if is("o") || is("o-") || is("o+") {
            self.extract.overwrite = match s {
                "o+" => Overwrite::Always,
                "o-" => Overwrite::Never,
                _ => Overwrite::Ask,
            };
        } else if is("oc") {
            return unsupported("setting NTFS compression isn't supported");
        } else if is("oh") {
            return unsupported("saving hard links as links isn't supported. Without it, each is saved as a file");
        } else if lower.starts_with("oi") {
            self.notes.push(format!("{full} {RAR_ONLY}. Solid 7z archives store identical files only once"));
        } else if is("ol") || is("ola") {
            self.scan.links = true;
            self.extract.unsafe_links = is("ola");
        } else if is("ol-") {
            self.extract.links = false;
        } else if is("oni") {
            return unsupported("names reserved by Windows are always changed");
        } else if lower.starts_with("op") {
            self.dest = Some(native_folder(after(2)));
        } else if is("or") {
            self.extract.overwrite = Overwrite::Rename;
        } else if is("os") {
            return unsupported("saving NTFS streams isn't supported");
        } else if is("ow") {
            return unsupported("saving file owners and permissions isn't supported");
        } else if lower.starts_with('p') {
            self.password = match after(1) {
                "" => Password::Ask,
                "-" => Password::Never,
                p => Password::Given(p.into()),
            };
        } else if is("qo") || is("qo-") || is("qo+") {
            self.notes.push(format!("{full} {RAR_ONLY}"));
        } else if is("r") {
            self.scan.recurse = Recurse::Always;
        } else if is("r-") {
            self.scan.recurse = Recurse::Never;
        } else if is("r0") {
            self.scan.recurse = Recurse::Wildcards;
        } else if lower.starts_with("ri") {
            self.notes.push(format!("{full}: setting priorities isn't supported, so it was ignored"));
        } else if lower.starts_with("rr") {
            self.add.recovery = Some(percent(after(2), 3)?);
        } else if lower.starts_with("rv") {
            self.recovery_volumes = Some(recovery_volumes(after(2))?);
        } else if lower.starts_with("sc") {
            self.notes.push(format!("{full}: the encoding of lists is detected, so it was ignored"));
        } else if lower.starts_with("sfx") {
            self.sfx = Some(Some(after(3).to_string()).filter(|n| !n.is_empty()));
        } else if lower.starts_with("si") {
            self.stdin_name = Some(if after(2).is_empty() { "stdin".into() } else { after(2).into() });
        } else if lower.starts_with("sl") && s.len() > 2 {
            self.scan.selection.smaller_than = Some(size(after(2), 1)?);
        } else if lower.starts_with("sm") && s.len() > 2 {
            self.scan.selection.larger_than = Some(size(after(2), 1)?);
        } else if is("s") {
            self.add.write.solid = true;
        } else if is("s-") {
            self.add.write.solid = false;
        } else if lower.starts_with('s') {
            return unsupported("groups within a solid archive can't be chosen. Use -s or -s-");
        } else if is("t") {
            self.add.test_after = true;
        } else if lower.starts_with("ta") || lower.starts_with("tb") {
            let date = time::parse_date(after(2)).ok_or_else(|| usage(format!("Invalid date: {full}")))?;
            match lower.as_bytes()[1] {
                b'a' => self.scan.selection.after = Some(date),
                _ => self.scan.selection.before = Some(date),
            }
        } else if lower.starts_with("tn") || lower.starts_with("to") {
            let age = time::parse_age(after(2)).ok_or_else(|| usage(format!("Invalid period: {full}")))?;
            let date = std::time::SystemTime::now().checked_sub(age);
            match lower.as_bytes()[1] {
                b'n' => self.scan.selection.after = date,
                _ => self.scan.selection.before = date,
            }
        } else if is("tk") {
            self.add.time = ArchiveTime::Keep;
        } else if is("tl") {
            self.add.time = ArchiveTime::Newest;
        } else if lower.starts_with("ts") {
            let on = !lower.ends_with('-');
            let which = lower[2..].trim_end_matches(['+', '-', '1']);
            for c in if which.is_empty() { "mca" } else { which }.chars() {
                match c {
                    'm' => self.extract.restore_times = on,
                    'c' => {
                        self.extract.restore_created = on;
                        self.add.write.save_created = on;
                    }
                    'a' => self.add.write.save_accessed = on,
                    _ => return Err(usage(format!("Unknown switch: {full}"))),
                }
            }
        } else if is("u") {
            self.add.mode = AddMode::Update;
            self.extract.update = Update::Newer;
        } else if lower.starts_with("ver") {
            return unsupported("keeping several versions of a file isn't supported");
        } else if is("vd") {
            return unsupported("erasing a disk before use isn't supported");
        } else if is("vn") {
            self.notes.push(format!("{full} {RAR_ONLY}"));
        } else if is("vp") {
            return unsupported("pausing before each volume isn't supported");
        } else if is("v") {
            return unsupported("give a volume size, such as -v100m");
        } else if lower.starts_with('v') {
            // Without a unit RAR takes thousands of bytes.
            self.add.write.volume = Some(size(after(1), 1000)?);
        } else if lower.starts_with('w') && s.len() > 1 {
            self.add.write.work_dir = Some(native_folder(after(1)));
        } else if let Some(list) = s.strip_prefix("x@") {
            let masks = list_file(list)?;
            self.scan.selection.exclude.extend(masks);
        } else if lower.starts_with('x') && s.len() > 1 {
            self.scan.selection.exclude.push(after(1).into());
        } else if is("y") {
            self.yes = true;
        } else if lower.starts_with('z') && s.len() > 1 {
            self.comment_file = Some(after(1).into());
        } else {
            return Err(usage(format!("Unknown switch: {full}")));
        }
        Ok(())
    }

    /// Switches RAR doesn't have.
    fn long_switch(&mut self, long: &str) -> Result<()> {
        let (name, value) = match long.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (long, None),
        };
        let need = || value.ok_or_else(|| usage(format!("--{name} needs a value, as in --{name}=...")));
        match name {
            "format" => self.format = Some(parse_format(need()?)?),
            "method" => {
                let v = need()?;
                self.add.write.method = Method::parse(v).ok_or_else(|| usage(format!("Unknown method: {v}")))?;
            }
            "zipcrypto" => self.add.write.legacy_zip_encryption = true,
            "smart" => self.smart = true,
            "no-web-mark" => self.extract.web_mark = false,
            "sfx-console" => {
                self.sfx.get_or_insert(None);
                self.sfx_console = true;
            }
            "help" => self.command = "?".into(),
            "version" => {
                println!("RustRAR {}", rustrar_core::VERSION);
                std::process::exit(0);
            }
            _ => return Err(usage(format!("Unknown switch: --{name}"))),
        }
        Ok(())
    }
}

fn parse_format(name: &str) -> Result<Target> {
    if name.eq_ignore_ascii_case("rar") {
        return Err(usage("RustRAR doesn't create RAR archives. Use 7z or ZIP"));
    }
    Target::parse(name).ok_or_else(|| usage(format!("Unknown archive format: {name}")))
}

pub fn percent(text: &str, default: u32) -> Result<u32> {
    let digits = text.trim_end_matches(['%', 'p', 'P']);
    match digits.is_empty() {
        true => Ok(default),
        false => match digits.parse() {
            Ok(n @ 1..=1000) => Ok(n),
            _ => Err(usage(format!("Invalid percentage: {text}"))),
        },
    }
}

pub fn recovery_volumes(text: &str) -> Result<RecoveryVolumes> {
    if text.is_empty() {
        return Ok(RecoveryVolumes::Percent(10));
    }
    if text.ends_with(['%', 'p', 'P']) {
        return Ok(RecoveryVolumes::Percent(percent(text, 10)?));
    }
    match text.parse() {
        Ok(n) if n > 0 => Ok(RecoveryVolumes::Count(n)),
        _ => Err(usage(format!("Invalid number of recovery volumes: {text}"))),
    }
}


/// Paths may be typed the Windows way, with `\`. Elsewhere such a name is kept if a file by that
/// name exists, and read with `/` otherwise, so that the same scripts work on every system.
pub fn native(text: &str) -> String {
    if cfg!(windows) || !text.contains('\\') || Path::new(text).symlink_metadata().is_ok() {
        return text.to_string();
    }
    text.replace('\\', "/")
}

/// A folder named with a closing slash or backslash.
pub fn native_folder(text: &str) -> PathBuf {
    if cfg!(windows) {
        return PathBuf::from(text);
    }
    match text.trim_end_matches(['/', '\\']) {
        // Nothing at all is the current folder, as on Windows; only slashes are the root.
        "" if text.is_empty() => PathBuf::new(),
        "" => PathBuf::from("/"),
        folder => PathBuf::from(native(folder)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Args {
        Args::parse(&split_words(line), None).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn windows_style_paths_work_elsewhere() {
        assert_eq!(native("no\\such\\file"), "no/such/file");
        assert_eq!(native("plain/name"), "plain/name");
        assert_eq!(native_folder("out\\"), PathBuf::from("out"));
        assert_eq!(native_folder("a\\b/"), PathBuf::from("a/b"));
        assert_eq!(native_folder("/"), PathBuf::from("/"));
        assert_eq!(native_folder(""), PathBuf::new());
        assert_eq!(parse("x -op h.zip").dest, Some(PathBuf::new()));
        let words: Vec<String> = ["a", "-wwork\\", "w.zip", "f"].map(String::from).into();
        assert_eq!(Args::parse(&words, None).unwrap().add.write.work_dir, Some(PathBuf::from("work")));
        let dir = tempfile::tempdir().unwrap();
        let odd = dir.path().join("really\\one name");
        std::fs::write(&odd, "x").unwrap();
        assert_eq!(native(odd.to_str().unwrap()), odd.to_str().unwrap(), "an existing name is kept");
    }

    #[test]
    fn rar_syntax() {
        let a = parse(r#"a -r -ep1 -m5 -hpSecret -v100m -md64m -x*.tmp -xobj\ -ag "my files.7z" *.txt docs"#);
        assert_eq!(a.command, "a");
        assert_eq!(a.archive.unwrap(), PathBuf::from("my files.7z"));
        assert_eq!(a.files, ["*.txt", "docs"]);
        assert_eq!(a.password, Password::Given("Secret".into()));
        assert!(a.encrypt_names);
        assert_eq!(a.add.write.volume, Some(100 << 20));
        assert_eq!(a.add.write.dictionary, Some(64 << 20));
        assert_eq!(a.add.write.level, 5);
        assert_eq!(a.scan.recurse, Recurse::Always);
        assert_eq!(a.scan.paths, StorePaths::WithoutBase);
        assert_eq!(a.scan.selection.exclude, ["*.tmp", "obj\\"]);
        assert_eq!(a.date_name.as_deref(), Some("YYYYMMDDHHMMSS"));

        let x = parse(r"x -o+ -y a.rar *.txt out\");
        // The closing backslash only marks the folder; outside Windows it isn't part of the name.
        assert_eq!(x.dest.unwrap(), PathBuf::from(if cfg!(windows) { "out\\" } else { "out" }));
        assert_eq!(x.files, ["*.txt"]);
        assert_eq!(x.extract.overwrite, Overwrite::Always);
        assert_eq!(parse("x a.rar -- -x").files, ["-x"]);
    }

    #[test]
    fn sizes() {
        assert_eq!(size("100", 1000).unwrap(), 100_000);
        assert_eq!(size("1.5m", 1).unwrap(), 3 << 19);
        assert_eq!(size("700M", 1).unwrap(), 700_000_000);
        assert!(size("x", 1).is_err() && size("5q", 1).is_err() && size("-5", 1).is_err());
    }

    #[test]
    fn refuses_what_it_cant_do() {
        for bad in ["-k", "-ow", "-ver", "-m9", "-v", "-foo", "--what", "-afrar", "-mtx", "-tax"] {
            assert!(Args::parse(&["a".into(), bad.into()], None).is_err(), "{bad}");
        }
        assert_eq!(parse("a -ma4 x").notes.len(), 1);
    }

    #[test]
    fn defaults_from_the_environment() {
        let line = |s: &str| Args::parse(&split_words(s), Some("-m1 -s-")).unwrap().add.write;
        assert_eq!((line("a x").level, line("a x").solid), (1, false));
        assert_eq!(line("a -m4 x").level, 4);
        assert_eq!(line("a -cfg- x").level, 3);
    }
}
