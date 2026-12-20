//! Registers local folder windows for the shell's "Show in folder" request.

#![expect(
    unsafe_code,
    reason = "IShellWindows and Shell PIDLs require Win32 COM"
)]

use std::{
    collections::HashMap,
    ffi::{OsString, c_void},
    io::Read as _,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

use windows::{
    Win32::{
        Foundation::{
            E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_POINTER, HANDLE, HWND, SHANDLE_PTR,
            VARIANT_BOOL, VARIANT_TRUE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Storage::FileSystem::{
            FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_TYPE_PIPE,
            FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
            GetDriveTypeW, GetFileType,
        },
        System::{
            Com::{
                CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, IBindCtx, IDispatch, IDispatch_Impl,
                IServiceProvider, IServiceProvider_Impl,
            },
            Console::{GetStdHandle, STD_INPUT_HANDLE},
            Ole::IOleWindow_Impl,
            Threading::{
                CreateEventW, INFINITE, OpenProcess, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, SetEvent,
            },
            Variant::{InitVariantFromBuffer, VARIANT},
        },
        UI::{
            Shell::{
                Common::ITEMIDLIST, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads,
                FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Videos, ILCombine, ILGetSize, IShellBrowser,
                IShellBrowser_Impl, IShellView, IShellView_Impl, IShellWindows, IWebBrowser_Impl,
                IWebBrowser2, IWebBrowser2_Impl, IWebBrowserApp_Impl, KF_FLAG_DEFAULT,
                SHGetDesktopFolder, SHGetKnownFolderPath, SHGetNameFromIDList, SHParseDisplayName,
                SIGDN_FILESYSPATH, SVSI_SELECT, SWC_BROWSER, ShellWindows,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, DispatchMessageW, GW_HWNDNEXT, GetForegroundWindow,
                GetTopWindow, GetWindow, GetWindowThreadProcessId, IsWindow, MSG,
                MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW,
                QS_ALLINPUT, TranslateMessage, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
    core::{BOOL, BSTR, GUID, Interface as _, PCWSTR, PWSTR, Result, implement},
};

/// Registers explicit fixture folders or the user's known and pinned folders.
/// The supervising desktop owns the input pipe.
pub fn run_download_reveal_resident(
    folders: impl IntoIterator<Item = PathBuf>,
    session_directory: Option<&Path>,
    pinned_folders: impl Fn() -> Option<Vec<PathBuf>>,
) -> Result<()> {
    let input = unsafe { GetStdHandle(STD_INPUT_HANDLE)? };
    if unsafe { GetFileType(input) } != FILE_TYPE_PIPE {
        return Err(E_INVALIDARG.into());
    }
    let executable = std::env::current_exe()
        .map_err(|_| E_FAIL)?
        .with_file_name("SuperExplorer.exe");
    if !executable.is_file() {
        return Err(E_INVALIDARG.into());
    }
    let _apartment = crate::sta::ApartmentGuard::initialize().map_err(|_| E_FAIL)?;
    let mut folders: Vec<_> = folders.into_iter().collect();
    if folders.is_empty() {
        folders = known_reveal_folders();
    }
    let mut watch = session_directory.and_then(SessionDirectoryWatch::open);

    let stopped = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(create_wake_event()?);
    let callback_lifecycle = Arc::clone(&stopped);
    let callback: RevealCallback = Arc::new(move |folder, item| {
        if callback_lifecycle.load(Ordering::Acquire) {
            return;
        }
        if !reveal_in_open_application(&executable, &folder, &item)
            && std::process::Command::new(&executable)
                .arg("/select,")
                .arg(item)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .is_err()
        {
            tracing::debug!("could not launch the registered folder target");
        }
    });
    let monitor = Arc::clone(&stopped);
    let monitor_wake = Arc::clone(&wake);
    std::thread::Builder::new()
        .name("superexplorer-reveal-lifecycle".into())
        .spawn(move || {
            let _ = std::io::stdin().read(&mut [0_u8]);
            monitor.store(true, Ordering::Release);
            let _ = signal_wake_event(&monitor_wake);
        })
        .map_err(|_| E_FAIL)?;
    let mut registrations = Vec::new();
    let initial_pins = pinned_folders().unwrap_or_default();
    reconcile_resident_folders(&mut registrations, &folders, &initial_pins, &callback);
    if registrations.is_empty() {
        return Err(E_FAIL.into());
    }
    while !stopped.load(Ordering::Acquire) {
        dispatch_pending_messages();
        let timeout = match (session_directory, watch.is_some()) {
            (Some(_), true) => 30_000,
            (Some(_), false) => 1_000,
            (None, _) => INFINITE,
        };
        let mut handles = [HANDLE(wake.as_raw_handle()), HANDLE::default()];
        let handle_count = match &watch {
            Some(watch) => {
                handles[1] = watch.0;
                2
            }
            None => 1,
        };
        let outcome = wait_for_handles_or_messages(&handles[..handle_count], timeout)?;
        if outcome == WAIT_OBJECT_0 {
            break;
        }
        if outcome == WAIT_TIMEOUT {
            // Recover a missing or replaced session directory.
            watch = session_directory.and_then(SessionDirectoryWatch::open);
        } else if handle_count == 2 && outcome.0 == WAIT_OBJECT_0.0 + 1 {
            if watch.as_ref().is_some_and(|watch| !watch.rearm()) {
                watch = None;
            }
        } else {
            continue;
        }
        if let Some(pins) = pinned_folders() {
            reconcile_resident_folders(&mut registrations, &folders, &pins, &callback);
        }
    }
    Ok(())
}

fn known_reveal_folders() -> Vec<PathBuf> {
    [
        FOLDERID_Downloads,
        FOLDERID_Documents,
        FOLDERID_Desktop,
        FOLDERID_Pictures,
        FOLDERID_Music,
        FOLDERID_Videos,
    ]
    .iter()
    .filter_map(|id| {
        let raw = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok()?;
        let name = unsafe { crate::native::CoTaskMem::from_raw(raw.0) }?;
        unsafe { PCWSTR(name.as_ptr()).to_string() }
            .ok()
            .map(PathBuf::from)
    })
    .collect()
}

struct ResidentWindow(HWND);

impl ResidentWindow {
    fn new() -> Result<Self> {
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                windows::core::w!("STATIC"),
                windows::core::w!("SuperExplorer folder reveal"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )?
        };
        Ok(Self(window))
    }
}

impl Drop for ResidentWindow {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

struct SessionDirectoryWatch(HANDLE);

impl SessionDirectoryWatch {
    fn open(directory: &Path) -> Option<Self> {
        let path: Vec<_> = directory.as_os_str().encode_wide().chain([0]).collect();
        unsafe {
            FindFirstChangeNotificationW(
                PCWSTR(path.as_ptr()),
                false,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
            )
        }
        .ok()
        .map(Self)
    }

    fn rearm(&self) -> bool {
        unsafe { FindNextChangeNotification(self.0) }.is_ok()
    }
}

impl Drop for SessionDirectoryWatch {
    fn drop(&mut self) {
        let _ = unsafe { FindCloseChangeNotification(self.0) };
    }
}

fn reconcile_resident_folders(
    registered: &mut Vec<(Registration, ResidentWindow)>,
    known: &[PathBuf],
    pinned: &[PathBuf],
    callback: &RevealCallback,
) {
    registered.retain(|(registration, _)| {
        known
            .iter()
            .chain(pinned)
            .any(|folder| windows_path_eq(&registration.target.folder, folder))
    });
    for folder in known.iter().chain(pinned) {
        if registered
            .iter()
            .any(|(registration, _)| windows_path_eq(&registration.target.folder, folder))
        {
            continue;
        }
        let registration = ResidentWindow::new().and_then(|window| {
            Registration::open(
                window.0.0 as usize as u64,
                folder.clone(),
                Arc::clone(callback),
            )
            .map(|registration| (registration, window))
        });
        match registration {
            Ok(registration) => registered.push(registration),
            Err(error) => tracing::debug!(%error, "could not register a resident folder"),
        }
    }
}

/// Tries the registered folder of another window running this executable.
/// Callers can fall back to their normal tab handoff when there is no match.
pub fn reveal_in_registered_application(folder: &Path, item: &Path) -> bool {
    let Ok(executable) = std::env::current_exe() else {
        return false;
    };
    let Ok(_apartment) = crate::sta::ApartmentGuard::initialize() else {
        return false;
    };
    reveal_in_open_application(&executable, folder, item)
}

fn reveal_in_open_application(executable: &Path, folder: &Path, item: &Path) -> bool {
    if !folder.is_absolute()
        || !item
            .parent()
            .is_some_and(|parent| windows_path_eq(parent, folder))
    {
        return false;
    }
    let Ok(item) = folder_pidl(item, false) else {
        return false;
    };
    application_folder_browsers(executable, folder)
        .into_iter()
        .any(|(_, browser)| {
            let target = || -> Result<IShellView> {
                let document: IServiceProvider = unsafe { browser.Document()? }.cast()?;
                unsafe { document.QueryService(&IShellView::IID) }
            };
            target()
                .is_ok_and(|view| unsafe { view.SelectItem(item.0, SVSI_SELECT.0 as u32) }.is_ok())
        })
}

fn application_folder_browsers(executable: &Path, folder: &Path) -> Vec<(u64, IWebBrowser2)> {
    let Ok(windows): Result<IShellWindows> =
        (unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_ALL) })
    else {
        return Vec::new();
    };
    let count = unsafe { windows.Count() }.unwrap_or(0);
    let mut candidates = (0..count)
        .filter_map(|index| {
            let dispatch = unsafe { windows.Item(&VARIANT::from(index)) }.ok()?;
            let browser: IWebBrowser2 = dispatch.cast().ok()?;
            let hwnd = unsafe { browser.HWND() }.ok()?.0 as usize as u64;
            // Explorer and the Downloads resident can also register the path.
            if !belongs_to_application(hwnd, executable) {
                return None;
            }
            let location = unsafe { browser.LocationName() }.ok()?;
            let location = OsString::from_wide(&location);
            windows_path_eq(Path::new(&location), folder).then_some((hwnd, browser))
        })
        .collect::<Vec<_>>();
    if candidates.len() > 1 {
        let foreground = unsafe { GetForegroundWindow() }.0 as usize as u64;
        let order = desktop_window_order();
        candidates.sort_by_key(|(hwnd, _)| {
            (
                *hwnd != foreground,
                order.get(hwnd).copied().unwrap_or(usize::MAX),
            )
        });
    }
    candidates
}

fn desktop_window_order() -> HashMap<u64, usize> {
    let mut order = HashMap::new();
    let mut current = unsafe { GetTopWindow(None) }.ok();
    // Bound the walk because windows can be destroyed or reorder during it.
    for rank in 0..4096 {
        let Some(hwnd) = current else { break };
        if order.insert(hwnd.0 as usize as u64, rank).is_some() {
            break;
        }
        current = unsafe { GetWindow(hwnd, GW_HWNDNEXT) }.ok();
    }
    order
}

fn belongs_to_application(hwnd: u64, executable: &Path) -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window_handle(hwnd), Some(&mut pid)) };
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return false;
    };
    let Some(process) = (unsafe { crate::native::OwnedHandle::from_raw(handle) }) else {
        return false;
    };
    let mut wide = [0_u16; 32_768];
    let mut size = wide.len() as u32;
    if unsafe {
        QueryFullProcessImageNameW(
            process.get(),
            PROCESS_NAME_WIN32,
            PWSTR(wide.as_mut_ptr()),
            &raw mut size,
        )
    }
    .is_err()
    {
        return false;
    }
    let path = OsString::from_wide(&wide[..size as usize]);
    windows_path_eq(Path::new(&path), executable)
}

