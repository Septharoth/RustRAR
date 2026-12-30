//! The main window.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{
    self, Align, Color32, CornerRadius, Event, Image, ImageSource, Key, KeyboardShortcut, Layout, Modifiers, Panel,
    RichText, Sense, TextEdit, TextureHandle, Ui, Vec2, ViewportCommand, include_image, pos2, vec2,
};
use egui_extras::{Column as Width, TableBuilder};
use rustrar_core::format::{Target, looks_like_archive};
use rustrar_core::ops::extract::ExtractOptions;
use rustrar_core::sfx::SfxConfig;
use rustrar_core::{Error, names, time};

use crate::browser::{Browser, Column, Place, grouped, parent};
use crate::dialogs::{self, Confirm, Dialog, ExtractJob, Input, Message, Reply, Step};
use crate::settings::{Favorite, Settings, Subfolder, Theme};
use crate::task::{Found, Outcome, Question, Task};
use crate::{Launch, Where, shell};

/// A file from an archive that was opened in another program.
struct Watched {
    file: PathBuf,
    modified: Option<SystemTime>,
    archive: PathBuf,
    name: String,
}

pub struct App {
    pub settings: Settings,
    pub browser: Browser,
    pub tasks: Vec<Task>,
    pub password: Option<String>,
    /// The archive being opened was unpacked from the one in the window.
    pub nested: bool,
    dialogs: Vec<Box<dyn Dialog>>,
    replies: HashMap<usize, Reply>,
    /// Started for a single job: no main window, and close when done.
    solo: bool,
    temp: Option<PathBuf>,
    watched: Vec<Watched>,
    icons: HashMap<String, Option<TextureHandle>>,
    typed: (String, Instant),
    address: Option<String>,
    show_filter: bool,
    toast: Option<(String, Instant)>,
    tree: HashMap<PathBuf, Vec<PathBuf>>,
    title: String,
    was_focused: bool,
    solo_size: Vec2,
    closing: bool,
    paste_held: bool,
    /// The open archive is being read again rather than opened.
    reload: bool,
    /// Folder and file to show once an archive is open.
    go_to: Option<(String, String)>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Command {
    Open,
    Add,
    ExtractTo,
    ExtractNow,
    Test,
    View,
    ViewInside,
    Delete,
    Rename,
    Find,
    Wizard,
    Info,
    Repair,
    Convert,
    Comment,
    Protect,
    Sfx,
    Benchmark,
    Settings,
    Password,
    Passwords,
    AddFavorite,
    Favorites,
    SelectAll,
    Invert,
    SelectGroup,
    DeselectGroup,
    Refresh,
    Up,
    Back,
    Forward,
    NewFolder,
    CopyNames,
    CopyFiles,
    Paste,
    Filter,
    About,
    Exit,
}

const CTRL: Modifiers = Modifiers::COMMAND;
const ALT: Modifiers = Modifiers::ALT;
const SHORTCUTS: &[(Command, Modifiers, Key)] = &[
    (Command::Open, CTRL, Key::O),
    (Command::Password, CTRL, Key::P),
    (Command::SelectAll, CTRL, Key::A),
    (Command::AddFavorite, CTRL, Key::D),
    (Command::CopyFiles, CTRL, Key::C),
    (Command::CopyNames, Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::C),
    (Command::Paste, CTRL, Key::V),
    (Command::Filter, CTRL, Key::F),
    (Command::Settings, CTRL, Key::S),
    (Command::Add, ALT, Key::A),
    (Command::ExtractTo, ALT, Key::E),
    (Command::ExtractNow, ALT, Key::W),
    (Command::Test, ALT, Key::T),
    (Command::ViewInside, ALT, Key::V),
    (Command::Info, ALT, Key::I),
    (Command::Repair, ALT, Key::R),
    (Command::Convert, ALT, Key::Q),
    (Command::Comment, ALT, Key::M),
    (Command::Protect, ALT, Key::P),
    (Command::Sfx, ALT, Key::X),
    (Command::Benchmark, ALT, Key::B),
    (Command::Back, ALT, Key::ArrowLeft),
    (Command::Forward, ALT, Key::ArrowRight),
    (Command::Up, ALT, Key::ArrowUp),
    (Command::Rename, Modifiers::NONE, Key::F2),
    (Command::Find, Modifiers::NONE, Key::F3),
    (Command::Refresh, Modifiers::NONE, Key::F5),
    (Command::NewFolder, Modifiers::NONE, Key::F7),
    (Command::Delete, Modifiers::NONE, Key::Delete),
    (Command::Up, Modifiers::NONE, Key::Backspace),
    (Command::SelectGroup, Modifiers::NONE, Key::Plus),
    (Command::DeselectGroup, Modifiers::NONE, Key::Minus),
];

/// Commands of the menu that are not always possible.
const MENU: &[Command] = &[
    Command::Add, Command::ExtractTo, Command::ExtractNow, Command::Test, Command::Info, Command::Convert,
    Command::Repair, Command::Protect, Command::View, Command::ViewInside, Command::Rename, Command::Delete,
    Command::CopyNames, Command::CopyFiles, Command::Paste, Command::Comment, Command::Sfx, Command::NewFolder, Command::AddFavorite,
];

impl App {
    pub fn new(ctx: &egui::Context, settings: Settings, launch: Launch) -> Self {
        egui_extras::install_image_loaders(ctx);
        fonts(ctx);
        clean_old_temp();
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
        let folder = settings.last_folder.clone().filter(|p| p.is_dir()).or(home).unwrap_or_else(|| PathBuf::from("."));
        let mut app = App {
            browser: Browser::new(folder),
            tasks: Vec::new(),
            password: None,
            nested: false,
            dialogs: Vec::new(),
            replies: HashMap::new(),
            solo: !matches!(launch, Launch::Browse(_) | Launch::Welcome),
            temp: None,
            watched: Vec::new(),
            icons: HashMap::new(),
            typed: (String::new(), Instant::now()),
            address: None,
            show_filter: false,
            toast: None,
            tree: HashMap::new(),
            title: String::new(),
            was_focused: true,
            solo_size: Vec2::ZERO,
            closing: false,
            paste_held: false,
            reload: false,
            go_to: None,
            settings,
        };
        app.apply_look(ctx);
        app.browser.refresh(app.settings.show_hidden);
        let absolute = |p: PathBuf| std::path::absolute(&p).unwrap_or(p);
        match launch {
            Launch::Browse(None) => {}
            Launch::Welcome => app.dialogs.push(Box::new(dialogs::SettingsDialog::integration(&app.settings))),
            Launch::Browse(Some(path)) => {
                let path = absolute(path);
                if path.is_dir() {
                    app.go(Place::Disk(path));
                } else {
                    if let Some(folder) = path.parent().filter(|p| p.is_dir()) {
                        app.go(Place::Disk(folder.into()));
                    }
                    app.open_archive(ctx, path, false);
                }
            }
            Launch::Add { files, now } => {
                let files = files.into_iter().map(absolute).collect::<Vec<_>>();
                let dialog = app.add_dialog(files, None);
                match dialog.build() {
                    Ok((path, options, scan)) if now => {
                        let path = if path.exists() { names::unused(&path) } else { path };
                        app.start_add(ctx, path, dialog.files, options, scan);
                    }
                    _ => app.dialogs.push(Box::new(dialog)),
                }
            }
            Launch::Extract { archives, how } => {
                let archives: Vec<PathBuf> = archives.into_iter().map(absolute).collect();
                match how {
                    Where::Ask => app.ask_extract(archives),
                    _ => app.extract_now(ctx, archives, how),
                }
            }
            Launch::Test(archives) => app.start_test(ctx, archives.into_iter().map(absolute).collect()),
        }
        app
    }

