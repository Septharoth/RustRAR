//! Creating, changing, converting and repairing archives.

mod common;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::*;
use rustrar_core::control::{Control, OverwriteAnswer};
use rustrar_core::format::Target;
use rustrar_core::ops::add::{self, AddMode, AddOptions, DeleteAfter, add};
use rustrar_core::ops::convert::convert;
use rustrar_core::ops::extract::{ExtractOptions, Overwrite, extract};
use rustrar_core::ops::find::{Query, search};
use rustrar_core::ops::repair::{Repaired, repair};
use rustrar_core::ops::{Selection, test::test};
use rustrar_core::sfx::SfxConfig;
use rustrar_core::write::{Method, Sfx, SourceFile, WriteOptions};
use rustrar_core::{Error, Quiet, read};

/// The fixture files, plus one large enough to be split between threads and volumes.
fn sample() -> Tree {
    let mut t = expected();
    let text: String = (0..60_000).map(|n| format!("line {} of {}\n", n, n * 7919 % 1000)).collect();
    t.insert("docs/big.txt".into(), Some(text.into_bytes()));
    t
}

struct Setup {
    dir: tempfile::TempDir,
    src: PathBuf,
}
fn setup(tree: &Tree) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir(&src).unwrap();
    plant(&src, tree);
    Setup { dir, src }
}
impl Setup {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn create(&self, name: &str, write: WriteOptions) -> PathBuf {
        let path = self.path(name);
        let options = AddOptions { write, ..Default::default() };
        let host = Script::default();
        let added = add(&path, files_in(&self.src), &options, &host, &Control::new())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(added.failed.is_empty(), "{name}: {:?} {:?}", added.failed, host.log.lock().unwrap().iter().filter(|l| l.contains("Err")).collect::<Vec<_>>());
        added.paths[0].clone()
    }
}

fn to(target: Target) -> WriteOptions {
    WriteOptions { target, ..Default::default() }
}

#[test]
fn every_format_round_trips() {
    let tree = sample();
    let s = setup(&tree);
    for target in Target::MULTI {
        for level in [0, 1, 3, 5] {
            let name = format!("a{level}.{}", target.extension());
            let path = s.create(&name, WriteOptions { level, ..to(target) });
            same(&unpack_path(&path, None), &tree, &name);
        }
    }
}

#[test]
fn every_method_round_trips() {
    let tree = sample();
    let s = setup(&tree);
    for target in [Target::Zip, Target::SevenZip] {
        for &method in Method::choices(target) {
            for solid in [false, true] {
                let name = format!("{}-{solid}.{}", method.label(), target.extension());
                let path = s.create(&name, WriteOptions { method, solid, ..to(target) });
                same(&unpack_path(&path, None), &tree, &name);
            }
        }
    }
}

#[test]
fn single_file_formats() {
    let s = setup(&Tree::new());
    let data = sample()["docs/big.txt"].clone().unwrap();
    std::fs::write(s.path("big.txt"), &data).unwrap();
    for target in Target::ALL.into_iter().filter(|t| t.is_single_file()) {
        let path = s.path(&format!("big.txt.{}", target.extension()));
        let file = SourceFile::from_path(&s.path("big.txt"), "big.txt".into()).unwrap();
        let options = AddOptions { write: to(target), ..Default::default() };
        add(&path, vec![file], &options, &Quiet, &Control::new()).unwrap();
        let out = unpack_path(&path, None);
        assert_eq!(out.len(), 1);
        assert!(out["big.txt"].as_ref() == Some(&data), "{target:?}");
    }
}

