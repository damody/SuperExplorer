//! Clean-room, application-owned presentation for an authoritative Shell `HMENU`.
//!
//! This module deliberately uses documented Win32/GDI APIs only. It never resolves or
//! declares Explorer's private immersive-menu helper ABI. The HMENU remains owned by the
//! caller and continues to define command identity, state, bitmaps and submenus.

#![allow(unsafe_code, reason = "documented Win32 popup and GDI boundary")]

use std::{ffi::c_void, mem::size_of, ptr::NonNull, sync::OnceLock};

use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BITMAP, BLACK_BRUSH, BLENDFUNCTION, BeginPaint,
            BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap,
            CreateCompatibleDC, CreateFontIndirectW, CreateFontW, CreateSolidBrush,
            DEFAULT_CHARSET, DEFAULT_GUI_FONT, DEFAULT_PITCH, DRAWSTATE_FLAGS, DSS_DISABLED,
            DSS_NORMAL, DST_BITMAP, DeleteDC, DeleteObject, DrawStateW, DrawTextW, EndPaint,
            FillRect, GetDC, GetMonitorInfoW, GetObjectW, GetStockObject, HBRUSH, HDC, HGDIOBJ,
            HMONITOR, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
            OUT_DEFAULT_PRECIS, PAINTSTRUCT, ReleaseDC, SRCCOPY, ScreenToClient, SelectObject,
            SetBkMode, SetTextColor, TRANSPARENT, UpdateWindow,
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::{AttachThreadInput, GetCurrentThreadId},
        },
        UI::{
            HiDpi::SystemParametersInfoForDpi,
            Input::KeyboardAndMouse::SetFocus,
            WindowsAndMessaging::{
                CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
                DestroyWindow, DispatchMessageW, GW_OWNER, GWLP_USERDATA, GetClassNameW,
                GetClientRect, GetCursorPos, GetForegroundWindow, GetMenuItemCount,
                GetMenuItemInfoW, GetMessageW, GetWindow, GetWindowLongPtrW, GetWindowRect,
                GetWindowThreadProcessId, HMENU, HWND_TOPMOST, LWA_ALPHA, MENU_ITEM_STATE,
                MENUITEMINFOW, MFS_CHECKED, MFS_DISABLED, MFS_GRAYED, MFT_OWNERDRAW, MFT_SEPARATOR,
                MIIM_BITMAP, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU, MSG,
                NONCLIENTMETRICSW, RegisterClassW, SPI_GETNONCLIENTMETRICS, SW_SHOW,
                SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
                SendMessageW, SetForegroundWindow, SetLayeredWindowAttributes, SetMenuItemInfoW,
                SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
                WA_INACTIVE, WM_ACTIVATE, WM_ACTIVATEAPP, WM_CANCELMODE, WM_CHAR, WM_DESTROY,
                WM_ERASEBKGND, WM_GETDLGCODE, WM_INITMENUPOPUP, WM_KEYDOWN, WM_LBUTTONDOWN,
                WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_PAINT, WM_RBUTTONDOWN,
                WM_TIMER, WNDCLASSW, WS_BORDER, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                WS_EX_TOPMOST, WS_POPUP,
            },
        },
    },
    core::{PCWSTR, PWSTR, w},
};

use crate::context_menu::{OwnedPopupActivation, PersistentPopupPublisher};

pub(crate) struct OwnedPopupPersistence {
    pub policies: Vec<OwnedPopupActivation>,
    pub publisher: PersistentPopupPublisher,
}

const VISUAL: explorer_model::ContextMenuVisualMetrics =
    explorer_model::WINDOWS_CONTEXT_MENU_VISUAL_METRICS;
const ROW_HEIGHT: i32 = VISUAL.row_height as i32;
const SEPARATOR_HEIGHT: i32 = VISUAL.separator_height as i32;
const MIN_WIDTH: i32 = VISUAL.minimum_width as i32;
const MAX_WIDTH: i32 = VISUAL.maximum_width as i32;
const ICON_SLOT: i32 = VISUAL.icon_gutter as i32;
const RIGHT_INSET: i32 = VISUAL.right_inset as i32;
const FONT_PX: i32 = VISUAL.font_size as i32;

const fn colorref(rgb: [u8; 3]) -> COLORREF {
    COLORREF((rgb[0] as u32) | ((rgb[1] as u32) << 8) | ((rgb[2] as u32) << 16))
}

const fn surface(dark: bool) -> COLORREF {
    colorref(if dark {
        explorer_model::WINDOWS_CONTEXT_MENU_DARK_PALETTE.surface
    } else {
        explorer_model::WINDOWS_CONTEXT_MENU_LIGHT_PALETTE.surface
    })
}

const fn hover(dark: bool) -> COLORREF {
    colorref(if dark {
        explorer_model::WINDOWS_CONTEXT_MENU_DARK_PALETTE.hover
    } else {
        explorer_model::WINDOWS_CONTEXT_MENU_LIGHT_PALETTE.hover
    })
}

const fn text_color(dark: bool) -> COLORREF {
    colorref(if dark {
        explorer_model::WINDOWS_CONTEXT_MENU_DARK_PALETTE.text
    } else {
        explorer_model::WINDOWS_CONTEXT_MENU_LIGHT_PALETTE.text
    })
}

const fn disabled_text(dark: bool) -> COLORREF {
    colorref(if dark {
        explorer_model::WINDOWS_CONTEXT_MENU_DARK_PALETTE.disabled_text
    } else {
        explorer_model::WINDOWS_CONTEXT_MENU_LIGHT_PALETTE.disabled_text
    })
}

const fn divider_color(dark: bool) -> COLORREF {
    colorref(if dark {
        explorer_model::WINDOWS_CONTEXT_MENU_DARK_PALETTE.divider
    } else {
        explorer_model::WINDOWS_CONTEXT_MENU_LIGHT_PALETTE.divider
    })
}

struct InputQueueAttachment {
    current: u32,
    owner: u32,
    attached: bool,
}

impl InputQueueAttachment {
    fn to_owner(owner: HWND) -> Self {
        let current = unsafe { GetCurrentThreadId() };
        let owner_thread = unsafe { GetWindowThreadProcessId(owner, None) };
        let attached = owner_thread != 0
            && owner_thread != current
            && unsafe { AttachThreadInput(current, owner_thread, true) }.as_bool();
        Self {
            current,
            owner: owner_thread,
            attached,
        }
    }
}

impl Drop for InputQueueAttachment {
    fn drop(&mut self) {
        if self.attached {
            let _ = unsafe { AttachThreadInput(self.current, self.owner, false) };
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PopupUnsupportedReason {
    InvalidMenu,
    EmptyMenu,
    EnumerationFailed,
    WindowClassFailed,
    WindowCreationFailed,
    MessageLoopFailed,
    CleanupFailed,
    UnsupportedOwnerDraw,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PopupTestFault {
    None,
    Apply,
    Message,
    Cleanup,
}

#[cfg(test)]
thread_local! {
    static POPUP_TEST_FAULT: std::cell::Cell<PopupTestFault> =
        const { std::cell::Cell::new(PopupTestFault::None) };
}

#[cfg(test)]
fn popup_test_fault_is(fault: PopupTestFault) -> bool {
    POPUP_TEST_FAULT.with(|current| current.get() == fault)
}

#[cfg(not(test))]
const fn popup_apply_fault() -> bool {
    false
}

#[cfg(test)]
fn popup_apply_fault() -> bool {
    popup_test_fault_is(PopupTestFault::Apply)
}

#[cfg(not(test))]
const fn popup_message_fault() -> bool {
    false
}

#[cfg(test)]
fn popup_message_fault() -> bool {
    popup_test_fault_is(PopupTestFault::Message)
}

#[cfg(not(test))]
const fn popup_cleanup_fault() -> bool {
    false
}

#[cfg(test)]
fn popup_cleanup_fault() -> bool {
    popup_test_fault_is(PopupTestFault::Cleanup)
}

#[derive(Debug)]
struct Row {
    id: u32,
    state: u32,
    kind: u32,
    submenu: HMENU,
    bitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    text: Vec<u16>,
    top: i32,
    height: i32,
    activation: OwnedPopupActivation,
    /// The Shell handler paints this row itself (`MFT_OWNERDRAW`); `item_data` is its cookie.
    owner_draw: bool,
    item_data: usize,
}

impl Row {
    fn separator(&self) -> bool {
        self.kind & MFT_SEPARATOR.0 != 0
    }

    fn disabled(&self) -> bool {
        self.state & (MFS_DISABLED.0 | MFS_GRAYED.0) != 0
    }

    fn checked(&self) -> bool {
        self.state & MFS_CHECKED.0 != 0
    }

    fn shows_check_mark(&self) -> bool {
        self.checked() && (self.bitmap.is_invalid() || (self.bitmap.0 as usize) <= 11)
    }
}

struct PopupState {
    menu: HMENU,
    rows: Vec<Row>,
    owner: HWND,
    dpi: u32,
    dark: bool,
    width: i32,
    height: i32,
    content_height: i32,
    scroll_y: i32,
    selected: Option<usize>,
    /// The highlight follows the mouse (true) or the keyboard (false). After the rows change,
    /// a mouse highlight belongs to the row under the cursor, a keyboard one to its label.
    selected_by_mouse: bool,
    pressed: Option<usize>,
    result: i32,
    replacement_point: Option<POINT>,
    deactivated: bool,
    hwnd: HWND,
    font: HGDIOBJ,
    font_owned: bool,
    prepared_frame: Option<BackBuffer>,
    shadows: Vec<HWND>,
    publisher: Option<PersistentPopupPublisher>,
    awaiting_update: bool,
    merged: bool,
    unrenderable_menu: Option<(HMENU, HWND)>,
}

pub(crate) struct PopupPresentation {
    pub(crate) command: i32,
    pub(crate) replacement_point: Option<POINT>,
    pub(crate) deactivated: bool,
    /// A progressive popup selected from the authoritative Shell menu, not the quick menu.
    pub(crate) full_phase: bool,
    /// The authoritative menu cannot be drawn by this presenter (owner-draw); the caller must
    /// present it with the native menu loop instead.
    pub(crate) unrenderable_menu: Option<(HMENU, HWND)>,
}

/// Thread message that wakes a progressive popup when its authoritative menu is ready.
pub(crate) const WM_PROGRESSIVE_MENU_READY: u32 =
    windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x03a1;

/// Authoritative-menu delivery for a popup that is already showing quick commands.
pub(crate) enum ProgressiveUpdate {
    /// `menu` stays owned by the producer until the popup returns. `command_owner` is the
    /// producer's apartment-owned window that forwards `IContextMenu3` popup messages.
    Menu { menu: HMENU, command_owner: HWND },
    /// The Shell menu failed or timed out; keep serving the quick commands.
    Unavailable,
}

// SAFETY: HMENU/HWND are process-wide USER handles; the receiver only reads them while the
// producer keeps them alive and pumps messages for its window.
unsafe impl Send for ProgressiveUpdate {}

impl Drop for PopupState {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            let _ = unsafe { DestroyWindow(self.hwnd) };
            self.hwnd = HWND::default();
        }
        if self.font_owned && !self.font.is_invalid() {
            let _ = unsafe { DeleteObject(self.font) };
        }
        for shadow in self.shadows.drain(..) {
            let _ = unsafe { DestroyWindow(shadow) };
        }
    }
}

thread_local! {
    /// Access keys typed while a progressive popup still shows its quick rows. The Shell's
    /// own items (New (W) among them) arrive moments later, and a fast W, F used to be lost:
    /// W matched nothing yet, so F was tried against the quick rows too. They are replayed in
    /// order once the authoritative menu is in place, and whatever follows a key that opens a
    /// submenu is handed to that submenu.
    static QUEUED_MNEMONICS: std::cell::RefCell<std::collections::VecDeque<char>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

const MAX_QUEUED_MNEMONICS: usize = 8;

fn has_queued_mnemonics() -> bool {
    QUEUED_MNEMONICS.with(|queue| !queue.borrow().is_empty())
}

fn clear_queued_mnemonics() {
    QUEUED_MNEMONICS.with(|queue| queue.borrow_mut().clear());
}

/// Handles one typed character: activates its row, or queues it while the authoritative
/// menu is still on its way (or while earlier keys are already waiting, to keep their order).
///
/// A quick row with a submenu is queued as well: before the Shell menu arrives its submenu is
/// only a placeholder (New (W) holds no Folder (F) yet), so the key waits for the real one.
fn handle_mnemonic(state: &mut PopupState, pressed: Option<char>) {
    let matched = mnemonic_match(&state.rows, pressed);
    let opens_placeholder = matched
        .and_then(|index| state.rows.get(index))
        .is_some_and(|row| !row.submenu.is_invalid());
    if state.awaiting_update && (has_queued_mnemonics() || matched.is_none() || opens_placeholder) {
        if let Some(pressed) = pressed {
            QUEUED_MNEMONICS.with(|queue| {
                let mut queue = queue.borrow_mut();
                if queue.len() < MAX_QUEUED_MNEMONICS {
                    queue.push_back(pressed);
                }
            });
        }
        return;
    }
    if let Some(index) = matched {
        activate(state, index);
    }
}

/// Replays queued access keys against the rows `state` shows now. Stops at the first key
/// that completes or opens something, leaving the rest for the submenu it opens; drops the
/// queue at the first key that matches nothing, as a native menu would.
fn replay_queued_mnemonics(state: &mut PopupState) {
    while state.result == 0 {
        let Some(pressed) = QUEUED_MNEMONICS.with(|queue| queue.borrow_mut().pop_front()) else {
            return;
        };
        let Some(index) = mnemonic_match(&state.rows, Some(pressed)) else {
            clear_queued_mnemonics();
            return;
        };
        activate(state, index);
    }
}

/// Detaches `hwnd` from every input context so an active IME cannot consume menu access
/// keys. Returns the context that was associated before, for callers that must restore it.
pub(crate) fn disable_ime(hwnd: HWND) -> windows::Win32::UI::Input::Ime::HIMC {
    // SAFETY: hwnd is a live window of this thread; a null context disables the IME for it.
    unsafe {
        windows::Win32::UI::Input::Ime::ImmAssociateContext(
            hwnd,
            windows::Win32::UI::Input::Ime::HIMC::default(),
        )
    }
}

pub(crate) fn present(
    menu: HMENU,
    owner: HWND,
    point: POINT,
    dpi: u32,
    dark: bool,
) -> Result<PopupPresentation, PopupUnsupportedReason> {
    present_with_owned_persistence(menu, owner, point, dpi, dark, None)
}

pub(crate) fn present_with_owned_persistence(
    menu: HMENU,
    owner: HWND,
    point: POINT,
    dpi: u32,
    dark: bool,
    persistence: Option<OwnedPopupPersistence>,
) -> Result<PopupPresentation, PopupUnsupportedReason> {
    present_with_rows(menu, owner, point, dpi, dark, persistence, None)
}

pub(crate) struct PreparedRows {
    state: Box<PopupState>,
    origin: POINT,
}

/// Builds the complete first frame without making a window visible or taking focus.
pub(crate) fn prepare_rows(
    menu: HMENU,
    owner: HWND,
    point: POINT,
    dpi: u32,
    dark: bool,
) -> Result<PreparedRows, PopupUnsupportedReason> {
    let mut state = popup_state(menu, owner, point, dpi, dark)?;
    let origin = popup_origin(
        point,
        state.width,
        state.height,
        monitor_work_area(point),
        dpi,
    );
    create_popup_window(&mut state, owner, origin)?;
    let dc = unsafe { GetDC(None) };
    if !dc.is_invalid() {
        let buffer = BackBuffer::new(dc, state.width, state.height);
        let _ = unsafe { ReleaseDC(None, dc) };
        if let Some(buffer) = buffer {
            let bounds = RECT {
                left: 0,
                top: 0,
                right: state.width,
                bottom: state.height,
            };
            draw_popup(buffer.dc, &bounds, &state);
            state.prepared_frame = Some(buffer);
        }
    }
    Ok(PreparedRows { state, origin })
}

pub(crate) fn present_with_rows(
    menu: HMENU,
    owner: HWND,
    point: POINT,
    dpi: u32,
    dark: bool,
    persistence: Option<OwnedPopupPersistence>,
    rows: Option<PreparedRows>,
) -> Result<PopupPresentation, PopupUnsupportedReason> {
    tracing::debug!(
        dpi,
        x = point.x,
        y = point.y,
        "opening application-owned popup"
    );
    let _input_queue = InputQueueAttachment::to_owner(owner);
    clear_queued_mnemonics();
    let presented = present_level(
        menu,
        owner,
        owner,
        point,
        dpi.max(96),
        dark,
        0,
        persistence,
        None,
        rows,
    );
    clear_queued_mnemonics();
    presented
}

/// Shows `quick` immediately, then swaps in the authoritative menu delivered through `updates`
/// without closing the popup. The caller's thread must own `owner`.
pub(crate) fn present_progressive(
    quick: HMENU,
    owner: HWND,
    point: POINT,
    dpi: u32,
    dark: bool,
    updates: &std::sync::mpsc::Receiver<ProgressiveUpdate>,
    on_visible: impl FnOnce(),
) -> Result<PopupPresentation, PopupUnsupportedReason> {
    let _input_queue = InputQueueAttachment::to_owner(owner);
    clear_queued_mnemonics();
    let mut on_visible = Some(on_visible);
    let mut notify = || {
        if let Some(callback) = on_visible.take() {
            callback();
        }
    };
    let result = present_level(
        quick,
        owner,
        owner,
        point,
        dpi.max(96),
        dark,
        0,
        None,
        Some((updates, &mut notify)),
        None,
    );
    clear_queued_mnemonics();
    result
}

fn popup_origin(point: POINT, width: i32, height: i32, work: Option<RECT>, dpi: u32) -> POINT {
    work.map_or_else(
        || clamp_to_monitor(point, width, height),
        |work| clamp_popup_to_work_area(point, width, height, work, dpi),
    )
}

fn create_popup_window(
    state: &mut PopupState,
    owner: HWND,
    origin: POINT,
) -> Result<(), PopupUnsupportedReason> {
    let class = ensure_class()?;
    let instance = unsafe { GetModuleHandleW(None) }
        .map_err(|_| PopupUnsupportedReason::WindowCreationFailed)?;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED,
            class,
            w!(""),
            WS_POPUP | WS_BORDER,
            origin.x,
            origin.y,
            state.width,
            state.height,
            Some(owner),
            None,
            Some(HINSTANCE(instance.0)),
            Some((&raw mut *state).cast::<c_void>()),
        )
    }
    .map_err(|_| PopupUnsupportedReason::WindowCreationFailed)?;
    state.hwnd = hwnd;
    // A menu takes access keys, never text. With a Chinese (or any other) IME active and no
    // English layout installed, the IME would turn W into a composition and the popup would
    // never receive WM_CHAR, so New (W) > Folder (F) silently did nothing. Without an input
    // context the keystrokes reach this window as plain characters, as in a native menu. The
    // context belongs to this window only and goes away with it.
    disable_ime(hwnd);
    unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA) }
        .map_err(|_| PopupUnsupportedReason::WindowCreationFailed)?;
    Ok(())
}

