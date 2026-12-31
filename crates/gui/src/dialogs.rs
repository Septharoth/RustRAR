//! The dialogs. Each fills a modal window, or the whole window when RustRAR was started from
//! Explorer for one job.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{self, Align, Color32, ComboBox, Key, Layout, RichText, ScrollArea, TextEdit, Ui};
use rustrar_core::format::Target;
use rustrar_core::ops::add::{AddMode, AddOptions, ArchiveTime, DeleteAfter};
use rustrar_core::ops::benchmark::Benchmark;
use rustrar_core::ops::extract::{ExtractOptions, Overwrite, Paths, Update};
use rustrar_core::ops::find::Query;
use rustrar_core::ops::scan::{Recurse, ScanOptions, StorePaths};
use rustrar_core::ops::Selection;
use rustrar_core::sfx::{SfxConfig, SfxOverwrite};
use rustrar_core::write::{Method, Sfx, WriteOptions};
use rustrar_core::{ArchiveInfo, Entry, names, par2, time};

use crate::app::App;
use crate::browser::{grouped, size_text};
use crate::settings::{Favorite, Profile, SavedPassword, Settings, Subfolder, Theme};
use crate::shell;
use crate::task::Found;

/// Only Windows marks downloaded files, so elsewhere there is nothing to keep.
const WEB_MARK_WINDOWS_ONLY: &str = "Only Windows marks files downloaded from the internet";

pub type Action = Box<dyn FnOnce(&mut App, &egui::Context)>;

pub enum Step {
    Stay,
    Close,
    /// Close, then do this.
    Do(Action),
}

pub trait Dialog {
    fn title(&self) -> String;
    fn size(&self) -> [f32; 2] {
        [460.0, 0.0]
    }
    fn ui(&mut self, ui: &mut Ui, settings: &mut Settings) -> Step;
}

fn act(f: impl FnOnce(&mut App, &egui::Context) + 'static) -> Step {
    Step::Do(Box::new(f))
}

/// OK and Cancel, right-aligned. Enter and Escape work too.
fn buttons(ui: &mut Ui, ok: &str, enabled: bool) -> Option<bool> {
    let mut answer = None;
    // Keys are for an open menu then.
    let menu = egui::Popup::is_any_open(ui.ctx());
    ui.add_space(8.0);
    ui.separator();
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
        if ui.add(egui::Button::new("Cancel").min_size([84.0, 26.0].into())).clicked() {
            answer = Some(false);
        }
        let button = egui::Button::new(RichText::new(ok).strong()).min_size([84.0, 26.0].into());
        if ui.add_enabled(enabled, button).clicked() {
            answer = Some(true);
        }
    });
    ui.input(|i| {
        if menu {
        } else if i.key_pressed(Key::Escape) {
            answer = Some(false);
        } else if enabled && i.key_pressed(Key::Enter) && !i.modifiers.any() {
            answer = answer.or(Some(true));
        }
    });
    answer
}

fn close_button(ui: &mut Ui) -> Step {
    ui.add_space(8.0);
    ui.separator();
    let clicked = ui
        .with_layout(Layout::right_to_left(Align::Min), |ui| {
            ui.add(egui::Button::new("Close").min_size([84.0, 26.0].into())).clicked()
        })
        .inner;
    if clicked || ui.input(|i| i.key_pressed(Key::Escape) || i.key_pressed(Key::Enter)) { Step::Close } else { Step::Stay }
}

fn tabs<T: PartialEq + Copy>(ui: &mut Ui, current: &mut T, all: &[(T, &str)]) {
    ui.horizontal(|ui| {
        for (value, label) in all {
            ui.selectable_value(current, *value, *label);
        }
    });
    ui.separator();
}

fn group(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    ui.add_space(4.0);
    ui.label(RichText::new(title).size(12.0).weak());
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
}

fn combo<T: PartialEq + Copy>(ui: &mut Ui, label: &str, value: &mut T, choices: &[(T, String)]) {
    let text = choices.iter().find(|(v, _)| v == value).map_or("", |(_, t)| t);
    let label = ui.label(label);
    let id = label.id;
    let combo = ComboBox::from_id_salt(id).width(150.0).selected_text(text).show_ui(ui, |ui| {
        for (v, t) in choices {
            ui.selectable_value(value, *v, t);
        }
    });
    combo.response.labelled_by(id);
}

fn password_fields(ui: &mut Ui, password: &mut String, again: Option<&mut String>, show: &mut bool, focus: bool) {
    let field = ui.add(TextEdit::singleline(password).password(!*show).hint_text("Password").desired_width(f32::INFINITY)).accessible_name("Password");
    if focus {
        field.request_focus();
    }
    if let Some(again) = again.filter(|_| !*show) {
        ui.add(TextEdit::singleline(again).password(true).hint_text("Password again").desired_width(f32::INFINITY)).accessible_name("Password again");
    }
    ui.checkbox(show, "Show password");
}

