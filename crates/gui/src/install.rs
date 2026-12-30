//! What the setup program needs beyond unpacking: a shortcut, an entry in Windows' list of
//! programs, and the way back. All of it for the current user, without administrator rights.

use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{HSTRING, Interface};

use crate::shell;

const ENTRY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\RustRAR";

/// The files that setup unpacks. Nothing else in the folder is ours to delete.
pub const FILES: [&str; 7] = [
    "rustrar-gui.exe",
    "rustrar.exe",
    "rustrar-sfx.exe",
    "rustrar-sfx-console.exe",
    "README.md",
    "LICENSE.txt",
    "THIRD-PARTY.txt",
];

fn shortcut() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join(r"Microsoft\Windows\Start Menu\Programs\RustRAR.lnk"))
}

fn write_shortcut(at: &Path, program: &Path) -> windows::core::Result<()> {
    // SAFETY: plain calls on live objects.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(program))?;
        link.SetDescription(&HSTRING::from("Archive manager"))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(at), true)
    }
}

fn register(program: &Path) -> bool {
    let quoted = format!("\"{}\"", program.display());
    let folder = program.parent().unwrap_or(program).display().to_string();
    [
        ("DisplayName", "RustRAR"),
        ("DisplayVersion", rustrar_core::VERSION),
        ("Publisher", "RustRAR contributors"),
        ("DisplayIcon", &quoted),
        ("InstallLocation", &folder),
        ("UninstallString", &format!("{quoted} --uninstall")),
        ("URLInfoAbout", "https://github.com/Septharoth/RustRAR"),
    ]
    .iter()
    .all(|(name, value)| shell::set_value(ENTRY, name, value))
}

pub fn install() -> Result<(), String> {
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    if let Some(at) = shortcut() {
        write_shortcut(&at, &program).map_err(|e| format!("The Start menu entry can't be created: {e}"))?;
    }
    if register(&program) { Ok(()) } else { Err("RustRAR can't be added to the list of programs".into()) }
}

fn unregister() {
    for extension in shell::EXTENSIONS {
        shell::associate(extension, false);
    }
    shell::set_context_menu(false);
    shell::delete_key(shell::CLASS);
    shell::delete_key(ENTRY);
    shell::associations_changed();
}

pub fn uninstall() {
    if !shell::confirm("RustRAR", "Remove RustRAR from this computer? Your settings are kept.") {
        return;
    }
    // Only what setup installed: a copy started from elsewhere has no files to delete.
    let installed = shell::get_value(ENTRY, "InstallLocation").map(PathBuf::from);
    unregister();
    if let Some(at) = shortcut() {
        let _ = std::fs::remove_file(at);
    }
    let own = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.to_path_buf()));
    if let Some(folder) = own.filter(|f| Some(f) == installed.as_ref()) {
        let _ = remove_later(&folder);
    }
}

/// A running program can't delete itself, so the command prompt does it a moment later.
fn remove_later(folder: &Path) -> std::io::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // Relative names, and the folder in a variable, need no quoting.
    let files = FILES.join(" ");
    // Twice, in case the program takes its time to end.
    let step = format!(r"%SystemRoot%\System32\ping.exe -n 3 127.0.0.1 >nul & del /q {files} 2>nul");
    let line = format!("/d /c {step} & {step} & cd .. & rmdir \"%RUSTRAR_FOLDER%\"");
    Command::new("cmd.exe")
        .raw_arg(line)
        .current_dir(folder)
        .env("RUSTRAR_FOLDER", folder.file_name().unwrap_or_default())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_only_its_own_files() {
        let dir = tempfile::tempdir().unwrap();
        for (name, other) in [("R & R", false), ("mine too", true)] {
            let folder = dir.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            FILES.iter().for_each(|f| std::fs::write(folder.join(f), "x").unwrap());
            if other {
                std::fs::write(folder.join("notes.txt"), "x").unwrap();
            }
            remove_later(&folder).unwrap().wait().unwrap();
            assert_eq!(folder.exists(), other);
            if other {
                assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
            }
        }
    }

    #[test]
    fn the_list_of_programs() {
        shell::with_test_registry(|| {
            assert!(register(Path::new(r"C:\Some where\rustrar-gui.exe")));
            assert!(shell::associate("7z", true) && shell::set_context_menu(true));
            let get = |name| shell::get_value(ENTRY, name);
            assert_eq!(get("UninstallString").as_deref(), Some(r#""C:\Some where\rustrar-gui.exe" --uninstall"#));
            assert_eq!(get("InstallLocation").as_deref(), Some(r"C:\Some where"));
            unregister();
            assert_eq!(get("DisplayName"), None);
            assert!(!shell::is_associated("7z") && !shell::has_context_menu());
        });
    }

    #[test]
    fn shortcuts() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("a.lnk");
        write_shortcut(&at, &std::env::current_exe().unwrap()).unwrap();
        assert!(at.metadata().unwrap().len() > 100);
    }
}