    fn apply_look(&self, ctx: &egui::Context) {
        ctx.set_theme(match self.settings.theme {
            Theme::System => egui::ThemePreference::System,
            Theme::Light => egui::ThemePreference::Light,
            Theme::Dark => egui::ThemePreference::Dark,
        });
        ctx.set_zoom_factor(self.settings.zoom);
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            ctx.style_mut_of(theme, |s| {
                s.spacing.item_spacing = vec2(8.0, 6.0);
                s.spacing.button_padding = vec2(8.0, 3.0);
                s.interaction.selectable_labels = false;
                s.spacing.window_margin = egui::Margin::same(14);
                let v = &mut s.visuals;
                v.window_shadow = egui::Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_black_alpha(70) };
                let line = if theme == egui::Theme::Light { 0xc9ced6 } else { 0x434a54u32 };
                let line = Color32::from_rgb((line >> 16) as u8, (line >> 8) as u8, line as u8);
                v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, line);
                if theme == egui::Theme::Light {
                    v.panel_fill = Color32::from_rgb(0xf6, 0xf7, 0xf9);
                    v.window_fill = Color32::from_rgb(0xfb, 0xfb, 0xfc);
                    v.override_text_color = Some(Color32::from_rgb(0x1f, 0x24, 0x2b));
                    v.weak_text_color = Some(Color32::from_rgb(0x66, 0x6e, 0x79));
                    v.extreme_bg_color = Color32::WHITE;
                    v.faint_bg_color = Color32::from_rgb(0xf6, 0xf7, 0xf9);
                    v.selection.bg_fill = Color32::from_rgb(0xcf, 0xe2, 0xfa);
                    v.selection.stroke.color = Color32::from_rgb(0x0f, 0x3d, 0x73);
                    v.widgets.noninteractive.bg_stroke.color = Color32::from_rgb(0xd9, 0xdd, 0xe3);
                    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(0xe9, 0xec, 0xf0);
                } else {
                    v.panel_fill = Color32::from_rgb(0x22, 0x25, 0x2a);
                    v.window_fill = Color32::from_rgb(0x28, 0x2c, 0x32);
                    v.override_text_color = Some(Color32::from_rgb(0xe4, 0xe7, 0xeb));
                    v.weak_text_color = Some(Color32::from_rgb(0x9a, 0xa3, 0xaf));
                    v.extreme_bg_color = Color32::from_rgb(0x1a, 0x1c, 0x20);
                    v.faint_bg_color = Color32::from_rgb(0x1f, 0x22, 0x26);
                    v.selection.bg_fill = Color32::from_rgb(0x26, 0x4a, 0x75);
                    v.selection.stroke.color = Color32::from_rgb(0xd8, 0xe8, 0xfb);
                }
            });
        }
    }

    pub fn settings_changed(&mut self, ctx: &egui::Context) {
        self.apply_look(ctx);
        self.settings.save();
        self.refresh();
    }

    pub fn go(&mut self, place: Place) {
        self.browser.go(place, self.settings.show_hidden);
        self.address = None;
    }
    pub fn refresh(&mut self) {
        self.tree.clear();
        self.browser.refresh(self.settings.show_hidden);
    }

    pub fn fail(&mut self, title: &str, text: &str) {
        self.dialogs.push(Box::new(Message { title: title.into(), text: text.into(), lines: Vec::new() }));
    }

    pub fn report(&mut self, title: &str, text: &str, lines: Vec<String>) {
        self.dialogs.push(Box::new(Message { title: title.into(), text: text.into(), lines }));
    }

    /// For the archive in the window, so that later commands needn't ask.
    pub fn ask_archive_password(&mut self) {
        self.dialogs.push(Box::new(dialogs::SessionPassword::for_archive()));
    }

    pub fn say(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    /// A new folder inside the one for this window's temporary files.
    pub fn temp_folder(&mut self) -> std::io::Result<PathBuf> {
        let base = match &self.temp {
            Some(t) => t.clone(),
            None => {
                let parent = match self.settings.temp_folder.clone() {
                    Some(folder) => folder,
                    None => rustrar_core::platform::private_temp()?,
                };
                let own = parent.join(format!("view-{:016x}", rand::random::<u64>()));
                std::fs::create_dir_all(&own)?;
                self.temp = Some(own.clone());
                own
            }
        };
        let folder = base.join(format!("{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&folder)?;
        Ok(folder)
    }

    // ------------------------------------------------------------ commands

    /// Archives the command is for: those selected on disk. Empty for the open one.
    fn chosen_archives(&self) -> Vec<PathBuf> {
        if self.browser.in_archive() {
            return Vec::new();
        }
        self.browser.chosen().iter().filter(|r| !r.is_dir).map(|r| PathBuf::from(&r.path)).collect()
    }

    fn need_archives(&mut self) -> Option<Vec<PathBuf>> {
        let archives = self.chosen_archives();
        if archives.is_empty() && !self.browser.in_archive() {
            self.fail("No archive selected", "Select one or more archives first.");
            return None;
        }
        Some(archives)
    }

    /// The archive open in the window, or the one selected.
    fn one_archive(&mut self) -> Option<PathBuf> {
        if let (true, Some(a)) = (self.browser.in_archive(), &self.browser.archive) {
            return Some(a.path.clone());
        }
        self.need_archives()?.into_iter().next()
    }

    fn add_dialog(&self, files: Vec<PathBuf>, archive: Option<PathBuf>) -> dialogs::Add {
        let mut profile = self.settings.profiles[0].clone();
        let mut prefix = String::new();
        let path = match archive {
            Some(path) => {
                // The format of an existing archive can't be chosen any more.
                if let Some(t) = Target::from_path(&path) {
                    profile.target = t;
                }
                if self.browser.archive.as_ref().is_some_and(|a| a.path == path) {
                    prefix = self.browser.inner().to_string();
                }
                path
            }
            None => {
                let folder = files.first().and_then(|f| f.parent()).unwrap_or(Path::new(""));
                // One file gives its name, several that of their folder.
                let name = match &files[..] {
                    [one] if one.is_dir() => one.file_name(),
                    [one] => one.file_stem(),
                    _ => folder.file_name(),
                };
                let name = name.map_or("Archive".into(), |n| n.to_string_lossy().into_owned());
                folder.join(format!("{name}.{}", profile.target.extension()))
            }
        };
        dialogs::Add::new(files, path, profile, prefix)
    }

    pub fn ask_add(&mut self, files: Vec<PathBuf>, archive: Option<PathBuf>) {
        if let Some(e) = unreadable(files.iter().chain(&archive)) {
            return self.fail("Add", &e);
        }
        let dialog = self.add_dialog(files, archive);
        self.dialogs.push(Box::new(dialog));
    }

    pub fn ask_extract(&mut self, archives: Vec<PathBuf>) {
        if let Some(e) = unreadable(&archives) {
            return self.fail("Extract", &e);
        }
        let path = archives.first().cloned().or_else(|| self.browser.archive.as_ref().map(|a| a.path.clone()));
        let Some(path) = path else { return };
        let folder = path.parent().unwrap_or(Path::new("."));
        let mut dest = folder.join(names::archive_stem(&path));
        let mut each = Subfolder::Never;
        if archives.len() > 1 {
            dest = folder.to_path_buf();
            each = Subfolder::Always;
        }
        let mut dialog = dialogs::Extract::new(archives, dest, &self.settings);
        dialog.set_subfolder(each);
        self.dialogs.push(Box::new(dialog));
    }

    fn extract_now(&mut self, ctx: &egui::Context, archives: Vec<PathBuf>, how: Where) {
        let path = archives.first().cloned().or_else(|| self.browser.archive.as_ref().map(|a| a.path.clone()));
        let Some(folder) = path.as_deref().and_then(Path::parent).map(Path::to_path_buf) else { return };
        // Part of an archive goes right here.
        let partial = archives.is_empty() && !self.browser.chosen().is_empty();
        let subfolder = if partial || how == Where::Here { Subfolder::Never } else { self.settings.subfolder };
        let options = ExtractOptions {
            overwrite: self.settings.overwrite,
            keep_broken: self.settings.keep_broken,
            web_mark: self.settings.web_mark,
            threads: self.settings.threads,
            ..Default::default()
        };
        let reveal = self.settings.show_in_explorer;
        self.start_extract(ctx, ExtractJob { archives, dest: folder, options, relative: true, subfolder, reveal });
    }

    /// Whether a command makes sense now.
    fn enabled(&self, command: Command) -> bool {
        let inside = self.browser.in_archive();
        let some = !self.browser.selected.is_empty();
        let files = self.browser.place != Place::Computer;
        match command {
            Command::Add => files,
            Command::ExtractTo | Command::ExtractNow | Command::Test | Command::Info | Command::Convert => inside || some,
            Command::Repair | Command::Protect => inside || some,
            Command::View | Command::Rename => self.browser.selected.len() == 1,
            Command::ViewInside => self.browser.selected.len() == 1,
            Command::Delete | Command::CopyNames | Command::CopyFiles => some,
            Command::Paste => files,
            Command::Comment => inside,
            Command::Sfx => inside && cfg!(windows),
            Command::NewFolder => files && !inside,
            Command::Up => files,
            Command::Back => self.browser.can_go_back(),
            Command::Forward => self.browser.can_go_forward(),
            Command::AddFavorite => files,
            _ => true,
        }
    }

    fn run(&mut self, ctx: &egui::Context, command: Command) {
        if !self.enabled(command) {
            return;
        }
        let hidden = self.settings.show_hidden;
        match command {
            Command::Open => {
                if let Some(path) = dialogs::pick_archive(&self.browser.folder) {
                    self.open_archive(ctx, path, false);
                }
            }
            Command::Add => {
                if self.browser.in_archive() {
                    let files = rfd::FileDialog::new().set_title("Files to add").pick_files().unwrap_or_default();
                    let archive = self.browser.archive.as_ref().map(|a| a.path.clone());
                    if !files.is_empty() {
                        self.ask_add(files, archive);
                    }
                    return;
                }
                let mut files: Vec<PathBuf> = self.browser.chosen().iter().map(|r| r.path.clone().into()).collect();
                if files.is_empty() {
                    files = rfd::FileDialog::new().set_directory(&self.browser.folder).pick_files().unwrap_or_default();
                }
                if !files.is_empty() {
                    self.ask_add(files, None);
                }
            }
            Command::ExtractTo => {
                if let Some(archives) = self.need_archives() {
                    self.ask_extract(archives);
                }
            }
            Command::ExtractNow => {
                if let Some(archives) = self.need_archives() {
                    self.extract_now(ctx, archives, Where::Smart);
                }
            }
            Command::Test => {
                if let Some(archives) = self.need_archives() {
                    self.start_test(ctx, archives);
                }
            }
            Command::View => self.activate(ctx, self.selected_row()),
            Command::ViewInside => {
                let Some(row) = self.selected_row().and_then(|i| self.browser.rows.get(i)).filter(|r| !r.is_dir) else {
                    return;
                };
                let (path, name) = (row.path.clone(), row.name.clone());
                if self.browser.in_archive() {
                    self.start_view(ctx, path, true);
                } else {
                    self.view_file(name, Path::new(&path));
                }
            }
            Command::Delete => self.ask_delete(),
            Command::Rename => {
                let Some(row) = self.browser.chosen().first().map(|r| (*r).clone()) else { return };
                let inside = self.browser.in_archive();
                self.dialogs.push(Box::new(Input::new("Rename", "New name", &row.name.clone(), move |app, ctx, name| {
                    if name == row.name {
                        return;
                    }
                    if name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) {
                        return app.fail("Rename", "A name can't contain any of  \\ / : * ? \" < > |");
                    }
                    if inside {
                        let folder = parent(&row.path);
                        let to = if folder.is_empty() { name } else { format!("{folder}/{name}") };
                        return app.start_rename(ctx, row.path, to);
                    }
                    let from = PathBuf::from(&row.path);
                    let to = from.with_file_name(&name);
                    // Renaming only the case is fine, replacing another file isn't.
                    if to.exists() && !rustrar_core::ops::scan::same_file(&from, &to) {
                        return app.fail("Rename", &format!("{name} already exists."));
                    }
                    match std::fs::rename(&from, &to) {
                        Ok(()) => {
                            app.refresh();
                            app.browser.select_name(&name);
                        }
                        Err(e) => app.fail("Rename", &e.to_string()),
                    }
                })));
            }
            Command::Find => {
                let inside = self.browser.in_archive();
                self.dialogs.push(Box::new(dialogs::Find::new(self.browser.folder.clone(), inside)));
            }
            Command::Wizard => {
                let archive = self.browser.archive.as_ref().map(|a| a.path.clone());
                self.dialogs.push(Box::new(dialogs::Wizard { folder: self.browser.folder.clone(), archive }));
            }
            Command::Info => {
                if let (true, Some(a)) = (self.browser.in_archive(), &self.browser.archive) {
                    let info = dialogs::Info::new(a.path.clone(), a.info.clone(), &a.entries);
                    self.dialogs.push(Box::new(info));
                } else if let Some(path) = self.one_archive() {
                    match rustrar_core::read::open(&path, self.password.as_deref(), &rustrar_core::Quiet) {
                        Ok(a) => {
                            let info = dialogs::Info::new(a.path.clone(), a.info().clone(), a.entries());
                            self.dialogs.push(Box::new(info));
                        }
                        Err(e) => self.fail("Information", &e.to_string()),
                    }
                }
            }
            Command::Repair => {
                if let Some(path) = self.one_archive() {
                    self.start_repair(ctx, path);
                }
            }
            Command::Protect => {
                if let Some(path) = self.one_archive() {
                    self.dialogs.push(Box::new(dialogs::Protect { path, percent: 5 }));
                }
            }
            Command::Convert => {
                let archives = match self.chosen_archives() {
                    list if list.is_empty() => self.one_archive().into_iter().collect(),
                    list => list,
                };
                if !archives.is_empty() {
                    let target = Target::SevenZip;
                    self.dialogs.push(Box::new(dialogs::Convert { archives, target, level: 3, remove: false }));
                }
            }
            Command::Comment => {
                let Some(a) = &self.browser.archive else { return };
                let editable = rustrar_core::ops::add::target_of(&a.info).is_ok_and(|t| t.supports_comment());
                let text = a.info.comment.clone().unwrap_or_default();
                self.dialogs.push(Box::new(dialogs::CommentDialog { text, editable }));
            }
            Command::Sfx => self.dialogs.push(Box::new(dialogs::ToSfx(SfxConfig::default()))),
            Command::Benchmark => self.dialogs.push(Box::new(dialogs::BenchmarkDialog::new())),
            Command::Settings => self.dialogs.push(Box::new(dialogs::SettingsDialog::new(&self.settings))),
            Command::Passwords => self.dialogs.push(Box::new(dialogs::SettingsDialog::passwords(&self.settings))),
            Command::Favorites => self.dialogs.push(Box::new(dialogs::SettingsDialog::favorites(&self.settings))),
            Command::Password => self.dialogs.push(Box::new(dialogs::SessionPassword::default())),
            Command::AddFavorite => {
                let path = match (&self.browser.place, &self.browser.archive) {
                    (Place::Archive(_), Some(a)) => a.path.clone(),
                    _ => self.browser.folder.clone(),
                };
                let inner = self.browser.inner().to_string();
                let name = path.file_name().map_or(path.display().to_string(), |n| n.to_string_lossy().into_owned());
                self.dialogs.push(Box::new(Input::new("Add to favorites", "Name", &name, move |app, _, name| {
                    app.settings.favorites.push(Favorite { name, path, inner });
                    app.settings.save();
                })));
            }
            Command::SelectAll => self.browser.select_all(),
            Command::Invert => self.browser.invert(),
            Command::SelectGroup | Command::DeselectGroup => {
                let on = command == Command::SelectGroup;
                let title = if on { "Select" } else { "Deselect" };
                let label = "Files that fit this mask";
                self.dialogs.push(Box::new(Input::new(title, label, "*.*", move |app, _, mask| {
                    app.browser.select_mask(&mask, on);
                })));
            }
            Command::Refresh => {
                self.refresh();
                // The archive may have been changed by another program.
                if let Some(a) = self.browser.archive.as_ref().filter(|_| self.browser.in_archive() && !self.is_busy()) {
                    let path = a.path.clone();
                    self.reload = true;
                    self.open_archive(ctx, path, false);
                }
            }
            Command::Up => {
                self.browser.up(hidden);
                self.address = None;
            }
            Command::Back => self.browser.back(hidden),
            Command::Forward => self.browser.forward(hidden),
            Command::NewFolder => {
                let folder = self.browser.folder.clone();
                self.dialogs.push(Box::new(Input::new("New folder", "Name", "New folder", move |app, _, name| {
                    match std::fs::create_dir(folder.join(&name)) {
                        Ok(()) => {
                            app.refresh();
                            app.browser.select_name(&name);
                        }
                        Err(e) => app.fail("New folder", &e.to_string()),
                    }
                })));
            }
            Command::CopyNames => {
                let names: Vec<String> = self.browser.chosen().iter().map(|r| r.path.clone()).collect();
                self.say(format!("Copied {} names", names.len()));
                ctx.copy_text(names.join("\r\n"));
            }
            Command::CopyFiles => self.copy_files(),
            Command::Paste => {
                let files = crate::transfer::paste();
                if files.is_empty() {
                    return self.say("There are no files on the clipboard");
                }
                let archive = self.browser.archive.as_ref().filter(|_| self.browser.in_archive()).map(|a| a.path.clone());
                self.ask_add(files, archive);
            }
            Command::Filter => {
                self.show_filter = !self.show_filter;
                if !self.show_filter {
                    self.browser.filter.clear();
                    self.refresh();
                }
            }
            Command::About => self.dialogs.push(Box::new(dialogs::About)),
            Command::Exit => ctx.send_viewport_cmd(ViewportCommand::Close),
        }
    }

    #[cfg(test)]
    pub fn has_dialog(&self) -> bool {
        !self.dialogs.is_empty()
    }

    fn selected_row(&self) -> Option<usize> {
        self.browser.rows.iter().position(|r| self.browser.selected.contains(&r.name))
    }

    fn ask_delete(&mut self) {
        let chosen = self.browser.chosen();
        let what = match &chosen[..] {
            [] => return,
            [one] => format!("\"{}\"", one.name),
            many => format!("these {} items", many.len()),
        };
        let inside = self.browser.in_archive();
        let paths: Vec<PathBuf> = chosen.iter().map(|r| r.path.clone().into()).collect();
        let text = match inside {
            true => format!("Delete {what} from the archive? This can't be undone."),
            false => format!("Move {what} to the recycle bin?"),
        };
        self.dialogs.push(Box::new(Confirm {
            title: "Delete".into(),
            text,
            ok: "Delete".into(),
            action: Some(Box::new(move |app, ctx| {
                if inside {
                    return app.start_delete(ctx);
                }
                if let Err(e) = trash::delete_all(&paths) {
                    app.fail("Delete", &e.to_string());
                }
                app.refresh();
            })),
        }));
    }

    fn view_file(&mut self, name: String, path: &Path) {
        let data = match path.metadata() {
            Ok(m) if m.len() > 256 << 20 => Err(std::io::Error::other("The file is too large for the viewer")),
            _ => std::fs::read(path),
        };
        match data {
            Ok(data) => self.dialogs.push(Box::new(dialogs::Viewer::new(name, data))),
            Err(e) => self.fail("View", &e.to_string()),
        }
    }

    /// Double click or Enter.
    fn activate(&mut self, ctx: &egui::Context, index: Option<usize>) {
        let Some(row) = index.and_then(|i| self.browser.rows.get(i)).cloned() else { return };
        if row.is_up {
            return self.run(ctx, Command::Up);
        }
        if row.is_dir {
            return self.go(match self.browser.in_archive() {
                true => Place::Archive(row.path),
                false => Place::Disk(row.path.into()),
            });
        }
        if self.browser.in_archive() {
            return self.start_view(ctx, row.path, self.settings.internal_viewer && !looks_like_archive(Path::new(&row.name)));
        }
        let path = PathBuf::from(&row.path);
        // Programs may contain an archive too, but a double click should run them.
        if looks_like_archive(&path) {
            self.open_archive(ctx, path, false);
        } else if self.settings.internal_viewer {
            self.view_file(row.name, &path);
        } else if let Err(e) = shell::open(&path) {
            self.fail("Open", &e.to_string());
        }
    }

    /// Goes to a search result.
    pub fn locate(&mut self, ctx: &egui::Context, found: Found) {
        if found.name.is_empty() {
            if let Some(folder) = found.archive.parent() {
                self.go(Place::Disk(folder.into()));
            }
            let name = found.archive.file_name().unwrap_or_default().to_string_lossy().into_owned();
            return self.browser.select_name(&name);
        }
        let name = found.name.rsplit('/').next().unwrap_or("").to_string();
        let inner = parent(&found.name).to_string();
        if self.browser.archive.as_ref().is_some_and(|a| a.path == found.archive) {
            self.go(Place::Archive(inner));
            return self.browser.select_name(&name);
        }
        self.go_to = Some((inner, name));
        self.open_archive(ctx, found.archive, false);
    }

    // ------------------------------------------------------------ tasks

    fn poll_tasks(&mut self, ctx: &egui::Context) {
        let mut i = 0;
        while i < self.tasks.len() {
            let Some((result, password)) = self.tasks[i].poll() else {
                i += 1;
                continue;
            };
            let task = self.tasks.remove(i);
            self.replies.clear();
            match result {
                Ok(outcome) => self.finish(ctx, &task, outcome, password),
                Err(Error::Cancelled) => {
                    self.refresh();
                    self.reload = false;
                    self.go_to = None;
                }
                Err(e) => {
                    self.reload = false;
                    self.go_to = None;
                    let text = format!("{}: {e}", task.subject);
                    let lines = task.log.lock().unwrap().clone();
                    self.dialogs.push(Box::new(Message { title: task.title.clone(), text, lines }));
                    self.refresh();
                }
            }
        }
        if !self.tasks.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn finish(&mut self, ctx: &egui::Context, task: &Task, outcome: Outcome, password: Option<String>) {
        let hidden = self.settings.show_hidden;
        let nested_file = (outcome.message == "nested").then(|| outcome.launch.clone()).flatten();
        if let Some(mut archive) = outcome.opened {
            if archive.password.is_none() && password.is_some() {
                archive.set_password(password);
            }
            let same = self.browser.archive.as_ref().is_some_and(|a| {
                std::path::absolute(&archive.path).is_ok_and(|p| p == a.path)
            });
            if task.title == "Opening" && !std::mem::take(&mut self.reload) {
                if !self.nested {
                    let path = std::path::absolute(&archive.path).unwrap_or(archive.path.clone());
                    self.settings.remember_archive(&path);
                    self.settings.save();
                }
                let (inner, name) = self.go_to.take().unwrap_or_default();
                self.browser.show_archive(archive, inner, hidden, self.nested);
                self.browser.select_name(&name);
                self.address = None;
            } else if same {
                self.browser.reload_archive(archive, hidden);
            }
        } else if outcome.changed {
            self.refresh();
            // Everything was deleted from it, and so the archive itself.
            if self.browser.in_archive() && self.browser.archive.as_ref().is_some_and(|a| !a.path.exists()) {
                self.browser.up(hidden);
            }
        }
        if let Some(file) = nested_file {
            return self.open_archive(ctx, file, true);
        }
        if let Some((name, data)) = outcome.view {
            self.dialogs.push(Box::new(dialogs::Viewer::new(name, data)));
        }
        if let Some(file) = outcome.launch {
            if let Err(e) = shell::open(&file) {
                self.fail("Open", &format!("No program could open this file: {e}"));
            }
        }
        if let Some((file, archive, name)) = outcome.watch {
            let modified = file.metadata().and_then(|m| m.modified()).ok();
            self.watched.push(Watched { file, modified, archive, name });
        }
        if let Some(found) = outcome.found {
            if found.is_empty() && outcome.errors.is_empty() {
                self.fail("Find", "Nothing was found.");
            } else if !found.is_empty() {
                self.dialogs.push(Box::new(dialogs::Results { found }));
            }
        }
        if let Some(folder) = outcome.reveal {
            let _ = shell::open(&folder);
        }
        if !outcome.errors.is_empty() {
            let text = format!("{}: finished with {} messages", task.subject, outcome.errors.len());
            self.dialogs.push(Box::new(Message { title: task.title.clone(), text, lines: outcome.errors }));
        } else if task.title == "Testing" || self.solo && task.title == "Repairing" {
            self.fail(&task.title, &format!("{}: {}", task.subject, outcome.message));
        } else if !outcome.message.is_empty() {
            self.say(outcome.message);
        }
    }

    /// Offers to put files back that another program changed.
    fn check_watched(&mut self) {
        let mut changed = Vec::new();
        for w in &mut self.watched {
            let now = w.file.metadata().and_then(|m| m.modified()).ok();
            if now.is_some() && now != w.modified {
                w.modified = now;
                changed.push((w.file.clone(), w.archive.clone(), w.name.clone()));
            }
        }
        for (file, archive, name) in changed {
            let short = name.rsplit('/').next().unwrap_or(&name).to_string();
            self.dialogs.push(Box::new(Confirm {
                title: "File changed".into(),
                text: format!("{short} was changed by another program. Update it in the archive?"),
                ok: "Update".into(),
                action: Some(Box::new(move |app, ctx| {
                    let mut dialog = app.add_dialog(vec![file], Some(archive));
                    dialog.set_prefix(parent(&name));
                    match dialog.build() {
                        Ok((path, options, scan)) => app.start_add(ctx, path, dialog.files, options, scan),
                        Err(e) => app.fail("Update", &e),
                    }
                })),
            }));
        }
    }

    // ------------------------------------------------------------ drawing

    fn menu(&mut self, ui: &mut Ui) -> Option<Command> {
        let mut chosen = None;
        let mut favorite = None;
        let mut recent = None;
        let usable: Vec<Command> = MENU.iter().copied().filter(|c| self.enabled(*c)).collect();
        let enabled = |c: Command| usable.contains(&c) || !MENU.contains(&c);
        let ctx = ui.ctx().clone();
        egui::MenuBar::new().ui(ui, |ui| {
            let mut item = |ui: &mut Ui, text: &str, command: Command| {
                let mut button = egui::Button::new(text);
                if let Some((_, m, k)) = SHORTCUTS.iter().find(|(c, ..)| *c == command) {
                    button = button.shortcut_text(ctx.format_shortcut(&KeyboardShortcut::new(*m, *k)));
                }
                if ui.add_enabled(enabled(command), button).clicked() {
                    chosen = Some(command);
                    ui.close();
                }
            };
            ui.menu_button("File", |ui| {
                item(ui, "Open archive...", Command::Open);
                ui.menu_button("Recent archives", |ui| {
                    for path in &self.settings.recent {
                        if ui.button(path.display().to_string()).clicked() {
                            recent = Some(path.clone());
                            ui.close();
                        }
                    }
                    if self.settings.recent.is_empty() {
                        ui.weak("None yet");
                    }
                });
                item(ui, "New folder...", Command::NewFolder);
                ui.separator();
                item(ui, "Set default password...", Command::Password);
                item(ui, "Copy files", Command::CopyFiles);
                item(ui, "Paste files", Command::Paste);
                item(ui, "Copy full names", Command::CopyNames);
                ui.separator();
                item(ui, "Select all", Command::SelectAll);
                item(ui, "Select group...", Command::SelectGroup);
                item(ui, "Deselect group...", Command::DeselectGroup);
                item(ui, "Invert selection", Command::Invert);
                ui.separator();
                item(ui, "Exit", Command::Exit);
            });
            ui.menu_button("Commands", |ui| {
                item(ui, "Add files to archive...", Command::Add);
                item(ui, "Extract to a specified folder...", Command::ExtractTo);
                item(ui, "Extract without asking", Command::ExtractNow);
                item(ui, "Test archived files", Command::Test);
                ui.separator();
                item(ui, "Open", Command::View);
                item(ui, "View file", Command::ViewInside);
                item(ui, "Delete", Command::Delete);
                item(ui, "Rename...", Command::Rename);
                ui.separator();
                item(ui, "Archive comment...", Command::Comment);
                item(ui, "Protect archive from damage...", Command::Protect);
            });
            ui.menu_button("Tools", |ui| {
                item(ui, "Wizard...", Command::Wizard);
                item(ui, "Find files...", Command::Find);
                item(ui, "Filter this list", Command::Filter);
                item(ui, "Show information", Command::Info);
                ui.separator();
                item(ui, "Repair archive", Command::Repair);
                item(ui, "Convert archives...", Command::Convert);
                item(ui, "Convert to self-extracting...", Command::Sfx);
                ui.separator();
                item(ui, "Benchmark and hardware test...", Command::Benchmark);
            });
            ui.menu_button("Favorites", |ui| {
                item(ui, "Add to favorites...", Command::AddFavorite);
                item(ui, "Organize favorites...", Command::Favorites);
                if !self.settings.favorites.is_empty() {
                    ui.separator();
                }
                for f in &self.settings.favorites {
                    if ui.button(&f.name).on_hover_text(f.path.display().to_string()).clicked() {
                        favorite = Some(f.clone());
                        ui.close();
                    }
                }
            });
            ui.menu_button("Options", |ui| {
                item(ui, "Settings...", Command::Settings);
                item(ui, "Saved passwords...", Command::Passwords);
                item(ui, "Refresh", Command::Refresh);
                ui.separator();
                let mut changed = ui.checkbox(&mut self.settings.show_tree, "Folder tree").changed();
                changed |= ui.checkbox(&mut self.settings.show_comment, "Archive comments").changed();
                changed |= ui.checkbox(&mut self.settings.show_hidden, "Hidden files").changed();
                if changed {
                    self.settings.save();
                    self.browser.refresh(self.settings.show_hidden);
                }
            });
            ui.menu_button("Help", |ui| item(ui, "About RustRAR", Command::About));
        });
        if let Some(path) = recent {
            self.open_archive(&ctx, path, false);
        }
        if let Some(f) = favorite {
            if f.path.is_dir() {
                self.go(Place::Disk(f.path));
            } else {
                self.go_to = Some((f.inner, String::new()));
                self.open_archive(&ctx, f.path, false);
            }
        }
        chosen
    }

    fn toolbar(&mut self, ui: &mut Ui) -> Option<Command> {
        let mut buttons: Vec<(Command, &str, ImageSource)> = vec![
            (Command::Add, "Add", include_image!("../assets/add.svg")),
            (Command::ExtractTo, "Extract To", include_image!("../assets/extract.svg")),
            (Command::Test, "Test", include_image!("../assets/test.svg")),
            (Command::View, "View", include_image!("../assets/view.svg")),
            (Command::Delete, "Delete", include_image!("../assets/delete.svg")),
            (Command::Find, "Find", include_image!("../assets/find.svg")),
            (Command::Wizard, "Wizard", include_image!("../assets/wizard.svg")),
            (Command::Info, "Info", include_image!("../assets/info.svg")),
        ];
        if self.browser.in_archive() {
            buttons.push((Command::Comment, "Comment", include_image!("../assets/comment.svg")));
            buttons.push((Command::Protect, "Protect", include_image!("../assets/protect.svg")));
            buttons.push((Command::Sfx, "SFX", include_image!("../assets/sfx.svg")));
        } else {
            buttons.push((Command::Convert, "Convert", include_image!("../assets/convert.svg")));
            buttons.push((Command::Repair, "Repair", include_image!("../assets/repair.svg")));
        }
        let mut chosen = None;
        egui::ScrollArea::horizontal().scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (command, label, icon) in buttons {
                    let on = self.enabled(command);
                    if tool_button(ui, icon, label, on, self.settings.toolbar_text).clicked() {
                        chosen = Some(command);
                    }
                }
            });
        });
        chosen
    }

    fn address_bar(&mut self, ui: &mut Ui) -> Option<Command> {
        let mut chosen = None;
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            for (command, text, tip) in [(Command::Back, "◄", "Back"), (Command::Forward, "►", "Forward")] {
                if ui.add_enabled(self.enabled(command), egui::Button::new(text)).on_hover_text(tip).clicked() {
                    chosen = Some(command);
                }
            }
            let up = Image::new(include_image!("../assets/up.svg")).fit_to_exact_size(vec2(16.0, 16.0));
            if ui.add_enabled(self.enabled(Command::Up), egui::Button::image(up)).on_hover_text("Up").clicked() {
                chosen = Some(Command::Up);
            }
            ui.menu_button("▼", |ui| {
                for drive in shell::drives() {
                    if ui.button(format!("{}   {}", drive.name, drive.kind)).clicked() {
                        self.go(Place::Disk(drive.path.into()));
                        ui.close();
                    }
                }
            })
            .response
            .on_hover_text("Drives");
            let filter = if self.show_filter { 190.0 } else { 0.0 };
            let mut text = self.address.clone().unwrap_or_else(|| self.browser.address());
            let field = ui.add(
                TextEdit::singleline(&mut text)
                    .id_salt("address")
                    .hint_text("Computer")
                    .desired_width(ui.available_width() - filter),
            )
            .accessible_name("Address");
            if field.changed() {
                self.address = Some(text.clone());
            }
            if field.lost_focus() {
                if ui.input(|i| i.key_pressed(Key::Enter)) {
                    self.go_to_address(&ctx, text.trim().trim_matches('"'));
                }
                self.address = None;
            }
            if self.show_filter {
                let field = ui.add(
                    TextEdit::singleline(&mut self.browser.filter).id_salt("filter").hint_text("Filter").desired_width(170.0),
                )
                .accessible_name("Filter");
                if self.browser.filter.is_empty() && !field.has_focus() && self.typed.0.is_empty() {
                    field.request_focus();
                }
                if field.changed() {
                    self.browser.refresh(self.settings.show_hidden);
                }
                if field.has_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                    self.show_filter = false;
                    self.browser.filter.clear();
                    self.refresh();
                }
            }
        });
        chosen
    }

    fn go_to_address(&mut self, ctx: &egui::Context, text: &str) {
        if text.is_empty() {
            return self.go(Place::Computer);
        }
        let path = PathBuf::from(text);
        if path.is_dir() {
            return self.go(Place::Disk(path));
        }
        // A folder inside an archive: find where the archive's own name ends.
        let mut archive = path.clone();
        while !archive.is_file() {
            if !archive.pop() {
                return self.fail("Not found", &format!("{text} doesn't exist."));
            }
        }
        let inner = path.strip_prefix(&archive).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        self.go_to = Some((inner.trim_matches('/').into(), String::new()));
        self.open_archive(ctx, archive, false);
    }

    fn icon(&mut self, ctx: &egui::Context, name: &str, is_dir: bool) -> Option<TextureHandle> {
        let key = match is_dir {
            true => "/".to_string(),
            false => name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default(),
        };
        if let Some(icon) = self.icons.get(&key) {
            return icon.clone();
        }
        let sample = if is_dir { "folder".into() } else { format!("a.{key}") };
        let icon = shell::icon(&sample, is_dir).map(|(size, pixels)| {
            let image = egui::ColorImage::from_rgba_unmultiplied([size, size], &pixels);
            ctx.load_texture(format!("icon-{key}"), image, egui::TextureOptions::LINEAR)
        });
        self.icons.insert(key, icon.clone());
        icon
    }

    fn table(&mut self, ui: &mut Ui) -> Option<Command> {
        let inside = self.browser.in_archive();
        let computer = self.browser.place == Place::Computer;
        let mut columns: Vec<(Column, &str, f32)> = vec![(Column::Name, "Name", 300.0), (Column::Size, "Size", 100.0)];
        if inside {
            columns.push((Column::Packed, "Packed", 100.0));
        }
        columns.push((Column::Kind, "Type", if computer { 260.0 } else { 120.0 }));
        if !computer {
            columns.push((Column::Modified, "Modified", 130.0));
        }
        if inside {
            columns.push((Column::Checksum, "CRC32", 90.0));
        }
        let mut chosen = None;
        let mut sort = None;
        let mut click = None;
        let mut drag = false;
        let mut open = None;
        let ctx = ui.ctx().clone();
        let modifiers = ui.input(|i| i.modifiers);
        let row_height = 22.0;

        let mut table = TableBuilder::new(ui)
            .id_salt((inside, computer))
            .striped(true)
            .sense(Sense::click_and_drag())
            .cell_layout(Layout::left_to_right(Align::Center))
            .auto_shrink([false, false]);
        for (i, (_, _, width)) in columns.iter().enumerate() {
            let last = i == columns.len() - 1;
            let c = Width::initial(*width).at_least(48.0).clip(true).resizable(true);
            table = table.column(if last { Width::remainder().at_least(60.0).clip(true) } else { c });
        }
        if std::mem::take(&mut self.browser.scroll_to_cursor) {
            table = table.scroll_to_row(self.browser.cursor, None);
        }
        let (sorted, ascending) = self.browser.sort;
        table
            .header(24.0, |mut header| {
                for (column, title, _) in &columns {
                    let (_, response) = header.col(|ui| {
                        let arrow = if *column != sorted { "" } else if ascending { " ▲" } else { " ▼" };
                        ui.add_space(4.0);
                        ui.label(RichText::new(format!("{title}{arrow}")).strong());
                    });
                    if response.clicked() {
                        sort = Some(*column);
                    }
                }
            })
            .body(|body| {
                let rows = std::mem::take(&mut self.browser.rows);
                body.rows(row_height, rows.len(), |mut table_row| {
                    let i = table_row.index();
                    let row = &rows[i];
                    table_row.set_selected(self.browser.selected.contains(&row.name));
                    for (column, _, _) in &columns {
                        table_row.col(|ui| {
                            ui.add_space(4.0);
                            let right = |ui: &mut Ui, text: String| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.add_space(6.0);
                                    ui.add(egui::Label::new(text).truncate());
                                });
                            };
                            match column {
                                Column::Name => {
                                    if row.is_up {
                                        let up = Image::new(include_image!("../assets/up.svg"));
                                        ui.add(up.fit_to_exact_size(vec2(16.0, 16.0)));
                                    } else if let Some(icon) = self.icon(&ctx, &row.name, row.is_dir) {
                                        ui.add(Image::new(&icon).fit_to_exact_size(vec2(16.0, 16.0)));
                                    } else if row.is_dir {
                                        let folder = Image::new(include_image!("../assets/folder.svg"));
                                        ui.add(folder.fit_to_exact_size(vec2(16.0, 16.0)));
                                    }
                                    let mut name = row.name.clone();
                                    if row.encrypted {
                                        name += " *";
                                    }
                                    let text = RichText::new(name);
                                    let text = if row.is_link { text.italics() } else { text };
                                    ui.add(egui::Label::new(text).truncate());
                                }
                                Column::Size => right(ui, row.size.map(grouped).unwrap_or_default()),
                                Column::Packed => right(ui, row.packed.filter(|_| !row.is_up).map(grouped).unwrap_or_default()),
                                Column::Kind => {
                                    ui.add(egui::Label::new(&row.kind).truncate());
                                }
                                Column::Modified => {
                                    ui.add(egui::Label::new(time::short(row.modified)).truncate());
                                }
                                Column::Checksum => {
                                    let crc = row.crc32.map(|c| format!("{c:08X}")).unwrap_or_default();
                                    ui.add(egui::Label::new(RichText::new(crc).monospace()).truncate());
                                }
                            }
                        });
                    }
                    let response = table_row.response();
                    if response.drag_started_by(egui::PointerButton::Primary) && !row.is_up {
                        drag = true;
                        if !self.browser.selected.contains(&row.name) {
                            click = Some((i, false, false));
                        }
                    }
                    if response.double_clicked() {
                        open = Some(i);
                    } else if response.clicked() {
                        click = Some((i, modifiers.command, modifiers.shift));
                    } else if response.secondary_clicked() && !self.browser.selected.contains(&row.name) {
                        click = Some((i, false, false));
                    }
                    if !row.is_up {
                        response.context_menu(|ui| chosen = chosen.or(self.context_menu(ui)));
                    }
                });
                self.browser.rows = rows;
            });
        if let Some(column) = sort {
            self.browser.sort_by(column);
        }
        if let Some((i, control, shift)) = click {
            self.browser.click(i, control, shift);
            ctx.memory_mut(|m| if let Some(id) = m.focused() { m.surrender_focus(id) });
        }
        if drag && !computer {
            self.drag_out();
        }
        if open.is_some() {
            self.activate(&ctx, open);
        }
        chosen
    }

    fn context_menu(&self, ui: &mut Ui) -> Option<Command> {
        let mut chosen = None;
        let inside = self.browser.in_archive();
        let archive = inside || self.browser.chosen().iter().any(|r| !r.is_dir && looks_like_archive(Path::new(&r.name)));
        let mut item = |ui: &mut Ui, text: &str, command: Command| {
            if ui.add_enabled(self.enabled(command), egui::Button::new(text)).clicked() {
                chosen = Some(command);
                ui.close();
            }
        };
        ui.set_min_width(190.0);
        item(ui, "Open", Command::View);
        item(ui, "View file", Command::ViewInside);
        ui.separator();
        if !inside {
            item(ui, "Add to archive...", Command::Add);
        }
        if archive {
            item(ui, "Extract to...", Command::ExtractTo);
            item(ui, "Extract without asking", Command::ExtractNow);
            if !inside {
                item(ui, "Test", Command::Test);
                item(ui, "Convert...", Command::Convert);
                item(ui, "Repair", Command::Repair);
                item(ui, "Protect...", Command::Protect);
                item(ui, "Information", Command::Info);
            }
        }
        ui.separator();
        item(ui, "Rename...", Command::Rename);
        item(ui, "Delete", Command::Delete);
        item(ui, "Copy files", Command::CopyFiles);
        item(ui, "Copy full names", Command::CopyNames);
        chosen
    }

    fn tree(&mut self, ui: &mut Ui) {
        let mut go = None;
        egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
            for drive in shell::drives() {
                self.tree_node(ui, Path::new(&drive.path), &drive.name, &mut go);
            }
        });
        if let Some(path) = go {
            self.go(Place::Disk(path));
        }
    }

    fn tree_node(&mut self, ui: &mut Ui, path: &Path, name: &str, go: &mut Option<PathBuf>) {
        let id = ui.make_persistent_id(path);
        let current = self.browser.folder == path && !self.browser.in_archive();
        let state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, self.browser.folder.starts_with(path));
        state
            .show_header(ui, |ui| {
                if ui.selectable_label(current, name).clicked() {
                    *go = Some(path.to_path_buf());
                }
            })
            .body(|ui| {
                let hidden = self.settings.show_hidden;
                let children = self.tree.entry(path.to_path_buf()).or_insert_with(|| {
                    let mut b = Browser::new(path.to_path_buf());
                    b.refresh(hidden);
                    b.rows.iter().filter(|r| r.is_dir && !r.is_up).map(|r| r.path.clone().into()).collect()
                });
                for child in children.clone() {
                    let name = child.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    self.tree_node(ui, &child, &name, go);
                }
            });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let (selected, total) = self.browser.summary();
            if self.password.is_some() {
                ui.weak("Password set").on_hover_text("Default password, for archives opened and created");
            }
            let toast = self.toast.as_ref().filter(|(_, t)| t.elapsed() < Duration::from_secs(8)).map(|(t, _)| t.clone());
            match toast {
                Some(text) => {
                    ui.add(egui::Label::new(text).truncate());
                    ui.ctx().request_repaint_after(Duration::from_secs(1));
                }
                None => {
                    ui.label(selected);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(total);
                // Operations in the background.
                for task in self.tasks.iter_mut().filter(|t| t.background) {
                    let bar = egui::ProgressBar::new(task.control.fraction()).desired_width(140.0).desired_height(12.0);
                    let bar = ui.add(bar).on_hover_text(format!("{} {}. Click to show", task.title, task.subject));
                    if bar.interact(Sense::click()).clicked() {
                        task.background = false;
                    }
                }
            });
        });
    }

    fn keyboard(&mut self, ctx: &egui::Context) -> Option<Command> {
        if ctx.memory(|m| m.focused().is_some()) || egui::Popup::is_any_open(ctx) {
            return None;
        }
        for (command, modifiers, key) in SHORTCUTS {
            if ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(*modifiers, *key))) {
                return Some(*command);
            }
        }
        // Pasted files show up only as the keys.
        let paste = crate::transfer::paste_keys();
        if paste && !std::mem::replace(&mut self.paste_held, paste) {
            return Some(Command::Paste);
        }
        self.paste_held = paste;
        // Elsewhere egui turns Ctrl+V into a paste of text, or into nothing when only files are there.
        let ctrl_v = |i: &egui::InputState| {
            i.events.iter().any(|e| matches!(e, Event::Paste(_))) || i.modifiers.command && i.key_pressed(egui::Key::V)
        };
        if !cfg!(windows) && !ctx.egui_wants_keyboard_input() && ctx.input(ctrl_v) {
            return Some(Command::Paste);
        }
        // egui turns Ctrl+C into an event of its own.
        if ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Copy))) {
            return Some(Command::CopyFiles);
        }
        let (pressed, shift, text) = ctx.input(|i| {
            let key = |k| i.key_pressed(k);
            let keys = [Key::ArrowDown, Key::ArrowUp, Key::PageDown, Key::PageUp, Key::Home, Key::End, Key::Enter, Key::Escape];
            let pressed = keys.into_iter().find(|k| key(*k));
            let text: String = i.events.iter().filter_map(|e| if let Event::Text(t) = e { Some(t.as_str()) } else { None }).collect();
            (pressed, i.modifiers.shift, text)
        });
        match pressed {
            Some(Key::ArrowDown) => self.browser.move_cursor(1, shift),
            Some(Key::ArrowUp) => self.browser.move_cursor(-1, shift),
            Some(Key::PageDown) => self.browser.move_cursor(15, shift),
            Some(Key::PageUp) => self.browser.move_cursor(-15, shift),
            Some(Key::Home) => self.browser.move_cursor(isize::MIN / 2, shift),
            Some(Key::End) => self.browser.move_cursor(isize::MAX / 2, shift),
            Some(Key::Escape) => self.browser.selected.clear(),
            Some(Key::Enter) => self.activate(ctx, Some(self.browser.cursor)),
            _ if !text.trim().is_empty() => {
                if self.typed.1.elapsed() > Duration::from_millis(900) {
                    self.typed.0.clear();
                }
                self.typed = (std::mem::take(&mut self.typed.0) + &text, Instant::now());
                let typed = self.typed.0.clone();
                self.browser.jump(&typed);
            }
            _ => {}
        }
        None
    }

    fn dropped(&mut self, ctx: &egui::Context) {
        let files: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if files.is_empty() || !self.dialogs.is_empty() {
            return;
        }
        match &self.browser.archive {
            Some(a) if self.browser.in_archive() => {
                let path = a.path.clone();
                self.ask_add(files, Some(path));
            }
            _ if files.len() == 1 && files[0].is_dir() => self.go(Place::Disk(files[0].clone())),
            _ if files.len() == 1 && looks_like_archive(&files[0]) => self.open_archive(ctx, files[0].clone(), false),
            _ => self.ask_add(files, None),
        }
    }

    /// Shows the topmost dialog. In solo mode it takes the window; otherwise it lies over it.
    fn show_dialog(&mut self, ui: &mut Ui) {
        let Some(mut dialog) = self.dialogs.pop() else { return };
        let ctx = ui.ctx().clone();
        let [width, height] = dialog.size();
        let title = dialog.title();
                let step = if self.solo {
            self.solo_title(&ctx, &title);
            let settings = &mut self.settings;
            let inner = egui::CentralPanel::default().show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
                    let step = dialog.ui(ui, settings);
                    (step, ui.min_rect().height())
                })
            });
            let (step, height) = inner.inner.inner;
            self.solo_resize(&ctx, vec2(width + 24.0, height + 24.0));
            step
        } else {
            let settings = &mut self.settings;
            let depth = self.dialogs.len();
            let area = egui::Modal::default_area(egui::Id::unique(("dialog", depth)));
            egui::Modal::new(egui::Id::unique(("dialog", depth)))
                .area(area)
                .frame(egui::Frame::window(ui.style()))
                .show(&ctx, |ui| {
                    let room = ctx.content_rect().size();
                    ui.set_width(width.min(room.x - 40.0));
                    // Without this the content can't grow beyond its height in the last frame.
                    ui.set_max_height(room.y - 40.0);
                    ui.set_min_height(height.min(room.y - 60.0));
                    ui.label(RichText::new(&title).strong().size(15.0));
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .max_height(room.y - 90.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| dialog.ui(ui, settings))
                        .inner
                })
                .inner
        };
        match step {
            Step::Stay => self.dialogs.push(dialog),
            Step::Close => {}
            Step::Do(action) => {
                drop(dialog);
                action(self, &ctx);
                self.settings.save();
            }
        }
    }

    fn solo_title(&mut self, ctx: &egui::Context, title: &str) {
        if self.title != title {
            self.title = title.to_string();
            ctx.send_viewport_cmd(ViewportCommand::Title(title.to_string()));
        }
    }

    fn solo_resize(&mut self, ctx: &egui::Context, size: Vec2) {
        let size = (size * ctx.zoom_factor()).ceil();
        if (size - self.solo_size).length() > 4.0 {
            self.solo_size = size;
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
        }
    }

    /// Progress windows, and the questions of tasks.
    fn show_tasks(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let solo = self.solo;
        let asking = self.tasks.iter().position(|t| t.question.is_some());
        let index = asking.or_else(|| self.tasks.iter().position(Task::is_visible));
        let Some(index) = index else {
            if solo {
                // Something quick; keep the window from being empty and black.
                egui::CentralPanel::default().show(ui, |ui| ui.label("Working..."));
            }
            return;
        };
        let title;
        let mut answered = false;
        let width = if asking.is_some() { 440.0 } else { 460.0 };
        {
            let task = &mut self.tasks[index];
            let percent = (task.control.fraction() * 100.0) as u32;
            title = match &task.question {
                Some(Question::Password { .. }) => "Enter password".to_string(),
                Some(Question::Overwrite { .. }) => "Confirm file replace".to_string(),
                None if percent > 0 => format!("{percent}% {}", task.title),
                None => task.title.clone(),
            };
            let reply = self.replies.entry(index).or_default();
            let mut draw = |ui: &mut Ui| match &task.question {
                Some(question) => answered = reply.ui(ui, question),
                None => progress(ui, task, solo),
            };
            if solo {
                let height = egui::CentralPanel::default()
                    .show(ui, |ui| {
                        draw(ui);
                        ui.min_rect().height()
                    })
                    .inner;
                self.solo_resize(&ctx, vec2(width + 24.0, height + 20.0));
            } else {
                egui::Modal::new(egui::Id::unique("task")).frame(egui::Frame::window(ui.style())).show(&ctx, |ui| {
                    ui.set_width(width);
                    ui.label(RichText::new(&title).strong().size(15.0));
                    ui.separator();
                    draw(ui);
                });
            }
        }
        if solo {
            self.solo_title(&ctx, &title);
        }
        if answered {
            self.replies.remove(&index);
            self.tasks[index].question = None;
        }
    }
}

