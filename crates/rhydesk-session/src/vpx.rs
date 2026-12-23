//! Raw libvpx bindings for the session's VP8/VP9 encoder and decoder.
//!
//! Adapted from RustDesk's `libs/scrap/src/common/vpx.rs` @
//! c8fcee54fa301850cbe22190e0c2dc38ba4f67bf (AGPL-3.0). RustDesk generates
//! these declarations with bindgen at build time; rhYdesk keeps the crate
//! dependency-free, so the declarations are written by hand against the
//! installed libvpx 1.17.0 headers (`/usr/include/vpx`) and every struct
//! layout was checked with `offsetof` against the same version. The raw
//! `extern "C"` style follows RustDesk's `libs/scrap/src/x11/ffi.rs`: no
//! wrapper crate, direct calls into libvpx.
//!
//! Only what production code calls is declared here. Constants were read
//! from the installed headers (and cross-checked by compiling them):
//! `VPX_ENCODER_ABI_VERSION` = 39, `VPX_DECODER_ABI_VERSION` = 12,
//! `VPX_IMG_FMT_I420` = 258, `VP8E_SET_CPUUSED` = 13,
//! `VP9E_SET_ROW_MT` = 55, `VP9E_SET_TILE_COLUMNS` = 33.

#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(dead_code)]

use std::os::raw;

/// `vpx_codec_err_t`: 0 (`VPX_CODEC_OK`) means success.
pub type Err = raw::c_int;

pub const VPX_CODEC_OK: Err = 0;

/// `vpx_rational_t` (vpx_encoder.h): encoder timebase.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct vpx_rational_t {
    pub num: raw::c_int,
    pub den: raw::c_int,
}

/// `vpx_codec_iface_t` (vpx_codec.h): `const struct vpx_codec_iface`, opaque
/// to the application; only its address is ever passed to libvpx.
#[repr(C)]
pub struct vpx_codec_iface_t {
    _opaque: raw::c_uchar,
}

/// `vpx_codec_ctx_t` (vpx_codec.h): codec state. Opaque; zero-initialised and
/// passed by pointer. Layout (libvpx 1.17.0): name@0, iface@8, err@16,
/// err_detail@24, init_flags@32, config@40, priv@48, size 56.
#[repr(C)]
pub struct vpx_codec_ctx_t {
    name: *const raw::c_char,
    iface: *mut vpx_codec_iface_t,
    err: Err,
    _pad_err: raw::c_int,
    err_detail: *const raw::c_char,
    init_flags: raw::c_long,
    config: *mut raw::c_void,
    priv_: *mut raw::c_void,
}

/// `vpx_codec_enc_cfg_t` (vpx_encoder.h), 504 bytes. Only the fields the
/// encoder setup touches are named; the rest keeps the values
/// `vpx_codec_enc_config_default` filled in. Offsets verified with
/// `offsetof` on libvpx 1.17.0.
#[repr(C)]
pub struct vpx_codec_enc_cfg_t {
    pub g_usage: raw::c_uint,
    pub g_threads: raw::c_uint,
    pub g_profile: raw::c_uint,
    pub g_w: raw::c_uint,
    pub g_h: raw::c_uint,
    g_bit_depth: raw::c_uint,
    g_input_bit_depth: raw::c_uint,
    pub g_timebase: vpx_rational_t,
    pub g_error_resilient: raw::c_uint,
    g_pass: raw::c_uint,
    pub g_lag_in_frames: raw::c_uint,
    pub rc_dropframe_thresh: raw::c_uint,
    rc_resize_allowed: raw::c_uint,
    rc_scaled_width: raw::c_uint,
    rc_scaled_height: raw::c_uint,
    rc_resize_up_thresh: raw::c_uint,
    rc_resize_down_thresh: raw::c_uint,
    pub rc_end_usage: raw::c_uint,
    _pad_rc: raw::c_uint,
    rc_twopass_stats_in: [u64; 2],
    rc_firstpass_mb_stats_in: [u64; 2],
    pub rc_target_bitrate: raw::c_uint,
    pub rc_min_quantizer: raw::c_uint,
    pub rc_max_quantizer: raw::c_uint,
    pub rc_undershoot_pct: raw::c_uint,
    _pad_rc2: [u8; 32],
    pub kf_mode: raw::c_uint,
    pub kf_min_dist: raw::c_uint,
    pub kf_max_dist: raw::c_uint,
    _rest: [u8; 332],
}

/// `vpx_image_t` (vpx_image.h), 136 bytes. Filled by `vpx_img_wrap`; the
/// decoder reads `fmt`, `d_w`, `d_h`, `planes` and `stride`.
#[repr(C)]
pub struct vpx_image_t {
    pub fmt: raw::c_int,
    _cs: raw::c_uint,
    _range: raw::c_uint,
    _w: raw::c_uint,
    _h: raw::c_uint,
    _bit_depth: raw::c_uint,
    pub d_w: raw::c_uint,
    pub d_h: raw::c_uint,
    _r_w: raw::c_uint,
    _r_h: raw::c_uint,
    _x_chroma_shift: raw::c_int,
    _y_chroma_shift: raw::c_int,
    pub planes: [*mut raw::c_uchar; 4],
    pub stride: [raw::c_int; 4],
    _bps: raw::c_uint,
    _pad_bps: raw::c_uint,
    _user_priv: *mut raw::c_void,
    _img_data: *mut raw::c_uchar,
    _img_data_owner: raw::c_int,
    _self_allocd: raw::c_int,
    _fb_priv: *mut raw::c_void,
}

