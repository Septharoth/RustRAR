//! What the operating system's shell provides: file icons, opening files, drives, passwords
//! encrypted for the user, file associations.

use std::path::Path;

use crate::browser::Row;

#[cfg(windows)]
mod windows {
    use super::*;
    use rustrar_core::platform::wide;
    use std::ffi::OsStr;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::WindowsProgramming::{DRIVE_CDROM, DRIVE_REMOTE, DRIVE_REMOVABLE};
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::Security::Cryptography::*;
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::Registry::*;
    use windows_sys::Win32::UI::Shell::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    /// The small icon of a kind of file, as RGBA. `name` need not exist.
    pub fn icon(name: &str, is_dir: bool) -> Option<(usize, Vec<u8>)> {
        let name = wide(OsStr::new(name));
        let attributes = if is_dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
        // SAFETY: plain calls with buffers of the sizes given; the icon and bitmaps are freed.
        unsafe {
            let mut info: SHFILEINFOW = std::mem::zeroed();
            let flags = SHGFI_ICON | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES;
            let size = size_of::<SHFILEINFOW>() as u32;
            if SHGetFileInfoW(name.as_ptr(), attributes, &mut info, size, flags) == 0 || info.hIcon.is_null() {
                return None;
            }
            let pixels = icon_pixels(info.hIcon);
            DestroyIcon(info.hIcon);
            pixels
        }
    }

