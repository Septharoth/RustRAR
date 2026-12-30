//! Archive engine behind RustRAR.
//!
//! [`read::open`] opens any supported archive as an [`read::ArchiveReader`]; [`ops`] holds what
//! the command line and the GUI offer on top: extract, test, create, update, convert, search.

pub mod control;
pub mod entry;
pub mod error;
pub mod format;
pub mod mask;
pub mod names;
pub mod ops;
pub mod par2;
pub mod platform;
pub mod read;
pub mod sfx;
pub mod source;
pub mod time;
pub mod write;

pub use control::{Control, Event, Host, OverwriteAnswer, OverwriteQuery, PasswordQuery, Quiet};
pub use entry::{ArchiveInfo, Entry, Link};
pub use error::{Error, Result};
pub use format::{Codec, Format, Target};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