fn words(text: &str) -> Vec<String> {
    text.split([' ', ';', '\n']).map(str::trim).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

// ---------------------------------------------------------------- add

#[derive(Clone, Copy, PartialEq)]
enum AddTab {
    General,
    Files,
    Protect,
    Sfx,
    Comment,
}

pub struct Add {
    tab: AddTab,
    /// What to add, as absolute paths.
    pub files: Vec<PathBuf>,
    archive: String,
    p: Profile,
    volume: String,
    date_name: bool,
    /// Folder inside the archive, when adding from its window.
    prefix: String,
    full_paths: bool,
    password: String,
    again: String,
    show: bool,
    sfx: bool,
    config: SfxConfig,
    comment: String,
    newer_than: String,
    focus: bool,
    error: Option<String>,
}

impl Add {
    pub fn new(files: Vec<PathBuf>, archive: PathBuf, profile: Profile, prefix: String) -> Self {
        let volume = profile.volume.map(volume_text).unwrap_or_default();
        Add {
            tab: AddTab::General,
            files,
            archive: archive.display().to_string(),
            p: profile,
            volume,
            date_name: false,
            prefix,
            full_paths: false,
            password: String::new(),
            again: String::new(),
            show: false,
            sfx: false,
            config: SfxConfig::default(),
            comment: String::new(),
            newer_than: String::new(),
            focus: true,
            error: None,
        }
    }

    pub fn set_prefix(&mut self, prefix: &str) {
        self.prefix = prefix.into();
    }

    /// Replaces the extension when another format is chosen.
    fn set_target(&mut self, target: Target) {
        let old = format!(".{}", self.p.target.extension());
        let stem = self.archive.strip_suffix(&old).unwrap_or(&self.archive).to_string();
        self.archive = format!("{stem}.{}", target.extension());
        self.p.target = target;
        if !Method::choices(target).contains(&self.p.method) {
            self.p.method = Method::Auto;
        }
    }

    pub fn build(&self) -> Result<(PathBuf, AddOptions, ScanOptions), String> {
        let p = &self.p;
        let mut path = PathBuf::from(self.archive.trim());
        if path.file_name().is_none() {
            return Err("Give the archive a name".into());
        }
        if !path.exists() {
            match Target::from_path(&path) {
                Some(t) if t != p.target && !self.sfx => {
                    return Err(format!("The name ends in .{}, but the format is {}", t.extension(), p.target.label()));
                }
                None if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("rar")) => {
                    return Err("RustRAR doesn't create RAR archives. Choose 7Z or ZIP".into());
                }
                None => path = format!("{}.{}", path.display(), p.target.extension()).into(),
                _ => {}
            }
        }
        if self.date_name {
            path = names::date_name(&path, "YYYYMMDDHHMMSS", std::time::SystemTime::now(), &|p| p.exists());
        }
        if !self.show && self.password != self.again {
            return Err("The passwords don't match".into());
        }
        let volume = match self.volume.trim() {
            "" => None,
            text => Some(parse_volume(text).ok_or("The volume size should be a number, such as 100 MB")?),
        };
        let sfx = if self.sfx {
            path.set_extension(std::env::consts::EXE_EXTENSION);
            Some(Sfx { module: rustrar_core::sfx::module(None, false).map_err(|e| e.to_string())?, config: self.config.clone() })
        } else {
            None
        };
        let after = match self.newer_than.trim() {
            "" => None,
            text => Some(time::parse_date(text).ok_or("The date should look like 2026-12-31")?),
        };
        let write = WriteOptions {
            target: p.target,
            level: p.level,
            method: p.method,
            dictionary: p.dictionary,
            solid: p.solid,
            password: Some(self.password.clone()).filter(|x| !x.is_empty()),
            encrypt_names: p.encrypt_names && !self.password.is_empty() && p.target.supports_header_encryption(),
            volume,
            comment: Some(self.comment.clone()).filter(|c| !c.is_empty() && p.target.supports_comment()),
            store: words(&p.store),
            sfx,
            ..Default::default()
        };
        write.validate().map_err(|e| e.to_string())?;
        let options = AddOptions {
            write,
            mode: p.mode,
            synchronize: p.synchronize,
            delete_after: p.delete_after,
            keep_folders: false,
            test_after: p.test_after,
            recovery: p.recovery,
            time: ArchiveTime::Current,
            clear_archive_attribute: false,
        };
        let scan = ScanOptions {
            recurse: Recurse::Default,
            paths: if self.full_paths { StorePaths::Full } else { StorePaths::WithoutBase },
            prefix: self.prefix.clone(),
            selection: Selection { exclude: words(&p.exclude), after, ..Default::default() },
            links: p.links,
            skip: vec![path.clone(), par2::path_for(&path)],
            ..Default::default()
        };
        Ok((path, options, scan))
    }

    fn general(&mut self, ui: &mut Ui, settings: &mut Settings) {
        ui.label("Archive name");
        ui.horizontal(|ui| {
            let width = ui.available_width() - 90.0;
            let field = ui.add(TextEdit::singleline(&mut self.archive).desired_width(width)).accessible_name("Archive name");
            if std::mem::take(&mut self.focus) {
                field.request_focus();
            }
            if ui.button("Browse...").clicked() {
                let path = PathBuf::from(&self.archive);
                let mut dialog = rfd::FileDialog::new().set_file_name(path.file_name().unwrap_or_default().to_string_lossy());
                if let Some(folder) = path.parent() {
                    dialog = dialog.set_directory(folder);
                }
                if let Some(chosen) = dialog.save_file() {
                    match crate::app::unreadable([&chosen]) {
                        Some(e) => self.error = Some(e),
                        None => self.archive = chosen.display().to_string(),
                    }
                }
            }
        });
        ui.horizontal(|ui| {
            ui.menu_button("Profiles", |ui| {
                for profile in settings.profiles.clone() {
                    if ui.button(&profile.name).clicked() {
                        self.set_target(profile.target);
                        self.volume = profile.volume.map(volume_text).unwrap_or_default();
                        self.p = profile;
                    }
                }
                ui.separator();
                if ui.button("Save these choices as the default").clicked() {
                    let mut p = self.p.clone();
                    p.volume = parse_volume(&self.volume);
                    p.name = settings.profiles[0].name.clone();
                    settings.profiles[0] = p;
                }
                if ui.button("Save as a new profile").clicked() {
                    let mut p = self.p.clone();
                    p.volume = parse_volume(&self.volume);
                    p.name = format!("{} {}", p.target.label(), settings.profiles.len());
                    settings.profiles.push(p);
                }
            });
            ui.checkbox(&mut self.date_name, "Add date and time to the name");
        });

        group(ui, "Archive format", |ui| {
            ui.horizontal_wrapped(|ui| {
                for t in Target::MULTI {
                    if ui.radio(self.p.target == t, t.label()).clicked() {
                        self.set_target(t);
                    }
                }
            });
        });
        ui.add_space(6.0);
        ui.columns(2, |c| {
            egui::Grid::new("compression").num_columns(2).spacing([8.0, 6.0]).show(&mut c[0], |ui| {
                let levels = ["Store", "Fastest", "Fast", "Normal", "Good", "Best"];
                let levels: Vec<_> = (0..6u8).map(|l| (l, levels[l as usize].to_string())).collect();
                combo(ui, "Compression", &mut self.p.level, &levels);
                ui.end_row();
                let choices: Vec<_> =
                    Method::choices(self.p.target).iter().map(|m| (*m, m.label().to_string())).collect();
                combo(ui, "Method", &mut self.p.method, &choices);
                ui.end_row();
                let mut sizes = vec![(None, "Automatic".to_string())];
                sizes.extend((20..=30).map(|n| (Some(1u64 << n), size_text(1 << n).replace(".00", ""))));
                let lzma = matches!(self.p.target, Target::SevenZip | Target::TarXz);
                if !lzma {
                    sizes.truncate(1);
                    self.p.dictionary = None;
                }
                combo(ui, "Dictionary", &mut self.p.dictionary, &sizes);
                ui.end_row();
                ui.label("Split to volumes");
                ui.horizontal(|ui| {
                    ui.add(TextEdit::singleline(&mut self.volume).hint_text("size, e.g. 100 MB").desired_width(112.0)).accessible_name("Volume size");
                    ui.menu_button("▼", |ui| {
                        for text in ["10 MB", "25 MB", "100 MB", "700 MB", "4095 MB", "4481 MB"] {
                            if ui.button(text).clicked() {
                                self.volume = text.into();
                            }
                        }
                    });
                });
                ui.end_row();
                let mode = match (self.p.mode, self.p.synchronize) {
                    (_, true) => 3,
                    (AddMode::Replace, _) => 0,
                    (AddMode::Update, _) => 1,
                    (AddMode::Freshen, _) => 2,
                };
                let mut chosen = mode;
                let modes = ["Add and replace files", "Add and update files", "Freshen existing files", "Synchronize contents"];
                let modes: Vec<_> = modes.iter().enumerate().map(|(i, t)| (i, t.to_string())).collect();
                combo(ui, "Update mode", &mut chosen, &modes);
                self.p.synchronize = chosen == 3;
                self.p.mode = [AddMode::Replace, AddMode::Update, AddMode::Freshen, AddMode::Update][chosen];
                ui.end_row();
            });
            let ui = &mut c[1];
            ui.label("Options");
            let mut delete = self.p.delete_after != DeleteAfter::No;
            ui.checkbox(&mut delete, "Delete files after archiving");
            if delete {
                ui.indent("delete", |ui| {
                    if self.p.delete_after == DeleteAfter::No {
                        self.p.delete_after = DeleteAfter::RecycleBin;
                    }
                    ui.radio_value(&mut self.p.delete_after, DeleteAfter::RecycleBin, "To the recycle bin");
                    ui.radio_value(&mut self.p.delete_after, DeleteAfter::Delete, "Permanently");
                    ui.radio_value(&mut self.p.delete_after, DeleteAfter::Wipe, "Wipe their contents");
                });
            } else {
                self.p.delete_after = DeleteAfter::No;
            }
            let can_sfx = cfg!(windows) && matches!(self.p.target, Target::SevenZip | Target::Zip);
            self.sfx &= can_sfx;
            let sfx = ui.add_enabled(can_sfx, egui::Checkbox::new(&mut self.sfx, "Create self-extracting archive"));
            if !cfg!(windows) {
                sfx.on_disabled_hover_text(rustrar_core::sfx::WINDOWS_ONLY);
            }
            ui.add_enabled(self.p.target.supports_solid(), egui::Checkbox::new(&mut self.p.solid, "Create solid archive"));
            let mut recovery = self.p.recovery.is_some();
            ui.checkbox(&mut recovery, "Add recovery data");
            self.p.recovery = recovery.then(|| self.p.recovery.unwrap_or(5));
            if let Some(percent) = &mut self.p.recovery {
                ui.add(egui::Slider::new(percent, 1..=100).suffix("%"));
            }
            ui.checkbox(&mut self.p.test_after, "Test archived files");
        });
    }

    fn files_tab(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(format!("Files to add ({})", self.files.len()));
            let mut picked = Vec::new();
            if ui.button("Add files...").clicked() {
                picked = rfd::FileDialog::new().pick_files().unwrap_or_default();
            }
            if ui.button("Add folders...").clicked() {
                picked = rfd::FileDialog::new().pick_folders().unwrap_or_default();
            }
            match crate::app::unreadable(&picked) {
                Some(e) => self.error = Some(e),
                None => self.files.extend(picked),
            }
        });
        let mut remove = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ScrollArea::vertical().max_height(120.0).auto_shrink([false, true]).show(ui, |ui| {
                for (i, f) in self.files.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui.small_button("×").clicked() {
                            remove = Some(i);
                        }
                        ui.label(f.display().to_string());
                    });
                }
            });
        });
        if let Some(i) = remove {
            self.files.remove(i);
        }
        ui.label("Files to exclude");
        ui.add(TextEdit::singleline(&mut self.p.exclude).hint_text("*.tmp *\\node_modules\\").desired_width(f32::INFINITY)).accessible_name("Files to exclude");
        ui.label("Files to store without compression");
        ui.add(TextEdit::singleline(&mut self.p.store).desired_width(f32::INFINITY)).accessible_name("Files to store without compression");
        ui.label("Only files modified after");
        ui.add(TextEdit::singleline(&mut self.newer_than).hint_text("2026-12-31").desired_width(120.0)).accessible_name("Only files modified after");
        ui.label("Folder inside the archive");
        ui.add(TextEdit::singleline(&mut self.prefix).desired_width(f32::INFINITY)).accessible_name("Folder inside the archive");
        ui.checkbox(&mut self.full_paths, "Store full paths");
        ui.checkbox(&mut self.p.links, "Store symbolic links as links");
    }

    fn protect(&mut self, ui: &mut Ui) {
        if !self.p.target.supports_encryption() {
            ui.label(format!("{} archives can't be encrypted. Choose 7Z or ZIP.", self.p.target.label()));
            self.password.clear();
            self.again.clear();
            return;
        }
        password_fields(ui, &mut self.password, Some(&mut self.again), &mut self.show, false);
        let names = self.p.target.supports_header_encryption();
        ui.add_enabled(names, egui::Checkbox::new(&mut self.p.encrypt_names, "Encrypt file names"));
        ui.add_space(4.0);
        ui.label(RichText::new("Encryption is AES-256. A forgotten password can't be recovered.").weak());
    }

    fn comment_tab(&mut self, ui: &mut Ui) {
        if !self.p.target.supports_comment() {
            ui.label(format!("{} archives can't hold a comment. ZIP archives can.", self.p.target.label()));
            return;
        }
        ui.horizontal(|ui| {
            ui.label("Archive comment");
            if ui.button("Load from file...").clicked() {
                if let Some(data) = rfd::FileDialog::new().pick_file().and_then(|p| std::fs::read(p).ok()) {
                    self.comment = names::decode(&data);
                }
            }
        });
        ui.add(TextEdit::multiline(&mut self.comment).desired_rows(12).desired_width(f32::INFINITY)).accessible_name("Archive comment");
    }
}

