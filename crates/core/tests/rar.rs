//! Archives made by WinRAR 5.91.

mod common;
use common::*;
use rustrar_core::control::Control;
use rustrar_core::ops::extract::{ExtractOptions, Overwrite, extract};
use rustrar_core::ops::{Selection, test::test};
use rustrar_core::{Error, Quiet, read};

const PLAIN: [&str; 11] = [
    "rar5.rar", "rar4.rar", "rar5-solid.rar", "rar4-solid.rar", "rar5-ref.rar", "rar5-store.rar",
    "rar4-comment.rar", "rar5-comment.rar", "rar5-vol.part1.rar", "rar4-vol.part1.rar", "rar5-vol.part2.rar",
];

#[test]
fn extracts_every_variant() {
    for name in PLAIN {
        same(&unpack_path(&fixture(name), None), &expected(), name);
    }
}

#[test]
fn encrypted() {
    for name in ["rar5-p.rar", "rar4-p.rar", "rar5-hp.rar", "rar4-hp.rar"] {
        same(&unpack_path(&fixture(name), Some("secret")), &expected(), name);

        // Asked for, wrong the first time.
        let host = Script { passwords: vec!["secret", "wrong"].into(), ..Default::default() };
        let mut archive = read::open(&fixture(name), None, &host).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let done = unpack(&mut archive, dir.path(), &host).unwrap();
        assert!(done.errors.is_empty(), "{name}: {:?}", done.errors);
        same(&tree(dir.path()), &expected(), name);
        assert!(host.passwords.lock().unwrap().is_empty());
    }
    // Names are visible without a password only if they aren't encrypted.
    assert_eq!(read::open(&fixture("rar5-p.rar"), None, &Quiet).unwrap().entries().len(), 8);
    assert!(matches!(read::open(&fixture("rar5-hp.rar"), None, &Quiet), Err(Error::PasswordRequired)));
    assert!(matches!(read::open(&fixture("rar4-hp.rar"), Some("bad"), &Quiet), Err(Error::BadPassword)));
}

#[test]
fn metadata() {
    let a = read::open(&fixture("rar5-comment.rar"), None, &Quiet).unwrap();
    assert_eq!(a.info().comment.as_deref(), Some("A comment"));
    assert!(a.info().locked && a.info().recovery_record);
    assert_eq!(a.info().description, "RAR 5");
    let a = read::open(&fixture("rar4-comment.rar"), None, &Quiet).unwrap();
    assert_eq!(a.info().comment.as_deref(), Some("A comment"));
    assert!(!a.info().locked);
    let second = read::open(&fixture("rar5-vol.part2.rar"), None, &Quiet).unwrap();
    assert_eq!((second.info().volumes, second.path), (2, fixture("rar5-vol.part1.rar")));
    for name in ["rar5.rar", "rar4.rar"] {
        let a = read::open(&fixture(name), None, &Quiet).unwrap();
        let hello = a.entries().iter().find(|e| e.path == "hello.txt").unwrap();
        assert_eq!(hello.size, Some(12));
        assert_eq!(hello.crc32, Some(crc32fast::hash(b"hello world\n")));
        assert!(hello.modified.is_some());
    }
}

#[test]
fn restores_times() {
    let mut a = read::open(&fixture("rar5.rar"), None, &Quiet).unwrap();
    let dir = tempfile::tempdir().unwrap();
    unpack(&mut a, dir.path(), &Quiet).unwrap();
    let entry = a.entries().iter().find(|e| e.path == "hello.txt").unwrap();
    assert_eq!(dir.path().join("hello.txt").metadata().unwrap().modified().unwrap(), entry.modified.unwrap());
}

#[test]
fn one_file_from_a_solid_archive() {
    for name in ["rar5-solid.rar", "rar4-solid.rar"] {
        let mut a = read::open(&fixture(name), None, &Quiet).unwrap();
        let wanted = Selection::of(vec!["docs/copy.txt".into()]).pick(a.entries());
        assert_eq!(wanted.len(), 1);
        let data = a.read_to_vec(*wanted.iter().next().unwrap(), 1 << 20, &Control::new()).unwrap();
        assert!(Some(data) == expected()["docs/copy.txt"], "{name}");
    }
}

#[test]
fn a_reference_without_its_original() {
    let mut a = read::open(&fixture("rar5-ref.rar"), None, &Quiet).unwrap();
    assert!(a.entries().iter().any(|e| e.link.is_some()), "the fixture has a reference");
    for name in ["docs/copy.txt", "docs/numbers.txt"] {
        let dir = tempfile::tempdir().unwrap();
        let wanted = Selection::of(vec![name.into()]).pick(a.entries());
        let options = ExtractOptions { overwrite: Overwrite::Never, ..Default::default() };
        let done = extract(&mut a, &wanted, dir.path(), &options, &Quiet, &Control::new()).unwrap();
        assert!(done.errors.is_empty(), "{:?}", done.errors);
        assert!(Some(std::fs::read(dir.path().join(name)).unwrap()) == expected()[name]);
    }
}

#[test]
fn missing_volume() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("v.part1.rar");
    std::fs::copy(fixture("rar5-vol.part1.rar"), &first).unwrap();
    let mut a = read::open(&first, None, &Quiet).unwrap();
    assert!(!a.info().warnings.is_empty());
    let all = (0..a.entries().len()).collect();
    let tested = test(&mut a, &all, &Quiet, &Control::new());
    let complete = tested.is_ok_and(|t| t.errors.is_empty()) && a.entries().len() == expected().len();
    assert!(!complete, "half of a set can't pass its test");
}

#[test]
fn self_extracting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("setup.exe");
    let mut data = b"MZ".to_vec();
    data.resize(70_000, 0x90);
    data.extend(std::fs::read(fixture("rar5.rar")).unwrap());
    std::fs::write(&path, data).unwrap();
    assert_eq!(read::open(&path, None, &Quiet).unwrap().info().sfx_size, 70_000);
    same(&unpack_path(&path, None), &expected(), "sfx");
}

#[test]
fn damage_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["rar5.rar", "rar4.rar", "rar5-store.rar", "rar4-solid.rar"] {
        let path = dir.path().join(name);
        let mut data = std::fs::read(fixture(name)).unwrap();
        // In the middle of the incompressible file, which takes up most of each archive.
        let at = data.len() / 2;
        data[at] ^= 0x55;
        std::fs::write(&path, data).unwrap();
        let mut a = read::open(&path, None, &Quiet).unwrap();
        let all = (0..a.entries().len()).collect();
        let tested = test(&mut a, &all, &Quiet, &Control::new()).unwrap();
        assert!(!tested.errors.is_empty(), "{name}: damage went unnoticed");
    }
}
