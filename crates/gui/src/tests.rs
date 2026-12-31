//! Drives the whole window without showing it. With `RUSTRAR_SHOTS=folder` set, the tests also
//! save pictures of it.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{Key, Modifiers, accesskit::Role};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use rustrar_core::ops::add::{self, AddOptions};
use rustrar_core::ops::scan::{ScanOptions, StorePaths, scan};
use rustrar_core::{Control, Quiet, read};

use crate::app::App;
use crate::browser::Place;
use crate::settings::{Settings, Theme};
use crate::{Launch, Where};

type Window = Harness<'static, App>;

fn window(launch: Launch, theme: Theme) -> Window {
    let settings = Settings { theme, ..Default::default() };
    let size = if matches!(launch, Launch::Browse(_)) { [980.0, 640.0] } else { [640.0, 520.0] };
    let dark = if theme == Theme::Dark { eframe::egui::Theme::Dark } else { eframe::egui::Theme::Light };
    let mut w = Harness::builder()
        .with_theme(dark)
        .with_size(size)
        .with_max_steps(20)
        .build_eframe(move |cc| App::new(&cc.egui_ctx, settings, launch));
    settle(&mut w);
    w
}

/// Runs frames until no task works any more, or one has a question.
fn settle(w: &mut Window) {
    let start = Instant::now();
    loop {
        w.run_steps(3);
        if w.state().tasks.iter().all(|t| t.question.is_some()) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "a task doesn't end");
        std::thread::sleep(Duration::from_millis(5));
    }
    w.run_steps(3);
}

fn shot(w: &mut Window, name: &str) {
    if let Some(folder) = std::env::var_os("RUSTRAR_SHOTS") {
        w.run_steps(12);
        w.render().unwrap().save(Path::new(&folder).join(format!("{name}.png"))).unwrap();
    }
}

fn press(w: &mut Window, label: &str) {
    w.get_by_role_and_label(Role::Button, label).click();
    settle(w);
}

fn key(w: &mut Window, modifiers: Modifiers, key: Key) {
    w.key_press_modifiers(modifiers, key);
    settle(w);
}

fn select(w: &mut Window, name: &str) {
    w.state_mut().browser.select_name(name);
    assert!(!w.state().browser.selected.is_empty(), "{name} isn't listed");
    settle(w);
}

fn names(w: &Window) -> Vec<String> {
    w.state().browser.rows.iter().map(|r| r.name.clone()).collect()
}

fn sample(folder: &Path) {
    fs::create_dir_all(folder.join("docs/deep")).unwrap();
    fs::write(folder.join("readme.txt"), "Hello from RustRAR\nSecond line\n").unwrap();
    fs::write(folder.join("docs/manual.txt"), "manual ".repeat(3000)).unwrap();
    fs::write(folder.join("docs/deep/data.bin"), (0..50_000u32).map(|i| (i * i >> 5) as u8).collect::<Vec<_>>()).unwrap();
}

/// A folder with files and an archive of them.
fn archive(name: &str, change: impl FnOnce(&mut AddOptions)) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let files = dir.path().join("files");
    sample(&files);
    let path = dir.path().join(name);
    let mut options = AddOptions::default();
    options.write.target = rustrar_core::format::Target::from_path(&path).unwrap();
    change(&mut options);
    let scan_options = ScanOptions { paths: StorePaths::WithoutBase, ..Default::default() };
    let list = ["readme.txt", "docs"].map(|n| files.join(n).display().to_string());
    let (found, _) = scan(&list, &scan_options, &Quiet).unwrap();
    add::add(&path, found, &options, &Quiet, &Control::default()).unwrap();
    (dir, path)
}