fn progress(ui: &mut Ui, task: &mut Task, solo: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let c = task.control.clone();
    ui.add(egui::Label::new(RichText::new(&task.subject).strong()).truncate());
    let current = c.current();
    ui.add(egui::Label::new(if current.is_empty() { " ".into() } else { current }).truncate());
    ui.add_space(4.0);
    ui.add(egui::ProgressBar::new(c.fraction()).show_percentage().desired_height(20.0).corner_radius(4.0));
    ui.add_space(6.0);
    let clock = |d: Duration| {
        let s = d.as_secs();
        if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{:02}:{:02}", s / 60, s % 60) }
    };
    let (speed, left) = task.estimate();
    let (done, total) = (c.done_bytes.load(Relaxed), c.total_bytes.load(Relaxed));
    let packed = c.packed_bytes.load(Relaxed);
    egui::Grid::new("progress").num_columns(4).spacing([18.0, 4.0]).show(ui, |ui| {
        let size = crate::browser::size_text;
        ui.weak("Elapsed time");
        ui.label(clock(task.elapsed()));
        ui.weak("Files");
        ui.label(format!("{} of {}", grouped(c.done_files.load(Relaxed)), grouped(c.total_files.load(Relaxed))));
        ui.end_row();
        ui.weak("Time left");
        ui.label(if c.is_paused() { "Paused".into() } else { left.map_or("--:--".into(), clock) });
        ui.weak("Processed");
        ui.label(format!("{} of {}", size(done), size(total)));
        ui.end_row();
        ui.weak("Speed");
        ui.label(if speed > 0.0 { format!("{}/s", size(speed as u64)) } else { "-".into() });
        if packed > 0 && done > 0 {
            ui.weak("Ratio");
            ui.label(format!("{}%", packed * 100 / done));
        }
        ui.end_row();
    });
    let problems = task.log.lock().unwrap();
    if let Some(last) = problems.last() {
        ui.add(egui::Label::new(RichText::new(format!("{} messages. Last: {last}", problems.len())).color(dialogs::WARNING)).truncate());
    }
    drop(problems);
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        let button = |text: &str| egui::Button::new(text).min_size(vec2(96.0, 28.0));
        if solo {
            if ui.add(button("Minimize")).clicked() {
                ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
            }
        } else if ui.add(button("Background")).on_hover_text("Go on working while this runs").clicked() {
            task.background = true;
        }
        if ui.add(button(if c.is_paused() { "Continue" } else { "Pause" })).clicked() {
            task.toggle_pause();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let text = if c.is_cancelled() { "Stopping..." } else { "Cancel" };
            if ui.add_enabled(!c.is_cancelled(), button(text)).clicked() {
                c.cancel();
            }
        });
    });
}