fn volume_text(bytes: u64) -> String {
    if bytes % (1 << 20) == 0 { format!("{} MB", bytes >> 20) } else { format!("{bytes} bytes") }
}

fn parse_volume(text: &str) -> Option<u64> {
    let text = text.trim().to_ascii_lowercase();
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c.is_whitespace());
    let unit = match text[digits.len()..].trim() {
        "" | "m" | "mb" => 1u64 << 20,
        "b" | "bytes" => 1,
        "k" | "kb" => 1 << 10,
        "g" | "gb" => 1 << 30,
        _ => return None,
    };
    let bytes = digits.trim().replace(',', ".").parse::<f64>().ok()? * unit as f64;
    (bytes >= 1024.0 && bytes < 1e18).then_some(bytes as u64)
}

impl Dialog for Add {
    fn title(&self) -> String {
        "Archive name and parameters".into()
    }
    fn size(&self) -> [f32; 2] {
        [600.0, 470.0]
    }
    fn ui(&mut self, ui: &mut Ui, settings: &mut Settings) -> Step {
        let mut all = vec![
            (AddTab::General, "General"),
            (AddTab::Files, "Files"),
            (AddTab::Protect, "Password"),
            (AddTab::Comment, "Comment"),
        ];
        if self.sfx {
            all.insert(3, (AddTab::Sfx, "Self-extraction"));
        }
        tabs(ui, &mut self.tab, &all);
        match self.tab {
            AddTab::General => self.general(ui, settings),
            AddTab::Files => self.files_tab(ui),
            AddTab::Protect => self.protect(ui),
            AddTab::Sfx => sfx_fields(ui, &mut self.config),
            AddTab::Comment => self.comment_tab(ui),
        }
        if let Some(e) = &self.error {
            ui.add_space(4.0);
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        match buttons(ui, "OK", !self.files.is_empty()) {
            // Enter in the comment is a new line.
            Some(true) if self.tab == AddTab::Comment && ui.input(|i| i.key_pressed(Key::Enter)) => Step::Stay,
            Some(true) => match self.build() {
                Ok((path, options, scan)) => {
                    let files = self.files.clone();
                    act(move |app, ctx| app.start_add(ctx, path, files, options, scan))
                }
                Err(e) => {
                    self.error = Some(e);
                    Step::Stay
                }
            },
            Some(false) => Step::Close,
            None => Step::Stay,
        }
    }
}

fn sfx_fields(ui: &mut Ui, c: &mut SfxConfig) {
    egui::Grid::new("sfx").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
        let mut line = |label: &str, value: &mut String, hint: &str| {
            ui.label(label);
            ui.add(TextEdit::singleline(value).hint_text(hint).desired_width(380.0)).accessible_name(label);
            ui.end_row();
        };
        line("Window title", &mut c.title, "");
        line("Extract to", &mut c.path, "%ProgramFiles%\\My Program");
        line("Run afterwards", &mut c.run_after, "setup.exe");
    });
    ui.checkbox(&mut c.temporary, "Unpack to a temporary folder, and delete it afterwards");
    ui.checkbox(&mut c.silent, "Start without asking");
    ui.horizontal(|ui| {
        ui.label("Existing files:");
        ui.radio_value(&mut c.overwrite, SfxOverwrite::Ask, "Ask");
        ui.radio_value(&mut c.overwrite, SfxOverwrite::Overwrite, "Overwrite");
        ui.radio_value(&mut c.overwrite, SfxOverwrite::Skip, "Skip");
    });
    ui.columns(2, |c2| {
        c2[0].label("Text to show");
        c2[0].add(TextEdit::multiline(&mut c.text).desired_rows(6).desired_width(f32::INFINITY)).accessible_name("Text to show");
        c2[1].label("License to accept");
        c2[1].add(TextEdit::multiline(&mut c.license).desired_rows(6).desired_width(f32::INFINITY)).accessible_name("License to accept");
    });
}

pub struct ToSfx(pub SfxConfig);
impl Dialog for ToSfx {
    fn title(&self) -> String {
        "Convert to a self-extracting archive".into()
    }
    fn size(&self) -> [f32; 2] {
        [560.0, 0.0]
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        sfx_fields(ui, &mut self.0);
        match buttons(ui, "Convert", true) {
            Some(true) if !ui.input(|i| i.key_pressed(Key::Enter)) => {
                let config = self.0.clone();
                act(move |app, ctx| app.start_sfx(ctx, config))
            }
            Some(false) => Step::Close,
            _ => Step::Stay,
        }
    }
}

// ---------------------------------------------------------------- extract

pub struct Extract {
    /// Empty for the archive that is open in the main window.
    pub archives: Vec<PathBuf>,
    advanced: bool,
    dest: String,
    /// Names below this folder, or without folders at all.
    paths: usize,
    options: ExtractOptions,
    subfolder: Subfolder,
    show_in_explorer: bool,
    focus: bool,
}

impl Extract {
    pub fn new(archives: Vec<PathBuf>, dest: PathBuf, settings: &Settings) -> Self {
        Extract {
            archives,
            advanced: false,
            dest: dest.display().to_string(),
            paths: 0,
            options: ExtractOptions {
                overwrite: settings.overwrite,
                update: settings.update,
                keep_broken: settings.keep_broken,
                web_mark: settings.web_mark,
                threads: settings.threads,
                ..Default::default()
            },
            subfolder: Subfolder::Never,
            show_in_explorer: settings.show_in_explorer,
            focus: true,
        }
    }

    pub fn set_subfolder(&mut self, subfolder: Subfolder) {
        self.subfolder = subfolder;
    }
}

