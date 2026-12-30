use std::path::PathBuf;

use rustrar_core::format::Target;
use rustrar_core::ops::add::{AddMode, DeleteAfter};
use rustrar_core::ops::extract::{Overwrite, Update};
use rustrar_core::write::Method;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

/// The choices of the "Add to archive" dialog that are worth keeping.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    pub target: Target,
    pub level: u8,
    pub method: Method,
    pub dictionary: Option<u64>,
    pub volume: Option<u64>,
    pub solid: bool,
    pub mode: AddMode,
    pub synchronize: bool,
    pub delete_after: DeleteAfter,
    pub test_after: bool,
    pub recovery: Option<u32>,
    pub links: bool,
    pub exclude: String,
    pub store: String,
    pub encrypt_names: bool,
}

impl Default for Profile {
    fn default() -> Self {
        Profile {
            name: "Default".into(),
            target: Target::SevenZip,
            level: 3,
            method: Method::Auto,
            dictionary: None,
            volume: None,
            solid: true,
            mode: AddMode::Replace,
            synchronize: false,
            delete_after: DeleteAfter::No,
            test_after: false,
            recovery: None,
            links: true,
            exclude: String::new(),
            store: "*.7z *.rar *.zip *.jpg *.jpeg *.png *.mp3 *.mp4 *.mkv *.gz *.xz *.zst".into(),
            encrypt_names: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Subfolder {
    /// Only if the archive would otherwise scatter files around.
    #[default]
    Smart,
    Always,
    Never,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Favorite {
    pub name: String,
    pub path: PathBuf,
    /// Folder inside, if `path` is an archive.
    pub inner: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedPassword {
    pub label: String,
    /// Tried on archives that fit this; all if empty.
    pub mask: String,
    /// Encrypted by Windows for this user account.
    pub secret: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    pub zoom: f32,
    pub show_tree: bool,
    pub show_comment: bool,
    pub toolbar_text: bool,
    pub show_hidden: bool,
    pub profiles: Vec<Profile>,
    pub overwrite: Overwrite,
    pub update: Update,
    pub subfolder: Subfolder,
    pub show_in_explorer: bool,
    pub keep_broken: bool,
    pub web_mark: bool,
    pub threads: usize,
    pub internal_viewer: bool,
    pub temp_folder: Option<PathBuf>,
    pub favorites: Vec<Favorite>,
    pub recent: Vec<PathBuf>,
    pub destinations: Vec<String>,
    pub searches: Vec<String>,
    pub passwords: Vec<SavedPassword>,
    pub last_folder: Option<PathBuf>,
    pub window: Option<[f32; 2]>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: Theme::System,
            zoom: 1.0,
            show_tree: false,
            show_comment: true,
            toolbar_text: true,
            show_hidden: false,
            profiles: vec![Profile::default()],
            overwrite: Overwrite::Ask,
            update: Update::All,
            subfolder: Subfolder::Smart,
            show_in_explorer: false,
            keep_broken: false,
            web_mark: true,
            threads: 0,
            internal_viewer: false,
            temp_folder: None,
            favorites: Vec::new(),
            recent: Vec::new(),
            destinations: Vec::new(),
            searches: Vec::new(),
            passwords: Vec::new(),
            last_folder: None,
            window: None,
        }
    }
}

impl Settings {
    /// Next to the program if a file is already there, for use from a memory stick.
    fn path() -> Option<PathBuf> {
        if cfg!(test) {
            return None;
        }
        if let Some(p) = std::env::var_os("RUSTRAR_SETTINGS") {
            return Some(p.into());
        }
        let portable = std::env::current_exe().ok()?.with_file_name("RustRAR.json");
        if portable.exists() {
            return Some(portable);
        }
        let base = std::env::var_os("APPDATA")
            .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
        Some(base.join("RustRAR").join("settings.json"))
    }

    pub fn load() -> Self {
        let mut settings = Settings::default();
        if let Some((path, data)) = Self::path().and_then(|p| Some((p.clone(), std::fs::read(p).ok()?))) {
            match serde_json::from_slice(&data) {
                Ok(s) => settings = s,
                // An empty file only says that the settings belong next to the program.
                Err(_) if data.trim_ascii().is_empty() => {}
                // Saved passwords may still be of use in it.
                Err(_) => drop(std::fs::copy(&path, path.with_extension("bad.json"))),
            }
        }
        if settings.profiles.is_empty() {
            settings.profiles.push(Profile::default());
        }
        settings.zoom = settings.zoom.clamp(0.5, 3.0);
        settings
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else { return };
        let Ok(data) = serde_json::to_vec_pretty(self) else { return };
        let _ = std::fs::create_dir_all(path.parent().unwrap_or(&path));
        let temp = path.with_extension("tmp");
        if std::fs::write(&temp, data).is_ok() {
            let _ = std::fs::rename(temp, path);
        }
    }

    /// Saves what changes by using the window, without undoing what another window saved.
    pub fn save_session(&self) {
        let mut now = Self::load();
        now.window = self.window;
        now.last_folder.clone_from(&self.last_folder);
        now.save();
    }

    pub fn remember_archive(&mut self, path: &std::path::Path) {
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_path_buf());
        self.recent.truncate(12);
    }

    pub fn remember_destination(&mut self, folder: &str) {
        self.destinations.retain(|d| d != folder);
        self.destinations.insert(0, folder.to_string());
        self.destinations.truncate(12);
    }

    /// Saved passwords that may fit an archive, those made for it first.
    pub fn passwords_for(&self, name: &str) -> Vec<String> {
        let (mut special, general): (Vec<_>, Vec<_>) = self
            .passwords
            .iter()
            .filter(|p| p.mask.is_empty() || rustrar_core::mask::matches(&p.mask, name))
            .partition(|p| !p.mask.is_empty());
        special.extend(general);
        special.iter().filter_map(|p| crate::shell::unprotect(&p.secret)).collect()
    }
}