#[test]
fn encryption() {
    let tree = sample();
    let s = setup(&tree);
    let password = Some("pässword 日本".to_string());
    let base = WriteOptions { password: password.clone(), ..Default::default() };
    for (name, options) in [
        ("p.7z", base.clone()),
        ("hp.7z", WriteOptions { encrypt_names: true, ..base.clone() }),
        ("p.zip", WriteOptions { target: Target::Zip, ..base.clone() }),
        ("legacy.zip", WriteOptions { target: Target::Zip, legacy_zip_encryption: true, ..base.clone() }),
    ] {
        let path = s.create(name, options);
        same(&unpack_path(&path, password.as_deref()), &tree, name);
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(11).any(|w| w == b"hello world"), "{name} holds plain text");
        match read::open(&path, Some("wrong"), &Quiet) {
            Err(e) => assert!(is_password(&e), "{name}: {e}"),
            Ok(mut a) => {
                let all = (0..a.entries().len()).collect();
                let tested = test(&mut a, &all, &Quiet, &Control::new()).unwrap();
                assert!(!tested.errors.is_empty(), "{name} accepted a wrong password");
            }
        }
    }
    assert!(matches!(read::open(&s.path("hp.7z"), None, &Quiet), Err(Error::PasswordRequired)));
    let refused = AddOptions { write: WriteOptions { target: Target::TarGz, ..base }, ..Default::default() };
    let result = add(&s.path("p.tar.gz"), files_in(&s.src), &refused, &Quiet, &Control::new());
    assert!(matches!(result, Err(Error::Unsupported(_))));
}

#[test]
fn volumes() {
    let tree = sample();
    let s = setup(&tree);
    for target in [Target::SevenZip, Target::Zip, Target::TarZst] {
        let name = format!("v.{}", target.extension());
        let options = AddOptions {
            write: WriteOptions { volume: Some(20_000), ..to(target) },
            recovery: Some(40),
            ..Default::default()
        };
        let made = add(&s.path(&name), files_in(&s.src), &options, &Quiet, &Control::new()).unwrap();
        assert!(made.paths.len() > 1, "{name}");
        assert!(made.paths.iter().all(|p| p.metadata().unwrap().len() <= 20_000));
        same(&unpack_path(&made.paths[0], None), &tree, &name);

        // A whole volume lost, and restored from the recovery data.
        std::fs::remove_file(&made.paths[1]).unwrap();
        let out = s.path(&format!("fixed-{}", target.extension()));
        let fixed = repair(&made.paths[0], &out, None, &Quiet, &Control::new()).unwrap();
        let Repaired::Fixed(files) = fixed else { panic!("{fixed:?}") };
        assert_eq!(files.len(), 1);
        std::fs::rename(&files[0], &made.paths[1]).unwrap();
        same(&unpack_path(&made.paths[0], None), &tree, &name);
    }
}

#[test]
fn changing_archives() {
    let c = Control::new();
    for target in [Target::SevenZip, Target::Zip, Target::Tar, Target::TarGz, Target::TarXz] {
        let mut tree = sample();
        let s = setup(&tree);
        let name = format!("a.{}", target.extension());
        let path = s.create(&name, to(target));
        let options = to(target);
        let open = || read::open(&path, None, &Quiet).unwrap();

        // Replace one, add one.
        let new = setup(&Tree::from([
            ("hello.txt".into(), Some(b"changed".to_vec())),
            ("added/new.txt".into(), Some(b"new".to_vec())),
        ]));
        let done = add(&path, files_in(&new.src), &AddOptions::default(), &Quiet, &c).unwrap();
        assert_eq!((done.added, done.kept), (3, tree.len() - 1), "{name}");
        tree.insert("hello.txt".into(), Some(b"changed".to_vec()));
        tree.insert("added".into(), None);
        tree.insert("added/new.txt".into(), Some(b"new".to_vec()));
        same(&unpack_path(&path, None), &tree, &name);

        // Rename a folder, and delete another.
        let renamed = add::rename(open(), &[("docs".into(), "papers/old".into())], &options, &Quiet, &c).unwrap();
        assert_eq!(renamed, 6);
        let archive = open();
        let remove = Selection::of(vec!["added".into()]).pick(archive.entries());
        assert_eq!(add::delete(archive, &remove, &options, &Quiet, &c).unwrap(), 2, "{name}");
        let mut now = Tree::new();
        for (name, data) in tree {
            if name.starts_with("added") {
                continue;
            }
            let name = if name.starts_with("docs") { name.replacen("docs", "papers/old", 1) } else { name };
            now.insert(name, data);
        }
        now.insert("papers".into(), None);
        same(&unpack_path(&path, None), &now, &name);
    }
}