type RevealCallback = Arc<dyn Fn(PathBuf, PathBuf) + Send + Sync>;

/// Publishes the open folders of one live window. The registrations follow
/// that window's lifetime and deliver requests only to its own callback.
pub struct ShellRevealWindow {
    hwnd: u64,
    folders: Mutex<Vec<PathBuf>>,
    callback: RevealCallback,
}

impl ShellRevealWindow {
    pub fn new(hwnd: u64, callback: impl Fn(PathBuf, PathBuf) + Send + Sync + 'static) -> Self {
        Self {
            hwnd,
            folders: Mutex::new(Vec::new()),
            callback: Arc::new(callback),
        }
    }

    pub fn set_folder(&self, folder: Option<&Path>) {
        self.set_folders(folder);
    }

    pub fn set_folders<'a>(&self, folders: impl IntoIterator<Item = &'a Path>) {
        let mut requested = Vec::<PathBuf>::new();
        for folder in folders.into_iter().filter(|path| path.is_absolute()) {
            if !requested.iter().any(|path| windows_path_eq(path, folder)) {
                requested.push(folder.to_owned());
            }
        }
        let Ok(mut current) = self.folders.lock() else {
            return;
        };
        if *current == requested || self.hwnd == 0 {
            return;
        }
        *current = requested.clone();
        if let Some(registrar) = registrar() {
            registrar.update(Update {
                hwnd: self.hwnd,
                folders: requested,
                callback: Arc::clone(&self.callback),
            });
        }
    }
}