fn popup_height(work: Option<RECT>, content_height: i32, dpi: u32) -> i32 {
    work.map_or(content_height, |work| {
        content_height.min(
            (work.bottom - work.top)
                .saturating_sub(scale(8, dpi))
                .max(scale(ROW_HEIGHT, dpi)),
        )
    })
}

fn popup_state(
    menu: HMENU,
    command_owner: HWND,
    point: POINT,
    dpi: u32,
    dark: bool,
) -> Result<Box<PopupState>, PopupUnsupportedReason> {
    let (rows, width, content_height) = materialize(menu, dpi)?;
    let width = width_with_owner_drawn_rows(menu, command_owner, &rows, width, dpi);
    let height = popup_height(monitor_work_area(point), content_height, dpi);
    let font = create_menu_font(dpi);
    let (font, font_owned) = if font.is_invalid() {
        (unsafe { GetStockObject(DEFAULT_GUI_FONT) }, false)
    } else {
        (HGDIOBJ(font.0), true)
    };
    Ok(Box::new(PopupState {
        menu,
        rows,
        owner: command_owner,
        dpi,
        dark,
        width,
        height,
        content_height,
        scroll_y: 0,
        selected: None,
        selected_by_mouse: false,
        pressed: None,
        result: 0,
        replacement_point: None,
        deactivated: false,
        hwnd: HWND::default(),
        font,
        font_owned,
        prepared_frame: None,
        shadows: Vec::new(),
        publisher: None,
        awaiting_update: false,
        merged: true,
        unrenderable_menu: None,
    }))
}

#[allow(
    clippy::too_many_arguments,
    reason = "one recursive presenter shares every popup level's geometry and ownership"
)]
fn present_level(
    menu: HMENU,
    owner: HWND,
    command_owner: HWND,
    point: POINT,
    dpi: u32,
    dark: bool,
    depth: usize,
    persistence: Option<OwnedPopupPersistence>,
    progressive: Option<(
        &std::sync::mpsc::Receiver<ProgressiveUpdate>,
        &mut dyn FnMut(),
    )>,
    rows: Option<PreparedRows>,
) -> Result<PopupPresentation, PopupUnsupportedReason> {
    let (updates, mut on_visible) = progressive.map_or((None, None), |(updates, on_visible)| {
        (Some(updates), Some(on_visible))
    });

    if menu.is_invalid() || owner.is_invalid() || depth > 16 {
        return Err(PopupUnsupportedReason::InvalidMenu);
    }
    let (mut state, prepared_origin) = match rows {
        Some(PreparedRows { state, origin }) => (state, Some(origin)),
        None => (popup_state(menu, command_owner, point, dpi, dark)?, None),
    };
    if let Some(persistence) = persistence.as_ref() {
        apply_activation_policies(&mut state.rows, &persistence.policies);
        state.publisher = Some(persistence.publisher.clone());
    }
    state.awaiting_update = updates.is_some();
    state.merged = updates.is_none();
    let work = monitor_work_area(point);
    let height = popup_height(work, state.content_height, dpi);
    let resized = height != state.height;
    if resized {
        state.height = height;
        state.prepared_frame.take();
    }
    let width = state.width;
    if popup_apply_fault() {
        return Err(PopupUnsupportedReason::WindowCreationFailed);
    }
    let mut origin = popup_origin(point, width, height, work, dpi);
    let instance = unsafe { GetModuleHandleW(None) }
        .map_err(|_| PopupUnsupportedReason::WindowCreationFailed)?;
    if let Some(prepared_origin) = prepared_origin {
        if prepared_origin != origin || resized {
            unsafe {
                SetWindowPos(
                    state.hwnd,
                    None,
                    origin.x,
                    origin.y,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                )
            }
            .map_err(|_| PopupUnsupportedReason::WindowCreationFailed)?;
        }
    } else {
        create_popup_window(&mut state, owner, origin)?;
    }
    let hwnd = state.hwnd;
    // Deactivation can arrive while this window is still hidden during preparation.
    state.result = 0;
    state.deactivated = false;
    // Paint into the layered window while transparent. Showing a normal window first can
    // expose the background of the application underneath while the first frame is rendered.
    unsafe {
        // Map and paint without waiting for cross-thread foreground activation. The menu can
        // then reveal its complete first frame before taking keyboard focus.
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = InvalidateRect(Some(hwnd), None, false);
        let _ = UpdateWindow(hwnd);
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)
            .map_err(|_| PopupUnsupportedReason::WindowCreationFailed)?;
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        // The progressive presenter can miss an activation notification during a cross-STA
        // Shell call. Check actual activation until the menu window is destroyed.
        SetTimer(Some(hwnd), MENU_FOCUS_TIMER, 100, None);
    }
    tracing::debug!(
        rows = state.rows.len(),
        icons = state
            .rows
            .iter()
            .filter(|row| !row.bitmap.is_invalid())
            .count(),
        cached = updates.is_some(),
        "context menu first frame painted"
    );
    if let Some(on_visible) = on_visible.as_mut() {
        on_visible();
    }
    state.shadows = create_shadows(owner, origin, width, height, HINSTANCE(instance.0));
    unsafe {
        for shadow in &state.shadows {
            // Shadows must never activate: seven SW_SHOW calls repeatedly
            // synchronize focus with the app and stall large-directory menus.
            let _ = ShowWindow(*shadow, SW_SHOWNOACTIVATE);
        }
        // Shadows sit outside the popup rectangle, but keep the menu body above them.
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        );
    }
    tracing::debug!(
        rows = state.rows.len(),
        width,
        height,
        "application-owned popup is visible"
    );
    let mut message = MSG::default();
    let mut message_failed = false;
    if popup_message_fault() || popup_cleanup_fault() {
        state.result = -1;
        message_failed = popup_message_fault();
    }
    let mut width = width;
    while state.result == 0 {
        if state.awaiting_update
            && let Some(updates) = updates
            && let Ok(update) = updates.try_recv()
        {
            if let Some((next_origin, next_width)) =
                apply_progressive_update(&mut state, update, point, owner, origin)
            {
                origin = next_origin;
                width = next_width;
            }
            continue;
        }
        if !state.awaiting_update && has_queued_mnemonics() {
            // Keys typed before the Shell items arrived, or handed down by the parent menu
            // whose submenu this is.
            replay_queued_mnemonics(&mut state);
            if state.result > -2 {
                continue;
            }
            // A replayed key opened a submenu, which is presented after the next message:
            // wake the loop instead of waiting for more input.
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    Some(hwnd),
                    windows::Win32::UI::WindowsAndMessaging::WM_NULL,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        let status = unsafe { GetMessageW(&raw mut message, None, 0, 0) };
        if status.0 == -1 {
            state.result = -1;
            message_failed = true;
            break;
        }
        if status.0 == 0 {
            state.result = -1;
            break;
        }
        if message.hwnd == hwnd
            && message.message == WM_TIMER
            && message.wParam.0 == MENU_FOCUS_TIMER
        {
            check_popup_focus(hwnd, &mut state, unsafe { GetForegroundWindow() });
            continue;
        }
        // Replacement right-clicks are observed by the Shell adapter's low-level hook. The
        // adapter posts WM_CANCELMODE to the disposable Shell owner (the same contract used by
        // TrackPopupMenuEx), not to this application-owned presentation HWND. Consume that
        // thread message here so the old popup is fully torn down before the captured gesture is
        // replayed against the real application window.
        if message.message == WM_CANCELMODE
            || (message.message == WM_ACTIVATEAPP && message.wParam.0 == 0)
        {
            state.deactivated |= message.message == WM_ACTIVATEAPP;
            state.result = -1;
            continue;
        }
        if message.hwnd.is_invalid() && message.message == WM_PROGRESSIVE_MENU_READY {
            // Wake-up only; the update itself is drained from the channel at the loop head.
            continue;
        }
        if message.hwnd.is_invalid() && message.message == WM_KEYDOWN {
            unsafe {
                SendMessageW(hwnd, WM_KEYDOWN, Some(message.wParam), Some(message.lParam));
            }
        } else {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        if state.result < -1 {
            let index = usize::try_from((-state.result) - 2).unwrap_or(usize::MAX);
            state.result = 0;
            if let Some(row) = state.rows.get(index)
                && !row.submenu.is_invalid()
            {
                initialize_submenu(state.owner, row.submenu, index);
                let child_point = POINT {
                    x: origin.x.saturating_add(width - 2),
                    y: origin
                        .y
                        .saturating_add(row.top.saturating_sub(state.scroll_y)),
                };
                if let Ok(selected) = present_level(
                    row.submenu,
                    hwnd,
                    state.owner,
                    child_point,
                    dpi,
                    dark,
                    depth + 1,
                    None,
                    None,
                    None,
                ) {
                    if selected.deactivated {
                        state.deactivated = true;
                        state.result = -1;
                    } else if selected.command > 0 || selected.replacement_point.is_some() {
                        state.result = selected.command;
                        state.replacement_point = selected.replacement_point;
                    }
                }
                if state.result == 0 && unsafe { GetForegroundWindow() } == hwnd {
                    let _ = unsafe { SetFocus(Some(hwnd)) };
                }
            }
        }
    }
    // DestroyWindow can synchronously send WM_ACTIVATEAPP(false), which dismisses
    // the popup. Preserve the already completed selection before teardown.
    let command = state.result.max(0);
    let replacement_point = state.replacement_point;
    let deactivated = state.deactivated;
    let full_phase = state.merged;
    let unrenderable_menu = state.unrenderable_menu;
    let destroyed = unsafe {
        if !deactivated && GetForegroundWindow() == hwnd {
            // Escape (or a command) can close the window while it still owns activation.
            // Return directly to the invoking window, skipping the disposable Shell owner.
            let target = if depth == 0 {
                GetWindow(owner, GW_OWNER).unwrap_or(owner)
            } else {
                owner
            };
            let _ = SetForegroundWindow(target);
        }
        DestroyWindow(hwnd).is_ok()
    };
    if destroyed {
        state.hwnd = HWND::default();
    }
    if message_failed {
        return Err(PopupUnsupportedReason::MessageLoopFailed);
    }
    if !destroyed || popup_cleanup_fault() {
        return Err(PopupUnsupportedReason::CleanupFailed);
    }
    Ok(PopupPresentation {
        command,
        replacement_point,
        deactivated,
        full_phase,
        unrenderable_menu,
    })
}

/// Replaces the quick or remembered rows with the authoritative menu in the live popup.
/// Returns the new origin and width when the popup now presents `menu`.
///
/// When the rows look and lie exactly as before (the usual case with a remembered preview),
/// only command ids, handles and icons change: highlight, pressed row, scroll position and
/// shadows stay, and only rows that look different are repainted. Otherwise the popup keeps
/// the edge it was anchored to and scrolls rather than jumping, keeps the highlighted row by
/// label, and moves its shadows instead of recreating them.
fn apply_progressive_update(
    state: &mut PopupState,
    update: ProgressiveUpdate,
    point: POINT,
    owner: HWND,
    origin: POINT,
) -> Option<(POINT, i32)> {
    let ProgressiveUpdate::Menu {
        menu,
        command_owner,
    } = update
    else {
        tracing::info!("progressive context menu keeps quick commands; Shell menu unavailable");
        state.awaiting_update = false;
        return None;
    };
    state.awaiting_update = false;
    let started = std::time::Instant::now();
    let dpi = state.dpi;
    let (rows, width, content_height) = match materialize(menu, dpi) {
        Ok(materialized) => materialized,
        Err(reason) => {
            tracing::info!(
                ?reason,
                "keeping the visible context menu; its Shell update requires native rendering"
            );
            // The visible rows remain selectable. The caller resolves a selected label against
            // this live Shell menu and records that the next opening needs the native presenter.
            state.unrenderable_menu = Some((menu, command_owner));
            return None;
        }
    };
    let old_labels = selectable_labels(&state.rows);
    let new_labels = selectable_labels(&rows);
    let pressed = map_row_by_label(&old_labels, state.pressed, &new_labels);
    state.menu = menu;
    state.owner = command_owner;
    state.merged = true;
    if width == state.width
        && content_height == state.content_height
        && let Some(changed) = changed_rows(&state.rows, &rows)
    {
        // Same geometry: swap identities in place and repaint only what looks different.
        let mut dirty = changed;
        let selected = if state.selected_by_mouse {
            state
                .selected
                .filter(|index| new_labels.get(*index).is_some_and(Option::is_some))
        } else {
            map_row_by_label(&old_labels, state.selected, &new_labels)
        };
        dirty.extend(state.selected);
        dirty.extend(selected);
        dirty.extend(state.pressed);
        state.rows = rows;
        state.selected = selected;
        state.pressed = pressed;
        let spans = row_spans(&state.rows);
        for index in dirty {
            if let Some((top, height)) = spans.get(index).copied()
                && let Some(rect) =
                    visible_row_rect(top, height, state.scroll_y, state.width, state.height)
            {
                let _ = unsafe { InvalidateRect(Some(state.hwnd), Some(&raw const rect), false) };
            }
        }
        tracing::info!(
            seamless = true,
            rows = state.rows.len(),
            apply_us = started.elapsed().as_micros(),
            "progressive context menu merged the Shell menu"
        );
        return None;
    }
    let work = monitor_work_area(point);
    let (next_origin, height) = work.map_or_else(
        || {
            let origin = clamp_to_monitor(point, width, content_height);
            (origin, content_height)
        },
        |work| stable_placement(origin, point, width, content_height, work, dpi),
    );
    let mouse_selection = state.selected_by_mouse;
    let hovered = state
        .selected
        .and_then(|index| state.rows.get(index))
        .map(|row| {
            row.top
                .saturating_sub(state.scroll_y)
                .saturating_add(origin.y.saturating_sub(next_origin.y))
        });
    let mapped = map_row_by_label(&old_labels, state.selected, &new_labels);
    let shown_height = state.height;
    state.rows = rows;
    state.width = width;
    state.height = height;
    state.content_height = content_height;
    state.pressed = pressed;
    let maximum_scroll = content_height.saturating_sub(height).max(0);
    state.scroll_y = 0;
    state.selected = None;
    if let Some(index) = mapped {
        if mouse_selection {
            // Keep the hovered row under the cursor when scrolling can do that.
            if let (Some(visible_top), Some(row)) = (hovered, state.rows.get(index)) {
                let scroll = row.top.saturating_sub(visible_top);
                if (0..=maximum_scroll).contains(&scroll) {
                    state.scroll_y = scroll;
                    state.selected = Some(index);
                }
            }
        } else {
            state.selected = Some(index);
            ensure_row_visible(state, index);
        }
    }
    unsafe {
        let _ = SetWindowPos(
            state.hwnd,
            Some(HWND_TOPMOST),
            next_origin.x,
            next_origin.y,
            width,
            height,
            SWP_NOACTIVATE,
        );
    }
    if mouse_selection && state.selected.is_none() {
        // The rows under the cursor changed: highlight whatever is there now.
        let mut cursor = POINT::default();
        if unsafe { GetCursorPos(&raw mut cursor) }.is_ok()
            && unsafe { ScreenToClient(state.hwnd, &raw mut cursor) }.as_bool()
            && cursor.x >= 0
            && cursor.x < width
        {
            state.selected = hit_test(&state.rows, cursor.y.saturating_add(state.scroll_y))
                .filter(|index| new_labels.get(*index).is_some_and(Option::is_some));
        }
    }
    if !move_shadows(&state.shadows, next_origin, width, height) {
        for shadow in state.shadows.drain(..) {
            let _ = unsafe { DestroyWindow(shadow) };
        }
        if let Ok(instance) = unsafe { GetModuleHandleW(None) } {
            state.shadows =
                create_shadows(owner, next_origin, width, height, HINSTANCE(instance.0));
            for shadow in &state.shadows {
                let _ = unsafe { ShowWindow(*shadow, SW_SHOWNOACTIVATE) };
            }
        }
    }
    let _ = unsafe { InvalidateRect(Some(state.hwnd), None, false) };
    tracing::info!(
        seamless = false,
        rows = state.rows.len(),
        moved_px = next_origin.y.saturating_sub(origin.y),
        resized_px = height.saturating_sub(shown_height),
        apply_us = started.elapsed().as_micros(),
        "progressive context menu merged the Shell menu"
    );
    Some((next_origin, width))
}

/// Normalized labels of the rows a highlight or press can land on; `None` for separators and
/// disabled rows.
fn selectable_labels(rows: &[Row]) -> Vec<Option<String>> {
    rows.iter()
        .map(|row| {
            (!row.separator() && !row.disabled()).then(|| {
                crate::context_menu_cache::normalize_label(&String::from_utf16_lossy(&row.text))
            })
        })
        .collect()
}

/// The row in `new` with the label of `old[index]`. Repeated labels match by occurrence, so the
/// second "Open" stays the second one.
fn map_row_by_label(
    old: &[Option<String>],
    index: Option<usize>,
    new: &[Option<String>],
) -> Option<usize> {
    let label = old.get(index?)?.as_ref()?;
    let occurrence = old[..index?]
        .iter()
        .filter(|candidate| candidate.as_ref() == Some(label))
        .count();
    new.iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.as_ref() == Some(label))
        .nth(occurrence)
        .map(|(position, _)| position)
}

