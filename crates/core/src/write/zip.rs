use std::collections::HashSet;
use std::io::{Read, Seek, Write, copy};

use zip::unstable::write::FileOptionsExt;
use zip::write::{ExtendedFileOptions, FileOptions, ZipFileBuilder};
use zip::{AesMode, CompressionMethod, DateTime, PreparedZipFile, ZipArchive, ZipWriter};

use super::{Item, Job, Method, SourceFile, Tracked, WriteOptions, describe, is_incompressible, ordered, pull};
use crate::error::{Error, Result};
use crate::read::ZipReader;
use crate::read::zip::convert;

/// Files up to this size are compressed in memory, several at a time.
const IN_MEMORY: u64 = 64 << 20;

fn method(options: &WriteOptions) -> (CompressionMethod, Option<i64>) {
    if options.level == 0 {
        return (CompressionMethod::Stored, None);
    }
    let pick = |levels: [i64; 5]| Some(levels[options.level.clamp(1, 5) as usize - 1]);
    match options.method {
        Method::Auto | Method::Deflate => (CompressionMethod::Deflated, pick([1, 3, 6, 8, 9])),
        Method::Bzip2 => (CompressionMethod::Bzip2, pick([1, 5, 9, 9, 9])),
        Method::Lzma => (CompressionMethod::Lzma, pick([1, 3, 6, 7, 9])),
        Method::Xz => (CompressionMethod::Xz, pick([1, 3, 6, 7, 9])),
        Method::Zstd => (CompressionMethod::Zstd, pick([1, 3, 7, 13, 19])),
        Method::Ppmd => (CompressionMethod::Ppmd, pick([1, 3, 6, 7, 9])),
        _ => (CompressionMethod::Stored, None),
    }
}

type Options<'k> = FileOptions<'k, 'static, ExtendedFileOptions>;

fn file_options(file: &SourceFile, options: &WriteOptions) -> Result<Options<'static>> {
    use chrono::{Datelike, Timelike};
    let mut out: Options = FileOptions::default();
    out = out.large_file(file.size >= 0xffff_0000);
    if let Some(time) = file.modified {
        let t = crate::time::local(time);
        let dos = DateTime::from_date_and_time(
            t.year().clamp(0, 9999) as u16,
            t.month() as u8,
            t.day() as u8,
            t.hour() as u8,
            t.minute() as u8,
            t.second().min(59) as u8,
        );
        if let Ok(dos) = dos {
            out = out.last_modified_time(dos);
        }
        // DOS times are local and even seconds only; NTFS times are exact.
        let ticks = crate::time::to_filetime;
        let created = file.created.filter(|_| options.save_created).map_or(0, ticks);
        let accessed = file.accessed.filter(|_| options.save_accessed).map_or(0, ticks);
        out = out.with_ntfs_times(ticks(time), accessed, created).map_err(convert)?;
    } else {
        out = out.last_modified_time(DateTime::default());
    }
    let attributes = file.attributes.unwrap_or(0) & 0x27 | if file.is_dir { 0x10 } else { 0 };
    let mode = match file.link {
        Some(_) => Some(0o120000 | file.mode.map_or(0o777, |m| m & 0o777)),
        None => file.mode,
    };
    if let Some(mode) = mode {
        out = out.system(zip::System::Unix).external_attributes(mode << 16 | attributes);
    } else {
        out = out.system(zip::System::Dos).external_attributes(attributes);
    }
    Ok(out)
}

fn encrypt<'k>(out: Options<'k>, options: &'k WriteOptions) -> Result<Options<'k>> {
    let Some(password) = &options.password else { return Ok(out) };
    if options.legacy_zip_encryption {
        FileOptionsExt::with_deprecated_encryption(out, password.as_bytes()).map_err(convert)
    } else {
        Ok(out.with_aes_encryption(AesMode::Aes256, password))
    }
}

enum Ready {
    Nothing,
    Plain(PreparedZipFile),
    /// A small archive holding just this file, encrypted.
    Encrypted(Vec<u8>),
    Stream { store: bool },
    Failed(Error),
}

/// Compresses a small file in memory.
fn prepare(file: &SourceFile, options: &WriteOptions, control: &crate::Control) -> Result<Ready> {
    control.check()?;
    if file.is_dir || file.link.is_some() {
        return Ok(Ready::Nothing);
    }
    let store = is_incompressible(file, options);
    if file.size > IN_MEMORY {
        return Ok(Ready::Stream { store });
    }
    let mut data = Vec::with_capacity(file.size as usize + 1);
    file.open()?
        .read_to_end(&mut data)
        .map_err(|e| Error::File(file.path.clone(), e))?;
    let (method, level) = if store || data.is_empty() { (CompressionMethod::Stored, None) } else { method(options) };
    let make = |method, level| -> Result<Ready> {
        let o = file_options(file, options)?.compression_method(method).compression_level(level);
        if options.password.is_some() {
            let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
            zip.start_file(&file.name, encrypt(o, options)?).map_err(convert)?;
            zip.write_all(&data)?;
            return Ok(Ready::Encrypted(zip.finish().map_err(convert)?.into_inner()));
        }
        let mut builder = ZipFileBuilder::new(&file.name, o).map_err(convert)?;
        builder.write_all(&data)?;
        Ok(Ready::Plain(builder.finish().map_err(convert)?))
    };
    let mut ready = make(method, level)?;
    if matches!(&ready, Ready::Plain(p) if method != CompressionMethod::Stored && p.compressed_size() >= data.len() as u64)
    {
        ready = make(CompressionMethod::Stored, None)?;
    }
    control.advance(data.len() as u64)?;
    Ok(ready)
}