#[test]
fn browse_and_extract() {
    let (dir, path) = archive("a.7z", |_| {});
    let mut w = window(Launch::Browse(Some(path.clone())), Theme::Light);
    assert_eq!(names(&w), ["..", "docs", "readme.txt"]);
    shot(&mut w, "archive-light");

    // Into a folder and back with the keyboard.
    select(&mut w, "docs");
    key(&mut w, Modifiers::NONE, Key::Enter);
    assert_eq!(names(&w), ["..", "deep", "manual.txt"]);
    key(&mut w, Modifiers::NONE, Key::Backspace);
    assert_eq!(names(&w), ["..", "docs", "readme.txt"]);

    w.state_mut().browser.selected.clear();
    press(&mut w, "Extract To");
    shot(&mut w, "extract");
    press(&mut w, "OK");
    let out = dir.path().join("a");
    assert_eq!(fs::read(out.join("docs/manual.txt")).unwrap(), "manual ".repeat(3000).as_bytes());
    assert_eq!(fs::read_dir(&out).unwrap().count(), 2);

    // A second time there are files in the way.
    press(&mut w, "Extract To");
    press(&mut w, "OK");
    shot(&mut w, "overwrite");
    press(&mut w, "Skip all");
    assert!(w.state().tasks.is_empty());

    // Only what is selected, relative to the folder shown.
    fs::remove_dir_all(&out).unwrap();
    w.state_mut().go(Place::Archive("docs".into()));
    settle(&mut w);
    select(&mut w, "manual.txt");
    press(&mut w, "Extract To");
    press(&mut w, "OK");
    assert!(out.join("manual.txt").is_file());
    assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
}

#[test]
fn change_an_archive() {
    let (_dir, path) = archive("a.zip", |o| o.write.comment = Some("What this is about".into()));
    let mut w = window(Launch::Browse(Some(path.clone())), Theme::Dark);
    w.get_by_label("What this is about");
    shot(&mut w, "archive-dark");

    select(&mut w, "readme.txt");
    key(&mut w, Modifiers::NONE, Key::F2);
    // The name is selected, without its extension.
    w.event(eframe::egui::Event::Text("renamed".into()));
    w.run_steps(3);
    shot(&mut w, "rename");
    press(&mut w, "OK");
    assert_eq!(names(&w), ["..", "docs", "renamed.txt"]);

    select(&mut w, "docs");
    key(&mut w, Modifiers::NONE, Key::Delete);
    shot(&mut w, "delete");
    w.get_all_by_role_and_label(Role::Button, "Delete").last().unwrap().click();
    settle(&mut w);
    assert_eq!(names(&w).len(), 2);
    let left = read::open(&path, None, &Quiet).unwrap();
    assert_eq!(left.entries().len(), 1);
    assert_eq!(left.info().comment.as_deref(), Some("What this is about"));
}

#[test]
fn passwords() {
    let (dir, path) = archive("a.7z", |o| {
        o.write.password = Some("secret".into());
        o.write.encrypt_names = true;
    });
    let mut w = window(Launch::Browse(Some(path)), Theme::Light);
    for (password, shown) in [("wrong", "password-wrong"), ("secret", "opened")] {
        w.get_by_role(Role::PasswordInput).focus();
        w.run_steps(2);
        w.get_by_role(Role::PasswordInput).type_text(password);
        w.run_steps(2);
        press(&mut w, "OK");
        shot(&mut w, shown);
    }
    assert_eq!(names(&w), ["..", "docs", "readme.txt"]);
    // It isn't asked again.
    press(&mut w, "Extract To");
    press(&mut w, "OK");
    assert!(dir.path().join("a/readme.txt").is_file());
}