fn row_spans(rows: &[Row]) -> Vec<(i32, i32)> {
    rows.iter().map(|row| (row.top, row.height)).collect()
}

/// Rows whose appearance differs between two materializations with the same layout, or `None`
/// when the layout itself (row count, positions, heights) differs.
fn changed_rows(old: &[Row], new: &[Row]) -> Option<Vec<usize>> {
    if row_spans(old) != row_spans(new) {
        return None;
    }
    Some(
        old.iter()
            .zip(new)
            .enumerate()
            .filter(|(_, (old, new))| {
                old.text != new.text
                    || old.state != new.state
                    || old.kind != new.kind
                    || old.bitmap != new.bitmap
                    || old.submenu.is_invalid() != new.submenu.is_invalid()
            })
            .map(|(index, _)| index)
            .collect(),
    )
}

/// The client rectangle a row occupies at `scroll_y`, clipped to the view; `None` when it is
/// scrolled out of view.
fn visible_row_rect(
    top: i32,
    height: i32,
    scroll_y: i32,
    width: i32,
    view_height: i32,
) -> Option<RECT> {
    let top = top.saturating_sub(scroll_y);
    let bottom = top.saturating_add(height);
    (bottom > 0 && top < view_height && width > 0).then_some(RECT {
        left: 0,
        top: top.max(0),
        right: width,
        bottom: bottom.min(view_height),
    })
}

/// Rectangles to repaint when the highlight moves from `old` to `new`.
fn hover_invalidation(
    spans: &[(i32, i32)],
    old: Option<usize>,
    new: Option<usize>,
    scroll_y: i32,
    width: i32,
    view_height: i32,
) -> Vec<RECT> {
    if old == new {
        return Vec::new();
    }
    [old, new]
        .into_iter()
        .flatten()
        .filter_map(|index| spans.get(index))
        .filter_map(|(top, height)| visible_row_rect(*top, *height, scroll_y, width, view_height))
        .collect()
}

fn invalidate_hover(state: &PopupState, old: Option<usize>, new: Option<usize>) {
    for rect in hover_invalidation(
        &row_spans(&state.rows),
        old,
        new,
        state.scroll_y,
        state.width,
        state.height,
    ) {
        let _ = unsafe { InvalidateRect(Some(state.hwnd), Some(&raw const rect), false) };
    }
}

/// Fewest rows a popup kept at its shown position must still show before it is moved instead.
const STABLE_MINIMUM_ROWS: i32 = 8;

/// Where a popup goes when its rows change after it was shown at `shown`.
///
/// A popup jumping (hundreds of pixels up, to fit a taller menu below the cursor) is far more
/// disorienting than one that scrolls, so it stays where it is, as tall as the work area allows
/// below that edge, as long as that still shows the whole menu or at least
/// [`STABLE_MINIMUM_ROWS`] rows. Only a popup that would become a sliver is placed afresh, the
/// way a new popup at `point` would be. Horizontally it moves only to stay on screen.
fn stable_placement(
    shown: POINT,
    point: POINT,
    width: i32,
    content_height: i32,
    work: RECT,
    dpi: u32,
) -> (POINT, i32) {
    let fresh_height = content_height.min(
        (work.bottom - work.top)
            .saturating_sub(scale(8, dpi))
            .max(scale(ROW_HEIGHT, dpi)),
    );
    let fresh = clamp_popup_to_work_area(point, width, fresh_height, work, dpi);
    let right_shadow = scale(i32::from(VISUAL.right_shadow_extent), dpi);
    let bottom_shadow = scale(i32::from(VISUAL.bottom_shadow_extent), dpi);
    let x = shown
        .x
        .min(
            work.right
                .saturating_sub(width)
                .saturating_sub(right_shadow),
        )
        .max(work.left);
    let available = work
        .bottom
        .saturating_sub(bottom_shadow)
        .saturating_sub(shown.y);
    let usable = fresh_height.min(scale(ROW_HEIGHT * STABLE_MINIMUM_ROWS, dpi) + scale(6, dpi));
    if shown.y >= work.top && available >= usable {
        return (POINT { x, y: shown.y }, fresh_height.min(available));
    }
    (fresh, fresh_height)
}

/// Lets the submenu's `IContextMenu3` fill it before it is shown.
///
/// This blocks the popup until the owner's thread has handled the message. A lazy Shell
/// submenu costs 2-95 ms the first time it is filled (Open with, Send to; New took 330 ms in a
/// cold process) and microseconds afterwards, so the progressive Shell thread fills them in the
/// background right after delivering its menu (see `ProgressiveProducer::present`) and this
/// call is normally cheap by the time a user opens one.
fn initialize_submenu(owner: HWND, submenu: HMENU, index: usize) {
    let started = std::time::Instant::now();
    unsafe {
        SendMessageW(
            owner,
            WM_INITMENUPOPUP,
            Some(WPARAM(submenu.0 as usize)),
            Some(LPARAM(index as isize)),
        );
    }
    tracing::debug!(
        elapsed_us = started.elapsed().as_micros(),
        "popup submenu initialized by its owner"
    );
}

fn create_menu_font(dpi: u32) -> windows::Win32::Graphics::Gdi::HFONT {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    let system_font = unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some((&mut metrics as *mut NONCLIENTMETRICSW).cast()),
            0,
            dpi,
        )
    }
    .map(|_| unsafe { CreateFontIndirectW(&metrics.lfMenuFont) })
    .unwrap_or_default();
    if !system_font.is_invalid() {
        return system_font;
    }

    unsafe {
        CreateFontW(
            -scale(FONT_PX, dpi),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            u32::from(DEFAULT_PITCH.0),
            w!("Segoe UI"),
        )
    }
}

fn materialize(menu: HMENU, dpi: u32) -> Result<(Vec<Row>, i32, i32), PopupUnsupportedReason> {
    let count = unsafe { GetMenuItemCount(Some(menu)) };
    if count < 0 {
        return Err(PopupUnsupportedReason::EnumerationFailed);
    }
    if count == 0 {
        return Err(PopupUnsupportedReason::EmptyMenu);
    }
    let mut rows = Vec::with_capacity(count as usize);
    let mut top = scale(3, dpi);
    let mut longest = 0usize;
    for position in 0..u32::try_from(count).unwrap_or(0) {
        let mask = MIIM_FTYPE
            | MIIM_STATE
            | MIIM_ID
            | MIIM_SUBMENU
            | MIIM_BITMAP
            | MIIM_STRING
            | windows::Win32::UI::WindowsAndMessaging::MIIM_DATA;
        let mut info = MENUITEMINFOW {
            cbSize: u32::try_from(size_of::<MENUITEMINFOW>()).unwrap_or(u32::MAX),
            fMask: mask,
            ..Default::default()
        };
        unsafe { GetMenuItemInfoW(menu, position, true, &raw mut info) }
            .map_err(|_| PopupUnsupportedReason::EnumerationFailed)?;
        // Falling back to the system menu for these rows is not an option in dark mode: one
        // owner-drawn row makes Windows paint the whole native menu in the classic light style.
        let owner_draw = info.fType.0 & MFT_OWNERDRAW.0 != 0;
        if info.hbmpItem == windows::Win32::UI::WindowsAndMessaging::HBMMENU_CALLBACK {
            // The callback image needs an owner-draw pass of its own; the label stands alone.
            info.hbmpItem = Default::default();
        }
        let mut text = Vec::new();
        if !owner_draw {
            // An owner-drawn row has no label: its type data is the handler's private cookie.
            text = vec![0u16; usize::try_from(info.cch).unwrap_or(0).saturating_add(2)];
            info.dwTypeData = PWSTR(text.as_mut_ptr());
            info.cch = u32::try_from(text.len()).unwrap_or(u32::MAX);
            unsafe { GetMenuItemInfoW(menu, position, true, &raw mut info) }
                .map_err(|_| PopupUnsupportedReason::EnumerationFailed)?;
            text.truncate(usize::try_from(info.cch).unwrap_or(0));
        }
        longest = longest.max(text.len());
        let height = scale(
            if info.fType.0 & MFT_SEPARATOR.0 != 0 {
                SEPARATOR_HEIGHT
            } else {
                ROW_HEIGHT
            },
            dpi,
        );
        rows.push(Row {
            id: info.wID,
            state: info.fState.0,
            kind: info.fType.0,
            submenu: info.hSubMenu,
            bitmap: info.hbmpItem,
            text,
            top,
            height,
            activation: OwnedPopupActivation::Terminal,
            owner_draw,
            item_data: info.dwItemData,
        });
        top = top.saturating_add(height);
    }
    let estimated_text = i32::try_from(longest)
        .unwrap_or(i32::MAX)
        .saturating_mul(scale(7, dpi));
    let width = scale(MIN_WIDTH, dpi)
        .max(scale(ICON_SLOT + RIGHT_INSET, dpi).saturating_add(estimated_text))
        .min(scale(MAX_WIDTH, dpi));
    Ok((rows, width, top.saturating_add(scale(3, dpi))))
}

const MENU_POPUP_CLASS: PCWSTR = w!("SuperExplorer.ImmersivePopup.v1");

fn ensure_class() -> Result<PCWSTR, PopupUnsupportedReason> {
    static CLASS: OnceLock<Result<(), ()>> = OnceLock::new();
    let result = CLASS.get_or_init(|| {
        let instance = unsafe { GetModuleHandleW(None) }.map_err(|_| ())?;
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: HINSTANCE(instance.0),
            hCursor: unsafe {
                windows::Win32::UI::WindowsAndMessaging::LoadCursorW(
                    None,
                    windows::Win32::UI::WindowsAndMessaging::IDC_ARROW,
                )
            }
            .unwrap_or_default(),
            lpszClassName: MENU_POPUP_CLASS,
            ..Default::default()
        };
        let atom = unsafe { RegisterClassW(&raw const class) };
        let shadow = WNDCLASSW {
            lpfnWndProc: Some(shadow_proc),
            hInstance: HINSTANCE(instance.0),
            hbrBackground: HBRUSH(unsafe { GetStockObject(BLACK_BRUSH) }.0),
            lpszClassName: w!("SuperExplorer.ImmersivePopupShadow.v1"),
            ..Default::default()
        };
        let shadow_atom = unsafe { RegisterClassW(&raw const shadow) };
        if atom == 0 || shadow_atom == 0 {
            Err(())
        } else {
            Ok(())
        }
    });
    result
        .as_ref()
        .map_err(|_| PopupUnsupportedReason::WindowClassFailed)?;
    Ok(w!("SuperExplorer.ImmersivePopup.v1"))
}