impl Drop for ShellRevealWindow {
    fn drop(&mut self) {
        self.set_folder(None);
    }
}

struct Update {
    hwnd: u64,
    folders: Vec<PathBuf>,
    callback: RevealCallback,
}

struct Registrar {
    sender: mpsc::Sender<Update>,
    wake: Arc<OwnedHandle>,
}

impl Registrar {
    fn update(&self, update: Update) {
        if self.sender.send(update).is_ok() {
            let _ = signal_wake_event(&self.wake);
        }
    }
}

static REGISTRAR: OnceLock<Option<Registrar>> = OnceLock::new();

fn registrar() -> Option<&'static Registrar> {
    REGISTRAR
        .get_or_init(|| {
            let (sender, receiver) = mpsc::channel();
            let wake = Arc::new(create_wake_event().ok()?);
            let registrar_wake = Arc::clone(&wake);
            std::thread::Builder::new()
                .name("superexplorer-shell-reveal".into())
                .spawn(move || run_registrar(receiver, &registrar_wake))
                .ok()?;
            Some(Registrar { sender, wake })
        })
        .as_ref()
}

fn run_registrar(receiver: mpsc::Receiver<Update>, wake: &OwnedHandle) {
    let Ok(_apartment) = crate::sta::ApartmentGuard::initialize() else {
        return;
    };
    let mut registrations = HashMap::<u64, Vec<Registration>>::new();
    loop {
        dispatch_pending_messages();
        loop {
            match receiver.try_recv() {
                Ok(update) => {
                    if update.folders.is_empty() {
                        registrations.remove(&update.hwnd);
                        continue;
                    }
                    let registered = registrations.entry(update.hwnd).or_default();
                    registered.retain(|entry| {
                        update.folders.iter().any(|folder| {
                            windows_path_eq(&entry.target.folder, folder)
                        })
                    });
                    for folder in update.folders {
                        if registered.iter().any(|entry| {
                            windows_path_eq(&entry.target.folder, &folder)
                        }) {
                            continue;
                        }
                        match Registration::open(update.hwnd, folder, Arc::clone(&update.callback)) {
                            Ok(registration) => registered.push(registration),
                            Err(error) => {
                                tracing::debug!(%error, "could not register Shell reveal window");
                            }
                        }
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        registrations.retain(|hwnd, _| unsafe { IsWindow(Some(window_handle(*hwnd))) }.as_bool());
        if let Err(error) = wait_for_wake_event_or_messages(wake) {
            tracing::debug!(%error, "Shell reveal registrar could not wait for updates");
            return;
        }
    }
}

fn create_wake_event() -> Result<OwnedHandle> {
    // A signal sent before the consumer waits stays pending until its next wake.
    let handle = unsafe { CreateEventW(None, false, false, None)? };
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

fn signal_wake_event(event: &OwnedHandle) -> Result<()> {
    unsafe { SetEvent(HANDLE(event.as_raw_handle())) }
}

fn wait_for_wake_event_or_messages(event: &OwnedHandle) -> Result<()> {
    wait_for_handles_or_messages(&[HANDLE(event.as_raw_handle())], INFINITE).map(|_| ())
}

fn wait_for_handles_or_messages(
    handles: &[HANDLE],
    timeout: u32,
) -> Result<windows::Win32::Foundation::WAIT_EVENT> {
    let outcome = unsafe {
        MsgWaitForMultipleObjectsEx(Some(handles), timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
    };
    if outcome == WAIT_FAILED {
        return Err(windows::core::Error::from_win32());
    }
    Ok(outcome)
}

fn dispatch_pending_messages() {
    let mut message = MSG::default();
    while unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn window_handle(hwnd: u64) -> HWND {
    HWND(hwnd as usize as *mut c_void)
}

struct Registration {
    shell: IShellWindows,
    cookies: Vec<i32>,
    target: Arc<RevealTarget>,
}

impl Registration {
    fn open(hwnd: u64, folder: PathBuf, callback: RevealCallback) -> Result<Self> {
        if !folder.is_absolute() || explorer_model::network_unc_parts(&folder).is_some() {
            return Err(E_INVALIDARG.into());
        }
        let root = folder.ancestors().last().ok_or(E_INVALIDARG)?;
        let mut drive = shell_path_units(root);
        drive.push(0);
        if !matches!(unsafe { GetDriveTypeW(PCWSTR(drive.as_ptr())) }, 2 | 3 | 6) {
            return Err(E_INVALIDARG.into());
        }
        let shell: IShellWindows = unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)? };
        let target = Arc::new(RevealTarget {
            hwnd,
            folder,
            callback,
            active: AtomicBool::new(true),
        });
        let mut registration = Self {
            shell,
            cookies: Vec::new(),
            target,
        };
        for desktop_spelling in [false, true] {
            if let Err(error) = registration.register_location(desktop_spelling) {
                tracing::debug!(%error, desktop_spelling, "could not register Shell folder spelling");
            }
        }
        if registration.cookies.is_empty() {
            return Err(E_FAIL.into());
        }
        Ok(registration)
    }

    fn register_location(&mut self, desktop_spelling: bool) -> Result<()> {
        let pidl = folder_pidl(&self.target.folder, desktop_spelling)?;
        let location = unsafe { InitVariantFromBuffer(pidl.0.cast(), ILGetSize(Some(pidl.0)))? };
        let browser: IWebBrowser2 = RevealBrowser {
            target: Arc::clone(&self.target),
        }
        .into();
        let dispatch: IDispatch = browser.cast()?;
        let cookie = unsafe {
            self.shell
                .Register(&dispatch, self.target.hwnd as i32, SWC_BROWSER)?
        };
        if let Err(error) = unsafe { self.shell.OnNavigate(cookie, &raw const location) } {
            let _ = unsafe { self.shell.Revoke(cookie) };
            return Err(error);
        }
        self.cookies.push(cookie);
        Ok(())
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.target.active.store(false, Ordering::Release);
        for cookie in self.cookies.drain(..) {
            let _ = unsafe { self.shell.Revoke(cookie) };
        }
    }
}

struct OwnedPidl(*mut ITEMIDLIST);

impl Drop for OwnedPidl {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

fn shell_path_units(path: &Path) -> Vec<u16> {
    let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
    let disk_path = match path.components().next() {
        Some(Component::Prefix(prefix)) => matches!(prefix.kind(), Prefix::Disk(_)),
        _ => false,
    };
    // Ordinary drive paths accept both separators. Verbatim paths do not.
    if disk_path {
        for unit in &mut units {
            if *unit == u16::from(b'/') {
                *unit = u16::from(b'\\');
            }
        }
    }
    units
}

fn folder_pidl(folder: &Path, desktop_spelling: bool) -> Result<OwnedPidl> {
    let mut raw = ptr::null_mut();
    let mut name = shell_path_units(folder);
    if desktop_spelling && !name.last().is_some_and(|&c| c == u16::from(b'\\')) {
        name.push(u16::from(b'\\'));
    }
    name.push(0);
    unsafe {
        if desktop_spelling {
            SHGetDesktopFolder()?.ParseDisplayName(
                HWND::default(),
                None::<&IBindCtx>,
                PWSTR(name.as_mut_ptr()),
                None,
                &raw mut raw,
                ptr::null_mut(),
            )?;
        } else {
            SHParseDisplayName(
                PCWSTR(name.as_ptr()),
                None::<&IBindCtx>,
                &raw mut raw,
                0,
                None,
            )?;
        }
    }
    if raw.is_null() {
        Err(E_FAIL.into())
    } else {
        Ok(OwnedPidl(raw))
    }
}

struct RevealTarget {
    hwnd: u64,
    folder: PathBuf,
    callback: RevealCallback,
    active: AtomicBool,
}

impl RevealTarget {
    fn select(&self, child: *const ITEMIDLIST) -> Result<()> {
        if child.is_null()
            || !self.active.load(Ordering::Acquire)
            || !unsafe { IsWindow(Some(window_handle(self.hwnd))) }.as_bool()
        {
            return Err(E_INVALIDARG.into());
        }
        // SelectItem normally supplies a child PIDL. The absolute spelling is
        // accepted only when it identifies an item directly in this folder.
        let parent = folder_pidl(&self.folder, false)?;
        let combined = OwnedPidl(unsafe { ILCombine(Some(parent.0), Some(child)) });
        let item = self
            .local_item(combined.0)
            .or_else(|| self.local_item(child))
            .ok_or(E_INVALIDARG)?;
        tracing::info!(hwnd = self.hwnd, "registered Shell reveal selected an item");
        (self.callback)(self.folder.clone(), item);
        Ok(())
    }

    fn local_item(&self, pidl: *const ITEMIDLIST) -> Option<PathBuf> {
        if pidl.is_null() {
            return None;
        }
        let name = unsafe { SHGetNameFromIDList(pidl, SIGDN_FILESYSPATH).ok()? };
        let owned = unsafe { crate::native::CoTaskMem::from_raw(name.0)? };
        let name = PCWSTR(owned.as_ptr());
        let path = PathBuf::from(OsString::from_wide(unsafe { name.as_wide() }));
        let parent = path.parent()?;
        windows_path_eq(parent, &self.folder).then_some(path)
    }
}

fn windows_path_eq(a: &Path, b: &Path) -> bool {
    use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
    if a == b {
        return true;
    }
    if a.is_absolute() != b.is_absolute() {
        return false;
    }
    let without_trailing_separators = |path: &Path| {
        let mut units = shell_path_units(path);
        while units.last() == Some(&u16::from(b'\\')) {
            units.pop();
        }
        units
    };
    let a = without_trailing_separators(a);
    let b = without_trailing_separators(b);
    unsafe { CompareStringOrdinal(&a, &b, true) == CSTR_EQUAL }
}

#[implement(IWebBrowser2, IServiceProvider)]
struct RevealBrowser {
    target: Arc<RevealTarget>,
}

#[implement(IDispatch, IServiceProvider)]
struct RevealDocument {
    target: Arc<RevealTarget>,
}

#[implement(IShellBrowser)]
struct RevealShellBrowser {
    target: Arc<RevealTarget>,
}

#[implement(IShellView)]
struct RevealView {
    target: Arc<RevealTarget>,
}

// The Shell calls a small subset of these standard COM interfaces. Reject
// everything unrelated to identifying this window and revealing a file.
macro_rules! unsupported {
    ($(fn $name:ident($($arg:tt)*) -> $result:ty;)*) => {
        $(fn $name($($arg)*) -> $result { Err(E_NOTIMPL.into()) })*
    };
}

fn query_reveal_service(
    target: &Arc<RevealTarget>,
    iid: *const GUID,
    output: *mut *mut c_void,
) -> Result<()> {
    if iid.is_null() || output.is_null() {
        return Err(E_POINTER.into());
    }
    unsafe { output.write(ptr::null_mut()) };
    let iid = unsafe { &*iid };
    if *iid == IShellBrowser::IID {
        let browser: IShellBrowser = RevealShellBrowser {
            target: Arc::clone(target),
        }
        .into();
        return unsafe { browser.query(iid, output).ok() };
    }
    if *iid == IShellView::IID {
        let view: IShellView = RevealView {
            target: Arc::clone(target),
        }
        .into();
        return unsafe { view.query(iid, output).ok() };
    }
    Err(E_NOINTERFACE.into())
}

impl IServiceProvider_Impl for RevealBrowser_Impl {
    fn QueryService(
        &self,
        _: *const GUID,
        iid: *const GUID,
        output: *mut *mut c_void,
    ) -> Result<()> {
        query_reveal_service(&self.target, iid, output)
    }
}

impl IServiceProvider_Impl for RevealDocument_Impl {
    fn QueryService(
        &self,
        _: *const GUID,
        iid: *const GUID,
        output: *mut *mut c_void,
    ) -> Result<()> {
        query_reveal_service(&self.target, iid, output)
    }
}

impl IDispatch_Impl for RevealBrowser_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> {
        Ok(0)
    }
    unsupported! {
        fn GetTypeInfo(&self, _: u32, _: u32) -> Result<windows::Win32::System::Com::ITypeInfo>;
        fn GetIDsOfNames(&self, _: *const GUID, _: *const PCWSTR, _: u32, _: u32, _: *mut i32) -> Result<()>;
        fn Invoke(&self, _: i32, _: *const GUID, _: u32, _: windows::Win32::System::Com::DISPATCH_FLAGS, _: *const windows::Win32::System::Com::DISPPARAMS, _: *mut VARIANT, _: *mut windows::Win32::System::Com::EXCEPINFO, _: *mut u32) -> Result<()>;
    }
}

impl IDispatch_Impl for RevealDocument_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> {
        Ok(0)
    }
    unsupported! {
        fn GetTypeInfo(&self, _: u32, _: u32) -> Result<windows::Win32::System::Com::ITypeInfo>;
        fn GetIDsOfNames(&self, _: *const GUID, _: *const PCWSTR, _: u32, _: u32, _: *mut i32) -> Result<()>;
        fn Invoke(&self, _: i32, _: *const GUID, _: u32, _: windows::Win32::System::Com::DISPATCH_FLAGS, _: *const windows::Win32::System::Com::DISPPARAMS, _: *mut VARIANT, _: *mut windows::Win32::System::Com::EXCEPINFO, _: *mut u32) -> Result<()>;
    }
}

impl IWebBrowser_Impl for RevealBrowser_Impl {
    fn Document(&self) -> Result<IDispatch> {
        Ok(RevealDocument {
            target: Arc::clone(&self.target),
        }
        .into())
    }
    fn LocationName(&self) -> Result<BSTR> {
        Ok(BSTR::from_wide(&shell_path_units(&self.target.folder)))
    }
    fn LocationURL(&self) -> Result<BSTR> {
        Ok(BSTR::from(format!(
            "file:///{}",
            self.target.folder.to_string_lossy().replace('\\', "/")
        )))
    }
    unsupported! {
        fn GoBack(&self) -> Result<()>;
        fn GoForward(&self) -> Result<()>;
        fn GoHome(&self) -> Result<()>;
        fn GoSearch(&self) -> Result<()>;
        fn Navigate(&self, _: &BSTR, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT) -> Result<()>;
        fn Refresh(&self) -> Result<()>;
        fn Refresh2(&self, _: *const VARIANT) -> Result<()>;
        fn Stop(&self) -> Result<()>;
        fn Application(&self) -> Result<IDispatch>;
        fn Parent(&self) -> Result<IDispatch>;
        fn Container(&self) -> Result<IDispatch>;
        fn TopLevelContainer(&self) -> Result<VARIANT_BOOL>;
        fn Type(&self) -> Result<BSTR>;
        fn Left(&self) -> Result<i32>;
        fn SetLeft(&self, _: i32) -> Result<()>;
        fn Top(&self) -> Result<i32>;
        fn SetTop(&self, _: i32) -> Result<()>;
        fn Width(&self) -> Result<i32>;
        fn SetWidth(&self, _: i32) -> Result<()>;
        fn Height(&self) -> Result<i32>;
        fn SetHeight(&self, _: i32) -> Result<()>;
        fn Busy(&self) -> Result<VARIANT_BOOL>;
    }
}

impl IWebBrowserApp_Impl for RevealBrowser_Impl {
    fn HWND(&self) -> Result<SHANDLE_PTR> {
        Ok(SHANDLE_PTR(self.target.hwnd as isize))
    }
    fn Visible(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_TRUE)
    }
    unsupported! {
        fn Quit(&self) -> Result<()>;
        fn ClientToWindow(&self, _: *mut i32, _: *mut i32) -> Result<()>;
        fn PutProperty(&self, _: &BSTR, _: &VARIANT) -> Result<()>;
        fn GetProperty(&self, _: &BSTR) -> Result<VARIANT>;
        fn Name(&self) -> Result<BSTR>;
        fn FullName(&self) -> Result<BSTR>;
        fn Path(&self) -> Result<BSTR>;
        fn SetVisible(&self, _: VARIANT_BOOL) -> Result<()>;
        fn StatusBar(&self) -> Result<VARIANT_BOOL>;
        fn SetStatusBar(&self, _: VARIANT_BOOL) -> Result<()>;
        fn StatusText(&self) -> Result<BSTR>;
        fn SetStatusText(&self, _: &BSTR) -> Result<()>;
        fn ToolBar(&self) -> Result<i32>;
        fn SetToolBar(&self, _: i32) -> Result<()>;
        fn MenuBar(&self) -> Result<VARIANT_BOOL>;
        fn SetMenuBar(&self, _: VARIANT_BOOL) -> Result<()>;
        fn FullScreen(&self) -> Result<VARIANT_BOOL>;
        fn SetFullScreen(&self, _: VARIANT_BOOL) -> Result<()>;
    }
}

impl IWebBrowser2_Impl for RevealBrowser_Impl {
    unsupported! {
        fn Navigate2(&self, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT) -> Result<()>;
        fn QueryStatusWB(&self, _: windows::Win32::System::Ole::OLECMDID) -> Result<windows::Win32::System::Ole::OLECMDF>;
        fn ExecWB(&self, _: windows::Win32::System::Ole::OLECMDID, _: windows::Win32::System::Ole::OLECMDEXECOPT, _: *const VARIANT, _: *mut VARIANT) -> Result<()>;
        fn ShowBrowserBar(&self, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT) -> Result<()>;
        fn ReadyState(&self) -> Result<windows::Win32::System::Ole::READYSTATE>;
        fn Offline(&self) -> Result<VARIANT_BOOL>;
        fn SetOffline(&self, _: VARIANT_BOOL) -> Result<()>;
        fn Silent(&self) -> Result<VARIANT_BOOL>;
        fn SetSilent(&self, _: VARIANT_BOOL) -> Result<()>;
        fn RegisterAsBrowser(&self) -> Result<VARIANT_BOOL>;
        fn SetRegisterAsBrowser(&self, _: VARIANT_BOOL) -> Result<()>;
        fn RegisterAsDropTarget(&self) -> Result<VARIANT_BOOL>;
        fn SetRegisterAsDropTarget(&self, _: VARIANT_BOOL) -> Result<()>;
        fn TheaterMode(&self) -> Result<VARIANT_BOOL>;
        fn SetTheaterMode(&self, _: VARIANT_BOOL) -> Result<()>;
        fn AddressBar(&self) -> Result<VARIANT_BOOL>;
        fn SetAddressBar(&self, _: VARIANT_BOOL) -> Result<()>;
        fn Resizable(&self) -> Result<VARIANT_BOOL>;
        fn SetResizable(&self, _: VARIANT_BOOL) -> Result<()>;
    }
}

impl IOleWindow_Impl for RevealShellBrowser_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        Ok(window_handle(self.target.hwnd))
    }
    unsupported! {
        fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()>;
    }
}

impl IOleWindow_Impl for RevealView_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        Ok(window_handle(self.target.hwnd))
    }
    unsupported! {
        fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()>;
    }
}

