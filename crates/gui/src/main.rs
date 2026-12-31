#![cfg_attr(not(test), windows_subsystem = "windows")]
//! RustRAR's window.
//!
//! - `rustrar-gui [archive or folder]` opens the main window.
//! - `rustrar-gui add [--now] <files>`, `rustrar-gui extract [--smart|--here] <archives>` and
//!   `rustrar-gui test <archives>` do one job and close. Explorer's menu uses these.
//! - `--install` and `--uninstall` are for the setup program.

mod app;
mod batch;
mod browser;
mod dialogs;
#[cfg(windows)]
mod install;
mod jobs;
mod settings;
mod shell;
mod task;
mod transfer;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use eframe::egui;

pub enum Launch {
    Browse(Option<PathBuf>),
    Add { files: Vec<PathBuf>, now: bool },
    Extract { archives: Vec<PathBuf>, how: Where },
    Test(Vec<PathBuf>),
    /// The main window with its settings, for after the installation.
    Welcome,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Where {
    Ask,
    /// Into the archive's folder.
    Here,
    /// The same, with a folder of its own if the settings say so.
    Smart,
}

fn launch(arguments: Vec<std::ffi::OsString>) -> Option<Launch> {
    let command = arguments.first().map(|a| a.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    #[cfg(windows)]
    match command.as_str() {
        "--install" => {
            if let Err(e) = install::install() {
                shell::message("RustRAR", &e);
            }
            return Some(Launch::Welcome);
        }
        "--uninstall" => {
            install::uninstall();
            return None;
        }
        _ => {}
    }
    let paths: Vec<PathBuf> = arguments.iter().skip(1).map(PathBuf::from).collect();
    if let Some(e) = app::unreadable(paths.iter().chain(arguments.first().map(PathBuf::from).as_ref())) {
        shell::message("RustRAR", &e);
        return None;
    }
    let is_command = matches!(command.as_str(), "add" | "extract" | "test") && arguments.len() > 1;
    if !is_command {
        return Some(Launch::Browse(arguments.into_iter().next().map(PathBuf::from)));
    }
    let (switches, files): (Vec<_>, Vec<_>) =
        arguments.into_iter().skip(1).partition(|a| a.to_string_lossy().starts_with("--"));
    let has = |name: &str| switches.iter().any(|s| s == name);
    // Explorer starts the program once for each selected file. File managers elsewhere pass all
    // of them at once.
    let key = format!("{command}{}", switches.iter().map(|s| s.to_string_lossy()).collect::<String>());
    let files: Vec<PathBuf> = files.into_iter().map(PathBuf::from).collect();
    let files = if cfg!(windows) { batch::gather(&key, files)? } else { files };
    Some(match command.as_str() {
        "add" => Launch::Add { files, now: has("--now") },
        "test" => Launch::Test(files),
        _ => {
            let how = if has("--smart") { Where::Smart } else if has("--here") { Where::Here } else { Where::Ask };
            Launch::Extract { archives: files, how }
        }
    })
}

/// Set for a second attempt with the other way of drawing.
const FALLBACK: &str = "RUSTRAR_DIRECT3D";

fn main() {
    let Some(launch) = launch(std::env::args_os().skip(1).collect()) else { return };
    let settings = settings::Settings::load();
    let solo = !matches!(launch, Launch::Browse(_) | Launch::Welcome);
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/logo.png")).unwrap_or_default();
    let size = if solo { [640.0, 560.0] } else { settings.window.unwrap_or([980.0, 640.0]) };
    // OpenGL starts fastest. Remote desktops and virtual machines may lack it, but have Direct3D.
    let fallback = std::env::var_os(FALLBACK).is_some();
    let options = eframe::NativeOptions {
        renderer: if fallback { eframe::Renderer::Wgpu } else { eframe::Renderer::Glow },
        viewport: egui::ViewportBuilder::default()
            .with_title("RustRAR")
            .with_app_id("RustRAR")
            .with_icon(icon)
            .with_inner_size(size)
            .with_min_inner_size(if solo { [420.0, 160.0] } else { [560.0, 360.0] })
            .with_drag_and_drop(true),
        centered: true,
        ..Default::default()
    };
    let run = || eframe::run_native("RustRAR", options, Box::new(|cc| Ok(Box::new(app::App::new(&cc.egui_ctx, settings, launch)))));
    #[cfg(windows)]
    let (result, stopped) = (run().map_err(|e| e.to_string()), false);
    // Elsewhere a missing system library makes the window library stop instead of returning an error.
    #[cfg(not(windows))]
    let (result, stopped) = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(result) => (result.map_err(|e| e.to_string()), false),
        Err(stop) => (Err(stopped_because(&*stop)), true),
    };
    if let Err(e) = result {
        // A process can open its first window only once, so another one has to try.
        if !fallback && !stopped {
            let program = std::env::current_exe().unwrap_or_default();
            let again = std::process::Command::new(program).args(std::env::args_os().skip(1)).env(FALLBACK, "1").spawn();
            if again.is_ok() {
                return;
            }
        }
        let cli = if cfg!(windows) { "rustrar.exe" } else { "rustrar" };
        shell::message("RustRAR", &format!("The window can't be shown: {e}\n\nThe command line, {cli}, still works."));
        std::process::exit(1);
    }
}

/// Why the window library stopped, with the package to install when a system library is missing.
#[cfg(not(windows))]
fn stopped_because(stop: &(dyn std::any::Any + Send)) -> String {
    let why = stop.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| stop.downcast_ref::<String>().cloned());
    let why = why.unwrap_or_else(|| "it stopped unexpectedly".into());
    if why.contains("libxkbcommon-x11") {
        format!("{why}\n\nInstall the package libxkbcommon-x11-0 (Debian, Ubuntu, Mint) or libxkbcommon-x11 (Fedora, Arch).")
    } else {
        why
    }
}

#[cfg(all(test, not(windows)))]
mod stops {
    #[test]
    fn a_missing_library_is_named_with_its_package() {
        let stop = std::panic::catch_unwind(|| panic!("Library libxkbcommon-x11.so could not be loaded.")).unwrap_err();
        let text = super::stopped_because(&*stop);
        assert!(text.starts_with("Library libxkbcommon-x11.so could not be loaded."), "{text}");
        assert!(text.contains("libxkbcommon-x11-0"), "{text}");
        let stop = std::panic::catch_unwind(|| panic!("{}", 7)).unwrap_err();
        assert_eq!(super::stopped_because(&*stop), "7");
    }
}
