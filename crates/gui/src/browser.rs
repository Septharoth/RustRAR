//! What the main window lists: a folder on disk, or one inside an archive.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use rustrar_core::read::Archive;
use rustrar_core::{ArchiveInfo, Entry, Link};

#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    /// The list of drives.
    Computer,
    Disk(PathBuf),
    /// Folder inside the open archive, without slashes at the ends.
    Archive(String),
}

#[derive(Clone, Debug, Default)]
pub struct Row {
    pub name: String,
    /// Full path on disk, or `/`-separated name in the archive.
    pub path: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub packed: Option<u64>,
    pub modified: Option<SystemTime>,
    pub crc32: Option<u32>,
    pub kind: String,
    pub encrypted: bool,
    pub is_link: bool,
    /// The ".." line.
    pub is_up: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Name,
    Size,
    Packed,
    Kind,
    Modified,
    Checksum,
}

pub struct Opened {
    pub path: PathBuf,
    pub info: ArchiveInfo,
    pub entries: Arc<Vec<Entry>>,
    pub password: Option<String>,
    /// Kept open so that extracting doesn't have to read the directory again. Taken by a task
    /// while it runs; a second one opens the archive for itself.
    pub reader: Option<Archive>,
    /// Where to go back to when leaving it.
    pub from: Option<Box<Opened>>,
}

pub struct Browser {
    pub place: Place,
    /// The folder that holds the open archive, or the current one.
    pub folder: PathBuf,
    pub archive: Option<Opened>,
    pub rows: Vec<Row>,
    /// Names, so that a selection survives refreshing and sorting.
    pub selected: BTreeSet<String>,
    pub cursor: usize,
    anchor: usize,
    pub sort: (Column, bool),
    pub filter: String,
    pub error: Option<String>,
    pub scroll_to_cursor: bool,
    back: Vec<(Place, PathBuf)>,
    forward: Vec<(Place, PathBuf)>,
}

impl Opened {
    pub fn set_password(&mut self, password: Option<String>) {
        if let Some(r) = &mut self.reader {
            r.set_password(password.clone());
        }
        self.password = password;
    }
}

impl Browser {
    pub fn new(folder: PathBuf) -> Self {
        Browser {
            place: Place::Disk(folder.clone()),
            folder,
            archive: None,
            rows: Vec::new(),
            selected: BTreeSet::new(),
            cursor: 0,
            anchor: 0,
            sort: (Column::Name, true),
            filter: String::new(),
            error: None,
            scroll_to_cursor: false,
            back: Vec::new(),
            forward: Vec::new(),
        }
    }

    pub fn in_archive(&self) -> bool {
        matches!(self.place, Place::Archive(_))
    }

    pub fn inner(&self) -> &str {
        match &self.place {
            Place::Archive(inner) => inner,
            _ => "",
        }
    }

    pub fn address(&self) -> String {
        match (&self.place, &self.archive) {
            (Place::Computer, _) => String::new(),
            (Place::Disk(p), _) => p.display().to_string(),
            (Place::Archive(inner), Some(a)) => {
                let inner = inner.replace('/', std::path::MAIN_SEPARATOR_STR);
                let path = a.path.display();
                if inner.is_empty() { path.to_string() } else { format!("{path}{}{inner}", std::path::MAIN_SEPARATOR) }
            }
            (Place::Archive(_), None) => String::new(),
        }
    }

    fn remember(&mut self) {
        if !self.in_archive() {
            self.back.push((self.place.clone(), self.folder.clone()));
            self.forward.clear();
        }
    }

    pub fn go(&mut self, place: Place, hidden: bool) {
        self.remember();
        self.arrive(place, hidden);
    }

