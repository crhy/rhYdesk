//! Screen capture over X11 MIT-SHM.
//!
//! Adapted from RustDesk's `libs/scrap/src/x11/capturer.rs` @
//! c8fcee54fa301850cbe22190e0c2dc38ba4f67bf (AGPL-3.0), with the geometry
//! handling of `libs/scrap/src/x11/iter.rs`. RustDesk drives the extension
//! through XCB; rhYdesk uses the Xlib MIT-SHM path (`XShmAttach`,
//! `XShmCreateImage`, `XShmGetImage`) so the capturer shares the crate's
//! existing Xlib connection handling. The lifecycle is the same: create a
//! private shared-memory segment, attach it to the server, grab the root
//! window into it per frame, and detach and remove the segment on drop.
//! Frames are BGRA (4 bytes per pixel); the screen size comes from the root
//! window's geometry, and the pixel format from its depth (24 or 32).
//!
//! Frame timestamps come from an injected [`TimestampSource`] so tests never
//! sleep (AGENTS.md).

use crate::ffi;
use crate::{open_display, Result, SessionError};
use std::os::raw;
use std::ptr;
use std::time::Instant;

/// Where frame timestamps come from. Production uses [`SystemTimestamp`];
/// tests inject a deterministic source.
pub trait TimestampSource {
    /// Milliseconds for the next frame; must not block.
    fn timestamp_ms(&mut self) -> u64;
}

/// Wall-clock timestamps in milliseconds since the first frame.
#[derive(Default)]
pub struct SystemTimestamp {
    start: Option<Instant>,
}

impl TimestampSource for SystemTimestamp {
    fn timestamp_ms(&mut self) -> u64 {
        let start = *self.start.get_or_insert_with(Instant::now);
        start.elapsed().as_millis() as u64
    }
}

/// One captured screen: BGRA bytes (byte order B, G, R, A; the alpha byte is
/// 0 on 24-bit servers) and a presentation timestamp in milliseconds.
pub struct Frame<'a> {
    pub data: &'a [u8],
    pub pts_ms: u64,
}

/// Captures the root window of one X display through MIT-SHM.
pub struct Capturer {
    dpy: *mut ffi::Display,
    root: ffi::Window,
    // XShmCreateImage keeps a pointer to this struct inside the XImage, so
    // it must outlive the image: it lives on the heap, not on the stack.
    shminfo: Box<ffi::ShmSegmentInfo>,
    image: *mut raw::c_void,
    width: u32,
    height: u32,
    timestamps: Box<dyn TimestampSource>,
}

impl Capturer {
    /// Open `display` (`None` uses `$DISPLAY`) and start capturing.
    pub fn new(display: Option<&str>) -> Result<Capturer> {
        Capturer::new_with_timestamp(display, Box::new(SystemTimestamp::default()))
    }

    /// As [`Capturer::new`], with the frame timestamps taken from
    /// `timestamps` instead of the wall clock.
    pub fn new_with_timestamp(
        display: Option<&str>,
        timestamps: Box<dyn TimestampSource>,
    ) -> Result<Capturer> {
        let dpy = open_display(display)?;
        match Capturer::init(dpy, timestamps) {
            Ok(capturer) => Ok(capturer),
            Err(err) => {
                unsafe {
                    ffi::XCloseDisplay(dpy);
                }
                Err(err)
            }
        }
    }

