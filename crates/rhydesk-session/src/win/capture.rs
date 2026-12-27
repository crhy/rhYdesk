//! Windows screen capture (task rd29, DXGI duplication added by rd46): the
//! desktop is grabbed through DXGI Desktop Duplication when the host accepts
//! it ([`super::dxgi`]), and through one GDI `BitBlt` of the whole virtual
//! screen into a memory DC plus `GetDIBits` into a top-down 32-bit
//! BI_BITFIELDS DIB when it does not. Both land every pixel as `0x00RRGGBB`
//! — the GDI colour masks (red `0x00FF0000`, green `0x0000FF00`, blue
//! `0x000000FF`) and the duplication surface's `DXGI_FORMAT_B8G8R8A8_UNORM`
//! are the same packed BGRA with alpha 0 — which is the byte order the X11
//! MIT-SHM capturer produces, so the daemon's encoder and the app's decoder
//! are unchanged on this platform.
//!
//! The virtual-screen rectangle is read once at construction (the daemon
//! sizes its encoder from `width()`/`height()` before the first frame), so a
//! monitor change mid-session is not tracked here; the session reconnects
//! (docs/WINDOWS.md).
//!
//! The GDI objects are created lazily inside [`WindowsCapturer::frame`], so
//! they belong to the thread that captures: the daemon moves the worker (and
//! with it the capturer) into its capture thread before the first frame.
//! [`WindowsCapturer::drop`] restores the old bitmap and deletes every object.
//! The DXGI path holds its COM objects for the same reason and releases them
//! on drop.

use std::os::raw;

use super::dxgi;
use super::ffi;
use super::winmap::ScreenRect;
use crate::frame::{Frame, SystemTimestamp, TimestampSource};
use crate::{Result, SessionError};

/// The virtual screen in physical pixels, read from the system metrics after
/// the process is DPI aware. Both host adapters agree on this rectangle: the
/// capturer grabs it and the injector normalises over it.
pub(crate) fn virtual_screen() -> ScreenRect {
    ffi::make_dpi_aware();
    unsafe {
        // SAFETY: GetSystemMetrics takes constant index arguments and returns
        // plain integers; no pointers or handles are involved.
        ScreenRect {
            x: ffi::GetSystemMetrics(ffi::SM_XVIRTUALSCREEN),
            y: ffi::GetSystemMetrics(ffi::SM_YVIRTUALSCREEN),
            width: ffi::GetSystemMetrics(ffi::SM_CXVIRTUALSCREEN),
            height: ffi::GetSystemMetrics(ffi::SM_CYVIRTUALSCREEN),
        }
    }
}

/// Captures the whole virtual screen: DXGI Desktop Duplication when the
/// desktop accepts it, one GDI `BitBlt` otherwise.
pub struct WindowsCapturer {
    screen: ScreenRect,
    timestamps: Box<dyn TimestampSource>,
    // DXGI Desktop Duplication is the primary path; `None` means the desktop
    // refused it and the capturer falls back to GDI. The COM objects belong to
    // the thread that captures (see the module docs).
    dxgi: Option<dxgi::DuplicationCapture>,
    // The GDI objects are created lazily on the fallback path and torn down on
    // drop; they belong to the thread that captures (see the module docs).
    dc: Option<ffi::HDC>,
    mem_dc: Option<ffi::HDC>,
    bitmap: Option<ffi::HBITMAP>,
    old_object: Option<ffi::HGDIOBJ>,
    pixels: Vec<u8>,
}

// SAFETY: the daemon moves one capturer into exactly one capture thread and
// never shares it (the same guarantee the X11 capturer's private `Display`
// gets); the GDI handles are private to that thread and are deleted there on
// drop, so no two threads are ever inside one GDI object.
unsafe impl Send for WindowsCapturer {}

impl WindowsCapturer {
    /// Capture the virtual screen of the desktop this process runs in.
    pub fn new() -> Result<WindowsCapturer> {
        WindowsCapturer::new_with_timestamp(Box::new(SystemTimestamp::default()))
    }

    /// As [`WindowsCapturer::new`], with the frame timestamps taken from
    /// `timestamps` instead of the wall clock (tests inject a fake clock and
    /// never sleep; AGENTS.md).
    pub fn new_with_timestamp(timestamps: Box<dyn TimestampSource>) -> Result<WindowsCapturer> {
        let screen = virtual_screen();
        if screen.width <= 0 || screen.height <= 0 {
            return Err(SessionError::Backend(
                "the virtual screen reports no size".into(),
            ));
        }
        // DXGI Desktop Duplication is the primary path; when the desktop
        // refuses it (no hardware adapter, a rotated or non-BGRA monitor, or a
        // covered desktop) the capturer falls back to GDI BitBlt.
        let dxgi = dxgi::DuplicationCapture::try_new(screen).ok();
        Ok(WindowsCapturer {
            screen,
            timestamps,
            dxgi,
            dc: None,
            mem_dc: None,
            bitmap: None,
            old_object: None,
            pixels: Vec::new(),
        })
    }