#[test]
fn update_freshen_and_synchronize() {
    let s = setup(&Tree::from([("a".into(), Some(b"1".to_vec())), ("b".into(), Some(b"1".to_vec()))]));
    let path = s.create("x.zip", to(Target::Zip));
    let c = Control::new();
    let go = |mode, synchronize| {
        add(&path, files_in(&s.src), &AddOptions { mode, synchronize, ..Default::default() }, &Quiet, &c).unwrap()
    };
    assert!(go(AddMode::Update, false).unchanged);
    std::fs::write(s.src.join("a"), "2").unwrap();
    let later = SystemTime::now() + Duration::from_secs(60);
    std::fs::File::options().write(true).open(s.src.join("a")).unwrap().set_modified(later).unwrap();
    std::fs::write(s.src.join("c"), "3").unwrap();
    std::fs::remove_file(s.src.join("b")).unwrap();
    assert_eq!(go(AddMode::Freshen, false).added, 1);
    assert_eq!(unpack_path(&path, None).keys().collect::<Vec<_>>(), ["a", "b"]);
    go(AddMode::Update, true);
    let tree = unpack_path(&path, None);
    assert_eq!(tree.keys().collect::<Vec<_>>(), ["a", "c"]);
    assert_eq!(tree["a"].as_deref(), Some(&b"2"[..]));
}

#[test]
fn moving_deletes_only_what_was_archived() {
    let tree = expected();
    let s = setup(&tree);
    let options = AddOptions { delete_after: DeleteAfter::Delete, ..Default::default() };
    let files = files_in(&s.src);
    std::fs::write(s.src.join("docs/late.txt"), "made after the scan").unwrap();
    add(&s.path("m.7z"), files, &options, &Quiet, &Control::new()).unwrap();
    assert_eq!(common::tree(&s.src).keys().collect::<Vec<_>>(), ["docs", "docs/late.txt"]);
    same(&unpack_path(&s.path("m.7z"), None), &tree, "moved");
}

#[test]
fn a_failed_update_leaves_the_archive_alone() {
    let s = setup(&expected());
    let path = s.create("a.7z", to(Target::SevenZip));
    let before = std::fs::read(&path).unwrap();
    let control = Control::new();
    control.cancel();
    let big = setup(&sample());
    let result = add(&path, files_in(&big.src), &AddOptions::default(), &Quiet, &control);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(std::fs::read(&path).unwrap() == before);
    let left: Vec<_> = std::fs::read_dir(s.dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left.len(), 2, "temporary files left: {left:?}");
}

#[test]
fn comments() {
    let s = setup(&expected());
    let path = s.create("c.zip", WriteOptions { comment: Some("první ✓".into()), ..to(Target::Zip) });
    let comment = || read::open(&path, None, &Quiet).unwrap().info().comment.clone();
    assert_eq!(comment().as_deref(), Some("první ✓"));
    // Kept by later changes.
    let c = Control::new();
    add(&path, files_in(&s.src), &AddOptions::default(), &Quiet, &c).unwrap();
    assert_eq!(comment().as_deref(), Some("první ✓"));
    let archive = read::open(&path, None, &Quiet).unwrap();
    add::comment(archive, "", &to(Target::Zip), &Quiet, &c).unwrap();
    assert_eq!(comment(), None);
    let seven = read::open(&s.create("c.7z", to(Target::SevenZip)), None, &Quiet).unwrap();
    assert!(matches!(add::comment(seven, "x", &to(Target::SevenZip), &Quiet, &c), Err(Error::Unsupported(_))));
}

