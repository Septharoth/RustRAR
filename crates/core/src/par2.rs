//! Recovery data in the open PAR2 format.
//!
//! RAR keeps its recovery record inside the archive, in a format of its own. RustRAR writes a
//! `.par2` file next to the archive instead: it works for every format and for sets of volumes,
//! survives damage to the archive's own headers, and any PAR2 program can use it.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use md5::{Digest, Md5};

use crate::control::Control;
use crate::error::{Error, PathContext, Result};

type Hash = [u8; 16];

const MAGIC: &[u8; 8] = b"PAR2\0PKT";
const MAIN: &Hash = b"PAR 2.0\0Main\0\0\0\0";
const FILE_DESC: &Hash = b"PAR 2.0\0FileDesc";
const IFSC: &Hash = b"PAR 2.0\0IFSC\0\0\0\0";
const RECOVERY: &Hash = b"PAR 2.0\0RecvSlic";
const CREATOR: &Hash = b"PAR 2.0\0Creator\0";

fn md5(data: &[u8]) -> Hash {
    Md5::digest(data).into()
}

// ---------------------------------------------------------------- GF(2^16)

struct Tables {
    log: Vec<u16>,
    exp: Vec<u16>,
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut log = vec![0u16; 65536];
        let mut exp = vec![0u16; 65535 * 2];
        let mut x = 1u32;
        for i in 0..65535 {
            exp[i] = x as u16;
            exp[i + 65535] = x as u16;
            log[x as usize] = i as u16;
            x <<= 1;
            if x & 0x10000 != 0 {
                x ^= 0x1100b;
            }
        }
        Tables { log, exp }
    })
}

fn mul(a: u16, b: u16) -> u16 {
    if a == 0 || b == 0 {
        return 0;
    }
    let t = tables();
    t.exp[t.log[a as usize] as usize + t.log[b as usize] as usize]
}

fn inverse(a: u16) -> u16 {
    let t = tables();
    t.exp[(65535 - t.log[a as usize] as usize) % 65535]
}

fn power(a: u16, n: u32) -> u16 {
    let t = tables();
    t.exp[(t.log[a as usize] as u64 * n as u64 % 65535) as usize]
}

/// The constant of each input slice: powers of two whose order is 65535.
fn constants(count: usize) -> Vec<u16> {
    let t = tables();
    (1..65535usize)
        .filter(|n| n % 3 != 0 && n % 5 != 0 && n % 17 != 0 && n % 257 != 0)
        .map(|n| t.exp[n])
        .take(count)
        .collect()
}

/// `out ^= input * factor`, over little-endian 16-bit words.
fn mul_add(out: &mut [u8], input: &[u8], factor: u16) {
    debug_assert_eq!(out.len(), input.len());
    if factor == 0 {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 was just detected, and the slices have the same length.
        unsafe { mul_add_avx2(out, input, factor) };
        return;
    }
    mul_add_scalar(out, input, factor);
}

fn mul_add_scalar(out: &mut [u8], input: &[u8], factor: u16) {
    let mut low = [0u16; 256];
    let mut high = [0u16; 256];
    for i in 0..256u16 {
        low[i as usize] = mul(i, factor);
        high[i as usize] = mul(i << 8, factor);
    }
    for (o, i) in out.as_chunks_mut::<2>().0.iter_mut().zip(input.as_chunks::<2>().0) {
        let product = low[i[0] as usize] ^ high[i[1] as usize];
        o[0] ^= product as u8;
        o[1] ^= (product >> 8) as u8;
    }
}

