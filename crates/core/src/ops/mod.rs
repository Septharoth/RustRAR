//! What the command line and the GUI offer.

pub mod add;
pub mod benchmark;
pub mod convert;
pub mod extract;
pub mod find;
pub mod repair;
pub mod scan;
pub mod test;

use std::collections::HashSet;

use crate::entry::Entry;
use crate::mask;

/// Which entries a command works on.
#[derive(Clone, Debug, Default)]
pub struct Selection {
    /// Empty for everything.
    pub masks: Vec<String>,
    pub exclude: Vec<String>,
    /// `-n`: also has to match one of these, if there are any.
    pub only: Vec<String>,
    pub recurse: bool,
    /// `-sl`, `-sm`.
    pub smaller_than: Option<u64>,
    pub larger_than: Option<u64>,
    /// `-ta`, `-tb`.
    pub after: Option<std::time::SystemTime>,
    pub before: Option<std::time::SystemTime>,
}

impl Selection {
    pub fn everything() -> Self {
        Self::default()
    }
    pub fn of(masks: Vec<String>) -> Self {
        Selection { masks, ..Default::default() }
    }

    /// The conditions other than the masks, shared with files on disk.
    pub fn allows(&self, path: &str, is_dir: bool, size: u64, modified: Option<std::time::SystemTime>) -> bool {
        if self.exclude.iter().any(|m| mask::excludes(m, path)) {
            return false;
        }
        if !self.only.is_empty() && !is_dir && !self.only.iter().any(|m| mask::selects(m, path, true)) {
            return false;
        }
        if is_dir {
            // Conditions on contents would otherwise leave behind trees of empty folders.
            return self.smaller_than.is_none()
                && self.larger_than.is_none()
                && self.after.is_none()
                && self.before.is_none()
                && self.only.is_empty();
        }
        self.smaller_than.is_none_or(|l| size < l)
            && self.larger_than.is_none_or(|l| size > l)
            && self.after.is_none_or(|t| modified.is_some_and(|m| m >= t))
            && self.before.is_none_or(|t| modified.is_some_and(|m| m < t))
    }

    pub fn matches(&self, entry: &Entry) -> bool {
        (self.masks.is_empty() || self.masks.iter().any(|m| mask::selects(m, &entry.path, self.recurse)))
            && self.allows(&entry.path, entry.is_dir, entry.size.unwrap_or(0), entry.modified)
    }

    pub fn pick(&self, entries: &[Entry]) -> HashSet<usize> {
        entries.iter().enumerate().filter(|(_, e)| self.matches(e)).map(|(i, _)| i).collect()
    }
}
