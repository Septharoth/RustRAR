use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};

use tar::{Builder, EntryType, Header};

use super::stream::{Finish, Plain, encoder};
use super::{Item, Job, SourceFile, Tracked, describe, pull};
use crate::entry::Link;
use crate::error::Result;

/// Gives exactly `left` bytes, whatever happens to the file meanwhile: the size is already
/// written, and a different amount would garble everything after it.
struct Exact<R> {
    inner: R,
    left: u64,
}
impl<R: Read> Read for Exact<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let want = self.left.min(out.len() as u64) as usize;
        if want == 0 {
            return Ok(0);
        }
        let mut n = self.inner.read(&mut out[..want])?;
        if n == 0 {
            out[..want].fill(0);
            n = want;
        }
        self.left -= n as u64;
        Ok(n)
    }
}

fn append<W: Write>(tar: &mut Builder<W>, file: &SourceFile, hard: Option<&str>, data: &mut dyn Read) -> Result<()> {
    let mut header = Header::new_gnu();
    let default = if file.is_dir { 0o755 } else { 0o644 };
    // Without a mode, the read-only attribute is the closest thing.
    let read_only = file.attributes.is_some_and(|a| a & 1 != 0) && !file.is_dir;
    header.set_mode(file.mode.map_or(if read_only { 0o444 } else { default }, |m| m & 0o7777));
    header.set_mtime(file.modified.map_or(0, |t| crate::time::to_unix(t).max(0) as u64));
    header.set_uid(0);
    header.set_gid(0);
    header.set_size(0);
    if let Some(target) = hard.or(file.link.as_deref()) {
        header.set_entry_type(if hard.is_some() { EntryType::Link } else { EntryType::Symlink });
        tar.append_link(&mut header, &file.name, target)?;
    } else if file.is_dir {
        header.set_entry_type(EntryType::Directory);
        tar.append_data(&mut header, format!("{}/", file.name), io::empty())?;
    } else {
        header.set_entry_type(EntryType::Regular);
        header.set_size(file.size);
        tar.append_data(&mut header, &file.name, Exact { inner: data, left: file.size })?;
    }
    Ok(())
}

pub(crate) fn write<W: Write + Send>(out: &mut W, items: Vec<Item>, job: &mut Job) -> Result<()> {
    let encoder: Box<dyn Finish + '_> = match job.options.target.codec() {
        Some(codec) => encoder(codec, job.options, out, None)?,
        None => Box::new(Plain(out)),
    };
    let mut tar = Builder::new(encoder);

    let kept: HashMap<usize, &String> =
        items.iter().filter_map(|i| if let Item::Keep(n, name) = i { Some((*n, name)) } else { None }).collect();
    if let Some(archive) = job.existing.take().filter(|_| !kept.is_empty()) {
        let entries = archive.entries().to_vec();
        let wanted: HashSet<usize> = kept.keys().copied().collect();
        pull(&mut *archive.reader, &wanted, job.control, |data| {
            while let Some(index) = data.next()? {
                let file = describe(&entries[index], kept[&index]);
                let hard = match &entries[index].link {
                    Some(Link::Hard(target)) => Some(target.as_str()),
                    _ => None,
                };
                append(&mut tar, &file, hard, &mut data.entry(index))?;
            }
            Ok(())
        })?;
    }
    for item in &items {
        let Item::Add(file) = item else { continue };
        job.control.check()?;
        job.control.set_current(&file.name);
        if file.is_dir || file.link.is_some() {
            append(&mut tar, file, None, &mut io::empty())?;
        } else {
            match file.open() {
                Ok(data) => append(&mut tar, file, None, &mut Tracked { inner: data, control: job.control })?,
                Err(e) => {
                    job.fail(file, &e);
                    continue;
                }
            }
        }
        job.added(&file.name);
    }
    tar.into_inner()?.finish()?;
    Ok(())
}