/// Multiplies by looking up each of a word's four nibbles, 16 words at a time.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn mul_add_avx2(out: &mut [u8], input: &[u8], factor: u16) {
    use std::arch::x86_64::*;
    let mut tables = [[[0u8; 16]; 2]; 4];
    for (nibble, table) in tables.iter_mut().enumerate() {
        for value in 0..16u16 {
            let product = mul(value << (nibble * 4), factor);
            table[0][value as usize] = product as u8;
            table[1][value as usize] = (product >> 8) as u8;
        }
    }
    let load = |t: &[u8; 16]| unsafe { _mm256_broadcastsi128_si256(_mm_loadu_si128(t.as_ptr().cast())) };
    let t: [[__m256i; 2]; 4] = std::array::from_fn(|i| [load(&tables[i][0]), load(&tables[i][1])]);
    let nibble = _mm256_set1_epi8(15);
    let low_byte = _mm256_set1_epi16(0xff);
    let whole = out.len() / 32 * 32;
    for at in (0..whole).step_by(32) {
        // SAFETY: `at + 32` is within both slices.
        unsafe {
            let words = _mm256_loadu_si256(input.as_ptr().add(at).cast());
            let even = _mm256_and_si256(words, nibble);
            let odd = _mm256_and_si256(_mm256_srli_epi16(words, 4), nibble);
            // Each word is four nibbles n0..n3: n0 and n2 are in `even`, n1 and n3 in `odd`.
            let n0 = _mm256_and_si256(even, low_byte);
            let n2 = _mm256_srli_epi16(even, 8);
            let n1 = _mm256_and_si256(odd, low_byte);
            let n3 = _mm256_srli_epi16(odd, 8);
            let mut low = _mm256_setzero_si256();
            let mut high = _mm256_setzero_si256();
            for (n, t) in [n0, n1, n2, n3].into_iter().zip(&t) {
                low = _mm256_xor_si256(low, _mm256_shuffle_epi8(t[0], n));
                high = _mm256_xor_si256(high, _mm256_shuffle_epi8(t[1], n));
            }
            let product = _mm256_or_si256(_mm256_and_si256(low, low_byte), _mm256_slli_epi16(high, 8));
            let target = out.as_mut_ptr().add(at).cast::<__m256i>();
            _mm256_storeu_si256(target, _mm256_xor_si256(_mm256_loadu_si256(target), product));
        }
    }
    mul_add_scalar(&mut out[whole..], &input[whole..], factor);
}

// ---------------------------------------------------------------- packets

