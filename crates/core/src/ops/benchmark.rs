//! Measures compression and decompression speed.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use crate::error::{Error, Result};

/// Running totals, updated while the benchmark runs.
#[derive(Default)]
pub struct Benchmark {
    pub stop: AtomicBool,
    pub packed_bytes: AtomicU64,
    pub unpacked_bytes: AtomicU64,
    pub pack_micros: AtomicU64,
    pub unpack_micros: AtomicU64,
    pub errors: AtomicU64,
}

impl Benchmark {
    /// Compression speed in KB/s.
    pub fn pack_speed(&self) -> u64 {
        self.packed_bytes.load(Relaxed) * 1_000_000 / 1024 / self.pack_micros.load(Relaxed).max(1)
    }
    pub fn unpack_speed(&self) -> u64 {
        self.unpacked_bytes.load(Relaxed) * 1_000_000 / 1024 / self.unpack_micros.load(Relaxed).max(1)
    }

    /// Runs rounds until `stop` is set or `rounds` are done.
    pub fn run(&self, threads: usize, rounds: Option<usize>) -> Result<()> {
        let data = sample(8 << 20);
        let mut round = 0;
        while !self.stop.load(Relaxed) && rounds.is_none_or(|r| round < r) {
            round += 1;
            let started = Instant::now();
            let packed: Vec<std::io::Result<Vec<u8>>> = parallel(threads, |_| {
                let options = lzma_rust2::LzmaOptions::with_preset(5);
                let mut w = lzma_rust2::LzmaWriter::new_use_header(Vec::new(), &options, None)?;
                w.write_all(&data)?;
                w.finish()
            });
            let packed = packed.into_iter().collect::<std::io::Result<Vec<_>>>()?;
            self.pack_micros.fetch_add(started.elapsed().as_micros() as u64, Relaxed);
            self.packed_bytes.fetch_add((data.len() * threads) as u64, Relaxed);

            let started = Instant::now();
            let ok = parallel(threads, |i| {
                let mut out = Vec::with_capacity(data.len());
                lzma_rust2::LzmaReader::new_mem_limit(&packed[i][..], u32::MAX, None)
                    .and_then(|mut r| r.read_to_end(&mut out))
                    .is_ok()
                    && out == data
            });
            self.unpack_micros.fetch_add(started.elapsed().as_micros() as u64, Relaxed);
            self.unpacked_bytes.fetch_add((data.len() * threads) as u64, Relaxed);
            let wrong = ok.iter().filter(|ok| !**ok).count() as u64;
            if wrong > 0 {
                self.errors.fetch_add(wrong, Relaxed);
                return Err(Error::Checksum);
            }
        }
        Ok(())
    }
}

fn parallel<T: Send>(threads: usize, work: impl Fn(usize) -> T + Sync) -> Vec<T> {
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads).map(|i| { let work = &work; s.spawn(move || work(i)) }).collect();
        handles.into_iter().map(|h| h.join().expect("benchmark thread")).collect()
    })
}

/// Repeatable data that compresses about as well as a mix of text and programs.
fn sample(len: usize) -> Vec<u8> {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut out: Vec<u8> = Vec::with_capacity(len + 256);
    while out.len() < len {
        let r = next();
        if out.len() > 1024 && r % 3 != 0 {
            let distance = 1 + (next() as usize) % out.len().min(1 << (8 + r % 14));
            for _ in 0..4 + (r >> 8) % 24 {
                out.push(out[out.len() - distance]);
            }
        } else {
            for _ in 0..2 + (r >> 8) % 6 {
                out.push((next() % 96) as u8 + 32);
            }
        }
    }
    out.truncate(len);
    out
}
