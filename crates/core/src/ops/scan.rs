//! Finding the files to add.

use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use super::Selection;
use crate::control::{Control, Event, Host};
use crate::error::{Error, PathContext, Result};
use crate::mask;
use crate::platform;
use crate::write::SourceFile;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Recurse {
    /// Folders named without a wildcard are added whole; wildcards match in one folder only.
    #[default]
    Default,
    /// `-r`: everything matches in subfolders too.
    Always,
    /// `-r-`: never look into subfolders.
    Never,
    /// `-r0`: only wildcards look into subfolders.
    Wildcards,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StorePaths {
    /// As typed, without a drive or leading `..`.
    #[default]
    AsGiven,
    /// `-ep`: names only.
    None,
    /// `-ep1`: without the folder part that was typed.
    WithoutBase,
    /// `-ep2`: from the root of the drive.
    Full,
    /// `-ep3`: with the drive letter.
    FullWithDrive,
}

#[derive(Clone, Debug, Default)]
pub struct ScanOptions {
    pub recurse: Recurse,
    pub paths: StorePaths,
    /// `-ap`: put in front of every name.
    pub prefix: String,
    pub selection: Selection,
    /// `-ed`: only files, without entries for the folders they are in.
    pub no_folders: bool,
    /// `-ol`: store links as links.
    pub links: bool,
    /// `-ao`: only files with the Archive attribute.
    pub archive_attribute_only: bool,
    /// `-e<mask>`: attributes to exclude, and `-e+<mask>` to require.
    pub exclude_attributes: u32,
    pub require_attributes: u32,
    pub case: super::extract::NameCase,
    /// Files never to add: the archive itself.
    pub skip: Vec<PathBuf>,
}

/// Collects what `arguments` name. Problems with single files are reported and passed over.
pub fn scan(arguments: &[String], options: &ScanOptions, host: &dyn Host) -> Result<(Vec<SourceFile>, usize)> {
    scan_with(arguments, options, host, &Control::new())
}

/// [`scan`] that stops when the job is cancelled, which matters for large folders.
pub fn scan_with(
    arguments: &[String],
    options: &ScanOptions,
    host: &dyn Host,
    control: &Control,
) -> Result<(Vec<SourceFile>, usize)> {
    let mut scan = Scan { options, host, control, files: Vec::new(), errors: 0, left_out: 0 };
    for argument in arguments {
        control.check()?;
        scan.argument(argument)?;
    }
    // The same file may be named twice, such as by overlapping masks.
    let mut seen = std::collections::HashSet::new();
    scan.files.retain(|f| seen.insert(f.name.clone()));
    Ok((scan.files, scan.errors))
}

struct Scan<'a> {
    options: &'a ScanOptions,
    host: &'a dyn Host,
    control: &'a Control,
    files: Vec<SourceFile>,
    errors: usize,
    /// Folders that a wildcard matched, but that need -r.
    left_out: usize,
}

