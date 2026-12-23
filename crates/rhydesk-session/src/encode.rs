//! VP8/VP9 video encoding and decoding over libvpx.
//!
//! Adapted from RustDesk's `libs/scrap/src/common/vpxcodec.rs` @
//! c8fcee54fa301850cbe22190e0c2dc38ba4f67bf (AGPL-3.0), trimmed to what
//! rhYdesk needs: no protobuf frames, no quality/two-pass controls, no
//! hardware codecs. The live-encoding settings follow RustDesk: CBR, realtime
//! deadline, dropped-frame threshold 25, undershoot 95, error resilience on,
//! and the codec speed controls (VP9: cpu-used 7 with row multi-threading and
//! 4 tile columns; VP8: cpu-used 12). RustDesk's `STRIDE_ALIGN` (64, from
//! `libs/scrap/src/common/mod.rs`) aligns the I420 plane strides.
//!
//! One deliberate deviation: RustDesk disables keyframes after the first
//! (`kf_max_dist = 0`) because its connection is persistent and never loses a
//! frame. rhYdesk's video queue drops the oldest frame when the encoder falls
//! behind, so a stream with a single keyframe breaks permanently once that
//! keyframe is dropped or a controller joins mid-stream. Keyframes are therefore
//! periodic (`VPX_KF_AUTO`, at most [`KEYFRAME_INTERVAL`] frames apart), so a
//! dropped frame or a late joiner resyncs at the next keyframe.
//!
//! RustDesk converts BGRA captures to I420 with libyuv
//! (`libs/scrap/src/convert.rs`); rhYdesk has no libyuv dependency, so the
//! BGRA <-> I420 conversion below is new code using the BT.601 limited-range
//! matrices in both directions.

use crate::vpx;
use crate::{Result, SessionError};
use std::os::raw;
use std::ptr;
use std::slice;
use std::time::{Duration, Instant};

/// I420 plane stride alignment, as RustDesk uses it (vpx_img_alloc callers).
const STRIDE_ALIGN: raw::c_uint = 64;

/// The greatest number of frames between two keyframes. At the daemon's
/// capture interval this is about two seconds, so a dropped frame or a late
/// joiner resyncs quickly without paying a keyframe every frame.
pub const KEYFRAME_INTERVAL: u32 = 60;

/// Which libvpx algorithm a codec handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    Vp8,
    Vp9,
}

/// One encoded video frame, owned by the caller.
#[derive(Clone, Debug)]
pub struct Packet {
    pub data: Vec<u8>,
    /// True when the frame starts a GOP (decoder can resync here).
    pub key: bool,
    /// Presentation timestamp in timebase units (milliseconds here).
    pub pts: i64,
}

/// One decoded frame: packed I420 or I444 (plane strides equal the width).
#[derive(Clone, Debug)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    /// True when the stream carries full-resolution chroma (I444): then U and
    /// V are `width * height` bytes each after Y, not half size.
    pub i444: bool,
    /// Y plane (`width * height` bytes), then U, then V (half size for I420,
    /// full size for I444).
    pub yuv: Vec<u8>,
}

impl DecodedFrame {
    /// Convert to packed BGRA (alpha 0xFF), the inverse of the encoder's
    /// input format, BT.601 limited range.
    pub fn to_bgra(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.width as usize * self.height as usize * 4);
        if self.i444 {
            i444_to_bgra(
                &self.yuv,
                self.width as usize,
                self.height as usize,
                &mut out,
            );
        } else {
            i420_to_bgra_into(&self.yuv, self.width, self.height, &mut out);
        }
        out
    }
}

/// Worker threads for a codec, capped at `limit` (RustDesk's
/// `codec_thread_num`, without its num_cpus/sysinfo dependencies).
fn codec_threads(limit: usize) -> raw::c_uint {
    let n = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(limit);
    n as raw::c_uint
}

fn check(err: vpx::Err, what: &str) -> Result<()> {
    if err == vpx::VPX_CODEC_OK {
        Ok(())
    } else {
        Err(SessionError::Backend(format!(
            "{what} failed: libvpx error {err}"
        )))
    }
}

/// I420 plane layout (strides and plane offsets) as libvpx lays it out for
/// the encoder's dimensions and `STRIDE_ALIGN`.
#[derive(Clone, Copy)]
struct I420Layout {
    y_stride: usize,
    u_offset: usize,
    v_offset: usize,
    uv_stride: usize,
}

/// Encodes BGRA frames to VP8 or VP9 packets.
pub struct Encoder {
    ctx: vpx::vpx_codec_ctx_t,
    width: u32,
    height: u32,
    codec: VideoCodec,
    /// The target bitrate the codec was last opened with, in kbps.
    bitrate_kbps: u32,
    /// True when frames carry full-resolution chroma (VP9 I444 only): colour
    /// keeps the screen's resolution instead of half of it (issue #38).
    i444: bool,
    /// True when the VP9 codec runs in lossless mode (the still-screen
    /// refinement, issue #38): a still desktop becomes visually lossless.
    lossless: bool,
    // Reused per frame: the I420 buffer, its layout and wrapped image.
    yuv: Vec<u8>,
    layout: I420Layout,
    image: vpx::vpx_image_t,
    /// Encode the next frame as a keyframe (a viewer joined or lost one).
    force_keyframe: bool,
}

impl Encoder {
    pub fn vp8(width: u32, height: u32, bitrate_kbps: u32) -> Result<Encoder> {
        Encoder::new(VideoCodec::Vp8, width, height, bitrate_kbps, false)
    }

    pub fn vp9(width: u32, height: u32, bitrate_kbps: u32) -> Result<Encoder> {
        Encoder::new(VideoCodec::Vp9, width, height, bitrate_kbps, false)
    }

    /// A VP9 encoder with full-resolution chroma (I444): coloured text keeps
    /// its edges instead of the 2x2 chroma average of I420 (issue #38).
    pub fn vp9_full(width: u32, height: u32, bitrate_kbps: u32) -> Result<Encoder> {
        Encoder::new(VideoCodec::Vp9, width, height, bitrate_kbps, true)
    }