#[test]
fn create_from_explorer() {
    let dir = tempfile::tempdir().unwrap();
    sample(&dir.path().join("things"));
    let files = vec![dir.path().join("things")];
    let mut w = window(Launch::Add { files: files.clone(), now: false }, Theme::Light);
    shot(&mut w, "add");
    for tab in ["Files", "Password", "Comment"] {
        w.get_by_label(tab).click();
        w.run_steps(3);
        shot(&mut w, &format!("add-{}", tab.to_lowercase()));
    }
    press(&mut w, "OK");
    let made = read::open(&dir.path().join("things.7z"), None, &Quiet).unwrap();
    assert!(made.entries().iter().any(|e| e.path == "things/docs/manual.txt"));

    // Without asking, and next to the first one.
    window(Launch::Add { files, now: true }, Theme::Light);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn extract_from_explorer() {
    let (dir, path) = archive("many.zip", |_| {});
    fs::remove_dir_all(dir.path().join("files")).unwrap();
    window(Launch::Extract { archives: vec![path.clone()], how: Where::Smart }, Theme::Light);
    assert!(dir.path().join("many/docs/deep/data.bin").is_file());
    window(Launch::Extract { archives: vec![path.clone()], how: Where::Here }, Theme::Light);
    assert!(dir.path().join("docs/deep/data.bin").is_file());

    let mut w = window(Launch::Test(vec![path.clone()]), Theme::Light);
    w.get_by_label_contains("No errors found");
    shot(&mut w, "test-solo");
    let mut data = fs::read(&path).unwrap();
    let at = data.windows(5).position(|w| w == b"Hello").unwrap();
    data[at] ^= 0x55;
    fs::write(&path, data).unwrap();
    let mut w = window(Launch::Test(vec![path]), Theme::Light);
    w.get_by_label_contains("readme.txt");
    shot(&mut w, "test-damaged");
}

#[test]
fn find_and_view() {
    let (dir, path) = archive("a.7z", |_| {});
    let mut w = window(Launch::Browse(Some(dir.path().into())), Theme::Light);
    shot(&mut w, "folder");
    key(&mut w, Modifiers::NONE, Key::F3);
    // The field for the text has the focus.
    w.event(eframe::egui::Event::Text("from rustrar".into()));
    w.run_steps(3);
    shot(&mut w, "find");
    w.get_all_by_role_and_label(Role::Button, "Find").last().unwrap().click();
    settle(&mut w);
    w.get_by_label("Found 2 files");
    shot(&mut w, "found");
    w.get_by_label_contains("a.7z  ›  readme.txt").click();
    settle(&mut w);
    assert_eq!(w.state().browser.archive.as_ref().unwrap().path, path);
    assert!(w.state().browser.selected.contains("readme.txt"));
    key(&mut w, Modifiers::ALT, Key::V);
    w.get_by_label("Hello from RustRAR");
    shot(&mut w, "viewer");
}

#[test]
fn archives_in_archives() {
    let (dir, inner) = archive("inner.zip", |_| {});
    let outer = dir.path().join("outer.7z");
    let list = [inner.display().to_string()];
    let (found, _) = scan(&list, &ScanOptions { paths: StorePaths::WithoutBase, ..Default::default() }, &Quiet).unwrap();
    add::add(&outer, found, &AddOptions::default(), &Quiet, &Control::default()).unwrap();
    let mut w = window(Launch::Browse(Some(outer.clone())), Theme::Light);
    select(&mut w, "inner.zip");
    key(&mut w, Modifiers::NONE, Key::Enter);
    settle(&mut w);
    assert_eq!(names(&w), ["..", "docs", "readme.txt"]);
    // Its temporary place isn't worth remembering.
    assert_eq!(w.state().settings.recent, [outer.clone()]);
}

#[test]
fn other_dialogs() {
    let (_dir, path) = archive("a.zip", |_| {});
    let mut w = window(Launch::Browse(Some(path)), Theme::Light);
    let dialogs = [
        (Modifiers::ALT, Key::I, "info"),
        (Modifiers::ALT, Key::P, "protect"),
        (Modifiers::ALT, Key::Q, "convert"),
        (Modifiers::ALT, Key::X, "sfx"),
        (Modifiers::ALT, Key::M, "comment"),
        (Modifiers::ALT, Key::B, "benchmark"),
        (Modifiers::COMMAND, Key::P, "default-password"),
        (Modifiers::COMMAND, Key::S, "settings"),
    ];
    for (modifiers, k, name) in dialogs {
        key(&mut w, modifiers, k);
        // Self-extracting archives are made on Windows only, so elsewhere the key opens nothing.
        if name == "sfx" && !cfg!(windows) {
            assert!(!w.state().has_dialog(), "{name}");
            continue;
        }
        assert!(w.state().has_dialog(), "{name}");
        shot(&mut w, name);
        if name == "settings" {
            for tab in ["Integration", "Passwords", "Profiles"] {
                w.get_all_by_label(tab).last().unwrap().click();
                w.run_steps(3);
                shot(&mut w, &format!("settings-{}", tab.to_lowercase()));
            }
        }
        key(&mut w, Modifiers::NONE, Key::Escape);
        assert!(!w.state().has_dialog(), "{name} doesn't close");
    }
    press(&mut w, "Wizard");
    shot(&mut w, "wizard");
    key(&mut w, Modifiers::NONE, Key::Escape);
    for menu in ["File", "Commands"] {
        w.get_by_label(menu).click();
        w.run_steps(3);
        shot(&mut w, &format!("menu-{}", menu.to_lowercase()));
        key(&mut w, Modifiers::NONE, Key::Escape);
    }
}

#[test]
fn files_for_a_drag() {
    let (_dir, path) = archive("a.7z", |_| {});
    let mut w = window(Launch::Browse(Some(path)), Theme::Light);
    w.state_mut().go(Place::Archive("docs".into()));
    settle(&mut w);
    select(&mut w, "deep");
    let app = w.state_mut();
    let folder = app.temp_folder().unwrap();
    let paths = app.chosen_paths(&folder);
    assert_eq!(paths, [folder.join("deep")]);
    assert!(!paths[0].exists());
    assert!(app.unpack_for(&folder));
    assert!(paths[0].join("data.bin").is_file());
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    // The archive can still be used.
    assert!(app.browser.archive.as_ref().unwrap().reader.is_some());
}

/// The pictures in the README, of the archive in `RUSTRAR_DEMO`. Run by hand.
#[test]
#[ignore]
fn readme_pictures() {
    let path = PathBuf::from(std::env::var_os("RUSTRAR_DEMO").unwrap());
    let mut w = window(Launch::Browse(Some(path.clone())), Theme::Light);
    w.state_mut().browser.sort_by(crate::browser::Column::Name);
    w.state_mut().browser.sort_by(crate::browser::Column::Name);
    settle(&mut w);
    shot(&mut w, "window-light");
    let mut w = window(Launch::Browse(Some(path)), Theme::Dark);
    press(&mut w, "Extract To");
    shot(&mut w, "extract-dark");
}

/// Asked to close twice while a job is still running, the window asks once; Stop ends the job, and
/// nothing is left half written.
#[test]
fn closing_twice_under_work_asks_once_and_leaves_nothing_half_done() {
    let (dir, path) = archive("a.zip", |_| {});
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("readme.txt"), "mine").unwrap();
    let mut w = window(Launch::Browse(Some(path.clone())), Theme::Light);
    let ctx = w.ctx.clone();
    let job = crate::dialogs::ExtractJob {
        archives: vec![path],
        dest: out.clone(),
        options: rustrar_core::ops::extract::ExtractOptions::default(),
        relative: false,
        subfolder: crate::settings::Subfolder::Never,
        reveal: false,
    };
    w.state_mut().start_extract(&ctx, job);
    // It waits for the answer about readme.txt, so it is still running.
    settle(&mut w);
    assert!(w.state().is_busy());
    for _ in 0..2 {
        w.input_mut().viewports.entry(eframe::egui::ViewportId::ROOT).or_default().events.push(eframe::egui::ViewportEvent::Close);
        w.run_steps(2);
    }
    assert_eq!(w.get_all_by_label_contains("Stop it and close?").count(), 1);
    w.get_by_role_and_label(Role::Button, "Stop").click();
    let start = Instant::now();
    while w.state().is_busy() {
        w.run_steps(1);
        assert!(start.elapsed() < Duration::from_secs(30), "the job doesn't stop");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(fs::read_to_string(out.join("readme.txt")).unwrap(), "mine");
    let half: Vec<_> = walk(&out).into_iter().filter(|p| p.to_string_lossy().ends_with(".tmp")).collect();
    assert!(half.is_empty(), "{half:?}");
}

fn walk(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(walk(&path));
        }
        found.push(path);
    }
    found
}

