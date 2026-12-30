use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, Write};
use std::sync::Arc;

use sevenz_rust2::encoder_options::{
    AesEncoderOptions, BrotliOptions, Bzip2Options, DeflateOptions, EncoderOptions, Lz4Options, Lzma2Options,
    LzmaOptions, PpmdOptions, ZstandardOptions,
};
use sevenz_rust2::{
    ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, NtTime, Password, SourceReader, prepare_block,
};

use super::{Item, Job, Method, SourceFile, Tracked, WriteOptions, describe, is_incompressible, ordered, pull};
use crate::error::{Error, Result};
use crate::read::SevenReader;

/// Code that the x86 filter helps with.
const EXECUTABLE: &[&str] = &["exe", "dll", "sys", "ocx", "scr", "cpl", "ax", "efi", "drv", "node", "pyd"];

fn fail(e: sevenz_rust2::Error) -> Error {
    match e {
        sevenz_rust2::Error::Io(e, _) => Error::from(e),
        other => Error::other(other.to_string()),
    }
}

/// Dictionary: as asked, but no larger than the data and what memory allows.
fn dictionary(options: &WriteOptions, total: u64) -> u32 {
    let default: u64 = [1 << 20, 4 << 20, 32 << 20, 64 << 20, 128 << 20][options.level.clamp(1, 5) as usize - 1];
    let wanted = options.dictionary.unwrap_or(default).clamp(64 << 10, 1 << 30);
    // Match finders need up to about 12 times the dictionary.
    let affordable = (crate::platform::free_memory() / 24).max(1 << 20);
    wanted.min(total.max(64 << 10).next_power_of_two()).min(affordable) as u32
}

/// Dictionary and chunk size for LZMA2, where each thread compresses a chunk of its own. Smaller
/// chunks keep more threads busy, larger ones find more repetitions.
fn chunks(options: &WriteOptions, dict: u64, total: u64, threads: usize) -> (u32, u64) {
    let least = match options.dictionary {
        // Asked for: then it should be of use.
        Some(_) => dict,
        None => [4 << 20, 8 << 20, 8 << 20, 24 << 20, 64 << 20][options.level.clamp(1, 5) as usize - 1],
    };
    let chunk = total.div_ceil(threads.max(1) as u64).clamp(least, (dict * 3).max(least));
    (dict.min(chunk.next_power_of_two()) as u32, chunk)
}

fn compression(options: &WriteOptions, total: u64, threads: usize) -> EncoderConfiguration {
    let level = [1, 3, 6, 7, 9][options.level.clamp(1, 5) as usize - 1];
    let pick = |levels: [u32; 5]| levels[options.level.clamp(1, 5) as usize - 1];
    let (method, options): (EncoderMethod, EncoderOptions) = match options.method {
        _ if options.level == 0 => return EncoderConfiguration::new(EncoderMethod::COPY),
        Method::Store => return EncoderConfiguration::new(EncoderMethod::COPY),
        Method::Lzma => {
            let mut o = LzmaOptions::from_level(level);
            o.set_dictionary_size(dictionary(options, total));
            (EncoderMethod::LZMA, EncoderOptions::Lzma(o))
        }
        Method::Zstd => (EncoderMethod::ZSTD, ZstandardOptions::from_level(pick([1, 3, 7, 13, 19])).into()),
        Method::Bzip2 => (EncoderMethod::BZIP2, Bzip2Options::from_level(level).into()),
        Method::Deflate => (EncoderMethod::DEFLATE, DeflateOptions::from_level(level).into()),
        Method::Ppmd => (EncoderMethod::PPMD, PpmdOptions::from_level(level).into()),
        Method::Brotli => (EncoderMethod::BROTLI, BrotliOptions::from_quality_window(pick([1, 4, 6, 9, 11]), 22).into()),
        Method::Lz4 => (EncoderMethod::LZ4, Lz4Options::default().into()),
        Method::Auto | Method::Lzma2 | Method::Xz => {
            let (dict, chunk) = chunks(options, dictionary(options, total) as u64, total, threads);
            let per_thread = dict as u64 * 12 + chunk * 2;
            let affordable = (crate::platform::free_memory() / 2 / per_thread).max(1);
            let threads = (threads as u64).min(affordable).min(total.div_ceil(chunk).max(1)) as u32;
            let mut o = if threads > 1 {
                Lzma2Options::from_level_mt(level, threads, chunk)
            } else {
                Lzma2Options::from_level(level)
            };
            o.set_dictionary_size(dict);
            (EncoderMethod::LZMA2, o.into())
        }
    };
    EncoderConfiguration::new(method).with_options(options)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    General,
    Executable,
    Stored,
}

