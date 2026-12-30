//! Puts the console module in front of real archives and runs them.

use std::path::{Path, PathBuf};
use std::process::Command;

use rustrar_core::ops::add::{AddOptions, add};
#[cfg(windows)]
use rustrar_core::ops::add::from_sfx;
use rustrar_core::ops::scan::{ScanOptions, StorePaths, scan};
use rustrar_core::sfx::SfxConfig;
use rustrar_core::write::Sfx;
use rustrar_core::{Control, Quiet, Target};
#[cfg(windows)]
use rustrar_core::read;

fn make(folder: &Path, target: Target, password: Option<&str>, config: SfxConfig) -> PathBuf {
    let files = folder.join("in");
    std::fs::create_dir_all(files.join("sub")).unwrap();
    std::fs::write(files.join("hello.txt"), "hello ".repeat(500)).unwrap();
    std::fs::write(files.join("sub/other.txt"), "other").unwrap();
    let mut options = AddOptions::default();
    options.write.target = target;
    options.write.password = password.map(str::to_string);
    options.write.sfx = Some(Sfx { module: env!("CARGO_BIN_EXE_rustrar-sfx-console").into(), config });
    let list = ["hello.txt", "sub"].map(|n| files.join(n).display().to_string());
    let scan_options = ScanOptions { paths: StorePaths::WithoutBase, ..Default::default() };
    let (found, _) = scan(&list, &scan_options, &Quiet).unwrap();
    let path = folder.join(format!("setup{}", std::env::consts::EXE_SUFFIX));
    add(&path, found, &options, &Quiet, &Control::default()).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    path
}

fn run(program: &Path, arguments: &[&str]) -> (i32, String) {
    let out = Command::new(program).args(arguments).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    (out.status.code().unwrap(), text)
}

// Made on Windows only, where the program is `setup.exe` and its folder `setup`.
#[cfg(windows)]
#[test]
fn extracts_itself() {
    for target in [Target::SevenZip, Target::Zip] {
        let dir = tempfile::tempdir().unwrap();
        let config = SfxConfig { title: "My things".into(), text: "Read this".into(), ..Default::default() };
        let program = make(dir.path(), target, None, config);
        let (code, text) = run(&program, &["-t"]);
        assert_eq!(code, 0, "{text}");
        assert!(text.contains("My things") && text.contains("2 files are fine"), "{text}");
        let (code, text) = run(&program, &["-l"]);
        assert!(code == 0 && text.contains("sub/other.txt"), "{text}");
        let (code, text) = run(&program, &[]);
        assert!(code == 0 && text.contains("Read this"), "{text}");
        assert_eq!(std::fs::read(dir.path().join("setup/sub/other.txt")).unwrap(), b"other");
        // It is an archive like any other too.
        let plain = from_sfx(read::open(&program, None, &Quiet).unwrap()).unwrap();
        assert_eq!(read::open(&plain, None, &Quiet).unwrap().info().sfx_size, 0);
    }
}

#[test]
fn asks_for_the_password() {
    let dir = tempfile::tempdir().unwrap();
    let program = make(dir.path(), Target::SevenZip, Some("secret"), SfxConfig::default());
    let dest = format!("-d{}", dir.path().join("out").display());
    let (code, text) = run(&program, &["-s", &dest]);
    assert_ne!(code, 0, "{text}");
    let (code, text) = run(&program, &["-s", "-pwrong", &dest]);
    assert_ne!(code, 0, "{text}");
    assert!(!dir.path().join("out/hello.txt").exists());
    let (code, text) = run(&program, &["-s", "-psecret", &dest]);
    assert_eq!(code, 0, "{text}");
    assert!(dir.path().join("out/hello.txt").is_file());
}

#[test]
fn temporary_with_a_program() {
    let dir = tempfile::tempdir().unwrap();
    let copy = if cfg!(windows) { "cmd.exe /c copy hello.txt %RUSTRAR_TEST_OUT%" } else { "/bin/cp hello.txt %RUSTRAR_TEST_OUT%" };
    let config = SfxConfig { temporary: true, run_after: copy.into(), silent: true, ..Default::default() };
    let program = make(dir.path(), Target::Zip, None, config);
    let temp = dir.path().join("temp");
    std::fs::create_dir(&temp).unwrap();
    let out = Command::new(&program)
        .env("RUSTRAR_TEST_OUT", dir.path().join("copied.txt"))
        .envs([("TEMP", &temp), ("TMP", &temp), ("TMPDIR", &temp)])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    assert!(dir.path().join("copied.txt").is_file());
    assert_eq!(std::fs::read_dir(&temp).unwrap().count(), 0, "the temporary folder is left");
}
