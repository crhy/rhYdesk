//! The Windows host's connected indicator (task rd46b): the tray icon and
//! its balloon, the Windows shape of what [`crate::notify`] does over the
//! session D-Bus on desktop Unix.
//!
//! Windows has no session bus, so the host's "someone is connected" story
//! needs another way out, and this is it: a `Shell_NotifyIcon` tray icon
//! that is up while a session is live, a balloon tip for the announcement,
//! and a context menu on the icon - who is connected, and "Stop sharing",
//! which runs the same stop path the strip uses ([`crate::notify`]'s
//! `NoticeCommand::Action`). The menu click reaches the notifier's worker
//! through that channel, so the stop is one channel hop from the press and
//! holds to the bound the strip's stop is held to.
//!
//! The icon belongs to a hidden window, so this module owns one: the shell
//! posts the icon's callback messages to a window's thread, and nothing else
//! in the daemon has a window. The window and its message pump live on one
//! thread of their own, so a wedged shell call never blocks the notifier's
//! worker or the session.
//!
//! Two limits are documented rather than papered over. The announcement is
//! the classic shell balloon (`NIF_INFO`), not the WinRT toast: the modern
//! toast API needs a COM apartment and an Application User Model ID this
//! crate does not have, and a balloon is what the shell shows a desktop
//! app without one. And the freedesktop `replace_id`/`close` pair has no
//! Windows counterpart - a balloon replaces itself and times out on its own
//! - so [`NotifyBackend::close`] does nothing here.
//!
//! Nothing here is tested on this host: the hosted Windows runners have no
//! interactive desktop, so the tray's behaviour on a real one is what task
//! rd47 proves (docs/WINDOWS.md). The rules around it - the indicator goes
//! up with a session and down with it, and its action ends the session -
//! are tested through the fake notification layer in [`crate::notify`],
//! which is where they belong.

use std::sync::mpsc;
use std::sync::Mutex;

use crate::notify::{NoticeCommand, NotifyBackend, SessionMode, ACTION_STOP_SHARING};

/// The tray icon's id in the shell's notification area. The daemon runs one
/// host, so one icon is the whole of it.
const TRAY_ID: u32 = 1;

/// The window class the tray window is registered under. The repository
/// ships no icon asset, so the class - and with it the icon - is named, not
/// loaded: the shell's own `IDI_APPLICATION` icon is what the tray wears.
const TRAY_CLASS: &str = "rhydesk-tray";

/// The shell's callback message for the icon: its `lParam` carries the
/// mouse event that caused it. `WM_USER` + 1 is this window's own range.
const TRAY_CALLBACK: u32 = 0x8001;

/// The message this module posts to its own window to carry a tray command
/// from the notifier's worker to the thread that owns the window.
const TRAY_COMMAND: u32 = 0x8002;

/// The menu item that ends the session.
const MENU_STOP_SHARING: usize = 1001;

// winuser.h: the messages and the menu flags this module uses.
const WM_COMMAND: u32 = 0x0111;
const WM_RBUTTONUP: u32 = 0x0205;
const MF_STRING: u32 = 0x0000;
const MF_GRAYED: u32 = 0x0000_0001;
const TPM_RIGHTBUTTON: u32 = 0x0002;
/// WS_POPUP with no owner: a window with no frame and no taskbar button,
/// which is all the tray icon needs.
const WS_POPUP: u32 = 0x8000_0000;

// shellapi.h: what the icon carries and how the shell is told.
const NIF_MESSAGE: u32 = 0x0001;
const NIF_ICON: u32 = 0x0002;
const NIF_TIP: u32 = 0x0004;
const NIF_INFO: u32 = 0x0000_0010;
const NIM_ADD: u32 = 0x0000_0000;
const NIM_MODIFY: u32 = 0x0000_0001;
const NIM_DELETE: u32 = 0x0000_0002;
/// IDI_APPLICATION (winuser.h): the shell's own application icon. The
/// repository ships no icon asset, so the tray wears the shell's, exactly as
/// the D-Bus notifications wear the app name.
const IDI_APPLICATION: isize = 32512;