    unsafe fn icon_pixels(icon: HICON) -> Option<(usize, Vec<u8>)> {
        // SAFETY: `icon` is valid, and buffers match the sizes passed.
        unsafe {
            let mut info: ICONINFO = std::mem::zeroed();
            if GetIconInfo(icon, &mut info) == 0 {
                return None;
            }
            let mut bitmap: BITMAP = std::mem::zeroed();
            GetObjectW(info.hbmColor, size_of::<BITMAP>() as i32, (&raw mut bitmap).cast());
            let (w, h) = (bitmap.bmWidth, bitmap.bmHeight);
            let mut out = None;
            if w > 0 && w == h && w <= 256 {
                let mut header: BITMAPINFO = std::mem::zeroed();
                header.bmiHeader = BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..std::mem::zeroed()
                };
                let mut pixels = vec![0u8; (w * h * 4) as usize];
                let dc = GetDC(null_mut());
                let read = |bitmap: HBITMAP, into: &mut [u8], header: &mut BITMAPINFO| {
                    GetDIBits(dc, bitmap, 0, h as u32, into.as_mut_ptr().cast(), header, DIB_RGB_COLORS) != 0
                };
                if read(info.hbmColor, &mut pixels, &mut header) {
                    // Old icons have no alpha channel but a mask.
                    if pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
                        let mut mask = vec![0u8; pixels.len()];
                        read(info.hbmMask, &mut mask, &mut header);
                        for (p, m) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(mask.as_chunks::<4>().0) {
                            p[3] = if m[0] == 0 { 255 } else { 0 };
                        }
                    }
                    pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
                    out = Some((w as usize, pixels));
                }
                ReleaseDC(null_mut(), dc);
            }
            DeleteObject(info.hbmColor);
            DeleteObject(info.hbmMask);
            out
        }
    }

    /// Opens a file with its program, or a folder in Explorer.
    pub fn open(path: &Path) -> std::io::Result<()> {
        let file = wide(path.as_os_str());
        let folder = wide(path.parent().unwrap_or(path).as_os_str());
        // SAFETY: strings are zero-terminated.
        let result =
            unsafe { ShellExecuteW(null_mut(), null(), file.as_ptr(), null(), folder.as_ptr(), SW_SHOWNORMAL) };
        if result as usize > 32 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    }

    pub fn drives() -> Vec<Row> {
        // SAFETY: buffers are passed with their sizes.
        unsafe {
            let bits = GetLogicalDrives();
            (0..26u8)
                .filter(|i| bits >> i & 1 != 0)
                .map(|i| {
                    let path = format!("{}:\\", (b'A' + i) as char);
                    let root = wide(OsStr::new(&path));
                    let kind = GetDriveTypeW(root.as_ptr());
                    let mut label = [0u16; 128];
                    let (mut free, mut total) = (0u64, 0u64);
                    // Asking a network drive that is gone takes long.
                    if kind != DRIVE_REMOTE {
                        let (p, n) = (label.as_mut_ptr(), label.len() as u32);
                        GetVolumeInformationW(root.as_ptr(), p, n, null_mut(), null_mut(), null_mut(), null_mut(), 0);
                        GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut total, null_mut());
                    }
                    let end = label.iter().position(|c| *c == 0).unwrap_or(0);
                    let label = String::from_utf16_lossy(&label[..end]);
                    let kind = match kind {
                        DRIVE_REMOVABLE => "Removable disk",
                        DRIVE_REMOTE => "Network drive",
                        DRIVE_CDROM => "CD drive",
                        _ => "Local disk",
                    };
                    let kind = if label.is_empty() { kind.into() } else { format!("{kind} ({label})") };
                    Row { name: path.clone(), path, is_dir: true, size: Some(total).filter(|t| *t > 0), kind, ..Default::default() }
                })
                .collect()
        }
    }

    /// Encrypts a password so that only this Windows account can read it.
    pub fn protect(text: &str) -> Option<String> {
        let mut data = text.as_bytes().to_vec();
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_mut_ptr() };
        // SAFETY: the output is copied by its own length and then freed.
        unsafe {
            let mut out: CRYPT_INTEGER_BLOB = std::mem::zeroed();
            if CryptProtectData(&input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) == 0 {
                return None;
            }
            let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize);
            let hex = bytes.iter().map(|b| format!("{b:02x}")).collect();
            LocalFree(out.pbData.cast());
            Some(hex)
        }
    }

    pub fn unprotect(hex: &str) -> Option<String> {
        let mut data: Vec<u8> =
            (0..hex.len() / 2).map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()).collect::<Option<_>>()?;
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_mut_ptr() };
        // SAFETY: as above.
        unsafe {
            let mut out: CRYPT_INTEGER_BLOB = std::mem::zeroed();
            if CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) == 0 {
                return None;
            }
            let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            LocalFree(out.pbData.cast());
            String::from_utf8(bytes).ok()
        }
    }

    pub fn set_value(key: &str, name: &str, value: &str) -> bool {
        let (key, name, value) = (wide(OsStr::new(key)), wide(OsStr::new(name)), wide(OsStr::new(value)));
        // SAFETY: zero-terminated strings, and the size in bytes of the value.
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            ) == 0
        }
    }
    pub fn get_value(key: &str, name: &str) -> Option<String> {
        let (key, name) = (wide(OsStr::new(key)), wide(OsStr::new(name)));
        let mut buf = [0u16; 1024];
        let mut size = size_of_val(&buf) as u32;
        // SAFETY: the buffer is passed with its size.
        let ok = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            ) == 0
        };
        ok.then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
    }
    pub fn delete_key(key: &str) {
        let key = wide(OsStr::new(key));
        // SAFETY: a zero-terminated string.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
    }
    fn delete_value(key: &str, name: &str) {
        let (key, name) = (wide(OsStr::new(key)), wide(OsStr::new(name)));
        // SAFETY: zero-terminated strings.
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
    }

    pub const CLASS: &str = r"Software\Classes\RustRAR.Archive";
    const VERBS: [(&str, &str, &str); 3] = [
        ("RustRAR.Here", "Extract here", "extract --smart \"%1\""),
        ("RustRAR.To", "Extract to a folder...", "extract \"%1\""),
        ("RustRAR.Test", "Test archive", "test \"%1\""),
    ];
    const FILE_VERBS: [(&str, &str, &str); 2] = [
        ("RustRAR.Add", "Add to archive...", "add \"%1\""),
        ("RustRAR.AddNow", "Add to archive without asking", "add --now \"%1\""),
    ];

    pub fn is_associated(extension: &str) -> bool {
        get_value(&format!(r"Software\Classes\.{extension}"), "").as_deref() == Some("RustRAR.Archive")
    }

    /// Registers or removes RustRAR as the program for a kind of file, for this user only.
    pub fn associate(extension: &str, on: bool) -> bool {
        let key = format!(r"Software\Classes\.{extension}");
        if on {
            if !is_associated(extension) {
                if let Some(before) = get_value(&key, "") {
                    set_value(&key, "RustRAR.Before", &before);
                }
            }
            register_class()
                && set_value(&key, "", "RustRAR.Archive")
                && set_value(&format!(r"{key}\OpenWithProgids"), "RustRAR.Archive", "")
        } else {
            if is_associated(extension) {
                match get_value(&key, "RustRAR.Before") {
                    Some(before) => {
                        set_value(&key, "", &before);
                    }
                    None => delete_value(&key, ""),
                }
            }
            delete_value(&key, "RustRAR.Before");
            delete_value(&format!(r"{key}\OpenWithProgids"), "RustRAR.Archive");
            true
        }
    }

    fn program() -> String {
        std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()
    }

    fn register_class() -> bool {
        let exe = program();
        set_value(CLASS, "", "Archive")
            && set_value(&format!(r"{CLASS}\DefaultIcon"), "", &format!("\"{exe}\",0"))
            && set_value(&format!(r"{CLASS}\shell\open\command"), "", &format!("\"{exe}\" \"%1\""))
    }

    pub fn has_context_menu() -> bool {
        get_value(r"Software\Classes\*\shell\RustRAR.Add", "").is_some()
    }

    /// Adds or removes the entries in Explorer's menu.
    pub fn set_context_menu(on: bool) -> bool {
        let exe = program();
        let mut ok = true;
        let mut each = |place: &str, verbs: &[(&str, &str, &str)]| {
            for (id, title, arguments) in verbs {
                let key = format!(r"{place}\shell\{id}");
                if on {
                    ok &= set_value(&key, "", title)
                        && set_value(&key, "Icon", &format!("\"{exe}\",0"))
                        // Without this the entry is missing when more than 15 files are selected.
                        && set_value(&key, "MultiSelectModel", "Player")
                        && set_value(&format!(r"{key}\command"), "", &format!("\"{exe}\" {arguments}"));
                } else {
                    delete_key(&key);
                }
            }
        };
        each(r"Software\Classes\*", &FILE_VERBS);
        each(r"Software\Classes\Directory", &FILE_VERBS);
        for extension in super::EXTENSIONS {
            each(&format!(r"Software\Classes\SystemFileAssociations\.{extension}"), &VERBS);
        }
        ok
    }

    /// Tells Explorer to look at the associations again.
    pub fn associations_changed() {
        // SAFETY: this event takes no items.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
    }

    pub fn confirm(title: &str, text: &str) -> bool {
        let (title, text) = (wide(OsStr::new(title)), wide(OsStr::new(text)));
        // SAFETY: zero-terminated strings.
        unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), MB_YESNO | MB_ICONQUESTION) == IDYES }
    }

    pub fn message(title: &str, text: &str) {
        let (title, text) = (wide(OsStr::new(title)), wide(OsStr::new(text)));
        // SAFETY: zero-terminated strings.
        unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
    }
}