impl Dialog for Extract {
    fn title(&self) -> String {
        "Extraction path and options".into()
    }
    fn size(&self) -> [f32; 2] {
        [560.0, 0.0]
    }
    fn ui(&mut self, ui: &mut Ui, settings: &mut Settings) -> Step {
        ui.label("Destination path (it is created if it doesn't exist)");
        ui.horizontal(|ui| {
            let width = ui.available_width() - 128.0;
            let field = ui.add(TextEdit::singleline(&mut self.dest).desired_width(width)).accessible_name("Destination path");
            if std::mem::take(&mut self.focus) {
                field.request_focus();
            }
            ui.menu_button("▼", |ui| {
                for d in &settings.destinations {
                    if ui.button(d).clicked() {
                        self.dest.clone_from(d);
                    }
                }
                if settings.destinations.is_empty() {
                    ui.label("Nothing here yet");
                }
            });
            if ui.button("Browse...").clicked() {
                let mut start = PathBuf::from(&self.dest);
                while !start.is_dir() && start.pop() {}
                if let Some(d) = rfd::FileDialog::new().set_directory(start).pick_folder() {
                    match crate::app::unreadable([&d]) {
                        Some(e) => shell::message("Extract", &e),
                        None => self.dest = d.display().to_string(),
                    }
                }
            }
        });
        tabs(ui, &mut self.advanced, &[(false, "General"), (true, "Advanced")]);
        let o = &mut self.options;
        ui.columns(2, |c| {
            if self.advanced {
                group(&mut c[0], "File paths", |ui| {
                    ui.radio_value(&mut self.paths, 0, "Extract relative paths");
                    ui.radio_value(&mut self.paths, 1, "Extract full paths");
                    ui.radio_value(&mut self.paths, 2, "Do not extract paths");
                });
                group(&mut c[0], "File time", |ui| {
                    ui.checkbox(&mut o.restore_times, "Set modification time");
                    ui.checkbox(&mut o.restore_created, "Set creation time");
                });
                group(&mut c[1], "Attributes and links", |ui| {
                    ui.checkbox(&mut o.restore_attributes, "Set attributes");
                    ui.checkbox(&mut o.clear_archive, "Clear attribute \"Archive\"");
                    ui.checkbox(&mut o.links, "Extract symbolic links");
                    ui.checkbox(&mut o.unsafe_links, "Allow links that point elsewhere")
                        .on_hover_text("Such links may lead anywhere, and other programs will follow them. RustRAR itself never writes through them");
                    ui.add_enabled(cfg!(windows), egui::Checkbox::new(&mut o.web_mark, "Keep the \"from the internet\" mark"))
                        .on_disabled_hover_text(WEB_MARK_WINDOWS_ONLY);
                });
                return;
            }
            group(&mut c[0], "Update mode", |ui| {
                ui.radio_value(&mut o.update, Update::All, "Extract and replace files");
                ui.radio_value(&mut o.update, Update::Newer, "Extract and update files");
                ui.radio_value(&mut o.update, Update::Freshen, "Freshen existing files only");
            });
            group(&mut c[0], "Overwrite mode", |ui| {
                ui.radio_value(&mut o.overwrite, Overwrite::Ask, "Ask before overwrite");
                ui.radio_value(&mut o.overwrite, Overwrite::Always, "Overwrite without prompt");
                ui.radio_value(&mut o.overwrite, Overwrite::Never, "Skip existing files");
                ui.radio_value(&mut o.overwrite, Overwrite::Rename, "Rename automatically");
            });
            group(&mut c[1], "Miscellaneous", |ui| {
                ui.checkbox(&mut o.keep_broken, "Keep broken files");
                ui.checkbox(&mut self.show_in_explorer, if cfg!(windows) { "Show the files in Explorer" } else { "Show the files in the file manager" });
            });
            group(&mut c[1], "Folder for each archive", |ui| {
                ui.radio_value(&mut self.subfolder, Subfolder::Never, "None");
                ui.radio_value(&mut self.subfolder, Subfolder::Always, "Always");
                ui.radio_value(&mut self.subfolder, Subfolder::Smart, "Unless it has a single one already");
            });
            if c[1].button("Save as default").clicked() {
                settings.overwrite = o.overwrite;
                settings.update = o.update;
                settings.keep_broken = o.keep_broken;
                settings.show_in_explorer = self.show_in_explorer;
            }
        });
        match buttons(ui, "OK", !self.dest.trim().is_empty()) {
            Some(true) => {
                settings.remember_destination(self.dest.trim());
                let mut options = self.options.clone();
                options.paths = if self.paths == 2 { Paths::None } else { Paths::Full };
                let relative = self.paths == 0;
                let job = ExtractJob {
                    archives: self.archives.clone(),
                    dest: PathBuf::from(self.dest.trim()),
                    options,
                    relative,
                    subfolder: self.subfolder,
                    reveal: self.show_in_explorer,
                };
                act(move |app, ctx| app.start_extract(ctx, job))
            }
            Some(false) => Step::Close,
            None => Step::Stay,
        }
    }
}

pub struct ExtractJob {
    pub archives: Vec<PathBuf>,
    pub dest: PathBuf,
    pub options: ExtractOptions,
    /// Leave out the folder that is open in the window.
    pub relative: bool,
    pub subfolder: Subfolder,
    pub reveal: bool,
}

// ---------------------------------------------------------------- small ones

pub struct Message {
    pub title: String,
    pub text: String,
    pub lines: Vec<String>,
}
impl Dialog for Message {
    fn title(&self) -> String {
        self.title.clone()
    }
    fn size(&self) -> [f32; 2] {
        if self.lines.is_empty() { [380.0, 0.0] } else { [600.0, 0.0] }
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        ui.label(&self.text);
        if !self.lines.is_empty() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                let height = ui.text_style_height(&egui::TextStyle::Body);
                ScrollArea::both().max_height(260.0).auto_shrink([false, true]).show_rows(
                    ui,
                    height,
                    self.lines.len(),
                    |ui, rows| {
                        for line in &self.lines[rows] {
                            ui.add(egui::Label::new(line).extend());
                        }
                    },
                );
            });
            if ui.button("Copy").clicked() {
                ui.ctx().copy_text(self.lines.join("\n"));
            }
        }
        close_button(ui)
    }
}

pub struct Confirm {
    pub title: String,
    pub text: String,
    pub ok: String,
    pub action: Option<Action>,
}
impl Dialog for Confirm {
    fn title(&self) -> String {
        self.title.clone()
    }
    fn size(&self) -> [f32; 2] {
        [400.0, 0.0]
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        ui.label(&self.text);
        match buttons(ui, &self.ok, true) {
            Some(true) => self.action.take().map_or(Step::Close, Step::Do),
            Some(false) => Step::Close,
            None => Step::Stay,
        }
    }
}

type TextAction = Box<dyn FnOnce(&mut App, &egui::Context, String)>;

/// Asks for one line of text.
pub struct Input {
    pub title: String,
    pub label: String,
    pub value: String,
    focus: bool,
    action: Option<TextAction>,
}
impl Input {
    pub fn new(title: &str, label: &str, value: &str, action: impl FnOnce(&mut App, &egui::Context, String) + 'static) -> Self {
        Input { title: title.into(), label: label.into(), value: value.into(), focus: true, action: Some(Box::new(action)) }
    }
}
impl Dialog for Input {
    fn title(&self) -> String {
        self.title.clone()
    }
    fn size(&self) -> [f32; 2] {
        [400.0, 0.0]
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        ui.label(&self.label);
        let field = TextEdit::singleline(&mut self.value).desired_width(f32::INFINITY).show(ui);
        let response = egui::Response::clone(&field.response).accessible_name(self.label.clone());
        if std::mem::take(&mut self.focus) {
            // Select the name without its extension, as Explorer does.
            response.request_focus();
            let end = self.value.rfind('.').filter(|i| *i > 0).unwrap_or(self.value.len());
            let end = self.value[..end].chars().count();
            let range = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(end));
            let mut state = field.state;
            state.cursor.set_char_range(Some(range));
            state.store(ui.ctx(), response.id);
        }
        match buttons(ui, "OK", !self.value.trim().is_empty()) {
            Some(true) => {
                let (value, action) = (self.value.trim().to_string(), self.action.take());
                act(move |app, ctx| {
                    if let Some(action) = action {
                        action(app, ctx, value);
                    }
                })
            }
            Some(false) => Step::Close,
            None => Step::Stay,
        }
    }
}

/// The password used for whatever is opened or created until the program ends.
#[derive(Default)]
pub struct SessionPassword {
    archive: bool,
    password: String,
    again: String,
    show: bool,
    started: bool,
}
impl SessionPassword {
    pub fn for_archive() -> Self {
        SessionPassword { archive: true, ..Default::default() }
    }
}
impl Dialog for SessionPassword {
    fn title(&self) -> String {
        if self.archive { "Enter password".into() } else { "Set default password".into() }
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        let text = "Used for archives you open and create, until RustRAR is closed. Leave it empty for none.";
        ui.label(if self.archive { "These files are encrypted. Enter the password, then try again." } else { text });
        let focus = !std::mem::replace(&mut self.started, true);
        let again = Some(&mut self.again).filter(|_| !self.archive);
        password_fields(ui, &mut self.password, again, &mut self.show, focus);
        let same = self.show || self.archive || self.password == self.again;
        match buttons(ui, "OK", same) {
            Some(true) => {
                let password = Some(self.password.clone()).filter(|p| !p.is_empty());
                let archive = self.archive;
                act(move |app, _| match &mut app.browser.archive {
                    Some(a) if archive => a.set_password(password),
                    _ => app.password = password,
                })
            }
            Some(false) => Step::Close,
            None => Step::Stay,
        }
    }
}

