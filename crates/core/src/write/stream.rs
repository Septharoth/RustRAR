//! Compressing one stream, for lone files and for TAR.

use std::io::{self, Write};
use std::num::NonZeroU64;

use super::{Item, Job, Tracked, WriteOptions};
use crate::error::{Error, Result};
use crate::format::Codec;

/// A compressor that must be told when the data ends.
pub(crate) trait Finish: Write {
    fn finish(self: Box<Self>) -> io::Result<()>;
}

macro_rules! finish {
    ($($type:ty),*) => {$(
        impl<W: Write> Finish for $type {
            fn finish(self: Box<Self>) -> io::Result<()> {
                (*self).finish().map(|_| ()).map_err(io::Error::other)
            }
        }
    )*};
}
finish!(
    flate2::write::GzEncoder<W>,
    bzip2::write::BzEncoder<W>,
    lzma_rust2::XzWriter<W>,
    lzma_rust2::LzmaWriter<W>,
    lzma_rust2::LzipWriter<W>,
    lz4_flex::frame::FrameEncoder<W>,
    zstd::stream::write::Encoder<'_, W>
);
impl<W: Write + Send> Finish for lzma_rust2::XzWriterMt<W> {
    fn finish(self: Box<Self>) -> io::Result<()> {
        (*self).finish().map(|_| ()).map_err(io::Error::other)
    }
}

pub(crate) struct Plain<W>(pub W);
impl<W: Write> Write for Plain<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
impl<W: Write> Finish for Plain<W> {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.0.flush()
    }
}

/// `name` and `modified` go into the GZIP header.
pub(crate) fn encoder<'a, W: Write + Send + 'a>(
    codec: Codec,
    options: &WriteOptions,
    out: W,
    header: Option<(&str, Option<std::time::SystemTime>)>,
) -> Result<Box<dyn Finish + 'a>> {
    let level = options.level.min(5) as usize;
    let threads = options.threads();
    let preset = [0, 1, 3, 6, 7, 9][level];
    let dictionary = |o: &mut lzma_rust2::LzmaOptions| {
        if let Some(d) = options.dictionary {
            o.dict_size = d.clamp(4096, 1 << 30) as u32;
        }
    };
    Ok(match codec {
        Codec::Gzip => {
            let mut builder = flate2::GzBuilder::new();
            if let Some((name, modified)) = header {
                builder = builder.filename(name.replace('\0', "_").into_bytes());
                if let Some(t) = modified {
                    builder = builder.mtime(crate::time::to_unix(t).clamp(0, u32::MAX as i64) as u32);
                }
            }
            Box::new(builder.write(out, flate2::Compression::new([0, 1, 3, 6, 8, 9][level])))
        }
        Codec::Bzip2 => Box::new(bzip2::write::BzEncoder::new(out, bzip2::Compression::new([1, 1, 5, 9, 9, 9][level]))),
        Codec::Xz => {
            let mut o = lzma_rust2::XzOptions::with_preset(preset);
            dictionary(&mut o.lzma_options);
            let dict = o.lzma_options.dict_size as u64;
            let block = (dict * 3).max(4 << 20);
            let affordable = crate::platform::free_memory() / 2 / (dict * 12 + block * 2);
            let threads = (threads as u64).min(affordable) as u32;
            if threads > 1 {
                o.set_block_size(NonZeroU64::new(block));
                Box::new(lzma_rust2::XzWriterMt::new(out, o, threads)?)
            } else {
                Box::new(lzma_rust2::XzWriter::new(out, o)?)
            }
        }
        Codec::Lzma => {
            let mut o = lzma_rust2::LzmaOptions::with_preset(preset);
            dictionary(&mut o);
            Box::new(lzma_rust2::LzmaWriter::new_use_header(out, &o, None)?)
        }
        Codec::Lzip => {
            let mut o = lzma_rust2::LzipOptions::with_preset(preset);
            dictionary(&mut o.lzma_options);
            Box::new(lzma_rust2::LzipWriter::new(out, o))
        }
        Codec::Lz4 => {
            let mut info = lz4_flex::frame::FrameInfo::new();
            info.content_checksum = true;
            Box::new(lz4_flex::frame::FrameEncoder::with_frame_info(info, out))
        }
        Codec::Zstd => {
            let mut e = zstd::stream::write::Encoder::new(out, [1, 1, 3, 9, 15, 19][level])?;
            e.include_checksum(true)?;
            if threads > 1 {
                e.multithread(threads.min(64) as u32)?;
            }
            if let Some(d) = options.dictionary {
                e.window_log(d.next_power_of_two().trailing_zeros().clamp(10, 27))?;
            }
            Box::new(e)
        }
        Codec::Lzw => return Err(Error::unsupported(".Z files can be unpacked but not created")),
    })
}

pub(crate) fn write<W: Write + Send>(out: &mut W, items: Vec<Item>, job: &mut Job) -> Result<()> {
    let Some(Item::Add(file)) = items.first() else {
        return Err(Error::unsupported("This format can't be updated; create it again instead"));
    };
    job.control.set_current(&file.name);
    let codec = job.options.target.codec().unwrap();
    let base = file.name.rsplit('/').next().unwrap_or("");
    let mut data = Tracked { inner: file.open()?, control: job.control };
    let mut encoder = encoder(codec, job.options, out, Some((base, file.modified)))?;
    io::copy(&mut data, &mut encoder)?;
    encoder.finish()?;
    job.added(&file.name);
    Ok(())
}
