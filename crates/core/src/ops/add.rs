//! Creating archives and changing existing ones.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::control::{Control, Event, Host, OverwriteAnswer, OverwriteQuery};
use crate::entry::ArchiveInfo;
use crate::error::{Error, PathContext, Result};
use crate::format::{Format, Target};
use crate::par2;
use crate::platform;
use crate::read::{self, Archive};
use crate::write::{self, Item, SourceFile, WriteOptions, Written};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AddMode {
    /// Add files and replace those already there.
    #[default]
    Replace,
    /// Add new files, and replace only older ones.
    Update,
    /// Only replace older files already there.
    Freshen,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DeleteAfter {
    #[default]
    No,
    Delete,
    RecycleBin,
    /// Overwrite before deleting.
    Wipe,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArchiveTime {
    #[default]
    Current,
    /// `-tk`
    Keep,
    /// `-tl`
    Newest,
}

#[derive(Clone, Debug, Default)]
pub struct AddOptions {
    pub write: WriteOptions,
    pub mode: AddMode,
    /// Also remove from the archive what isn't among the files being added.
    pub synchronize: bool,
    pub delete_after: DeleteAfter,
    /// With `delete_after`: leave folders.
    pub keep_folders: bool,
    pub test_after: bool,
    /// Percentage of recovery data to put beside the archive.
    pub recovery: Option<u32>,
    pub time: ArchiveTime,
    /// `-ac`: clear the Archive attribute of files that were added.
    pub clear_archive_attribute: bool,
}

#[derive(Debug, Default)]
pub struct Added {
    pub paths: Vec<PathBuf>,
    pub size: u64,
    pub added: usize,
    pub kept: usize,
    pub failed: Vec<PathBuf>,
    /// Nothing needed changing, so the archive was left alone.
    pub unchanged: bool,
}

fn key(name: &str) -> String {
    if cfg!(windows) { name.to_lowercase() } else { name.to_string() }
}

/// RAR archives are never created, and so no file named `.rar` is ever written either: it would
/// hold another format, or replace a RAR archive.
pub fn refuse_rar_name(path: &Path) -> Result<()> {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("rar")) {
        return Err(Error::unsupported("RustRAR opens and extracts RAR archives but doesn't create them. Use .7z or .zip"));
    }
    Ok(())
}

/// A single compressed file is written whole, so whatever has its name is replaced: without a
/// question only if it is already of that kind.
fn confirm_replace(dest: &Path, target: Target, host: &dyn Host) -> Result<()> {
    let kind = target.codec().map(Format::Stream);
    if read::open(dest, None, &crate::Quiet).is_ok_and(|a| Some(a.info().format) == kind) {
        return Ok(());
    }
    let meta = std::fs::metadata(dest).at(dest)?;
    let query = OverwriteQuery {
        path: dest,
        existing_size: meta.len(),
        existing_modified: meta.modified().ok(),
        new_size: None,
        new_modified: None,
    };
    match host.ask_overwrite(&query) {
        OverwriteAnswer::Yes | OverwriteAnswer::YesToAll => Ok(()),
        OverwriteAnswer::Cancel => Err(Error::Cancelled),
        _ => Err(Error::other(format!("{} already exists and was left as it is", dest.display()))),
    }
}

/// What to write to change this archive in its own format. An error if that isn't possible.
pub fn target_of(info: &ArchiveInfo) -> Result<Target> {
    let refuse = |why: &str| Err(Error::unsupported(why.to_string()));
    if info.volumes > 1 {
        return refuse("Archives split into volumes can't be changed");
    }
    if info.locked {
        return refuse("The archive is locked");
    }
    match info.format {
        Format::Zip => Ok(Target::Zip),
        Format::SevenZip => Ok(Target::SevenZip),
        Format::Tar => {
            let codec = info.description.strip_prefix("TAR + ");
            let target = match codec {
                None => Some(Target::Tar),
                Some(name) => Target::ALL
                    .into_iter()
                    .find(|t| t.is_tar() && t.codec().is_some_and(|c| c.name() == name)),
            };
            match target {
                Some(t) => Ok(t),
                None => refuse("This kind of TAR archive can't be changed. Convert it first"),
            }
        }
        Format::Rar => refuse(
            "RustRAR opens and extracts RAR archives but doesn't create or change them. \
             Convert the archive to 7z or ZIP to change it",
        ),
        other => Err(Error::unsupported(format!(
            "{} archives can be extracted but not changed. Convert the archive to 7z or ZIP first",
            other.name()
        ))),
    }
}

/// Adds files to `dest`, creating it if it doesn't exist.
pub fn add(
    dest: &Path,
    files: Vec<SourceFile>,
    options: &AddOptions,
    host: &dyn Host,
    control: &Control,
) -> Result<Added> {
    let mut write_options = options.write.clone();
    let mut existing = None;
    if dest.exists() && !options.write.target.is_single_file() {
        let archive = read::open(dest, options.write.password.as_deref(), host)?;
        write_options.target = target_of(archive.info())?;
        existing = Some(archive);
    }
    refuse_rar_name(dest)?;
    if options.write.target.is_single_file() && dest.exists() {
        confirm_replace(dest, options.write.target, host)?;
    }
    let old_time = dest.metadata().and_then(|m| m.modified()).ok();

    let mut old: HashMap<String, usize> = HashMap::new();
    if let Some(archive) = &existing {
        old.extend(archive.entries().iter().enumerate().map(|(i, e)| (key(&e.path), i)));
    }
    let mut replaced = HashSet::new();
    let mut fresh = Vec::new();
    let mut present = HashSet::new();
    for file in files {
        let key = key(&file.name);
        let found = old.get(&key).copied();
        present.insert(key);
        if let Some(index) = found {
            let entry = &existing.as_ref().unwrap().entries()[index];
            if file.is_dir && entry.is_dir {
                continue;
            }
            let newer = match (file.modified, entry.modified) {
                (Some(new), Some(old)) => new > old + Duration::from_secs(2),
                _ => true,
            };
            if options.mode != AddMode::Replace && !newer {
                continue;
            }
            replaced.insert(index);
        } else if options.mode == AddMode::Freshen {
            continue;
        }
        fresh.push(file);
    }
    let mut items = Vec::new();
    let mut removed = false;
    if let Some(archive) = &existing {
        for (index, entry) in archive.entries().iter().enumerate() {
            if replaced.contains(&index) {
                continue;
            }
            if options.synchronize && !present.contains(&key(&entry.path)) {
                removed = true;
                continue;
            }
            items.push(Item::Keep(index, entry.path.clone()));
        }
    }
    let kept = items.len();
    if fresh.is_empty() && !removed && write_options.comment.is_none() {
        if existing.is_none() {
            return Err(Error::other("There are no files to add"));
        }
        return Ok(Added { paths: vec![dest.into()], kept, unchanged: true, ..Default::default() });
    }
    let sources: Vec<SourceFile> = fresh.clone();
    items.extend(fresh.into_iter().map(Item::Add));

    let written = rewrite(dest, items, existing, &mut write_options, host, control)?;
    finish(&written, options, old_time, &sources, host, control)?;

    let failed: HashSet<&PathBuf> = written.failed.iter().collect();
    let done: Vec<&SourceFile> = sources.iter().filter(|f| !failed.contains(&f.path)).collect();
    if options.test_after || options.delete_after != DeleteAfter::No {
        // Never delete originals on the strength of an archive nobody has read back.
        host.event(Event::Info("Testing the archive".into()));
        let mut archive = read::open(&written.paths[0], write_options.password.as_deref(), host)?;
        let all = (0..archive.entries().len()).collect();
        let tested = super::test::test(&mut archive, &all, host, control)?;
        if let Some((name, error)) = tested.errors.into_iter().next() {
            return Err(Error::corrupt(format!("the new archive failed its test at {name}: {error}")));
        }
    }
    if options.clear_archive_attribute {
        for file in done.iter().filter(|f| f.data.is_none()) {
            if let Some(a) = file.attributes.filter(|a| a & platform::ARCHIVE != 0) {
                let _ = platform::set_attributes(&file.path, a & 0x27 & !platform::ARCHIVE);
            }
        }
    }
    let added = done.len();
    remove_originals(&done, options, host);
    Ok(Added { paths: written.paths, size: written.size, added, kept, failed: written.failed, unchanged: false })
}

/// Writes the new version, keeping a self-extracting archive self-extracting.
fn rewrite(
    dest: &Path,
    items: Vec<Item>,
    existing: Option<Archive>,
    options: &mut WriteOptions,
    host: &dyn Host,
    control: &Control,
) -> Result<Written> {
    let mut module = None;
    if let Some(archive) = existing.as_ref().filter(|a| a.info().sfx_size > 0 && options.sfx.is_none()) {
        let source = crate::source::Source::file(dest)?;
        let config = crate::sfx::find(&source)?.and_then(|e| e.config).ok_or_else(|| {
            Error::unsupported("Self-extracting archives made by other programs can't be changed")
        })?;
        let stub = source.read_at(0, archive.info().sfx_size as usize)?;
        let path = std::env::temp_dir().join(format!("rustrar-{:08x}.sfx.tmp", rand::random::<u32>()));
        // Never over something that is already there, such as a link planted in a shared folder.
        let made = std::fs::File::options().write(true).create_new(true).open(&path);
        made.and_then(|mut f| std::io::Write::write_all(&mut f, &stub)).at(&path)?;
        options.sfx = Some(write::Sfx { module: path.clone(), config });
        module = Some(path);
    }
    let result = write::write(dest, items, existing, options, host, control);
    if let Some(path) = module {
        let _ = std::fs::remove_file(path);
    }
    result
}

fn finish(
    written: &Written,
    options: &AddOptions,
    old_time: Option<std::time::SystemTime>,
    sources: &[SourceFile],
    host: &dyn Host,
    control: &Control,
) -> Result<()> {
    let time = match options.time {
        ArchiveTime::Current => None,
        ArchiveTime::Keep => old_time,
        ArchiveTime::Newest => sources.iter().filter_map(|f| f.modified).max(),
    };
    if time.is_some() {
        for path in &written.paths {
            platform::set_metadata(path, time, None, None, None, None).at(path)?;
        }
    }
    refresh_recovery(&written.paths, options.recovery, host, control)
}

/// Creates recovery data, or brings what there is up to date with the changed archive.
fn refresh_recovery(paths: &[PathBuf], percent: Option<u32>, host: &dyn Host, control: &Control) -> Result<()> {
    let file = par2::path_for(&paths[0]);
    let percent = match percent {
        Some(p) => p,
        None if file.exists() => match par2::percentage(&file) {
            Ok(p) => p,
            Err(_) => return Ok(()),
        },
        None => return Ok(()),
    };
    host.event(Event::Info(format!("Adding {percent}% recovery data")));
    par2::create(paths, &file, percent, control)?;
    Ok(())
}

fn remove_originals(files: &[&SourceFile], options: &AddOptions, host: &dyn Host) {
    if options.delete_after == DeleteAfter::No {
        return;
    }
    let warn = |path: &Path, e: String| host.event(Event::Warning(format!("Can't delete {}: {e}", path.display())));
    for file in files.iter().filter(|f| !f.is_dir && f.data.is_none()) {
        let result = match options.delete_after {
            DeleteAfter::RecycleBin => trash::delete(&file.path).map_err(|e| e.to_string()),
            DeleteAfter::Wipe => wipe(&file.path).map_err(|e| e.to_string()),
            _ => {
                platform::clear_read_only(&file.path);
                std::fs::remove_file(&file.path).map_err(|e| e.to_string())
            }
        };
        if let Err(e) = result {
            warn(&file.path, e);
        }
    }
    if options.keep_folders {
        return;
    }
    let mut folders: Vec<&Path> = files.iter().filter(|f| f.is_dir).map(|f| f.path.as_path()).collect();
    folders.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for folder in folders {
        // Fails if something in it wasn't archived, which is as it should be.
        let _ = std::fs::remove_dir(folder);
    }
}

/// Overwrites a file with zeros before deleting it.
pub fn wipe(path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    // A link is removed, never written through: the zeros would land in the file it points to.
    if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        return std::fs::remove_file(path);
    }
    platform::clear_read_only(path);
    let mut open = std::fs::OpenOptions::new();
    open.write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, libc::O_NOFOLLOW);
    let mut file = open.open(path)?;
    let mut left = file.metadata()?.len();
    let zeros = vec![0u8; 1 << 20];
    while left > 0 {
        let n = left.min(zeros.len() as u64) as usize;
        file.write_all(&zeros[..n])?;
        left -= n as u64;
    }
    file.sync_all()?;
    drop(file);
    std::fs::remove_file(path)
}