    fn new(
        codec: VideoCodec,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        i444: bool,
    ) -> Result<Encoder> {
        if width == 0 || height == 0 {
            return Err(SessionError::Backend("zero-sized video dimensions".into()));
        }
        // Probe the plane layout once (RustDesk's get_yuvfmt): strides and
        // plane offsets depend only on the dimensions, the format and
        // STRIDE_ALIGN. Wrapping a sentinel pointer is the documented way
        // to read them without a buffer (vpx_image.h).
        let mut probe = vpx::vpx_image_t::default();
        unsafe {
            // SAFETY: probe is a local default-initialized image; the dangling
            // sentinel is never dereferenced - libvpx only computes the layout
            // from the dimensions (non-zero, checked at the top of this
            // function) and STRIDE_ALIGN.
            vpx::vpx_img_wrap(
                &mut probe,
                if i444 {
                    vpx::VPX_IMG_FMT_I444
                } else {
                    vpx::VPX_IMG_FMT_I420
                },
                width,
                height,
                STRIDE_ALIGN,
                std::ptr::dangling_mut::<raw::c_uchar>(),
            );
        }
        let y_stride = probe.stride[0] as usize;
        let uv_stride = probe.stride[1] as usize;
        let u_offset = (probe.planes[1] as isize - probe.planes[0] as isize) as usize;
        let v_offset = (probe.planes[2] as isize - probe.planes[0] as isize) as usize;
        let chroma_rows = if i444 {
            height as usize
        } else {
            (height as usize).div_ceil(2)
        };
        let yuv_len = v_offset + uv_stride * chroma_rows;

        let mut encoder = Encoder {
            ctx: vpx::vpx_codec_ctx_t::default(),
            width,
            height,
            codec,
            bitrate_kbps,
            i444,
            lossless: false,
            yuv: vec![0u8; yuv_len],
            layout: I420Layout {
                y_stride,
                u_offset,
                v_offset,
                uv_stride,
            },
            image: vpx::vpx_image_t::default(),
            force_keyframe: false,
        };
        encoder.init_codec()?;
        Ok(encoder)
    }

    /// Open the libvpx codec for this encoder's size and target bitrate.
    fn init_codec(&mut self) -> Result<()> {
        // SAFETY: these are libvpx's static `extern` encoder-interface symbols;
        // a shared reference to them is sound and they live for the program's
        // lifetime.
        let iface: *const vpx::vpx_codec_iface_t = unsafe {
            match self.codec {
                VideoCodec::Vp8 => &vpx::vpx_codec_vp8_cx_algo,
                VideoCodec::Vp9 => &vpx::vpx_codec_vp9_cx_algo,
            }
        };
        let mut cfg = vpx::vpx_codec_enc_cfg_t::default();
        check(
            unsafe {
                // SAFETY: iface is a valid static encoder interface (obtained
                // above) and `&mut cfg` points to a local default-initialized
                // config that lives for the call; libvpx fills the defaults and
                // retains nothing.
                vpx::vpx_codec_enc_config_default(iface, &mut cfg, 0)
            },
            "vpx_codec_enc_config_default",
        )?;

        cfg.g_w = self.width;
        cfg.g_h = self.height;
        cfg.g_timebase = vpx::vpx_rational_t { num: 1, den: 1000 };
        cfg.rc_undershoot_pct = 95;
        cfg.rc_dropframe_thresh = 25;
        // No lookahead: libvpx's VP9 default buffers 25 frames before it emits
        // the first packet (~830 ms at 30 fps), which a remote desktop cannot
        // afford. RustDesk's settings left this at the default.
        cfg.g_lag_in_frames = 0;
        cfg.g_threads = codec_threads(64);
        cfg.g_error_resilient = vpx::VPX_ERROR_RESILIENT_DEFAULT;
        cfg.rc_end_usage = vpx::VPX_CBR;
        cfg.kf_mode = vpx::VPX_KF_AUTO;
        cfg.kf_min_dist = 0;
        cfg.kf_max_dist = KEYFRAME_INTERVAL;
        cfg.rc_target_bitrate = self.bitrate_kbps;
        if self.i444 && matches!(self.codec, VideoCodec::Vp9) {
            // VP9 profile 1 is the only profile that carries 4:4:4 chroma;
            // libvpx rejects I444 input under the default profile 0.
            cfg.g_profile = 1;
        }

        check(
            unsafe {
                // SAFETY: self.ctx is a zero-initialized (or just destroyed)
                // context, iface a valid static interface and `&cfg` a config
                // that lives for the call; libvpx initializes the codec state
                // inside ctx.
                vpx::vpx_codec_enc_init_ver(
                    &mut self.ctx,
                    iface,
                    &cfg,
                    0,
                    vpx::VPX_ENCODER_ABI_VERSION,
                )
            },
            "vpx_codec_enc_init_ver",
        )?;

        match self.codec {
            VideoCodec::Vp9 => {
                // Live-encoding speed and multi-threading (RustDesk).
                check(
                    unsafe {
                        // SAFETY: ctx is a live encoder (init above succeeded)
                        // and the control's value type matches
                        // VP8E_SET_CPUUSED; the call retains nothing.
                        vpx::vpx_codec_control_(&mut self.ctx, vpx::VP8E_SET_CPUUSED, 7)
                    },
                    "VP8E_SET_CPUUSED",
                )?;
                check(
                    unsafe {
                        // SAFETY: ctx is a live encoder and the value matches
                        // the VP9E_SET_ROW_MT control; the call retains nothing.
                        vpx::vpx_codec_control_(&mut self.ctx, vpx::VP9E_SET_ROW_MT, 1u32)
                    },
                    "VP9E_SET_ROW_MT",
                )?;
                check(
                    unsafe {
                        // SAFETY: ctx is a live encoder and the value matches
                        // the VP9E_SET_TILE_COLUMNS control; the call retains
                        // nothing.
                        vpx::vpx_codec_control_(&mut self.ctx, vpx::VP9E_SET_TILE_COLUMNS, 4)
                    },
                    "VP9E_SET_TILE_COLUMNS",
                )?;
                if self.lossless {
                    // The still-screen refinement (issue #38): lossless coding
                    // makes a still desktop visually lossless at a tiny size.
                    check(
                        unsafe {
                            // SAFETY: ctx is a live encoder and the value is
                            // the documented unsigned-int lossless switch; the
                            // call retains nothing.
                            vpx::vpx_codec_control_(&mut self.ctx, vpx::VP9E_SET_LOSSLESS, 1u32)
                        },
                        "VP9E_SET_LOSSLESS",
                    )?;
                }
            }
            VideoCodec::Vp8 => {
                check(
                    unsafe {
                        // SAFETY: ctx is a live encoder and 12 is the documented
                        // cpu-used maximum for VP8E_SET_CPUUSED; the call
                        // retains nothing.
                        vpx::vpx_codec_control_(&mut self.ctx, vpx::VP8E_SET_CPUUSED, 12)
                    },
                    "VP8E_SET_CPUUSED",
                )?;
            }
        }
        Ok(())
    }

