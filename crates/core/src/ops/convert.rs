//! Converting archives, and saving what can be read of damaged ones.

use std::path::{Path, PathBuf};

use super::add::{AddOptions, Added, add, refuse_rar_name};
use super::extract::{ExtractOptions, Overwrite, extract};
use super::scan::{Recurse, ScanOptions, StorePaths, scan_with};
use crate::control::{Control, Event, Host};
use crate::entry::Link;
use crate::write::SourceFile;
use crate::error::{Error, PathContext, Result};
use crate::read;

/// A folder that is deleted when dropped.
pub struct TempFolder(PathBuf);
impl TempFolder {
    pub fn new(parent: &Path) -> Result<Self> {
        let path = parent.join(format!("rustrar-{:016x}.tmp", rand::random::<u64>()));
        std::fs::create_dir_all(parent).at(parent)?;
        let mut folder = std::fs::DirBuilder::new();
        // What is unpacked here, maybe from an encrypted archive, is nobody else's business.
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        folder.create(&path).at(&path)?;
        Ok(TempFolder(path))
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempFolder {
    fn drop(&mut self) {
        if std::fs::remove_dir_all(&self.0).is_err() {
            // Folders unpacked read-only can't be emptied until they are writable again.
            allow_changes(&self.0);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// Makes a folder and the folders in it writable for their owner, without following links.
fn allow_changes(folder: &Path) {
    let Ok(meta) = folder.symlink_metadata() else { return };
    if !meta.is_dir() {
        return;
    }
    crate::platform::clear_read_only(folder);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        let _ = std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode | 0o700));
    }
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        allow_changes(&entry.path());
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
    refuse_rar_name(to)?;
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
        // The new archive can only hold names that are valid UTF-8 anyway.
        exact_names: false,
        ..Default::default()
    };
    let all = (0..archive.entries().len()).collect();
    let mut report = extract(&mut archive, &all, temp.path(), &unpack, host, control)?;
    // Links that may not be made on disk, such as absolute ones, which are common in TAR
    // archives, go straight into the new archive instead of counting as lost.
    let entries = archive.entries().to_vec();
    let mut links = Vec::new();
    let mut kept = Vec::new();
    for (name, error) in std::mem::take(&mut report.errors) {
        let link = entries.iter().enumerate().find(|(_, e)| e.path == name && matches!(e.link, Some(Link::Symbolic(_))));
        let place = crate::names::safe_relative(&name);
        match (link, place) {
            (Some((index, entry)), Some(place)) => {
                let target = match &entry.link {
                    Some(Link::Symbolic(t)) if !t.is_empty() => t.clone(),
                    _ => crate::names::decode(&archive.read_to_vec(index, 32768, control)?),
                };
                links.push(SourceFile {
                    name: place.to_string_lossy().replace('\\', "/"),
                    link: Some(target),
                    modified: entry.modified,
                    mode: entry.mode,
                    ..Default::default()
                });
            }
            _ => kept.push((name, error)),
        }
    }
    report.errors = kept;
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
    // What was secret stays secret, also if the password was only typed in on the way.
    let names = archive.info().encrypted_names;
    if names || archive.entries().iter().any(|e| e.encrypted) {
        let target = options.write.target;
        if !target.supports_encryption() {
            let text = format!("The new archive is NOT encrypted, as {} archives can't be", target.label());
            host.event(Event::Warning(text));
        } else if options.write.password.is_none() {
            options.write.password.clone_from(&archive.password);
            options.write.encrypt_names = names && target.supports_header_encryption();
        }
    }
    drop(archive);
    let scan_options = ScanOptions {
        recurse: Recurse::Always,
        paths: StorePaths::WithoutBase,
        links: true,
        ..Default::default()
    };
    let everything = format!("{}{}", temp.path().display(), std::path::MAIN_SEPARATOR);
    let (mut files, failed) = scan_with(&[everything], &scan_options, host, control)?;
    // What couldn't be taken in is lost as well, and isn't passed over in silence.
    if failed > 0 && !salvage {
        return Err(Error::other(format!("{failed} files couldn't be taken into the new archive")));
    }
    let lost = lost + failed;
    files.extend(links);
    host.event(Event::Info(format!("Creating {}", to.display())));
    let added = add(to, files, &options, host, control)?;
    Ok((added, lost))
}