/// Settings for changing an existing archive without adding anything.
fn options_for(archive: &Archive, options: &WriteOptions) -> Result<WriteOptions> {
    Ok(WriteOptions {
        target: target_of(archive.info())?,
        password: options.password.clone().filter(|_| archive.entries().iter().any(|e| e.encrypted)),
        volume: None,
        sfx: None,
        ..options.clone()
    })
}

/// Deletes entries. Deleting everything deletes the archive.
pub fn delete(
    archive: Archive,
    remove: &HashSet<usize>,
    options: &WriteOptions,
    host: &dyn Host,
    control: &Control,
) -> Result<usize> {
    let mut options = options_for(&archive, options)?;
    // A folder goes with everything in it.
    let folders: Vec<String> = remove
        .iter()
        .map(|&i| &archive.entries()[i])
        .filter(|e| e.is_dir)
        .map(|e| e.path.clone() + "/")
        .collect();
    let items: Vec<Item> = archive
        .entries()
        .iter()
        .enumerate()
        .filter(|(i, e)| !remove.contains(i) && !folders.iter().any(|f| e.path.starts_with(f)))
        .map(|(i, e)| Item::Keep(i, e.path.clone()))
        .collect();
    let removed = archive.entries().len() - items.len();
    let path = archive.path.clone();
    if items.is_empty() {
        drop(archive);
        std::fs::remove_file(&path).at(&path)?;
        let _ = std::fs::remove_file(par2::path_for(&path));
        return Ok(removed);
    }
    if removed > 0 {
        let written = rewrite(&path, items, Some(archive), &mut options, host, control)?;
        refresh_recovery(&written.paths, None, host, control)?;
    }
    Ok(removed)
}