    /// Change the target bitrate without restarting the encoder (issue #38 rk2b):
    /// libvpx's `vpx_codec_enc_config_set` updates the rate control at runtime, so
    /// the next frame is an ordinary P-frame, not a keyframe. The producer lowers
    /// the bitrate when the viewer's queue grows, and raises it again when the link
    /// recovers.
    pub fn set_bitrate(&mut self, bitrate_kbps: u32) -> Result<()> {
        if bitrate_kbps == 0 || bitrate_kbps == self.bitrate_kbps {
            return Ok(());
        }
        // SAFETY: self.ctx is the live encoder init_codec opened; the config
        // pointer is read from the context and written back to it, and the
        // struct lives for the call.
        let mut cfg = unsafe {
            let mut cfg = vpx::vpx_codec_enc_cfg_t::default();
            check(
                vpx::vpx_codec_enc_config_get(&self.ctx, &mut cfg),
                "vpx_codec_enc_config_get",
            )?;
            cfg
        };
        cfg.rc_target_bitrate = bitrate_kbps;
        // SAFETY: self.ctx is a live encoder and cfg is a config that lives for
        // the call; libvpx updates the rate control inside the context.
        check(
            unsafe { vpx::vpx_codec_enc_config_set(&mut self.ctx, &cfg) },
            "vpx_codec_enc_config_set",
        )?;
        self.bitrate_kbps = bitrate_kbps;
        Ok(())
    }

    /// The target bitrate the codec was opened with, in kbps.
    pub fn bitrate(&self) -> u32 {
        self.bitrate_kbps
    }

    /// Lower the quantizer limits at runtime for still-screen refinement
    /// (issue #38 rk2b): the encoder uses ordinary P-frames with tighter
    /// quantization, not a lossless keyframe. Each call steps the limits down;
    /// the desktop's refinement logic decides when to stop.
    pub fn set_quantizer_limits(&mut self, min_qp: u32, max_qp: u32) -> Result<()> {
        // SAFETY: self.ctx is the live encoder; the config is read from it,
        // modified and written back, and lives for the call.
        let mut cfg = unsafe {
            let mut cfg = vpx::vpx_codec_enc_cfg_t::default();
            check(
                vpx::vpx_codec_enc_config_get(&self.ctx, &mut cfg),
                "vpx_codec_enc_config_get",
            )?;
            cfg
        };
        cfg.rc_min_quantizer = min_qp;
        cfg.rc_max_quantizer = max_qp;
        // SAFETY: self.ctx is a live encoder and cfg lives for the call; libvpx
        // updates the quantizer limits inside the context.
        check(
            unsafe { vpx::vpx_codec_enc_config_set(&mut self.ctx, &cfg) },
            "vpx_codec_enc_config_set",
        )?;
        Ok(())
    }

    /// Whether frames carry full-resolution chroma (issue #38).
    pub fn i444(&self) -> bool {
        self.i444
    }

    /// Mark the encoder as refining a still screen (issue #38 rk2b): the
    /// desktop's refinement logic steps the quantizer limits down with
    /// `set_quantizer_limits`, using ordinary P-frames. No codec reopen, no
    /// keyframe. VP8 has no refinement and ignores this.
    pub fn set_still(&mut self, still: bool) -> Result<()> {
        if still == self.lossless {
            return Ok(());
        }
        if self.codec != VideoCodec::Vp9 {
            return Ok(());
        }
        self.lossless = still;
        Ok(())
    }

    /// Encode one BGRA frame (4 bytes per pixel, byte order B, G, R, A) and
    /// return every packet the encoder emitted.
    pub fn encode(&mut self, pts_ms: i64, bgra: &[u8]) -> Result<Vec<Packet>> {
        Ok(self.encode_timed(pts_ms, bgra)?.0)
    }

    /// Encode one BGRA frame, timing the BGRA→I420 conversion and the codec
    /// pass separately (issue #33): the daemon paces capture on the grab plus
    /// these two, so a slow stage is visible on its own.
    pub fn encode_timed(
        &mut self,
        pts_ms: i64,
        bgra: &[u8],
    ) -> Result<(Vec<Packet>, Duration, Duration)> {
        let need = self.width as usize * self.height as usize * 4;
        if bgra.len() < need {
            return Err(SessionError::Backend(format!(
                "frame is {} bytes, expected at least {need}",
                bgra.len()
            )));
        }
        let convert_started = Instant::now();
        if self.i444 {
            bgra_to_i444(
                bgra,
                self.width as usize,
                self.height as usize,
                &self.layout,
                &mut self.yuv,
            );
        } else {
            bgra_to_i420(
                bgra,
                self.width as usize,
                self.height as usize,
                &self.layout,
                &mut self.yuv,
            );
        }
        let convert = convert_started.elapsed();
        let codec_started = Instant::now();
        unsafe {
            // SAFETY: self.image is a local vpx_image_t owned by this Encoder;
            // the data pointer is the head of self.yuv - a Vec<u8> sized to the
            // probed plane layout, which lives as long as the Encoder - and the
            // dimensions are the non-zero width/height validated in new.
            vpx::vpx_img_wrap(
                &mut self.image,
                if self.i444 {
                    vpx::VPX_IMG_FMT_I444
                } else {
                    vpx::VPX_IMG_FMT_I420
                },
                self.width,
                self.height,
                STRIDE_ALIGN,
                self.yuv.as_ptr() as *mut raw::c_uchar,
            );
        }
        let flags = if std::mem::take(&mut self.force_keyframe) {
            vpx::VPX_EFLAG_FORCE_KF
        } else {
            0
        };
        check(
            unsafe {
                // SAFETY: ctx is a live encoder (initialized in new) and
                // `&self.image` was just wrapped around the self.yuv buffer,
                // which lives for the call; the encoder reads exactly those
                // bytes.
                vpx::vpx_codec_encode(
                    &mut self.ctx,
                    &self.image,
                    pts_ms,
                    1,
                    flags,
                    vpx::VPX_DL_REALTIME,
                )
            },
            "vpx_codec_encode",
        )?;
        let packets = collect_packets(&mut self.ctx)?;
        Ok((packets, convert, codec_started.elapsed()))
    }