fn tool_button(ui: &mut Ui, icon: ImageSource, label: &str, enabled: bool, text: bool) -> egui::Response {
    let size = if text { vec2(66.0, 60.0) } else { vec2(44.0, 44.0) };
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if enabled && response.hovered() {
        let visuals = &ui.visuals().widgets;
        let fill = if response.is_pointer_button_down_on() { visuals.active.weak_bg_fill } else { visuals.hovered.weak_bg_fill };
        ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
    }
    let side = 34.0;
    let top = if text { rect.top() + 4.0 } else { rect.center().y - side / 2.0 };
    let place = egui::Rect::from_min_size(pos2(rect.center().x - side / 2.0, top), Vec2::splat(side));
    let tint = if enabled { Color32::WHITE } else { Color32::from_white_alpha(70) };
    Image::new(icon).fit_to_exact_size(Vec2::splat(side)).tint(tint).paint_at(ui, place);
    if text {
        let color = if enabled { ui.visuals().text_color() } else { ui.visuals().weak_text_color().gamma_multiply(0.6) };
        let font = egui::FontId::proportional(12.0);
        ui.painter().text(pos2(rect.center().x, rect.bottom() - 5.0), egui::Align2::CENTER_BOTTOM, label, font, color);
    }
    if text { response } else { response.on_hover_text(label) }
}