#[test]
fn self_extracting() {
    let tree = expected();
    let s = setup(&tree);
    let module = s.path("module.bin");
    std::fs::write(&module, [b"MZ".as_slice(), &[0; 5000]].concat()).unwrap();
    let config = SfxConfig { title: "Installer".into(), ..Default::default() };
    for target in [Target::SevenZip, Target::Zip] {
        let sfx = Some(Sfx { module: module.clone(), config: config.clone() });
        let path = s.create(&format!("{}.exe", target.extension()), WriteOptions { sfx, ..to(target) });
        same(&unpack_path(&path, None), &tree, "sfx");
        // Still self-extracting, with its settings, after a change.
        let archive = read::open(&path, None, &Quiet).unwrap();
        assert_eq!(archive.info().sfx_size, 5002);
        add::rename(archive, &[("hello.txt".into(), "bye.txt".into())], &to(target), &Quiet, &Control::new()).unwrap();
        let source = rustrar_core::source::Source::file(&path).unwrap();
        assert_eq!(rustrar_core::sfx::find(&source).unwrap().unwrap().config, Some(config.clone()));
        assert!(unpack_path(&path, None).contains_key("bye.txt"));
        let plain = add::from_sfx(read::open(&path, None, &Quiet).unwrap()).unwrap();
        assert_eq!(unpack_path(&plain, None).len(), tree.len());
    }
}

#[test]
fn rar_is_never_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.rar");
    std::fs::copy(fixture("rar5.rar"), &path).unwrap();
    let before = std::fs::read(&path).unwrap();
    let s = setup(&expected());
    let c = Control::new();
    assert!(Target::from_path(&path).is_none() && Target::parse("rar").is_none());
    let e = add(&path, files_in(&s.src), &AddOptions::default(), &Quiet, &c).unwrap_err();
    assert!(matches!(&e, Error::Unsupported(m) if m.contains("RAR")), "{e}");
    let archive = read::open(&path, None, &Quiet).unwrap();
    let all = (0..archive.entries().len()).collect();
    assert!(add::delete(archive, &all, &WriteOptions::default(), &Quiet, &c).is_err());
    assert!(std::fs::read(&path).unwrap() == before);
    // Not with another format chosen either, not even for a new file.
    std::fs::write(s.path("one.txt"), "one").unwrap();
    let one = || vec![SourceFile::from_path(&s.path("one.txt"), "one.txt".into()).unwrap()];
    for target in [Target::Gz, Target::Zst, Target::SevenZip, Target::Zip] {
        let options = AddOptions { write: to(target), ..Default::default() };
        assert!(add(&path, one(), &options, &Quiet, &c).is_err(), "{target:?}");
        assert!(std::fs::read(&path).unwrap() == before, "{target:?} replaced the RAR archive");
        let new = s.path("new.rar");
        assert!(add(&new, one(), &options, &Quiet, &c).is_err(), "{target:?}");
        assert!(!new.exists(), "{target:?} made a file named .rar");
    }
    let options = AddOptions { write: to(Target::SevenZip), ..Default::default() };
    assert!(convert(&fixture("rar5.rar"), &s.path("converted.rar"), None, &options, false, &Quiet, &c).is_err());
    assert!(!s.path("converted.rar").exists());
}

#[test]
fn a_single_compressed_file_replaces_only_its_own_kind_without_asking() {
    let s = setup(&Tree::new());
    std::fs::write(s.path("one.txt"), "one").unwrap();
    let one = || vec![SourceFile::from_path(&s.path("one.txt"), "one.txt".into()).unwrap()];
    let options = AddOptions { write: to(Target::Gz), ..Default::default() };
    let c = Control::new();
    // Something else under that name is kept unless the answer is yes.
    let notes = s.path("notes.gz");
    std::fs::write(&notes, "my notes").unwrap();
    assert!(add(&notes, one(), &options, &Quiet, &c).is_err());
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "my notes");
    let yes = Script { overwrite: Some(OverwriteAnswer::Yes), ..Default::default() };
    add(&notes, one(), &options, &yes, &c).unwrap();
    assert_eq!(unpack_path(&notes, None).len(), 1);
    // One of its own kind is replaced as before.
    add(&notes, one(), &options, &Quiet, &c).unwrap();
}

