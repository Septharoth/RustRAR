//! Files on the clipboard, and dragged to other programs.

#[cfg(any(windows, test))]
use std::path::PathBuf;

/// The list of files as Explorer passes it around: a header, then names that end in zeros.
#[cfg(any(windows, test))]
fn drop_list(paths: &[PathBuf]) -> Vec<u8> {
    // DROPFILES: offset of the names, a point, a flag, and whether they are UTF-16.
    let mut out: Vec<u8> = [20u32, 0, 0, 0, 1].iter().flat_map(|n| n.to_le_bytes()).collect();
    for p in paths {
        let name = p.display().to_string();
        out.extend(name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
    }
    out.extend([0, 0]);
    out
}

#[cfg(windows)]
mod windows_impl {
    use std::cell::RefCell;
    use std::path::PathBuf;

    use windows::Win32::Foundation::*;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Memory::*;
    use windows::Win32::System::Ole::*;
    use windows::Win32::System::SystemServices::*;
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{BOOL, HRESULT, HSTRING, implement};
    use windows_core::ComObject;
    use windows_sys::Win32::System::DataExchange as clipboard;

    use super::drop_list;

    fn global(data: &[u8]) -> Option<HGLOBAL> {
        // SAFETY: the block has the size of the data.
        unsafe {
            let block = GlobalAlloc(GMEM_MOVEABLE, data.len()).ok()?;
            let to = GlobalLock(block);
            if to.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), to.cast(), data.len());
            let _ = GlobalUnlock(block);
            Some(block)
        }
    }

    pub fn copy(paths: &[PathBuf]) -> bool {
        // SAFETY: the system owns the block once the clipboard has it.
        unsafe {
            if clipboard::OpenClipboard(std::ptr::null_mut()) == 0 {
                return false;
            }
            clipboard::EmptyClipboard();
            let done = global(&drop_list(paths))
                .is_some_and(|block| !clipboard::SetClipboardData(CF_HDROP.0 as u32, block.0).is_null());
            clipboard::CloseClipboard();
            done
        }
    }

    fn names_in(list: HDROP) -> Vec<PathBuf> {
        // SAFETY: names are read with their own length.
        unsafe {
            (0..DragQueryFileW(list, u32::MAX, None))
                .map(|i| {
                    let mut name = vec![0u16; DragQueryFileW(list, i, None) as usize + 1];
                    let n = DragQueryFileW(list, i, Some(&mut name)) as usize;
                    String::from_utf16_lossy(&name[..n]).into()
                })
                .collect()
        }
    }

    pub fn paste() -> Vec<PathBuf> {
        // SAFETY: names are read with their own length while the clipboard is open.
        unsafe {
            if clipboard::OpenClipboard(std::ptr::null_mut()) == 0 {
                return Vec::new();
            }
            let list = HDROP(clipboard::GetClipboardData(CF_HDROP.0 as u32));
            let out = if list.is_invalid() { Vec::new() } else { names_in(list) };
            clipboard::CloseClipboard();
            out
        }
    }

    /// Whether Ctrl+V is held. egui says nothing about it when the clipboard has files.
    pub fn paste_keys() -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL};
        // SAFETY: plain queries.
        unsafe { GetKeyState(VK_CONTROL as i32) < 0 && GetKeyState(b'V' as i32) < 0 }
    }

    /// Called once the files are dropped and before the target looks at them. False cancels.
    type OnDrop<'a> = Box<dyn FnOnce() -> bool + 'a>;

    #[implement(IDropSource)]
    struct DropSource {
        on_drop: RefCell<Option<OnDrop<'static>>>,
    }

    impl IDropSource_Impl for DropSource_Impl {
        fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
            if escape.as_bool() || keys.contains(MK_RBUTTON) {
                return DRAGDROP_S_CANCEL;
            }
            if keys.contains(MK_LBUTTON) {
                return S_OK;
            }
            let ready = self.on_drop.borrow_mut().take().is_none_or(|f| f());
            if ready { DRAGDROP_S_DROP } else { DRAGDROP_S_CANCEL }
        }
        fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }

    fn data_object(paths: &[PathBuf]) -> windows::core::Result<IDataObject> {
        // SAFETY: the medium's block goes to the data object.
        unsafe {
            let data: IDataObject = SHCreateDataObject(None, None, None)?;
            let format = file_format();
            let block = global(&drop_list(paths)).ok_or(E_OUTOFMEMORY)?;
            let medium = STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: block },
                pUnkForRelease: std::mem::ManuallyDrop::new(None),
            };
            data.SetData(&format, &medium, true)?;
            Ok(data)
        }
    }

    fn file_format() -> FORMATETC {
        FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        }
    }

    /// Lets the user drag these files until the button is released. They need not exist before
    /// `on_drop`, which isn't called when the drag ends over this program's own window.
    pub fn drag(paths: &[PathBuf], may_move: bool, on_drop: impl FnOnce() -> bool) {
        let dropped = move || {
            // SAFETY: plain queries.
            let own = unsafe {
                let mut at = POINT::default();
                let _ = GetCursorPos(&mut at);
                let mut process = 0;
                GetWindowThreadProcessId(WindowFromPoint(at), Some(&mut process));
                process == std::process::id()
            };
            !own && on_drop()
        };
        let boxed: OnDrop<'_> = Box::new(dropped);
        // SAFETY: the drop source is used only inside DoDragDrop below, and the closure is
        // taken out of it before this function returns.
        let boxed: OnDrop<'static> = unsafe { std::mem::transmute(boxed) };
        let source = ComObject::new(DropSource { on_drop: RefCell::new(Some(boxed)) });
        // SAFETY: COM is initialised by the window; the medium's block goes to the data object.
        unsafe {
            let window = GetActiveWindowOrNull();
            let run = || -> windows::core::Result<()> {
                let data = data_object(paths)?;
                let allowed = if may_move { DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK } else { DROPEFFECT_COPY };
                let mut effect = DROPEFFECT_NONE;
                let _ = DoDragDrop(&data, &source.to_interface::<IDropSource>(), allowed, &mut effect);
                Ok(())
            };
            let _ = run();
            source.on_drop.borrow_mut().take();
            // The window never saw the button come up.
            if !window.is_invalid() {
                let _ = PostMessageW(Some(window), WM_LBUTTONUP, WPARAM(0), LPARAM(-1));
            }
        }
    }

    #[allow(non_snake_case)]
    fn GetActiveWindowOrNull() -> HWND {
        // SAFETY: a plain query.
        HWND(unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow() })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn other_programs_can_read_the_files() {
            let paths: Vec<PathBuf> = vec!["C:\\a b\\ü.txt".into(), "C:\\c".into()];
            // SAFETY: the medium is released after its list was read.
            unsafe {
                OleInitialize(None).unwrap();
                let mut medium = data_object(&paths).unwrap().GetData(&file_format()).unwrap();
                assert_eq!(names_in(HDROP(medium.u.hGlobal.0)), paths);
                ReleaseStgMedium(&mut medium);
            }
        }

        #[test]
        fn files_are_made_when_the_button_is_released() {
            use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
            static CALLS: AtomicU32 = AtomicU32::new(0);
            let source = |result: bool| {
                let f: OnDrop<'static> = Box::new(move || {
                    CALLS.fetch_add(1, Relaxed);
                    result
                });
                ComObject::new(DropSource { on_drop: RefCell::new(Some(f)) }).to_interface::<IDropSource>()
            };
            // SAFETY: calls on live objects.
            unsafe {
                let s = source(true);
                assert_eq!(s.QueryContinueDrag(false, MK_LBUTTON), S_OK);
                assert_eq!(CALLS.load(Relaxed), 0);
                assert_eq!(s.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)), DRAGDROP_S_DROP);
                assert_eq!(CALLS.load(Relaxed), 1);
                assert_eq!(source(false).QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)), DRAGDROP_S_CANCEL);
                assert_eq!(source(true).QueryContinueDrag(true, MK_LBUTTON), DRAGDROP_S_CANCEL);
            }
            assert_eq!(CALLS.load(Relaxed), 2);
        }
    }

    /// Explorer's own progress window. It has a thread of its own, so it works while a drag
    /// keeps ours busy.
    pub struct Progress(Option<IProgressDialog>);

    impl Progress {
        pub fn new(title: &str) -> Self {
            // SAFETY: COM is initialised by the window.
            unsafe {
                let dialog: Option<IProgressDialog> = CoCreateInstance(&CLSID_ProgressDialog, None, CLSCTX_INPROC_SERVER).ok();
                if let Some(d) = &dialog {
                    let _ = d.SetTitle(&HSTRING::from(title));
                    let _ = d.StartProgressDialog(None, None, PROGDLG_AUTOTIME | PROGDLG_NOMINIMIZE, None);
                }
                Progress(dialog)
            }
        }
        /// Returns false if the user wants to stop.
        pub fn update(&self, name: &str, done: u64, total: u64) -> bool {
            let Some(d) = &self.0 else { return true };
            // SAFETY: plain calls on a live object.
            unsafe {
                let _ = d.SetLine(1, &HSTRING::from(name), true, None);
                let _ = d.SetProgress64(done, total.max(1));
                !d.HasUserCancelled().as_bool()
            }
        }
    }

    impl Drop for Progress {
        fn drop(&mut self) {
            if let Some(d) = &self.0 {
                // SAFETY: a live object.
                let _ = unsafe { d.StopProgressDialog() };
            }
        }
    }
}
#[cfg(windows)]
pub use windows_impl::*;