    fn init(dpy: *mut ffi::Display, timestamps: Box<dyn TimestampSource>) -> Result<Capturer> {
        let root = unsafe { ffi::XDefaultRootWindow(dpy) };
        // XGetGeometry stores through every output pointer without checking
        // it, so all seven must be valid even when the values are unused.
        let mut root_return: ffi::Window = 0;
        let mut x = 0;
        let mut y = 0;
        let mut width = 0u32;
        let mut height = 0u32;
        let mut border_width = 0;
        let mut depth = 0u32;
        let got = unsafe {
            ffi::XGetGeometry(
                dpy,
                root,
                &mut root_return,
                &mut x,
                &mut y,
                &mut width,
                &mut height,
                &mut border_width,
                &mut depth,
            )
        };
        if got == 0 {
            return Err(SessionError::Backend("XGetGeometry failed".into()));
        }
        if depth != 24 && depth != 32 {
            return Err(SessionError::Backend(format!(
                "screen depth {depth} is not a 32-bit packed format"
            )));
        }
        if unsafe { ffi::XShmQueryExtension(dpy) } == 0 {
            return Err(SessionError::Backend(
                "the MIT-SHM extension is unavailable".into(),
            ));
        }

        let size = width as usize * height as usize * 4;
        let shmid = unsafe { ffi::shmget(ffi::IPC_PRIVATE, size, ffi::IPC_CREAT | 0o777) };
        if shmid < 0 {
            return Err(backend_from_os("shmget"));
        }
        let addr = unsafe { ffi::shmat(shmid, ptr::null(), ffi::SHM_RDONLY) };
        if addr as isize == -1 {
            unsafe {
                ffi::shmctl(shmid, ffi::IPC_RMID, ptr::null_mut());
            }
            return Err(backend_from_os("shmat"));
        }

        let mut shminfo = Box::new(ffi::ShmSegmentInfo {
            shmseg: 0,
            shmid,
            shmaddr: addr as *mut raw::c_char,
            read_only: 0,
        });
        if unsafe { ffi::XShmAttach(dpy, &mut *shminfo) } == 0 {
            unsafe {
                ffi::shmdt(addr);
                ffi::shmctl(shmid, ffi::IPC_RMID, ptr::null_mut());
            }
            return Err(SessionError::Backend("XShmAttach failed".into()));
        }

        let screen = unsafe { ffi::XDefaultScreen(dpy) };
        let visual = unsafe { ffi::XDefaultVisual(dpy, screen) };
        let image = unsafe {
            ffi::XShmCreateImage(
                dpy,
                visual,
                depth,
                ffi::ZPIXMAP,
                shminfo.shmaddr,
                &mut *shminfo,
                width,
                height,
            )
        };
        if image.is_null() {
            unsafe {
                ffi::XShmDetach(dpy, &mut *shminfo);
                ffi::shmdt(addr);
                ffi::shmctl(shmid, ffi::IPC_RMID, ptr::null_mut());
            }
            return Err(SessionError::Backend("XShmCreateImage failed".into()));
        }

        Ok(Capturer {
            dpy,
            root,
            shminfo,
            image,
            width,
            height,
            timestamps,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Grab the next full-screen frame. The server writes the segment before
    /// the request completes, so the pixels are readable as soon as this
    /// returns (verified against Xvfb).
    pub fn frame(&mut self) -> Result<Frame<'_>> {
        let got =
            unsafe { ffi::XShmGetImage(self.dpy, self.root, self.image, 0, 0, ffi::ALL_PLANES) };
        if got == 0 {
            return Err(SessionError::Backend("XShmGetImage failed".into()));
        }
        let size = self.width as usize * self.height as usize * 4;
        Ok(Frame {
            data: unsafe { std::slice::from_raw_parts(self.shminfo.shmaddr as *const u8, size) },
            pts_ms: self.timestamps.timestamp_ms(),
        })
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        unsafe {
            // XDestroyImage frees the XImage but leaves the mapping to the
            // client (verified), so detach, unmap and remove it here.
            ffi::XDestroyImage(self.image);
            ffi::XShmDetach(self.dpy, &mut *self.shminfo);
            ffi::shmdt(self.shminfo.shmaddr as *mut raw::c_void);
            ffi::shmctl(self.shminfo.shmid, ffi::IPC_RMID, ptr::null_mut());
            ffi::XCloseDisplay(self.dpy);
        }
    }
}

fn backend_from_os(what: &str) -> SessionError {
    SessionError::Backend(format!("{what}: {}", std::io::Error::last_os_error()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xvfb::{fill_rect, Xvfb};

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

    /// The pattern both capture tests draw: X colors 0xRRGGBB on the root
    /// window. Xvfb's 24-bit TrueColor visual stores them as packed BGRA
    /// with alpha 0, so a red pixel (0xFF0000) reads back as 0x00FF0000.
    fn draw_pattern(conn: &crate::xvfb::TestConn) {
        fill_rect(conn, 10, 10, 50, 50, 0xFF0000); // red
        fill_rect(conn, 100, 100, 50, 50, 0xFFFFFF); // white
        fill_rect(conn, 200, 200, 50, 50, 0x0000FF); // blue
    }

    fn pixel(frame: &Frame<'_>, width: usize, x: usize, y: usize) -> u32 {
        let i = (y * width + x) * 4;
        u32::from_le_bytes([
            frame.data[i],
            frame.data[i + 1],
            frame.data[i + 2],
            frame.data[i + 3],
        ])
    }

    #[test]
    fn capture_reads_the_test_pattern_under_xvfb() {
        let Some(xvfb) = Xvfb::start() else { return };
        let conn = crate::xvfb::TestConn::open(&xvfb.display).expect("open");
        draw_pattern(&conn);
        let mut capturer = Capturer::new(Some(&xvfb.display)).expect("capture");
        assert_eq!(capturer.width(), 1024);
        assert_eq!(capturer.height(), 768);
        let frame = capturer.frame().expect("frame");
        assert_eq!(frame.data.len(), 1024 * 768 * 4);
        assert_eq!(pixel(&frame, 1024, 20, 20), 0x00FF_0000); // red
        assert_eq!(pixel(&frame, 1024, 120, 120), 0x00FF_FFFF); // white
        assert_eq!(pixel(&frame, 1024, 220, 220), 0x0000_00FF); // blue
        assert_eq!(pixel(&frame, 1024, 0, 0), 0x0000_0000); // black root
    }

    #[test]
    fn frames_carry_timestamps_from_the_injected_clock() {
        let Some(xvfb) = Xvfb::start() else { return };
        let conn = crate::xvfb::TestConn::open(&xvfb.display).expect("open");
        draw_pattern(&conn);
        let mut capturer = Capturer::new_with_timestamp(
            Some(&xvfb.display),
            Box::new(FakeTimestamps(vec![111, 222, 333])),
        )
        .expect("capture");
        assert_eq!(capturer.frame().expect("frame").pts_ms, 111);
        assert_eq!(capturer.frame().expect("frame").pts_ms, 222);
        assert_eq!(capturer.frame().expect("frame").pts_ms, 333);
    }

    #[test]
    fn captured_pattern_survives_an_encode_decode_round_trip() {
        let Some(xvfb) = Xvfb::start() else { return };
        let conn = crate::xvfb::TestConn::open(&xvfb.display).expect("open");
        draw_pattern(&conn);
        let mut capturer = Capturer::new(Some(&xvfb.display)).expect("capture");
        // Three captures of the static pattern: the first is the keyframe,
        // the rest are inter frames, like a live session.
        let mut captured = Vec::new();
        for _ in 0..3 {
            let frame = capturer.frame().expect("frame");
            captured.push(frame.data.to_vec());
        }
        let mut encoder = crate::encode::Encoder::vp9(capturer.width(), capturer.height(), 2000)
            .expect("encoder");
        let mut packets = Vec::new();
        for (i, data) in captured.iter().enumerate() {
            packets.extend(encoder.encode(i as i64 * 33, data).expect("encode"));
        }
        packets.extend(encoder.flush().expect("flush"));

        let mut decoder = crate::encode::Decoder::vp9().expect("decoder");
        let mut decoded = Vec::new();
        for packet in &packets {
            decoded.extend(decoder.decode(&packet.data).expect("decode"));
        }
        decoded.extend(decoder.flush().expect("flush"));
        assert_eq!(
            decoded.len(),
            captured.len(),
            "decoded {} frames, captured {}",
            decoded.len(),
            captured.len()
        );

        let mut worst = f64::INFINITY;
        for (frame, out) in captured.iter().zip(&decoded) {
            worst = worst.min(crate::encode::psnr_bgra(frame, &out.to_bgra()));
        }
        eprintln!("Xvfb capture -> VP9 round trip: {worst:.1} dB");
        assert!(
            worst > 30.0,
            "round-trip PSNR {worst:.1} dB is at or below 30 dB"
        );
    }

    #[test]
    fn an_unopenable_display_fails_as_a_connection_error() {
        let _access = crate::xvfb::x_access();
        crate::xvfb::init_x_threads();
        assert!(matches!(
            Capturer::new(Some(":99999")),
            Err(SessionError::Connection(_))
        ));
    }
}