/// Screen rectangles and opacities of the seven shadow strips around a popup: four below it,
/// three along its right edge.
fn shadow_rects(origin: POINT, width: i32, height: i32) -> Vec<(RECT, u8)> {
    let strip = |x: i32, y: i32, w: i32, h: i32| RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    let mut rects = Vec::with_capacity(7);
    for (index, alpha) in [30_u8, 22, 15, 8].into_iter().enumerate() {
        let offset = i32::try_from(index).unwrap_or(0) * 2;
        rects.push((
            strip(origin.x + 2, origin.y + height + offset, width + 5, 2),
            alpha,
        ));
    }
    for (index, alpha) in [26_u8, 17, 9].into_iter().enumerate() {
        let offset = i32::try_from(index).unwrap_or(0) * 2;
        rects.push((
            strip(
                origin.x + width + offset,
                origin.y + 5,
                2,
                (height - 8).max(1),
            ),
            alpha,
        ));
    }
    rects
}

fn create_shadows(
    owner: HWND,
    origin: POINT,
    width: i32,
    height: i32,
    instance: HINSTANCE,
) -> Vec<HWND> {
    let mut windows = Vec::new();
    let style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TOPMOST;
    for (rect, alpha) in shadow_rects(origin, width, height) {
        if let Ok(window) = unsafe {
            CreateWindowExW(
                style,
                w!("SuperExplorer.ImmersivePopupShadow.v1"),
                w!(""),
                WS_POPUP,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                Some(owner),
                None,
                Some(instance),
                None,
            )
        } {
            let _ = unsafe { SetLayeredWindowAttributes(window, COLORREF(0), alpha, LWA_ALPHA) };
            windows.push(window);
        }
    }
    windows
}

/// Moves existing shadow strips to a popup's new rectangle. Returns false when some strip is
/// missing (its creation failed), in which case the caller recreates them.
fn move_shadows(shadows: &[HWND], origin: POINT, width: i32, height: i32) -> bool {
    let rects = shadow_rects(origin, width, height);
    if shadows.len() != rects.len() {
        return false;
    }
    for (shadow, (rect, _)) in shadows.iter().zip(rects) {
        let _ = unsafe {
            SetWindowPos(
                *shadow,
                None,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        };
    }
    true
}

unsafe extern "system" fn shadow_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize) };
    }
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    let Some(mut state) = NonNull::new(pointer as *mut PopupState) else {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    };
    let state = unsafe { state.as_mut() };
    match message {
        0x01E1 => LRESULT(state.menu.0 as isize),
        0x0451 => {
            ensure_row_visible(state, wparam.0);
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            state.rows.get(wparam.0).map_or(LRESULT(-1), |row| {
                let visible_top = row.top.saturating_sub(state.scroll_y);
                LRESULT(((row.height as isize & 0xffff) << 16) | (visible_top as isize & 0xffff))
            })
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint(hwnd, state);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let y = i32::from(i16::from_le_bytes(((lparam.0 >> 16) as u16).to_le_bytes()));
            let next = hit_test(&state.rows, y.saturating_add(state.scroll_y))
                .filter(|index| !state.rows[*index].separator());
            if next != state.selected {
                // Only the two rows whose highlight changed are repainted, not the whole popup.
                let previous = state.selected;
                state.selected = next;
                invalidate_hover(state, previous, next);
            }
            state.selected_by_mouse = true;
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = i32::from(i16::from_le_bytes((lparam.0 as u16).to_le_bytes()));
            let y = i32::from(i16::from_le_bytes(((lparam.0 >> 16) as u16).to_le_bytes()));
            if x < 0 || y < 0 || x >= state.width || y >= state.height {
                state.deactivated = true;
                state.result = -1;
            } else if let Some(index) = hit_test(&state.rows, y.saturating_add(state.scroll_y)) {
                if !state.rows[index].separator() && !state.rows[index].disabled() {
                    let previous = state.selected;
                    state.selected = Some(index);
                    state.selected_by_mouse = true;
                    state.pressed = Some(index);
                    invalidate_hover(state, previous, Some(index));
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let y = i32::from(i16::from_le_bytes(((lparam.0 >> 16) as u16).to_le_bytes()));
            let released = hit_test(&state.rows, y.saturating_add(state.scroll_y));
            if let Some(index) = state.pressed.take()
                && released == Some(index)
            {
                activate(state, index);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = i32::from(i16::from_le_bytes(((wparam.0 >> 16) as u16).to_le_bytes()));
            let rows = -(delta / 120);
            scroll_by(state, rows.saturating_mul(scale(ROW_HEIGHT * 3, state.dpi)));
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            // LPARAM coordinates from a captured message are unreliable after attaching input
            // queues across the broker/app process boundary. Compare physical cursor and popup
            // rectangles instead—the same coordinate space later consumed by SendInput.
            let mut point = POINT::default();
            let mut popup_rect = RECT::default();
            if unsafe { GetCursorPos(&raw mut point) }.is_ok()
                && unsafe { GetWindowRect(hwnd, &raw mut popup_rect) }.is_ok()
                && (point.x < popup_rect.left
                    || point.y < popup_rect.top
                    || point.x >= popup_rect.right
                    || point.y >= popup_rect.bottom)
            {
                state.replacement_point = Some(point);
            }
            state.result = -1;
            LRESULT(0)
        }
        WM_CANCELMODE => {
            // Windows also sends this while deactivating a window. A replacement click is
            // recorded separately by actual pointer input or the Shell adapter's replay hook.
            dismiss_deactivated_popup(hwnd, state);
            LRESULT(0)
        }
        WM_ACTIVATEAPP if wparam.0 == 0 => {
            // Match native popup lifetime: switching to another application dismisses this menu
            // without manufacturing a replacement gesture or invoking the selected row.
            dismiss_deactivated_popup(hwnd, state);
            LRESULT(0)
        }
        WM_ACTIVATE if wparam.0 as u16 == WA_INACTIVE as u16 => {
            // Without mouse capture, Windows delivers an outside click to its real target.
            check_popup_focus(hwnd, state, HWND(lparam.0 as *mut c_void));
            LRESULT(0)
        }
        WM_CHAR => {
            handle_mnemonic(state, char::from_u32(wparam.0 as u32));
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let (previous, scroll) = (state.selected, state.scroll_y);
            match wparam.0 as u32 {
                0x1B => state.result = -1,
                0x26 => {
                    move_selection(state, -1);
                    state.selected_by_mouse = false;
                    ensure_selection_visible(state);
                }
                0x28 => {
                    move_selection(state, 1);
                    state.selected_by_mouse = false;
                    ensure_selection_visible(state);
                }
                0x20 | 0x27 | 0x0D => {
                    if let Some(index) = state.selected {
                        activate(state, index);
                    }
                }
                _ => {}
            }
            if state.scroll_y == scroll {
                invalidate_hover(state, previous, state.selected);
            } else {
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_GETDLGCODE => LRESULT(4),
        WM_DESTROY => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn is_menu_window(window: HWND) -> bool {
    let mut class = [0; 64];
    let len = unsafe { GetClassNameW(window, &mut class) };
    len > 0 && &class[..len as usize] == unsafe { MENU_POPUP_CLASS.as_wide() }
}

const MENU_FOCUS_TIMER: usize = 1;

fn is_menu_descendant(mut child: HWND, parent: HWND) -> bool {
    while is_menu_window(child) {
        let Ok(owner) = (unsafe { GetWindow(child, GW_OWNER) }) else {
            return false;
        };
        if owner == parent {
            return true;
        }
        child = owner;
    }
    false
}

fn check_popup_focus(hwnd: HWND, state: &mut PopupState, foreground: HWND) {
    if state.result != 0 || foreground == hwnd || is_menu_descendant(foreground, hwnd) {
        return;
    }
    if is_menu_window(foreground) && is_menu_descendant(hwnd, foreground) {
        // Returning to a parent menu closes only the submenu.
        state.result = -1;
        wake_popup(hwnd);
    } else {
        dismiss_deactivated_popup(hwnd, state);
    }
}

fn dismiss_deactivated_popup(hwnd: HWND, state: &mut PopupState) {
    state.deactivated = true;
    state.result = -1;
    wake_popup(hwnd);
}

fn wake_popup(hwnd: HWND) {
    // Activation can be delivered as a sent message while GetMessage is blocked. Wake the
    // modal loop even when the outside mouse click was delivered to a different window.
    let _ = unsafe {
        windows::Win32::UI::WindowsAndMessaging::PostMessageW(
            Some(hwnd),
            windows::Win32::UI::WindowsAndMessaging::WM_NULL,
            WPARAM(0),
            LPARAM(0),
        )
    };
}

#[cfg(test)]
fn dismissal_message(message: u32) -> bool {
    matches!(message, WM_ACTIVATEAPP | WM_CANCELMODE | WM_RBUTTONDOWN)
}

fn activate(state: &mut PopupState, index: usize) {
    let (persistent, command_id, has_submenu, next_checked) = {
        let Some(row) = state.rows.get(index) else {
            return;
        };
        if row.disabled() || row.separator() {
            return;
        }
        (
            row.activation == OwnedPopupActivation::PersistentToggle && row.submenu.is_invalid(),
            row.id,
            !row.submenu.is_invalid(),
            !row.checked(),
        )
    };
    state.selected = Some(index);
    if persistent {
        let Some(command_index) = command_row_index(&state.rows, index) else {
            state.result = -1;
            return;
        };
        if !set_row_checked(state, index, next_checked) {
            state.result = -1;
            return;
        }
        let Some(publisher) = state.publisher.as_ref() else {
            state.result = -1;
            return;
        };
        if publisher.publish(command_index, next_checked).is_err() {
            state.result = -1;
        }
        return;
    }
    state.result = if has_submenu {
        -(i32::try_from(index).unwrap_or(i32::MAX).saturating_add(2))
    } else {
        i32::try_from(command_id).unwrap_or(0)
    };
}

fn apply_activation_policies(rows: &mut [Row], policies: &[OwnedPopupActivation]) {
    let mut command_index = 0_usize;
    for row in rows {
        if row.separator() {
            continue;
        }
        if let Some(policy) = policies.get(command_index) {
            row.activation = *policy;
        }
        command_index = command_index.saturating_add(1);
    }
}

fn command_row_index(rows: &[Row], row_index: usize) -> Option<usize> {
    let row = rows.get(row_index)?;
    if row.separator() {
        return None;
    }
    Some(
        rows[..row_index]
            .iter()
            .filter(|candidate| !candidate.separator())
            .count(),
    )
}

fn set_row_checked(state: &mut PopupState, index: usize, checked: bool) -> bool {
    let Some(row) = state.rows.get_mut(index) else {
        return false;
    };
    if checked {
        row.state |= MFS_CHECKED.0;
    } else {
        row.state &= !MFS_CHECKED.0;
    }
    let info = MENUITEMINFOW {
        cbSize: u32::try_from(size_of::<MENUITEMINFOW>()).unwrap_or(u32::MAX),
        fMask: MIIM_STATE,
        fState: MENU_ITEM_STATE(row.state),
        ..Default::default()
    };
    let updated = unsafe { SetMenuItemInfoW(state.menu, row.id, false, &raw const info) }.is_ok();
    if updated && !state.hwnd.is_invalid() {
        let _ = unsafe { InvalidateRect(Some(state.hwnd), None, false) };
    }
    updated
}

fn move_selection(state: &mut PopupState, delta: i32) {
    if state.rows.is_empty() {
        return;
    }
    let mut index = state
        .selected
        .map_or(if delta > 0 { -1 } else { 0 }, |value| value as i32);
    for _ in 0..state.rows.len() {
        index = (index + delta).rem_euclid(state.rows.len() as i32);
        let row = &state.rows[index as usize];
        if !row.separator() && !row.disabled() {
            state.selected = Some(index as usize);
            return;
        }
    }
}

fn hit_test(rows: &[Row], y: i32) -> Option<usize> {
    rows.iter()
        .position(|row| y >= row.top && y < row.top.saturating_add(row.height))
}

fn scroll_by(state: &mut PopupState, delta: i32) {
    let maximum = state.content_height.saturating_sub(state.height).max(0);
    state.scroll_y = state.scroll_y.saturating_add(delta).clamp(0, maximum);
}

fn ensure_selection_visible(state: &mut PopupState) {
    let Some(index) = state.selected else {
        return;
    };
    ensure_row_visible(state, index);
}

fn ensure_row_visible(state: &mut PopupState, index: usize) {
    let Some(row) = state.rows.get(index) else {
        return;
    };
    let padding = scale(3, state.dpi);
    if row.top < state.scroll_y.saturating_add(padding) {
        state.scroll_y = row.top.saturating_sub(padding);
    } else if row.top.saturating_add(row.height)
        > state
            .scroll_y
            .saturating_add(state.height)
            .saturating_sub(padding)
    {
        state.scroll_y = row
            .top
            .saturating_add(row.height)
            .saturating_add(padding)
            .saturating_sub(state.height);
    }
    let maximum = state.content_height.saturating_sub(state.height).max(0);
    state.scroll_y = state.scroll_y.clamp(0, maximum);
}

fn mnemonic_match(rows: &[Row], pressed: Option<char>) -> Option<usize> {
    let pressed = pressed?.to_lowercase().next()?;
    let mut matches = rows.iter().enumerate().filter_map(|(index, row)| {
        if row.separator() || row.disabled() {
            return None;
        }
        let label = String::from_utf16_lossy(&row.text);
        let mut characters = label.chars();
        while let Some(character) = characters.next() {
            if character == '&' {
                let mnemonic = characters.next()?;
                if mnemonic != '&' && mnemonic.to_lowercase().next() == Some(pressed) {
                    return Some(index);
                }
            }
        }
        None
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

/// An off-screen copy of the popup client area, so a repaint never shows a half-drawn frame
/// (background filled, text not yet drawn) on screen. Created per paint: a popup paints only
/// when its highlight or rows change, and the small bitmap costs far less than that frame.
struct BackBuffer {
    dc: HDC,
    bitmap: HGDIOBJ,
    previous: HGDIOBJ,
}

impl BackBuffer {
    fn new(window_dc: HDC, width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let dc = unsafe { CreateCompatibleDC(Some(window_dc)) };
        if dc.is_invalid() {
            return None;
        }
        let bitmap = unsafe { CreateCompatibleBitmap(window_dc, width, height) };
        if bitmap.is_invalid() {
            let _ = unsafe { DeleteDC(dc) };
            return None;
        }
        let previous = unsafe { SelectObject(dc, HGDIOBJ(bitmap.0)) };
        Some(Self {
            dc,
            bitmap: HGDIOBJ(bitmap.0),
            previous,
        })
    }
}

impl Drop for BackBuffer {
    fn drop(&mut self) {
        // Deselect before deleting: a bitmap selected into a DC cannot be deleted.
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.dc);
        }
    }
}

fn paint(hwnd: HWND, state: &mut PopupState) {
    let mut paint = PAINTSTRUCT::default();
    let window_dc = unsafe { BeginPaint(hwnd, &raw mut paint) };
    let mut client = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &raw mut client) };
    let dirty = paint.rcPaint;
    let mut buffer = state
        .prepared_frame
        .take()
        .filter(|_| state.selected.is_none());
    if buffer.is_none() {
        buffer = BackBuffer::new(window_dc, client.right, client.bottom);
        // If GDI is exhausted, draw directly into the window DC.
        let dc = buffer.as_ref().map_or(window_dc, |buffer| buffer.dc);
        draw_popup(dc, &dirty, state);
    }
    if let Some(buffer) = buffer.as_ref() {
        let _ = unsafe {
            BitBlt(
                window_dc,
                dirty.left,
                dirty.top,
                dirty.right - dirty.left,
                dirty.bottom - dirty.top,
                Some(buffer.dc),
                dirty.left,
                dirty.top,
                SRCCOPY,
            )
        };
    }
    drop(buffer);
    let _ = unsafe { EndPaint(hwnd, &raw const paint) };
}

/// Draws the rows that intersect `dirty` (client coordinates) into `dc`.
fn draw_popup(dc: HDC, dirty: &RECT, state: &PopupState) {
    let dirty = *dirty;
    fill(dc, &dirty, surface(state.dark));
    let old_font = unsafe { SelectObject(dc, state.font) };
    let _ = unsafe { SetBkMode(dc, TRANSPARENT) };
    for (index, row) in state.rows.iter().enumerate() {
        let visible_top = row.top.saturating_sub(state.scroll_y);
        let rect = RECT {
            left: 0,
            top: visible_top,
            right: state.width,
            bottom: visible_top.saturating_add(row.height),
        };
        if rect.bottom <= dirty.top.max(0) || rect.top >= dirty.bottom.min(state.height) {
            continue;
        }
        if row.separator() {
            let divider = RECT {
                left: scale(ICON_SLOT, state.dpi),
                top: visible_top + row.height / 2,
                right: state.width - scale(i32::from(VISUAL.divider_right_inset), state.dpi),
                bottom: visible_top + row.height / 2 + 1,
            };
            fill(dc, &divider, divider_color(state.dark));
            continue;
        }
        if state.selected == Some(index) && !row.disabled() {
            fill(dc, &rect, hover(state.dark));
        }
        if row.owner_draw {
            draw_owner_drawn_row(dc, &rect, row, state);
            draw_submenu_arrow(dc, row, state, visible_top);
            continue;
        }
        if !row.bitmap.is_invalid() && (row.bitmap.0 as usize) > 11 {
            let icon = scale(i32::from(VISUAL.icon_size), state.dpi);
            draw_menu_bitmap(
                dc,
                row.bitmap,
                scale(i32::from(VISUAL.icon_left), state.dpi),
                visible_top + (row.height - icon) / 2,
                icon,
                row.disabled(),
            );
        } else if row.shows_check_mark() {
            let mut mark: Vec<u16> = "✓".encode_utf16().collect();
            let mut mark_rect = RECT {
                left: 0,
                top: visible_top,
                right: scale(ICON_SLOT, state.dpi),
                bottom: visible_top + row.height,
            };
            let _ = unsafe {
                DrawTextW(
                    dc,
                    &mut mark,
                    &raw mut mark_rect,
                    windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0001 | 0x0004 | 0x0020),
                )
            };
        }
        let _ = unsafe {
            SetTextColor(
                dc,
                if row.disabled() {
                    disabled_text(state.dark)
                } else {
                    text_color(state.dark)
                },
            )
        };
        let mut text_rect = RECT {
            left: scale(ICON_SLOT, state.dpi),
            top: visible_top,
            right: state.width - scale(RIGHT_INSET, state.dpi),
            bottom: visible_top + row.height,
        };
        let mut text = row.text.clone();
        let _ = unsafe {
            DrawTextW(
                dc,
                &mut text,
                &raw mut text_rect,
                windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0000 | 0x0004 | 0x0020 | 0x8000),
            )
        };
        draw_submenu_arrow(dc, row, state, visible_top);
    }
    unsafe {
        let _ = SelectObject(dc, old_font);
    }
}

fn draw_submenu_arrow(dc: HDC, row: &Row, state: &PopupState, visible_top: i32) {
    if row.submenu.is_invalid() {
        return;
    }
    let x = state.width - scale(17, state.dpi);
    let y = visible_top + row.height / 2;
    let points = [
        POINT { x: x - 3, y: y - 5 },
        POINT { x: x + 2, y },
        POINT { x: x - 3, y: y + 5 },
    ];
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::Polyline(dc, &points);
    }
}

/// `ODT_MENU`: the control type of menu owner-draw messages.
const OWNER_DRAW_MENU: u32 = 1;

/// Widens the popup for rows whose handler measures them, up to the usual maximum.
fn width_with_owner_drawn_rows(
    menu: HMENU,
    command_owner: HWND,
    rows: &[Row],
    width: i32,
    dpi: u32,
) -> i32 {
    let mut widest = width;
    for row in rows.iter().filter(|row| row.owner_draw) {
        let mut measure = windows::Win32::UI::Controls::MEASUREITEMSTRUCT {
            CtlType: windows::Win32::UI::Controls::DRAWITEMSTRUCT_CTL_TYPE(OWNER_DRAW_MENU),
            itemID: row.id,
            itemData: row.item_data,
            ..Default::default()
        };
        // SAFETY: the structure outlives the synchronous send; the owner forwards it to the
        // Shell handler that added this row to `menu`.
        unsafe {
            SendMessageW(
                command_owner,
                windows::Win32::UI::WindowsAndMessaging::WM_MEASUREITEM,
                Some(WPARAM(0)),
                Some(LPARAM((&raw mut measure) as isize)),
            );
        }
        let _ = menu;
        let measured = i32::try_from(measure.itemWidth).unwrap_or(0);
        widest = widest.max(measured.saturating_add(scale(RIGHT_INSET, dpi)));
    }
    widest.min(scale(MAX_WIDTH, dpi).max(width))
}

/// Lets the Shell handler paint its row, then recolors it for this popup.
///
/// A handler paints with the classic light menu colors. It draws into an off-screen surface in
/// those colors; near-gray pixels are then treated as label coverage over that background and
/// redrawn in the popup's own text color over its own row color, while colored pixels (the
/// handler's icon) are kept.
fn draw_owner_drawn_row(dc: HDC, rect: &RECT, row: &Row, state: &PopupState) {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateDIBSection, DIB_RGB_COLORS, SRCCOPY,
    };
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        return;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or(0),
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut::<c_void>();
    // SAFETY: the header describes a top-down 32-bit surface and `bits` receives its pixels.
    let Ok(bitmap) = (unsafe {
        CreateDIBSection(
            Some(dc),
            &raw const info,
            DIB_RGB_COLORS,
            &raw mut bits,
            None,
            0,
        )
    }) else {
        return;
    };
    let memory = unsafe { CreateCompatibleDC(Some(dc)) };
    if memory.is_invalid() || bits.is_null() {
        let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
        return;
    }
    const CLASSIC_BACKGROUND: u32 = 0x00F0_F0F0;
    let pixel_count = usize::try_from(width).unwrap_or(0) * usize::try_from(height).unwrap_or(0);
    // SAFETY: the DIB section owns `pixel_count` 32-bit pixels at `bits` until it is deleted.
    let pixels = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u32>(), pixel_count) };
    pixels.fill(CLASSIC_BACKGROUND);
    let previous_bitmap = unsafe { SelectObject(memory, HGDIOBJ(bitmap.0)) };
    let previous_font = unsafe { SelectObject(memory, state.font) };
    let _ = unsafe { SetBkMode(memory, TRANSPARENT) };
    let _ = unsafe { SetTextColor(memory, COLORREF(0)) };
    let draw = windows::Win32::UI::Controls::DRAWITEMSTRUCT {
        CtlType: windows::Win32::UI::Controls::DRAWITEMSTRUCT_CTL_TYPE(OWNER_DRAW_MENU),
        itemID: row.id,
        itemAction: windows::Win32::UI::Controls::ODA_DRAWENTIRE,
        itemState: if row.disabled() {
            windows::Win32::UI::Controls::ODS_GRAYED
        } else {
            windows::Win32::UI::Controls::ODS_DEFAULT
        },
        hwndItem: HWND(state.menu.0),
        hDC: memory,
        rcItem: RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        },
        itemData: row.item_data,
        ..Default::default()
    };
    // SAFETY: the structure and its device context outlive the synchronous send.
    unsafe {
        SendMessageW(
            state.owner,
            windows::Win32::UI::WindowsAndMessaging::WM_DRAWITEM,
            Some(WPARAM(0)),
            Some(LPARAM((&raw const draw) as isize)),
        );
        let _ = windows::Win32::Graphics::Gdi::GdiFlush();
    }
    let selected = state
        .rows
        .iter()
        .position(|candidate| std::ptr::eq(candidate, row))
        .is_some_and(|index| state.selected == Some(index))
        && !row.disabled();
    let base = if selected {
        hover(state.dark)
    } else {
        surface(state.dark)
    };
    let label = if row.disabled() {
        disabled_text(state.dark)
    } else {
        text_color(state.dark)
    };
    for pixel in pixels.iter_mut() {
        *pixel = recolor_owner_drawn_pixel(*pixel, base.0, label.0);
    }
    // SAFETY: both device contexts are live; the surface is released right after the copy.
    unsafe {
        let _ = BitBlt(
            dc,
            rect.left,
            rect.top,
            width,
            height,
            Some(memory),
            0,
            0,
            SRCCOPY,
        );
        let _ = SelectObject(memory, previous_font);
        let _ = SelectObject(memory, previous_bitmap);
        let _ = DeleteDC(memory);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
    }
}