/// `vpx_codec_cx_pkt_t` (vpx_encoder.h), 136 bytes: the encoded-packet half
/// of the kind/data union, flattened. `kind` picks the variant; frame fields
/// sit at the union's start. C's `unsigned long duration` is 8 bytes on Linux
/// and 4 on Windows, so the field keeps the platform's `raw::c_ulong` (like
/// C's `unsigned long`) and `_rest` pads the struct back to 136 bytes; a
/// fixed-width `duration` would shift `frame_flags` onto `partition_id` on
/// Windows and mark every packet a keyframe.
#[repr(C)]
pub struct vpx_codec_cx_pkt_t {
    pub kind: raw::c_int,
    _pad_kind: raw::c_int,
    pub frame_buf: *mut raw::c_uchar,
    pub frame_sz: usize,
    pub frame_pts: i64,
    pub frame_duration: raw::c_ulong,
    pub frame_flags: raw::c_uint,
    _partition_id: raw::c_int,
    #[cfg(not(windows))]
    _rest: [u8; 88],
    #[cfg(windows)]
    _rest: [u8; 92],
}

/// `vpx_codec_dec_cfg_t` (vpx_decoder.h), 12 bytes.
#[repr(C)]
pub struct vpx_codec_dec_cfg_t {
    pub threads: raw::c_uint,
    pub w: raw::c_uint,
    pub h: raw::c_uint,
}

// Constants from the installed headers (vpx_codec.h, vpx_encoder.h,
// vpx_decoder.h, vpx_image.h, vp8cx.h), read by compiling them.
pub const VPX_ENCODER_ABI_VERSION: raw::c_int = 39;
pub const VPX_DECODER_ABI_VERSION: raw::c_int = 12;
pub const VPX_IMG_FMT_I420: raw::c_int = 258;
pub const VPX_IMG_FMT_I444: raw::c_int = 262;
pub const VPX_CBR: raw::c_uint = 1;
pub const VPX_KF_AUTO: raw::c_uint = 1;
pub const VPX_KF_DISABLED: raw::c_uint = 0;
pub const VPX_DL_REALTIME: raw::c_long = 1;
/// `VPX_EFLAG_FORCE_KF` (vpx_encoder.h): encode this frame as a keyframe.
pub const VPX_EFLAG_FORCE_KF: raw::c_long = 1;
pub const VPX_FRAME_IS_KEY: raw::c_uint = 0x1;
pub const VPX_ERROR_RESILIENT_DEFAULT: raw::c_uint = 0x1;
pub const VPX_CODEC_CX_FRAME_PKT: raw::c_int = 0;
pub const VP8E_SET_CPUUSED: raw::c_int = 13;
pub const VP9E_SET_ROW_MT: raw::c_int = 55;
pub const VP9E_SET_TILE_COLUMNS: raw::c_int = 33;
pub const VP9E_SET_LOSSLESS: raw::c_int = 32;