pub struct CommentDialog {
    pub text: String,
    pub editable: bool,
}
impl Dialog for CommentDialog {
    fn title(&self) -> String {
        "Archive comment".into()
    }
    fn size(&self) -> [f32; 2] {
        [560.0, 0.0]
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            ui.add(TextEdit::multiline(&mut self.text).interactive(self.editable).desired_rows(12).desired_width(f32::INFINITY)).accessible_name("Archive comment");
        });
        if !self.editable {
            ui.label(RichText::new("Only comments of ZIP archives can be changed.").weak());
            return close_button(ui);
        }
        let enter = ui.input(|i| i.key_pressed(Key::Enter));
        match buttons(ui, "OK", true) {
            Some(true) if !enter => {
                let text = self.text.clone();
                act(move |app, ctx| app.start_comment(ctx, text))
            }
            Some(false) => Step::Close,
            _ => Step::Stay,
        }
    }
}

// ---------------------------------------------------------------- information

pub struct Info {
    pub path: PathBuf,
    pub info: ArchiveInfo,
    files: usize,
    folders: usize,
    size: u64,
    packed: u64,
    encrypted: usize,
    methods: Vec<String>,
    recovery: Option<PathBuf>,
}
impl Info {
    pub fn new(path: PathBuf, info: ArchiveInfo, entries: &[Entry]) -> Self {
        let files: Vec<&Entry> = entries.iter().filter(|e| !e.is_dir).collect();
        let mut methods: Vec<String> = files.iter().map(|e| e.method.clone()).filter(|m| !m.is_empty()).collect();
        methods.sort();
        methods.dedup();
        let packed = files.iter().filter_map(|e| e.packed).sum();
        Info {
            recovery: par2::find_for(&path),
            files: files.len(),
            folders: entries.len() - files.len(),
            size: files.iter().filter_map(|e| e.size).sum(),
            packed: if packed == 0 { info.file_size } else { packed },
            encrypted: files.iter().filter(|e| e.encrypted).count(),
            methods,
            path,
            info,
        }
    }
}
impl Dialog for Info {
    fn title(&self) -> String {
        format!("Archive {}", self.path.file_name().unwrap_or_default().to_string_lossy())
    }
    fn size(&self) -> [f32; 2] {
        [480.0, 0.0]
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        let yes = |b: bool| if b { "Yes".to_string() } else { "No".to_string() };
        let i = &self.info;
        let ratio = if self.size == 0 { 0.0 } else { self.packed as f64 / self.size as f64 };
        egui::Grid::new("info").num_columns(2).spacing([24.0, 5.0]).striped(true).show(ui, |ui| {
            let mut line = |label: &str, value: String| {
                ui.label(label);
                ui.add(egui::Label::new(value).wrap());
                ui.end_row();
            };
            line("Format", i.description.clone());
            line("Folder", self.path.parent().map(|p| p.display().to_string()).unwrap_or_default());
            line("Files", grouped(self.files as u64));
            line("Folders", grouped(self.folders as u64));
            line("Total size", format!("{} bytes ({})", grouped(self.size), size_text(self.size)));
            line("Packed size", format!("{} bytes ({})", grouped(self.packed), size_text(self.packed)));
            line("Archive size", format!("{} bytes", grouped(i.file_size)));
            line("Ratio", format!("{:.0}%", ratio * 100.0));
            let mut methods = self.methods.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
            if self.methods.len() > 6 {
                methods += ", ...";
            }
            line("Compression", methods);
            line("Solid", yes(i.solid));
            line("Volumes", if i.volumes > 1 { i.volumes.to_string() } else { "No".into() });
            line("Self-extracting", if i.sfx_size > 0 { format!("Yes, {}", size_text(i.sfx_size)) } else { "No".into() });
            line("Password", match (i.encrypted_names, self.encrypted) {
                (true, _) => "Files and names".into(),
                (_, 0) => "None".into(),
                (_, n) if n == self.files => "Files".into(),
                (_, n) => format!("{n} of {} files", self.files),
            });
            line("Locked", yes(i.locked));
            line("Recovery data", match (&self.recovery, i.recovery_record) {
                (Some(p), _) => p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                (_, true) => "RAR recovery record".into(),
                _ => "None".into(),
            });
        });
        for w in &i.warnings {
            ui.colored_label(ui.visuals().warn_fg_color, w);
        }
        // Size bar, like the column in WinRAR's window but lying down.
        ui.add_space(6.0);
        ui.add(egui::ProgressBar::new(ratio.min(1.0) as f32).desired_height(12.0));
        close_button(ui)
    }
}

pub struct About;
impl Dialog for About {
    fn title(&self) -> String {
        "About RustRAR".into()
    }
    fn size(&self) -> [f32; 2] {
        [420.0, 0.0]
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        ui.vertical_centered(|ui| {
            ui.add(egui::Image::new(egui::include_image!("../assets/logo.svg")).fit_to_exact_size([84.0, 84.0].into()));
            ui.heading("RustRAR");
            ui.label(format!("Version {}", rustrar_core::VERSION));
            ui.label("A free, open source archive manager. MIT license.");
            ui.hyperlink("https://github.com/Septharoth/RustRAR");
            ui.add_space(6.0);
            ui.label(RichText::new("Not affiliated with WinRAR or win.rar GmbH.").small().weak());
        });
        close_button(ui)
    }
}

// ---------------------------------------------------------------- find

pub struct Find {
    pub folder: PathBuf,
    /// Search only the archive that is open.
    pub here: bool,
    pub has_archive: bool,
    names: String,
    text: String,
    case_sensitive: bool,
    hex: bool,
    subfolders: bool,
    in_archives: bool,
    focus: bool,
}
impl Find {
    pub fn new(folder: PathBuf, has_archive: bool) -> Self {
        Find {
            folder,
            here: has_archive,
            has_archive,
            names: "*".into(),
            text: String::new(),
            case_sensitive: false,
            hex: false,
            subfolders: true,
            in_archives: true,
            focus: true,
        }
    }
}
pub struct FindJob {
    pub folder: PathBuf,
    pub here: bool,
    pub names: Vec<String>,
    pub query: Option<Query>,
    pub subfolders: bool,
    pub in_archives: bool,
}
impl Dialog for Find {
    fn title(&self) -> String {
        "Find files".into()
    }
    fn ui(&mut self, ui: &mut Ui, settings: &mut Settings) -> Step {
        ui.label("File names to find");
        ui.add(TextEdit::singleline(&mut self.names).hint_text("*.txt report?.doc").desired_width(f32::INFINITY)).accessible_name("File names to find");
        ui.label("String to find (empty for names only)");
        ui.horizontal(|ui| {
            let width = ui.available_width() - 36.0;
            let field = ui.add(TextEdit::singleline(&mut self.text).desired_width(width)).accessible_name("String to find");
            if std::mem::take(&mut self.focus) {
                field.request_focus();
            }
            ui.menu_button("▼", |ui| {
                for s in &settings.searches {
                    if ui.button(s).clicked() {
                        self.text.clone_from(s);
                    }
                }
            });
        });
        ui.add_enabled_ui(!self.text.is_empty(), |ui| {
            ui.checkbox(&mut self.case_sensitive, "Match case");
            ui.checkbox(&mut self.hex, "The string is hexadecimal");
        });
        ui.separator();
        if self.has_archive {
            ui.radio_value(&mut self.here, true, "In this archive");
            ui.radio_value(&mut self.here, false, format!("In {}", self.folder.display()));
        } else {
            ui.label(format!("In {}", self.folder.display()));
        }
        ui.add_enabled_ui(!self.here, |ui| {
            ui.checkbox(&mut self.subfolders, "Find in subfolders");
            ui.checkbox(&mut self.in_archives, "Find in archives");
        });
        match buttons(ui, "Find", !self.names.trim().is_empty()) {
            Some(true) => {
                if !self.text.is_empty() {
                    settings.searches.retain(|s| *s != self.text);
                    settings.searches.insert(0, self.text.clone());
                    settings.searches.truncate(10);
                }
                let query = (!self.text.is_empty()).then(|| Query {
                    text: self.text.clone(),
                    case_sensitive: self.case_sensitive,
                    hex: self.hex,
                    all_encodings: true,
                });
                let job = FindJob {
                    folder: self.folder.clone(),
                    here: self.here,
                    names: words(&self.names),
                    query,
                    subfolders: self.subfolders,
                    in_archives: self.in_archives,
                };
                act(move |app, ctx| app.start_find(ctx, job))
            }
            Some(false) => Step::Close,
            None => Step::Stay,
        }
    }
}