    /// Make the next frame a keyframe, so a viewer that joins or lost a frame
    /// resyncs at once instead of waiting for the periodic keyframe.
    pub fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    /// Drain the encoder's pending packets (call after the last frame).
    pub fn flush(&mut self) -> Result<Vec<Packet>> {
        check(
            unsafe {
                // SAFETY: ctx is a live encoder; a null image with pts -1 is
                // libvpx's documented way to drain pending packets without
                // supplying a new frame.
                vpx::vpx_codec_encode(&mut self.ctx, ptr::null(), -1, 1, 0, vpx::VPX_DL_REALTIME)
            },
            "vpx_codec_encode (flush)",
        )?;
        collect_packets(&mut self.ctx)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            // SAFETY: self.ctx belongs to this Encoder; it was initialized by
            // vpx_codec_enc_init_ver in new (or left zero-initialized if that
            // failed, in which case destroy is a no-op returning OK). Drop runs
            // exactly once, so the codec state is released exactly once.
            let result = vpx::vpx_codec_destroy(&mut self.ctx);
            if result != vpx::VPX_CODEC_OK {
                panic!("failed to destroy vpx codec");
            }
        }
    }
}

/// Decodes VP8 or VP9 packets back into frames.
pub struct Decoder {
    ctx: vpx::vpx_codec_ctx_t,
}

impl Decoder {
    pub fn vp8() -> Result<Decoder> {
        Decoder::new(VideoCodec::Vp8)
    }

    pub fn vp9() -> Result<Decoder> {
        Decoder::new(VideoCodec::Vp9)
    }

    fn new(codec: VideoCodec) -> Result<Decoder> {
        // SAFETY: these are libvpx's static `extern` decoder-interface symbols;
        // a shared reference to them is sound and they live for the program's
        // lifetime.
        let iface: *const vpx::vpx_codec_iface_t = unsafe {
            match codec {
                VideoCodec::Vp8 => &vpx::vpx_codec_vp8_dx_algo,
                VideoCodec::Vp9 => &vpx::vpx_codec_vp9_dx_algo,
            }
        };
        let mut ctx = vpx::vpx_codec_ctx_t::default();
        let cfg = vpx::vpx_codec_dec_cfg_t {
            threads: codec_threads(64),
            w: 0,
            h: 0,
        };
        check(
            unsafe {
                // SAFETY: ctx is a local zero-initialized context, iface a valid
                // static interface and `&cfg` a config that lives for the call
                // (w/h 0 means the dimensions come from the stream).
                vpx::vpx_codec_dec_init_ver(&mut ctx, iface, &cfg, 0, vpx::VPX_DECODER_ABI_VERSION)
            },
            "vpx_codec_dec_init_ver",
        )?;
        Ok(Decoder { ctx })
    }

    /// Feed one encoded packet and return every frame it completed.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<DecodedFrame>> {
        check(
            unsafe {
                // SAFETY: ctx is a live decoder (initialized in new); the
                // packet pointer and length describe the caller's slice, which
                // lives for the call, and the null user_priv is unused here.
                vpx::vpx_codec_decode(
                    &mut self.ctx,
                    packet.as_ptr(),
                    packet.len() as raw::c_uint,
                    ptr::null_mut(),
                    0,
                )
            },
            "vpx_codec_decode",
        )?;
        collect_frames(&mut self.ctx)
    }

    /// Drain the decoder's pending frames (call after the last packet).
    pub fn flush(&mut self) -> Result<Vec<DecodedFrame>> {
        check(
            unsafe {
                // SAFETY: ctx is a live decoder; a null packet of length 0 is
                // libvpx's documented way to drain pending frames.
                vpx::vpx_codec_decode(&mut self.ctx, ptr::null(), 0, ptr::null_mut(), 0)
            },
            "vpx_codec_decode (flush)",
        )?;
        collect_frames(&mut self.ctx)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            // SAFETY: self.ctx belongs to this Decoder; it was initialized by
            // vpx_codec_dec_init_ver in new (or left zero-initialized if that
            // failed, in which case destroy is a no-op returning OK). Drop runs
            // exactly once, so the codec state is released exactly once.
            let result = vpx::vpx_codec_destroy(&mut self.ctx);
            if result != vpx::VPX_CODEC_OK {
                panic!("failed to destroy vpx codec");
            }
        }
    }
}

fn collect_packets(ctx: *mut vpx::vpx_codec_ctx_t) -> Result<Vec<Packet>> {
    let mut out = Vec::new();
    let mut iter: *const raw::c_void = ptr::null();
    loop {
        // SAFETY: ctx is a live encoder context (the caller passes its own
        // &mut self.ctx); `&mut iter` points to a local initialized to null,
        // which libvpx advances and returns NULL once exhausted.
        let pkt = unsafe { vpx::vpx_codec_get_cx_data(ctx, &mut iter) };
        if pkt.is_null() {
            return Ok(out);
        }
        unsafe {
            // SAFETY: pkt is non-null (checked above) and points into the
            // codec's output state, valid until the next get_cx_data call; for
            // a CX_FRAME packet, frame_buf/frame_sz describe the packet bytes,
            // which are copied out immediately.
            if (*pkt).kind == vpx::VPX_CODEC_CX_FRAME_PKT {
                out.push(Packet {
                    data: slice::from_raw_parts((*pkt).frame_buf, (*pkt).frame_sz).to_vec(),
                    key: ((*pkt).frame_flags & vpx::VPX_FRAME_IS_KEY) != 0,
                    pts: (*pkt).frame_pts,
                });
            }
            // Other packet kinds (stats) are ignored, as RustDesk does.
        }
    }
}

