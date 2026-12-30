use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Format {
    #[default]
    Rar,
    Zip,
    SevenZip,
    Tar,
    /// A single compressed file.
    Stream(Codec),
    Cab,
    Lzh,
    Arj,
    Iso,
    Ar,
    Cpio,
    Uue,
}

/// Compression that wraps one stream: a lone file, or a TAR.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    Gzip,
    Bzip2,
    Xz,
    Lzma,
    Zstd,
    Lz4,
    Lzip,
    /// Unix `compress`, `.Z`.
    Lzw,
}

impl Codec {
    pub const ALL: [Codec; 8] =
        [Self::Gzip, Self::Bzip2, Self::Xz, Self::Lzma, Self::Zstd, Self::Lz4, Self::Lzip, Self::Lzw];

    pub fn name(self) -> &'static str {
        match self {
            Codec::Gzip => "GZIP",
            Codec::Bzip2 => "BZIP2",
            Codec::Xz => "XZ",
            Codec::Lzma => "LZMA",
            Codec::Zstd => "Zstandard",
            Codec::Lz4 => "LZ4",
            Codec::Lzip => "LZIP",
            Codec::Lzw => "Z",
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            Codec::Gzip => "gz",
            Codec::Bzip2 => "bz2",
            Codec::Xz => "xz",
            Codec::Lzma => "lzma",
            Codec::Zstd => "zst",
            Codec::Lz4 => "lz4",
            Codec::Lzip => "lz",
            Codec::Lzw => "Z",
        }
    }
    pub fn can_create(self) -> bool {
        self != Codec::Lzw
    }
    fn detect(head: &[u8]) -> Option<Codec> {
        Some(match head {
            [0x1f, 0x8b, 8, ..] => Codec::Gzip,
            [b'B', b'Z', b'h', b'1'..=b'9', 0x31, 0x41, 0x59, 0x26, ..] => Codec::Bzip2,
            [b'B', b'Z', b'h', b'1'..=b'9', 0x17, 0x72, 0x45, 0x38, ..] => Codec::Bzip2,
            [0xfd, b'7', b'z', b'X', b'Z', 0, ..] => Codec::Xz,
            [0x28, 0xb5, 0x2f, 0xfd, ..] => Codec::Zstd,
            [0x04, 0x22, 0x4d, 0x18, ..] => Codec::Lz4,
            [b'L', b'Z', b'I', b'P', 1, ..] => Codec::Lzip,
            [0x1f, 0x9d, ..] => Codec::Lzw,
            _ => return None,
        })
    }
}

/// What RustRAR can create.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Target {
    SevenZip,
    Zip,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    TarLz4,
    Gz,
    Bz2,
    Xz,
    Zst,
    Lz4,
    Lz,
}

impl Target {
    pub const ALL: [Target; 14] = [
        Self::SevenZip, Self::Zip, Self::Tar, Self::TarGz, Self::TarBz2, Self::TarXz, Self::TarZst,
        Self::TarLz4, Self::Gz, Self::Bz2, Self::Xz, Self::Zst, Self::Lz4, Self::Lz,
    ];
    /// The choices shown in dialogs; the rest hold only a single file.
    pub const MULTI: [Target; 8] = [
        Self::SevenZip, Self::Zip, Self::TarZst, Self::TarXz, Self::TarGz, Self::TarBz2, Self::TarLz4, Self::Tar,
    ];