pub struct Results {
    pub found: Vec<Found>,
}
impl Dialog for Results {
    fn title(&self) -> String {
        format!("Found {} files", self.found.len())
    }
    fn size(&self) -> [f32; 2] {
        [680.0, 0.0]
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        let mut go = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            let height = ui.spacing().interact_size.y;
            ScrollArea::vertical().max_height(360.0).auto_shrink([false, true]).show_rows(ui, height, self.found.len(), |ui, rows| {
                for f in &self.found[rows] {
                    let place = f.archive.file_name().unwrap_or_default().to_string_lossy();
                    let text = if f.name.is_empty() { f.archive.display().to_string() } else { format!("{place}  ›  {}", f.name) };
                    let label = ui.selectable_label(false, if f.detail.is_empty() { text } else { format!("{text}     {}", f.detail) });
                    if label.on_hover_text(f.archive.display().to_string()).clicked() {
                        go = Some(f.clone());
                    }
                }
            });
        });
        ui.label(RichText::new("Click a file to go to it.").weak());
        match go {
            Some(f) => act(move |app, ctx| app.locate(ctx, f)),
            None => close_button(ui),
        }
    }
}

// ---------------------------------------------------------------- convert, protect, benchmark

pub struct Convert {
    pub archives: Vec<PathBuf>,
    pub target: Target,
    pub level: u8,
    pub remove: bool,
}
impl Dialog for Convert {
    fn title(&self) -> String {
        "Convert archives".into()
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        ui.label(match &self.archives[..] {
            [one] => one.display().to_string(),
            many => format!("{} archives", many.len()),
        });
        group(ui, "Convert to", |ui| {
            ui.horizontal_wrapped(|ui| {
                for t in Target::MULTI {
                    ui.radio_value(&mut self.target, t, t.label());
                }
            });
        });
        ui.horizontal(|ui| {
            let levels = ["Store", "Fastest", "Fast", "Normal", "Good", "Best"];
            combo(ui, "Compression", &mut self.level, &(0..6u8).map(|l| (l, levels[l as usize].into())).collect::<Vec<_>>());
        });
        ui.checkbox(&mut self.remove, "Move the originals to the recycle bin afterwards");
        match buttons(ui, "Convert", !self.archives.is_empty()) {
            Some(true) => {
                let (archives, target, level, remove) = (self.archives.clone(), self.target, self.level, self.remove);
                act(move |app, ctx| app.start_convert(ctx, archives, target, level, remove))
            }
            Some(false) => Step::Close,
            None => Step::Stay,
        }
    }
}

pub struct Protect {
    pub path: PathBuf,
    pub percent: u32,
}
impl Dialog for Protect {
    fn title(&self) -> String {
        "Protect archive from damage".into()
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        ui.label(
            "Creates a recovery file (.par2) next to the archive. With it, damaged parts and missing \
             volumes can be restored, up to the percentage chosen here.",
        );
        ui.add_space(6.0);
        ui.add(egui::Slider::new(&mut self.percent, 1..=100).suffix("%").text("recovery data"));
        match buttons(ui, "Protect", true) {
            Some(true) => {
                let (path, percent) = (self.path.clone(), self.percent);
                act(move |app, ctx| app.start_protect(ctx, path, percent))
            }
            Some(false) => Step::Close,
            None => Step::Stay,
        }
    }
}

pub struct BenchmarkDialog {
    running: Arc<Benchmark>,
    threads: usize,
    started: std::time::Instant,
}
impl BenchmarkDialog {
    pub fn new() -> Self {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        BenchmarkDialog { running: Self::start(threads), threads, started: std::time::Instant::now() }
    }
    fn start(threads: usize) -> Arc<Benchmark> {
        let benchmark = Arc::new(Benchmark::default());
        let own = benchmark.clone();
        std::thread::spawn(move || {
            let _ = own.run(threads, None);
        });
        benchmark
    }
}
impl Drop for BenchmarkDialog {
    fn drop(&mut self) {
        self.running.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}
impl Dialog for BenchmarkDialog {
    fn title(&self) -> String {
        "Benchmark and hardware test".into()
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        use std::sync::atomic::Ordering::Relaxed;
        let b = self.running.clone();
        let speed = |kb: u64| if kb == 0 { "...".to_string() } else { format!("{} KB/s", grouped(kb)) };
        egui::Grid::new("bench").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
            ui.label("Compression");
            ui.strong(speed(b.pack_speed()));
            ui.end_row();
            ui.label("Decompression");
            ui.strong(speed(b.unpack_speed()));
            ui.end_row();
            ui.label("Processed");
            ui.label(size_text(b.packed_bytes.load(Relaxed)));
            ui.end_row();
            ui.label("Errors");
            ui.label(b.errors.load(Relaxed).to_string());
            ui.end_row();
            ui.label("Time");
            ui.label(format!("{} s", self.started.elapsed().as_secs()));
            ui.end_row();
        });
        let most = std::thread::available_parallelism().map_or(1, |n| n.get());
        if ui.add(egui::Slider::new(&mut self.threads, 1..=most).text("threads")).changed() {
            b.stop.store(true, Relaxed);
            self.running = Self::start(self.threads);
            self.started = std::time::Instant::now();
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
        close_button(ui)
    }
}

// ---------------------------------------------------------------- wizard

pub struct Wizard {
    pub folder: PathBuf,
    pub archive: Option<PathBuf>,
}
impl Dialog for Wizard {
    fn title(&self) -> String {
        "Wizard".into()
    }
    fn size(&self) -> [f32; 2] {
        [440.0, 0.0]
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        ui.label("What would you like to do?");
        ui.add_space(6.0);
        let mut choice = |title: &str, text: &str| {
            let button = egui::Button::new(RichText::new(title).strong()).min_size([ui.available_width(), 34.0].into());
            let clicked = ui.add(button).clicked();
            ui.label(RichText::new(text).weak());
            ui.add_space(8.0);
            clicked
        };
        let unpack = choice("Unpack an archive", "Take the files out of an archive and put them in a folder.");
        let create = choice("Create a new archive", "Pack files or folders to save space or send them.");
        let extend = choice("Add files to an archive", "Put more files in an archive you already have.");
        if unpack {
            let Some(path) = self.archive.clone().or_else(|| pick_archive(&self.folder)) else { return Step::Stay };
            return act(move |app, _| app.ask_extract(vec![path]));
        }
        if create {
            let files = rfd::FileDialog::new().set_directory(&self.folder).set_title("Files to pack").pick_files();
            let Some(files) = files else { return Step::Stay };
            return act(move |app, _| app.ask_add(files, None));
        }
        if extend {
            let Some(path) = self.archive.clone().or_else(|| pick_archive(&self.folder)) else { return Step::Stay };
            let Some(files) = rfd::FileDialog::new().set_title("Files to add").pick_files() else { return Step::Stay };
            return act(move |app, _| app.ask_add(files, Some(path)));
        }
        close_button(ui)
    }
}

pub fn pick_archive(folder: &Path) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_directory(folder)
        .add_filter("Archives", rustrar_core::format::ARCHIVE_EXTENSIONS)
        .add_filter("All files", &["*"])
        .pick_file()
}

// ---------------------------------------------------------------- viewer

pub struct Viewer {
    name: String,
    data: Vec<u8>,
    lines: Vec<String>,
    hex: bool,
    find: String,
    at: Option<usize>,
}
impl Viewer {
    pub fn new(name: String, data: Vec<u8>) -> Self {
        let head = &data[..data.len().min(4096)];
        let utf16 = data.starts_with(&[0xff, 0xfe]);
        let hex = !utf16 && head.contains(&0);
        let text = if utf16 {
            String::from_utf16_lossy(&data[2..].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>())
        } else {
            names::decode(data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&data))
        };
        let lines = text.lines().map(|l| l.replace('\t', "    ")).collect();
        Viewer { name, data, lines, hex, find: String::new(), at: None }
    }
}
impl Dialog for Viewer {
    fn title(&self) -> String {
        format!("{} - Viewer", self.name)
    }
    fn size(&self) -> [f32; 2] {
        [820.0, 0.0]
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut Settings) -> Step {
        let mut scroll_to = None;
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.hex, false, "Text");
            ui.selectable_value(&mut self.hex, true, "Hexadecimal");
            ui.separator();
            let field = ui.add(TextEdit::singleline(&mut self.find).hint_text("Find").desired_width(180.0)).accessible_name("Find");
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if (ui.button("Next").clicked() || enter) && !self.find.is_empty() && !self.hex {
                let wanted = self.find.to_lowercase();
                let start = self.at.map_or(0, |a| a + 1);
                let n = self.lines.len();
                self.at = (0..n).map(|i| (start + i) % n).find(|&i| self.lines[i].to_lowercase().contains(&wanted));
                scroll_to = self.at;
                field.request_focus();
            }
            ui.label(RichText::new(size_text(self.data.len() as u64)).weak());
            if ui.button("Copy all").clicked() {
                ui.ctx().copy_text(self.lines.join("\n"));
            }
        });
        let row = ui.text_style_height(&egui::TextStyle::Monospace);
        let count = if self.hex { self.data.len().div_ceil(16) } else { self.lines.len() };
        let mut area = ScrollArea::both().max_height((ui.ctx().content_rect().height() - 190.0).max(160.0)).auto_shrink([false, false]);
        if let Some(line) = scroll_to {
            area = area.vertical_scroll_offset((line as f32 - 4.0).max(0.0) * (row + ui.spacing().item_spacing.y));
        }
        egui::Frame::group(ui.style()).show(ui, |ui| {
            area.show_rows(ui, row, count, |ui, rows| {
                for i in rows {
                    let text = if self.hex { hex_line(&self.data, i) } else { self.lines[i].clone() };
                    let mut text = RichText::new(text).monospace();
                    if self.at == Some(i) && !self.hex {
                        text = text.background_color(ui.visuals().selection.bg_fill);
                    }
                    ui.add(egui::Label::new(text).extend());
                }
            });
        });
        let typing = ui.ctx().memory(|m| m.focused().is_some());
        match close_button(ui) {
            Step::Close if typing && ui.input(|i| i.key_pressed(Key::Enter)) => Step::Stay,
            step => step,
        }
    }
}