fn collect_frames(ctx: *mut vpx::vpx_codec_ctx_t) -> Result<Vec<DecodedFrame>> {
    let mut out = Vec::new();
    let mut iter: *const raw::c_void = ptr::null();
    loop {
        // SAFETY: ctx is a live decoder context; `&mut iter` points to a local
        // initialized to null, which libvpx advances and returns NULL once
        // exhausted.
        let img = unsafe { vpx::vpx_codec_get_frame(ctx, &mut iter) };
        if img.is_null() {
            return Ok(out);
        }
        unsafe {
            // SAFETY: img is non-null (checked above) and points into the
            // decoder state; d_w/d_h, the strides and the plane pointers are
            // set by vpx_codec_get_frame for a decoded frame, and each plane
            // covers stride*rows bytes. The frame is only valid until the next
            // call, so the planes are copied into packed I420 right away.
            let width = (*img).d_w as u32;
            let height = (*img).d_h as u32;
            let i444 = (*img).fmt == vpx::VPX_IMG_FMT_I444;
            let cw = if i444 {
                width as usize
            } else {
                (width as usize).div_ceil(2)
            };
            let ch = if i444 {
                height as usize
            } else {
                (height as usize).div_ceil(2)
            };
            // The frame points into decoder state and is only valid until
            // the next call, so copy the planes into packed I420.
            let mut packed = vec![0u8; width as usize * height as usize + 2 * cw * ch];
            let y_stride = (*img).stride[0] as usize;
            let uv_stride = (*img).stride[1] as usize;
            let y = slice::from_raw_parts((*img).planes[0], y_stride * height as usize);
            let u = slice::from_raw_parts((*img).planes[1], uv_stride * ch);
            let v = slice::from_raw_parts((*img).planes[2], uv_stride * ch);
            for row in 0..height as usize {
                let dst = &mut packed[row * width as usize..(row + 1) * width as usize];
                dst.copy_from_slice(&y[row * y_stride..row * y_stride + width as usize]);
            }
            let u_start = width as usize * height as usize;
            for row in 0..ch {
                let dst = &mut packed[u_start + row * cw..u_start + (row + 1) * cw];
                dst.copy_from_slice(&u[row * uv_stride..row * uv_stride + cw]);
            }
            let v_start = u_start + cw * ch;
            for row in 0..ch {
                let dst = &mut packed[v_start + row * cw..v_start + (row + 1) * cw];
                dst.copy_from_slice(&v[row * uv_stride..row * uv_stride + cw]);
            }
            out.push(DecodedFrame {
                width,
                height,
                i444,
                yuv: packed,
            });
        }
    }
}

/// BT.601 limited-range BGRA -> I420, honoring the probed plane strides.
/// Chroma is the 2x2 block average (clamped at the right/bottom edges).
fn bgra_to_i420(bgra: &[u8], width: usize, height: usize, layout: &I420Layout, out: &mut [u8]) {
    let I420Layout {
        y_stride,
        u_offset,
        v_offset,
        uv_stride,
    } = *layout;
    for y in 0..height {
        let row = y * width;
        let out_row = y * y_stride;
        for x in 0..width {
            let i = (row + x) * 4;
            let b = bgra[i] as i32;
            let g = bgra[i + 1] as i32;
            let r = bgra[i + 2] as i32;
            // The luma term is never negative, so >> 8 is floor division.
            out[out_row + x] = (16 + ((66 * r + 129 * g + 25 * b + 128) >> 8)) as u8;
        }
    }
    let cw = width.div_ceil(2);
    let ch = height.div_ceil(2);
    let even = width.is_multiple_of(2) && height.is_multiple_of(2);
    for cy in 0..ch {
        let u_row = u_offset + cy * uv_stride;
        let v_row = v_offset + cy * uv_stride;
        let py = cy * 2;
        for cx in 0..cw {
            let px = cx * 2;
            let (mut r, mut g, mut b, mut n) = (0i32, 0i32, 0i32, 0i32);
            for dy in 0..2 {
                for dx in 0..2 {
                    if even || (px + dx < width && py + dy < height) {
                        let i = ((py + dy) * width + px + dx) * 4;
                        b += bgra[i] as i32;
                        g += bgra[i + 1] as i32;
                        r += bgra[i + 2] as i32;
                        n += 1;
                    }
                }
            }
            // The channel sums are non-negative, so >> 2 is floor division.
            let (r, g, b) = if n == 4 {
                (r >> 2, g >> 2, b >> 2)
            } else {
                (r / n, g / n, b / n)
            };
            // >> 8 is floor division by 256 for signed ints; the chroma terms can be negative.
            out[u_row + cx] = (128 + ((-38 * r - 74 * g + 112 * b + 128) >> 8)) as u8;
            out[v_row + cx] = (128 + ((112 * r - 94 * g - 18 * b + 128) >> 8)) as u8;
        }
    }
}

/// BT.601 limited-range BGRA -> I444: every pixel keeps its own chroma, so
/// coloured text holds its edges (issue #38). Same matrices as [`bgra_to_i420`],
/// no 2x2 averaging.
fn bgra_to_i444(bgra: &[u8], width: usize, height: usize, layout: &I420Layout, out: &mut [u8]) {
    let I420Layout {
        y_stride,
        u_offset,
        v_offset,
        uv_stride,
    } = *layout;
    for y in 0..height {
        let row = y * width;
        let out_row = y * y_stride;
        let u_row = u_offset + y * uv_stride;
        let v_row = v_offset + y * uv_stride;
        for x in 0..width {
            let i = (row + x) * 4;
            let b = bgra[i] as i32;
            let g = bgra[i + 1] as i32;
            let r = bgra[i + 2] as i32;
            out[out_row + x] = (16 + ((66 * r + 129 * g + 25 * b + 128) >> 8)) as u8;
            out[u_row + x] = (128 + ((-38 * r - 74 * g + 112 * b + 128) >> 8)) as u8;
            out[v_row + x] = (128 + ((112 * r - 94 * g - 18 * b + 128) >> 8)) as u8;
        }
    }
}