impl Scan<'_> {
    fn argument(&mut self, argument: &str) -> Result<()> {
        let trailing = argument.ends_with(['/', '\\']);
        let path = PathBuf::from(argument);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let base = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let recurse = self.options.recurse;

        let deep = matches!(recurse, Recurse::Always | Recurse::Wildcards);
        let wild = mask::has_wildcard(&name) && !path.exists();
        if wild || recurse == Recurse::Always && !path.is_dir() {
            if base.to_string_lossy().contains(['*', '?']) {
                return Err(Error::unsupported(format!("Wildcards in folder names are not supported: {argument}")));
            }
            let before = self.files.len();
            let folder = if base.as_os_str().is_empty() { Path::new(".") } else { &base };
            self.folder(folder, &base, Some(&name), deep)?;
            self.mention_folders(argument);
            if self.files.len() == before {
                self.missing(argument);
            }
            return Ok(());
        }
        if !path.exists() && path.symlink_metadata().is_err() {
            self.missing(argument);
            return Ok(());
        }
        if path.is_dir() {
            // "folder\" means the files in it, so they are stored without its name with -ep1. A whole
            // drive goes with its subfolders.
            if name.is_empty() || trailing {
                self.folder(&path, &path, None, deep || name.is_empty() && recurse != Recurse::Never)?;
                self.mention_folders(argument);
                return Ok(());
            }
            self.add(&path, &base);
            if recurse != Recurse::Never {
                self.folder(&path, &base, None, true)?;
            }
            return Ok(());
        }
        self.add(&path, &base);
        Ok(())
    }

    fn mention_folders(&mut self, argument: &str) {
        let n = std::mem::take(&mut self.left_out);
        if n > 0 && self.options.recurse != Recurse::Never {
            let text = format!("{argument}: {n} folders are left out. Use -r to add them, or name them");
            self.host.event(Event::Info(text));
        }
    }

    fn missing(&mut self, argument: &str) {
        let error = Error::File(argument.into(), std::io::ErrorKind::NotFound.into());
        self.errors += 1;
        self.host.event(Event::File { verb: "Adding", name: argument, result: Err(&error) });
    }

    fn folder(&mut self, folder: &Path, root: &Path, mask: Option<&str>, deep: bool) -> Result<()> {
        self.control.check()?;
        let mut entries: Vec<_> = match std::fs::read_dir(folder) {
            Ok(entries) => entries.filter_map(|e| e.ok()).collect(),
            Err(e) => {
                self.errors += 1;
                let error = Error::File(folder.into(), e);
                self.host.event(Event::Warning(error.to_string()));
                return Ok(());
            }
        };
        entries.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
        for entry in entries {
            self.control.check()?;
            // "." was only added to have something to open.
            let path = if folder == Path::new(".") && root.as_os_str().is_empty() {
                PathBuf::from(entry.file_name())
            } else {
                entry.path()
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let matches = mask.is_none_or(|m| mask::matches(m, &name));
            let is_link = entry.file_type().is_ok_and(|t| t.is_symlink());
            let is_dir = if is_link { path.is_dir() } else { entry.file_type().is_ok_and(|t| t.is_dir()) };
            if is_dir && !deep {
                self.left_out += matches as usize;
                continue;
            }
            // It would be stored as an empty folder, since links to folders aren't followed.
            if is_dir && is_link && !self.options.links {
                if matches {
                    let text = format!("{}: a link to a folder is left out. -ol stores it as a link", path.display());
                    self.host.event(Event::Info(text));
                }
                continue;
            }
            if matches {
                if !self.add(&path, root) && is_dir {
                    continue;
                }
            } else if is_dir && !self.allowed(&path, root, true, 0, None) {
                continue;
            }
            // Following folder links could go round in circles.
            if is_dir && !is_link {
                self.folder(&path, root, mask, true)?;
            }
        }
        Ok(())
    }

    /// Whether a mask fits the path as typed, or the name it will be stored under.
    fn hit(&self, masks: &[String], path: &Path, root: &Path, is_dir: bool) -> bool {
        let text = |p: &Path| mask::normalize(&p.to_string_lossy());
        let mut names = vec![text(path), self.name(path, root)];
        if path.is_absolute() {
            names.extend(path.strip_prefix(root).ok().map(text));
        } else if masks.iter().any(|m| Path::new(m).is_absolute()) {
            names.extend(std::path::absolute(path).ok().as_deref().map(text));
        }
        masks.iter().any(|m| names.iter().any(|n| mask::filters(m, n, is_dir)))
    }

    fn allowed(&self, path: &Path, root: &Path, is_dir: bool, size: u64, modified: Option<SystemTime>) -> bool {
        let selection = &self.options.selection;
        !self.hit(&selection.exclude, path, root, is_dir)
            && (is_dir || selection.only.is_empty() || self.hit(&selection.only, path, root, false))
            && (is_dir || selection.allows_values(size, modified))
    }

    /// Returns whether it was accepted.
    fn add(&mut self, path: &Path, root: &Path) -> bool {
        let options = self.options;
        let result = (|| {
            let meta = std::fs::symlink_metadata(path).at(path)?;
            if meta.is_symlink() && options.links {
                let target = std::fs::read_link(path).at(path)?;
                let (attributes, mode) = platform::attributes(&meta);
                return Ok(SourceFile {
                    path: path.into(),
                    link: Some(target.to_string_lossy().replace('\\', "/")),
                    modified: meta.modified().ok(),
                    attributes: attributes.map(|a| a & 0x27),
                    mode,
                    ..Default::default()
                });
            }
            SourceFile::from_path(path, String::new())
        })();
        let mut file = match result {
            Ok(f) => f,
            Err(e) => {
                self.errors += 1;
                let name = path.to_string_lossy();
                self.host.event(Event::File { verb: "Adding", name: &name, result: Err(&e) });
                return false;
            }
        };
        file.name = self.name(path, root);
        if file.name.is_empty() {
            return true;
        }
        // Such a name could only be stored changed, and two could become one, so it isn't stored.
        if path.to_str().is_none() && file.name.contains(char::REPLACEMENT_CHARACTER) {
            self.errors += 1;
            let e = Error::other("The name isn't valid UTF-8, so it can't be stored as it is");
            self.host.event(Event::File { verb: "Adding", name: &file.name, result: Err(&e) });
            return false;
        }
        let selected = self.allowed(path, root, file.is_dir, file.size, file.modified);
        let attributes = file.attributes.unwrap_or(0);
        let attributes_fit = attributes & options.exclude_attributes == 0
            && (options.require_attributes == 0 || attributes & options.require_attributes != 0 || file.is_dir)
            && (!options.archive_attribute_only || attributes & platform::ARCHIVE != 0 || file.is_dir);
        if !selected || !attributes_fit || !file.is_dir && self.is_skipped(path) {
            return false;
        }
        if file.is_dir {
            let s = &options.selection;
            let conditional = !s.is_unconditional() || !s.only.is_empty() && !self.hit(&s.only, path, root, true) || options.archive_attribute_only;
            if options.paths == StorePaths::None || conditional || options.no_folders {
                return true;
            }
        }
        self.files.push(file);
        true
    }

    fn is_skipped(&self, path: &Path) -> bool {
        let name = path.file_name();
        self.options.skip.iter().any(|s| {
            s.file_name() == name && same_file(s, path)
        })
    }

    fn name(&self, path: &Path, root: &Path) -> String {
        let options = self.options;
        let plain = |path: &Path| -> String {
            let parts: Vec<String> = path
                .components()
                .filter_map(|c| match c {
                    Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect();
            parts.join("/")
        };
        let name = match options.paths {
            StorePaths::AsGiven => plain(path),
            StorePaths::None => path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            StorePaths::WithoutBase => plain(path.strip_prefix(root).unwrap_or(path)),
            StorePaths::Full => plain(&std::path::absolute(path).unwrap_or(path.into())),
            StorePaths::FullWithDrive => {
                let full = std::path::absolute(path).unwrap_or(path.into());
                let drive = match full.components().next() {
                    Some(Component::Prefix(p)) => p.as_os_str().to_string_lossy().replace(':', "_") + "/",
                    _ => String::new(),
                };
                drive + &plain(&full)
            }
        };
        let name = match options.case {
            super::extract::NameCase::Keep => name,
            super::extract::NameCase::Lower => name.to_lowercase(),
            super::extract::NameCase::Upper => name.to_uppercase(),
        };
        let prefix = mask::normalize(&options.prefix);
        match (prefix.is_empty(), name.is_empty()) {
            (true, _) => name,
            (_, true) => String::new(),
            _ => format!("{}/{name}", prefix.trim_matches('/')),
        }
    }
}

pub fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Quiet;

    fn names(arguments: &[String], options: &ScanOptions) -> Vec<String> {
        scan(arguments, options, &Quiet).unwrap().0.into_iter().map(|f| f.name).collect()
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_is_not_stored_as_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("real")).unwrap();
        std::fs::write(dir.path().join("real/a.txt"), "x").unwrap();
        std::os::unix::fs::symlink("real", dir.path().join("alias")).unwrap();
        let root = format!("{}/", dir.path().display());
        let options = ScanOptions { recurse: Recurse::Always, paths: StorePaths::WithoutBase, ..Default::default() };
        assert_eq!(names(&[root.clone()], &options), ["real", "real/a.txt"]);
        let links = ScanOptions { links: true, ..options };
        assert_eq!(names(&[root], &links), ["alias", "real", "real/a.txt"]);
    }

    #[test]
    fn a_cancelled_scan_stops() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        let control = Control::new();
        control.cancel();
        let options = ScanOptions { recurse: Recurse::Always, ..Default::default() };
        let result = scan_with(&[format!("{}/", dir.path().display())], &options, &Quiet, &control);
        assert!(matches!(result, Err(Error::Cancelled)));
    }

    /// Cancelled in the middle, as by the window's Stop button, it stops at the next file.
    #[cfg(unix)]
    #[test]
    fn a_scan_stops_when_cancelled_in_the_middle() {
        struct StopOnFirst<'a>(&'a Control, std::sync::atomic::AtomicUsize);
        impl crate::control::Host for StopOnFirst<'_> {
            fn event(&self, _: crate::control::Event<'_>) {
                self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.0.cancel();
            }
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        // First in order, and it says something: a link to a folder, left out without -ol.
        std::os::unix::fs::symlink("folder", dir.path().join("a link")).unwrap();
        for n in 0..200 {
            std::fs::write(dir.path().join(format!("b{n:03}.txt")), "x").unwrap();
        }
        let control = Control::new();
        let host = StopOnFirst(&control, Default::default());
        let options = ScanOptions { recurse: Recurse::Always, ..Default::default() };
        let result = scan_with(&[format!("{}/", dir.path().display())], &options, &host, &control);
        assert!(matches!(result, Err(Error::Cancelled)), "{:?}", result.map(|r| r.0.len()));
        assert_eq!(host.1.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[test]
    fn recursion_and_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("src");
        std::fs::create_dir_all(root.join("sub/empty")).unwrap();
        for f in ["a.txt", "b.bin", "sub/c.txt"] {
            std::fs::write(root.join(f), "x").unwrap();
        }
        let base = ScanOptions { paths: StorePaths::WithoutBase, ..Default::default() };
        let folder = root.to_string_lossy().into_owned();
        assert_eq!(
            names(&[folder.clone()], &base),
            ["src", "src/a.txt", "src/b.bin", "src/sub", "src/sub/c.txt", "src/sub/empty"]
        );
        let txt = root.join("*.txt").to_string_lossy().into_owned();
        assert_eq!(names(&[txt.clone()], &base), ["a.txt"]);
        let deep = ScanOptions { recurse: Recurse::Always, ..base.clone() };
        assert_eq!(names(&[txt], &deep), ["a.txt", "sub/c.txt"]);
        let excluded = ScanOptions {
            selection: Selection { exclude: vec!["src/sub".into()], ..Default::default() },
            prefix: "pre\\fix".into(),
            ..base.clone()
        };
        assert_eq!(names(&[folder.clone()], &excluded), ["pre/fix/src", "pre/fix/src/a.txt", "pre/fix/src/b.bin"]);
        let flat = ScanOptions { paths: StorePaths::None, ..Default::default() };
        assert_eq!(names(&[folder], &flat), ["a.txt", "b.bin", "c.txt"]);
    }
}