/// A name that isn't UTF-8 can only be shown changed, so two such names could look alike, or like a real
/// name that holds the replacement mark. Paths like that are refused before anything is read or written.
pub fn unreadable<'a>(paths: impl IntoIterator<Item = &'a PathBuf>) -> Option<String> {
    let path = paths.into_iter().find(|p| p.to_str().is_none())?;
    // Shown with the odd bytes written out, as `\xFF`, so it can't be taken for a real name with the replacement mark.
    Some(format!("{path:?}: the name isn't valid UTF-8, so RustRAR can't work with it"))
}

/// Segoe UI, where there is one, so the window looks at home. Elsewhere egui's own font stays, and a font of
/// the desktop fills in the arrows and marks that it lacks.
fn fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let segoe = std::env::var_os("WINDIR").and_then(|w| std::fs::read(Path::new(&w).join("Fonts").join("segoeui.ttf")).ok());
    if let Some(data) = segoe {
        fonts.font_data.insert("segoe".into(), egui::FontData::from_owned(data).into());
        fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "segoe".into());
    } else if let Some(data) = marks() {
        fonts.font_data.insert("marks".into(), data.into());
        fonts.families.entry(egui::FontFamily::Proportional).or_default().push("marks".into());
    } else {
        return;
    }
    ctx.set_fonts(fonts);
}