    fn arrive(&mut self, place: Place, hidden: bool) {
        if !matches!(place, Place::Archive(_)) {
            self.archive = None;
        }
        if let Place::Disk(p) = &place {
            self.folder.clone_from(p);
        }
        self.place = place;
        self.selected.clear();
        self.filter.clear();
        (self.cursor, self.anchor) = (0, 0);
        self.scroll_to_cursor = true;
        self.refresh(hidden);
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }
    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }
    pub fn back(&mut self, hidden: bool) {
        if let Some((place, _)) = self.back.pop() {
            self.forward.push((Place::Disk(self.folder.clone()), self.folder.clone()));
            self.arrive(place, hidden);
        }
    }
    pub fn forward(&mut self, hidden: bool) {
        if let Some((place, _)) = self.forward.pop() {
            self.back.push((Place::Disk(self.folder.clone()), self.folder.clone()));
            self.arrive(place, hidden);
        }
    }

    pub fn show_archive(&mut self, archive: Archive, inner: String, hidden: bool, nested: bool) {
        self.remember();
        let from = if nested { self.archive.take().map(Box::new) } else { None };
        if !nested {
            if let Some(folder) = std::path::absolute(&archive.path).ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
                self.folder = folder;
            }
        }
        self.archive = Some(Opened {
            path: std::path::absolute(&archive.path).unwrap_or(archive.path.clone()),
            info: archive.info().clone(),
            entries: Arc::new(archive.entries().to_vec()),
            password: archive.password.clone(),
            reader: Some(archive),
            from,
        });
        self.arrive(Place::Archive(inner), hidden);
    }

    /// Replaces the open archive after it changed, staying in the same folder.
    pub fn reload_archive(&mut self, archive: Archive, hidden: bool) {
        let Some(opened) = &mut self.archive else { return };
        opened.info = archive.info().clone();
        opened.entries = Arc::new(archive.entries().to_vec());
        opened.password.clone_from(&archive.password);
        opened.reader = Some(archive);
        // The folder may be gone.
        while let Place::Archive(inner) = &self.place {
            let prefix = format!("{inner}/");
            if inner.is_empty() || opened.entries.iter().any(|e| e.path.starts_with(&prefix) || e.path == *inner) {
                break;
            }
            self.place = Place::Archive(parent(inner).to_string());
        }
        self.refresh(hidden);
    }

    pub fn up(&mut self, hidden: bool) {
        let (place, came_from) = match self.place.clone() {
            Place::Computer => return,
            Place::Disk(p) => match p.parent() {
                Some(parent) => (Place::Disk(parent.into()), p.file_name().map(|n| n.to_string_lossy().into_owned())),
                None => (Place::Computer, Some(p.display().to_string())),
            },
            Place::Archive(inner) if !inner.is_empty() => {
                (Place::Archive(parent(&inner).into()), Some(inner.rsplit('/').next().unwrap_or("").to_string()))
            }
            Place::Archive(_) => {
                let opened = self.archive.take();
                let name = opened.as_ref().and_then(|a| a.path.file_name()).map(|n| n.to_string_lossy().into_owned());
                if let Some(outer) = opened.and_then(|a| a.from) {
                    self.archive = Some(*outer);
                    (Place::Archive(String::new()), name)
                } else {
                    (Place::Disk(self.folder.clone()), name)
                }
            }
        };
        self.go(place, hidden);
        if let Some(name) = came_from {
            self.select_name(&name);
        }
    }

    pub fn select_name(&mut self, name: &str) {
        if let Some(i) = self.rows.iter().position(|r| r.name.eq_ignore_ascii_case(name)) {
            self.select_only(i);
        }
    }

    pub fn refresh(&mut self, hidden: bool) {
        self.error = None;
        let mut left_out = 0;
        let rows = match &self.place {
            Place::Computer => Ok(crate::shell::drives()),
            Place::Disk(p) => list_disk(p, hidden, &mut left_out),
            Place::Archive(inner) => {
                Ok(self.archive.as_ref().map(|a| list_archive(&a.entries, inner)).unwrap_or_default())
            }
        };
        self.rows = match rows {
            Ok(rows) => rows,
            Err(e) => {
                self.error = Some(e.to_string());
                Vec::new()
            }
        };
        if left_out > 0 {
            self.error = Some(format!("{left_out} names here aren't valid UTF-8, so RustRAR leaves them out"));
        }
        if !self.filter.is_empty() {
            let filter = self.filter.to_lowercase();
            let wild = rustrar_core::mask::has_wildcard(&filter);
            self.rows.retain(|r| match wild {
                true => rustrar_core::mask::matches(&filter, &r.name),
                false => r.name.to_lowercase().contains(&filter),
            });
        }
        self.sort_rows();
        if self.place != Place::Computer {
            self.rows.insert(0, Row { name: "..".into(), is_dir: true, is_up: true, ..Default::default() });
        }
        let names: HashSet<&str> = self.rows.iter().map(|r| r.name.as_str()).collect();
        self.selected.retain(|s| names.contains(s.as_str()));
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        self.anchor = self.anchor.min(self.rows.len().saturating_sub(1));
    }

    pub fn sort_by(&mut self, column: Column) {
        self.sort = if self.sort.0 == column { (column, !self.sort.1) } else { (column, true) };
        let at = self.rows.get(self.cursor).map(|r| r.name.clone());
        let up = self.rows.first().is_some_and(|r| r.is_up).then(|| self.rows.remove(0));
        self.sort_rows();
        if let Some(up) = up {
            self.rows.insert(0, up);
        }
        if let Some(i) = self.rows.iter().position(|r| Some(&r.name) == at.as_ref()) {
            (self.cursor, self.anchor) = (i, i);
        }
    }

    fn sort_rows(&mut self) {
        let (column, ascending) = self.sort;
        self.rows.sort_by(|a, b| {
            // Folders come first in either direction.
            let by_name = natural(&a.name, &b.name);
            let order = match column {
                Column::Name => by_name,
                Column::Size => a.size.cmp(&b.size).then(by_name),
                Column::Packed => a.packed.cmp(&b.packed).then(by_name),
                Column::Kind => a.kind.cmp(&b.kind).then(by_name),
                Column::Modified => a.modified.cmp(&b.modified).then(by_name),
                Column::Checksum => a.crc32.cmp(&b.crc32).then(by_name),
            };
            b.is_dir.cmp(&a.is_dir).then(if ascending { order } else { order.reverse() })
        });
    }

    pub fn select_only(&mut self, index: usize) {
        self.selected.clear();
        self.toggle(index);
    }

    fn toggle(&mut self, index: usize) {
        let Some(row) = self.rows.get(index) else { return };
        if !row.is_up && !self.selected.remove(&row.name) {
            self.selected.insert(row.name.clone());
        }
        (self.cursor, self.anchor) = (index, index);
        self.scroll_to_cursor = true;
    }

    pub fn click(&mut self, index: usize, control: bool, shift: bool) {
        match (control, shift) {
            (_, true) => self.extend_to(index, control),
            (true, _) => self.toggle(index),
            _ => self.select_only(index),
        }
        self.scroll_to_cursor = false;
    }

    fn extend_to(&mut self, index: usize, keep: bool) {
        if !keep {
            self.selected.clear();
        }
        let (from, to) = (self.anchor.min(index), self.anchor.max(index));
        for row in self.rows.iter().take(to + 1).skip(from).filter(|r| !r.is_up) {
            self.selected.insert(row.name.clone());
        }
        self.cursor = index;
    }

    pub fn move_cursor(&mut self, delta: isize, shift: bool) {
        if self.rows.is_empty() {
            return;
        }
        let to = self.cursor.saturating_add_signed(delta).min(self.rows.len() - 1);
        if shift {
            self.extend_to(to, false);
        } else {
            self.select_only(to);
        }
        self.scroll_to_cursor = true;
    }

    /// Goes to the next name that starts with what was typed.
    pub fn jump(&mut self, typed: &str) {
        let typed = typed.to_lowercase();
        let count = self.rows.len();
        // More letters refine the current match; the first one looks for the next.
        let start = if typed.chars().count() > 1 { self.cursor } else { self.cursor + 1 };
        let hit = (0..count).map(|i| (start + i) % count).find(|&i| self.rows[i].name.to_lowercase().starts_with(&typed));
        if let Some(i) = hit {
            self.select_only(i);
        }
    }

    pub fn select_all(&mut self) {
        self.selected = self.rows.iter().filter(|r| !r.is_up).map(|r| r.name.clone()).collect();
    }
    pub fn invert(&mut self) {
        let old = std::mem::take(&mut self.selected);
        let rows = self.rows.iter().filter(|r| !r.is_up && !old.contains(&r.name));
        self.selected = rows.map(|r| r.name.clone()).collect();
    }
    pub fn select_mask(&mut self, mask: &str, on: bool) {
        for row in self.rows.iter().filter(|r| !r.is_up && rustrar_core::mask::matches(mask, &r.name)) {
            if on {
                self.selected.insert(row.name.clone());
            } else {
                self.selected.remove(&row.name);
            }
        }
    }

    pub fn chosen(&self) -> Vec<&Row> {
        self.rows.iter().filter(|r| self.selected.contains(&r.name)).collect()
    }

    /// Entries of the archive that the selection stands for, with the contents of folders.
    /// Everything in the archive if nothing is selected.
    pub fn chosen_entries(&self) -> HashSet<usize> {
        let Some(archive) = &self.archive else { return HashSet::new() };
        let chosen = self.chosen();
        if chosen.is_empty() {
            return (0..archive.entries.len()).collect();
        }
        let exact: HashSet<&str> = chosen.iter().map(|r| r.path.as_str()).collect();
        let is_chosen = |path: &str| {
            exact.contains(path) || path.match_indices('/').any(|(at, _)| exact.contains(&path[..at]))
        };
        archive.entries.iter().enumerate().filter(|(_, e)| is_chosen(&e.path)).map(|(i, _)| i).collect()
    }

    pub fn summary(&self) -> (String, String) {
        let describe = |rows: &mut dyn Iterator<Item = &Row>| {
            let (mut folders, mut files, mut bytes) = (0, 0, 0u64);
            for row in rows {
                if row.is_dir { folders += 1 } else { files += 1 }
                if !row.is_dir || self.in_archive() {
                    bytes += row.size.unwrap_or(0);
                }
            }
            let plural = |n: usize, one: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") };
            let mut parts = Vec::new();
            if folders > 0 {
                parts.push(plural(folders, "folder"));
            }
            if files > 0 || folders == 0 {
                parts.push(plural(files, "file"));
            }
            let mut text = parts.join(" and ");
            if bytes > 0 {
                text += &format!(", {}", size_text(bytes));
            }
            text
        };
        let selected = self.chosen();
        let left = if selected.is_empty() {
            String::new()
        } else {
            format!("Selected {}", describe(&mut selected.into_iter()))
        };
        (left, format!("Total {}", describe(&mut self.rows.iter().filter(|r| !r.is_up))))
    }
}

