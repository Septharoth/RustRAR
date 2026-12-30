//! The few things that differ between operating systems.

use std::fs::{File, FileTimes};
use std::io;
use std::path::Path;
use std::time::SystemTime;

pub const READ_ONLY: u32 = 0x1;
pub const HIDDEN: u32 = 0x2;
pub const SYSTEM: u32 = 0x4;
pub const DIRECTORY: u32 = 0x10;
pub const ARCHIVE: u32 = 0x20;
/// The attributes worth restoring. The rest describe how the file system stored the file.
#[cfg(windows)]
const RESTORABLE: u32 = READ_ONLY | HIDDEN | SYSTEM | ARCHIVE | 0x2000;

/// Restores times, then attributes: a read-only file wouldn't accept new times.
pub fn set_metadata(
    path: &Path,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    accessed: Option<SystemTime>,
    attributes: Option<u32>,
    mode: Option<u32>,
) -> io::Result<()> {
    if modified.is_some() || created.is_some() || accessed.is_some() {
        let mut times = FileTimes::new();
        if let Some(t) = modified {
            times = times.set_modified(t);
        }
        if let Some(t) = accessed {
            times = times.set_accessed(t);
        }
        #[cfg(windows)]
        if let Some(t) = created {
            use std::os::windows::fs::FileTimesExt;
            times = times.set_created(t);
        }
        open_for_times(path)?.set_times(times)?;
    }
    #[cfg(windows)]
    {
        let _ = mode;
        if let Some(a) = attributes {
            set_attributes(path, a & RESTORABLE)?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = (attributes, created);
        if let Some(m) = mode.filter(|m| m & 0o777 != 0) {
            // Never restore setuid, setgid or sticky from an archive, nor more than the user's
            // umask allows, as other unpackers do.
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(m & 0o777 & !umask()))?;
        }
    }
    Ok(())
}

/// The rights new files don't get, read once. Asking the system for it would change it for a
/// moment, which other threads could notice.
#[cfg(unix)]
pub(crate) fn umask() -> u32 {
    static UMASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *UMASK.get_or_init(|| {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let line = status.lines().find_map(|l| l.strip_prefix("Umask:"));
        line.and_then(|l| u32::from_str_radix(l.trim(), 8).ok()).unwrap_or(0o022)
    })
}

#[cfg(windows)]
fn open_for_times(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_WRITE_ATTRIBUTES, and FILE_FLAG_BACKUP_SEMANTICS so folders open too.
    std::fs::OpenOptions::new().access_mode(0x100).custom_flags(0x0200_0000).open(path)
}
#[cfg(not(windows))]
fn open_for_times(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(windows)]
pub fn set_attributes(path: &Path, attributes: u32) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;
    let wide = wide(path.as_os_str());
    // 0x80 (NORMAL) is only valid alone, and 0 means "don't change".
    let attributes = if attributes == 0 { 0x80 } else { attributes };
    if unsafe { SetFileAttributesW(wide.as_ptr(), attributes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
#[cfg(not(windows))]
pub fn set_attributes(_path: &Path, _attributes: u32) -> io::Result<()> {
    Ok(())
}

/// Windows attributes and Unix mode of a file.
pub fn attributes(meta: &std::fs::Metadata) -> (Option<u32>, Option<u32>) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (Some(meta.file_attributes()), None)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (None, Some(meta.mode()))
    }
}

#[cfg(windows)]
pub fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.encode_wide().chain([0]).collect()
}

/// Makes a file writable so it can be replaced. Never through a link: that would change the
/// file it points to.
pub fn clear_read_only(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return };
    if meta.file_type().is_symlink() {
        return;
    }
    let mut permissions = meta.permissions();
    if permissions.readonly() {
        // `set_readonly(false)` would make it writable for everybody on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            permissions.set_mode(permissions.mode() | 0o200);
        }
        #[cfg(not(unix))]
        {
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
        }
        let _ = std::fs::set_permissions(path, permissions);
    }
}

/// The "downloaded from the internet" mark. Passing it on lets SmartScreen and Office
/// Protected View keep working for files that came out of a downloaded archive.
pub fn read_web_mark(path: &Path) -> Option<Vec<u8>> {
    if !cfg!(windows) {
        return None;
    }
    let mut name = path.as_os_str().to_owned();
    name.push(":Zone.Identifier");
    let data = std::fs::read(name).ok()?;
    let text = String::from_utf8_lossy(&data);
    let zone = text.lines().find_map(|l| l.trim().strip_prefix("ZoneId="))?.trim().parse::<u32>().ok()?;
    // Only the zone: the URLs would tell anyone who gets the file where it came from.
    (zone >= 3).then(|| format!("[ZoneTransfer]\r\nZoneId={zone}\r\n").into_bytes())
}

pub fn write_web_mark(path: &Path, mark: &[u8]) {
    let mut name = path.as_os_str().to_owned();
    name.push(":Zone.Identifier");
    let _ = std::fs::write(name, mark);
}

pub fn free_space(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let existing = path.ancestors().find(|p| p.is_dir())?;
        let mut free = 0u64;
        let wide = wide(existing.as_os_str());
        let ok = unsafe {
            GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut())
        };
        (ok != 0).then_some(free)
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let existing = path.ancestors().find(|p| p.is_dir())?;
        let name = std::ffi::CString::new(existing.as_os_str().as_bytes()).ok()?;
        // SAFETY: a zero-terminated name and a buffer of the right type.
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(name.as_ptr(), &mut stats) } != 0 {
            return None;
        }
        Some(stats.f_bavail as u64 * stats.f_frsize as u64)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = path;
        None
    }
}

