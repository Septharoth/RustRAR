//! Converting archives, and saving what can be read of damaged ones.

use std::path::{Path, PathBuf};

use super::add::{AddOptions, Added, add};
use super::extract::{ExtractOptions, Overwrite, extract};
use super::scan::{Recurse, ScanOptions, StorePaths, scan};
use crate::control::{Control, Event, Host};
use crate::error::{Error, PathContext, Result};
use crate::read;

/// A folder that is deleted when dropped.
pub struct TempFolder(PathBuf);
impl TempFolder {
    pub fn new(parent: &Path) -> Result<Self> {
        let path = parent.join(format!("rustrar-{:016x}.tmp", rand::random::<u64>()));
        std::fs::create_dir_all(&path).at(&path)?;
        Ok(TempFolder(path))
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Repacks `from` as `to`. With `salvage`, files that can't be read are left out instead of
/// failing the conversion; their number is returned.
pub fn convert(
    from: &Path,
    to: &Path,
    password: Option<&str>,
    options: &AddOptions,
    salvage: bool,
    host: &dyn Host,
    control: &Control,
) -> Result<(Added, usize)> {
    options.write.validate()?;
    if to.exists() {
        return Err(Error::other(format!("{} already exists", to.display())));
    }
    let mut archive = read::open(from, password, host)?;
    // Next to the result: it has to have room for it anyway, and temp may be a small drive.
    let folder = to.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let temp = TempFolder::new(options.write.work_dir.as_deref().unwrap_or(folder))?;
    let unpack = ExtractOptions {
        overwrite: Overwrite::Rename,
        restore_created: true,
        web_mark: false,
        ..Default::default()
    };
    let all = (0..archive.entries().len()).collect();
    let mut report = extract(&mut archive, &all, temp.path(), &unpack, host, control)?;
    let lost = report.errors.len();
    if !salvage && lost > 0 {
        let (name, error) = report.errors.swap_remove(0);
        return Err(match error {
            e if e.is_password() => e,
            e => Error::corrupt(format!("{name}: {e}")),
        });
    }
    if report.files + report.folders == 0 {
        return Err(Error::corrupt("nothing could be recovered"));
    }
    let mut options = options.clone();
    if options.write.target.supports_comment() && options.write.comment.is_none() {
        options.write.comment = archive.info().comment.clone();
    }
    drop(archive);
    let scan_options = ScanOptions {
        recurse: Recurse::Default,
        paths: StorePaths::WithoutBase,
        links: true,
        ..Default::default()
    };
    let everything = format!("{}{}", temp.path().display(), std::path::MAIN_SEPARATOR);
    let (files, _) = scan(&[everything], &scan_options, host)?;
    host.event(Event::Info(format!("Creating {}", to.display())));
    let added = add(to, files, &options, host, control)?;
    Ok((added, lost))
}