pub fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(p, _)| p)
}

pub fn size_text(bytes: u64) -> String {
    let mut value = bytes as f64;
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    for unit in ["KB", "MB", "GB", "TB"] {
        value /= 1024.0;
        if value < 1000.0 || unit == "TB" {
            return if value < 10.0 { format!("{value:.2} {unit}") } else if value < 100.0 { format!("{value:.1} {unit}") } else { format!("{value:.0} {unit}") };
        }
    }
    unreachable!()
}

/// Digits in groups of three.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "file2" before "file10".
fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering::Equal;
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (Some(p), Some(q)) if p.is_ascii_digit() && q.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(c) = it.next_if(char::is_ascii_digit) {
                        s.push(c);
                    }
                    s
                };
                let (n, m) = (take(&mut x), take(&mut y));
                let (n, m) = (n.trim_start_matches('0'), m.trim_start_matches('0'));
                let order = n.len().cmp(&m.len()).then_with(|| n.cmp(m));
                if order != Equal {
                    return order;
                }
            }
            (Some(p), Some(q)) => {
                let order = p.to_lowercase().cmp(q.to_lowercase());
                if order != Equal {
                    return order;
                }
                x.next();
                y.next();
            }
            (None, None) => return a.cmp(b),
            (p, q) => return p.is_some().cmp(&q.is_some()),
        }
    }
}

