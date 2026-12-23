//! Raw Win32 declarations for the Windows host adapters (task rd29): gdi32
//! for the BitBlt capture, user32 for SendInput and the screen metrics, and
//! the dynamic load behind per-monitor DPI awareness. Same hand-written
//! `extern "system"` style as the crate's X11 ffi (no wrapper crate, direct
//! calls into the platform DLLs); the signatures follow the Windows SDK
//! headers (winbase.h, winuser.h, gdi32's wingdi.h).
//!
//! This module is only built for `target_os = "windows"`: nothing here links
//! on any other target, and the Unix host keeps its own X11 ffi.

use std::os::raw;

pub type HWND = *mut raw::c_void;
pub type HDC = *mut raw::c_void;
pub type HBITMAP = *mut raw::c_void;
pub type HGDIOBJ = *mut raw::c_void;
pub type BOOL = raw::c_int;

/// A screen point in physical pixels.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct POINT {
    pub x: raw::c_long,
    pub y: raw::c_long,
}

/// A screen rectangle in physical pixels (windef.h). DXGI's output
/// descriptor carries one per monitor, in virtual-screen coordinates.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RECT {
    pub left: raw::c_long,
    pub top: raw::c_long,
    pub right: raw::c_long,
    pub bottom: raw::c_long,
}

/// One injected mouse event (winbase.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MOUSEINPUT {
    pub dx: raw::c_long,
    pub dy: raw::c_long,
    pub mouse_data: u32,
    pub mouse_flags: u32,
    pub time: u32,
    pub extra_info: usize,
}

/// One injected keyboard event (winbase.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct KEYBDINPUT {
    pub vk: u16,
    pub scan: u16,
    pub flags: u32,
    pub time: u32,
    pub extra_info: usize,
}

/// The input union (winbase.h): a mouse or a keyboard event.
#[repr(C)]
pub union INPUT_BODY {
    pub mouse: MOUSEINPUT,
    pub keyboard: KEYBDINPUT,
}

/// One `SendInput` event (winbase.h).
#[repr(C)]
pub struct INPUT {
    pub kind: u32,
    pub body: INPUT_BODY,
}

/// The header of the DIB `GetDIBits` fills (wingdi.h). A negative `height`
/// makes the DIB top-down, so row 0 is the top of the screen.
#[repr(C)]
pub struct BITMAPINFOHEADER {
    pub size: u32,
    pub width: raw::c_int,
    pub height: raw::c_int,
    pub planes: u16,
    pub bit_count: u16,
    pub compression: u32,
    pub size_image: u32,
    pub x_ppm: raw::c_int,
    pub y_ppm: raw::c_int,
    pub clr_used: u32,
    pub clr_important: u32,
}

/// The DIB descriptor `GetDIBits` reads (wingdi.h). With BI_BITFIELDS the
/// three colour masks follow the header; for a 32-bit DIB with the RGB masks
/// below, every pixel lands as 0x00RRGGBB — packed BGRA with alpha 0, the
/// byte order the X11 capturer produces and the encoder expects.
#[repr(C)]
pub struct BITMAPINFO {
    pub header: BITMAPINFOHEADER,
    pub masks: [u32; 3],
}

/// BI_BITFIELDS: the pixel format is described by the three masks (wingdi.h).
pub const BI_BITFIELDS: u32 = 3;
/// DIB_RGB_COLORS: the palette field is not used (wingdi.h).
pub const DIB_RGB_COLORS: u32 = 0;
/// SRCCOPY: the raster operation BitBlt uses (wingdi.h).
pub const SRCCOPY: u32 = 0x00CC_0020;

/// The red/green/blue masks of the 32-bit BI_BITFIELDS DIB (wingdi.h).
pub const RMASK: u32 = 0x00FF_0000;
pub const GMASK: u32 = 0x0000_FF00;
pub const BMASK: u32 = 0x0000_00FF;