/// Convert packed I444 into `out` as packed BGRA: per-pixel BT.601 limited
/// range, the inverse of [`bgra_to_i444`].
fn i444_to_bgra(yuv: &[u8], width: usize, height: usize, out: &mut Vec<u8>) {
    let plane = width * height;
    out.resize(width * height * 4, 0);
    for (row, out_row) in out.chunks_exact_mut(width * 4).enumerate() {
        let y_base = row * width;
        for (x, px) in out_row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let c = 298 * (i32::from(yuv[y_base + x]) - 16) + 128;
            let d = i32::from(yuv[plane + y_base + x]) - 128;
            let e = i32::from(yuv[2 * plane + y_base + x]) - 128;
            px[0] = ((c + 516 * d) >> 8).clamp(0, 255) as u8;
            px[1] = ((c - 100 * d - 208 * e) >> 8).clamp(0, 255) as u8;
            px[2] = ((c + 409 * e) >> 8).clamp(0, 255) as u8;
            px[3] = 0xFF;
        }
    }
}

/// The packed I420 of a BGRA frame (strides equal the width), the reference
/// the encoder's own conversion produces: what a PSNR comparison measures
/// against (issue #38's benchmark).
pub fn bgra_to_i420_packed(bgra: &[u8], width: usize, height: usize) -> Vec<u8> {
    let cw = width.div_ceil(2);
    let ch = height.div_ceil(2);
    let mut yuv = vec![0u8; width * height + 2 * cw * ch];
    let layout = I420Layout {
        y_stride: width,
        u_offset: width * height,
        v_offset: width * height + cw * ch,
        uv_stride: cw,
    };
    bgra_to_i420(bgra, width, height, &layout, &mut yuv);
    yuv
}

/// The packed I444 of a BGRA frame (strides equal the width), the reference
/// the full-resolution encoder's own conversion produces: what the PSNR of
/// the I444 path measures against (issue #38's benchmark).
pub fn bgra_to_i444_packed(bgra: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut yuv = vec![0u8; width * height * 3];
    let layout = I420Layout {
        y_stride: width,
        u_offset: width * height,
        v_offset: width * height * 2,
        uv_stride: width,
    };
    bgra_to_i444(bgra, width, height, &layout, &mut yuv);
    yuv
}
/// is resized to the frame size, which only zeroes freshly allocated memory -
/// a reused buffer of the right size is left untouched (issue #36: the viewer
/// converts every changed frame into the buffer a previous lend freed, not a
/// fresh allocation).
pub fn i420_to_bgra_into(yuv: &[u8], width: u32, height: u32, out: &mut Vec<u8>) {
    let len = width as usize * height as usize * 4;
    out.resize(len, 0);
    i420_to_bgra(yuv, width as usize, height as usize, out);
}

/// The inverse of [`bgra_to_i420`], for packed I420 (strides equal the
/// width). Alpha comes out 0xFF. Large frames are split into bands of whole
/// chroma rows converted on scoped threads: on the viewer this runs on every
/// changed frame, between the decoder and the screen.
fn i420_to_bgra(yuv: &[u8], width: usize, height: usize, out: &mut [u8]) {
    let out = &mut out[..width * height * 4];
    let threads = if width * height >= PARALLEL_CONVERT_PIXELS {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(MAX_CONVERT_THREADS)
    } else {
        1
    };
    // Bands start on even rows so each owns whole chroma rows.
    let band_rows = height.div_ceil(threads).next_multiple_of(2).max(2);
    if threads == 1 || band_rows >= height {
        i420_rows_to_bgra(yuv, width, height, 0, out);
        return;
    }
    std::thread::scope(|scope| {
        for (band, band_out) in out.chunks_mut(band_rows * width * 4).enumerate() {
            scope.spawn(move || i420_rows_to_bgra(yuv, width, height, band * band_rows, band_out));
        }
    });
}

/// Frames at least this many pixels convert on several threads.
const PARALLEL_CONVERT_PIXELS: usize = 640 * 480;
/// At most this many conversion threads.
const MAX_CONVERT_THREADS: usize = 4;

/// Convert the rows starting at `first_row` that fit in `out`.
fn i420_rows_to_bgra(yuv: &[u8], width: usize, height: usize, first_row: usize, out: &mut [u8]) {
    let cw = width.div_ceil(2);
    let ch = height.div_ceil(2);
    let u_start = width * height;
    let v_start = u_start + cw * ch;
    // BT.601 limited range in 8-bit fixed point (coefficients x256): the
    // viewer runs this on every frame, so it avoids floats and per-pixel
    // bounds checks by walking whole rows.
    #[inline(always)]
    fn clamp8(v: i32) -> u8 {
        v.clamp(0, 255) as u8
    }
    for (row, out_row) in out.chunks_exact_mut(width * 4).enumerate() {
        let y = first_row + row;
        let y_row = &yuv[y * width..y * width + width];
        let u_row = &yuv[u_start + (y / 2) * cw..u_start + (y / 2) * cw + cw];
        let v_row = &yuv[v_start + (y / 2) * cw..v_start + (y / 2) * cw + cw];
        for (x, (px, &luma)) in out_row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(y_row)
            .enumerate()
        {
            let c = 298 * (i32::from(luma) - 16) + 128;
            let d = i32::from(u_row[x / 2]) - 128;
            let e = i32::from(v_row[x / 2]) - 128;
            px[0] = clamp8((c + 516 * d) >> 8);
            px[1] = clamp8((c - 100 * d - 208 * e) >> 8);
            px[2] = clamp8((c + 409 * e) >> 8);
            px[3] = 0xFF;
        }
    }
}