    pub fn width(&self) -> u32 {
        self.screen.width as u32
    }

    pub fn height(&self) -> u32 {
        self.screen.height as u32
    }

    /// Grab one full virtual-screen frame. The pixels are BGRA (byte order
    /// B, G, R, A; alpha 0), top-left first, and the timestamp comes from the
    /// injected clock.
    ///
    /// The two capture paths are separate methods: the frame the DXGI path
    /// returns borrows `self.dxgi` for as long as the caller holds it, which
    /// would overlap the GDI path's `&mut self` in one body (E0499). The
    /// dispatch is on `is_some` so neither path re-borrows what the other
    /// holds.
    pub fn frame(&mut self) -> Result<Frame<'_>> {
        if self.dxgi.is_some() {
            return self.frame_dxgi();
        }
        self.frame_gdi()
    }

    /// Whether the desktop delivered a new frame since the last call. DXGI
    /// Desktop Duplication answers with a zero-wait acquisition (no copy when
    /// static); the GDI fallback cannot know, so it always answers true and
    /// the caller compares pixels (issue #35).
    pub fn screen_changed(&mut self) -> bool {
        match self.dxgi.as_mut() {
            Some(dxgi) => dxgi.screen_changed().unwrap_or(true),
            None => true,
        }
    }

    /// The current frame timestamp in milliseconds, for a frame encoded
    /// without a grab (issue #35's liveness frame).
    pub fn timestamp_ms(&mut self) -> u64 {
        self.timestamps.timestamp_ms()
    }

    /// One frame through DXGI Desktop Duplication ([`super::dxgi`]).
    fn frame_dxgi(&mut self) -> Result<Frame<'_>> {
        let Some(dxgi) = self.dxgi.as_mut() else {
            // frame() routes here only while the DXGI capture exists.
            return Err(SessionError::Backend("the DXGI capture is gone".into()));
        };
        dxgi.frame()?;
        let pts_ms = self.timestamps.timestamp_ms();
        Ok(Frame {
            data: dxgi.pixels(),
            pts_ms,
        })
    }

    /// One frame through the GDI `BitBlt` fallback.
    fn frame_gdi(&mut self) -> Result<Frame<'_>> {
        self.ensure_objects()?;
        let width = self.screen.width;
        let height = self.screen.height;
        unsafe {
            // SAFETY: ensure_objects has set every handle by now, so the
            // unwraps are Some; the handles belong to this capturer's thread
            // and the BitBlt/GetDIBits calls below use them in the documented
            // GDI order with valid sizes (the screen rectangle and the bitmap
            // created to match it).
            let dc = self.dc.unwrap();
            let mem_dc = self.mem_dc.unwrap();
            let bitmap = self.bitmap.unwrap();
            if ffi::BitBlt(
                mem_dc,
                0,
                0,
                width,
                height,
                dc,
                self.screen.x,
                self.screen.y,
                ffi::SRCCOPY,
            ) == 0
            {
                return Err(super::backend_error("BitBlt"));
            }
            let info = ffi::BITMAPINFO {
                header: ffi::BITMAPINFOHEADER {
                    size: std::mem::size_of::<ffi::BITMAPINFOHEADER>() as u32,
                    width,
                    height: -height, // top-down: row 0 is the top of the screen
                    planes: 1,
                    bit_count: 32,
                    compression: ffi::BI_BITFIELDS,
                    size_image: 0,
                    x_ppm: 0,
                    y_ppm: 0,
                    clr_used: 0,
                    clr_important: 0,
                },
                masks: [ffi::RMASK, ffi::GMASK, ffi::BMASK],
            };
            let lines = ffi::GetDIBits(
                mem_dc,
                bitmap,
                0,
                height,
                self.pixels.as_mut_ptr() as *mut raw::c_void,
                &info,
                ffi::DIB_RGB_COLORS,
            );
            if lines != height {
                return Err(SessionError::Backend(format!(
                    "GetDIBits converted {lines} of {height} rows"
                )));
            }
        }
        let pts_ms = self.timestamps.timestamp_ms();
        Ok(Frame {
            data: &self.pixels,
            pts_ms,
        })
    }

    /// Create the GDI objects on first use, on the calling (capture) thread.
    fn ensure_objects(&mut self) -> Result<()> {
        if self.mem_dc.is_some() {
            return Ok(());
        }
        unsafe {
            // SAFETY: GetDesktopWindow/GetDC and the compatible-object calls
            // take no pointers from untrusted sources; every failure path
            // releases what it already created before returning an error, and
            // the handles stored in `self` are the ones Drop deletes.
            let desktop = ffi::GetDesktopWindow();
            let dc = ffi::GetDC(desktop);
            if dc.is_null() {
                return Err(super::backend_error("GetDC"));
            }
            let mem_dc = ffi::CreateCompatibleDC(dc);
            if mem_dc.is_null() {
                ffi::ReleaseDC(desktop, dc);
                return Err(super::backend_error("CreateCompatibleDC"));
            }
            let bitmap = ffi::CreateCompatibleBitmap(dc, self.screen.width, self.screen.height);
            if bitmap.is_null() {
                ffi::DeleteDC(mem_dc);
                ffi::ReleaseDC(desktop, dc);
                return Err(super::backend_error("CreateCompatibleBitmap"));
            }
            let old = ffi::SelectObject(mem_dc, bitmap);
            if old.is_null() {
                ffi::DeleteObject(bitmap);
                ffi::DeleteDC(mem_dc);
                ffi::ReleaseDC(desktop, dc);
                return Err(super::backend_error("SelectObject"));
            }
            self.dc = Some(dc);
            self.mem_dc = Some(mem_dc);
            self.bitmap = Some(bitmap);
            self.old_object = Some(old);
            self.pixels = vec![0u8; self.screen.width as usize * self.screen.height as usize * 4];
            Ok(())
        }
    }
}