// Virtual-screen metrics (winuser.h).
pub const SM_XVIRTUALSCREEN: raw::c_int = 71;
pub const SM_YVIRTUALSCREEN: raw::c_int = 72;
pub const SM_CXVIRTUALSCREEN: raw::c_int = 73;
pub const SM_CYVIRTUALSCREEN: raw::c_int = 74;

// SendInput event kinds and key flags (winuser.h).
pub const INPUT_MOUSE: u32 = 0;
pub const INPUT_KEYBOARD: u32 = 1;
pub const KEYEVENTF_KEYUP: u32 = 0x0002;
pub const KEYEVENTF_UNICODE: u32 = 0x0004;

/// MAPVK_VK_TO_VSC: MapVirtualKeyW's mode translating a virtual-key code to
/// its hardware scan code in the current keyboard layout (winuser.h).
pub const MAPVK_VK_TO_VSC: u32 = 0;

/// CF_UNICODETEXT: clipboard text as NUL-terminated UTF-16, the format the
/// Windows clipboard sync moves (winuser.h).
pub const CF_UNICODETEXT: u32 = 13;
/// GMEM_MOVEABLE: the block kind `SetClipboardData` accepts (winbase.h).
pub const GMEM_MOVEABLE: u32 = 0x0002;

#[link(name = "gdi32")]
extern "system" {
    pub fn GetDC(hwnd: HWND) -> HDC;
    pub fn ReleaseDC(hwnd: HWND, hdc: HDC) -> raw::c_int;
    pub fn CreateCompatibleDC(hdc: HDC) -> HDC;
    pub fn CreateCompatibleBitmap(hdc: HDC, width: raw::c_int, height: raw::c_int) -> HBITMAP;
    pub fn SelectObject(hdc: HDC, object: HGDIOBJ) -> HGDIOBJ;
    pub fn BitBlt(
        hdc: HDC,
        x: raw::c_int,
        y: raw::c_int,
        cx: raw::c_int,
        cy: raw::c_int,
        src: HDC,
        sx: raw::c_int,
        sy: raw::c_int,
        raster_operation: u32,
    ) -> BOOL;
    pub fn GetDIBits(
        hdc: HDC,
        bitmap: HBITMAP,
        start: raw::c_int,
        lines: raw::c_int,
        bits: *mut raw::c_void,
        bitmap_info: *const BITMAPINFO,
        usage: u32,
    ) -> raw::c_int;
    pub fn DeleteDC(hdc: HDC) -> BOOL;
    pub fn DeleteObject(object: HGDIOBJ) -> BOOL;
}

#[link(name = "user32")]
extern "system" {
    pub fn GetSystemMetrics(index: raw::c_int) -> raw::c_int;
    pub fn GetDesktopWindow() -> HWND;
    pub fn GetCursorPos(point: *mut POINT) -> BOOL;
    pub fn SendInput(count: u32, inputs: *const INPUT, input_size: raw::c_int) -> u32;
    pub fn SetProcessDPIAware() -> BOOL;
    /// The hardware scan code of a virtual-key code in the current layout, or
    /// 0 when the layout has no key for it (winuser.h).
    pub fn MapVirtualKeyW(code: u32, map_type: u32) -> u32;
    /// The clipboard the session clipboard moves (winuser.h). A NULL owner is
    /// the windowless session host's claim on the clipboard for its own task;
    /// `CloseClipboard` releases exactly that claim.
    pub fn OpenClipboard(owner: HWND) -> BOOL;
    pub fn CloseClipboard() -> BOOL;
    pub fn EmptyClipboard() -> BOOL;
    /// Whether the clipboard holds `format` right now (winuser.h).
    pub fn IsClipboardFormatAvailable(format: u32) -> BOOL;
    pub fn GetClipboardData(format: u32) -> *mut raw::c_void;
    pub fn SetClipboardData(format: u32, handle: *mut raw::c_void) -> *mut raw::c_void;
    /// Register a named clipboard format and return its id (winuser.h). The
    /// name is a NUL-terminated UTF-16 string; a name already registered keeps
    /// its id, so repeated calls are safe.
    pub fn RegisterClipboardFormatW(name: *const u16) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    /// The global-heap blocks a clipboard payload lives in (winbase.h).
    /// `SetClipboardData` takes ownership of the block it is given, so a
    /// failed set must be freed by the caller.
    pub fn GlobalAlloc(flags: u32, size: usize) -> *mut raw::c_void;
    pub fn GlobalFree(handle: *mut raw::c_void) -> *mut raw::c_void;
    pub fn GlobalLock(handle: *mut raw::c_void) -> *mut raw::c_void;
    pub fn GlobalUnlock(handle: *mut raw::c_void) -> BOOL;
    /// The size in bytes of a global-heap block (winbase.h): how much of the
    /// clipboard's payload is safe to read back.
    pub fn GlobalSize(handle: *mut raw::c_void) -> usize;
    fn GetModuleHandleA(name: *const raw::c_char) -> *mut raw::c_void;
    fn GetProcAddress(
        module: *mut raw::c_void,
        name: *const raw::c_char,
    ) -> Option<unsafe extern "system" fn()>;
}