impl IShellBrowser_Impl for RevealShellBrowser_Impl {
    fn QueryActiveShellView(&self) -> Result<IShellView> {
        Ok(RevealView {
            target: Arc::clone(&self.target),
        }
        .into())
    }
    unsupported! {
        fn InsertMenusSB(&self, _: windows::Win32::UI::WindowsAndMessaging::HMENU, _: *mut windows::Win32::System::Ole::OLEMENUGROUPWIDTHS) -> Result<()>;
        fn SetMenuSB(&self, _: windows::Win32::UI::WindowsAndMessaging::HMENU, _: isize, _: HWND) -> Result<()>;
        fn RemoveMenusSB(&self, _: windows::Win32::UI::WindowsAndMessaging::HMENU) -> Result<()>;
        fn SetStatusTextSB(&self, _: &PCWSTR) -> Result<()>;
        fn EnableModelessSB(&self, _: BOOL) -> Result<()>;
        fn TranslateAcceleratorSB(&self, _: *const MSG, _: u16) -> Result<()>;
        fn BrowseObject(&self, _: *const ITEMIDLIST, _: u32) -> Result<()>;
        fn GetViewStateStream(&self, _: u32) -> Result<windows::Win32::System::Com::IStream>;
        fn GetControlWindow(&self, _: u32) -> Result<HWND>;
        fn SendControlMsg(&self, _: u32, _: u32, _: windows::Win32::Foundation::WPARAM, _: windows::Win32::Foundation::LPARAM, _: *mut windows::Win32::Foundation::LRESULT) -> Result<()>;
        fn OnViewWindowActive(&self, _: windows::core::Ref<'_, IShellView>) -> Result<()>;
        fn SetToolbarItems(&self, _: *const windows::Win32::UI::Controls::TBBUTTON, _: u32, _: u32) -> Result<()>;
    }
}

impl IShellView_Impl for RevealView_Impl {
    fn TranslateAccelerator(&self, _: *const MSG) -> windows::core::HRESULT {
        E_NOTIMPL
    }
    fn UIActivate(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn SelectItem(&self, pidl: *const ITEMIDLIST, flags: u32) -> Result<()> {
        if flags & SVSI_SELECT.0 as u32 != 0 {
            self.target.select(pidl)
        } else {
            Ok(())
        }
    }
    unsupported! {
        fn EnableModeless(&self, _: BOOL) -> Result<()>;
        fn Refresh(&self) -> Result<()>;
        fn CreateViewWindow(&self, _: windows::core::Ref<'_, IShellView>, _: *const windows::Win32::UI::Shell::FOLDERSETTINGS, _: windows::core::Ref<'_, IShellBrowser>, _: *const windows::Win32::Foundation::RECT) -> Result<HWND>;
        fn DestroyViewWindow(&self) -> Result<()>;
        fn GetCurrentInfo(&self) -> Result<windows::Win32::UI::Shell::FOLDERSETTINGS>;
        fn AddPropertySheetPages(&self, _: u32, _: windows::Win32::UI::Controls::LPFNSVADDPROPSHEETPAGE, _: windows::Win32::Foundation::LPARAM) -> Result<()>;
        fn SaveViewState(&self) -> Result<()>;
        fn GetItemObject(&self, _: &windows::Win32::UI::Shell::_SVGIO, _: *const GUID, _: *mut *mut c_void) -> Result<()>;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    use windows::Win32::UI::{
        Shell::{SHOpenFolderAndSelectItems, SWFO_NEEDDISPATCH},
        WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        },
    };

    struct TestWindow(HWND);

    impl TestWindow {
        fn new() -> Self {
            Self(unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    windows::core::w!("STATIC"),
                    windows::core::w!("SuperExplorer Shell reveal test"),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    160,
                    100,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            })
        }

        fn id(&self) -> u64 {
            self.0.0 as usize as u64
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    fn wait_for_registration(folder: &Path, expected: u64) {
        wait_for_matching_registration(folder, |hwnd| hwnd == expected);
    }

    fn wait_for_matching_registration(folder: &Path, matches: impl Fn(u64) -> bool) {
        let shell: IShellWindows =
            unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).unwrap() };
        let pidl = folder_pidl(folder, false).unwrap();
        let location =
            unsafe { InitVariantFromBuffer(pidl.0.cast(), ILGetSize(Some(pidl.0))).unwrap() };
        let desktop = VARIANT::default();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let mut hwnd = 0;
            let result = unsafe {
                shell.FindWindowSW(
                    &raw const location,
                    &raw const desktop,
                    SWC_BROWSER,
                    &raw mut hwnd,
                    SWFO_NEEDDISPATCH,
                )
            };
            if result.is_ok() && matches(hwnd as u64) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "Shell did not find the expected window for {folder:?}; last result {result:?}, hwnd={hwnd}"
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    #[test]
    fn reveal_accepts_a_registered_folder_with_a_trailing_separator() {
        let _apartment = crate::sta::ApartmentGuard::initialize().unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let folder = temporary.path().join("下載 資料");
        let other = temporary.path().join("other");
        std::fs::create_dir(&folder).unwrap();
        std::fs::create_dir(&other).unwrap();
        let item = folder.join("報告 å 📄.txt");
        let unrelated = other.join("報告 å 📄.txt");
        std::fs::write(&item, "fixture").unwrap();
        std::fs::write(&unrelated, "unrelated fixture").unwrap();
        let window = TestWindow::new();
        let (sender, receiver) = mpsc::channel();
        let target = RevealTarget {
            hwnd: window.id(),
            folder: PathBuf::from(format!("{}/", folder.display()).replace('\\', "/")),
            callback: Arc::new(move |_, item| sender.send(item).unwrap()),
            active: AtomicBool::new(true),
        };
        let item_pidl = folder_pidl(&item, false).unwrap();
        let unrelated_pidl = folder_pidl(&unrelated, false).unwrap();
        assert!(target.select(unrelated_pidl.0).is_err());
        target
            .select(item_pidl.0)
            .expect("same folder with trailing separator");
        assert_eq!(receiver.try_recv().unwrap(), item);
        assert!(receiver.try_recv().is_err());
        assert!(windows_path_eq(
            Path::new(r"C:\WINDOWS\"),
            Path::new(r"c:\Windows")
        ));
        assert!(!windows_path_eq(Path::new(r"C:\"), Path::new("C:")));
    }

    #[test]
    fn reveal_compares_mixed_separators_and_unicode_case_in_local_paths() {
        assert!(windows_path_eq(
            Path::new(r"C:\下載\ Å 📄\"),
            Path::new("c:/下載/ å 📄/")
        ));
        assert!(!windows_path_eq(
            Path::new(r"C:\下載\ Å 📄"),
            Path::new("c:/下載/ å 📁")
        ));
        assert!(!windows_path_eq(
            Path::new(r"\\?\C:\下載\ Å 📄"),
            Path::new(r"\\?\c:\下載/ å 📄")
        ));
    }

    #[test]
    #[ignore = "uses the native Shell registration collection with private fixture directories"]
    fn native_pin_change_updates_registrations_without_replacing_known_windows() {
        let _apartment = crate::sta::ApartmentGuard::initialize().unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let known = root.join("known");
        let first = root.join("釘選一");
        let second = root.join("釘選二");
        for folder in [&known, &first, &second] {
            std::fs::create_dir(folder).unwrap();
        }
        let marker = root.join("pins");
        std::fs::write(&marker, "釘選一").unwrap();
        let watch = SessionDirectoryWatch::open(root).unwrap();
        let callback: RevealCallback = Arc::new(|_, _| {});
        let read_pins = || vec![root.join(std::fs::read_to_string(&marker).unwrap())];
        let mut registered = Vec::new();
        let known_folders = [known.clone()];

        reconcile_resident_folders(&mut registered, &known_folders, &read_pins(), &callback);
        assert_eq!(registered.len(), 2);
        let original_known_window = registered[0].0.target.hwnd;
        wait_for_registration(&known, original_known_window);
        wait_for_registration(&first, registered[1].0.target.hwnd);

        std::fs::write(&marker, "釘選二").unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let outcome = wait_for_handles_or_messages(&[watch.0], 100).unwrap();
            if outcome == WAIT_OBJECT_0 {
                break;
            }
            assert!(Instant::now() < deadline, "session notification timed out");
            dispatch_pending_messages();
        }
        assert!(watch.rearm());
        reconcile_resident_folders(&mut registered, &known_folders, &read_pins(), &callback);
        assert_eq!(registered.len(), 2);
        assert_eq!(registered[0].0.target.hwnd, original_known_window);
        wait_for_registration(&second, registered[1].0.target.hwnd);
        let own_exe = std::env::current_exe().unwrap();
        assert!(application_folder_browsers(&own_exe, &first).is_empty());
    }

    #[test]
    #[ignore = "runs the native desktop Shell reveal API on two scoped test windows"]
    fn native_reveal_resolves_two_registered_windows_by_folder() {
        let _apartment = crate::sta::ApartmentGuard::initialize().unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let first = temporary.path().join("first");
        let second = temporary.path().join("下載 資料");
        let navigated = temporary.path().join("navigated");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::fs::create_dir(&navigated).unwrap();
        let first_file = first.join("previous.txt");
        std::fs::write(&first_file, "previous folder fixture").unwrap();
        let background_file = navigated.join("background.txt");
        std::fs::write(&background_file, "background folder fixture").unwrap();
        let file = second.join("報告 å.txt");
        std::fs::write(&file, "fixture").unwrap();
        let first_window = TestWindow::new();
        let second_window = TestWindow::new();
        let (send, receive) = mpsc::channel();
        let first_sender = send.clone();
        let first_registration = ShellRevealWindow::new(first_window.id(), move |folder, item| {
            let _ = first_sender.send((1, folder, item));
        });
        let second_registration =
            ShellRevealWindow::new(second_window.id(), move |folder, item| {
                let _ = send.send((2, folder, item));
            });
        first_registration.set_folder(Some(&first));
        let second_with_separator =
            PathBuf::from(format!("{}/", second.display()).replace('\\', "/"));
        second_registration.set_folder(Some(&second_with_separator));
        wait_for_registration(&first, first_window.id());
        wait_for_registration(&second, second_window.id());
        let absolute_item = folder_pidl(&file, false).unwrap();
        unsafe { SHOpenFolderAndSelectItems(absolute_item.0, None, 0).unwrap() };
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(3)).unwrap(),
            (2, second.clone(), file.clone()),
        );
        assert!(receive.try_recv().is_err());

        // Chromium looks up its parent with the desktop folder parser and
        // supplies the absolute file PIDL in the selection array.
        let browser_parent = folder_pidl(&second, true).unwrap();
        unsafe {
            SHOpenFolderAndSelectItems(browser_parent.0, Some(&[absolute_item.0.cast_const()]), 0)
                .unwrap();
        }
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(3)).unwrap(),
            (2, second.clone(), file.clone()),
        );
        let executable = std::env::current_exe().unwrap();
        assert!(reveal_in_registered_application(&second, &file));
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(3)).unwrap(),
            (2, second.clone(), file.clone()),
        );
        assert!(!reveal_in_open_application(
            &executable.with_file_name("wrong-executable.exe"),
            &second,
            &file,
        ));
        assert!(!reveal_in_registered_application(&first, &file));