#[test]
fn converting_rar() {
    let s = setup(&Tree::new());
    for (from, password) in [("rar5-ref.rar", None), ("rar4-solid.rar", None), ("rar5-hp.rar", Some("secret"))] {
        for target in [Target::SevenZip, Target::Zip, Target::TarZst] {
            let path = s.path(&format!("{from}.{}", target.extension()));
            let options = AddOptions { write: to(target), ..Default::default() };
            convert(&fixture(from), &path, password, &options, false, &Quiet, &Control::new()).unwrap();
            // An encrypted archive stays one, where the format allows it.
            let password = password.filter(|_| target.supports_encryption());
            same(&unpack_path(&path, password), &expected(), from);
            if password.is_some() {
                let zip = target == Target::Zip;
                let opened = read::open(&path, None, &Quiet);
                assert!(if zip { opened.unwrap().entries().iter().any(|e| e.encrypted) } else { opened.is_err() });
            }
        }
    }
    // Also when the password is only typed in on the way, and there is a warning otherwise.
    let path = s.path("asked.7z");
    let options = AddOptions { write: to(Target::SevenZip), ..Default::default() };
    let host = common::Script { passwords: std::sync::Mutex::new(vec!["secret"]), overwrite: None, log: Default::default() };
    convert(&fixture("rar5-p.rar"), &path, None, &options, false, &host, &Control::new()).unwrap();
    assert!(read::open(&path, None, &Quiet).unwrap().entries().iter().any(|e| e.encrypted));
    let options = AddOptions { write: to(Target::Tar), ..Default::default() };
    convert(&fixture("rar5-p.rar"), &s.path("a.tar"), Some("secret"), &options, false, &host, &Control::new()).unwrap();
    assert!(host.log.lock().unwrap().iter().any(|l| l.contains("NOT encrypted")));
}

#[test]
fn repairing_without_recovery_data() {
    let tree = expected();
    let s = setup(&tree);
    let c = Control::new();
    // A ZIP that lost its directory loses nothing.
    let zip = s.create("a.zip", to(Target::Zip));
    let mut data = std::fs::read(&zip).unwrap();
    data.truncate(data.len() - 400);
    std::fs::write(&zip, data).unwrap();
    let Repaired::Rebuilt { path, lost, .. } = repair(&zip, s.dir.path(), None, &Quiet, &c).unwrap() else { panic!() };
    assert_eq!(lost, 0);
    same(&unpack_path(&path, None), &tree, "rebuilt zip");

    // A damaged file in a RAR costs only that file.
    let rar = s.path("b.rar");
    let mut data = std::fs::read(fixture("rar5.rar")).unwrap();
    let at = data.len() / 2;
    data[at] ^= 1;
    std::fs::write(&rar, data).unwrap();
    let Repaired::Rebuilt { path, lost, .. } = repair(&rar, s.dir.path(), None, &Quiet, &c).unwrap() else { panic!() };
    assert_eq!(lost, 1);
    assert_eq!(path.extension().unwrap(), "7z");
    let mut rest = tree;
    rest.remove("noise.bin");
    same(&unpack_path(&path, None), &rest, "saved from rar");
}

#[test]
fn overwriting() {
    let s = setup(&Tree::from([("a.txt".into(), Some(b"new".to_vec()))]));
    let path = s.create("a.zip", to(Target::Zip));
    let out = s.path("out");
    let run = |overwrite, answer| {
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir(&out).unwrap();
        std::fs::write(out.join("a.txt"), "old").unwrap();
        let mut a = read::open(&path, None, &Quiet).unwrap();
        let host = Script { overwrite: answer, ..Default::default() };
        let options = ExtractOptions { overwrite, ..Default::default() };
        let r = extract(&mut a, &[0].into(), &out, &options, &host, &Control::new());
        let tree = tree(&out).into_iter().map(|(k, v)| (k, String::from_utf8(v.unwrap()).unwrap())).collect::<Vec<_>>();
        (r.map(|r| (r.files, r.skipped)), tree)
    };
    let old = ("a.txt".to_string(), "old".to_string());
    let new = |n: &str| (n.to_string(), "new".to_string());
    let (r, t) = run(Overwrite::Never, None);
    assert_eq!((r.unwrap(), t), ((0, 1), vec![old.clone()]));
    let (r, t) = run(Overwrite::Always, None);
    assert_eq!((r.unwrap(), t), ((1, 0), vec![new("a.txt")]));
    let (_, t) = run(Overwrite::Rename, None);
    assert_eq!(t, [new("a(1).txt"), old.clone()]);
    let (_, t) = run(Overwrite::Ask, Some(OverwriteAnswer::Rename("b.txt".into())));
    assert_eq!(t, [old.clone(), new("b.txt")]);
    let (r, t) = run(Overwrite::Ask, Some(OverwriteAnswer::Cancel));
    assert!(matches!(r, Err(Error::Cancelled)));
    assert_eq!(t, [old]);
}

