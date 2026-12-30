#![allow(dead_code)]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rustrar_core::control::{Control, Event, Host, OverwriteAnswer, OverwriteQuery, PasswordQuery};
use rustrar_core::ops::extract::{ExtractOptions, Extracted, Overwrite, extract};
use rustrar_core::ops::scan::{Recurse, ScanOptions, StorePaths, scan};
use rustrar_core::read::{self, Archive};
use rustrar_core::write::SourceFile;
use rustrar_core::{Error, Quiet, Result};

pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

pub type Tree = BTreeMap<String, Option<Vec<u8>>>;

/// What every RAR fixture holds. Folders are `None`.
pub fn expected() -> Tree {
    let numbers: String = (1..=4000).map(|n| format!("{n}\n")).collect();
    let mut t = Tree::new();
    t.insert("docs".into(), None);
    t.insert("docs/empty".into(), None);
    t.insert("docs/numbers.txt".into(), Some(numbers.clone().into_bytes()));
    t.insert("docs/copy.txt".into(), Some(numbers.into_bytes()));
    t.insert("docs/žluťoučký 日本.txt".into(), Some(b"unicode\n".to_vec()));
    t.insert("hello.txt".into(), Some(b"hello world\n".to_vec()));
    t.insert("zero.bin".into(), Some(Vec::new()));
    t.insert("noise.bin".into(), Some(std::fs::read(fixture("noise.bin")).unwrap()));
    t
}

pub fn tree(root: &Path) -> Tree {
    fn walk(root: &Path, dir: &Path, out: &mut Tree) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if path.is_dir() {
                out.insert(name, None);
                walk(root, &path, out);
            } else {
                out.insert(name, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = Tree::new();
    walk(root, root, &mut out);
    out
}

pub fn plant(root: &Path, tree: &Tree) {
    for (name, data) in tree {
        let path = root.join(name);
        match data {
            None => std::fs::create_dir_all(path).unwrap(),
            Some(data) => {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, data).unwrap();
            }
        }
    }
}

/// Compares without printing megabytes when it fails.
pub fn same(a: &Tree, b: &Tree, what: &str) {
    let names = |t: &Tree| t.keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(a), names(b), "{what}: names");
    for (name, data) in a {
        assert!(data == &b[name], "{what}: contents of {name} differ");
    }
}

pub fn unpack(archive: &mut Archive, dest: &Path, host: &dyn Host) -> Result<Extracted> {
    let all = (0..archive.entries().len()).collect();
    let options = ExtractOptions { overwrite: Overwrite::Always, ..Default::default() };
    extract(archive, &all, dest, &options, host, &Control::new())
}

pub fn unpack_path(path: &Path, password: Option<&str>) -> Tree {
    let dir = tempfile::tempdir().unwrap();
    let mut archive = read::open(path, password, &Quiet).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let done = unpack(&mut archive, dir.path(), &Quiet).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert!(done.errors.is_empty(), "{}: {:?}", path.display(), done.errors);
    tree(dir.path())
}

pub fn files_in(root: &Path) -> Vec<SourceFile> {
    let options = ScanOptions { recurse: Recurse::Always, paths: StorePaths::WithoutBase, links: true, ..Default::default() };
    scan(&[format!("{}/", root.display())], &options, &Quiet).unwrap().0
}

/// Gives passwords in turn and remembers what was reported.
#[derive(Default)]
pub struct Script {
    pub passwords: Mutex<Vec<&'static str>>,
    pub overwrite: Option<OverwriteAnswer>,
    pub log: Mutex<Vec<String>>,
}
impl Host for Script {
    fn event(&self, event: Event<'_>) {
        self.log.lock().unwrap().push(format!("{event:?}"));
    }
    fn ask_overwrite(&self, _: &OverwriteQuery<'_>) -> OverwriteAnswer {
        self.overwrite.clone().expect("not expecting a question")
    }
    fn ask_password(&self, _: &PasswordQuery<'_>) -> Option<String> {
        self.passwords.lock().unwrap().pop().map(str::to_string)
    }
}

pub fn is_password(e: &Error) -> bool {
    e.is_password()
}