fn packet(set: &Hash, kind: &Hash, body: &[u8]) -> Vec<u8> {
    debug_assert_eq!(body.len() % 4, 0);
    let mut out = Vec::with_capacity(64 + body.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(64 + body.len() as u64).to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    out.extend_from_slice(set);
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    let hash = md5(&out[32..]);
    out[16..32].copy_from_slice(&hash);
    out
}

#[derive(Clone, Debug)]
struct Member {
    id: Hash,
    name: String,
    len: u64,
    hash: Hash,
    /// MD5 and CRC-32 of each slice.
    slices: Vec<(Hash, u32)>,
}

impl Member {
    fn slice_count(&self, slice: u64) -> usize {
        self.len.div_ceil(slice) as usize
    }
}

/// Ids are ordered as little-endian numbers.
fn order(id: &Hash) -> Hash {
    let mut id = *id;
    id.reverse();
    id
}

pub fn path_for(archive: &Path) -> PathBuf {
    let base = archive.with_extension("");
    let numbered = archive.extension().is_some_and(|e| e.len() == 3 && e.to_string_lossy().bytes().all(|b| b.is_ascii_digit()));
    let mut name = if numbered { base.into_os_string() } else { archive.as_os_str().to_owned() };
    name.push(".par2");
    PathBuf::from(name)
}

/// The recovery data for an archive or one of its volumes, if it exists.
pub fn find_for(archive: &Path) -> Option<PathBuf> {
    let is_par2 = archive.extension().is_some_and(|e| e.eq_ignore_ascii_case("par2"));
    if is_par2 {
        return Some(archive.to_path_buf());
    }
    [path_for(archive), archive.with_extension("par2")].into_iter().find(|p| p.is_file())
}

/// Writes recovery data for `files`, able to restore about `percent` percent of them.
pub fn create(files: &[PathBuf], out: &Path, percent: u32, control: &Control) -> Result<()> {
    let sizes = files.iter().map(|f| Ok(f.metadata().at(f)?.len())).collect::<Result<Vec<u64>>>()?;
    let total: u64 = sizes.iter().sum();
    if total == 0 {
        return Err(Error::other("There is nothing to protect"));
    }
    // About 2000 slices: finer ones find smaller damage, but take longer.
    let mut slice = (total.div_ceil(2000)).next_multiple_of(4).max(512);
    while sizes.iter().map(|s| s.div_ceil(slice)).sum::<u64>() > 32000 {
        slice *= 2;
    }
    let slices: u64 = sizes.iter().map(|s| s.div_ceil(slice)).sum();
    let recovery = (slices * percent.clamp(1, 1000) as u64).div_ceil(100).clamp(1, 32768) as usize;
    control.begin(files.len() as u64, total);

    // First pass: checksums.
    let mut members = Vec::new();
    for path in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        control.set_current(&name);
        let mut reader = BufReader::with_capacity(1 << 20, File::open(path).at(path)?);
        let mut whole = Md5::new();
        let mut start = Vec::new();
        let mut len = 0u64;
        let mut slices = Vec::new();
        let mut buf = vec![0u8; slice as usize];
        loop {
            let n = read_full(&mut reader, &mut buf).at(path)?;
            if n == 0 {
                break;
            }
            whole.update(&buf[..n]);
            if start.len() < 16384 {
                start.extend_from_slice(&buf[..n.min(16384 - start.len())]);
            }
            len += n as u64;
            buf[n..].fill(0);
            slices.push((md5(&buf), crc32fast::hash(&buf)));
            control.advance(n as u64)?;
        }
        let start_hash = md5(&start);
        let mut id = start_hash.to_vec();
        id.extend_from_slice(&len.to_le_bytes());
        id.extend_from_slice(name.as_bytes());
        let member = Member { id: md5(&id), name, len, hash: whole.finalize().into(), slices };
        members.push((member, start_hash, path));
    }
    members.sort_by_key(|(m, ..)| order(&m.id));

    let mut main = slice.to_le_bytes().to_vec();
    main.extend_from_slice(&(members.len() as u32).to_le_bytes());
    for (m, ..) in &members {
        main.extend_from_slice(&m.id);
    }
    let set = md5(&main);
    let mut critical = packet(&set, MAIN, &main);
    for (m, start_hash, _) in &members {
        let mut body = m.id.to_vec();
        body.extend_from_slice(&m.hash);
        body.extend_from_slice(start_hash);
        body.extend_from_slice(&m.len.to_le_bytes());
        body.extend_from_slice(m.name.as_bytes());
        body.resize(body.len().next_multiple_of(4), 0);
        critical.extend(packet(&set, FILE_DESC, &body));
        let mut body = m.id.to_vec();
        for (hash, crc) in &m.slices {
            body.extend_from_slice(hash);
            body.extend_from_slice(&crc.to_le_bytes());
        }
        critical.extend(packet(&set, IFSC, &body));
    }

    let temp = crate::platform::temp_beside(out);
    let result = (|| -> Result<()> {
        let mut file = BufWriter::with_capacity(1 << 20, crate::platform::create_new(&temp).at(&temp)?);
        file.write_all(&critical).at(&temp)?;
        // As many recovery slices per pass as fit in memory.
        let budget = (crate::platform::free_memory() / 3).clamp(64 << 20, 8 << 30);
        let per_pass = (budget / slice).clamp(1, recovery as u64) as usize;
        let passes = recovery.div_ceil(per_pass) as u64;
        control.total_bytes.fetch_add(total * passes, Relaxed);
        let constants = constants(slices as usize);
        for first in (0..recovery).step_by(per_pass) {
            let exponents: Vec<u32> = (first..recovery.min(first + per_pass)).map(|e| e as u32).collect();
            let mut blocks = vec![vec![0u8; slice as usize]; exponents.len()];
            let mut index = 0;
            for (m, _, path) in &members {
                let mut reader = File::open(path).at(path)?;
                let count = m.slice_count(slice);
                let mut at = 0;
                while at < count {
                    // A batch of input for each round of threads.
                    let batch = (count - at).min((64 << 20) / slice as usize + 1);
                    let mut data = vec![0u8; batch * slice as usize];
                    let n = read_full(&mut reader, &mut data).at(path)?;
                    let factors = &constants[index..index + batch];
                    accumulate(&mut blocks, &data, slice as usize, |out, input| power(factors[input], exponents[out]));
                    at += batch;
                    index += batch;
                    control.advance(n as u64)?;
                }
            }
            for (exponent, block) in exponents.iter().zip(&blocks) {
                let mut body = exponent.to_le_bytes().to_vec();
                body.extend_from_slice(block);
                file.write_all(&packet(&set, RECOVERY, &body)).at(&temp)?;
            }
        }
        // A second copy, in case the first is damaged.
        file.write_all(&critical).at(&temp)?;
        let mut creator = format!("RustRAR {}", crate::VERSION).into_bytes();
        creator.resize(creator.len().next_multiple_of(4), 0);
        file.write_all(&packet(&set, CREATOR, &creator)).at(&temp)?;
        file.into_inner().map_err(|e| Error::Io(e.into_error()))?.sync_all().at(&temp)?;
        crate::platform::replace_file(&temp, out).at(out)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Adds each input slice times a factor to each output, sharing the outputs between threads.
fn accumulate(outputs: &mut [Vec<u8>], data: &[u8], slice: usize, factor: impl Fn(usize, usize) -> u16 + Sync) {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let next = AtomicUsize::new(0);
    let outputs: Vec<Mutex<&mut Vec<u8>>> = outputs.iter_mut().map(Mutex::new).collect();
    std::thread::scope(|scope| {
        for _ in 0..threads.min(outputs.len()) {
            scope.spawn(|| {
                loop {
                    let o = next.fetch_add(1, Relaxed);
                    let Some(output) = outputs.get(o) else { return };
                    let mut output = output.lock().unwrap();
                    // In pieces that stay in the cache across all inputs.
                    for from in (0..slice).step_by(32 << 10) {
                        let to = slice.min(from + (32 << 10));
                        for (i, input) in data.chunks_exact(slice).enumerate() {
                            mul_add(&mut output[from..to], &input[from..to], factor(o, i));
                        }
                    }
                }
            });
        }
    });
}

fn read_full(reader: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match reader.read(&mut buf[n..])? {
            0 => break,
            m => n += m,
        }
    }
    Ok(n)
}

#[derive(Default)]
struct Set {
    slice: u64,
    members: Vec<Member>,
    /// File and offset of each recovery slice, by exponent.
    recovery: BTreeMap<u32, (PathBuf, u64)>,
}

/// Reads all intact packets of a `.par2` file and its `.volN+M.par2` companions.
fn load(path: &Path) -> Result<Set> {
    let mut paths = vec![path.to_path_buf()];
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
    let base = stem.rsplit_once(".vol").map_or(stem.as_str(), |(b, _)| b).to_string();
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    for entry in std::fs::read_dir(folder).at(folder)?.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.starts_with(&base) && name.ends_with(".par2") && Some(entry.file_name().as_os_str()) != path.file_name() {
            paths.push(entry.path());
        }
    }
    let mut set_id: Option<Hash> = None;
    let mut main: Option<(u64, Vec<Hash>)> = None;
    let mut descriptions: HashMap<Hash, (Hash, u64, String)> = HashMap::new();
    let mut checksums: HashMap<Hash, Vec<(Hash, u32)>> = HashMap::new();
    let mut recovery = BTreeMap::new();
    for path in paths {
        let mut file = BufReader::with_capacity(1 << 16, File::open(&path).at(&path)?);
        let end = file.get_ref().metadata().at(&path)?.len();
        let mut at = 0u64;
        while at + 64 <= end {
            file.seek(SeekFrom::Start(at))?;
            let mut head = [0u8; 64];
            file.read_exact(&mut head)?;
            let len = u64::from_le_bytes(head[8..16].try_into().unwrap());
            if &head[..8] != MAGIC || len < 64 || len % 4 != 0 || at + len > end || len > 1 << 31 {
                // Damaged: look for the next packet.
                match find_magic(&mut file, at + 1)? {
                    Some(next) => at = next,
                    None => break,
                }
                continue;
            }
            let mut body = vec![0u8; len as usize - 64];
            file.read_exact(&mut body)?;
            let mut hasher = Md5::new();
            hasher.update(&head[32..]);
            hasher.update(&body);
            let set: Hash = head[32..48].try_into().unwrap();
            if head[16..32] != hasher.finalize()[..] {
                at += 1;
                match find_magic(&mut file, at)? {
                    Some(next) => at = next,
                    None => break,
                }
                continue;
            }
            let start = at;
            at += len;
            if *set_id.get_or_insert(set) != set {
                continue;
            }
            let kind: &Hash = head[48..64].try_into().unwrap();
            let hash = |i: usize| -> Hash { body[i..i + 16].try_into().unwrap() };
            match kind {
                MAIN if body.len() >= 12 => {
                    let slice = u64::from_le_bytes(body[..8].try_into().unwrap());
                    let count = u32::from_le_bytes(body[8..12].try_into().unwrap()) as usize;
                    if slice == 0 || slice % 4 != 0 || body.len() < 12 + count * 16 {
                        return Err(Error::corrupt("bad PAR2 data"));
                    }
                    main = Some((slice, (0..count).map(|i| hash(12 + i * 16)).collect()));
                }
                FILE_DESC if body.len() >= 56 => {
                    let len = u64::from_le_bytes(body[48..56].try_into().unwrap());
                    let name = crate::names::decode(&body[56..]).trim_end_matches('\0').to_string();
                    descriptions.insert(hash(0), (hash(16), len, name));
                }
                IFSC if body.len() >= 16 => {
                    let list = body[16..]
                        .chunks_exact(20)
                        .map(|c| (c[..16].try_into().unwrap(), u32::from_le_bytes(c[16..].try_into().unwrap())))
                        .collect();
                    checksums.insert(hash(0), list);
                }
                RECOVERY if body.len() > 4 => {
                    let exponent = u32::from_le_bytes(body[..4].try_into().unwrap());
                    recovery.entry(exponent).or_insert((path.clone(), start + 68));
                }
                _ => {}
            }
        }
    }
    let (slice, ids) = main.ok_or_else(|| Error::corrupt("the recovery data is too damaged to use"))?;
    let members = ids
        .iter()
        .map(|id| {
            let (hash, len, name) = descriptions.get(id)?.clone();
            let slices = checksums.get(id)?.clone();
            let member = Member { id: *id, name, len, hash, slices };
            (member.slices.len() == member.slice_count(slice)).then_some(member)
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| Error::corrupt("the recovery data is too damaged to use"))?;
    Ok(Set { slice, members, recovery })
}

fn find_magic(file: &mut BufReader<File>, from: u64) -> Result<Option<u64>> {
    file.seek(SeekFrom::Start(from))?;
    let mut buf = vec![0u8; 1 << 16];
    let mut at = from;
    let mut kept = 0;
    loop {
        let n = file.read(&mut buf[kept..])?;
        if n == 0 {
            return Ok(None);
        }
        let len = kept + n;
        if let Some(i) = buf[..len].windows(8).position(|w| w == MAGIC) {
            return Ok(Some(at + i as u64));
        }
        kept = len.min(7);
        buf.copy_within(len - kept..len, 0);
        at += (len - kept) as u64;
    }
}

/// Recovery slices as a percentage of the data.
pub fn percentage(path: &Path) -> Result<u32> {
    let set = load(path)?;
    let slices: usize = set.members.iter().map(|m| m.slices.len()).sum();
    // `create` rounds up, so this has to round down to get the same number.
    Ok((set.recovery.len() * 100 / slices.max(1)).max(1) as u32)
}

#[derive(Clone, Debug)]
pub struct Status {
    pub damaged_files: Vec<String>,
    pub damaged_slices: usize,
    pub recovery_slices: usize,
}

impl Status {
    pub fn is_intact(&self) -> bool {
        self.damaged_files.is_empty()
    }
    pub fn is_repairable(&self) -> bool {
        self.damaged_slices <= self.recovery_slices
    }
}

/// Where each slice of a file can be read from: an offset in the damaged file.
struct Located {
    path: PathBuf,
    intact: bool,
    slices: Vec<Option<u64>>,
}

fn locate(set: &Set, folder: &Path, control: &Control) -> Result<Vec<Located>> {
    control.begin(set.members.len() as u64, set.members.iter().map(|m| m.len).sum());
    set.members
        .iter()
        .map(|m| {
            // Only the name: a crafted file must not reach other folders.
            let name = m.name.rsplit(['/', '\\']).next().unwrap_or("");
            let path = folder.join(crate::names::safe_component(name));
            control.set_current(name);
            locate_member(m, path, set.slice as usize, control)
        })
        .collect()
}

fn locate_member(m: &Member, path: PathBuf, slice: usize, control: &Control) -> Result<Located> {
    let mut slices = vec![None; m.slices.len()];
    let Ok(file) = File::open(&path) else {
        return Ok(Located { path, intact: false, slices });
    };
    let actual = file.metadata().at(&path)?.len();
    let mut reader = BufReader::with_capacity(1 << 20, file);
    let mut whole = Md5::new();
    let mut buf = vec![0u8; slice];
    let mut found = 0;
    for (index, (hash, crc)) in m.slices.iter().enumerate() {
        let n = read_full(&mut reader, &mut buf).at(&path)?;
        whole.update(&buf[..n]);
        buf[n..].fill(0);
        // Whatever follows the end of the file as it should be is not part of the last slice.
        let expected = (m.len - index as u64 * slice as u64).min(slice as u64) as usize;
        buf[expected..].fill(0);
        if n > 0 && crc32fast::hash(&buf) == *crc && md5(&buf) == *hash {
            slices[index] = Some(index as u64 * slice as u64);
            found += 1;
        }
        control.advance(n as u64)?;
    }
    let intact = actual == m.len && found == m.slices.len() && <Hash>::from(whole.finalize()) == m.hash;
    if !intact && found < m.slices.len() && actual > 0 {
        find_moved(m, &path, slice, &mut slices, control)?;
    }
    Ok(Located { path, intact, slices })
}

/// Bytes inserted or lost move everything after them. Looks for the missing slices at every
/// offset, with a rolling checksum.
fn find_moved(m: &Member, path: &Path, slice: usize, slices: &mut [Option<u64>], control: &Control) -> Result<()> {
    let data = std::fs::metadata(path).at(path)?.len();
    if data < slice as u64 {
        return Ok(());
    }
    let mut wanted: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, (_, crc)) in m.slices.iter().enumerate() {
        if slices[i].is_none() {
            wanted.entry(*crc).or_default().push(i);
        }
    }
    // CRC-32 without its initial and final inversion is linear, so bytes can be removed again.
    let step = |crc: u32, b: u8| -> u32 { crc_table()[((crc ^ b as u32) & 255) as usize] ^ (crc >> 8) };
    let zeros = crc32fast::hash(&vec![0u8; slice]);
    let leaving: Vec<u32> = (0..=255u8)
        .map(|b| (0..slice).fold(step(0, b), |crc, _| step(crc, 0)))
        .collect();

    let mut reader = BufReader::with_capacity(1 << 20, File::open(path).at(path)?);
    let mut window = vec![0u8; slice];
    reader.read_exact(&mut window).at(path)?;
    let mut crc = window.iter().fold(0, |c, &b| step(c, b));
    let (mut head, mut offset) = (0usize, 0u64);
    let mut left = wanted.values().map(Vec::len).sum::<usize>();
    let mut chunk = vec![0u8; 1 << 16];
    loop {
        if let Some(list) = wanted.get_mut(&(crc ^ zeros)) {
            let mut whole = Md5::new();
            whole.update(&window[head..]);
            whole.update(&window[..head]);
            let hash: Hash = whole.finalize().into();
            list.retain(|&i| {
                let hit = m.slices[i].0 == hash;
                if hit {
                    slices[i] = Some(offset);
                    left -= 1;
                }
                !hit
            });
            if left == 0 {
                return Ok(());
            }
        }
        // One byte at a time, but read in chunks.
        let at = (offset % chunk.len() as u64) as usize;
        if at == 0 {
            control.check()?;
            let n = read_full(&mut reader, &mut chunk).at(path)?;
            if n < chunk.len() {
                chunk.truncate(n.max(1));
                if n == 0 {
                    return Ok(());
                }
                // The last chunk is shorter, so finish it here.
                for &b in &chunk[..n] {
                    crc = step(crc, b) ^ leaving[window[head] as usize];
                    window[head] = b;
                    head = (head + 1) % slice;
                    offset += 1;
                    if let Some(list) = wanted.get_mut(&(crc ^ zeros)) {
                        let mut whole = Md5::new();
                        whole.update(&window[head..]);
                        whole.update(&window[..head]);
                        let hash: Hash = whole.finalize().into();
                        list.retain(|&i| {
                            let hit = m.slices[i].0 == hash;
                            if hit {
                                slices[i] = Some(offset);
                            }
                            !hit
                        });
                    }
                }
                return Ok(());
            }
        }
        let b = chunk[at];
        crc = step(crc, b) ^ leaving[window[head] as usize];
        window[head] = b;
        head = (head + 1) % slice;
        offset += 1;
    }
}

fn crc_table() -> &'static [u32; 256] {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|i| (0..8).fold(i as u32, |c, _| if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 }))
    })
}

