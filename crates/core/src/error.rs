use std::io;
use std::path::PathBuf;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// An I/O error with the file it happened on.
    File(PathBuf, io::Error),
    /// The file isn't an archive we recognise.
    NotArchive,
    /// Recognised, but the operation isn't available for this format.
    Unsupported(String),
    PasswordRequired,
    BadPassword,
    /// The stored checksum doesn't match the unpacked data.
    Checksum,
    Corrupt(String),
    MissingVolume(PathBuf),
    Cancelled,
    Other(String),
}

impl Error {
    pub fn corrupt(msg: impl Into<String>) -> Self {
        Error::Corrupt(msg.into())
    }
    pub fn unsupported(msg: impl Into<String>) -> Self {
        Error::Unsupported(msg.into())
    }
    pub fn other(msg: impl Into<String>) -> Self {
        Error::Other(msg.into())
    }
    pub fn is_password(&self) -> bool {
        matches!(self, Error::PasswordRequired | Error::BadPassword)
    }

    /// Exit code, matching the values RAR documents for scripts.
    pub fn exit_code(&self) -> i32 {
        match self {
            Error::Checksum | Error::Corrupt(_) => 3,
            Error::File(..) => 6,
            Error::NotArchive | Error::MissingVolume(_) => 6,
            Error::BadPassword | Error::PasswordRequired => 11,
            Error::Cancelled => 255,
            Error::Unsupported(_) => 7,
            Error::Io(_) | Error::Other(_) => 2,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::File(p, e) => write!(f, "{}: {e}", p.display()),
            Error::NotArchive => f.write_str("The file is not a supported archive, or it is damaged"),
            Error::Unsupported(m) => f.write_str(m),
            Error::PasswordRequired => f.write_str("A password is required"),
            Error::BadPassword => f.write_str("Incorrect password"),
            Error::Checksum => f.write_str("Checksum error: the data is damaged"),
            Error::Corrupt(m) => write!(f, "The archive is damaged: {m}"),
            Error::MissingVolume(p) => write!(f, "Missing volume: {}", p.display()),
            Error::Cancelled => f.write_str("Cancelled"),
            Error::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) | Error::File(_, e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        // Errors that travelled through a decoder as io::Error come back out whole.
        if e.get_ref().is_some_and(|inner| inner.is::<Error>()) {
            return *e.into_inner().unwrap().downcast::<Error>().unwrap();
        }
        Error::Io(e)
    }
}

impl From<Error> for io::Error {
    fn from(e: Error) -> Self {
        match e {
            Error::Io(e) => e,
            other => io::Error::other(other),
        }
    }
}

/// Attaches the path to an I/O error.
pub trait PathContext<T> {
    fn at(self, path: impl Into<PathBuf>) -> Result<T>;
}
impl<T> PathContext<T> for io::Result<T> {
    fn at(self, path: impl Into<PathBuf>) -> Result<T> {
        self.map_err(|e| Error::File(path.into(), e))
    }
}