impl Drop for WindowsCapturer {
    fn drop(&mut self) {
        unsafe {
            // SAFETY: every handle here was created by ensure_objects on this
            // capturer's thread; the Option::take calls run once, so each
            // object is deleted exactly once, and the old bitmap is restored
            // before the memory DC dies.
            if let Some(mem_dc) = self.mem_dc.take() {
                if let Some(old) = self.old_object.take() {
                    ffi::SelectObject(mem_dc, old);
                }
                ffi::DeleteDC(mem_dc);
            }
            if let Some(bitmap) = self.bitmap.take() {
                ffi::DeleteObject(bitmap);
            }
            if let Some(dc) = self.dc.take() {
                ffi::ReleaseDC(ffi::GetDesktopWindow(), dc);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clock that hands out queued values: tests never sleep (AGENTS.md).
    struct FakeTimestamps(Vec<u64>);

    impl TimestampSource for FakeTimestamps {
        fn timestamp_ms(&mut self) -> u64 {
            if self.0.is_empty() {
                panic!("fake clock ran out");
            }
            self.0.remove(0)
        }
    }

    /// A capturer that can read one frame, or `None` (skip) when the desktop
    /// is unavailable — unless `RHYDESK_REQUIRE_WINDOWS_DESKTOP=1` (set on a
    /// real Windows desktop, docs/WINDOWS.md), where the absence fails the test.
    fn capturer_or_skip() -> Option<WindowsCapturer> {
        crate::win::desktop_or_skip("no desktop capture", probe_capture())
    }

    /// Construct a capturer and prove the desktop hands it a frame.
    fn probe_capture() -> crate::Result<WindowsCapturer> {
        let mut cap = WindowsCapturer::new()?;
        cap.frame()?;
        Ok(cap)
    }

    #[test]
    fn the_capturer_covers_the_whole_virtual_screen() {
        let Some(mut capturer) = capturer_or_skip() else {
            return;
        };
        let screen = virtual_screen();
        assert_eq!(
            (capturer.width(), capturer.height()),
            (screen.width as u32, screen.height as u32)
        );
        let frame = capturer.frame().expect("a frame of the virtual screen");
        assert_eq!(
            frame.data.len(),
            screen.width as usize * screen.height as usize * 4,
            "the frame is not one BGRA pixel per screen pixel"
        );
    }

    #[test]
    fn frames_carry_timestamps_from_the_injected_clock() {
        let Some(mut capturer) = capturer_or_skip() else {
            return;
        };
        capturer.timestamps = Box::new(FakeTimestamps(vec![111, 222]));
        assert_eq!(capturer.frame().expect("frame").pts_ms, 111);
        assert_eq!(capturer.frame().expect("frame").pts_ms, 222);
    }

    /// The daemon moves one capturer into its capture thread (task rd22), so
    /// the capturer must be `Send`; this pins that guarantee at compile time.
    #[test]
    fn the_windows_capturer_is_send_for_the_daemon_capture_thread() {
        fn assert_send<T: Send>() {}
        assert_send::<WindowsCapturer>();
    }
}