/// The live session the tray menu names, and where its "Stop sharing" goes.
/// The daemon runs one host, so there is one tray; the shell calls the
/// window procedure, and a window procedure has no other way to reach this.
static MENU: Mutex<Option<MenuState>> = Mutex::new(None);

/// What the tray window's procedure needs to draw its menu and run its
/// action. Set once, when the first backend is built.
struct MenuState {
    /// The live session, if any: the menu's first line.
    active: Option<(String, SessionMode)>,
    /// Where the menu's "Stop sharing" goes.
    actions: mpsc::Sender<NoticeCommand>,
}

/// The Windows tray backend: the host's persistent indicator and its
/// announcement, on the Windows shell.
pub(crate) struct TrayBackend {
    /// Where the tray thread takes its work: the window, the icon and the
    /// pump all belong to that one thread, so a slow shell call never
    /// blocks the notifier's worker.
    commands: mpsc::Sender<TrayCommand>,
}

/// One instruction to the thread that owns the tray window.
enum TrayCommand {
    /// The indicator: `Some` is a live session, `None` is none.
    Indicator(Option<(String, SessionMode)>),
    /// The connected announcement, as a balloon over the icon.
    Balloon { title: String, body: String },
}

impl TrayBackend {
    /// The production tray: the menu's state and the notifier's command
    /// channel, and a thread of its own that owns the window and the pump.
    pub(crate) fn new(actions: mpsc::Sender<NoticeCommand>) -> Self {
        let (commands, received) = mpsc::channel();
        std::thread::spawn(move || tray_thread(received));
        *MENU.lock().unwrap_or_else(|err| err.into_inner()) = Some(MenuState {
            active: None,
            actions,
        });
        Self { commands }
    }
}

impl NotifyBackend for TrayBackend {
    /// The connected announcement: a balloon over the tray icon. The id is
    /// this process's own counter - the shell has no ids to hand back, and a
    /// balloon replaces itself and times out on its own.
    fn notify(&self, _replace_id: u32, summary: &str, body: &str, _actions: &[String]) -> u32 {
        let _ = self.commands.send(TrayCommand::Balloon {
            title: summary.to_string(),
            body: body.to_string(),
        });
        // A non-zero id so the worker's "replace in place" logic has
        // something to hand back; the shell ignores it.
        1
    }

    /// Nothing to close: a shell balloon is not a notification the shell
    /// keeps, it replaces itself and times out.
    fn close(&self, _id: u32) {}

    /// The persistent indicator: the tray icon goes up with the session and
    /// down with it. The menu the icon carries names the session and offers
    /// the one thing the host can do from the tray.
    fn tray(&self, active: Option<(&str, SessionMode)>) {
        let owned = active.map(|(name, mode)| (name.to_string(), mode));
        {
            let mut menu = MENU.lock().unwrap_or_else(|err| err.into_inner());
            if let Some(state) = menu.as_mut() {
                state.active = owned.clone();
            }
        }
        let _ = self.commands.send(TrayCommand::Indicator(owned));
    }
}