/// Maps one pixel a handler drew over the classic light background (`0x00RRGGBB` DIB order)
/// onto this popup's colors (`COLORREF`, `0x00BBGGRR`). Returns DIB order.
fn recolor_owner_drawn_pixel(pixel: u32, base: u32, label: u32) -> u32 {
    let channel = |value: u32, shift: u32| (value >> shift) & 0xFF;
    let (red, green, blue) = (channel(pixel, 16), channel(pixel, 8), channel(pixel, 0));
    let brightest = red.max(green).max(blue);
    let darkest = red.min(green).min(blue);
    if brightest - darkest > 40 {
        // A colored pixel belongs to the handler's own image.
        return pixel & 0x00FF_FFFF;
    }
    // Gray: how strongly the label covers the light background here, 0..=240.
    let coverage = 240_u32.saturating_sub((red + green + blue) / 3).min(240);
    let mix = |background: u32, foreground: u32| {
        (background * (240 - coverage) + foreground * coverage + 120) / 240
    };
    let out_red = mix(channel(base, 0), channel(label, 0));
    let out_green = mix(channel(base, 8), channel(label, 8));
    let out_blue = mix(channel(base, 16), channel(label, 16));
    (out_red << 16) | (out_green << 8) | out_blue
}

fn draw_menu_bitmap(
    destination: HDC,
    bitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    x: i32,
    y: i32,
    size: i32,
    disabled: bool,
) {
    let mut info = BITMAP::default();
    let Some(bitmap_struct_size) = i32::try_from(size_of::<BITMAP>()).ok() else {
        tracing::error!("BITMAP size does not fit Win32 i32");
        return;
    };
    let described = unsafe {
        GetObjectW(
            HGDIOBJ(bitmap.0),
            bitmap_struct_size,
            Some((&raw mut info).cast()),
        )
    } == bitmap_struct_size;

    if described && info.bmBitsPixel == 32 && info.bmWidth > 0 && info.bmHeight != 0 {
        let source = unsafe { CreateCompatibleDC(Some(destination)) };
        if !source.is_invalid() {
            let previous = unsafe { SelectObject(source, HGDIOBJ(bitmap.0)) };
            let blended = unsafe {
                AlphaBlend(
                    destination,
                    x,
                    y,
                    size,
                    size,
                    source,
                    0,
                    0,
                    info.bmWidth,
                    info.bmHeight.abs(),
                    BLENDFUNCTION {
                        BlendOp: u8::try_from(AC_SRC_OVER).unwrap_or_else(|_| {
                            tracing::error!("AC_SRC_OVER does not fit BLENDFUNCTION");
                            0
                        }),
                        BlendFlags: 0,
                        SourceConstantAlpha: if disabled { 110 } else { 255 },
                        AlphaFormat: u8::try_from(AC_SRC_ALPHA).unwrap_or_else(|_| {
                            tracing::error!("AC_SRC_ALPHA does not fit BLENDFUNCTION");
                            0
                        }),
                    },
                )
            }
            .as_bool();
            let _ = unsafe { SelectObject(source, previous) };
            let _ = unsafe { DeleteDC(source) };
            if blended {
                return;
            }
        }
    }

    let _ = unsafe {
        DrawStateW(
            destination,
            None,
            None,
            LPARAM(bitmap.0 as isize),
            WPARAM(0),
            x,
            y,
            size,
            size,
            DRAWSTATE_FLAGS(
                DST_BITMAP.0
                    | if disabled {
                        DSS_DISABLED.0
                    } else {
                        DSS_NORMAL.0
                    },
            ),
        )
    };
}

fn fill(dc: HDC, rect: &RECT, color: COLORREF) {
    let brush = unsafe { CreateSolidBrush(color) };
    let _ = unsafe { FillRect(dc, rect, HBRUSH(brush.0)) };
    let _ = unsafe { DeleteObject(HGDIOBJ(brush.0)) };
}

fn scale(value: i32, dpi: u32) -> i32 {
    value
        .saturating_mul(i32::try_from(dpi).unwrap_or(96))
        .saturating_add(48)
        / 96
}

fn clamp_to_monitor(point: POINT, width: i32, height: i32) -> POINT {
    monitor_work_area(point).map_or(point, |work| clamp_to_work_area(point, width, height, work))
}

fn monitor_work_area(point: POINT) -> Option<RECT> {
    let monitor: HMONITOR = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(u32::MAX),
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        Some(info.rcWork)
    } else {
        None
    }
}

fn clamp_to_work_area(point: POINT, width: i32, height: i32, work: RECT) -> POINT {
    POINT {
        x: point.x.min(work.right - width).max(work.left),
        y: point.y.min(work.bottom - height).max(work.top),
    }
}