fn status(set: &Set, located: &[Located]) -> Status {
    Status {
        damaged_files: set.members.iter().zip(located).filter(|(_, l)| !l.intact).map(|(m, _)| m.name.clone()).collect(),
        damaged_slices: located.iter().flat_map(|l| &l.slices).filter(|s| s.is_none()).count(),
        recovery_slices: set.recovery.len(),
    }
}

/// Compares the protected files with their recovery data.
pub fn verify(path: &Path, control: &Control) -> Result<Status> {
    let set = load(path)?;
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let located = locate(&set, folder, control)?;
    Ok(status(&set, &located))
}

/// Restores damaged and missing files.
///
/// Damaged files are written as `fixed.<name>` to `out_dir`, leaving the original as it is.
/// Missing ones get their own name. Returns what was written; nothing if all was intact.
pub fn repair(path: &Path, out_dir: Option<&Path>, control: &Control) -> Result<Vec<PathBuf>> {
    let set = load(path)?;
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let located = locate(&set, folder, control)?;
    let status = status(&set, &located);
    if status.is_intact() {
        return Ok(Vec::new());
    }
    if !status.is_repairable() {
        return Err(Error::corrupt(format!(
            "{} blocks are damaged, and the recovery data can restore only {}",
            status.damaged_slices, status.recovery_slices
        )));
    }
    let slice = set.slice as usize;
    let total: usize = set.members.iter().map(|m| m.slices.len()).sum();
    let constants = constants(total);
    // Global numbers of the missing slices.
    let mut missing = Vec::new();
    let mut number = 0;
    for l in &located {
        for s in &l.slices {
            if s.is_none() {
                missing.push(number);
            }
            number += 1;
        }
    }
    let mut restored: Vec<Vec<u8>> = Vec::new();
    if !missing.is_empty() {
        let used: Vec<(u32, &(PathBuf, u64))> = set.recovery.iter().map(|(e, p)| (*e, p)).take(missing.len()).collect();
        let needed = missing.len() as u64 * set.slice * 2;
        if needed > crate::platform::free_memory() {
            return Err(Error::other(format!("Not enough memory to repair: {} MB needed", needed >> 20)));
        }
        let mut sums = Vec::with_capacity(used.len());
        for (_, (file, offset)) in &used {
            let mut f = File::open(file).at(file)?;
            f.seek(SeekFrom::Start(*offset)).at(file)?;
            let mut data = vec![0u8; slice];
            f.read_exact(&mut data).at(file)?;
            sums.push(data);
        }
        // Take the known slices out of each recovery slice; what remains depends on the missing.
        control.total_bytes.fetch_add(set.members.iter().map(|m| m.len).sum(), Relaxed);
        let mut number = 0;
        for (m, l) in set.members.iter().zip(&located) {
            let batch = (64 << 20) / slice + 1;
            for group in l.slices.chunks(batch) {
                let data = read_slices(m, l, slice, number, group, &located, &set)?;
                let factors: Vec<u16> = (0..group.len())
                    .map(|i| if group[i].is_some() { constants[number + i] } else { 0 })
                    .collect();
                accumulate(&mut sums, &data, slice, |o, i| if factors[i] == 0 { 0 } else { power(factors[i], used[o].0) });
                number += group.len();
                control.advance((group.len() * slice) as u64)?;
            }
        }
        let matrix: Vec<Vec<u16>> =
            used.iter().map(|(e, _)| missing.iter().map(|&n| power(constants[n], *e)).collect()).collect();
        let solved = invert(matrix).ok_or_else(|| Error::corrupt("the recovery data can't be solved"))?;
        restored = vec![vec![0u8; slice]; missing.len()];
        let joined: Vec<u8> = sums.concat();
        drop(sums);
        accumulate(&mut restored, &joined, slice, |o, i| solved[o][i]);
    }

    let out_dir = out_dir.unwrap_or(folder);
    std::fs::create_dir_all(out_dir).at(out_dir)?;
    let mut restored = restored.into_iter();
    let mut written = Vec::new();
    for (m, l) in set.members.iter().zip(&located) {
        if l.intact {
            continue;
        }
        let name = l.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let taken = |p: &Path| p.symlink_metadata().is_ok();
        let target = if taken(&l.path) { out_dir.join(format!("fixed.{name}")) } else { out_dir.join(name) };
        let target = if taken(&target) { crate::names::unused(&target) } else { target };
        let mut source = File::open(&l.path).ok();
        let mut out = BufWriter::with_capacity(1 << 20, crate::platform::create_new(&target).at(&target)?);
        let mut hash = Md5::new();
        let mut buf = vec![0u8; slice];
        for (i, place) in l.slices.iter().enumerate() {
            control.check()?;
            let len = (m.len - i as u64 * set.slice).min(set.slice) as usize;
            let data = match (place, &mut source) {
                (Some(offset), Some(f)) => {
                    f.seek(SeekFrom::Start(*offset)).at(&l.path)?;
                    read_full(f, &mut buf[..len]).at(&l.path)?;
                    &buf[..len]
                }
                _ => {
                    buf.copy_from_slice(&restored.next().expect("one for each missing slice"));
                    &buf[..len]
                }
            };
            hash.update(data);
            out.write_all(data).at(&target)?;
        }
        out.flush().at(&target)?;
        drop(out);
        if <Hash>::from(hash.finalize()) != m.hash {
            let _ = std::fs::remove_file(&target);
            return Err(Error::corrupt("the repaired file is still wrong"));
        }
        written.push(target);
    }
    Ok(written)
}