/// The thread that owns the tray window: it registers the class, creates
/// the window, pumps its messages and carries the icon. Nothing else in the
/// daemon has a window, and the shell posts the icon's messages to the
/// thread that owns it.
fn tray_thread(received: mpsc::Receiver<TrayCommand>) {
    let Some(hwnd) = create_tray_window() else {
        // No window means no tray: the announcements still go out as the
        // log's host strip, and the session is never silent.
        eprintln!("the Windows tray could not be created; announcements fall back to the log");
        while let Ok(command) = received.recv() {
            if let TrayCommand::Balloon { title, body } = command {
                eprintln!("{title} - {body}");
            }
        }
        return;
    };
    loop {
        // The worker's commands arrive as posted messages, so this thread's
        // one loop serves the shell and the notifier alike.
        while drain_commands(hwnd, &received) {}
        let mut message = ffi::MSG::default();
        // SAFETY: `message` is a local the call fills, and the filter is
        // "any message for this thread"; a return of 0 is WM_QUIT and -1 is
        // an error, both of which end the loop rather than spin on it.
        let got = unsafe { ffi::GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) };
        if got <= 0 {
            return;
        }
        // SAFETY: `message` was just filled by GetMessageW above and lives
        // for the whole call.
        unsafe {
            ffi::TranslateMessage(&message);
            ffi::DispatchMessageW(&message);
        }
    }
}

/// Deliver every command the notifier has posted to this window, oldest
/// first. `true` while there was one to take.
fn drain_commands(hwnd: ffi::HWND, received: &mpsc::Receiver<TrayCommand>) -> bool {
    loop {
        let Ok(command) = received.try_recv() else {
            return false;
        };
        // SAFETY: the command is boxed and handed to this thread's own
        // window as a posted message; the window procedure takes ownership
        // and frees it, and the pointer is only read there.
        let boxed = Box::into_raw(Box::new(command));
        if unsafe { ffi::PostMessageW(hwnd, TRAY_COMMAND, 0, boxed as isize) } == 0 {
            // SAFETY: `boxed` was just allocated and the post failed, so
            // nothing else owns it and this frees it exactly once.
            unsafe {
                drop(Box::from_raw(boxed));
            }
            return false;
        }
    }
}