pub(crate) fn write<W: Write + Seek>(out: &mut W, items: Vec<Item>, job: &mut Job) -> Result<()> {
    let options = job.options;
    let mut zip = ZipWriter::new(out).set_auto_large_file();
    let mut existing = job.existing.take();

    // Entries of a ZIP are copied as they are. Those of anything else have to be compressed.
    let is_foreign = existing.as_mut().is_some_and(|a| a.reader.as_any().is_none_or(|r| !r.is::<ZipReader>()));
    let foreign: HashSet<usize> = match is_foreign {
        true => items
            .iter()
            .filter_map(|i| if let Item::Keep(index, _) = i { Some(*index) } else { None })
            .collect(),
        false => HashSet::new(),
    };
    if !foreign.is_empty() {
        let archive = existing.as_mut().unwrap();
        let entries = archive.entries().to_vec();
        let names: std::collections::HashMap<usize, String> = items
            .iter()
            .filter_map(|i| if let Item::Keep(index, name) = i { Some((*index, name.clone())) } else { None })
            .collect();
        pull(&mut *archive.reader, &foreign, job.control, |data| {
            while let Some(index) = data.next()? {
                let file = describe(&entries[index], &names[&index]);
                add_stream(&mut zip, &file, options, false, &mut data.entry(index))?;
                job.added(&file.name);
            }
            Ok(())
        })?;
    }

    if let Some(comment) = &options.comment {
        zip.set_comment(comment.as_str()).map_err(convert)?;
    } else if let Some(comment) = existing.as_ref().and_then(|a| a.info().comment.clone()) {
        zip.set_comment(comment).map_err(convert)?;
    }

    let control = job.control;
    let files: Vec<Option<&SourceFile>> =
        items.iter().map(|i| if let Item::Add(f) = i { Some(f) } else { None }).collect();
    let weight = |i: usize| files[i].filter(|f| f.size <= IN_MEMORY).map_or(0, |f| f.size * 2 + 4096);
    let budget = (crate::platform::free_memory() / 4).clamp(IN_MEMORY * 2, 4 << 30);
    let work = |i: usize| match files[i] {
        Some(f) => prepare(f, options, control).unwrap_or_else(Ready::Failed),
        None => Ready::Nothing,
    };
    ordered(items.len(), options.threads(), budget, &weight, &work, |i, ready| {
        control.check()?;
        let file = match &items[i] {
            Item::Keep(index, _) if foreign.contains(index) => return Ok(()),
            Item::Keep(index, name) => {
                let reader = existing.as_mut().unwrap().reader.as_any().unwrap().downcast_mut::<ZipReader>().unwrap();
                let entry = reader.zip.by_index_raw(*index).map_err(convert)?;
                let name = if entry.is_dir() { format!("{name}/") } else { name.clone() };
                return zip.raw_copy_file_rename(entry, name).map_err(convert);
            }
            Item::Add(file) => file,
        };
        control.set_current(&file.name);
        match ready {
            Ready::Failed(Error::Cancelled) => return Err(Error::Cancelled),
            Ready::Failed(e) => {
                job.fail(file, &e);
                return Ok(());
            }
            Ready::Plain(p) => zip.add_prepared_file(p).map_err(convert)?,
            Ready::Encrypted(data) => {
                let mut one = ZipArchive::new(std::io::Cursor::new(data)).map_err(convert)?;
                zip.raw_copy_file(one.by_index_raw(0).map_err(convert)?).map_err(convert)?;
            }
            Ready::Stream { store } => {
                let opened = match file.open() {
                    Ok(r) => r,
                    Err(e) => {
                        job.fail(file, &e);
                        return Ok(());
                    }
                };
                add_stream(&mut zip, file, options, store, &mut Tracked { inner: opened, control })?;
            }
            Ready::Nothing => {
                let o = file_options(file, options)?;
                match &file.link {
                    Some(target) => zip.add_symlink(&file.name, target, o).map_err(convert)?,
                    None => zip.add_directory(&file.name, o).map_err(convert)?,
                }
            }
        }
        job.added(&file.name);
        Ok(())
    })?;
    zip.finish().map_err(convert)?;
    Ok(())
}

fn add_stream<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    file: &SourceFile,
    options: &WriteOptions,
    store: bool,
    data: &mut dyn Read,
) -> Result<()> {
    let o = file_options(file, options)?;
    if file.is_dir {
        return zip.add_directory(&file.name, o).map_err(convert);
    }
    if let Some(target) = &file.link {
        return zip.add_symlink(&file.name, target, o).map_err(convert);
    }
    let (method, level) = if store { (CompressionMethod::Stored, None) } else { method(options) };
    let o = encrypt(o.compression_method(method).compression_level(level), options)?;
    zip.start_file(&file.name, o).map_err(convert)?;
    copy(data, zip)?;
    Ok(())
}