#[test]
fn hostile_names_stay_inside() {
    let s = setup(&Tree::new());
    let evil = |name: &str| SourceFile {
        name: name.into(),
        data: Some(std::sync::Arc::new(b"x".to_vec())),
        size: 1,
        ..Default::default()
    };
    let names = ["../../up.txt", "/abs.txt", "C:/Windows/evil.txt", "a/../../b.txt", "con.txt", "x:stream", "end. "];
    let link = SourceFile { name: "link".into(), link: Some("../../outside".into()), ..Default::default() };
    for target in [Target::Tar, Target::Zip, Target::SevenZip] {
        let mut files: Vec<_> = names.iter().map(|n| evil(n)).collect();
        files.push(link.clone());
        let path = s.path(&format!("evil.{}", target.extension()));
        let options = AddOptions { write: to(target), ..Default::default() };
        // Our own writer may refuse such names, which is as good.
        if add(&path, files, &options, &Quiet, &Control::new()).is_err() {
            continue;
        }
        let out = s.path("deep/er/out");
        let mut a = read::open(&path, None, &Quiet).unwrap();
        unpack(&mut a, &out, &Quiet).unwrap();
        for p in ["deep/up.txt", "up.txt", "deep/er/up.txt", "deep/er/b.txt", "deep/er/abs.txt"] {
            assert!(!s.path(p).exists(), "{target:?} escaped to {p}");
        }
        assert!(!Path::new("C:/Windows/evil.txt").exists());
        let made = out.join("link").symlink_metadata();
        assert!(made.is_err(), "{target:?}: a link that points outside was created: {:?} {:?}", made, std::fs::read(out.join("link")));
        std::fs::remove_dir_all(s.path("deep")).unwrap();
    }
}

#[test]
fn searching() {
    let s = setup(&sample());
    let path = s.create("f.7z", to(Target::SevenZip));
    let mut a = read::open(&path, None, &Quiet).unwrap();
    let all = (0..a.entries().len()).collect();
    let mut run = |query: Query| {
        let mut found = Vec::new();
        search(&mut a, &all, &query, &Control::new(), &mut |m| found.push((m.path, m.offset)), &mut |_, e| panic!("{e}"))
            .unwrap();
        found.sort();
        found
    };
    assert_eq!(run(Query { text: "WORLD".into(), ..Default::default() }), [("hello.txt".to_string(), 6)]);
    assert!(run(Query { text: "WORLD".into(), case_sensitive: true, ..Default::default() }).is_empty());
    assert_eq!(run(Query { text: "68 65 6c 6C 6f".into(), hex: true, ..Default::default() }).len(), 1);
    let big = String::from_utf8(sample()["docs/big.txt"].clone().unwrap()).unwrap();
    let at = big.find("line 59999 ").unwrap() as u64;
    assert_eq!(run(Query { text: "line 59999 ".into(), ..Default::default() }), [("docs/big.txt".to_string(), at)]);
}

#[cfg(unix)]
#[test]
fn wiping_a_link_removes_only_the_link() {
    let s = setup(&Tree::new());
    std::fs::write(s.path("real.txt"), "keep me").unwrap();
    std::os::unix::fs::symlink(s.path("real.txt"), s.path("link.txt")).unwrap();
    add::wipe(&s.path("link.txt")).unwrap();
    assert!(s.path("link.txt").symlink_metadata().is_err());
    assert_eq!(std::fs::read_to_string(s.path("real.txt")).unwrap(), "keep me");
}