/// Renames entries, given as pairs of old and new names. Renaming a folder moves its contents.
pub fn rename(
    archive: Archive,
    names: &[(String, String)],
    options: &WriteOptions,
    host: &dyn Host,
    control: &Control,
) -> Result<usize> {
    let mut options = options_for(&archive, options)?;
    let mut changed = 0;
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for (index, entry) in archive.entries().iter().enumerate() {
        let mut path = entry.path.clone();
        for (from, to) in names {
            let (from, to) = (crate::mask::normalize(from), crate::mask::normalize(to));
            if to.is_empty() || to.split('/').any(|p| p == "..") {
                return Err(Error::other(format!("Invalid name: {to}")));
            }
            let (path_key, from_key) = (key(&path), key(&from));
            if path_key == from_key {
                path = to;
            } else if path_key.starts_with(&(from_key + "/")) {
                path = format!("{to}{}", &path[from.len()..]);
            } else {
                continue;
            }
            changed += 1;
            break;
        }
        if !seen.insert(key(&path)) {
            return Err(Error::other(format!("The archive already has {path}")));
        }
        items.push(Item::Keep(index, path));
    }
    if changed > 0 {
        let path = archive.path.clone();
        let written = rewrite(&path, items, Some(archive), &mut options, host, control)?;
        refresh_recovery(&written.paths, None, host, control)?;
    }
    Ok(changed)
}