/// A font with ◄ ► ▲ ▼ › • ×, chosen by fontconfig.
#[cfg(all(unix, not(target_os = "macos")))]
fn marks() -> Option<egui::FontData> {
    let out = std::process::Command::new("fc-match")
        .args(["--format=%{file}\n%{index}", "sans-serif:charset=d7 2022 203a 25b2 25ba 25bc 25c4"])
        .output()
        .ok()?;
    let out = String::from_utf8(out.stdout).ok()?;
    let (file, index) = out.split_once('\n')?;
    let kind = Path::new(file).extension()?.to_str()?.to_ascii_lowercase();
    if !["ttf", "otf", "ttc"].contains(&kind.as_str()) {
        return None;
    }
    Some(egui::FontData::from_blob(std::sync::Arc::new(std::fs::read(file).ok()?), index.trim().parse().ok()?))
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn marks() -> Option<egui::FontData> {
    None
}

/// Files unpacked for viewing by windows that crashed.
fn clean_old_temp() {
    let old = Duration::from_secs(2 * 24 * 3600);
    let Ok(folder) = rustrar_core::platform::private_temp() else { return };
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let age = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if entry.file_name().to_string_lossy().starts_with("view-") && age.is_some_and(|a| a > old) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_tasks(&ctx);
        // Never close under running work: it closes by itself once the work has stopped.
        if ctx.input(|i| i.viewport().close_requested()) && self.is_busy() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
        if ctx.input(|i| i.viewport().close_requested()) && self.is_busy() && !self.closing {
            self.dialogs.push(Box::new(Confirm {
                title: "Close RustRAR".into(),
                text: "An operation is still running. Stop it and close?".into(),
                ok: "Stop".into(),
                action: Some(Box::new(|app, ctx| {
                    app.tasks.iter().for_each(|t| t.control.cancel());
                    app.closing = true;
                    ctx.request_repaint();
                })),
            }));
        }
        // Wait for tasks to clean up after themselves before closing.
        if self.closing && !self.is_busy() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if self.solo {
            if !self.dialogs.is_empty() {
                self.show_dialog(ui);
            } else if self.is_busy() {
                self.show_tasks(ui);
            } else {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            return;
        }

        let focused = ctx.input(|i| i.focused);
        if focused && !self.was_focused && !self.is_busy() {
            self.check_watched();
            if !self.browser.in_archive() {
                self.refresh();
            }
        }
        self.was_focused = focused;

        let mut command = None;
        if self.dialogs.is_empty() && !self.tasks.iter().any(|t| t.is_visible() || t.question.is_some()) {
            command = self.keyboard(&ctx);
            self.dropped(&ctx);
        }
        let name = match (&self.browser.place, &self.browser.archive) {
            (Place::Archive(_), Some(a)) => a.path.file_name().map(|n| n.to_string_lossy().into_owned()),
            _ => self.browser.folder.file_name().map(|n| n.to_string_lossy().into_owned()),
        };
        self.solo_title(&ctx, &name.map_or("RustRAR".into(), |n| format!("{n} - RustRAR")));

        Panel::top("menu").show_separator_line(false).show(ui, |ui| command = command.or(self.menu(ui)));
        Panel::top("tools").show(ui, |ui| {
            command = command.or(self.toolbar(ui));
            ui.add_space(2.0);
        });
        Panel::top("address").show_separator_line(false).show(ui, |ui| {
            ui.add_space(4.0);
            command = command.or(self.address_bar(ui));
            ui.add_space(4.0);
        });
        Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        if self.settings.show_tree {
            Panel::left("tree").resizable(true).default_size(220.0).show(ui, |ui| self.tree(ui));
        }
        let comment = self.browser.archive.as_ref().filter(|_| self.browser.in_archive() && self.settings.show_comment);
        if let Some(text) = comment.and_then(|a| a.info.comment.clone()) {
            Panel::right("comment").resizable(true).default_size(240.0).show(ui, |ui| {
                ui.label(RichText::new("Comment").strong());
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    ui.add(egui::Label::new(text).selectable(true).wrap());
                });
            });
        }
        let fill = ui.visuals().extreme_bg_color;
        egui::CentralPanel::default().frame(egui::Frame::new().fill(fill)).show(ui, |ui| {
            if let Some(e) = &self.browser.error {
                ui.add_space(20.0);
                ui.vertical_centered(|ui| ui.colored_label(dialogs::WARNING, e));
            }
            command = command.or(self.table(ui));
        });
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop"));
            let area = ctx.content_rect();
            let painter = ctx.layer_painter(layer);
            painter.rect_filled(area, 0, Color32::from_black_alpha(120));
            let text = if self.browser.in_archive() { "Drop to add to this archive" } else { "Drop to open or compress" };
            painter.text(area.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(24.0), Color32::WHITE);
        }
        self.show_tasks(ui);
        self.show_dialog(ui);
        if let Some(command) = command {
            self.run(&ctx, command);
        }
        if let Some(rect) = ctx.input(|i| i.viewport().inner_rect) {
            if !ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
                self.settings.window = Some([rect.width(), rect.height()]);
            }
        }
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        if !self.solo {
            self.settings.last_folder = Some(self.browser.folder.clone());
            self.settings.save_session();
        }
        if let Some(temp) = &self.temp {
            // Files still open in other programs stay, and are removed another day.
            let _ = std::fs::remove_dir_all(temp);
        }
    }
}
