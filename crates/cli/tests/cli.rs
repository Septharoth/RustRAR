//! Runs the program the way a script would.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

struct Bench(tempfile::TempDir);

impl Bench {
    fn new() -> Self {
        let b = Bench(tempfile::tempdir().unwrap());
        for (name, data) in [("a.txt", "alpha"), ("b.log", "beta"), ("sub/c.txt", "gamma"), ("sub/deep/d.txt", "delta")] {
            let path = b.path(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        }
        b
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.path(name)).ok()
    }
    fn run(&self, line: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_rustrar"))
            .args(line.split(' '))
            .current_dir(self.0.path())
            .env_remove("RUSTRAR")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
    /// Runs, expects an exit code, and returns standard output.
    fn ok(&self, line: &str, code: i32) -> String {
        let out = self.run(line);
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.status.code(), Some(code), "{line}\n{stdout}\n{stderr}");
        stdout.replace('\r', "")
    }
    fn names(&self, archive: &str) -> Vec<String> {
        let mut n: Vec<String> = self.ok(&format!("lb {archive}"), 0).lines().map(|l| l.replace('\\', "/")).collect();
        n.sort();
        n
    }
}

fn fixture(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures").join(name).display().to_string()
}

#[test]
fn a_day_in_the_life() {
    let b = Bench::new();
    b.ok("a -r- first *.txt", 0);
    assert!(b.path("first.7z").exists(), "the default format");
    assert_eq!(b.names("first.7z"), ["a.txt"]);
    b.ok("a -r -x*.log all.zip *", 0);
    assert_eq!(b.names("all.zip"), ["a.txt", "first.7z", "sub", "sub/c.txt", "sub/deep", "sub/deep/d.txt"]);
    b.ok("d all.zip first.7z sub\\deep", 0);
    b.ok("rn all.zip a.txt a.md sub\\c.txt sub\\e.txt", 0);
    assert_eq!(b.names("all.zip"), ["a.md", "sub", "sub/e.txt"]);
    assert_eq!(b.ok("p -inul all.zip a.md", 0), "alpha");
    b.ok("t all.zip", 0);

    b.ok(r"x all.zip out\", 0);
    assert_eq!(b.read("out/sub/e.txt").as_deref(), Some("gamma"));
    b.ok(r"e all.zip *.txt -r flat\", 0);
    assert_eq!(b.read("flat/e.txt").as_deref(), Some("gamma"));
    b.ok(r"x -ad all.zip named\", 0);
    assert!(b.path("named/all/a.md").exists());

    std::fs::write(b.path("out/a.md"), "mine").unwrap();
    b.ok(r"x -o- all.zip out\", 0);
    assert_eq!(b.read("out/a.md").as_deref(), Some("mine"));
    // A question nobody answers must stop, not overwrite.
    b.ok(r"x all.zip out\", 255);
    assert_eq!(b.read("out/a.md").as_deref(), Some("mine"));
    b.ok(r"x -y all.zip out\", 0);
    assert_eq!(b.read("out/a.md").as_deref(), Some("alpha"));
}

#[test]
fn passwords() {
    let b = Bench::new();
    b.ok("a -hpSecret p.7z a.txt", 0);
    b.ok("l p.7z", 11);
    b.ok("l -pwrong p.7z", 11);
    assert!(b.ok("l -pSecret p.7z", 0).contains("a.txt"));
    b.ok("a -pSecret p.zip a.txt", 0);
    b.ok("t p.zip", 11);
    b.ok("t -pSecret p.zip", 0);
    b.ok("a -pSecret p.tar.gz a.txt", 7);
    assert!(!b.path("p.tar.gz").exists());
}

#[test]
fn moving_volumes_and_recovery() {
    let b = Bench::new();
    let noise: Vec<u8> = (0..200_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    std::fs::write(b.path("noise"), &noise).unwrap();
    b.ok("m -m0 -v50k -rv1 set.7z noise", 0);
    assert!(!b.path("noise").exists());
    assert!(b.path("set.7z.004").exists() && b.path("set.7z.par2").exists());
    b.ok("t set.7z.001", 0);
    std::fs::remove_file(b.path("set.7z.002")).unwrap();
    b.ok("rc set.7z.001", 0);
    b.ok(r"x set.7z.001 back\", 0);
    assert!(std::fs::read(b.path("back/noise")).unwrap() == noise);

    b.ok("a -m0 -rr10 one.7z back\\noise", 0);
    let mut data = std::fs::read(b.path("one.7z")).unwrap();
    data[1000..4000].fill(0);
    std::fs::write(b.path("one.7z"), data).unwrap();
    b.ok("t one.7z", 3);
    b.ok("r one.7z", 0);
    b.ok("t fixed.one.7z", 0);
}

#[test]
fn rar_files() {
    let b = Bench::new();
    let list = b.ok(&format!("v {}", fixture("rar5.rar")), 0);
    assert!(list.contains("AF083B2D"), "{list}");
    assert!(b.ok(&format!("lt {}", fixture("rar4.rar")), 0).contains("numbers.txt"));
    b.ok(&format!(r"x -psecret {} r\", fixture("rar5-hp.rar")), 0);
    assert_eq!(b.read("r/hello.txt").as_deref(), Some("hello world\n"));
    b.ok(&format!("convert {} c.7z", fixture("rar4-solid.rar")), 0);
    assert_eq!(b.names("c.7z").len(), 8);
    // Never written.
    b.ok("a new.rar a.txt", 7);
    assert!(!b.path("new.rar").exists());
    b.ok("a -afrar new a.txt", 7);
    std::fs::copy(fixture("rar5.rar"), b.path("copy.rar")).unwrap();
    b.ok("d copy.rar hello.txt", 7);
    b.ok("a copy.rar a.txt", 7);
}

#[test]
fn several_archives_and_searching() {
    let b = Bench::new();
    b.ok("a one.zip a.txt", 0);
    b.ok("a two.7z sub", 0);
    b.ok(r"x *.* many\", 0);
    assert!(b.path("many/a.txt").exists() && b.path("many/sub/c.txt").exists());
    let found = b.ok("ic=gamma *.*", 0);
    assert!(found.contains("c.txt") && !found.contains("a.txt"), "{found}");
    b.ok("i=nothing *.*", 10);
    // Any archive counts if the mask says so, whatever its extension.
    std::fs::copy(b.path("one.zip"), b.path("one.bin")).unwrap();
    assert!(b.ok("t *.bin", 0).contains("a.txt"));
    b.ok("c -zb.log one.zip", 0);
    assert_eq!(b.ok("cw one.zip", 0).trim(), "beta");
}

#[test]
fn errors() {
    let b = Bench::new();
    b.ok("x missing.zip", 6);
    b.ok("x a.txt", 6);
    b.ok("nonsense x.zip", 7);
    b.ok("a -qwhat x.zip a.txt", 7);
    b.ok("x", 7);
    b.ok("a x.zip none.txt", 10);
    assert!(!b.path("x.zip").exists());
    b.ok("a x.zip a.txt none.txt", 1);
    assert_eq!(b.names("x.zip"), ["a.txt"]);
    b.ok("x x.zip none.txt", 10);
    assert!(b.ok("?", 0).contains("Commands"));
}

#[cfg(unix)]
#[test]
fn a_real_backslash_in_a_linux_name_is_kept() {
    let b = Bench::new();
    std::fs::write(b.path("a\\b"), "odd").unwrap();
    // TAR, since ZIP and 7z readers take `\` as a folder sign, as Windows tools write it there.
    b.ok("a keep.tar a\\b", 0);
    let bare = b.ok("lb keep.tar", 0);
    assert!(bare.lines().any(|l| l == "a\\b"), "{bare}");
}

#[test]
fn a_folder_of_its_own_is_never_the_one_above() {
    let b = Bench::new();
    std::fs::create_dir(b.path("in")).unwrap();
    b.ok("a -ep in/...zip sub/c.txt", 0);
    b.ok("x -ad -y in/...zip in/", 0);
    assert!(!b.path("c.txt").exists(), "unpacked into the folder above");
    assert_eq!(b.read("in/archive/c.txt").as_deref(), Some("gamma"));
}

#[test]
fn a_rar_archive_is_never_replaced_whatever_the_format() {
    let b = Bench::new();
    std::fs::copy(fixture("rar5.rar"), b.path("old.rar")).unwrap();
    let before = std::fs::read(b.path("old.rar")).unwrap();
    for line in ["a -afgz old.rar a.txt", "a -af7z old.rar a.txt", "a -af7z new.rar a.txt"] {
        assert!(!b.run(line).status.success(), "{line}");
    }
    assert!(std::fs::read(b.path("old.rar")).unwrap() == before);
    assert!(!b.path("new.rar").exists());
    // Another file under the name is not replaced without a yes.
    assert!(!b.run("a -afgz b.log a.txt").status.success());
    assert_eq!(b.read("b.log").as_deref(), Some("beta"));
}

#[cfg(not(windows))]
#[test]
fn self_extracting_archives_are_refused_with_a_reason() {
    let b = Bench::new();
    let out = b.run("a -sfx installer a.txt");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Windows only"), "{out:?}");
    assert!(std::fs::read_dir(b.path("")).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with("installer")));
}

#[cfg(unix)]
#[test]
fn arguments_that_are_not_utf8_are_refused_plainly() {
    use std::os::unix::ffi::OsStrExt;
    let b = Bench::new();
    let out = Command::new(env!("CARGO_BIN_EXE_rustrar"))
        .args([std::ffi::OsStr::new("a"), std::ffi::OsStr::new("x.zip"), std::ffi::OsStr::from_bytes(b"bad\xff")])
        .current_dir(b.path(""))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("UTF-8") && said.contains("bad\\xFF"), "{said}");
    assert!(!b.path("x.zip").exists());
}

/// Names come from archives, and an escape code in one must not reach the terminal, also not in the
/// question whether to replace a file.
#[cfg(unix)]
#[test]
fn names_cant_drive_the_terminal_from_any_message() {
    let b = Bench::new();
    let name = "odd\u{1b}[2Jname.txt";
    std::fs::write(b.path(name), "x").unwrap();
    b.ok(&format!("a esc.tar {name}"), 0);
    std::fs::create_dir(b.path("out")).unwrap();
    b.ok("x esc.tar out/", 0);
    // Again, so that it asks; with nobody to answer, it stops.
    let again = b.run("x esc.tar out/");
    let stderr = String::from_utf8_lossy(&again.stderr);
    assert!(stderr.contains("odd?[2Jname.txt"), "{stderr}");
    assert!(!stderr.contains('\u{1b}'), "{stderr:?}");
}

/// A plain TAR with the given names, each file holding its own name, as other programs write it.
fn tar_with(names: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for name in names {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name);
        h[100..108].copy_from_slice(b"0000644\0");
        h[108..116].copy_from_slice(b"0000000\0");
        h[116..124].copy_from_slice(b"0000000\0");
        h[124..136].copy_from_slice(format!("{:011o}\0", name.len()).as_bytes());
        h[136..148].copy_from_slice(b"00000000000\0");
        h[156] = b'0';
        h[257..265].copy_from_slice(b"ustar\000");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|&b| b as u32).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend(h);
        out.extend(*name);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.extend([0u8; 1024]);
    out
}

/// Names in an old encoding, from a TAR made elsewhere: converting keeps every file.
#[cfg(unix)]
#[test]
fn converting_keeps_names_that_are_not_utf8() {
    let b = Bench::new();
    std::fs::write(b.path("odd.tar"), tar_with(&[b"caf\xe9.txt", b"plain.txt", b"ordner_\xfc/brief.txt"])).unwrap();
    b.ok("convert odd.tar odd.zip", 0);
    let names = b.names("odd.zip");
    assert_eq!(names.iter().filter(|n| n.ends_with(".txt")).count(), 3, "{names:?}");
}