fn methods(options: &WriteOptions, kind: Kind, total: u64, threads: usize, aes: &Option<AesEncoderOptions>) -> Vec<EncoderConfiguration> {
    let mut out = Vec::new();
    if let Some(aes) = aes {
        out.push(EncoderConfiguration::new(EncoderMethod::AES256_SHA256).with_options(EncoderOptions::Aes(aes.clone())));
    }
    if kind == Kind::Stored {
        out.push(EncoderConfiguration::new(EncoderMethod::COPY));
        return out;
    }
    out.push(compression(options, total, threads));
    if kind == Kind::Executable && options.level > 0 {
        out.push(EncoderConfiguration::new(EncoderMethod::BCJ_X86_FILTER));
    }
    out
}

fn entry(file: &SourceFile, options: &WriteOptions) -> ArchiveEntry {
    let mut e = if file.is_dir { ArchiveEntry::new_directory(&file.name) } else { ArchiveEntry::new_file(&file.name) };
    let time = |t| NtTime::from(crate::time::to_filetime(t));
    if let Some(t) = file.modified {
        (e.has_last_modified_date, e.last_modified_date) = (true, time(t));
    }
    if let Some(t) = file.created.filter(|_| options.save_created) {
        (e.has_creation_date, e.creation_date) = (true, time(t));
    }
    if let Some(t) = file.accessed.filter(|_| options.save_accessed) {
        (e.has_access_date, e.access_date) = (true, time(t));
    }
    let mut attributes = file.attributes.unwrap_or(0) & 0x7fff | if file.is_dir { 0x10 } else { 0 };
    let mode = match (&file.link, file.mode) {
        (Some(_), m) => Some(0o120000 | m.unwrap_or(0o777) & 0o7777),
        (None, m) => m,
    };
    if let Some(mode) = mode {
        attributes |= 0x8000 | mode << 16;
    }
    (e.has_windows_attributes, e.windows_attributes) = (attributes != 0, attributes);
    e.has_stream = !file.is_dir && (file.size > 0 || file.link.is_some());
    e
}

/// Reports each file as the solid block reaches it.
struct Announced<'a> {
    inner: Option<Box<dyn Read + Send + 'a>>,
    file: &'a SourceFile,
    control: &'a crate::Control,
    host: &'a dyn crate::Host,
    begun: bool,
}
impl Read for Announced<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if !self.begun {
            self.begun = true;
            self.control.set_current(&self.file.name);
            if self.inner.is_none() {
                // Opened only now: a solid block can hold more files than can be open at once.
                self.inner = Some(self.file.open()?);
            }
        }
        let Some(inner) = &mut self.inner else { return Ok(0) };
        let n = inner.read(out)?;
        self.control.advance(n as u64)?;
        if n == 0 && !out.is_empty() {
            self.inner = None;
            self.control.file_done();
            self.host.event(crate::Event::File { verb: "Adding", name: &self.file.name, result: Ok(()) });
        }
        Ok(n)
    }
}