        first_registration.set_folders([first.as_path(), navigated.as_path()]);
        wait_for_registration(&navigated, first_window.id());
        wait_for_registration(&first, first_window.id());
        assert!(reveal_in_registered_application(&navigated, &background_file));
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(3)).unwrap(),
            (1, navigated.clone(), background_file),
        );
        first_registration.set_folder(Some(&navigated));
        let deadline = Instant::now() + Duration::from_secs(3);
        while !application_folder_browsers(&executable, &first).is_empty() {
            assert!(Instant::now() < deadline, "closed tab stayed registered");
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(!reveal_in_open_application(&executable, &first, &first_file));
        wait_for_registration(&navigated, first_window.id());
        wait_for_registration(&second, second_window.id());

        first_registration.set_folder(Some(&second));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let browsers = application_folder_browsers(&executable, &second);
            if [first_window.id(), second_window.id()]
                .iter()
                .all(|expected| browsers.iter().any(|(hwnd, _)| hwnd == expected))
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "both windows must publish the same folder"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
        let order = desktop_window_order();
        let expected = if order[&first_window.id()] < order[&second_window.id()] {
            1
        } else {
            2
        };
        assert!(reveal_in_registered_application(&second, &file));
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(3)).unwrap(),
            (expected, second.clone(), file.clone()),
        );
    }

    #[test]
    #[ignore = "uses a built reveal resident and an isolated reveal launcher fixture"]
    fn native_resident_launches_cold_selections_and_exits_on_owner_eof() {
        let executable = std::env::var_os("SUPEREXPLORER_RELEASE_REVEAL_HELPER")
            .map(PathBuf::from)
            .expect("path to the built shell reveal helper");
        let _apartment = crate::sta::ApartmentGuard::initialize().unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let folder = root.join("下載 資料");
        let second = root.join("文件 資料");
        std::fs::create_dir(&folder).unwrap();
        std::fs::create_dir(&second).unwrap();
        let item = folder.join("報告 å 📄.txt");
        let second_item = second.join("報告 å 📄.txt");
        std::fs::write(&item, "fixture").unwrap();
        std::fs::write(&second_item, "second fixture").unwrap();

        // Keep the recipient off the interactive desktop while exercising the
        // shipped helper's executable lookup and actual Windows argument passing.
        let helper = root.join("superexplorer-shell-reveal.exe");
        std::fs::copy(executable, &helper).unwrap();
        let source = root.join("launcher.rs");
        let capture = root.join("selection.txt");
        std::fs::write(
            &source,
            r#"
#![windows_subsystem = "windows"]
fn main() {
    let output = std::path::PathBuf::from(std::env::var_os("REVEAL_FIXTURE_CAPTURE").unwrap());
    let temp = output.with_extension("tmp");
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    std::fs::write(&temp, arguments.join("\n")).unwrap();
    std::fs::rename(temp, output).unwrap();
}
"#,
        )
        .unwrap();
        let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let compiled = Command::new(compiler)
            .arg(&source)
            .arg("-o")
            .arg(root.join("SuperExplorer.exe"))
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );

        let mut resident = Command::new(helper)
            .arg(format!("{}/", folder.display()).replace('\\', "/"))
            .arg(&folder)
            .arg(&second)
            .env("REVEAL_FIXTURE_CAPTURE", &capture)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        for (directory, file) in [(&folder, &item), (&second, &second_item)] {
            wait_for_matching_registration(directory, |hwnd| {
                let mut pid = 0;
                unsafe { GetWindowThreadProcessId(window_handle(hwnd), Some(&mut pid)) };
                pid == resident.id()
            });
            assert!(!capture.exists());
            let browser_parent = folder_pidl(directory, true).unwrap();
            let absolute_item = folder_pidl(file, false).unwrap();
            unsafe {
                SHOpenFolderAndSelectItems(browser_parent.0, Some(&[absolute_item.0.cast_const()]), 0)
                    .unwrap();
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            let arguments = loop {
                if let Ok(arguments) = std::fs::read_to_string(&capture) {
                    break arguments;
                }
                assert!(
                    Instant::now() < deadline,
                    "the cold-launch fixture never received the selected file"
                );
                std::thread::sleep(Duration::from_millis(30));
            };
            let arguments = arguments.lines().collect::<Vec<_>>();
            assert_eq!(arguments, ["/select,", file.to_str().unwrap()]);
            std::fs::remove_file(&capture).unwrap();
        }

        drop(resident.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(3);
        let status = loop {
            if let Some(status) = resident.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "the resident did not exit after its owner closed stdin"
            );
            std::thread::sleep(Duration::from_millis(30));
        };
        assert!(status.success());
    }

    #[test]
    #[ignore = "requires a running SuperExplorer fixture window and an absolute fixture file"]
    fn native_reveal_finds_a_running_application_window() {
        let _apartment = crate::sta::ApartmentGuard::initialize().unwrap();
        let item = std::env::var_os("SUPEREXPLORER_REVEAL_FIXTURE_FILE")
            .map(PathBuf::from)
            .expect("fixture file");
        let hwnd = std::env::var("SUPEREXPLORER_REVEAL_FIXTURE_HWND")
            .expect("fixture window handle")
            .parse::<u64>()
            .unwrap();
        let folder = item.parent().expect("fixture parent");
        wait_for_registration(folder, hwnd);
        let browser_parent = folder_pidl(folder, true).unwrap();
        let absolute_item = folder_pidl(&item, false).unwrap();
        unsafe {
            SHOpenFolderAndSelectItems(browser_parent.0, Some(&[absolute_item.0.cast_const()]), 0)
                .unwrap();
        }
    }
}