/// Gives a new file its full size at once, so that a full disk shows before writing and the file
/// isn't scattered. Where the system can't reserve the space, the size is only set.
pub fn reserve(file: &File, size: u64) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let Ok(length) = libc::off_t::try_from(size) else { return file.set_len(size) };
        // Not posix_fallocate: where the disk can't reserve, it writes every block itself instead.
        // SAFETY: an open file and a length that fits.
        if unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, length) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS)) {
            return Err(error);
        }
    }
    file.set_len(size)
}

/// Memory that can be used without swapping.
pub fn free_memory() -> u64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
            return status.ullAvailPhys;
        }
    }
    #[cfg(target_os = "linux")]
    if let Ok(info) = std::fs::read_to_string("/proc/meminfo") {
        let line = info.lines().find_map(|l| l.strip_prefix("MemAvailable:"));
        if let Some(kb) = line.and_then(|l| l.split_whitespace().next()?.parse::<u64>().ok()) {
            return kb * 1024;
        }
    }
    4 << 30
}

/// Decodes text in the DOS code page of this system, which is what old archivers wrote.
pub fn decode_oem(bytes: &[u8]) -> String {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::{CP_OEMCP, MultiByteToWideChar};
        if bytes.is_empty() {
            return String::new();
        }
        let mut out = vec![0u16; bytes.len() * 2];
        let n = unsafe {
            MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), bytes.len() as i32, out.as_mut_ptr(), out.len() as i32)
        };
        if n > 0 {
            return String::from_utf16_lossy(&out[..n as usize]);
        }
    }
    encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned()
}

/// RustRAR's own folder for temporary files, which only this user can enter. On Unix the
/// temporary folder is shared by all users, so this one is made with rights 0700 and checked.
pub fn private_temp() -> io::Result<std::path::PathBuf> {
    #[cfg(unix)]
    {
        // SAFETY: getuid has no preconditions and can't fail.
        let uid = unsafe { libc::getuid() };
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from);
        let folder = match runtime.filter(|p| p.is_absolute() && p.is_dir()) {
            Some(base) => base.join("RustRAR"),
            None => std::env::temp_dir().join(format!("RustRAR-{uid}")),
        };
        private_folder(folder, uid)
    }
    #[cfg(not(unix))]
    Ok(std::env::temp_dir().join("RustRAR"))
}

/// Makes `folder` with rights 0700, or accepts it if it is already exactly that.
#[cfg(unix)]
fn private_folder(folder: std::path::PathBuf, uid: u32) -> io::Result<std::path::PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match std::fs::DirBuilder::new().mode(0o700).create(&folder) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let meta = std::fs::symlink_metadata(&folder)?;
    if !meta.is_dir() || meta.uid() != uid || meta.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other(format!("{} isn't a private folder of this user", folder.display())));
    }
    Ok(folder)
}

/// Creates a file that must not exist yet, so that nothing is written through a link or over a
/// file that happens to have the name.
pub fn create_new(path: &Path) -> io::Result<File> {
    File::options().write(true).create_new(true).open(path)
}

/// A name for a temporary file next to `path`, which nothing else uses.
pub fn temp_beside(path: &Path) -> std::path::PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{:08x}.tmp", rand::random::<u32>()));
    path.with_file_name(name)
}

/// Moves a finished file over the old one in a single step.
pub fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    clear_read_only(to);
    std::fs::rename(from, to)
}

pub fn symlink(target: &str, link: &Path, dir: bool) -> io::Result<()> {
    #[cfg(windows)]
    {
        let target = target.replace('/', "\\");
        if dir {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
    #[cfg(unix)]
    {
        let _ = dir;
        std::os::unix::fs::symlink(target, link)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn free_space_and_reserving_it() {
        let dir = tempfile::tempdir().unwrap();
        assert!(free_space(&dir.path().join("not/yet")).is_some_and(|f| f > 0));
        let path = dir.path().join("big");
        let file = File::create(&path).unwrap();
        reserve(&file, 3 << 20).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 3 << 20);
    }

    #[test]
    fn the_temporary_folder_is_private() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let uid = std::fs::metadata(dir.path()).unwrap().uid();
        let made = private_folder(dir.path().join("mine"), uid).unwrap();
        assert_eq!(std::fs::metadata(&made).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(private_folder(made.clone(), uid).is_ok(), "accepted again");
        let open = dir.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_folder(open, uid).is_err(), "a folder others can enter");
        std::os::unix::fs::symlink(&made, dir.path().join("link")).unwrap();
        assert!(private_folder(dir.path().join("link"), uid).is_err(), "a link");
        assert!(private_folder(dir.path().join("other"), uid + 1).is_err(), "someone else's");
    }

    #[test]
    fn read_only_is_cleared_for_the_owner_only_and_never_through_links() {
        let dir = tempfile::tempdir().unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
        clear_read_only(&file);
        assert_eq!(mode(&file), 0o644);

        let kept = dir.path().join("kept");
        std::fs::write(&kept, "x").unwrap();
        std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o444)).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&kept, &link).unwrap();
        clear_read_only(&link);
        assert_eq!(mode(&kept), 0o444);
    }
}