pub(crate) fn write<W: Write + Seek>(out: &mut W, items: Vec<Item>, job: &mut Job) -> Result<()> {
    let options = job.options;
    let mut existing = job.existing.take();
    // Data copied raw stays encrypted with the old password, so the names use it too.
    let old_password = existing.as_ref().and_then(|a| a.password.clone());
    let old_names_encrypted = existing.as_ref().is_some_and(|a| a.info().encrypted_names);
    let password = options.password.clone().or(old_password.clone().filter(|_| old_names_encrypted));
    let aes = password.as_deref().map(|p| AesEncoderOptions::new(Password::from(p)));
    let threads = options.threads();

    let mut writer = ArchiveWriter::new(out).map_err(fail)?;
    writer.set_encrypt_header(options.encrypt_names || old_names_encrypted);

    let mut keep: Vec<(usize, String)> = Vec::new();
    let mut add: Vec<SourceFile> = Vec::new();
    for item in items {
        match item {
            Item::Keep(index, name) => keep.push((index, name)),
            Item::Add(file) => add.push(file),
        }
    }

    if let Some(archive) = existing.as_mut().filter(|_| !keep.is_empty()) {
        keep_entries(&mut writer, archive, keep, options, &aes, old_password == password, threads, job)?;
    }

    // Open each file once up front, so one that can't be read doesn't spoil a solid block.
    let mut files = Vec::with_capacity(add.len());
    let mut streamless = Vec::new();
    for file in add {
        job.control.check()?;
        if file.is_dir || file.size == 0 && file.link.is_none() {
            if !file.is_dir && file.data.is_none() {
                if let Err(e) = file.open() {
                    job.fail(&file, &e);
                    continue;
                }
            }
            streamless.push(file);
            continue;
        }
        if let Err(e) = file.open() {
            job.fail(&file, &e);
            continue;
        }
        let ext = file.name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
        let kind = if options.level == 0 || options.method == Method::Store || is_incompressible(&file, options) {
            Kind::Stored
        } else if EXECUTABLE.contains(&ext.as_str()) && matches!(options.method, Method::Auto | Method::Lzma2 | Method::Lzma) {
            Kind::Executable
        } else {
            Kind::General
        };
        files.push((kind, ext, file));
    }

    if options.solid {
        if options.keep_order {
            files.sort_by_key(|(kind, ..)| *kind);
        } else {
            // Similar files next to each other compress better.
            files.sort_by(|a, b| {
                let base = |f: &SourceFile| f.name.rsplit('/').next().unwrap_or("").to_lowercase();
                (a.0, &a.1).cmp(&(b.0, &b.1)).then_with(|| base(&a.2).cmp(&base(&b.2)))
            });
        }
        for group in files.chunk_by(|a, b| a.0 == b.0) {
            let total = group.iter().map(|(.., f)| f.size).sum();
            writer.set_content_methods(methods(options, group[0].0, total, threads, &aes));
            // Stored files gain nothing from sharing a block, and apart they unpack in parallel.
            let per_block = if group[0].0 == Kind::Stored { 1 } else { group.len() };
            for block in group.chunks(per_block) {
                let entries = block.iter().map(|(.., f)| entry(f, options)).collect();
                let readers = block
                    .iter()
                    .map(|(.., file)| {
                        SourceReader::new(Announced {
                            inner: None,
                            file,
                            control: job.control,
                            host: job.host,
                            begun: false,
                        })
                    })
                    .collect();
                writer.push_archive_entries(entries, readers).map_err(fail)?;
            }
        }
    } else {
        separate_blocks(&mut writer, &files, options, &aes, threads, job)?;
    }

    set_header_encryption(&mut writer, &aes);
    for file in &streamless {
        writer.push_archive_entry::<&[u8]>(entry(file, options), None).map_err(fail)?;
        job.added(&file.name);
    }
    writer.finish()?;
    Ok(())
}

/// The names are encrypted with whatever the content methods hold when the archive is finished.
fn set_header_encryption<W: Write + Seek>(writer: &mut ArchiveWriter<W>, aes: &Option<AesEncoderOptions>) {
    let mut methods = Vec::new();
    if let Some(aes) = aes {
        methods.push(EncoderConfiguration::new(EncoderMethod::AES256_SHA256).with_options(EncoderOptions::Aes(aes.clone())));
    }
    methods.push(EncoderConfiguration::new(EncoderMethod::LZMA2));
    writer.set_content_methods(methods);
}