/// Sets the archive comment; an empty one removes it.
pub fn comment(
    archive: Archive,
    text: &str,
    options: &WriteOptions,
    host: &dyn Host,
    control: &Control,
) -> Result<()> {
    let mut options = options_for(&archive, options)?;
    if !options.target.supports_comment() {
        let name = options.target.label();
        return Err(Error::unsupported(format!("{name} archives can't hold a comment. ZIP archives can")));
    }
    options.comment = Some(text.to_string());
    let items = archive.entries().iter().enumerate().map(|(i, e)| Item::Keep(i, e.path.clone())).collect();
    let path = archive.path.clone();
    let written = rewrite(&path, items, Some(archive), &mut options, host, control)?;
    refresh_recovery(&written.paths, None, host, control)
}

/// Turns an archive into a self-extracting one, or back.
pub fn to_sfx(archive: Archive, sfx: write::Sfx, host: &dyn Host, control: &Control) -> Result<PathBuf> {
    let target = target_of(archive.info())?;
    if archive.info().sfx_size > 0 {
        return Err(Error::other("The archive is already self-extracting"));
    }
    let dest = archive.path.with_extension(if cfg!(windows) { "exe" } else { "sfx" });
    let options = WriteOptions { target, sfx: Some(sfx), ..Default::default() };
    let source = crate::source::Source::file(&archive.path)?;
    options.validate()?;
    let _ = (host, control);
    // The archive itself stays byte for byte the same.
    let sfx = options.sfx.as_ref().unwrap();
    let temp = platform::temp_beside(&dest);
    let made = (|| -> Result<()> {
        let mut out = platform::create_new(&temp).at(&temp)?;
        let start = std::io::copy(&mut std::fs::File::open(&sfx.module).at(&sfx.module)?, &mut out)?;
        std::io::copy(&mut source.reader(), &mut out)?;
        crate::sfx::write_footer(&mut out, start, source.len(), &sfx.config)?;
        platform::replace_file(&temp, &dest).at(&dest)
    })();
    if made.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    made.map(|()| dest)
}

pub fn from_sfx(archive: Archive) -> Result<PathBuf> {
    let source = crate::source::Source::file(&archive.path)?;
    let embedded = crate::sfx::find(&source)?.ok_or_else(|| Error::other("The archive is not self-extracting"))?;
    let extension = match archive.info().format {
        Format::SevenZip => "7z",
        Format::Zip => "zip",
        Format::Rar => "rar",
        Format::Cab => "cab",
        _ => return Err(Error::unsupported("This self-extracting archive can't be converted")),
    };
    let dest = archive.path.with_extension(extension);
    if dest.symlink_metadata().is_ok() {
        return Err(Error::other(format!("{} already exists", dest.display())));
    }
    let mut out = platform::create_new(&dest).at(&dest)?;
    std::io::copy(&mut source.window(embedded.offset, embedded.len).reader(), &mut out)?;
    Ok(dest)
}