#[cfg(windows)]
pub use windows::*;

#[cfg(not(windows))]
mod other {
    use super::*;
    pub fn icon(_: &str, _: bool) -> Option<(usize, Vec<u8>)> {
        None
    }
    pub fn open(path: &Path) -> std::io::Result<()> {
        let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        std::process::Command::new(program).arg(path).spawn().map(|_| ())
    }
    /// The home folder, the disks the desktop mounted, and the root of it all.
    pub fn drives() -> Vec<Row> {
        let place = |name: String, path: &Path, kind: &str| {
            Row { name, path: path.display().to_string(), is_dir: true, kind: kind.into(), ..Default::default() }
        };
        let mut rows = Vec::new();
        if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
            rows.push(place("Home".into(), &home, "Home folder"));
        }
        let user = std::env::var("USER").unwrap_or_default();
        for base in [format!("/media/{user}"), format!("/run/media/{user}"), "/mnt".into()] {
            let mut found: Vec<_> = std::fs::read_dir(&base).into_iter().flatten().flatten().map(|e| e.path()).collect();
            found.sort();
            for path in found.into_iter().filter(|p| p.is_dir() && p.to_str().is_some()) {
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                rows.push(place(name, &path, "Disk"));
            }
        }
        rows.push(place("/".into(), Path::new("/"), "Whole system"));
        rows
    }
    /// Without a system service for it, passwords aren't saved.
    pub fn protect(_: &str) -> Option<String> {
        None
    }
    pub fn unprotect(_: &str) -> Option<String> {
        None
    }
    pub fn is_associated(_: &str) -> bool {
        false
    }
    pub fn associate(_: &str, _: bool) -> bool {
        false
    }
    pub fn has_context_menu() -> bool {
        false
    }
    pub fn set_context_menu(_: bool) -> bool {
        false
    }
    pub fn associations_changed() {}
    /// Shown with the desktop's own dialog tool where there is one, as there may be no terminal.
    pub fn message(title: &str, text: &str) {
        eprintln!("{title}: {text}");
        let shown = std::process::Command::new("zenity").args(["--error", "--no-markup", "--title", title, "--text", text]).status();
        // Only when zenity isn't there: closed with its X, it would show the message twice.
        if shown.is_err() {
            let _ = std::process::Command::new("kdialog").args(["--title", title, "--error", text]).status();
        }
    }
}
#[cfg(not(windows))]
pub use other::*;

