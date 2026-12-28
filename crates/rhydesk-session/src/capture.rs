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
//! sleep (AGENTS.md); the frame types themselves live in [`crate::frame`] so
//! the Windows capturer shares them.

use crate::ffi;
use crate::frame::{Frame, SystemTimestamp, TimestampSource};
use crate::open_display;
use crate::{Result, SessionError};
use std::os::raw;
use std::ptr;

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
    /// The DAMAGE extension's tracker resource on the root window; `None`
    /// when the server has no change tracking, and [`Capturer::screen_changed`]
    /// then always answers true so the caller falls back to comparing pixels
    /// (issue #35).
    damage: Option<raw::c_ulong>,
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
                // SAFETY: dpy is the connection open_display just opened;
                // closing it here releases it exactly once on the error path.
                unsafe {
                    ffi::XCloseDisplay(dpy);
                }
                Err(err)
            }
        }
    }

    fn init(dpy: *mut ffi::Display, timestamps: Box<dyn TimestampSource>) -> Result<Capturer> {
        // SAFETY: dpy is a live connection to the X server (open_display
        // checked it), so the root-window query against it is valid.
        let root = unsafe { ffi::XDefaultRootWindow(dpy) };
        let mut root_return: ffi::Window = 0;
        let mut x = 0;
        let mut y = 0;
        let mut width = 0u32;
        let mut height = 0u32;
        let mut border_width = 0;
        let mut depth = 0u32;
        // SAFETY: dpy is live and root is its root window (queried above).
        // XGetGeometry stores through every output pointer without checking
        // it, so all seven must be valid even when the values are unused;
        // they are all initialized above.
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
        // SAFETY: dpy is live; the extension query is a read-only probe
        // against the connection.
        if unsafe { ffi::XShmQueryExtension(dpy) } == 0 {
            return Err(SessionError::Backend(
                "the MIT-SHM extension is unavailable".into(),
            ));
        }

        let size = width as usize * height as usize * 4;
        // SAFETY: shmget is a plain syscall: the key is IPC_PRIVATE and the
        // size is the width*height*4 bytes the geometry query above reported.
        let shmid = unsafe { ffi::shmget(ffi::IPC_PRIVATE, size, ffi::IPC_CREAT | 0o777) };
        if shmid < 0 {
            return Err(backend_from_os("shmget"));
        }
        // SAFETY: shmid is the segment shmget just created; attaching it
        // read-only maps it into this process, where it lives until shmdt.
        let addr = unsafe { ffi::shmat(shmid, ptr::null(), ffi::SHM_RDONLY) };
        if addr as isize == -1 {
            // SAFETY: shmid is the segment shmget created; on the attach
            // failure path it is removed exactly once here.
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
        // SAFETY: dpy is live; shminfo describes the segment shmat just
        // mapped (shmaddr is its valid mapping, shmid its identifier), so
        // the server-side attach is well-formed.
        if unsafe { ffi::XShmAttach(dpy, &mut *shminfo) } == 0 {
            // SAFETY: addr is the mapping shmat returned and shmid its
            // segment; both are valid and released exactly once here.
            unsafe {
                ffi::shmdt(addr);
                ffi::shmctl(shmid, ffi::IPC_RMID, ptr::null_mut());
            }
            return Err(SessionError::Backend("XShmAttach failed".into()));
        }

        // SAFETY: dpy is live; the default-screen index is read from its
        // connection state.
        let screen = unsafe { ffi::XDefaultScreen(dpy) };
        // SAFETY: dpy is live and screen is its default screen (queried
        // immediately above), so the returned visual pointer is valid for
        // this connection.
        let visual = unsafe { ffi::XDefaultVisual(dpy, screen) };
        // SAFETY: dpy is live and visual belongs to it (default screen);
        // `&mut *shminfo` points into the heap box that must outlive the
        // image (see the struct docs), and the data pointer is the mapping
        // shmat returned for the segment.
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
            // SAFETY: all three resources were created above and are live;
            // each is detached, unmapped and removed exactly once here.
            unsafe {
                ffi::XShmDetach(dpy, &mut *shminfo);
                ffi::shmdt(addr);
                ffi::shmctl(shmid, ffi::IPC_RMID, ptr::null_mut());
            }
            return Err(SessionError::Backend("XShmCreateImage failed".into()));
        }

        // Change tracking (issue #35): a DAMAGE tracker on the root window
        // reports every draw there and in its children, so the capture thread
        // can skip the grab while the screen is still. A server without the
        // extension leaves this None and the caller compares pixels instead.
        let damage = {
            let mut major_opcode = 0;
            let mut first_event = 0;
            let mut first_error = 0;
            let name = std::ffi::CString::new("DAMAGE").expect("a constant name");
            // SAFETY: dpy is live; the query is a read-only probe against the
            // connection and all three output pointers are valid locals.
            let has_damage = unsafe {
                ffi::XQueryExtension(
                    dpy,
                    name.as_ptr(),
                    &mut major_opcode,
                    &mut first_event,
                    &mut first_error,
                )
            } != 0;
            if has_damage {
                // SAFETY: dpy is live and root is its root window; the tracker
                // is created on it and destroyed on drop.
                let resource = unsafe { ffi::XDamageCreate(dpy, root, ffi::RAW_DAMAGE_EVENT) };
                if resource != 0 {
                    Some(resource)
                } else {
                    None
                }
            } else {
                None
            }
        };

        // The server may already have queued damage for the tracker (Xvfb
        // paints its root screen at startup); drain it once so the first
        // screen_changed() reflects draws made after the tracker was created.
        if damage.is_some() {
            let mut event = [0u8; 192];
            // SAFETY: dpy is the live connection opened above; XSync and
            // XPending/XNextEvent read its queue, and the buffer is the
            // XEvent union XNextEvent fills.
            unsafe {
                ffi::XSync(dpy, 0);
                while ffi::XPending(dpy) > 0 {
                    ffi::XNextEvent(dpy, event.as_mut_ptr().cast());
                }
            }
        }

        Ok(Capturer {
            dpy,
            root,
            shminfo,
            image,
            width,
            height,
            timestamps,
            damage,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// The root window's current size, asked of the server.
    pub fn screen_size(&self) -> Result<(u32, u32)> {
        let mut root_return: ffi::Window = 0;
        let (mut x, mut y, mut border_width) = (0, 0, 0);
        let (mut width, mut height, mut depth) = (0u32, 0u32, 0u32);
        // SAFETY: self.dpy is the live connection this capturer opened and
        // self.root its root window; every output pointer is a valid local.
        let got = unsafe {
            ffi::XGetGeometry(
                self.dpy,
                self.root,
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
        Ok((width, height))
    }

    /// Whether anything was drawn on the screen since the last call: drains
    /// the DAMAGE reports of the root window. A server without the extension
    /// has nothing to ask, so the answer is always true and the caller falls
    /// back to comparing pixels (issue #35).
    pub fn screen_changed(&mut self) -> bool {
        if self.damage.is_none() {
            return true;
        }
        // Xvfb queues a client's damage reports and flushes them only when
        // that connection round-trips, so sync before draining (verified
        // against Xvfb and Xorg). This connection selects no events, so
        // anything in its queue is a damage report: something was drawn.
        // SAFETY: self.dpy is the live connection this capturer opened.
        unsafe {
            ffi::XSync(self.dpy, 0);
        }
        // The XEvent union is 192 bytes; zeroed so it is well-formed.
        let mut event = [0u8; 192];
        let mut changed = false;
        loop {
            // SAFETY: self.dpy is the live connection this capturer opened;
            // XPending and XNextEvent read its queue, and the buffer is the
            // XEvent union XNextEvent fills.
            if unsafe { ffi::XPending(self.dpy) } == 0 {
                break;
            }
            // SAFETY: the same live connection and queue; the zeroed 192-byte
            // buffer is the XEvent union XNextEvent fills.
            unsafe { ffi::XNextEvent(self.dpy, event.as_mut_ptr().cast()) };
            changed = true;
        }
        changed
    }

    /// Whether the server tracks screen damage (task tr2): when true,
    /// [`Self::screen_changed`] answering true means pixels really moved, so
    /// the host can skip comparing the whole frame against the last one.
    pub fn change_tracking(&self) -> bool {
        self.damage.is_some()
    }

    /// The current frame timestamp in milliseconds, for a frame encoded
    /// without a grab (issue #35's liveness frame).
    pub fn timestamp_ms(&mut self) -> u64 {
        self.timestamps.timestamp_ms()
    }

    /// The screen's refresh rate in Hz through XRandr, best effort (issue
    /// #33): `None` when the extension is absent, no Crtc is active, or the
    /// computed rate is implausible. The host caps its capture by it.
    pub fn refresh_hz(&self) -> Option<u16> {
        // SAFETY: self.dpy is the live connection this capturer opened and
        // self.root its root window; both are valid for the XRandr queries.
        refresh_hz_of(self.dpy, self.root)
    }

    /// Grab the next full-screen frame. The server writes the segment before
    /// the request completes, so the pixels are readable as soon as this
    /// returns (verified against Xvfb). When the screen changed size since
    /// the capturer opened, nothing is grabbed and the new size is returned as
    /// [`SessionError::GeometryChanged`]: grabbing the old size from a smaller
    /// root fails with BadMatch.
    pub fn frame(&mut self) -> Result<Frame<'_>> {
        let (width, height) = self.screen_size()?;
        if (width, height) != (self.width, self.height) {
            return Err(SessionError::GeometryChanged { width, height });
        }
        let got = unsafe {
            // SAFETY: self.dpy is the live connection this capturer opened and
            // self.image was created from it with the attached segment, so the
            // grab is well-formed and writes into the shared-memory segment.
            ffi::XShmGetImage(self.dpy, self.root, self.image, 0, 0, ffi::ALL_PLANES)
        };
        if got == 0 {
            return Err(SessionError::Backend("XShmGetImage failed".into()));
        }
        let size = self.width as usize * self.height as usize * 4;
        Ok(Frame {
            // SAFETY: shmaddr points to the width*height*4 bytes of the
            // attached segment (the size shmget created and the grab just
            // filled); the mapping lives as long as this capturer, which
            // outlives the returned frame borrow.
            data: unsafe { std::slice::from_raw_parts(self.shminfo.shmaddr as *const u8, size) },
            pts_ms: self.timestamps.timestamp_ms(),
        })
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        // SAFETY: every handle here was created by Capturer::init and is
        // owned by this capturer; drop runs exactly once, so each resource
        // is released exactly once.
        unsafe {
            // The DAMAGE tracker goes before the connection closes.
            if let Some(damage) = self.damage {
                ffi::XDamageDestroy(self.dpy, damage);
            }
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

/// The refresh rate in Hz of the active CRTCs on this display (issue #33):
/// the rate of each active Crtc's mode, `dotClock / (hTotal * vTotal)`, and
/// the minimum across them - a safe cap for a multi-monitor root. Best
/// effort: `None` when XRandr is absent, no Crtc is active, or the rate is
/// implausible (outside 20-360 Hz).
fn refresh_hz_of(dpy: *mut ffi::Display, root: ffi::Window) -> Option<u16> {
    let mut event_base = 0i32;
    let mut error_base = 0i32;
    // SAFETY: dpy is a live connection; the extension query writes the two
    // out-parameters, which are this frame's locals.
    if unsafe { ffi::XRRQueryExtension(dpy, &mut event_base, &mut error_base) } == 0 {
        return None;
    }
    // SAFETY: dpy is live and root is its root window; the returned resources
    // are freed below exactly once.
    let resources = unsafe { ffi::XRRGetScreenResourcesCurrent(dpy, root) };
    if resources.is_null() {
        return None;
    }
    let mut best: Option<u16> = None;
    // SAFETY: resources is the structure XRRGetScreenResourcesCurrent just
    // returned; its arrays are valid for ncrtc/nmode entries, and each
    // CrtcInfo is freed before the loop moves on.
    unsafe {
        let info_list = &*resources;
        for i in 0..info_list.ncrtc as usize {
            let crtc = *info_list.crtc.add(i);
            let crtc_ptr = ffi::XRRGetCrtcInfo(dpy, resources, crtc);
            if crtc_ptr.is_null() {
                continue;
            }
            let crtc_info = &*crtc_ptr;
            if crtc_info.mode != 0 && info_list.nmode > 0 && !info_list.modes.is_null() {
                for m in 0..info_list.nmode as usize {
                    let mode = &*info_list.modes.add(m);
                    if mode.id != crtc_info.mode
                        || mode.h_total == 0
                        || mode.v_total == 0
                        || mode.dot_clock == 0
                    {
                        continue;
                    }
                    let rate = mode.dot_clock as f64 / (mode.h_total as f64 * mode.v_total as f64);
                    let hz = rate.round() as u64;
                    if (20..=360).contains(&hz) {
                        best = Some(best.map_or(hz as u16, |current: u16| current.min(hz as u16)));
                    }
                    break;
                }
            }
            ffi::XRRFreeCrtcInfo(crtc_ptr);
        }
        ffi::XRRFreeScreenResources(resources);
    }
    best
}

/// The viewer machine's display (issue #33): its refresh rate in Hz and its
/// root size in pixels, advertised in the session request so the host can cap
/// its capture. Best effort: `None` when the display cannot be opened, XRandr
/// is absent, or the refresh is implausible.
pub fn display_info(display: Option<&str>) -> Option<(u16, u32, u32)> {
    let dpy = open_display(display).ok()?;
    // SAFETY: dpy is the live connection open_display just opened; the root,
    // geometry and refresh queries run against it, and the connection is
    // closed exactly once here.
    let (rate, size) = unsafe {
        let root = ffi::XDefaultRootWindow(dpy);
        let rate = refresh_hz_of(dpy, root);
        let mut root_return: ffi::Window = 0;
        let (mut x, mut y, mut border_width) = (0, 0, 0);
        let (mut width, mut height, mut depth) = (0u32, 0u32, 0u32);
        let got = ffi::XGetGeometry(
            dpy,
            root,
            &mut root_return,
            &mut x,
            &mut y,
            &mut width,
            &mut height,
            &mut border_width,
            &mut depth,
        );
        let size = (got != 0).then_some((width, height));
        ffi::XCloseDisplay(dpy);
        (rate, size)
    };
    match (rate, size) {
        (Some(rate), Some((width, height))) => Some((rate, width, height)),
        _ => None,
    }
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
    fn a_resolution_change_is_reported_instead_of_grabbed() {
        // The host daemon died when bigboy went from 4K to 1080p: the capturer
        // kept grabbing its old size. It now checks the root size first and
        // reports the new one, so the daemon can reopen at that size.
        let Some(xvfb) = Xvfb::start() else { return };
        let mut capturer = Capturer::new(Some(&xvfb.display)).expect("capture");
        // Pretend the capturer opened a larger screen than the root is now.
        capturer.width = 3840;
        capturer.height = 2160;
        match capturer.frame() {
            Err(SessionError::GeometryChanged { width, height }) => {
                assert_eq!((width, height), (1024, 768));
            }
            Err(other) => panic!("expected GeometryChanged, got {other}"),
            Ok(_) => panic!("expected GeometryChanged, got a frame"),
        }
    }

    #[test]
    fn an_x_protocol_error_does_not_exit_the_process() {
        // Xlib's default handler exits on any protocol error. Grabbing a full
        // screen image at an offset is a BadMatch; with the rhYdesk handler
        // the request fails, the error is counted, and the process lives on.
        let Some(xvfb) = Xvfb::start() else { return };
        let capturer = Capturer::new(Some(&xvfb.display)).expect("capture");
        let errors_before = crate::x_error_count();
        // SAFETY: the display, root and image all belong to the live capturer.
        let got = unsafe {
            ffi::XShmGetImage(
                capturer.dpy,
                capturer.root,
                capturer.image,
                512,
                512,
                ffi::ALL_PLANES,
            )
        };
        assert_eq!(got, 0, "an out-of-bounds grab must fail");
        assert!(crate::x_error_count() > errors_before);
        drop(capturer);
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

    /// Poll `screen_changed` until it answers true, bounded: the DAMAGE
    /// report is delivered asynchronously, so a draw may not have reached the
    /// capturer's queue yet (the same bounded-poll shape the daemon tests use).
    #[cfg(unix)]
    fn wait_for_change(capturer: &mut Capturer) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !capturer.screen_changed() {
            assert!(
                std::time::Instant::now() < deadline,
                "the draw never reported damage"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn the_damage_extension_reports_a_change_once_then_quiescence_under_xvfb() {
        // Issue #35: the capturer must be able to say "nothing was drawn"
        // without reading a pixel, so a still screen costs no grab.
        let Some(xvfb) = Xvfb::start() else { return };
        let conn = crate::xvfb::TestConn::open(&xvfb.display).expect("open");
        let mut capturer = Capturer::new(Some(&xvfb.display)).expect("capture");
        assert!(capturer.damage.is_some(), "Xvfb has the DAMAGE extension");

        // Nothing drawn since the tracker was created: the screen is still.
        assert!(
            !capturer.screen_changed(),
            "a fresh screen reports no change"
        );
        assert!(!capturer.screen_changed());

        fill_rect(&conn, 10, 10, 50, 50, 0xFF0000);
        wait_for_change(&mut capturer);
        // The change is reported once; after draining, the screen is still.
        assert!(
            !capturer.screen_changed(),
            "draining reports the change once"
        );
        assert!(!capturer.screen_changed());

        fill_rect(&conn, 100, 100, 50, 50, 0xFFFFFF);
        wait_for_change(&mut capturer);
        assert!(!capturer.screen_changed());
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