pub fn kind_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() && !e.is_empty() && e.len() <= 12 => format!("{} file", e.to_uppercase()),
        _ => "File".into(),
    }
}

/// Names that aren't UTF-8 are counted in `left_out` instead: shown, they could be taken for others.
fn list_disk(folder: &Path, hidden: bool, left_out: &mut usize) -> std::io::Result<Vec<Row>> {
    let mut rows = Vec::new();
    for entry in std::fs::read_dir(folder)?.flatten() {
        if entry.file_name().to_str().is_none() {
            *left_out += 1;
            continue;
        }
        let Ok(own) = entry.metadata() else { continue };
        let is_link = own.is_symlink();
        let meta = if is_link { std::fs::metadata(entry.path()).unwrap_or(own) } else { own };
        let name = entry.file_name().to_string_lossy().into_owned();
        let attributes = rustrar_core::platform::attributes(&meta).0.unwrap_or(0);
        if !hidden && (attributes & 2 != 0 || cfg!(unix) && name.starts_with('.')) {
            continue;
        }
        let is_dir = meta.is_dir();
        rows.push(Row {
            path: entry.path().display().to_string(),
            is_dir,
            size: (!is_dir).then(|| meta.len()),
            modified: meta.modified().ok(),
            kind: if is_dir { "File folder".into() } else { kind_of(&name) },
            name,
            is_link,
            ..Default::default()
        });
    }
    Ok(rows)
}

