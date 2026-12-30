//! Repairing damaged archives.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::add::AddOptions;
use super::convert::{TempFolder, convert};
use crate::control::{Control, Event, Host};
use crate::error::{Error, PathContext, Result};
use crate::format::{Format, Target};
use crate::names;
use crate::par2;
use crate::source::Source;
use crate::write::{self, Item, SourceFile, WriteOptions};

#[derive(Debug)]
pub enum Repaired {
    /// The recovery data says the archive is intact.
    NotDamaged,
    /// Restored exactly from recovery data.
    Fixed(Vec<PathBuf>),
    /// A new archive with the files that could still be read.
    Rebuilt { path: PathBuf, files: usize, lost: usize },
}

/// Repairs from recovery data if there is any, and otherwise saves what is readable. The damaged
/// archive is never changed.
pub fn repair(
    path: &Path,
    out_dir: &Path,
    password: Option<&str>,
    host: &dyn Host,
    control: &Control,
) -> Result<Repaired> {
    if let Some(recovery) = par2::find_for(path) {
        host.event(Event::Info(format!("Using recovery data in {}", recovery.display())));
        match par2::repair(&recovery, Some(out_dir), control) {
            Ok(done) if done.is_empty() => return Ok(Repaired::NotDamaged),
            Ok(done) => return Ok(Repaired::Fixed(done)),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => host.event(Event::Warning(format!("{e}. Saving what can still be read instead"))),
        }
    }
    let source = Source::file(path)?;
    let stem = names::archive_stem(path);
    let head = source.read_at(0, 0x8800)?;
    let is_zip = Format::detect(&head) == Some(Format::Zip)
        || path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"));
    if is_zip {
        return rebuild_zip(&source, &out_dir.join(format!("rebuilt.{stem}.zip")), host, control);
    }
    let to = out_dir.join(format!("rebuilt.{stem}.7z"));
    let to = if to.exists() { names::unused(&to) } else { to };
    let options = AddOptions::default();
    let (added, lost) = convert(path, &to, password, &options, true, host, control)?;
    Ok(Repaired::Rebuilt { path: to, files: added.added, lost })
}

/// Reads the files of a ZIP by their local headers, ignoring its directory.
fn rebuild_zip(source: &Source, to: &Path, host: &dyn Host, control: &Control) -> Result<Repaired> {
    let to = if to.exists() { names::unused(to) } else { to.to_path_buf() };
    let folder = to.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let temp = TempFolder::new(folder)?;
    let offsets = crate::read::zip::scan_local_headers(source)?;
    control.begin(offsets.len() as u64, 0);
    let mut items: Vec<Item> = Vec::new();
    let mut seen = std::collections::HashMap::new();
    let mut lost = 0;
    let mut done_to = 0;
    for (number, &offset) in offsets.iter().enumerate() {
        control.check()?;
        // Inside a file already read: a ZIP within the ZIP.
        if offset < done_to {
            continue;
        }
        let mut reader = source.reader();
        reader.seek(SeekFrom::Start(offset))?;
        let Ok(Some(mut file)) = zip::read::read_zipfile_from_stream(&mut reader) else {
            lost += 1;
            control.file_done();
            continue;
        };
        let name = names::decode(file.name_raw()).replace('\\', "/");
        control.set_current(&name);
        let is_dir = name.ends_with('/');
        let mut item = SourceFile {
            name: name.trim_end_matches('/').to_string(),
            is_dir,
            modified: file.last_modified().and_then(|d| crate::time::from_dos(d.datepart(), d.timepart())),
            ..Default::default()
        };
        let packed = file.compressed_size();
        if !is_dir {
            item.path = temp.path().join(number.to_string());
            let mut out = std::fs::File::create(&item.path).at(&item.path)?;
            let mut buf = vec![0u8; 1 << 18];
            let result = loop {
                control.check()?;
                match file.read(&mut buf) {
                    Ok(0) => break Ok(()),
                    Ok(n) => std::io::Write::write_all(&mut out, &buf[..n]).at(&item.path)?,
                    Err(e) => break Err(crate::read::read_error(e)),
                }
            };
            if let Err(e) = result {
                host.event(Event::File { verb: "Recovering", name: &name, result: Err(&e) });
                control.file_done();
                lost += 1;
                continue;
            }
            item.size = out.metadata()?.len();
        }
        drop(file);
        done_to = offset + 30 + packed;
        host.event(Event::File { verb: "Recovering", name: &name, result: Ok(()) });
        control.file_done();
        // An updated archive may hold a file twice; the later one counts.
        match seen.insert(item.name.clone(), items.len()) {
            Some(at) => {
                seen.insert(item.name.clone(), at);
                items[at] = Item::Add(item);
            }
            None => items.push(Item::Add(item)),
        }
    }
    if items.is_empty() {
        return Err(Error::corrupt("nothing could be recovered"));
    }
    let files = items.len();
    let options = WriteOptions { target: Target::Zip, ..Default::default() };
    write::write(&to, items, None, &options, host, control)?;
    Ok(Repaired::Rebuilt { path: to, files, lost })
}