    pub fn extension(self) -> &'static str {
        match self {
            Target::SevenZip => "7z",
            Target::Zip => "zip",
            Target::Tar => "tar",
            Target::TarGz => "tar.gz",
            Target::TarBz2 => "tar.bz2",
            Target::TarXz => "tar.xz",
            Target::TarZst => "tar.zst",
            Target::TarLz4 => "tar.lz4",
            Target::Gz => "gz",
            Target::Bz2 => "bz2",
            Target::Xz => "xz",
            Target::Zst => "zst",
            Target::Lz4 => "lz4",
            Target::Lz => "lz",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Target::SevenZip => "7Z",
            Target::Zip => "ZIP",
            Target::Tar => "TAR",
            Target::TarGz => "TAR.GZ",
            Target::TarBz2 => "TAR.BZ2",
            Target::TarXz => "TAR.XZ",
            Target::TarZst => "TAR.ZST",
            Target::TarLz4 => "TAR.LZ4",
            Target::Gz => "GZ",
            Target::Bz2 => "BZ2",
            Target::Xz => "XZ",
            Target::Zst => "ZST",
            Target::Lz4 => "LZ4",
            Target::Lz => "LZ",
        }
    }
    pub fn codec(self) -> Option<Codec> {
        Some(match self {
            Target::SevenZip | Target::Zip | Target::Tar => return None,
            Target::TarGz | Target::Gz => Codec::Gzip,
            Target::TarBz2 | Target::Bz2 => Codec::Bzip2,
            Target::TarXz | Target::Xz => Codec::Xz,
            Target::TarZst | Target::Zst => Codec::Zstd,
            Target::TarLz4 | Target::Lz4 => Codec::Lz4,
            Target::Lz => Codec::Lzip,
        })
    }
    pub fn is_tar(self) -> bool {
        matches!(
            self,
            Target::Tar | Target::TarGz | Target::TarBz2 | Target::TarXz | Target::TarZst | Target::TarLz4
        )
    }
    pub fn is_single_file(self) -> bool {
        self.codec().is_some() && !self.is_tar()
    }
    pub fn supports_encryption(self) -> bool {
        matches!(self, Target::SevenZip | Target::Zip)
    }
    pub fn supports_header_encryption(self) -> bool {
        self == Target::SevenZip
    }
    pub fn supports_comment(self) -> bool {
        self == Target::Zip
    }
    pub fn supports_solid(self) -> bool {
        self == Target::SevenZip
    }

    /// Reads a format name as typed on a command line: `7z`, `tar.gz`, `tgz`.
    pub fn parse(name: &str) -> Option<Target> {
        let name = name.trim_start_matches('.').to_ascii_lowercase();
        Self::ALL.into_iter().find(|t| t.extension() == name).or(match name.as_str() {
            "7zip" => Some(Target::SevenZip),
            "jar" | "cbz" | "epub" | "apk" | "xpi" | "zipx" => Some(Target::Zip),
            "cb7" => Some(Target::SevenZip),
            "tgz" => Some(Target::TarGz),
            "tbz" | "tbz2" => Some(Target::TarBz2),
            "txz" => Some(Target::TarXz),
            "tzst" => Some(Target::TarZst),
            _ => None,
        })
    }

    pub fn from_path(path: &Path) -> Option<Target> {
        let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        let mut parts = name.rsplit('.');
        let last = parts.next()?;
        let before = parts.next()?;
        // "a.tar.gz" has a stem before "tar"; "tar.gz" does not.
        if before == "tar" && parts.next().is_some() {
            if let Some(t) = Self::parse(&format!("tar.{last}")) {
                return Some(t);
            }
        }
        Self::parse(last)
    }
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Rar => "RAR",
            Format::Zip => "ZIP",
            Format::SevenZip => "7-Zip",
            Format::Tar => "TAR",
            Format::Stream(c) => c.name(),
            Format::Cab => "CAB",
            Format::Lzh => "LZH",
            Format::Arj => "ARJ",
            Format::Iso => "ISO",
            Format::Ar => "AR",
            Format::Cpio => "CPIO",
            Format::Uue => "UUE",
        }
    }

    /// Recognises an archive that starts at the beginning of `head`.
    pub fn detect(head: &[u8]) -> Option<Format> {
        if head.starts_with(b"Rar!\x1a\x07") || head.starts_with(b"RE~^") {
            return Some(Format::Rar);
        }
        if head.starts_with(b"7z\xbc\xaf\x27\x1c") {
            return Some(Format::SevenZip);
        }
        if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") || head.starts_with(b"PK\x07\x08PK") {
            return Some(Format::Zip);
        }
        if let Some(codec) = Codec::detect(head) {
            return Some(Format::Stream(codec));
        }
        if head.starts_with(b"MSCF\0\0\0\0") {
            return Some(Format::Cab);
        }
        if head.starts_with(b"!<arch>\n") {
            return Some(Format::Ar);
        }
        if head.starts_with(b"070701") || head.starts_with(b"070702") || head.starts_with(b"070707") {
            return Some(Format::Cpio);
        }
        if head.len() > 7 && head[2] == b'-' && head[6] == b'-' && matches!(&head[3..5], b"lh" | b"lz" | b"pm") {
            return Some(Format::Lzh);
        }
        if crate::read::arj::is_arj(head) {
            return Some(Format::Arj);
        }
        if head.len() >= 0x8006 && &head[0x8001..0x8006] == b"CD001" {
            return Some(Format::Iso);
        }
        if is_tar(head) {
            return Some(Format::Tar);
        }
        if crate::read::uue::is_uue(head) {
            return Some(Format::Uue);
        }
        None
    }

    /// For formats without a reliable signature.
    pub fn from_extension(path: &Path) -> Option<Format> {
        let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
        match ext.as_str() {
            "lzma" | "tlz" => Some(Format::Stream(Codec::Lzma)),
            _ => None,
        }
    }
}

/// Validates the checksum of the first TAR header, which old archives without "ustar" also have.
pub fn is_tar(head: &[u8]) -> bool {
    if head.len() < 512 || head[0] == 0 {
        return false;
    }
    let field = &head[148..156];
    let text: String = field.iter().map(|&b| b as char).filter(|c| ('0'..='7').contains(c)).collect();
    let Ok(stored) = u32::from_str_radix(&text, 8) else { return false };
    let sum: u32 = head[..512]
        .iter()
        .enumerate()
        .map(|(i, &b)| if (148..156).contains(&i) { 32 } else { b as u32 })
        .sum();
    stored == sum
}

/// Extensions the file manager treats as archives and offers to associate.
pub const ARCHIVE_EXTENSIONS: &[&str] = &[
    "rar", "zip", "7z", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst", "lz4", "lz", "lzma",
    "z", "cab", "lzh", "lha", "arj", "iso", "jar", "uue", "uu", "cpio", "deb", "ar", "001", "cbz", "cbr", "cb7",
    "r00", "zipx",
];

pub fn looks_like_archive(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| ARCHIVE_EXTENSIONS.contains(&e.to_string_lossy().to_ascii_lowercase().as_str()))
}