/// The tray window's procedure. The shell posts the icon's callback messages
/// here, the notifier's commands arrive as posted messages, and a picked
/// menu item comes back as WM_COMMAND.
unsafe extern "system" fn tray_wnd_proc(
    hwnd: ffi::HWND,
    msg: u32,
    w_param: usize,
    l_param: isize,
) -> isize {
    match msg {
        TRAY_CALLBACK if l_param as u32 == WM_RBUTTONUP => {
            show_menu(hwnd);
            0
        }
        WM_COMMAND if w_param == MENU_STOP_SHARING => {
            // The menu's "Stop sharing": the same command the D-Bus
            // notification's action sends, so the stop path is one.
            let actions = MENU
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .as_ref()
                .map(|state| state.actions.clone());
            if let Some(actions) = actions {
                let _ = actions.send(NoticeCommand::Action(ACTION_STOP_SHARING.to_string()));
            }
            0
        }
        TRAY_COMMAND => {
            // SAFETY: the message carries a boxed `TrayCommand` this thread
            // posted, and taking it out of the box is the only thing that
            // happens to it; the box is freed below.
            let command = unsafe { Box::from_raw(l_param as *mut TrayCommand) };
            match &*command {
                TrayCommand::Indicator(active) => set_indicator(hwnd, active.as_ref()),
                TrayCommand::Balloon { title, body } => show_balloon(hwnd, title, body),
            }
            drop(command);
            0
        }
        _ => ffi::DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

/// The icon for the live session, or none: `NIM_ADD`/`NIM_MODIFY` while a
/// session is live, `NIM_DELETE` when it is not.
fn set_indicator(hwnd: ffi::HWND, active: Option<&(String, SessionMode)>) {
    let Some((name, mode)) = active else {
        let mut data = notify_icon_data(hwnd);
        // SAFETY: `data` is this module's own struct, `hwnd` is the window
        // the icon belongs to, and NIM_DELETE removes exactly the icon
        // NIM_ADD put there.
        unsafe {
            data.u_flags = 0;
            ffi::Shell_NotifyIconW(NIM_DELETE, &data);
        }
        return;
    };
    let tip = format!("{name} is connected ({})", mode.body_word());
    let mut data = notify_icon_data(hwnd);
    // SAFETY: `data` is this module's own struct, the strings are NUL
    //terminated UTF-16 that live for the call, and the icon is the shell's
    // own; NIM_ADD or NIM_MODIFY replaces the icon of this id.
    unsafe {
        data.u_flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        copy_wstring(&mut data.sz_tip, &tip);
        ffi::Shell_NotifyIconW(NIM_ADD, &data);
        ffi::Shell_NotifyIconW(NIM_MODIFY, &data);
    }
}

/// The connected announcement: a balloon over the icon.
fn show_balloon(hwnd: ffi::HWND, title: &str, body: &str) {
    let mut data = notify_icon_data(hwnd);
    // SAFETY: `data` is this module's own struct, the strings are NUL
    //terminated UTF-16 that live for the call, and NIF_INFO asks the shell
    // for a balloon over the icon this id names.
    unsafe {
        data.u_flags = NIF_INFO;
        copy_wstring(&mut data.sz_info_title, title);
        copy_wstring(&mut data.sz_info, body);
        ffi::Shell_NotifyIconW(NIM_MODIFY, &data);
    }
}

/// The icon's data block, filled with what never changes: the window it
/// belongs to, its id, the callback message and the shell's icon.
fn notify_icon_data(hwnd: ffi::HWND) -> ffi::NOTIFYICONDATAW {
    let mut data = ffi::NOTIFYICONDATAW::default();
    // SAFETY: `data` is a local this function owns for the whole call, and
    // the size it reports is the size of the struct the shell reads.
    unsafe {
        data.cb_size = std::mem::size_of::<ffi::NOTIFYICONDATAW>() as u32;
        data.hwnd = hwnd;
        data.u_id = TRAY_ID;
        data.u_callback_message = TRAY_CALLBACK;
        data.h_icon = ffi::LoadIconW(std::ptr::null_mut(), IDI_APPLICATION as *const u16);
    }
    data
}

/// The icon's context menu: who is connected, and the one thing the host
/// can do from the tray.
fn show_menu(hwnd: ffi::HWND) {
    let (label, stop) = {
        let menu = MENU.lock().unwrap_or_else(|err| err.into_inner());
        let state = menu.as_ref();
        let label = match state.and_then(|state| state.active.as_ref()) {
            Some((name, mode)) => format!("{name} is connected ({})", mode.body_word()),
            None => "rhYdesk - nobody is connected".to_string(),
        };
        (widestring(&label), widestring("Stop sharing"))
    };
    // SAFETY: `menu` is a fresh popup this function owns, the strings are
    // NULterminated UTF-16 that live for the calls, and the point is the
    // cursor's - the menu opens where the host clicked.
    unsafe {
        let menu = ffi::CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        ffi::AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, label.as_ptr());
        ffi::AppendMenuW(menu, MF_STRING, MENU_STOP_SHARING, stop.as_ptr());
        let mut point = ffi::POINT::default();
        ffi::GetCursorPos(&mut point);
        // The menu has to be able to take the input focus to close when the
        // host clicks away, so the tray window goes foreground first.
        ffi::SetForegroundWindow(hwnd);
        ffi::TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        // The documented dismissal: a posted WM_COMMAND lets the menu close
        // even when the host clicks outside it.
        ffi::PostMessageW(hwnd, WM_COMMAND, 0, 0);
        ffi::DestroyMenu(menu);
    }
}

/// UTF-16LE with the NUL terminator the shell's window texts want.
fn widestring(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Copy a NUL-terminated UTF-16 string into a fixed shell buffer, truncated
/// to fit: the shell's buffers are fixed and the text is the host's own.
fn copy_wstring(buffer: &mut [u16], text: &str) {
    let units = widestring(text);
    let len = units.len().min(buffer.len());
    buffer.fill(0);
    buffer[..len].copy_from_slice(&units[..len]);
}

/// Register the tray window's class and create the window. `None` when the
/// shell refuses: a host with no tray still announces through the log.
fn create_tray_window() -> Option<ffi::HWND> {
    let class_name = widestring(TRAY_CLASS);
    let class = ffi::WNDCLASSEXW {
        cb_size: std::mem::size_of::<ffi::WNDCLASSEXW>() as u32,
        style: 0,
        lpfn_wnd_proc: tray_wnd_proc,
        cb_cls_extra: 0,
        cb_wnd_extra: 0,
        h_instance: std::ptr::null_mut(),
        h_icon: std::ptr::null_mut(),
        h_icon_sm: std::ptr::null_mut(),
        h_cursor: std::ptr::null_mut(),
        h_background: std::ptr::null_mut(),
        lpsz_menu_name: std::ptr::null(),
        lpsz_class_name: class_name.as_ptr(),
    };
    // SAFETY: `class` is a local this function owns for the call, the
    // procedure is this module's own, the class name is NULterminated
    // UTF-16 that lives for the call, and a NULL instance means the
    // executable's - the docs' stated fallback.
    let atom = unsafe { ffi::RegisterClassExW(&class) };
    if atom == 0 {
        return None;
    }
    // SAFETY: the class is registered under this name, the window name is
    // NULterminated UTF-16 that lives for the call, and the style is a
    // frameless popup with no owner - the shell's tray needs a window, not
    // a visible one.
    let hwnd = unsafe {
        ffi::CreateWindowExW(
            0,
            class_name.as_ptr(),
            widestring("rhYdesk tray").as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        return None;
    }
    Some(hwnd)
}

/// The Win32 declarations this module needs: user32 for the window and its
/// menu, shell32 for the notification-area icon, kernel32 for the thread.
/// Same hand-written `extern "system"` style as the daemon's consent dialog
/// and the session crate's Windows adapters (docs/WINDOWS.md). The module is
/// gated to Windows in [`crate`], so this needs no gate of its own.
// The type names are the Windows SDK's own (winuser.h, windef.h, shellapi.h),
// so the camelCase-acronym lint does not apply to them.
#[allow(clippy::upper_case_acronyms)]
mod ffi {
    use std::os::raw;

    pub type HWND = *mut raw::c_void;
    type HICON = *mut raw::c_void;
    type HCURSOR = *mut raw::c_void;
    type HBRUSH = *mut raw::c_void;
    type HMENU = *mut raw::c_void;

    /// A screen point in physical pixels (windef.h).
    #[derive(Default)]
    #[repr(C)]
    pub struct POINT {
        pub x: raw::c_int,
        pub y: raw::c_int,
    }

    /// A thread's message queue entry (winuser.h). The layout is the header's
    /// and `GetMessageW` fills it.
    #[derive(Default)]
    #[repr(C)]
    pub struct MSG {
        pub hwnd: HWND,
        pub message: raw::c_uint,
        pub w_param: usize,
        pub l_param: isize,
        pub time: raw::c_uint,
        pub pt: POINT,
    }

    /// The window class the tray window is registered under (winuser.h).
    /// The field order is the header's: `RegisterClassExW` reads the class
    /// name from here, so a wrong layout reads garbage.
    #[repr(C)]
    pub struct WNDCLASSEXW {
        pub cb_size: raw::c_uint,
        pub style: raw::c_uint,
        pub lpfn_wnd_proc: unsafe extern "system" fn(HWND, raw::c_uint, usize, isize) -> isize,
        pub cb_cls_extra: raw::c_int,
        pub cb_wnd_extra: raw::c_int,
        pub h_instance: *mut raw::c_void,
        pub h_icon: HICON,
        pub h_icon_sm: HICON,
        pub h_cursor: HCURSOR,
        pub h_background: HBRUSH,
        pub lpsz_menu_name: *const u16,
        pub lpsz_class_name: *const u16,
    }

    /// The notification-area icon's data block (shellapi.h). The shell reads
    /// `cb_size` and ignores whatever a newer Windows does not know, so the
    /// full modern layout is safe to hand it. The arrays outgrow what
    /// `derive(Default)` covers, so the zeroed block is written by hand.
    #[repr(C)]
    pub struct NOTIFYICONDATAW {
        pub cb_size: raw::c_uint,
        pub hwnd: HWND,
        pub u_id: raw::c_uint,
        pub u_flags: raw::c_uint,
        pub u_callback_message: raw::c_uint,
        pub h_icon: HICON,
        pub sz_tip: [u16; 128],
        pub dw_state: raw::c_uint,
        pub dw_state_mask: raw::c_uint,
        pub sz_info: [u16; 256],
        pub u_timeout_or_version: raw::c_uint,
        pub sz_info_title: [u16; 64],
        pub dw_info_flags: raw::c_uint,
        pub guid_item: [u32; 4],
        pub h_balloon_icon: HICON,
    }

    impl Default for NOTIFYICONDATAW {
        fn default() -> Self {
            Self {
                cb_size: 0,
                hwnd: std::ptr::null_mut(),
                u_id: 0,
                u_flags: 0,
                u_callback_message: 0,
                h_icon: std::ptr::null_mut(),
                sz_tip: [0; 128],
                dw_state: 0,
                dw_state_mask: 0,
                sz_info: [0; 256],
                u_timeout_or_version: 0,
                sz_info_title: [0; 64],
                dw_info_flags: 0,
                guid_item: [0; 4],
                h_balloon_icon: std::ptr::null_mut(),
            }
        }
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn RegisterClassExW(class: *const WNDCLASSEXW) -> raw::c_ushort;
        pub fn CreateWindowExW(
            ex_style: raw::c_uint,
            class: *const u16,
            window: *const u16,
            style: raw::c_uint,
            x: raw::c_int,
            y: raw::c_int,
            width: raw::c_int,
            height: raw::c_int,
            parent: HWND,
            menu: HMENU,
            instance: *mut raw::c_void,
            param: *mut raw::c_void,
        ) -> HWND;
        pub fn DefWindowProcW(
            hwnd: HWND,
            msg: raw::c_uint,
            w_param: usize,
            l_param: isize,
        ) -> isize;
        pub fn GetMessageW(
            message: *mut MSG,
            hwnd: HWND,
            filter: raw::c_uint,
            rest: raw::c_uint,
        ) -> raw::c_int;
        pub fn TranslateMessage(message: *const MSG) -> raw::c_int;
        pub fn DispatchMessageW(message: *const MSG) -> isize;
        pub fn PostMessageW(
            hwnd: HWND,
            msg: raw::c_uint,
            w_param: usize,
            l_param: isize,
        ) -> raw::c_int;
        pub fn LoadIconW(instance: *mut raw::c_void, name: *const u16) -> HICON;
        pub fn GetCursorPos(point: *mut POINT) -> raw::c_int;
        pub fn SetForegroundWindow(hwnd: HWND) -> raw::c_int;
        pub fn CreatePopupMenu() -> HMENU;
        pub fn AppendMenuW(
            menu: HMENU,
            flags: raw::c_uint,
            id: usize,
            item: *const u16,
        ) -> raw::c_int;
        pub fn TrackPopupMenu(
            menu: HMENU,
            flags: raw::c_uint,
            x: raw::c_int,
            y: raw::c_int,
            reserved: raw::c_int,
            hwnd: HWND,
            rect: *const (),
        ) -> raw::c_int;
        pub fn DestroyMenu(menu: HMENU) -> raw::c_int;
    }

    #[link(name = "shell32")]
    extern "system" {
        /// Add, change or remove this task's notification-area icon
        /// (shellapi.h). The message says which; `data` carries the rest.
        pub fn Shell_NotifyIconW(message: raw::c_uint, data: *const NOTIFYICONDATAW) -> raw::c_int;
    }
}