fn read_slices(
    m: &Member,
    l: &Located,
    slice: usize,
    first: usize,
    group: &[Option<u64>],
    located: &[Located],
    set: &Set,
) -> Result<Vec<u8>> {
    // Index of the group's first slice within its own file.
    let before: usize = set
        .members
        .iter()
        .zip(located)
        .take_while(|(_, other)| !std::ptr::eq(*other, l))
        .map(|(m, _)| m.slices.len())
        .sum();
    let start = first - before;
    let mut data = vec![0u8; group.len() * slice];
    if group.iter().all(Option::is_none) {
        return Ok(data);
    }
    let mut file = File::open(&l.path).at(&l.path)?;
    for (i, place) in group.iter().enumerate() {
        if let Some(offset) = place {
            let len = (m.len - (start + i) as u64 * slice as u64).min(slice as u64) as usize;
            file.seek(SeekFrom::Start(*offset)).at(&l.path)?;
            read_full(&mut file, &mut data[i * slice..][..len]).at(&l.path)?;
        }
    }
    Ok(data)
}

/// Gauss-Jordan elimination.
fn invert(mut a: Vec<Vec<u16>>) -> Option<Vec<Vec<u16>>> {
    let n = a.len();
    let mut out: Vec<Vec<u16>> = (0..n).map(|i| (0..n).map(|j| (i == j) as u16).collect()).collect();
    let add = |to: &mut [u16], from: &[u16], factor: u16| {
        for (t, f) in to.iter_mut().zip(from) {
            *t ^= mul(*f, factor);
        }
    };
    for column in 0..n {
        let pivot = (column..n).find(|&r| a[r][column] != 0)?;
        a.swap(column, pivot);
        out.swap(column, pivot);
        let factor = inverse(a[column][column]);
        a[column].iter_mut().chain(&mut out[column]).for_each(|v| *v = mul(*v, factor));
        let (row_a, row_out) = (a[column].clone(), out[column].clone());
        for r in 0..n {
            if r != column && a[r][column] != 0 {
                let factor = a[r][column];
                add(&mut a[r], &row_a, factor);
                add(&mut out[r], &row_out, factor);
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(len: usize, mut seed: u32) -> Vec<u8> {
        (0..len)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn field() {
        for a in [1u16, 2, 0x1234, 0xffff] {
            assert_eq!(mul(a, inverse(a)), 1);
        }
        // The first constants, from the specification.
        assert_eq!(constants(6), [2, 4, 16, 128, 256, 2048]);
        let data = noise(100, 1);
        let mut fast = noise(100, 2);
        let mut slow = fast.clone();
        mul_add(&mut fast, &data, 0x9d31);
        mul_add_scalar(&mut slow, &data, 0x9d31);
        assert_eq!(fast, slow);
    }

    #[test]
    fn repairs_damage_missing_volumes_and_shifts() {
        let dir = tempfile::tempdir().unwrap();
        let control = Control::new();
        let names = ["v.7z.001", "v.7z.002", "v.7z.003"];
        let files: Vec<PathBuf> = names.iter().map(|n| dir.path().join(n)).collect();
        let data: Vec<Vec<u8>> = (0..3).map(|i| noise(100_000 - i * 777, i as u32 + 5)).collect();
        for (f, d) in files.iter().zip(&data) {
            std::fs::write(f, d).unwrap();
        }
        let par = path_for(&files[0]);
        assert_eq!(par, dir.path().join("v.7z.par2"));
        create(&files, &par, 50, &control).unwrap();
        assert!(verify(&par, &control).unwrap().is_intact());
        assert_eq!(percentage(&par).unwrap(), 50);

        // One volume gone, and another with bytes changed.
        std::fs::remove_file(&files[1]).unwrap();
        let mut bad = data[2].clone();
        bad[5000..5100].fill(0);
        bad[98_000] ^= 1;
        std::fs::write(&files[2], &bad).unwrap();
        let fixed = repair(&par, None, &control).unwrap();
        assert_eq!(fixed.len(), 2);
        assert_eq!(std::fs::read(&files[1]).unwrap(), data[1]);
        assert_eq!(std::fs::read(dir.path().join("fixed.v.7z.003")).unwrap(), data[2]);

        // Bytes lost and added: only the slices around them have to be restored.
        let mut bad = data[2].clone();
        bad.drain(3000..3005);
        bad.splice(50_000..50_000, [1, 2, 3]);
        std::fs::write(&files[2], &bad).unwrap();
        let state = verify(&par, &control).unwrap();
        assert!(state.damaged_slices < 8, "{state:?}");
        assert!(state.is_repairable());
        let fixed = repair(&par, None, &control).unwrap();
        assert_eq!(std::fs::read(&fixed[0]).unwrap(), data[2]);

        // Too much.
        std::fs::remove_file(&files[0]).unwrap();
        std::fs::remove_file(&files[1]).unwrap();
        assert!(matches!(repair(&par, None, &control), Err(Error::Corrupt(_))));
    }
}