#[cfg(unix)]
#[test]
fn names_that_are_not_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let s = setup(&Tree::new());
    // A TAR made elsewhere keeps such names as bytes; they come out the same.
    let names: [&[u8]; 3] = [b"caf\xe9.txt", b"caf\xe8.txt", b"dir\xff/inner.txt"];
    let path = s.path("odd.tar");
    let mut tar = tar::Builder::new(std::fs::File::create(&path).unwrap());
    for name in names {
        let mut header = tar::Header::new_gnu();
        header.set_size(name.len() as u64);
        header.set_mode(0o644);
        tar.append_data(&mut header, OsStr::from_bytes(name), name).unwrap();
    }
    tar.into_inner().unwrap();
    let out = s.path("out");
    let mut archive = read::open(&path, None, &Quiet).unwrap();
    let done = unpack(&mut archive, &out, &Quiet).unwrap();
    assert!(done.errors.is_empty(), "{:?}", done.errors);
    for name in names {
        assert_eq!(std::fs::read(out.join(OsStr::from_bytes(name))).unwrap(), name);
    }
    // Adding one is refused rather than stored under a changed name.
    std::fs::write(s.src.join(OsStr::from_bytes(b"bad\xff.txt")), "x").unwrap();
    std::fs::write(s.src.join("good.txt"), "y").unwrap();
    let files = files_in(&s.src);
    assert!(files.iter().all(|f| !f.name.contains(char::REPLACEMENT_CHARACTER)), "{files:?}");
    assert!(files.iter().any(|f| f.name == "good.txt"));
    // Converting keeps every file, under its readable name, which is all ZIP and 7Z can hold.
    let zip = s.path("odd.zip");
    let options = AddOptions { write: to(Target::Zip), ..Default::default() };
    let (added, lost) = convert(&path, &zip, None, &options, false, &Quiet, &Control::new()).unwrap();
    assert_eq!(lost, 0);
    let converted = read::open(&zip, None, &Quiet).unwrap();
    let names: Vec<&str> = converted.entries().iter().filter(|e| !e.is_dir).map(|e| e.path.as_str()).collect();
    assert_eq!(names.len(), 3, "{names:?} ({} added)", added.added);
    assert!(names.iter().all(|n| !n.contains(char::REPLACEMENT_CHARACTER)), "{names:?}");
}

#[cfg(unix)]
#[test]
fn rights_follow_the_umask_and_never_set_the_special_bits() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup(&Tree::new());
    let path = s.path("rights.tar");
    let mut tar = tar::Builder::new(std::fs::File::create(&path).unwrap());
    for (name, mode) in [("open.sh", 0o777), ("setuid", 0o4755), ("mine", 0o600)] {
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        header.set_mode(mode);
        tar.append_data(&mut header, name, &b"x"[..]).unwrap();
    }
    tar.into_inner().unwrap();
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let umask = status.lines().find_map(|l| l.strip_prefix("Umask:")).map_or(0o022, |l| u32::from_str_radix(l.trim(), 8).unwrap());
    let out = s.path("out");
    unpack(&mut read::open(&path, None, &Quiet).unwrap(), &out, &Quiet).unwrap();
    let mode = |n: &str| std::fs::metadata(out.join(n)).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode("open.sh"), 0o777 & !umask);
    assert_eq!(mode("setuid"), 0o755 & !umask);
    assert_eq!(mode("mine"), 0o600);
}

#[cfg(unix)]
#[test]
fn pipes_and_sockets_are_left_out() {
    let s = setup(&Tree::new());
    std::fs::write(s.src.join("good.txt"), "y").unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(s.src.join("socket")).unwrap();
    let names: Vec<String> = files_in(&s.src).into_iter().map(|f| f.name).collect();
    assert_eq!(names, ["good.txt"]);
}