// The codec interfaces are data symbols in libvpx (vp8cx.h, vp8dx.h), not
// functions; RustDesk's `vpx_codec_vp8_cx()` helpers return their address.
// vcpkg builds libvpx only as a static library (vpx.lib has no DLL behind it),
// so on Windows the symbols must be linked statically: the default dylib kind
// makes MSVC look for `__imp_vpx_*` import thunks that do not exist (issue #8,
// the first windows.yml run, LNK2019). `-bundle` hands vpx.lib to link.exe at
// the final link rather than copying it into this rlib, which left the symbols
// unresolved; link.exe reads MSVC-built archives natively. The search path for
// vpx.lib comes from this crate's build script (RHYDESK_VPX_DIR), the way the
// Linux job finds the system libvpx on the linker's default path.
#[cfg_attr(windows, link(name = "vpx", kind = "static", modifiers = "-bundle"))]
#[cfg_attr(not(windows), link(name = "vpx"))]
extern "C" {
    pub static vpx_codec_vp8_cx_algo: vpx_codec_iface_t;
    pub static vpx_codec_vp9_cx_algo: vpx_codec_iface_t;
    pub static vpx_codec_vp8_dx_algo: vpx_codec_iface_t;
    pub static vpx_codec_vp9_dx_algo: vpx_codec_iface_t;

    pub fn vpx_codec_enc_config_default(
        iface: *const vpx_codec_iface_t,
        cfg: *mut vpx_codec_enc_cfg_t,
        usage: raw::c_uint,
    ) -> Err;
    pub fn vpx_codec_enc_config_set(
        ctx: *mut vpx_codec_ctx_t,
        cfg: *const vpx_codec_enc_cfg_t,
    ) -> Err;
    pub fn vpx_codec_enc_config_get(
        ctx: *const vpx_codec_ctx_t,
        cfg: *mut vpx_codec_enc_cfg_t,
    ) -> Err;
    pub fn vpx_codec_enc_init_ver(
        ctx: *mut vpx_codec_ctx_t,
        iface: *const vpx_codec_iface_t,
        cfg: *const vpx_codec_enc_cfg_t,
        flags: raw::c_long,
        ver: raw::c_int,
    ) -> Err;
    pub fn vpx_codec_encode(
        ctx: *mut vpx_codec_ctx_t,
        img: *const vpx_image_t,
        pts: i64,
        duration: raw::c_ulong,
        flags: raw::c_long,
        deadline: raw::c_long,
    ) -> Err;
    pub fn vpx_codec_get_cx_data(
        ctx: *mut vpx_codec_ctx_t,
        iter: *mut *const raw::c_void,
    ) -> *const vpx_codec_cx_pkt_t;
    pub fn vpx_codec_dec_init_ver(
        ctx: *mut vpx_codec_ctx_t,
        iface: *const vpx_codec_iface_t,
        cfg: *const vpx_codec_dec_cfg_t,
        flags: raw::c_long,
        ver: raw::c_int,
    ) -> Err;
    pub fn vpx_codec_decode(
        ctx: *mut vpx_codec_ctx_t,
        data: *const raw::c_uchar,
        data_sz: raw::c_uint,
        user_priv: *mut raw::c_void,
        deadline: raw::c_long,
    ) -> Err;
    pub fn vpx_codec_get_frame(
        ctx: *mut vpx_codec_ctx_t,
        iter: *mut *const raw::c_void,
    ) -> *mut vpx_image_t;
    pub fn vpx_codec_destroy(ctx: *mut vpx_codec_ctx_t) -> Err;
    pub fn vpx_codec_control_(ctx: *mut vpx_codec_ctx_t, ctrl_id: raw::c_int, ...) -> Err;
    pub fn vpx_img_wrap(
        img: *mut vpx_image_t,
        fmt: raw::c_int,
        d_w: raw::c_uint,
        d_h: raw::c_uint,
        stride_align: raw::c_uint,
        img_data: *mut raw::c_uchar,
    ) -> *mut vpx_image_t;
}

// Zero-initialised contexts, as RustDesk does: these structs have no field
// that can be UB if zeroed; libvpx fills them on init.
impl Default for vpx_codec_ctx_t {
    fn default() -> Self {
        unsafe {
            // SAFETY: the struct has no field that is UB when zeroed; libvpx
            // fills the context in vpx_codec_enc_init (the RustDesk pattern).
            std::mem::zeroed()
        }
    }
}

impl Default for vpx_codec_enc_cfg_t {
    fn default() -> Self {
        unsafe {
            // SAFETY: the struct has no field that is UB when zeroed; libvpx
            // fills the configuration in vpx_codec_enc_init (the RustDesk
            // pattern).
            std::mem::zeroed()
        }
    }
}

impl Default for vpx_image_t {
    fn default() -> Self {
        unsafe {
            // SAFETY: the struct has no field that is UB when zeroed; libvpx
            // fills the image in vpx_img_alloc/vpx_img_wrap (the RustDesk
            // pattern).
            std::mem::zeroed()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    // C's `duration` is `unsigned long`: 8 bytes on Linux, 4 on Windows. The
    // field type must follow the platform C ABI or, on Windows (LLP64),
    // `frame_flags` overlaps C's `partition_id` - which libvpx sets to -1 for
    // unpartitioned output - and every packet reads back as a keyframe. This
    // pin only compiles while the field is exactly `raw::c_ulong`.
    const _DURATION_IS_C_ULONG: fn(&vpx_codec_cx_pkt_t) -> raw::c_ulong = |p| p.frame_duration;

    /// The packet struct must sit at libvpx's C offsets on this platform:
    /// `buf`@8, `sz`@16, `pts`@24, `duration`@32, then `flags` immediately
    /// after it (40 on Linux LP64, 36 on Windows LLP64), in a 136-byte struct.
    #[test]
    fn the_cx_packet_layout_matches_libvpx_c_on_this_platform() {
        assert_eq!(size_of::<vpx_codec_cx_pkt_t>(), 136);
        assert_eq!(offset_of!(vpx_codec_cx_pkt_t, frame_buf), 8);
        assert_eq!(offset_of!(vpx_codec_cx_pkt_t, frame_sz), 16);
        assert_eq!(offset_of!(vpx_codec_cx_pkt_t, frame_pts), 24);
        assert_eq!(offset_of!(vpx_codec_cx_pkt_t, frame_duration), 32);
        assert_eq!(
            offset_of!(vpx_codec_cx_pkt_t, frame_flags),
            32 + size_of::<raw::c_ulong>()
        );
    }
}