#[cfg(all(unix, not(target_os = "macos")))]
mod other {
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};

    /// The clipboard serves what was copied for as long as the program runs, so it is kept.
    fn clipboard() -> Option<std::sync::MutexGuard<'static, arboard::Clipboard>> {
        static CLIPBOARD: OnceLock<Option<Mutex<arboard::Clipboard>>> = OnceLock::new();
        CLIPBOARD.get_or_init(|| arboard::Clipboard::new().ok().map(Mutex::new)).as_ref()?.lock().ok()
    }
    pub fn copy(paths: &[PathBuf]) -> bool {
        clipboard().is_some_and(|mut c| c.set().file_list(paths).is_ok())
    }
    pub fn paste() -> Vec<PathBuf> {
        clipboard().and_then(|mut c| c.get().file_list().ok()).unwrap_or_default()
    }
    /// egui tells about Ctrl+V itself here.
    pub fn paste_keys() -> bool {
        false
    }
    pub fn drag(_: &[PathBuf], _: bool, _: impl FnOnce() -> bool) {}
    pub struct Progress;
    impl Progress {
        pub fn new(_: &str) -> Self {
            Progress
        }
        pub fn update(&self, _: &str, _: u64, _: u64) -> bool {
            true
        }
    }
}
#[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
mod other {
    use std::path::PathBuf;
    pub fn copy(_: &[PathBuf]) -> bool {
        false
    }
    pub fn paste() -> Vec<PathBuf> {
        Vec::new()
    }
    pub fn paste_keys() -> bool {
        false
    }
    pub fn drag(_: &[PathBuf], _: bool, _: impl FnOnce() -> bool) {}
    pub struct Progress;
    impl Progress {
        pub fn new(_: &str) -> Self {
            Progress
        }
        pub fn update(&self, _: &str, _: u64, _: u64) -> bool {
            true
        }
    }
}
#[cfg(not(windows))]
pub use other::*;

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a desktop to talk to, so it does nothing without one.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn files_round_trip_through_the_clipboard() {
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return;
        }
        // Only files that exist can be offered.
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<PathBuf> = ["one file.txt", "two"].iter().map(|n| dir.path().canonicalize().unwrap().join(n)).collect();
        for p in &paths {
            std::fs::write(p, "x").unwrap();
        }
        assert!(copy(&paths));
        assert_eq!(paste(), paths);
    }

    #[test]
    fn lists_of_files() {
        let list = drop_list(&["a".into(), "bc".into()]);
        assert_eq!(list.len(), 20 + 4 + 6 + 2);
        assert_eq!(&list[20..], b"a\0\0\0b\0c\0\0\0\0\0");
    }
}