/// A small archive that claims a huge file is refused before anything is written, so it can't fill
/// the disk, and leaves nothing behind, nor touches a file of that name that was there before.
#[test]
fn a_false_size_leaves_nothing_behind() {
    let s = setup(&Tree::new());
    let path = s.path("lie.tar");
    let mut header = tar::Header::new_gnu();
    header.set_path("lie").unwrap();
    header.set_size(1 << 50);
    header.set_mode(0o644);
    header.set_cksum();
    let mut bytes = header.as_bytes().to_vec();
    bytes.extend([7u8; 2048]);
    std::fs::write(&path, bytes).unwrap();
    for before in [None, Some("mine")] {
        let out = s.path(if before.is_some() { "out2" } else { "out1" });
        std::fs::create_dir_all(&out).unwrap();
        if let Some(text) = before {
            std::fs::write(out.join("lie"), text).unwrap();
        }
        let mut archive = read::open(&path, None, &Quiet).unwrap();
        let failed = match unpack(&mut archive, &out, &Quiet) {
            Ok(done) => !done.errors.is_empty(),
            Err(_) => true,
        };
        assert!(failed);
        let left: Vec<_> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name()).collect();
        match before {
            None => assert!(left.is_empty(), "{left:?}"),
            Some(text) => {
                assert_eq!(left.len(), 1, "{left:?}");
                assert_eq!(std::fs::read_to_string(out.join("lie")).unwrap(), text);
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn changing_an_archive_keeps_its_rights_and_its_link() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup(&expected());
    let path = s.create("private.zip", to(Target::Zip));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = s.path("link.zip");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let archive = read::open(&link, None, &Quiet).unwrap();
    add::rename(archive, &[("hello.txt".into(), "bye.txt".into())], &to(Target::Zip), &Quiet, &Control::new()).unwrap();
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink(), "the link was replaced by a file");
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(unpack_path(&path, None).contains_key("bye.txt"));
    // Also when the new version is written elsewhere first, possibly on another disk.
    let work = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let options = AddOptions { write: WriteOptions { work_dir: Some(work.path().into()), ..to(Target::Zip) }, ..Default::default() };
    std::fs::write(s.src.join("more.txt"), "more").unwrap();
    add(&path, files_in(&s.src), &options, &Quiet, &Control::new()).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    // A new archive gets the usual rights, as any new file.
    let fresh = s.create("fresh.zip", to(Target::Zip));
    let usual = std::fs::metadata(s.src.join("more.txt")).unwrap().permissions().mode() & 0o777;
    assert_eq!(std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777, usual);
}

#[cfg(unix)]
#[test]
fn converting_keeps_links_that_may_not_be_unpacked() {
    let s = setup(&Tree::new());
    let path = s.path("links.tar");
    let mut tar = tar::Builder::new(std::fs::File::create(&path).unwrap());
    let mut header = tar::Header::new_gnu();
    header.set_size(5);
    header.set_mode(0o644);
    tar.append_data(&mut header, "file.txt", &b"hello"[..]).unwrap();
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    tar.append_link(&mut header, "absolute", "/usr/share/doc").unwrap();
    tar.into_inner().unwrap();
    let out = s.path("links.zip");
    let options = AddOptions { write: to(Target::Zip), ..Default::default() };
    let (_, lost) = convert(&path, &out, None, &options, false, &Quiet, &Control::new()).unwrap();
    assert_eq!(lost, 0);
    let archive = read::open(&out, None, &Quiet).unwrap();
    let link = archive.entries().iter().find(|e| e.path == "absolute").expect("the link is in the new archive");
    assert!(matches!(&link.link, Some(rustrar_core::Link::Symbolic(t)) if t == "/usr/share/doc"), "{:?}", link.link);
    assert!(archive.entries().iter().any(|e| e.path == "file.txt"));
}

/// Off Windows, names that differ only in case are two files, also through adding and unpacking.
#[cfg(unix)]
#[test]
fn names_that_differ_in_case_stay_two_files() {
    let s = setup(&Tree::new());
    std::fs::write(s.src.join("README"), "upper").unwrap();
    std::fs::write(s.src.join("readme"), "lower").unwrap();
    for target in [Target::Zip, Target::SevenZip, Target::Tar] {
        let path = s.path(&format!("case.{}", target.extension()));
        add(&path, files_in(&s.src), &AddOptions { write: to(target), ..Default::default() }, &Quiet, &Control::new()).unwrap();
        let out = s.path(&format!("out-{}", target.extension()));
        let mut archive = read::open(&path, None, &Quiet).unwrap();
        let all = (0..archive.entries().len()).collect();
        // Asking, with nobody to answer yes: had they been taken for one, the second would be left out.
        extract(&mut archive, &all, &out, &ExtractOptions::default(), &Quiet, &Control::new()).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("README")).unwrap(), "upper", "{target:?}");
        assert_eq!(std::fs::read_to_string(out.join("readme")).unwrap(), "lower", "{target:?}");
    }
}