/// Names that aren't UTF-8 can only be shown changed. Two of them must never be taken for each other,
/// nor for a real name that holds the replacement mark.
#[cfg(unix)]
#[test]
fn names_that_are_not_utf8_are_never_mistaken() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().unwrap();
    let one = dir.path().join(std::ffi::OsStr::from_bytes(b"a\xff.txt"));
    let two = dir.path().join(std::ffi::OsStr::from_bytes(b"a\xfe.txt"));
    let real = dir.path().join("a\u{FFFD}.txt");
    for (path, text) in [(&one, "one"), (&two, "two"), (&real, "real")] {
        fs::write(path, text).unwrap();
    }
    let mut w = window(Launch::Browse(Some(dir.path().to_path_buf())), Theme::Light);
    // Only the real name is listed, and the window says that two were left out.
    let names: Vec<String> = w.state().browser.rows.iter().filter(|r| !r.is_up).map(|r| r.name.clone()).collect();
    assert_eq!(names, ["a\u{FFFD}.txt"]);
    assert!(w.state().browser.error.as_deref().is_some_and(|e| e.starts_with("2 names")), "{:?}", w.state().browser.error);
    shot(&mut w, "names-left-out");
    // Chosen some other way, as from a file manager, they are refused before anything happens.
    w.state_mut().ask_add(vec![one.clone()], None);
    w.state_mut().ask_extract(vec![two.clone()]);
    // Each choice gets its own refusal, one after the other, and nothing else opens.
    for _ in 0..2 {
        settle(&mut w);
        w.get_by_label_contains("isn't valid UTF-8");
        // Named with its bytes written out, never like the real file.
        assert!(w.query_by_label_contains("\\xFF.txt").is_some() || w.query_by_label_contains("\\xFE.txt").is_some());
        shot(&mut w, "names-refused");
        press(&mut w, "Close");
    }
    assert!(w.query_by_label_contains("isn't valid UTF-8").is_none());
    // And the job itself takes neither of them, nor the real file in their place.
    let target = dir.path().join("out.zip");
    let ctx = w.ctx.clone();
    w.state_mut().start_add(&ctx, target.clone(), vec![one.clone(), two.clone()], AddOptions::default(), ScanOptions::default());
    settle(&mut w);
    assert!(!target.exists());
    for (path, text) in [(&one, "one"), (&two, "two"), (&real, "real")] {
        assert_eq!(fs::read_to_string(path).unwrap(), text);
    }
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

/// Converting in the window with "delete the original": every file of a TAR with names in an old encoding is in the new archive,
/// and only then is the old one removed.
#[cfg(unix)]
#[test]
fn converting_in_the_window_keeps_every_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("odd.tar");
    fs::write(&path, tar_with(&[b"caf\xe9.txt", b"plain.txt", b"ordner_\xfc/brief.txt"])).unwrap();
    let mut w = window(Launch::Browse(Some(dir.path().to_path_buf())), Theme::Light);
    let ctx = w.ctx.clone();
    w.state_mut().start_convert(&ctx, vec![path.clone()], rustrar_core::format::Target::Zip, 5, true);
    settle(&mut w);
    let zip = dir.path().join("odd.zip");
    let archive = read::open(&zip, None, &Quiet).unwrap();
    let files = archive.entries().iter().filter(|e| !e.is_dir).count();
    assert_eq!(files, 3, "{:?}", archive.entries().iter().map(|e| &e.path).collect::<Vec<_>>());
}