/// Kinds of files RustRAR can be the program for.
pub const EXTENSIONS: [&str; 22] = [
    "rar", "zip", "7z", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst", "lz4", "lz", "z", "cab", "arj",
    "lzh", "lha", "iso", "zipx", "uue",
];

/// Runs a test against a registry key of its own instead of the user's settings.
#[cfg(all(test, windows))]
pub fn with_test_registry(test: impl FnOnce() + std::panic::UnwindSafe) {
    use windows_sys::Win32::System::Registry::*;
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let name: Vec<u16> = format!("Software\\RustRAR-test-{}\0", std::process::id()).encode_utf16().collect();
    // SAFETY: the key is created before use, and the redirection ends before it is deleted.
    unsafe {
        let mut key = std::ptr::null_mut();
        assert_eq!(RegCreateKeyW(HKEY_CURRENT_USER, name.as_ptr(), &mut key), 0);
        assert_eq!(RegOverridePredefKey(HKEY_CURRENT_USER, key), 0);
        let result = std::panic::catch_unwind(test);
        RegOverridePredefKey(HKEY_CURRENT_USER, std::ptr::null_mut());
        RegCloseKey(key);
        RegDeleteTreeW(HKEY_CURRENT_USER, name.as_ptr());
        result.unwrap();
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn registration_can_be_undone() {
        super::with_test_registry(|| {
                assert!(!super::is_associated("zip") && !super::has_context_menu());
                assert!(super::set_value(r"Software\Classes\.zip", "", "Other.Program"));
                assert!(super::associate("zip", true) && super::associate("zip", true) && super::associate("7z", true));
                assert!(super::is_associated("zip") && super::is_associated("7z"));
                assert!(super::set_context_menu(true) && super::has_context_menu());
                super::associate("zip", false);
                super::associate("7z", false);
                super::set_context_menu(false);
                assert_eq!(super::get_value(r"Software\Classes\.zip", "").as_deref(), Some("Other.Program"));
                assert_eq!(super::get_value(r"Software\Classes\.7z", ""), None);
                assert!(!super::has_context_menu());
        });
    }
    #[test]
    fn passwords_survive_encryption() {
        let secret = super::protect("pässword").unwrap();
        assert!(!secret.contains("ssword"));
        assert_eq!(super::unprotect(&secret).as_deref(), Some("pässword"));
        assert_eq!(super::unprotect("zz"), None);
    }
    #[test]
    fn icons() {
        let (size, pixels) = super::icon("a.txt", false).unwrap();
        assert_eq!(pixels.len(), size * size * 4);
        assert!(pixels.as_chunks::<4>().0.iter().any(|p| p[3] == 255));
    }
}