fn hex_line(data: &[u8], line: usize) -> String {
    let bytes = &data[line * 16..data.len().min(line * 16 + 16)];
    let hex: String = (0..16).map(|i| bytes.get(i).map_or("   ".into(), |b| format!("{b:02x} "))).collect();
    let text: String = bytes.iter().map(|&b| if (32..127).contains(&b) { b as char } else { '.' }).collect();
    format!("{:08x}  {hex} {text}", line * 16)
}

// ---------------------------------------------------------------- settings

#[derive(Clone, Copy, PartialEq)]
enum SettingsTab {
    General,
    Integration,
    Passwords,
    Favorites,
    Profiles,
}

pub struct SettingsDialog {
    tab: SettingsTab,
    s: Settings,
    associated: Vec<(&'static str, bool)>,
    menu: bool,
    label: String,
    mask: String,
    password: String,
    show: bool,
    error: Option<String>,
}
impl SettingsDialog {
    pub fn new(settings: &Settings) -> Self {
        SettingsDialog {
            tab: SettingsTab::General,
            s: settings.clone(),
            associated: shell::EXTENSIONS.iter().map(|e| (*e, shell::is_associated(e))).collect(),
            menu: shell::has_context_menu(),
            label: String::new(),
            mask: String::new(),
            password: String::new(),
            show: false,
            error: None,
        }
    }
    pub fn integration(settings: &Settings) -> Self {
        SettingsDialog { tab: SettingsTab::Integration, ..Self::new(settings) }
    }
    pub fn passwords(settings: &Settings) -> Self {
        SettingsDialog { tab: SettingsTab::Passwords, ..Self::new(settings) }
    }
    pub fn favorites(settings: &Settings) -> Self {
        SettingsDialog { tab: SettingsTab::Favorites, ..Self::new(settings) }
    }