/// One block per file: small ones compressed side by side in memory, large ones streamed.
fn separate_blocks<W: Write + Seek>(
    writer: &mut ArchiveWriter<W>,
    files: &[(Kind, String, SourceFile)],
    options: &WriteOptions,
    aes: &Option<AesEncoderOptions>,
    threads: usize,
    job: &mut Job,
) -> Result<()> {
    const IN_MEMORY: u64 = 32 << 20;
    let (control, host) = (job.control, job.host);
    let small = |i: usize| files[i].2.size <= IN_MEMORY;
    // The encoder needs much more memory than the file.
    let weight = |i: usize| if small(i) { files[i].2.size * 13 + (1 << 20) } else { 0 };
    let budget = (crate::platform::free_memory() / 3).max(256 << 20);
    let work = |i: usize| {
        let (kind, _, file) = &files[i];
        small(i).then(|| {
            let reader = Announced { inner: None, file, control, host, begun: false };
            let methods = Arc::new(methods(options, *kind, file.size, 1, aes));
            prepare_block(methods, vec![entry(file, options)], vec![SourceReader::new(reader)]).map_err(fail)
        })
    };
    ordered(files.len(), threads, budget, &weight, &work, |i, block| {
        match block {
            Some(block) => {
                writer.push_prepared_block(block?).map_err(fail)?;
            }
            None => {
                let (kind, _, file) = &files[i];
                writer.set_content_methods(methods(options, *kind, file.size, threads, aes));
                let reader = Announced { inner: None, file, control, host, begun: false };
                writer.push_archive_entry(entry(file, options), Some(reader)).map_err(fail)?;
            }
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
fn keep_entries<W: Write + Seek>(
    writer: &mut ArchiveWriter<W>,
    archive: &mut crate::read::Archive,
    keep: Vec<(usize, String)>,
    options: &WriteOptions,
    aes: &Option<AesEncoderOptions>,
    same_password: bool,
    threads: usize,
    job: &mut Job,
) -> Result<()> {
    let names: HashMap<usize, String> = keep.into_iter().collect();
    let mut repack: HashSet<usize> = HashSet::new();
    match archive.reader.as_any().and_then(|r| r.downcast_mut::<SevenReader>()) {
        Some(seven) => {
            let mut blocks: Vec<Vec<usize>> = vec![Vec::new(); seven.archive.blocks.len()];
            for (index, file) in seven.archive.files.iter().enumerate() {
                if !file.has_stream {
                    if let Some(name) = names.get(&index) {
                        let e = ArchiveEntry { name: name.clone(), ..file.clone() };
                        writer.push_archive_entry::<&[u8]>(e, None).map_err(fail)?;
                    }
                } else if let Some(block) = seven.archive.stream_map.file_block_index[index] {
                    blocks[block].push(index);
                }
            }
            let mut source = seven.source.reader();
            for (block, members) in blocks.iter().enumerate() {
                job.control.check()?;
                let kept: Vec<usize> = members.iter().copied().filter(|i| names.contains_key(i)).collect();
                if kept.is_empty() {
                    continue;
                }
                let encrypted = seven.archive.is_file_encrypted(kept[0]);
                // Copying raw keeps the old password, which won't do if a new one is wanted.
                if kept.len() == members.len() && (!encrypted || same_password || options.password.is_none()) {
                    let mut order = kept.iter();
                    writer
                        .push_raw_block(&seven.archive, block, &mut source, |_| names[order.next().unwrap()].clone())
                        .map_err(fail)?;
                } else {
                    repack.extend(kept);
                }
            }
        }
        None => repack.extend(names.keys()),
    }
    if repack.is_empty() {
        return Ok(());
    }
    // Part of a solid block is going away: unpack and compress what stays.
    let encrypted = repack.iter().any(|&i| archive.entries()[i].encrypted);
    let aes = match (aes, &archive.password) {
        (Some(aes), _) => Some(aes.clone()),
        (None, Some(p)) if encrypted => Some(AesEncoderOptions::new(Password::from(p.as_str()))),
        _ => None,
    };
    let mut order: Vec<usize> = repack.iter().copied().collect();
    order.sort_unstable();
    let entries = archive.entries().to_vec();
    let total: u64 = order.iter().filter_map(|&i| entries[i].size).sum();
    job.control.total_bytes.fetch_add(total, std::sync::atomic::Ordering::Relaxed);
    writer.set_content_methods(methods(options, Kind::General, total, threads, &aes));
    pull(&mut *archive.reader, &repack, job.control, |data| {
        let mut batch_entries = Vec::new();
        let mut readers = Vec::new();
        for &index in &order {
            let mut e = entry(&describe(&entries[index], &names[&index]), options);
            if entries[index].is_dir || entries[index].size == Some(0) {
                e.has_stream = false;
                writer.push_archive_entry::<&[u8]>(e, None).map_err(fail)?;
                continue;
            }
            e.has_stream = true;
            batch_entries.push(e);
            readers.push(SourceReader::new(Tracked { inner: data.entry(index), control: job.control }));
        }
        if !batch_entries.is_empty() {
            writer.push_archive_entries(batch_entries, readers).map_err(fail)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_keep_the_threads_busy() {
        let options = |level, dictionary| WriteOptions { level, dictionary, ..Default::default() };
        // 240 MB for 24 threads.
        let (dict, chunk) = chunks(&options(3, None), 32 << 20, 240 << 20, 24);
        assert_eq!((dict, chunk), (16 << 20, 10 << 20));
        // Best compression comes before speed, and a dictionary asked for is used in full.
        assert_eq!(chunks(&options(5, None), 128 << 20, 240 << 20, 24).1, 64 << 20);
        assert_eq!(chunks(&options(3, Some(128 << 20)), 128 << 20, 240 << 20, 24), (128 << 20, 128 << 20));
        // Large archives have enough for everyone.
        assert_eq!(chunks(&options(3, None), 32 << 20, 1 << 40, 24), (32 << 20, 96 << 20));
    }
}