fn list_archive(entries: &[Entry], inner: &str) -> Vec<Row> {
    let prefix = if inner.is_empty() { String::new() } else { format!("{inner}/") };
    let mut folders: HashMap<&str, Row> = HashMap::new();
    let mut rows = Vec::new();
    for e in entries {
        let Some(rest) = e.path.strip_prefix(&prefix) else { continue };
        // Some archives have names with a leading slash.
        let rest = rest.trim_start_matches('/');
        if rest.is_empty() {
            continue;
        }
        let (first, deeper) = match rest.split_once('/') {
            Some((first, _)) => (first, true),
            None => (rest, false),
        };
        if deeper || e.is_dir {
            let row = folders.entry(first).or_insert_with(|| Row {
                name: first.into(),
                path: format!("{prefix}{first}"),
                is_dir: true,
                size: Some(0),
                packed: Some(0),
                kind: "File folder".into(),
                ..Default::default()
            });
            if deeper {
                row.size = Some(row.size.unwrap_or(0) + e.size.unwrap_or(0));
                row.packed = Some(row.packed.unwrap_or(0) + e.packed.unwrap_or(0));
            } else {
                row.modified = e.modified;
            }
            row.encrypted |= e.encrypted;
        } else {
            rows.push(Row {
                name: rest.into(),
                path: e.path.clone(),
                size: e.size,
                packed: e.packed,
                modified: e.modified,
                crc32: e.crc32,
                kind: kind_of(rest),
                encrypted: e.encrypted,
                is_link: matches!(e.link, Some(Link::Symbolic(_))),
                ..Default::default()
            });
        }
    }
    rows.extend(folders.into_values());
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, size: u64) -> Entry {
        Entry { path: path.into(), size: Some(size), ..Default::default() }
    }

    fn browser(entries: Vec<Entry>) -> Browser {
        let mut b = Browser::new(PathBuf::from("."));
        b.archive = Some(Opened {
            path: "x.7z".into(),
            info: rustrar_core::read::open(
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures/rar5.rar"),
                None,
                &rustrar_core::Quiet,
            )
            .unwrap()
            .info()
            .clone(),
            entries: Arc::new(entries),
            password: None,
            reader: None,
            from: None,
        });
        b.go(Place::Archive(String::new()), false);
        b
    }
    fn names(b: &Browser) -> Vec<&str> {
        b.rows.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn folders_inside_archives() {
        // Folders without entries of their own are still shown.
        let mut b = browser(vec![entry("a/b/c.txt", 5), entry("a/d.txt", 7), entry("ab.txt", 1)]);
        assert_eq!(names(&b), ["..", "a", "ab.txt"]);
        assert_eq!(b.rows[1].size, Some(12));
        b.go(Place::Archive("a".into()), false);
        assert_eq!(names(&b), ["..", "b", "d.txt"]);
        b.up(false);
        assert_eq!(b.selected.iter().collect::<Vec<_>>(), ["a"]);
        assert_eq!(b.chosen_entries(), HashSet::from([0, 1]));
        b.selected.clear();
        assert_eq!(b.chosen_entries().len(), 3);
    }

    #[test]
    fn sorting_and_selecting() {
        let mut b = browser(vec![entry("f10", 1), entry("f2", 3), entry("F1", 2), entry("dir/x", 0)]);
        assert_eq!(names(&b), ["..", "dir", "F1", "f2", "f10"]);
        b.sort_by(Column::Size);
        assert_eq!(names(&b), ["..", "dir", "f10", "F1", "f2"]);
        b.sort_by(Column::Size);
        assert_eq!(names(&b), ["..", "dir", "f2", "F1", "f10"]);
        b.click(2, false, false);
        b.click(4, false, true);
        assert_eq!(b.selected.len(), 3);
        b.click(3, true, false);
        assert_eq!(b.selected.len(), 2);
        b.invert();
        assert_eq!(b.selected.len(), 2);
        b.jump("f");
        assert_eq!(b.selected.len(), 1);
        // ".." can't be selected.
        b.click(0, false, false);
        assert!(b.selected.is_empty());
    }

    #[test]
    fn sizes() {
        assert_eq!(size_text(1023), "1023 bytes");
        assert_eq!(size_text(1536), "1.50 KB");
        assert_eq!(size_text(1023 * 1024), "0.98 MB".replace("0.98", "1.00"));
        assert_eq!(grouped(1234567), "1,234,567");
    }
}