    /// Changes only what differs, so that other programs' associations are left alone.
    fn apply_integration(&self) -> bool {
        let mut changed = false;
        let mut ok = true;
        for (extension, on) in &self.associated {
            if shell::is_associated(extension) != *on {
                ok &= shell::associate(extension, *on);
                changed = true;
            }
        }
        if shell::has_context_menu() != self.menu {
            ok &= shell::set_context_menu(self.menu);
            changed = true;
        }
        if changed {
            shell::associations_changed();
        }
        ok
    }
}
impl Dialog for SettingsDialog {
    fn title(&self) -> String {
        "Settings".into()
    }
    fn size(&self) -> [f32; 2] {
        [560.0, 0.0]
    }
    fn ui(&mut self, ui: &mut Ui, settings: &mut Settings) -> Step {
        let all = [
            (SettingsTab::General, "General"),
            (SettingsTab::Integration, "Integration"),
            (SettingsTab::Passwords, "Passwords"),
            (SettingsTab::Favorites, "Favorites"),
            (SettingsTab::Profiles, "Profiles"),
        ];
        tabs(ui, &mut self.tab, &all);
        let s = &mut self.s;
        match self.tab {
            SettingsTab::General => {
                ui.columns(2, |c| {
                    group(&mut c[0], "Appearance", |ui| {
                        ui.horizontal(|ui| {
                            ui.label("Theme");
                            ui.selectable_value(&mut s.theme, Theme::System, "System");
                            ui.selectable_value(&mut s.theme, Theme::Light, "Light");
                            ui.selectable_value(&mut s.theme, Theme::Dark, "Dark");
                        });
                        ui.add(egui::Slider::new(&mut s.zoom, 0.75..=2.0).step_by(0.05).text("Size"));
                        ui.checkbox(&mut s.toolbar_text, "Text under toolbar buttons");
                        ui.checkbox(&mut s.show_tree, "Show folder tree");
                        ui.checkbox(&mut s.show_comment, "Show archive comments");
                        ui.checkbox(&mut s.show_hidden, "Show hidden files");
                    });
                    group(&mut c[1], "Extraction", |ui| {
                        ui.label("\"Extract without asking\" makes a folder:");
                        ui.radio_value(&mut s.subfolder, Subfolder::Smart, "If the files would be scattered");
                        ui.radio_value(&mut s.subfolder, Subfolder::Always, "Always");
                        ui.radio_value(&mut s.subfolder, Subfolder::Never, "Never");
                        ui.add_enabled(cfg!(windows), egui::Checkbox::new(&mut s.web_mark, "Mark files from the internet"))
                            .on_hover_text("If the archive was downloaded, Windows warns about files from it too")
                            .on_disabled_hover_text(WEB_MARK_WINDOWS_ONLY);
                        let text = if cfg!(windows) { "Show the files in Explorer afterwards" } else { "Show the files in the file manager afterwards" };
                        ui.checkbox(&mut s.show_in_explorer, text);
                    });
                    group(&mut c[1], "Files", |ui| {
                        ui.checkbox(&mut s.internal_viewer, "Open files with the built-in viewer");
                        ui.horizontal(|ui| {
                            ui.label("Threads");
                            ui.add(egui::DragValue::new(&mut s.threads).range(0..=256));
                            ui.label(RichText::new("0 for automatic").weak());
                        });
                    });
                });
            }
            SettingsTab::Integration if !cfg!(windows) => {
                ui.label("Your desktop's settings choose the program for each kind of file.");
            }
            SettingsTab::Integration => {
                ui.horizontal(|ui| {
                    ui.label("Open these with RustRAR");
                    if ui.small_button("All").clicked() {
                        self.associated.iter_mut().for_each(|a| a.1 = true);
                    }
                    if ui.small_button("None").clicked() {
                        self.associated.iter_mut().for_each(|a| a.1 = false);
                    }
                });
                egui::Grid::new("types").num_columns(6).spacing([16.0, 4.0]).show(ui, |ui| {
                    for (i, (extension, on)) in self.associated.iter_mut().enumerate() {
                        ui.checkbox(on, extension.to_uppercase());
                        if i % 6 == 5 {
                            ui.end_row();
                        }
                    }
                });
                ui.add_space(8.0);
                ui.checkbox(&mut self.menu, "Add RustRAR to Explorer's right-click menu");
                ui.label(
                    RichText::new(
                        "These settings are for your account only. Windows may still ask which program to use the \
                         first time.",
                    )
                    .weak(),
                );
            }
            SettingsTab::Passwords => {
                ui.label(if cfg!(windows) {
                    "Saved passwords are tried before asking. Windows encrypts them for your account."
                } else {
                    "Saved passwords are tried before asking. They can't be stored safely on this system yet."
                });
                let mut remove = None;
                egui::Grid::new("passwords").num_columns(4).spacing([14.0, 4.0]).striped(true).show(ui, |ui| {
                    for (i, p) in s.passwords.iter().enumerate() {
                        ui.label(&p.label);
                        ui.label(if p.mask.is_empty() { "all archives" } else { &p.mask });
                        let secret = if self.show { shell::unprotect(&p.secret).unwrap_or_default() } else { "••••••".into() };
                        ui.label(secret);
                        if ui.small_button("Remove").clicked() {
                            remove = Some(i);
                        }
                        ui.end_row();
                    }
                });
                if let Some(i) = remove {
                    s.passwords.remove(i);
                }
                ui.checkbox(&mut self.show, "Show passwords");
                ui.separator();
                ui.horizontal(|ui| {
                    ui.add(TextEdit::singleline(&mut self.label).hint_text("Label").desired_width(110.0)).accessible_name("Label");
                    ui.add(TextEdit::singleline(&mut self.mask).hint_text("For names like *.zip").desired_width(140.0)).accessible_name("Mask");
                    ui.add(TextEdit::singleline(&mut self.password).password(!self.show).hint_text("Password").desired_width(130.0)).accessible_name("Password");
                    if ui.add_enabled(!self.password.is_empty(), egui::Button::new("Add")).clicked() {
                        match shell::protect(&self.password) {
                            Some(secret) => {
                                let label = if self.label.is_empty() { "Password".into() } else { self.label.clone() };
                                s.passwords.push(SavedPassword { label, mask: self.mask.trim().into(), secret });
                                self.label.clear();
                                self.mask.clear();
                                self.password.clear();
                            }
                            None => self.error = Some("Passwords can't be stored safely on this system".into()),
                        }
                    }
                });
            }
            SettingsTab::Favorites => {
                let mut change: Option<(usize, bool)> = None;
                egui::Grid::new("favorites").num_columns(4).spacing([12.0, 4.0]).show(ui, |ui| {
                    for (i, f) in s.favorites.iter_mut().enumerate() {
                        ui.add(TextEdit::singleline(&mut f.name).desired_width(150.0)).accessible_name("Name");
                        ui.add(egui::Label::new(f.path.display().to_string()).truncate());
                        if ui.add_enabled(i > 0, egui::Button::new("▲").small()).clicked() {
                            change = Some((i, false));
                        }
                        if ui.small_button("Remove").clicked() {
                            change = Some((i, true));
                        }
                        ui.end_row();
                    }
                });
                match change {
                    Some((i, true)) => drop::<Favorite>(s.favorites.remove(i)),
                    Some((i, false)) => s.favorites.swap(i, i - 1),
                    None => {}
                }
                if s.favorites.is_empty() {
                    ui.label("Add folders and archives with Ctrl+D in the main window.");
                }
            }
            SettingsTab::Profiles => {
                ui.label("Profiles hold the choices of the \"Add\" dialog, where new ones are saved.");
                let mut remove = None;
                egui::Grid::new("profiles").num_columns(4).spacing([14.0, 4.0]).show(ui, |ui| {
                    for (i, p) in s.profiles.iter_mut().enumerate() {
                        ui.add(TextEdit::singleline(&mut p.name).desired_width(160.0)).accessible_name("Name");
                        ui.label(format!("{}, level {}", p.target.label(), p.level));
                        if i == 0 {
                            ui.label("Default");
                        } else if ui.small_button("Remove").clicked() {
                            remove = Some(i);
                        }
                        ui.end_row();
                    }
                });
                if let Some(i) = remove {
                    s.profiles.remove(i);
                }
                if ui.button("Restore the default profile").clicked() {
                    s.profiles[0] = Profile::default();
                }
            }
        }
        if let Some(e) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        match buttons(ui, "OK", true) {
            Some(true) => {
                if !self.apply_integration() {
                    self.error = Some("Some file types could not be registered".into());
                    return Step::Stay;
                }
                *settings = self.s.clone();
                act(|app, ctx| app.settings_changed(ctx))
            }
            Some(false) => Step::Close,
            None => Step::Stay,
        }
    }
}

// ---------------------------------------------------------------- questions from tasks

/// What a dialog for a running task's question shows. The reply goes straight to the worker.
#[derive(Default)]
pub struct Reply {
    password: String,
    show: bool,
    name: String,
    renaming: bool,
    started: bool,
}

impl Reply {
    /// Returns true once answered.
    pub fn ui(&mut self, ui: &mut Ui, question: &crate::task::Question) -> bool {
        use crate::task::Question;
        use rustrar_core::OverwriteAnswer as A;
        let focus = !std::mem::replace(&mut self.started, true);
        match question {
            Question::Password { archive, retry, reply } => {
                if *retry {
                    ui.colored_label(ui.visuals().error_fg_color, "The password is incorrect. Try again.");
                }
                ui.label("Enter the password for");
                ui.strong(archive.file_name().unwrap_or_default().to_string_lossy());
                password_fields(ui, &mut self.password, None, &mut self.show, focus);
                match buttons(ui, "OK", !self.password.is_empty()) {
                    Some(true) => drop(reply.send(Some(self.password.clone()))),
                    Some(false) => drop(reply.send(None)),
                    None => return false,
                }
                true
            }
            Question::Overwrite { path, existing, new, reply } => {
                ui.label("This file already exists:");
                ui.add(egui::Label::new(RichText::new(path.display().to_string()).strong()).wrap());
                ui.add_space(6.0);
                let show = |ui: &mut Ui, title: &str, size: Option<u64>, date, newer: bool| {
                    group(ui, title, |ui| {
                        ui.label(size.map_or("Unknown size".into(), |s| format!("{} bytes", grouped(s))));
                        let date = time::long(date);
                        ui.label(if newer { RichText::new(format!("{date}  (newer)")).strong() } else { RichText::new(date) });
                    });
                };
                ui.columns(2, |c| {
                    show(&mut c[0], "Existing file", Some(existing.0), existing.1, existing.1 > new.1);
                    show(&mut c[1], "File in the archive", new.0, new.1, new.1 > existing.1);
                });
                if self.renaming {
                    ui.label("New name");
                    let field = ui.add(TextEdit::singleline(&mut self.name).desired_width(f32::INFINITY)).accessible_name("New name");
                    if focus {
                        field.request_focus();
                    }
                }
                ui.add_space(8.0);
                let mut answer = None;
                let wide = [112.0, 28.0];
                egui::Grid::new("overwrite").spacing([8.0, 8.0]).show(ui, |ui| {
                    let mut button = |ui: &mut Ui, text: &str, a: A| {
                        if ui.add(egui::Button::new(text).min_size(wide.into())).clicked() {
                            answer = Some(a);
                        }
                    };
                    button(ui, "Replace", A::Yes);
                    button(ui, "Replace all", A::YesToAll);
                    let rename = ui.add(egui::Button::new("Rename").min_size(wide.into())).clicked();
                    ui.end_row();
                    button(ui, "Skip", A::No);
                    button(ui, "Skip all", A::NoToAll);
                    button(ui, "Rename all", A::RenameAll);
                    ui.end_row();
                    button(ui, "Cancel", A::Cancel);
                    ui.end_row();
                    let enter = self.renaming && ui.input(|i| i.key_pressed(Key::Enter));
                    if rename || enter {
                        if self.renaming && !self.name.trim().is_empty() {
                            answer = Some(A::Rename(self.name.trim().into()));
                        } else {
                            self.renaming = true;
                            self.started = false;
                            self.name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        }
                    }
                });
                if ui.input(|i| i.key_pressed(Key::Escape)) {
                    answer = Some(A::Cancel);
                }
                match answer {
                    Some(a) => {
                        let _ = reply.send(a);
                        true
                    }
                    None => false,
                }
            }
        }
    }
}

pub const WARNING: Color32 = Color32::from_rgb(0xd9, 0x53, 0x4a);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_sizes() {
        assert_eq!(parse_volume("100 MB"), Some(100 << 20));
        assert_eq!(parse_volume("1,5g"), Some(3 << 29));
        assert_eq!(parse_volume("700"), Some(700 << 20));
        assert_eq!(parse_volume("12 parsecs"), None);
        assert_eq!(parse_volume(&volume_text(12345)), Some(12345));
    }

    #[test]
    fn names_and_formats() {
        let mut add = Add::new(vec!["a".into()], "C:\\x\\a.7z".into(), Profile::default(), String::new());
        add.set_target(Target::TarGz);
        assert_eq!(add.archive, "C:\\x\\a.tar.gz");
        add.set_target(Target::Zip);
        assert_eq!(add.archive, "C:\\x\\a.zip");
        assert!(add.build().is_ok());
        add.password = "a".into();
        assert!(add.build().is_err(), "passwords differ");
        add.password.clear();
        add.archive = "C:\\x\\a.rar".into();
        assert!(add.build().unwrap_err().contains("RAR"));
        add.archive = "C:\\x\\a.b".into();
        assert_eq!(add.build().unwrap().0, PathBuf::from("C:\\x\\a.b.zip"));
    }

    #[test]
    fn hexadecimal() {
        let data: Vec<u8> = (60..80).collect();
        assert!(hex_line(&data, 1).starts_with("00000010  4c 4d 4e 4f "));
        assert!(hex_line(&data, 1).ends_with(" LMNO"));
    }
}