fn clamp_popup_to_work_area(point: POINT, width: i32, height: i32, work: RECT, dpi: u32) -> POINT {
    let right_shadow = scale(i32::from(VISUAL.right_shadow_extent), dpi);
    let bottom_shadow = scale(i32::from(VISUAL.bottom_shadow_extent), dpi);
    POINT {
        x: point
            .x
            .min(
                work.right
                    .saturating_sub(width)
                    .saturating_sub(right_shadow),
            )
            .max(work.left),
        y: point
            .y
            .min(
                work.bottom
                    .saturating_sub(height)
                    .saturating_sub(bottom_shadow),
            )
            .max(work.top),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, MF_CHECKED, MF_DISABLED, MF_OWNERDRAW, MF_POPUP,
        MF_SEPARATOR, MF_STRING, PostThreadMessageW, SetMenuItemInfoW, WM_KEYUP,
    };

    static DYNAMIC_INIT_COUNT: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn dynamic_owner_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_INITMENUPOPUP {
            DYNAMIC_INIT_COUNT.fetch_add(1, Ordering::SeqCst);
            let submenu = HMENU(wparam.0 as *mut c_void);
            let _ = unsafe { AppendMenuW(submenu, MF_STRING, 313, w!("Dynamic child")) };
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    #[test]
    fn materialization_preserves_ids_states_and_geometry() {
        let menu = unsafe { CreatePopupMenu() }.expect("popup");
        unsafe {
            AppendMenuW(menu, MF_STRING, 7, w!("Open"))
                .and_then(|()| AppendMenuW(menu, MF_SEPARATOR, 0, None))
                .and_then(|()| AppendMenuW(menu, MF_STRING | MF_DISABLED, 9, w!("Disabled")))
        }
        .expect("fixture rows");
        let (rows, width, height) = materialize(menu, 96).expect("materialize");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].id, 7);
        assert!(rows[1].separator());
        assert!(rows[2].disabled());
        assert_eq!(width, MIN_WIDTH);
        assert_eq!(height, 3 + ROW_HEIGHT + SEPARATOR_HEIGHT + ROW_HEIGHT + 3);
        assert!(unsafe { DestroyMenu(menu) }.is_ok());
    }

    #[test]
    fn materialization_preserves_duplicates_checks_bitmaps_and_nested_handles() {
        let menu = unsafe { CreatePopupMenu() }.expect("parent popup");
        let child = unsafe { CreatePopupMenu() }.expect("child popup");
        let bitmap = unsafe { windows::Win32::Graphics::Gdi::CreateBitmap(1, 1, 1, 32, None) };
        assert!(!bitmap.is_invalid());
        unsafe {
            AppendMenuW(child, MF_STRING, 41, w!("Child"))
                .and_then(|()| AppendMenuW(menu, MF_STRING, 7, w!("First")))
                .and_then(|()| AppendMenuW(menu, MF_STRING | MF_CHECKED, 7, w!("Duplicate")))
                .and_then(|()| AppendMenuW(menu, MF_POPUP, child.0 as usize, w!("Nested")))
        }
        .expect("fixture menu");
        let bitmap_info = MENUITEMINFOW {
            cbSize: u32::try_from(size_of::<MENUITEMINFOW>()).unwrap_or(u32::MAX),
            fMask: MIIM_BITMAP,
            hbmpItem: bitmap,
            ..Default::default()
        };
        unsafe { SetMenuItemInfoW(menu, 0, true, &raw const bitmap_info) }.expect("set bitmap");

        let (rows, _, _) = materialize(menu, 144).expect("materialize");
        assert_eq!(rows[0].id, 7);
        assert_eq!(rows[1].id, 7);
        assert_eq!(rows[0].bitmap, bitmap);
        assert!(rows[1].checked());
        assert!(!rows[0].checked());
        assert!(rows[1].shows_check_mark());
        assert!(!rows[0].shows_check_mark());
        assert_eq!(rows[2].submenu, child);

        assert!(unsafe { DestroyMenu(menu) }.is_ok());
        let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
    }

    #[test]
    fn invalid_and_empty_menus_fail_and_owner_draw_rows_are_kept() {
        assert!(matches!(
            materialize(Default::default(), 96),
            Err(PopupUnsupportedReason::EnumerationFailed)
        ));
        let empty = unsafe { CreatePopupMenu() }.expect("empty popup");
        assert!(matches!(
            materialize(empty, 96),
            Err(PopupUnsupportedReason::EmptyMenu)
        ));
        unsafe { AppendMenuW(empty, MF_OWNERDRAW, 9, w!("opaque")) }.expect("owner draw row");
        let (rows, _, _) = materialize(empty, 96).expect("owner-draw rows are rendered");
        assert!(rows[0].owner_draw);
        assert!(rows[0].text.is_empty());
        assert!(unsafe { DestroyMenu(empty) }.is_ok());
    }

    unsafe extern "system" fn owner_draw_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT};
        match message {
            windows::Win32::UI::WindowsAndMessaging::WM_MEASUREITEM => {
                let measure = lparam.0 as *mut MEASUREITEMSTRUCT;
                unsafe {
                    (*measure).itemWidth = 400;
                    (*measure).itemHeight = 20;
                }
                LRESULT(1)
            }
            windows::Win32::UI::WindowsAndMessaging::WM_DRAWITEM => {
                // A typical handler: classic light background, black label, colored icon.
                let draw = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                let brush = |color: u32| unsafe {
                    windows::Win32::Graphics::Gdi::CreateSolidBrush(COLORREF(color))
                };
                let paint = |rect: RECT, color: u32| unsafe {
                    let brush = brush(color);
                    windows::Win32::Graphics::Gdi::FillRect(draw.hDC, &raw const rect, brush);
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                };
                paint(draw.rcItem, 0x00F0_F0F0);
                paint(
                    RECT {
                        left: 4,
                        top: 4,
                        right: 14,
                        bottom: 14,
                    },
                    0x0000_00FF,
                );
                paint(
                    RECT {
                        left: 50,
                        top: 4,
                        right: 60,
                        bottom: 14,
                    },
                    0,
                );
                LRESULT(1)
            }
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }

    #[test]
    fn owner_drawn_rows_are_painted_by_their_handler_in_the_popup_colors() {
        let class = WNDCLASSW {
            lpfnWndProc: Some(owner_draw_proc),
            lpszClassName: w!("SuperExplorer.Test.OwnerDrawOwner"),
            ..Default::default()
        };
        unsafe { RegisterClassW(&raw const class) };
        let owner = unsafe {
            CreateWindowExW(
                Default::default(),
                class.lpszClassName,
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .expect("owner");
        let menu = unsafe { CreatePopupMenu() }.expect("popup");
        unsafe { AppendMenuW(menu, MF_OWNERDRAW, 9, PCWSTR::null()) }.expect("owner-draw row");
        let state = popup_state(menu, owner, POINT { x: 20, y: 20 }, 96, true).expect("state");
        assert!(state.width >= 400, "the handler's measured width is used");
        let screen = unsafe { GetDC(None) };
        let buffer = BackBuffer::new(screen, state.width, state.height).expect("buffer");
        let _ = unsafe { ReleaseDC(None, screen) };
        let bounds = RECT {
            left: 0,
            top: 0,
            right: state.width,
            bottom: state.height,
        };
        draw_popup(buffer.dc, &bounds, &state);
        let top = state.rows[0].top;
        let pixel = |x: i32, y: i32| unsafe {
            windows::Win32::Graphics::Gdi::GetPixel(buffer.dc, x, top + y)
        };
        assert_eq!(
            pixel(200, 9),
            surface(true),
            "light background becomes ours"
        );
        assert_eq!(pixel(55, 9), text_color(true), "black label becomes ours");
        assert_eq!(
            pixel(9, 9),
            COLORREF(0x0000_00FF),
            "the handler's image is kept"
        );
        drop(buffer);
        drop(state);
        assert!(unsafe { DestroyMenu(menu) }.is_ok());
        assert!(unsafe { DestroyWindow(owner) }.is_ok());
    }

    #[test]
    fn selection_skips_separators_and_disabled_rows() {
        let rows = vec![
            Row {
                id: 1,
                state: 0,
                kind: MFT_SEPARATOR.0,
                submenu: Default::default(),
                bitmap: Default::default(),
                text: vec![],
                top: 0,
                height: 9,
                activation: OwnedPopupActivation::Terminal,
                owner_draw: false,
                item_data: 0,
            },
            Row {
                id: 2,
                state: MFS_DISABLED.0,
                kind: 0,
                submenu: Default::default(),
                bitmap: Default::default(),
                text: vec![],
                top: 9,
                height: 28,
                activation: OwnedPopupActivation::PersistentToggle,
                owner_draw: false,
                item_data: 0,
            },
            Row {
                id: 3,
                state: 0,
                kind: 0,
                submenu: Default::default(),
                bitmap: Default::default(),
                text: vec![],
                top: 37,
                height: 28,
                activation: OwnedPopupActivation::Terminal,
                owner_draw: false,
                item_data: 0,
            },
        ];
        let mut state = test_popup_state(rows);
        move_selection(&mut state, 1);
        assert_eq!(state.selected, Some(2));
        activate(&mut state, 2);
        assert_eq!(state.result, 3);
        state.height = 30;
        ensure_selection_visible(&mut state);
        assert_eq!(state.scroll_y, 38);
        assert_eq!(hit_test(&state.rows, state.scroll_y), Some(2));
        scroll_by(&mut state, -10_000);
        assert_eq!(state.scroll_y, 0);
        scroll_by(&mut state, 10_000);
        assert_eq!(state.scroll_y, 38);
    }

    #[test]
    fn mnemonic_matching_is_unique_case_insensitive_and_skips_disabled_rows() {
        let row = |id, state, text: &str| Row {
            id,
            state,
            kind: 0,
            submenu: Default::default(),
            bitmap: Default::default(),
            text: text.encode_utf16().collect(),
            top: 0,
            height: ROW_HEIGHT,
            activation: OwnedPopupActivation::Terminal,
            owner_draw: false,
            item_data: 0,
        };
        let rows = vec![
            row(1, 0, "&Open"),
            row(2, MFS_DISABLED.0, "&Disabled"),
            row(3, 0, "Save &As"),
        ];
        assert_eq!(mnemonic_match(&rows, Some('O')), Some(0));
        assert_eq!(mnemonic_match(&rows, Some('a')), Some(2));
        assert_eq!(mnemonic_match(&rows, Some('d')), None);

        let duplicate = vec![row(4, 0, "&Open"), row(5, 0, "&Other")];
        assert_eq!(mnemonic_match(&duplicate, Some('o')), None);
    }

    #[test]
    fn access_keys_typed_before_the_shell_items_arrive_are_replayed_in_order() {
        let row = |id, submenu: isize, text: &str| Row {
            id,
            state: 0,
            kind: 0,
            submenu: HMENU(submenu as *mut _),
            bitmap: Default::default(),
            text: text.encode_utf16().collect(),
            top: 0,
            height: ROW_HEIGHT,
            activation: OwnedPopupActivation::Terminal,
            owner_draw: false,
            item_data: 0,
        };
        clear_queued_mnemonics();
        // Quick rows: New (W) is only a placeholder submenu and F matches nothing yet, so
        // both wait, in order, instead of opening the placeholder.
        let mut quick = test_popup_state(vec![row(1, 0, "&Open in new tab"), row(2, 9, "Ne&w")]);
        quick.awaiting_update = true;
        handle_mnemonic(&mut quick, Some('w'));
        assert_eq!(quick.result, 0, "the placeholder submenu does not open");
        handle_mnemonic(&mut quick, Some('f'));
        // Once keys wait, a later key queues behind them even if a quick row matches it.
        assert_eq!(quick.result, 0);
        assert!(has_queued_mnemonics());

        // The Shell menu arrives: W opens New and F is left for the New submenu.
        let mut merged = test_popup_state(vec![
            row(1, 0, "&Open in new tab"),
            row(2, 1, "Ne&w"),
            row(3, 0, "P&roperties"),
        ]);
        replay_queued_mnemonics(&mut merged);
        assert_eq!(
            merged.result,
            -(1 + 2),
            "W opens the New submenu at row index 1"
        );
        let mut submenu = test_popup_state(vec![row(30, 0, "&Folder"), row(31, 0, "&Shortcut")]);
        replay_queued_mnemonics(&mut submenu);
        assert_eq!(submenu.result, 30, "F creates the folder");
        assert!(!has_queued_mnemonics());

        // A key that matches nothing in the full menu drops the rest, as a native menu would.
        quick.result = 0;
        handle_mnemonic(&mut quick, Some('z'));
        handle_mnemonic(&mut quick, Some('r'));
        let mut merged = test_popup_state(vec![row(3, 0, "P&roperties")]);
        replay_queued_mnemonics(&mut merged);
        assert_eq!(merged.result, 0);
        assert!(!has_queued_mnemonics());

        // A quick command without a submenu still runs before the Shell menu arrives.
        let mut quick_command = test_popup_state(vec![row(1, 0, "&Open in new tab")]);
        quick_command.awaiting_update = true;
        handle_mnemonic(&mut quick_command, Some('o'));
        assert_eq!(quick_command.result, 1);
        assert!(!has_queued_mnemonics());

        // Without a pending update a key acts at once and nothing is queued.
        let mut ready = test_popup_state(vec![row(3, 0, "P&roperties")]);
        handle_mnemonic(&mut ready, Some('r'));
        assert_eq!(ready.result, 3);
        assert!(!has_queued_mnemonics());
    }

    fn test_popup_state(rows: Vec<Row>) -> PopupState {
        PopupState {
            menu: Default::default(),
            rows,
            owner: Default::default(),
            dpi: 96,
            dark: false,
            width: 296,
            height: 68,
            content_height: 68,
            scroll_y: 0,
            selected: None,
            selected_by_mouse: false,
            pressed: None,
            result: 0,
            replacement_point: None,
            deactivated: false,
            hwnd: Default::default(),
            font: Default::default(),
            font_owned: false,
            prepared_frame: None,
            shadows: Vec::new(),
            publisher: None,
            awaiting_update: false,
            merged: true,
            unrenderable_menu: None,
        }
    }

    fn fixture_row(
        id: u32,
        state: u32,
        kind: u32,
        top: i32,
        activation: OwnedPopupActivation,
        text: &str,
    ) -> Row {
        Row {
            id,
            state,
            kind,
            submenu: Default::default(),
            bitmap: Default::default(),
            text: text.encode_utf16().collect(),
            top,
            height: if kind & MFT_SEPARATOR.0 != 0 {
                SEPARATOR_HEIGHT
            } else {
                ROW_HEIGHT
            },
            activation,
            owner_draw: false,
            item_data: 0,
        }
    }

    #[test]
    fn persistent_activation_toggles_check_state_without_closing() {
        let menu = unsafe { CreatePopupMenu() }.expect("popup");
        unsafe {
            AppendMenuW(menu, MF_STRING, 1, w!("Auto size this column"))
                .and_then(|()| AppendMenuW(menu, MF_SEPARATOR, 0, None))
                .and_then(|()| {
                    AppendMenuW(menu, MF_STRING | MF_CHECKED | MF_DISABLED, 2, w!("Name"))
                })
                .and_then(|()| AppendMenuW(menu, MF_STRING, 3, w!("Size")))
        }
        .expect("fixture rows");
        let (mut rows, _, _) = materialize(menu, 96).expect("materialize");
        apply_activation_policies(
            &mut rows,
            &[
                OwnedPopupActivation::Terminal,
                OwnedPopupActivation::PersistentToggle,
                OwnedPopupActivation::PersistentToggle,
            ],
        );
        let (publisher, rx) = crate::persistent_popup_session(11);
        let mut state = test_popup_state(rows);
        state.menu = menu;
        state.publisher = Some(publisher);

        activate(&mut state, 0);
        assert_eq!(state.result, 1, "auto-size remains terminal");

        state.result = 0;
        activate(&mut state, 2);
        assert_eq!(state.result, 0);
        assert!(state.rows[2].checked());
        assert!(rx.try_recv().is_err(), "disabled Name must not publish");

        activate(&mut state, 3);
        assert_eq!(state.result, 0, "visibility toggle keeps the popup open");
        assert!(state.rows[3].checked());
        assert_eq!(
            rx.try_recv().expect("checked event"),
            crate::PersistentPopupEvent {
                session_id: 11,
                command_index: 2,
                checked: true,
            }
        );

        activate(&mut state, 3);
        assert_eq!(state.result, 0);
        assert!(!state.rows[3].checked());
        assert_eq!(
            rx.try_recv().expect("unchecked event"),
            crate::PersistentPopupEvent {
                session_id: 11,
                command_index: 2,
                checked: false,
            }
        );

        let mut info = MENUITEMINFOW {
            cbSize: u32::try_from(size_of::<MENUITEMINFOW>()).unwrap_or(u32::MAX),
            fMask: MIIM_STATE,
            ..Default::default()
        };
        unsafe { GetMenuItemInfoW(menu, 3, false, &raw mut info) }.expect("read Size state");
        assert_eq!(info.fState.0 & MFS_CHECKED.0, 0);
        assert!(unsafe { DestroyMenu(menu) }.is_ok());
    }

    #[test]
    fn persistent_activation_preserves_scroll_and_fails_closed_without_a_bridge() {
        let menu = unsafe { CreatePopupMenu() }.expect("popup");
        unsafe { AppendMenuW(menu, MF_STRING, 1, w!("Size")) }.expect("row");
        let (mut rows, _, _) = materialize(menu, 96).expect("materialize");
        apply_activation_policies(&mut rows, &[OwnedPopupActivation::PersistentToggle]);
        let mut state = test_popup_state(rows);
        state.menu = menu;
        state.scroll_y = 12;
        activate(&mut state, 0);
        assert_eq!(state.result, -1);
        assert_eq!(state.scroll_y, 12);
        assert!(unsafe { DestroyMenu(menu) }.is_ok());
    }

    #[test]
    fn persistent_activation_terminates_when_publication_fails() {
        let menu = unsafe { CreatePopupMenu() }.expect("popup");
        unsafe { AppendMenuW(menu, MF_STRING, 1, w!("Size")) }.expect("row");
        let (mut rows, _, _) = materialize(menu, 96).expect("materialize");
        apply_activation_policies(&mut rows, &[OwnedPopupActivation::PersistentToggle]);
        let (publisher, rx) = crate::context_menu::persistent_popup_session_with_capacity(3, 1);
        publisher.publish(0, false).expect("fill");
        let mut state = test_popup_state(rows);
        state.menu = menu;
        state.publisher = Some(publisher);
        activate(&mut state, 0);
        assert_eq!(state.result, -1);
        drop(rx);
        assert!(unsafe { DestroyMenu(menu) }.is_ok());
    }

    #[test]
    fn command_row_index_skips_separators() {
        let rows = vec![
            fixture_row(1, 0, 0, 0, OwnedPopupActivation::Terminal, "Auto"),
            fixture_row(
                0,
                0,
                MFT_SEPARATOR.0,
                ROW_HEIGHT,
                OwnedPopupActivation::Terminal,
                "",
            ),
            fixture_row(
                2,
                MFS_CHECKED.0,
                0,
                ROW_HEIGHT + SEPARATOR_HEIGHT,
                OwnedPopupActivation::PersistentToggle,
                "Name",
            ),
        ];
        assert_eq!(command_row_index(&rows, 0), Some(0));
        assert_eq!(command_row_index(&rows, 1), None);
        assert_eq!(command_row_index(&rows, 2), Some(1));
    }

    #[test]
    fn light_and_dark_popup_palettes_keep_geometry_but_change_every_surface_role() {
        assert_ne!(surface(false), surface(true));
        assert_ne!(hover(false), hover(true));
        assert_ne!(text_color(false), text_color(true));
        assert_ne!(disabled_text(false), disabled_text(true));
        assert_ne!(divider_color(false), divider_color(true));
        assert_eq!(ROW_HEIGHT, 23);
        assert_eq!(ICON_SLOT, 42);
    }

    fn labels(values: &[Option<&str>]) -> Vec<Option<String>> {
        values
            .iter()
            .map(|value| value.map(str::to_owned))
            .collect()
    }

    #[test]
    fn highlight_and_press_follow_their_label_and_occurrence_into_new_rows() {
        let old = labels(&[Some("Open"), None, Some("Copy"), Some("Open")]);
        let new = labels(&[Some("Open"), Some("Cut"), Some("Copy"), None, Some("Open")]);
        assert_eq!(map_row_by_label(&old, Some(2), &new), Some(2));
        // The second "Open" stays the second one.
        assert_eq!(map_row_by_label(&old, Some(3), &new), Some(4));
        assert_eq!(map_row_by_label(&old, Some(0), &new), Some(0));
        // A separator, an absent label, or nothing selected maps to nothing.
        assert_eq!(map_row_by_label(&old, Some(1), &new), None);
        assert_eq!(map_row_by_label(&old, None, &new), None);
        let gone = labels(&[Some("Paste")]);
        assert_eq!(map_row_by_label(&old, Some(2), &gone), None);
        // A row that became disabled can no longer hold the highlight or the press.
        let disabled = labels(&[Some("Open"), None, None, Some("Open")]);
        assert_eq!(map_row_by_label(&old, Some(2), &disabled), None);
    }

    #[test]
    fn same_layout_rows_repaint_only_what_looks_different() {
        let row =
            |id, top, text: &str| fixture_row(id, 0, 0, top, OwnedPopupActivation::Terminal, text);
        let preview = vec![row(0xD000, 3, "Open"), row(0xD001, 26, "Copy")];
        let mut real = vec![row(7, 3, "Open"), row(9, 26, "Copy")];
        assert_eq!(changed_rows(&preview, &real), Some(Vec::new()));
        real[1].bitmap = windows::Win32::Graphics::Gdi::HBITMAP(0x55 as *mut c_void);
        assert_eq!(changed_rows(&preview, &real), Some(vec![1]));
        real[0].state = MFS_GRAYED.0;
        assert_eq!(changed_rows(&preview, &real), Some(vec![0, 1]));
        // Another row count or position is a layout change, not a repaint.
        assert_eq!(changed_rows(&preview, &real[..1]), None);
        let shifted = vec![row(7, 3, "Open"), row(9, 30, "Copy")];
        assert_eq!(changed_rows(&preview, &shifted), None);
    }

    #[test]
    fn hover_repaints_only_the_old_and_new_rows_inside_the_view() {
        let spans = [(3, 23), (26, 9), (35, 23), (58, 23)];
        let rect = |top, bottom| RECT {
            left: 0,
            top,
            right: 300,
            bottom,
        };
        assert_eq!(
            hover_invalidation(&spans, Some(0), Some(2), 0, 300, 80),
            [rect(3, 26), rect(35, 58)]
        );
        assert!(hover_invalidation(&spans, Some(2), Some(2), 0, 300, 80).is_empty());
        assert_eq!(
            hover_invalidation(&spans, None, Some(3), 0, 300, 80),
            [rect(58, 80)]
        );
        // Scrolled: a row above the view is skipped, the next one is clipped at the top.
        assert_eq!(
            hover_invalidation(&spans, Some(0), Some(2), 40, 300, 80),
            [rect(0, 18)]
        );
        assert_eq!(visible_row_rect(100, 23, 0, 300, 80), None);
    }

    #[test]
    fn a_shown_popup_keeps_its_edge_and_scrolls_instead_of_jumping() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1_920,
            bottom: 1_040,
        };
        let shown = POINT { x: 600, y: 400 };
        let cursor = POINT { x: 600, y: 400 };
        // Growing from one row to a menu taller than the space below: stays, and scrolls.
        let (origin, height) = stable_placement(shown, cursor, 353, 900, work, 96);
        assert_eq!(origin, shown);
        let bottom_shadow = scale(i32::from(VISUAL.bottom_shadow_extent), 96);
        assert_eq!(height, 1_040 - bottom_shadow - 400);
        // Fits below: unchanged position, full height.
        assert_eq!(
            stable_placement(shown, cursor, 353, 300, work, 96),
            (shown, 300)
        );
        // A popup that was pushed up and now shrinks stays where it is as well.
        let pushed = POINT { x: 600, y: 200 };
        assert_eq!(
            stable_placement(pushed, POINT { x: 600, y: 900 }, 353, 120, work, 96),
            (pushed, 120)
        );
        // Shown near the bottom: keeping it would leave a sliver, so it is placed afresh.
        let low = POINT { x: 600, y: 1_000 };
        let (origin, height) = stable_placement(low, low, 353, 595, work, 96);
        assert_eq!(height, 595);
        assert_eq!(origin.y, 1_040 - bottom_shadow - 595);
        // A wider menu still moves left to stay on screen.
        let right = POINT { x: 1_800, y: 400 };
        let (origin, _) = stable_placement(right, right, 353, 200, work, 96);
        let right_shadow = scale(i32::from(VISUAL.right_shadow_extent), 96);
        assert_eq!(
            origin,
            POINT {
                x: 1_920 - 353 - right_shadow,
                y: 400
            }
        );
    }

    #[test]
    fn shadow_strips_follow_the_popup_rectangle() {
        let rects = shadow_rects(POINT { x: 10, y: 20 }, 300, 200);
        assert_eq!(rects.len(), 7);
        assert_eq!(
            rects[0],
            (
                RECT {
                    left: 12,
                    top: 220,
                    right: 317,
                    bottom: 222
                },
                30
            )
        );
        assert_eq!(
            rects[6],
            (
                RECT {
                    left: 314,
                    top: 25,
                    right: 316,
                    bottom: 217
                },
                9
            )
        );
        assert!(!move_shadows(&[], POINT { x: 0, y: 0 }, 1, 1));
    }

    #[test]
    fn popup_geometry_clamps_all_four_edges_and_scales_for_required_dpi_values() {
        let work = RECT {
            left: 100,
            top: 50,
            right: 2_020,
            bottom: 1_130,
        };
        assert_eq!(
            clamp_to_work_area(POINT { x: 0, y: 0 }, 300, 400, work),
            POINT { x: 100, y: 50 }
        );
        assert_eq!(
            clamp_to_work_area(POINT { x: 2_000, y: 0 }, 300, 400, work),
            POINT { x: 1_720, y: 50 }
        );
        assert_eq!(
            clamp_to_work_area(POINT { x: 0, y: 1_100 }, 300, 400, work),
            POINT { x: 100, y: 730 }
        );
        assert_eq!(
            clamp_to_work_area(POINT { x: 2_000, y: 1_100 }, 300, 400, work),
            POINT { x: 1_720, y: 730 }
        );
        assert_eq!(
            [96, 120, 144, 192].map(|dpi| scale(ROW_HEIGHT, dpi)),
            [23, 29, 35, 46]
        );
        assert_eq!(
            [96, 120, 144, 192].map(|dpi| scale(ICON_SLOT, dpi)),
            [42, 53, 63, 84]
        );
    }

    #[test]
    #[ignore = "drives the real mouse/keyboard; opt in with EXPLORER_DESKTOP_INPUT_TESTS=1 (shared 3 s budget; context menus 3 runs / 1 s)"]
    fn controlled_popup_host_1000_cycle_resource_slope_is_bounded() {
        let Some(_desktop_input) = explorer_test_support::context_menu_budget(
            "controlled_popup_host_1000_cycle_resource_slope_is_bounded",
        ) else {
            return;
        };
        let owner = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .expect("controlled owner");
        let menu = unsafe { CreatePopupMenu() }.expect("controlled popup");
        unsafe { AppendMenuW(menu, MF_STRING, 1, w!("&Open")) }.expect("controlled row");
        let thread_id = unsafe { GetCurrentThreadId() };
        let (cancel_tx, cancel_rx) = std::sync::mpsc::sync_channel::<()>(0);
        let (posted_tx, posted_rx) = std::sync::mpsc::sync_channel::<()>(0);
        let cancel = std::thread::spawn(move || {
            while cancel_rx.recv().is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(1));
                unsafe {
                    PostThreadMessageW(thread_id, WM_KEYDOWN, WPARAM(27), LPARAM(0))
                        .expect("Escape down");
                    PostThreadMessageW(thread_id, WM_KEYUP, WPARAM(27), LPARAM(0))
                        .expect("Escape up");
                }
                posted_tx.send(()).expect("Escape ack");
            }
        });
        let run_cycle = || {
            cancel_tx.send(()).expect("request Escape");
            let outcome = present(menu, owner, POINT { x: 20, y: 20 }, 96, false)
                .expect("controlled popup outcome");
            assert_eq!(outcome.command, 0);
            assert!(outcome.replacement_point.is_none());
            posted_rx.recv().expect("Escape posted");
        };
        // Context-menu runs are capped at 3 in total and 1 s summed: one popup.
        let before = popup_process_resources();
        run_cycle();
        let after = popup_process_resources();
        eprintln!(
            "controlled-popup-soak cycles=1 handles_before={} handles_after={} private_bytes_before={} private_bytes_after={}",
            before.0, after.0, before.1, after.1
        );
        assert!(after.0 <= before.0.saturating_add(4));
        assert!(after.1 <= before.1.saturating_add(16 * 1024 * 1024));
        drop(cancel_tx);
        cancel.join().expect("cancel sender");
        assert!(unsafe { DestroyMenu(menu) }.is_ok());
        assert!(unsafe { DestroyWindow(owner) }.is_ok());
    }

    fn popup_process_resources() -> (u32, usize) {
        let process = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
        let mut handles = 0_u32;
        unsafe {
            windows::Win32::System::Threading::GetProcessHandleCount(process, &raw mut handles)
        }
        .expect("process handles");
        let mut counters =
            windows::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS_EX::default();
        unsafe {
            windows::Win32::System::ProcessStatus::GetProcessMemoryInfo(
                process,
                (&raw mut counters)
                    .cast::<windows::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS>(),
                u32::try_from(size_of_val(&counters)).expect("counter size"),
            )
        }
        .expect("private bytes");
        (handles, counters.PrivateUsage)
    }

    #[test]
    #[ignore = "drives the real mouse/keyboard; opt in with EXPLORER_DESKTOP_INPUT_TESTS=1 (shared 3 s budget; context menus 3 runs / 1 s)"]
    fn cancellation_and_invalid_owner_are_terminal_without_resources() {
        let Some(_desktop_input) = explorer_test_support::context_menu_budget(
            "cancellation_and_invalid_owner_are_terminal_without_resources",
        ) else {
            return;
        };
        assert!(dismissal_message(WM_ACTIVATEAPP));
        assert!(dismissal_message(WM_CANCELMODE));
        assert!(dismissal_message(WM_RBUTTONDOWN));
        assert!(matches!(
            present(
                Default::default(),
                Default::default(),
                POINT::default(),
                96,
                false
            ),
            Err(PopupUnsupportedReason::InvalidMenu)
        ));
    }

    #[test]
    #[ignore = "drives the real mouse/keyboard; opt in with EXPLORER_DESKTOP_INPUT_TESTS=1 (shared 3 s budget; context menus 3 runs / 1 s)"]
    fn application_deactivation_dismisses_without_selection_or_replay() {
        let Some(_desktop_input) = explorer_test_support::context_menu_budget(
            "application_deactivation_dismisses_without_selection_or_replay",
        ) else {
            return;
        };
        let owner = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .expect("controlled owner");
        let menu = unsafe { CreatePopupMenu() }.expect("controlled popup");
        unsafe { AppendMenuW(menu, MF_STRING, 1, w!("&Open")) }.expect("controlled row");
        let thread_id = unsafe { GetCurrentThreadId() };
        let deactivate = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(2));
            unsafe {
                PostThreadMessageW(thread_id, WM_ACTIVATEAPP, WPARAM(0), LPARAM(0))
                    .expect("deactivate popup");
            }
        });
        let outcome =
            present(menu, owner, POINT { x: 20, y: 20 }, 96, false).expect("deactivation outcome");
        deactivate.join().expect("deactivation sender");
        assert_eq!(outcome.command, 0);
        assert!(outcome.replacement_point.is_none());
        assert!(outcome.deactivated);
        assert!(unsafe { DestroyMenu(menu) }.is_ok());
        assert!(unsafe { DestroyWindow(owner) }.is_ok());
    }

    #[test]
    #[ignore = "drives the real mouse/keyboard; opt in with EXPLORER_DESKTOP_INPUT_TESTS=1 (shared 3 s budget; context menus 3 runs / 1 s)"]
    fn keyboard_arrows_enter_and_nested_submenu_dispatch_through_the_real_modal_loop() {
        let Some(_desktop_input) = explorer_test_support::context_menu_budget(
            "keyboard_arrows_enter_and_nested_submenu_dispatch_through_the_real_modal_loop",
        ) else {
            return;
        };
        let owner = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .expect("controlled owner");
        let child = unsafe { CreatePopupMenu() }.expect("child popup");
        unsafe { AppendMenuW(child, MF_STRING, 313, w!("&Child")) }.expect("child row");
        let menu = unsafe { CreatePopupMenu() }.expect("parent popup");
        unsafe { AppendMenuW(menu, MF_POPUP, child.0 as usize, w!("&Nested")) }
            .expect("nested row");

        let thread_id = unsafe { GetCurrentThreadId() };
        let keyboard = std::thread::spawn(move || {
            // Select and open the parent row, then give the nested HWND time to enter its own
            // modal loop before selecting and invoking the child row.
            std::thread::sleep(std::time::Duration::from_millis(3));
            unsafe {
                PostThreadMessageW(thread_id, WM_KEYDOWN, WPARAM(0x28), LPARAM(0))
                    .expect("parent Down");
                PostThreadMessageW(thread_id, WM_KEYDOWN, WPARAM(0x27), LPARAM(0))
                    .expect("parent Right");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            unsafe {
                PostThreadMessageW(thread_id, WM_KEYDOWN, WPARAM(0x28), LPARAM(0))
                    .expect("child Down");
                PostThreadMessageW(thread_id, WM_KEYDOWN, WPARAM(0x0D), LPARAM(0))
                    .expect("child Enter");
            }
        });

        let outcome = present(menu, owner, POINT { x: 20, y: 20 }, 96, false)
            .expect("keyboard nested popup outcome");
        keyboard.join().expect("keyboard sender");
        assert_eq!(outcome.command, 313);
        assert!(outcome.replacement_point.is_none());
        assert!(unsafe { DestroyMenu(menu) }.is_ok());
        assert!(unsafe { DestroyWindow(owner) }.is_ok());
    }

    #[test]
    fn dynamic_submenu_initialization_runs_on_owner_before_rematerialization() {
        DYNAMIC_INIT_COUNT.store(0, Ordering::SeqCst);
        static CLASS: OnceLock<()> = OnceLock::new();
        let instance = unsafe { GetModuleHandleW(None) }.expect("module");
        CLASS.get_or_init(|| {
            let class = WNDCLASSW {
                lpfnWndProc: Some(dynamic_owner_proc),
                hInstance: HINSTANCE(instance.0),
                lpszClassName: w!("SuperExplorer.PopupDynamicOwnerTest.v1"),
                ..Default::default()
            };
            assert_ne!(unsafe { RegisterClassW(&raw const class) }, 0);
        });
        let owner = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("SuperExplorer.PopupDynamicOwnerTest.v1"),
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(HINSTANCE(instance.0)),
                None,
            )
        }
        .expect("owner window");
        let submenu = unsafe { CreatePopupMenu() }.expect("submenu");
        initialize_submenu(owner, submenu, 2);
        let (rows, _, _) = materialize(submenu, 96).expect("dynamic materialization");
        assert_eq!(DYNAMIC_INIT_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, 313);
        assert!(unsafe { DestroyMenu(submenu) }.is_ok());
        assert!(unsafe { DestroyWindow(owner) }.is_ok());
    }

    fn with_popup_test_fault<T>(fault: PopupTestFault, action: impl FnOnce() -> T) -> T {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                POPUP_TEST_FAULT.with(|current| current.set(PopupTestFault::None));
            }
        }
        POPUP_TEST_FAULT.with(|current| {
            assert_eq!(current.replace(fault), PopupTestFault::None);
        });
        let _reset = Reset;
        action()
    }

    fn cancel_controlled_popup(menu: HMENU, owner: HWND, dark: bool) -> PopupPresentation {
        let thread_id = unsafe { GetCurrentThreadId() };
        let cancel = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(2));
            unsafe {
                PostThreadMessageW(thread_id, WM_KEYDOWN, WPARAM(27), LPARAM(0))
                    .expect("Escape down");
            }
        });
        let outcome = present(menu, owner, POINT { x: 20, y: 20 }, 96, dark)
            .expect("subsequent popup remains available");
        cancel.join().expect("cancel sender");
        outcome
    }

    #[test]
    #[ignore = "drives the real mouse/keyboard; opt in with EXPLORER_DESKTOP_INPUT_TESTS=1 (shared 3 s budget; context menus 3 runs / 1 s)"]
    fn forced_resolver_apply_message_and_cleanup_failures_are_local_to_one_session() {
        let Some(_desktop_input) = explorer_test_support::context_menu_budget(
            "forced_resolver_apply_message_and_cleanup_failures_are_local_to_one_session",
        ) else {
            return;
        };
        let owner = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .expect("controlled owner");
        let menu = unsafe { CreatePopupMenu() }.expect("controlled popup");
        unsafe { AppendMenuW(menu, MF_STRING, 1, w!("&Open")) }.expect("controlled row");

        for (fault, expected) in [
            (
                PopupTestFault::Apply,
                PopupUnsupportedReason::WindowCreationFailed,
            ),
            (
                PopupTestFault::Message,
                PopupUnsupportedReason::MessageLoopFailed,
            ),
            (
                PopupTestFault::Cleanup,
                PopupUnsupportedReason::CleanupFailed,
            ),
        ] {
            let result = with_popup_test_fault(fault, || {
                present(menu, owner, POINT { x: 20, y: 20 }, 96, false)
            });
            assert!(matches!(result, Err(reason) if reason == expected));
            let subsequent = cancel_controlled_popup(menu, owner, false);
            assert_eq!(subsequent.command, 0);
            assert!(subsequent.replacement_point.is_none());
        }

        assert!(unsafe { DestroyMenu(menu) }.is_ok());
        assert!(unsafe { DestroyWindow(owner) }.is_ok());
    }

    #[test]
    fn consecutive_light_dark_light_sessions_use_fresh_theme_without_restart() {
        let owner = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .expect("controlled owner");
        let menu = unsafe { CreatePopupMenu() }.expect("controlled popup");
        unsafe { AppendMenuW(menu, MF_STRING, 1, w!("&Open")) }.expect("controlled row");
        for dark in [false, true, false] {
            let outcome = cancel_controlled_popup(menu, owner, dark);
            assert_eq!(outcome.command, 0);
            assert!(outcome.replacement_point.is_none());
        }
        assert!(unsafe { DestroyMenu(menu) }.is_ok());
        assert!(unsafe { DestroyWindow(owner) }.is_ok());
    }

    fn progressive_owner() -> HWND {
        unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .expect("controlled owner")
    }

    fn post_keys(thread_id: u32, keys: &[usize]) {
        for key in keys {
            unsafe { PostThreadMessageW(thread_id, WM_KEYDOWN, WPARAM(*key), LPARAM(0)) }
                .expect("post key");
        }
    }

    fn deliver(
        sender: &std::sync::mpsc::Sender<ProgressiveUpdate>,
        thread_id: u32,
        update: ProgressiveUpdate,
    ) {
        sender.send(update).expect("deliver update");
        unsafe { PostThreadMessageW(thread_id, WM_PROGRESSIVE_MENU_READY, WPARAM(0), LPARAM(0)) }
            .expect("wake popup");
    }

    #[test]
    #[ignore = "drives the real mouse/keyboard; opt in with EXPLORER_DESKTOP_INPUT_TESTS=1 (shared 3 s budget; context menus 3 runs / 1 s)"]
    fn progressive_popup_merges_the_authoritative_menu_without_closing() {
        let Some(_desktop_input) = explorer_test_support::context_menu_budget(
            "progressive_popup_merges_the_authoritative_menu_without_closing",
        ) else {
            return;
        };
        let owner = progressive_owner();
        let quick = unsafe { CreatePopupMenu() }.expect("quick");
        unsafe { AppendMenuW(quick, MF_STRING, 0xC000, w!("Quick open")) }.expect("quick row");
        let full = unsafe { CreatePopupMenu() }.expect("full");
        unsafe { AppendMenuW(full, MF_STRING, 7, w!("Shell first")) }.expect("full row");
        unsafe { AppendMenuW(full, MF_STRING, 8, w!("Shell second")) }.expect("full row");
        let full_raw = full.0 as usize;
        let owner_raw = owner.0 as usize;
        let thread_id = unsafe { GetCurrentThreadId() };
        let (sender, updates) = std::sync::mpsc::channel();
        let producer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            deliver(
                &sender,
                thread_id,
                ProgressiveUpdate::Menu {
                    menu: HMENU(full_raw as *mut c_void),
                    command_owner: HWND(owner_raw as *mut c_void),
                },
            );
            std::thread::sleep(std::time::Duration::from_millis(60));
            // Down twice selects "Shell second" in the merged rows.
            post_keys(thread_id, &[0x28, 0x28, 0x0D]);
        });
        let outcome = present_progressive(
            quick,
            owner,
            POINT { x: 20, y: 20 },
            96,
            false,
            &updates,
            || {},
        )
        .expect("progressive outcome");
        producer.join().expect("producer");
        assert_eq!(outcome.command, 8);
        assert!(
            outcome.full_phase,
            "selection must come from the merged Shell menu"
        );
        assert!(outcome.unrenderable_menu.is_none());
        assert!(unsafe { DestroyMenu(quick) }.is_ok());
        assert!(unsafe { DestroyMenu(full) }.is_ok());
        assert!(unsafe { DestroyWindow(owner) }.is_ok());
    }

    #[test]
    #[ignore = "drives the real mouse/keyboard; opt in with EXPLORER_DESKTOP_INPUT_TESTS=1 (shared 3 s budget; context menus 3 runs / 1 s)"]
    fn progressive_popup_quick_command_completes_before_the_shell_menu_arrives() {
        let Some(_desktop_input) = explorer_test_support::context_menu_budget(
            "progressive_popup_quick_command_completes_before_the_shell_menu_arrives",
        ) else {
            return;
        };
        let owner = progressive_owner();
        let quick = unsafe { CreatePopupMenu() }.expect("quick");
        unsafe { AppendMenuW(quick, MF_STRING, 0xC000, w!("Quick cut")) }.expect("quick row");
        unsafe { AppendMenuW(quick, MF_STRING, 0xC001, w!("Quick copy")) }.expect("quick row");
        let thread_id = unsafe { GetCurrentThreadId() };
        let (sender, updates) = std::sync::mpsc::channel::<ProgressiveUpdate>();
        let keyboard = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            post_keys(thread_id, &[0x28, 0x28, 0x0D]);
            drop(sender);
        });
        let started = std::time::Instant::now();
        let outcome = present_progressive(
            quick,
            owner,
            POINT { x: 20, y: 20 },
            96,
            false,
            &updates,
            || {},
        )
        .expect("quick outcome");
        keyboard.join().expect("keyboard");
        assert_eq!(outcome.command, 0xC001);
        assert!(!outcome.full_phase);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert!(unsafe { DestroyMenu(quick) }.is_ok());
        assert!(unsafe { DestroyWindow(owner) }.is_ok());
    }

    #[test]
    #[ignore = "drives the real mouse/keyboard; opt in with EXPLORER_DESKTOP_INPUT_TESTS=1 (shared 3 s budget; context menus 3 runs / 1 s)"]
    fn progressive_popup_keeps_quick_commands_when_the_shell_menu_is_unavailable() {
        let Some(_desktop_input) = explorer_test_support::context_menu_budget(
            "progressive_popup_keeps_quick_commands_when_the_shell_menu_is_unavailable",
        ) else {
            return;
        };
        let owner = progressive_owner();
        let quick = unsafe { CreatePopupMenu() }.expect("quick");
        unsafe { AppendMenuW(quick, MF_STRING, 0xC000, w!("Quick properties")) }
            .expect("quick row");
        let thread_id = unsafe { GetCurrentThreadId() };
        let (sender, updates) = std::sync::mpsc::channel();
        let producer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(10));
            deliver(&sender, thread_id, ProgressiveUpdate::Unavailable);
            std::thread::sleep(std::time::Duration::from_millis(40));
            post_keys(thread_id, &[0x28, 0x0D]);
        });
        let outcome = present_progressive(
            quick,
            owner,
            POINT { x: 20, y: 20 },
            96,
            false,
            &updates,
            || {},
        )
        .expect("degraded outcome");
        producer.join().expect("producer");
        assert_eq!(outcome.command, 0xC000);
        assert!(!outcome.full_phase);
        assert!(outcome.unrenderable_menu.is_none());
        assert!(unsafe { DestroyMenu(quick) }.is_ok());
        assert!(unsafe { DestroyWindow(owner) }.is_ok());
    }

    #[test]
    #[ignore = "drives the real mouse/keyboard; opt in with EXPLORER_DESKTOP_INPUT_TESTS=1 (shared 3 s budget; context menus 3 runs / 1 s)"]
    fn progressive_popup_preserves_the_visible_menu_for_owner_draw_updates() {
        let Some(_desktop_input) = explorer_test_support::context_menu_budget(
            "progressive_popup_preserves_the_visible_menu_for_owner_draw_updates",
        ) else {
            return;
        };
        let owner = progressive_owner();
        let quick = unsafe { CreatePopupMenu() }.expect("quick");
        unsafe { AppendMenuW(quick, MF_STRING, 0xC000, w!("Quick open")) }.expect("quick row");
        let full = unsafe { CreatePopupMenu() }.expect("full");
        unsafe { AppendMenuW(full, MF_OWNERDRAW, 9, PCWSTR::null()) }.expect("owner-draw row");
        let full_raw = full.0 as usize;
        let owner_raw = owner.0 as usize;
        let thread_id = unsafe { GetCurrentThreadId() };
        let (sender, updates) = std::sync::mpsc::channel();
        let (visible_sender, visible) = std::sync::mpsc::channel();
        let producer = std::thread::spawn(move || {
            visible.recv().expect("popup shown");
            deliver(
                &sender,
                thread_id,
                ProgressiveUpdate::Menu {
                    menu: HMENU(full_raw as *mut c_void),
                    command_owner: HWND(owner_raw as *mut c_void),
                },
            );
            post_keys(thread_id, &[0x28, 0x0D]);
        });
        let outcome = present_progressive(
            quick,
            owner,
            POINT { x: 20, y: 20 },
            96,
            false,
            &updates,
            || visible_sender.send(()).expect("notify producer"),
        )
        .expect("fallback outcome");
        producer.join().expect("producer");
        // The owner-drawn menu is rendered by this popup now, so nothing is handed back.
        assert!(outcome.unrenderable_menu.is_none());
        assert!(unsafe { DestroyMenu(quick) }.is_ok());
        assert!(unsafe { DestroyMenu(full) }.is_ok());
        assert!(unsafe { DestroyWindow(owner) }.is_ok());
    }
}