/// Peak signal-to-noise ratio in dB between two packed BGRA buffers of the
/// same length, over the R, G and B channels (alpha is skipped: captured
/// frames carry alpha 0 on 24-bit servers). Infinite when identical.
pub fn psnr_bgra(reference: &[u8], decoded: &[u8]) -> f64 {
    debug_assert_eq!(reference.len(), decoded.len());
    let mut sum_sq = 0f64;
    let mut samples = 0usize;
    let n = reference.len().min(decoded.len());
    let mut i = 0;
    while i + 3 < n {
        for c in 0..3 {
            let d = reference[i + c] as f64 - decoded[i + c] as f64;
            sum_sq += d * d;
        }
        samples += 3;
        i += 4;
    }
    if samples == 0 {
        return f64::INFINITY;
    }
    let mse = sum_sq / samples as f64;
    if mse == 0.0 {
        return f64::INFINITY;
    }
    10.0 * (255.0f64 * 255.0 / mse).log10()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every frame handed to the encoder comes straight back out as a packet:
    /// a remote desktop must never hold frames back for lookahead.
    fn assert_no_encoder_lag(codec: VideoCodec) {
        let (w, h) = (320u32, 240u32);
        let mut encoder = match codec {
            VideoCodec::Vp8 => Encoder::vp8(w, h, 1000),
            VideoCodec::Vp9 => Encoder::vp9(w, h, 1000),
        }
        .expect("encoder");
        for i in 0..10u8 {
            let frame = vec![i.wrapping_mul(25); (w * h * 4) as usize];
            let packets = encoder.encode(i64::from(i) * 33, &frame).unwrap();
            assert!(
                !packets.is_empty(),
                "{codec:?} frame {i} produced no packet: the encoder is holding frames back"
            );
        }
    }

    #[test]
    fn a_requested_keyframe_is_the_next_frame() {
        for codec in [VideoCodec::Vp8, VideoCodec::Vp9] {
            let (w, h) = (320u32, 240u32);
            let mut encoder = match codec {
                VideoCodec::Vp8 => Encoder::vp8(w, h, 1000),
                VideoCodec::Vp9 => Encoder::vp9(w, h, 1000),
            }
            .expect("encoder");
            let frame = |i: u8| vec![i.wrapping_mul(25); (w * h * 4) as usize];
            assert!(
                encoder.encode(0, &frame(0)).unwrap()[0].key,
                "{codec:?}: first"
            );
            assert!(
                !encoder.encode(33, &frame(1)).unwrap()[0].key,
                "{codec:?}: then a delta"
            );
            encoder.request_keyframe();
            assert!(
                encoder.encode(66, &frame(2)).unwrap()[0].key,
                "{codec:?}: requested"
            );
            assert!(
                !encoder.encode(99, &frame(3)).unwrap()[0].key,
                "{codec:?}: once only"
            );
        }
    }

    #[test]
    fn the_vp9_encoder_emits_every_frame_without_lookahead_lag() {
        assert_no_encoder_lag(VideoCodec::Vp9);
    }

    #[test]
    fn the_vp8_encoder_emits_every_frame_without_lookahead_lag() {
        assert_no_encoder_lag(VideoCodec::Vp8);
    }

    #[test]
    fn colour_conversion_matches_bt601_within_one_level() {
        // Every Y/Cb/Cr combination on a coarse grid, as 2x2 blocks sharing one
        // chroma sample, against the floating-point BT.601 reference.
        let levels: Vec<u8> = (0..=255).step_by(5).collect();
        for &cb in &levels {
            for &cr in &levels {
                let (w, h) = (levels.len() * 2, 2);
                let mut yuv = Vec::new();
                for _ in 0..h {
                    for &l in &levels {
                        yuv.extend_from_slice(&[l, l]);
                    }
                }
                yuv.extend(std::iter::repeat_n(cb, levels.len()));
                yuv.extend(std::iter::repeat_n(cr, levels.len()));
                let mut out = vec![0u8; w * h * 4];
                i420_to_bgra(&yuv, w, h, &mut out);
                for (x, &l) in levels.iter().enumerate() {
                    let (luma, b, r) = (l as f32 - 16.0, cb as f32 - 128.0, cr as f32 - 128.0);
                    let want = [
                        1.164_383 * luma + 2.017_232 * b,
                        1.164_383 * luma - 0.812_968 * r - 0.391_762 * b,
                        1.164_383 * luma + 1.596_027 * r,
                    ]
                    .map(|v| v.clamp(0.0, 255.0));
                    let px = &out[x * 8..x * 8 + 4];
                    for c in 0..3 {
                        assert!(
                            (px[c] as f32 - want[c]).abs() <= 1.0,
                            "Y{l} Cb{cb} Cr{cr} channel {c}: {} vs {}",
                            px[c],
                            want[c]
                        );
                    }
                    assert_eq!(px[3], 0xFF);
                }
            }
        }
    }

    #[test]
    fn the_threaded_colour_conversion_matches_one_pass_over_odd_sizes() {
        // Odd sizes leave a short last band and a half chroma row.
        for (w, h) in [(1281usize, 723usize), (1920, 1080), (641, 481)] {
            assert!(w * h >= PARALLEL_CONVERT_PIXELS);
            let len = w * h + 2 * w.div_ceil(2) * h.div_ceil(2);
            let mut seed = 0x9E37_79B9u32;
            let yuv: Vec<u8> = (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as u8
                })
                .collect();
            let mut threaded = vec![0u8; w * h * 4];
            i420_to_bgra(&yuv, w, h, &mut threaded);
            let mut one_pass = vec![0u8; w * h * 4];
            i420_rows_to_bgra(&yuv, w, h, 0, &mut one_pass);
            assert!(threaded == one_pass, "{w}x{h} differs");
        }
    }

    /// A synthetic screen: gradients plus a white block that moves with
    /// `phase`, so consecutive frames differ like real content.
    fn synthetic_bgra(width: usize, height: usize, phase: usize) -> Vec<u8> {
        let mut v = gradient_bgra(width, height);
        paint_block(&mut v, width, height, phase);
        v
    }

    /// The static gradient part of [`synthetic_bgra`], without the moving block.
    fn gradient_bgra(width: usize, height: usize) -> Vec<u8> {
        let mut v = vec![0u8; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let i = (y * width + x) * 4;
                v[i] = (x * 255 / width.max(1)) as u8;
                v[i + 1] = (y * 255 / height.max(1)) as u8;
                v[i + 2] = ((x + y) * 255 / (width + height).max(1)) as u8;
                v[i + 3] = 0xFF;
            }
        }
        v
    }

    /// Paints the 64x64 white block of [`synthetic_bgra`] at its `phase`
    /// position.
    fn paint_block(v: &mut [u8], width: usize, height: usize, phase: usize) {
        let block = 64;
        let rx = (phase * block / 4) % width.saturating_sub(block);
        let ry = rx.min(height.saturating_sub(block));
        for y in ry..ry + block {
            for x in rx..rx + block {
                let i = (y * width + x) * 4;
                v[i] = 0xFF;
                v[i + 1] = 0xFF;
                v[i + 2] = 0xFF;
            }
        }
    }

    fn round_trip(codec: VideoCodec, bitrate_kbps: u32) -> f64 {
        let (width, height) = (640u32, 480u32);
        let frames: Vec<Vec<u8>> = (0..4)
            .map(|p| synthetic_bgra(width as usize, height as usize, p))
            .collect();
        let mut encoder = match codec {
            VideoCodec::Vp8 => Encoder::vp8(width, height, bitrate_kbps).expect("encoder"),
            VideoCodec::Vp9 => Encoder::vp9(width, height, bitrate_kbps).expect("encoder"),
        };
        let mut packets = Vec::new();
        for (i, frame) in frames.iter().enumerate() {
            packets.extend(encoder.encode(i as i64 * 33, frame).expect("encode"));
        }
        packets.extend(encoder.flush().expect("flush"));
        assert!(!packets.is_empty(), "no packets encoded");

        let mut decoder = match codec {
            VideoCodec::Vp8 => Decoder::vp8().expect("decoder"),
            VideoCodec::Vp9 => Decoder::vp9().expect("decoder"),
        };
        let mut decoded = Vec::new();
        for packet in &packets {
            decoded.extend(decoder.decode(&packet.data).expect("decode"));
        }
        decoded.extend(decoder.flush().expect("flush"));
        assert_eq!(
            decoded.len(),
            frames.len(),
            "decoded {} frames, encoded {} frames",
            decoded.len(),
            frames.len()
        );

        let mut worst = f64::INFINITY;
        for (frame, out) in frames.iter().zip(&decoded) {
            let bgra = out.to_bgra();
            assert_eq!(bgra.len(), frame.len());
            worst = worst.min(psnr_bgra(frame, &bgra));
        }
        worst
    }

    #[test]
    fn vp8_round_trip_keeps_the_pattern_above_30db() {
        let psnr = round_trip(VideoCodec::Vp8, 2000);
        eprintln!("VP8 640x480 round trip: {psnr:.1} dB");
        assert!(psnr > 30.0, "VP8 PSNR {psnr:.1} dB is at or below 30 dB");
    }

    #[test]
    fn vp9_round_trip_keeps_the_pattern_above_30db() {
        let psnr = round_trip(VideoCodec::Vp9, 2000);
        eprintln!("VP9 640x480 round trip: {psnr:.1} dB");
        assert!(psnr > 30.0, "VP9 PSNR {psnr:.1} dB is at or below 30 dB");
    }

    #[test]
    fn the_encoder_refuses_frames_of_the_wrong_size() {
        let mut encoder = Encoder::vp8(64, 48, 500).expect("encoder");
        assert!(matches!(
            encoder.encode(0, &vec![0u8; 64 * 48 * 4 - 4]),
            Err(SessionError::Backend(_))
        ));
    }

    #[test]
    fn encode_1080p_reaches_20_frames_per_second() {
        let (width, height): (u32, u32) = (1920, 1080);
        let frame_count = 45;
        let mut encoder = Encoder::vp9(width, height, 4000).expect("encoder");
        // Build the gradient once; per frame only the moving block is
        // repainted, so the loop measures encoding, not fixture generation.
        let base = gradient_bgra(width as usize, height as usize);
        let mut frame = base.clone();
        let start = std::time::Instant::now();
        let mut packets = 0;
        for i in 0..frame_count {
            frame.copy_from_slice(&base);
            paint_block(&mut frame, width as usize, height as usize, i);
            packets += encoder.encode(i as i64 * 33, &frame).expect("encode").len();
        }
        packets += encoder.flush().expect("flush").len();
        let elapsed = start.elapsed().as_secs_f64();
        assert!(
            packets >= frame_count,
            "only {packets} packets for {frame_count} frames"
        );
        let fps = frame_count as f64 / elapsed;
        // Recorded for the task notes; the gate only needs >= 20 fps.
        eprintln!("1080p VP9 encode: {fps:.1} fps ({elapsed:.2}s for {frame_count} frames)");
        assert!(
            fps >= 20.0,
            "1080p encode ran at {fps:.1} fps, below 20 fps"
        );
    }

    /// A keyframe dropped from the stream does not break it forever: the
    /// periodic keyframe lets a decoder that missed the first one resync. This
    /// is what makes the daemon's bounded video queue safe (task rd22): when the
    /// queue drops the oldest frame under backpressure, the stream recovers at
    /// the next keyframe instead of staying broken.
    #[test]
    fn a_dropped_keyframe_resyncs_at_the_next_keyframe() {
        let (width, height) = (128u32, 128u32);
        // One frame past the interval, so the forced keyframe is in the stream.
        let frames = usize::try_from(KEYFRAME_INTERVAL).expect("fits") + 5;
        let mut encoder = Encoder::vp8(width, height, 2000).expect("encoder");
        let mut packets = Vec::new();
        for i in 0..frames {
            let frame = synthetic_bgra(width as usize, height as usize, i);
            packets.extend(encoder.encode(i as i64 * 33, &frame).expect("encode"));
        }
        packets.extend(encoder.flush().expect("flush"));

        // The stream opens with a keyframe and the interval forces a second.
        assert!(
            packets.first().is_some_and(|p| p.key),
            "the first frame is not a keyframe"
        );
        assert!(
            packets.iter().filter(|p| p.key).count() >= 2,
            "no keyframe within {KEYFRAME_INTERVAL} frames, so a dropped frame could not resync"
        );

        // The queue dropped the first keyframe, so a controller joining at the
        // next packet cannot decode the inter frames that follow; the next
        // keyframe resyncs the decoder and frames come back.
        let mut decoder = Decoder::vp8().expect("decoder");
        let mut decoded = 0usize;
        for packet in packets.iter().skip(1) {
            if let Ok(out) = decoder.decode(&packet.data) {
                decoded += out.len();
            }
        }
        decoded += decoder.flush().expect("flush").len();
        assert!(
            decoded > 0,
            "the decoder never resynced after the dropped keyframe"
        );
    }
}
