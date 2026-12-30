#![windows_subsystem = "windows"]
//! Self-extracting module with a window, made of the system's own controls to stay small.

mod job;

#[cfg(not(windows))]
#[path = "console.rs"]
mod console;

#[cfg(not(windows))]
fn main() {
    console::main();
}

#[cfg(windows)]
fn main() {
    window::main();
}

#[cfg(windows)]
mod window {
    use std::cell::{Cell, OnceCell, RefCell};
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};

    use rustrar_core::{Control, Error, Host, OverwriteAnswer, OverwriteQuery, PasswordQuery, Result, time};
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::System::Com::*;
    use windows_sys::Win32::System::LibraryLoader::*;
    use windows_sys::Win32::System::SystemServices::*;
    use windows_sys::Win32::UI::Controls::*;
    use windows_sys::Win32::UI::HiDpi::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    use windows_sys::Win32::UI::Shell::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    use crate::job::{Job, Switches};

    /// The worker asks whether to overwrite; answered before the message returns.
    const ASK_OVERWRITE: u32 = WM_APP;
    const ASK_PASSWORD: u32 = WM_APP + 1;
    const DONE: u32 = WM_APP + 2;

    // Ids of controls. 1 and 2 are what Enter and Escape press.
    const OK: i32 = IDOK;
    const CANCEL: i32 = IDCANCEL;
    const BROWSE: i32 = 10;

    #[derive(Clone, Copy, PartialEq)]
    enum Stage {
        License,
        Start,
        Working,
        Password,
    }

    struct Ui {
        window: HWND,
        text: HWND,
        label: HWND,
        path: HWND,
        browse: HWND,
        password: HWND,
        progress: HWND,
        ok: HWND,
        cancel: HWND,
        stage: Cell<Stage>,
        job: Arc<Job>,
        control: Arc<Control>,
        reply: RefCell<Option<Sender<Option<String>>>>,
        outcome: Arc<Mutex<Option<Result<Vec<String>>>>>,
        dest: RefCell<PathBuf>,
        code: Cell<i32>,
    }

    thread_local! {
        static UI: OnceCell<&'static Ui> = const { OnceCell::new() };
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn text_of(window: HWND) -> String {
        // SAFETY: the buffer has room for the length asked for and the final zero.
        unsafe {
            let mut buffer = vec![0u16; GetWindowTextLengthW(window) as usize + 1];
            let n = GetWindowTextW(window, buffer.as_mut_ptr(), buffer.len() as i32);
            String::from_utf16_lossy(&buffer[..n as usize])
        }
    }

    fn set_text(window: HWND, text: &str) {
        // SAFETY: the string is zero-terminated.
        unsafe { SetWindowTextW(window, wide(text).as_ptr()) };
    }

    fn message(owner: HWND, title: &str, text: &str, flags: u32) -> i32 {
        // SAFETY: the strings are zero-terminated.
        unsafe { MessageBoxW(owner, wide(text).as_ptr(), wide(title).as_ptr(), flags) }
    }

    /// The worker's side of the window.
    struct Messenger {
        window: isize,
        password: Mutex<Receiver<Option<String>>>,
    }

    impl Host for Messenger {
        fn ask_overwrite(&self, query: &OverwriteQuery<'_>) -> OverwriteAnswer {
            // SAFETY: SendMessage returns once the message is dealt with, so the query outlives it.
            let answer =
                unsafe { SendMessageW(self.window as HWND, ASK_OVERWRITE, 0, query as *const _ as LPARAM) };
            match answer as i32 {
                1 => OverwriteAnswer::Yes,
                2 => OverwriteAnswer::YesToAll,
                3 => OverwriteAnswer::No,
                4 => OverwriteAnswer::NoToAll,
                5 => OverwriteAnswer::RenameAll,
                _ => OverwriteAnswer::Cancel,
            }
        }
        fn ask_password(&self, query: &PasswordQuery<'_>) -> Option<String> {
            // SAFETY: plain values only.
            unsafe { PostMessageW(self.window as HWND, ASK_PASSWORD, query.retry as WPARAM, 0) };
            self.password.lock().unwrap().recv().ok().flatten()
        }
    }

    fn overwrite_dialog(owner: HWND, title: &str, q: &OverwriteQuery<'_>) -> i32 {
        let size = |s: Option<u64>| s.map_or("unknown size".into(), |s| format!("{s} bytes"));
        let text = format!(
            "{}\n\nExisting file: {}, {}\nNew file: {}, {}",
            q.path.display(),
            size(Some(q.existing_size)),
            time::long(q.existing_modified),
            size(q.new_size),
            time::long(q.new_modified),
        );
        let labels = ["Replace", "Replace all", "Skip", "Skip all", "Rename all", "Cancel"].map(wide);
        let buttons: Vec<TASKDIALOG_BUTTON> = labels
            .iter()
            .enumerate()
            .map(|(i, l)| TASKDIALOG_BUTTON { nButtonID: if i == 5 { IDCANCEL } else { 101 + i as i32 }, pszButtonText: l.as_ptr() })
            .collect();
        let (title, main, text) = (wide(title), wide("This file already exists"), wide(&text));
        // SAFETY: all strings and buttons live until the dialog returns.
        unsafe {
            let mut config: TASKDIALOGCONFIG = std::mem::zeroed();
            config.cbSize = size_of::<TASKDIALOGCONFIG>() as u32;
            config.hwndParent = owner;
            config.dwFlags = TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW | TDF_SIZE_TO_CONTENT;
            config.pszWindowTitle = title.as_ptr();
            config.pszMainInstruction = main.as_ptr();
            config.pszContent = text.as_ptr();
            config.cButtons = buttons.len() as u32;
            config.pButtons = buttons.as_ptr();
            config.nDefaultButton = 103;
            let mut pressed = 0;
            TaskDialogIndirect(&config, &mut pressed, null_mut(), null_mut());
            if pressed > 100 { pressed - 100 } else { 0 }
        }
    }

    fn browse(owner: HWND) -> Option<PathBuf> {
        let title = wide("Extract to");
        // SAFETY: the buffer has the size the function asks for, and the list is freed.
        unsafe {
            let mut info: BROWSEINFOW = std::mem::zeroed();
            info.hwndOwner = owner;
            info.lpszTitle = title.as_ptr();
            info.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
            let list = SHBrowseForFolderW(&info);
            if list.is_null() {
                return None;
            }
            let mut path = [0u16; 4096];
            let ok = SHGetPathFromIDListEx(list, path.as_mut_ptr(), path.len() as u32, 0);
            CoTaskMemFree(list as *const _);
            let end = path.iter().position(|c| *c == 0)?;
            (ok != 0).then(|| String::from_utf16_lossy(&path[..end]).into())
        }
    }

    impl Ui {
        fn show(&self, stage: Stage) {
            self.stage.set(stage);
            let c = &self.job.config;
            let show = |w: HWND, on: bool| {
                // SAFETY: our own window.
                unsafe { ShowWindow(w, if on { SW_SHOW } else { SW_HIDE }) };
            };
            let main = matches!(stage, Stage::Start | Stage::Working);
            show(self.path, main);
            show(self.browse, main);
            show(self.password, stage == Stage::Password);
            show(self.progress, stage == Stage::Working);
            // SAFETY: our own windows.
            unsafe {
                EnableWindow(self.path, (stage == Stage::Start) as i32);
                EnableWindow(self.browse, (stage == Stage::Start) as i32);
                EnableWindow(self.ok, (stage != Stage::Working) as i32);
            }
            let (text, label, ok, focus) = match stage {
                Stage::License => (c.license.as_str(), "", "Accept", self.ok),
                Stage::Start => (c.text.as_str(), "Destination folder", "Extract", self.path),
                Stage::Working => (c.text.as_str(), "", "Extract", self.cancel),
                Stage::Password => (c.text.as_str(), "Password", "OK", self.password),
            };
            let text = match text {
                "" => format!("Extract the files of {} to a folder of your choice.", self.job.program.file_name().unwrap_or_default().to_string_lossy()),
                t => t.replace("\r\n", "\n").replace('\n', "\r\n"),
            };
            set_text(self.text, &text);
            set_text(self.label, label);
            set_text(self.ok, ok);
            set_text(self.cancel, if stage == Stage::License { "Decline" } else { "Cancel" });
            // SAFETY: our own window.
            unsafe { SetFocus(focus) };
        }

        fn start(&self) {
            let dest = PathBuf::from(text_of(self.path).trim());
            if dest.as_os_str().is_empty() {
                return;
            }
            let dest = self.job.program.parent().unwrap_or(Path::new(".")).join(dest);
            *self.dest.borrow_mut() = dest.clone();
            self.show(Stage::Working);
            let (sender, receiver) = channel();
            *self.reply.borrow_mut() = Some(sender);
            let host = Messenger { window: self.window as isize, password: Mutex::new(receiver) };
            let (job, control, outcome) = (self.job.clone(), self.control.clone(), self.outcome.clone());
            // SAFETY: a timer of our own window.
            unsafe { SetTimer(self.window, 1, 80, None) };
            std::thread::spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    job.extract(&dest, &host, &control)
                        .map(|done| done.errors.into_iter().map(|(name, e)| format!("{name}: {e}")).collect())
                }));
                *outcome.lock().unwrap() =
                    Some(result.unwrap_or_else(|_| Err(Error::other("The archive could not be read"))));
                // SAFETY: plain values only.
                unsafe { PostMessageW(host.window as HWND, DONE, 0, 0) };
            });
        }

        fn progress(&self) {
            if self.stage.get() == Stage::Working {
                let part = (self.control.fraction() * 1000.0) as usize;
                // SAFETY: our own window.
                unsafe { SendMessageW(self.progress, PBM_SETPOS, part, 0) };
                set_text(self.label, &self.control.current());
            }
        }

        fn done(&self) {
            let title = self.job.title();
            let Some(result) = self.outcome.lock().unwrap().take() else { return };
            // SAFETY: a timer of our own window.
            unsafe { KillTimer(self.window, 1) };
            match result {
                Ok(errors) if errors.is_empty() => {
                    // SAFETY: our own window.
                    unsafe { ShowWindow(self.window, SW_HIDE) };
                    match self.job.finish(&self.dest.borrow()) {
                        Ok(code) => self.code.set(code),
                        Err(e) => {
                            message(null_mut(), &title, &e.to_string(), MB_ICONERROR);
                            self.code.set(2);
                        }
                    }
                }
                Err(Error::Cancelled) => self.code.set(255),
                Ok(errors) if errors.iter().any(|e| !denied(e)) => {
                    let more = if errors.len() > 12 { format!("\n... and {} more", errors.len() - 12) } else { String::new() };
                    let list = errors.iter().take(12).cloned().collect::<Vec<_>>().join("\n");
                    message(self.window, &title, &format!("Some files could not be extracted:\n\n{list}{more}"), MB_ICONWARNING);
                    self.code.set(3);
                }
                Err(e) if !denied(&e.to_string()) => {
                    message(self.window, &title, &e.to_string(), MB_ICONERROR);
                    self.code.set(2);
                }
                _ => {
                    let text = "You need administrator rights to write to this folder.\n\nContinue as administrator?";
                    // SAFETY: a plain query.
                    let admin = unsafe { IsUserAnAdmin() } != 0;
                    if !admin && message(self.window, &title, text, MB_ICONQUESTION | MB_YESNO) == IDYES {
                        if self.elevate() {
                            self.close();
                            return;
                        }
                    } else if admin {
                        message(self.window, &title, "Access to the folder is denied.", MB_ICONERROR);
                    }
                    if self.job.is_silent() {
                        self.code.set(5);
                    } else {
                        // Another folder may do.
                        return self.show(Stage::Start);
                    }
                }
            }
            self.close();
        }

        /// Starts this program again as administrator.
        fn elevate(&self) -> bool {
            // A backslash before the last quote would escape it.
            let dest = self.dest.borrow().display().to_string();
            let mut arguments = format!("-s \"-d{}\"", dest.trim_end_matches('\\'));
            match self.job.switches.overwrite {
                Some(true) => arguments += " -o+",
                Some(false) => arguments += " -o-",
                None => {}
            }
            let program = wide(&self.job.program.display().to_string());
            // SAFETY: the strings are zero-terminated.
            let result = unsafe {
                ShellExecuteW(self.window, wide("runas").as_ptr(), program.as_ptr(), wide(&arguments).as_ptr(), null(), SW_SHOWNORMAL)
            };
            result as usize > 32
        }

        fn close(&self) {
            // SAFETY: our own window.
            unsafe { DestroyWindow(self.window) };
        }

        fn command(&self, id: i32) {
            match (self.stage.get(), id) {
                (Stage::License, OK) if self.job.is_silent() || self.job.config.temporary => self.start(),
                (Stage::License, OK) => self.show(Stage::Start),
                (Stage::Start, OK) => self.start(),
                (Stage::Start, BROWSE) => {
                    if let Some(folder) = browse(self.window) {
                        set_text(self.path, &folder.display().to_string());
                    }
                }
                (Stage::Password, OK) => {
                    let password = text_of(self.password);
                    if !password.is_empty() {
                        self.answer(Some(password));
                    }
                }
                (Stage::Password, CANCEL) => {
                    self.control.cancel();
                    self.answer(None);
                }
                (Stage::Working, CANCEL) => self.control.cancel(),
                (_, CANCEL) => {
                    self.code.set(255);
                    self.close();
                }
                _ => {}
            }
        }

        fn answer(&self, password: Option<String>) {
            if let Some(reply) = &*self.reply.borrow() {
                let _ = reply.send(password);
            }
            set_text(self.password, "");
            self.show(Stage::Working);
        }
    }

    /// Whether an error's text is the system's "access denied".
    fn denied(text: &str) -> bool {
        text.contains("os error 5)")
    }

    unsafe extern "system" fn procedure(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        let ui = UI.with(|u| u.get().copied());
        // SAFETY: messages come with the parameters documented for them, and ours with those
        // that `Messenger` gives them.
        unsafe {
            match (msg, ui) {
                (WM_COMMAND, Some(ui)) if (w >> 16) as u32 == BN_CLICKED => ui.command((w & 0xffff) as i32),
                (WM_CLOSE, Some(ui)) => ui.command(CANCEL),
                (WM_TIMER, Some(ui)) => ui.progress(),
                (ASK_OVERWRITE, Some(ui)) => {
                    let query = &*(l as *const OverwriteQuery<'_>);
                    return overwrite_dialog(window, &ui.job.title(), query) as LRESULT;
                }
                (ASK_PASSWORD, Some(ui)) => {
                    ui.show(Stage::Password);
                    if w != 0 {
                        set_text(ui.label, "The password is incorrect. Try again");
                    }
                }
                (DONE, Some(ui)) => ui.done(),
                (WM_CTLCOLORSTATIC, _) => {
                    SetBkMode(w as HDC, TRANSPARENT as i32);
                    return GetSysColorBrush(COLOR_WINDOW) as LRESULT;
                }
                (WM_DESTROY, _) => PostQuitMessage(ui.map_or(0, |ui| ui.code.get())),
                _ => return DefWindowProcW(window, msg, w, l),
            }
        }
        0
    }

    pub fn main() {
        let job = Switches::parse(std::env::args().skip(1)).map_err(Error::other).and_then(Job::new);
        let job = match job {
            Ok(job) => Arc::new(job),
            Err(e) => {
                message(null_mut(), "Self-extracting archive", &e.to_string(), MB_ICONERROR);
                std::process::exit(2);
            }
        };
        std::process::exit(run(job));
    }

    fn run(job: Arc<Job>) -> i32 {
        // SAFETY: plain Win32 calls with zero-terminated strings; the windows live until the
        // message loop ends.
        unsafe {
            CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
            let instance = GetModuleHandleW(null());
            let class = wide("RustRarSfx");
            let icon = LoadIconW(instance, 1 as _);
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(procedure);
            wc.hInstance = instance;
            wc.hIcon = icon;
            wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
            wc.hbrBackground = GetSysColorBrush(COLOR_WINDOW);
            wc.lpszClassName = class.as_ptr();
            RegisterClassW(&wc);

            let dpi = GetDpiForSystem() as i32;
            let px = |n: i32| n * dpi / 96;
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
            let long = !job.config.text.is_empty() || !job.config.license.is_empty();
            let (width, height) = (500, if long { 380 } else { 210 });
            let mut rect = RECT { left: 0, top: 0, right: px(width), bottom: px(height) };
            AdjustWindowRectExForDpi(&mut rect, style, 0, 0, dpi as u32);
            let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
            let x = (GetSystemMetrics(SM_CXSCREEN) - w) / 2;
            let y = (GetSystemMetrics(SM_CYSCREEN) - h) / 2;
            let title = wide(&job.title());
            let window = CreateWindowExW(0, class.as_ptr(), title.as_ptr(), style, x, y, w, h, null_mut(), null_mut(), instance, null());

            let face = wide("Segoe UI");
            let font = CreateFontW(-px(12), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            let add = |class: &str, text: &str, style: u32, extended: u32, id: i32, [x, y, w, h]: [i32; 4]| {
                let (class, text) = (wide(class), wide(text));
                let style = style | WS_CHILD | WS_VISIBLE;
                let control = CreateWindowExW(
                    extended, class.as_ptr(), text.as_ptr(), style, px(x), px(y), px(w), px(h), window, id as _, instance, null(),
                );
                SendMessageW(control, WM_SETFONT, font as WPARAM, 1);
                control
            };
            let bottom = height - 42;
            let field = bottom - 74;
            let edit = WS_TABSTOP | ES_AUTOHSCROLL as u32;
            let read_only = (ES_MULTILINE | ES_READONLY) as u32 | if long { WS_VSCROLL | WS_TABSTOP } else { 0 };
            let ui = Box::leak(Box::new(Ui {
                window,
                text: add("EDIT", "", read_only, if long { WS_EX_CLIENTEDGE } else { 0 }, 20, [16, 16, width - 32, field - 48]),
                label: add("STATIC", "", SS_PATHELLIPSIS | SS_NOPREFIX, 0, 21, [16, field - 20, width - 32, 18]),
                path: add("EDIT", &job.dest.display().to_string(), edit, WS_EX_CLIENTEDGE, 22, [16, field, width - 122, 24]),
                browse: add("BUTTON", "Browse...", WS_TABSTOP, 0, BROWSE, [width - 98, field, 82, 24]),
                password: add("EDIT", "", edit | ES_PASSWORD as u32, WS_EX_CLIENTEDGE, 23, [16, field, width - 32, 24]),
                progress: add("msctls_progress32", "", 0, 0, 24, [16, field + 36, width - 32, 16]),
                ok: add("BUTTON", "Extract", WS_TABSTOP | BS_DEFPUSHBUTTON as u32, 0, OK, [width - 202, bottom, 88, 28]),
                cancel: add("BUTTON", "Cancel", WS_TABSTOP, 0, CANCEL, [width - 104, bottom, 88, 28]),
                stage: Cell::new(Stage::Start),
                control: Arc::new(Control::new()),
                reply: RefCell::new(None),
                outcome: Arc::default(),
                dest: RefCell::new(job.dest.clone()),
                code: Cell::new(0),
                job,
            }));
            SendMessageW(ui.progress, PBM_SETRANGE32, 0, 1000);
            UI.with(|u| {
                u.get_or_init(|| ui);
            });
            if ui.job.is_silent() || ui.job.config.temporary {
                // The license still has to be accepted, unless the person who started this said -s.
                if ui.job.switches.silent || ui.job.config.license.is_empty() {
                    ui.start();
                } else {
                    ui.show(Stage::License);
                }
            } else {
                ui.show(if ui.job.config.license.is_empty() { Stage::Start } else { Stage::License });
            }
            ShowWindow(window, SW_SHOW);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                if IsDialogMessageW(window, &msg) == 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            msg.wParam as i32
        }
    }
}