/// D3D_DRIVER_TYPE_UNKNOWN (d3d11.h): with a NULL adapter this lets
/// `D3D11CreateDevice` pick the default hardware adapter — the combination
/// the DXGI duplication path needs, because it then walks
/// `ID3D11Device -> IDXGIDevice -> IDXGIAdapter -> IDXGIOutput` itself.
pub const D3D_DRIVER_TYPE_UNKNOWN: u32 = 0;
/// D3D11_SDK_VERSION (d3d11.h): the only SDK version D3D11 ever had.
pub const D3D11_SDK_VERSION: u32 = 7;

#[link(name = "d3d11")]
extern "system" {
    /// Creates a Direct3D 11 device and its immediate context (d3d11.h).
    /// Passing `adapter` NULL with `driver_type` D3D_DRIVER_TYPE_UNKNOWN and
    /// no feature levels asks for the highest level the default hardware
    /// adapter offers; `obtained_feature_level` may be NULL. The HRESULT
    /// return is 0 (`S_OK`) on success.
    pub fn D3D11CreateDevice(
        adapter: *mut raw::c_void,
        driver_type: u32,
        software_module: *mut raw::c_void,
        flags: u32,
        feature_levels: *const u32,
        feature_levels_count: u32,
        sdk_version: u32,
        device: *mut *mut raw::c_void,
        obtained_feature_level: *mut u32,
        immediate_context: *mut *mut raw::c_void,
    ) -> i32;
}

/// Make this process per-monitor DPI aware so capture, the cursor and
/// injection all speak physical pixels (task rd29). Win10 1703+ exports
/// `SetProcessDpiAwarenessContext`; an older Windows simply lacks the export,
/// so it is loaded dynamically and the process falls back to system DPI
/// awareness (`SetProcessDPIAware`, present since XP). Idempotent: the first
/// call wins, later ones are no-ops.
pub fn make_dpi_aware() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 (windef.h): the handle
        // value -4 cast into the context pointer.
        const PER_MONITOR_AWARE_V2: isize = -4;
        unsafe {
            // SAFETY: user32 is loaded (this crate imports its functions
            // directly); the names are static NUL-terminated strings and the
            // transmute below matches the exact signature
            // SetProcessDpiAwarenessContext exports (winbase.h).
            let name = c"SetProcessDpiAwarenessContext";
            let user32 = GetModuleHandleA(c"user32".as_ptr());
            if !user32.is_null() {
                if let Some(raw_fn) = GetProcAddress(user32, name.as_ptr()) {
                    let set_context: unsafe extern "system" fn(*mut raw::c_void) -> BOOL =
                        std::mem::transmute(raw_fn);
                    if set_context(PER_MONITOR_AWARE_V2 as *mut raw::c_void) != 0 {
                        return;
                    }
                }
            }
            SetProcessDPIAware();
        }
    });
}
