//! H.264 encoding on NVIDIA GPUs through NVENC, loaded at run time.
//!
//! Nothing here links against NVIDIA libraries: `libcuda.so.1` and
//! `libnvidia-encode.so.1` (both ship with the proprietary driver) are opened
//! with `dlopen` when an encoder is created, so a machine without an NVIDIA GPU
//! or driver simply gets an error from [`NvencEncoder::new`] and the caller
//! falls back to the libvpx software encoder.
//!
//! Settings are the low-latency streaming ones: preset P1 with the
//! ultra-low-latency tuning, 60 frames per second, constant bitrate with a
//! VBV of one 30 fps frame, no B-frames, no lookahead, Constrained Baseline
//! profile with CAVLC (so the viewer's openh264 decoder handles every stream)
//! and SPS/PPS repeated on each IDR.
//!
//! There is no periodic IDR: the GOP is infinite and the encoder
//! cyclically intra-refreshes the screen ([`INTRA_REFRESH_PERIOD`] frames
//! apart, spread over [`INTRA_REFRESH_CNT`] frames), so a confused decoder
//! recovers within one intra-refresh period and no full-screen keyframe
//! burst ever stutters or pops the picture (issue #17). A viewer that
//! joins, a codec switch or a queue overflow still gets a forced IDR
//! through [`NvencEncoder::request_keyframe`].
//!
//! The captured BGRA frame is copied straight into NVENC's ARGB input buffer
//! (NVENC's word-ordered A8R8G8B8 is B, G, R, A in memory on little-endian),
//! so the colour conversion runs on the GPU rather than the CPU.
//!
//! Threading: the encoder may be created on one thread and used on another
//! (the daemon's capture worker is built on the caller's thread and moved into
//! its capture thread). The CUDA context is therefore created and immediately
//! popped, and every NVENC call pushes it current and pops it again, as
//! FFmpeg's nvenc wrapper does.

use crate::encode::Packet;
use crate::nvenc_sys as nv;
use crate::{Result, SessionError};
use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::ptr;

/// The API version this crate's bindings were generated from (SDK 12.1).
const API_VERSION: u32 = nv::NVENCAPI_MAJOR_VERSION | (nv::NVENCAPI_MINOR_VERSION << 24);

/// `NVENCAPI_STRUCT_VERSION(ver)` from `nvEncodeAPI.h`.
const fn struct_version(ver: u32) -> u32 {
    API_VERSION | (ver << 16) | (0x7 << 28)
}

const OPEN_SESSION_EX_PARAMS_VER: u32 = struct_version(1);
const FUNCTION_LIST_VER: u32 = struct_version(2);
const CONFIG_VER: u32 = struct_version(8) | (1 << 31);
const PRESET_CONFIG_VER: u32 = struct_version(4) | (1 << 31);
const INITIALIZE_PARAMS_VER: u32 = struct_version(6) | (1 << 31);
const RECONFIGURE_PARAMS_VER: u32 = struct_version(1) | (1 << 31);
const CREATE_INPUT_BUFFER_VER: u32 = struct_version(1);
const CREATE_BITSTREAM_BUFFER_VER: u32 = struct_version(1);
const LOCK_INPUT_BUFFER_VER: u32 = struct_version(1);
const REGISTER_RESOURCE_VER: u32 = struct_version(1);
const MAP_INPUT_RESOURCE_VER: u32 = struct_version(1);
const PIC_PARAMS_VER: u32 = struct_version(6) | (1 << 31);
const LOCK_BITSTREAM_VER: u32 = struct_version(1) | (1 << 31);
const RC_PARAMS_VER: u32 = struct_version(1);

/// Lowest quantiser the rate control may pick. After a static stretch CBR
/// drives QP towards 0, and a full-contrast change then produces CAVLC
/// coefficients whose level_prefix exceeds 15: legal only in High profiles.
/// openh264 rejects those slices (and every P-frame until the next IDR),
/// which showed up as ~1 s of frozen screen. QP 16 is near-lossless for
/// desktop content and keeps levels well inside the Baseline range.
const MIN_QP: u32 = 16;

/// GUIDs from `nvEncodeAPI.h` (bindgen does not emit `static const` data).
const CODEC_H264_GUID: nv::GUID = nv::GUID {
    Data1: 0x6bc8_2762,
    Data2: 0x4e63,
    Data3: 0x4ca4,
    Data4: [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf],
};
const PRESET_P1_GUID: nv::GUID = nv::GUID {
    Data1: 0xfc0a_8d3e,
    Data2: 0x45f8,
    Data3: 0x4cf8,
    Data4: [0x80, 0xc7, 0x29, 0x88, 0x71, 0x59, 0x0e, 0xbf],
};
const H264_PROFILE_BASELINE_GUID: nv::GUID = nv::GUID {
    Data1: 0x0727_bcaa,
    Data2: 0x78c4,
    Data3: 0x4c83,
    Data4: [0x8c, 0x2f, 0xef, 0x3d, 0xff, 0x26, 0x7c, 0x6a],
};

/// The frame rate NVENC's rate control plans for: the daemon captures H.264
/// sessions every 16 ms, so the wait for the next capture halves.
const FRAME_RATE: u32 = 60;

/// `NVENC_INFINITE_GOPLENGTH` from `nvEncodeAPI.h`: the encoder never
/// inserts an IDR on its own (issue #17: the periodic IDR was the ~2 s
/// stutter and whole-screen quality pop in the viewer).
const INFINITE_GOPLENGTH: u32 = 0xFFFF_FFFF;

/// Frames between successive intra-refresh passes: one second at
/// [`FRAME_RATE`]. A confused decoder recovers within one period.
const INTRA_REFRESH_PERIOD: u32 = FRAME_RATE;

/// Frames over which each intra-refresh pass spreads the whole screen: a
/// slice of [`INTRA_REFRESH_PERIOD`] (nvEncodeAPI.h requires
/// `intraRefreshCnt < intraRefreshPeriod`), so no single frame pays for a
/// full re-encode.
const INTRA_REFRESH_CNT: u32 = 20;

// ---- dlopen ---------------------------------------------------------------

const RTLD_NOW: c_int = 2;
const RTLD_LOCAL: c_int = 0;

#[link(name = "dl")]
extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn dlerror() -> *mut c_char;
}

/// A `dlopen`ed library, closed on drop.
struct Library(*mut c_void);

impl Library {
    fn open(name: &CStr) -> Result<Library> {
        // SAFETY: name is a NUL-terminated string; dlopen copies what it needs.
        let handle = unsafe { dlopen(name.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
        if handle.is_null() {
            return Err(SessionError::Backend(format!(
                "NVENC unavailable: cannot load {}: {}",
                name.to_string_lossy(),
                last_dl_error()
            )));
        }
        Ok(Library(handle))
    }

    /// Look up `name` and reinterpret it as the function pointer type `F`.
    ///
    /// # Safety
    /// `F` must be an `extern "C" fn` type whose signature matches the symbol.
    unsafe fn symbol<F: Copy>(&self, name: &CStr) -> Result<F> {
        debug_assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*mut c_void>());
        // SAFETY: self.0 is a live handle from dlopen; name is NUL-terminated.
        let sym = unsafe { dlsym(self.0, name.as_ptr()) };
        if sym.is_null() {
            return Err(SessionError::Backend(format!(
                "NVENC unavailable: missing symbol {}",
                name.to_string_lossy()
            )));
        }
        // SAFETY: the caller guarantees F is a function pointer type matching
        // the symbol; a function pointer and a data pointer have the same size
        // and representation on every platform this builds for.
        Ok(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&sym) })
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: self.0 came from dlopen and is closed exactly once, after
        // every function pointer looked up from it has been dropped (the
        // NvencEncoder fields that hold them are torn down first in its Drop).
        unsafe { dlclose(self.0) };
    }
}

fn last_dl_error() -> String {
    // SAFETY: dlerror returns NULL or a NUL-terminated message owned by libdl.
    let message = unsafe { dlerror() };
    if message.is_null() {
        "unknown error".into()
    } else {
        // SAFETY: non-null, NUL-terminated (checked above).
        unsafe { CStr::from_ptr(message) }
            .to_string_lossy()
            .into_owned()
    }
}

// ---- CUDA driver API (the five calls NVENC needs) -------------------------

type CuResult = c_int;
type CuDevice = c_int;
type CuContext = *mut c_void;
/// A CUDA device pointer (cuda.h `CUdeviceptr`), and a stream (`CUstream`);
/// the null stream is the context's default, which orders the upload ahead of
/// the encode that reads it (task tr2).
type CuDeviceptr = u64;
type CuStream = *mut c_void;

struct Cuda {
    _lib: Library,
    ctx_push: unsafe extern "C" fn(CuContext) -> CuResult,
    ctx_pop: unsafe extern "C" fn(*mut CuContext) -> CuResult,
    ctx_destroy: unsafe extern "C" fn(CuContext) -> CuResult,
    mem_alloc: unsafe extern "C" fn(*mut CuDeviceptr, usize) -> CuResult,
    mem_free: unsafe extern "C" fn(CuDeviceptr) -> CuResult,
    memcpy_htod_async:
        unsafe extern "C" fn(CuDeviceptr, *const c_void, usize, CuStream) -> CuResult,
}

impl Cuda {
    /// Load the driver, create a context on device 0 and leave it un-current.
    fn create_context() -> Result<(Cuda, CuContext)> {
        let lib = Library::open(c"libcuda.so.1")?;
        let (
            init,
            device_get,
            ctx_create,
            ctx_push,
            ctx_pop,
            ctx_destroy,
            mem_alloc,
            mem_free,
            memcpy_htod_async,
        ) =
            // SAFETY: each type below is the CUDA driver API signature of the
            // named symbol (cuda.h: CUresult is int, CUdevice is int, CUcontext
            // is a pointer).
            unsafe {
            (
                    lib.symbol::<unsafe extern "C" fn(c_uint) -> CuResult>(c"cuInit")?,
                    lib.symbol::<unsafe extern "C" fn(*mut CuDevice, c_int) -> CuResult>(
                        c"cuDeviceGet",
                    )?,
                    lib.symbol::<unsafe extern "C" fn(*mut CuContext, c_uint, CuDevice) -> CuResult>(
                        c"cuCtxCreate_v2",
                    )?,
                    lib.symbol::<unsafe extern "C" fn(CuContext) -> CuResult>(c"cuCtxPushCurrent_v2")?,
                    lib.symbol::<unsafe extern "C" fn(*mut CuContext) -> CuResult>(
                        c"cuCtxPopCurrent_v2",
                    )?,
                    lib.symbol::<unsafe extern "C" fn(CuContext) -> CuResult>(c"cuCtxDestroy_v2")?,
                    lib.symbol::<unsafe extern "C" fn(*mut CuDeviceptr, usize) -> CuResult>(
                        c"cuMemAlloc_v2",
                    )?,
                    lib.symbol::<unsafe extern "C" fn(CuDeviceptr) -> CuResult>(c"cuMemFree_v2")?,
                    lib.symbol::<
                        unsafe extern "C" fn(CuDeviceptr, *const c_void, usize, CuStream) -> CuResult,
                    >(c"cuMemcpyHtoDAsync_v2")?,
                )
        };
        let cuda = Cuda {
            _lib: lib,
            ctx_push,
            ctx_pop,
            ctx_destroy,
            mem_alloc,
            mem_free,
            memcpy_htod_async,
        };
        let mut device: CuDevice = 0;
        let mut ctx: CuContext = ptr::null_mut();
        // SAFETY: plain driver API calls with valid out-pointers to locals.
        unsafe {
            cu_check(init(0), "cuInit")?;
            cu_check(device_get(&mut device, 0), "cuDeviceGet")?;
            cu_check(ctx_create(&mut ctx, 0, device), "cuCtxCreate")?;
            // cuCtxCreate makes the context current on this thread; pop it so
            // whichever thread encodes can push it (see the module docs).
            let mut popped: CuContext = ptr::null_mut();
            if let Err(error) = cu_check((cuda.ctx_pop)(&mut popped), "cuCtxPopCurrent") {
                (cuda.ctx_destroy)(ctx);
                return Err(error);
            }
        }
        Ok((cuda, ctx))
    }
}

fn cu_check(result: CuResult, what: &str) -> Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(SessionError::Backend(format!(
            "NVENC unavailable: {what} failed with CUDA error {result}"
        )))
    }
}

fn nv_check(status: nv::NVENCSTATUS, what: &str) -> Result<()> {
    if status == nv::_NVENCSTATUS_NV_ENC_SUCCESS {
        Ok(())
    } else {
        Err(SessionError::Backend(format!(
            "{what} failed: NVENC status {status}"
        )))
    }
}

/// Call an optional NVENC function-table entry, failing if the driver left it
/// unset.
macro_rules! nvcall {
    ($self:ident . $name:ident ( $($arg:expr),* $(,)? )) => {{
        match $self.api.$name {
            // SAFETY (for callers): see each call site.
            Some(f) => nv_check(f($($arg),*), stringify!($name)),
            None => Err(SessionError::Backend(concat!(stringify!($name), " missing").into())),
        }
    }};
}

/// An NVENC H.264 encoder for one fixed frame size.
pub struct NvencEncoder {
    api: nv::NV_ENCODE_API_FUNCTION_LIST,
    encoder: *mut c_void,
    /// What the open session was initialised with, for `set_bitrate`.
    opened: Option<Box<(nv::NV_ENC_INITIALIZE_PARAMS, nv::NV_ENC_CONFIG)>>,
    input: nv::NV_ENC_INPUT_PTR,
    output: nv::NV_ENC_OUTPUT_PTR,
    width: u32,
    height: u32,
    frame_idx: u32,
    force_keyframe: bool,
    cu_ctx: CuContext,
    cuda: Cuda,
    _nvenc_lib: Library,
    /// A CUDA device buffer holding the frame to encode (task tr2): the BGRA
    /// pixels are uploaded with one async host-to-device DMA on the copy
    /// engine, and NVENC reads them from video memory, so the per-row CPU copy
    /// of a 1440p frame (about 14 MiB) leaves the capture thread. `None` when
    /// the device buffer could not be allocated or registered, and the encoder
    /// falls back to copying rows into NVENC's locked host input buffer.
    cu_input: Option<CuDeviceptr>,
    /// The device buffer's row pitch in bytes: packed BGRA, `width * 4`.
    cu_pitch: u32,
    /// The device buffer registered as this session's NVENC input resource;
    /// re-registered whenever the session reopens (a resource belongs to one
    /// encoder). `None` when the CUDA path is not in use.
    reg_res: Option<nv::NV_ENC_REGISTERED_PTR>,
}

/// Pushes the CUDA context current for the scope's NVENC calls.
struct CtxGuard<'a> {
    cuda: &'a Cuda,
}

impl<'a> CtxGuard<'a> {
    fn push(cuda: &'a Cuda, ctx: CuContext) -> Result<CtxGuard<'a>> {
        // SAFETY: ctx is the live context created in Cuda::create_context.
        cu_check(unsafe { (cuda.ctx_push)(ctx) }, "cuCtxPushCurrent")?;
        Ok(CtxGuard { cuda })
    }
}

impl Drop for CtxGuard<'_> {
    fn drop(&mut self) {
        let mut popped: CuContext = ptr::null_mut();
        // SAFETY: balances the push in CtxGuard::push on this same thread.
        unsafe { (self.cuda.ctx_pop)(&mut popped) };
    }
}

impl NvencEncoder {
    /// Open NVENC on GPU 0 for `width` x `height` BGRA frames at
    /// `bitrate_kbps`. Fails cleanly (no panic, nothing leaked) when there is
    /// no NVIDIA driver or GPU, so the caller can fall back to software.
    pub fn new(width: u32, height: u32, bitrate_kbps: u32) -> Result<NvencEncoder> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(SessionError::Backend(format!(
                "NVENC needs even, non-zero dimensions, not {width}x{height}"
            )));
        }
        let nvenc_lib = Library::open(c"libnvidia-encode.so.1")?;
        // SAFETY: the signatures are nvEncodeAPI.h's
        // NvEncodeAPIGetMaxSupportedVersion and NvEncodeAPICreateInstance.
        let (max_version, create_instance) = unsafe {
            (
                nvenc_lib.symbol::<unsafe extern "C" fn(*mut u32) -> nv::NVENCSTATUS>(
                    c"NvEncodeAPIGetMaxSupportedVersion",
                )?,
                nvenc_lib.symbol::<unsafe extern "C" fn(
                    *mut nv::NV_ENCODE_API_FUNCTION_LIST,
                ) -> nv::NVENCSTATUS>(c"NvEncodeAPICreateInstance")?,
            )
        };
        let mut driver_version = 0u32;
        nv_check(
            // SAFETY: valid out-pointer to a local.
            unsafe { max_version(&mut driver_version) },
            "NvEncodeAPIGetMaxSupportedVersion",
        )?;
        let ours = (nv::NVENCAPI_MAJOR_VERSION << 4) | nv::NVENCAPI_MINOR_VERSION;
        if driver_version < ours {
            return Err(SessionError::Backend(format!(
                "NVENC unavailable: the driver supports API {}.{}, this build needs {}.{}",
                driver_version >> 4,
                driver_version & 0xf,
                nv::NVENCAPI_MAJOR_VERSION,
                nv::NVENCAPI_MINOR_VERSION
            )));
        }
        // SAFETY: every field of the function list is an Option<fn> or an
        // integer/pointer, all of which are valid when zeroed.
        let mut api: nv::NV_ENCODE_API_FUNCTION_LIST = unsafe { std::mem::zeroed() };
        api.version = FUNCTION_LIST_VER;
        nv_check(
            // SAFETY: api is a correctly sized, versioned function list.
            unsafe { create_instance(&mut api) },
            "NvEncodeAPICreateInstance",
        )?;

        let (cuda, cu_ctx) = Cuda::create_context()?;
        let mut this = NvencEncoder {
            api,
            encoder: ptr::null_mut(),
            opened: None,
            input: ptr::null_mut(),
            output: ptr::null_mut(),
            width,
            height,
            frame_idx: 0,
            force_keyframe: false,
            cu_ctx,
            cuda,
            _nvenc_lib: nvenc_lib,
            cu_input: None,
            cu_pitch: width * 4,
            reg_res: None,
        };
        // From here on Drop tears down whatever was created.
        this.allocate_cuda_input();
        this.open_session(bitrate_kbps)?;
        Ok(this)
    }

    /// Allocate the CUDA device buffer the encoder uploads frames into (task
    /// tr2). Best effort: on any CUDA error `cu_input` stays `None` and the
    /// encoder uses the locked host input buffer's row copy instead, so a
    /// machine without usable CUDA still encodes.
    fn allocate_cuda_input(&mut self) {
        // Task tr2's bench A/B: with RHYDESK_NVENC_HOST=1 the CUDA upload is
        // skipped and the encoder uses the old locked-host-buffer row copy.
        if std::env::var_os("RHYDESK_NVENC_HOST").is_some() {
            return;
        }
        let Ok(_ctx) = CtxGuard::push(&self.cuda, self.cu_ctx) else {
            return;
        };
        let bytes = self.width as usize * self.height as usize * 4;
        let mut ptr: CuDeviceptr = 0;
        // SAFETY: ptr is a valid out-pointer to a local; the context is current.
        let rc = unsafe { (self.cuda.mem_alloc)(&mut ptr, bytes) };
        if rc == 0 {
            self.cu_input = Some(ptr);
        } else if std::env::var_os("RHYDESK_NVENC_DEBUG").is_some() {
            eprintln!("nvenc: cuMemAlloc failed rc={rc}");
        }
    }

    fn open_session(&mut self, bitrate_kbps: u32) -> Result<()> {
        let _ctx = CtxGuard::push(&self.cuda, self.cu_ctx)?;

        // SAFETY (all zeroed() below): NVENC parameter structs are plain C
        // data - integers, enums, pointers and reserved arrays - for which
        // all-zero is the documented "unset" value.
        let mut open: nv::NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS = unsafe { std::mem::zeroed() };
        open.version = OPEN_SESSION_EX_PARAMS_VER;
        open.deviceType = nv::_NV_ENC_DEVICE_TYPE_NV_ENC_DEVICE_TYPE_CUDA;
        open.device = self.cu_ctx;
        open.apiVersion = API_VERSION;
        let mut encoder: *mut c_void = ptr::null_mut();
        // SAFETY: open is a versioned param struct and encoder a valid
        // out-pointer; the CUDA context is current (guard above).
        unsafe { nvcall!(self.nvEncOpenEncodeSessionEx(&mut open, &mut encoder)) }?;
        self.encoder = encoder;

        // SAFETY (zeroed): plain C parameter struct, see open_session.
        let mut preset: nv::NV_ENC_PRESET_CONFIG = unsafe { std::mem::zeroed() };
        preset.version = PRESET_CONFIG_VER;
        preset.presetCfg.version = CONFIG_VER;
        // SAFETY: live encoder session; preset is a versioned out-struct.
        unsafe {
            nvcall!(self.nvEncGetEncodePresetConfigEx(
                self.encoder,
                CODEC_H264_GUID,
                PRESET_P1_GUID,
                nv::NV_ENC_TUNING_INFO_NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY,
                &mut preset,
            ))
        }?;

        let mut config = preset.presetCfg;
        config.version = CONFIG_VER;
        config.profileGUID = H264_PROFILE_BASELINE_GUID;
        // Intra refresh (below) requires an infinite GOP: the encoder never
        // inserts a periodic IDR, it cyclically refreshes the screen.
        config.gopLength = INFINITE_GOPLENGTH;
        config.frameIntervalP = 1; // I and P only: no B-frames
        let bits_per_second = bitrate_kbps.saturating_mul(1000);
        config.rcParams.version = RC_PARAMS_VER;
        config.rcParams.rateControlMode = nv::_NV_ENC_PARAMS_RC_MODE_NV_ENC_PARAMS_RC_CBR;
        config.rcParams.multiPass = nv::_NV_ENC_MULTI_PASS_NV_ENC_MULTI_PASS_DISABLED;
        config.rcParams.averageBitRate = bits_per_second;
        config.rcParams.maxBitRate = bits_per_second;
        // A VBV of one 30 fps frame (two at 60): a frame never waits behind
        // more than one earlier frame's bits, yet a change still gets the
        // budget it had at 30 fps.
        config.rcParams.vbvBufferSize = bits_per_second / 30;
        config.rcParams.vbvInitialDelay = bits_per_second / 30;
        config.rcParams.lookaheadDepth = 0;
        config.rcParams.set_enableMinQP(1);
        config.rcParams.minQP = nv::NV_ENC_QP {
            qpInterP: MIN_QP,
            qpInterB: MIN_QP,
            qpIntra: MIN_QP,
        };
        // SAFETY: h264Config is the active member of the codec-config union
        // for an H.264 session (the preset filled it for CODEC_H264_GUID).
        let h264 = unsafe { &mut config.encodeCodecConfig.h264Config };
        // No periodic IDR (issue #17): the encoder cyclically intra-refreshes
        // the screen - a pass every INTRA_REFRESH_PERIOD frames, spread over
        // INTRA_REFRESH_CNT frames - so a confused decoder recovers within one
        // period and no full-screen keyframe ever bursts through the relay.
        h264.idrPeriod = INFINITE_GOPLENGTH;
        h264.set_enableIntraRefresh(1);
        h264.intraRefreshPeriod = INTRA_REFRESH_PERIOD;
        h264.intraRefreshCnt = INTRA_REFRESH_CNT;
        h264.set_repeatSPSPPS(1);
        h264.maxNumRefFrames = 1;
        h264.entropyCodingMode =
            nv::_NV_ENC_H264_ENTROPY_CODING_MODE_NV_ENC_H264_ENTROPY_CODING_MODE_CAVLC;

        // SAFETY (zeroed): plain C parameter struct, see open_session.
        let mut init: nv::NV_ENC_INITIALIZE_PARAMS = unsafe { std::mem::zeroed() };
        init.version = INITIALIZE_PARAMS_VER;
        init.encodeGUID = CODEC_H264_GUID;
        init.presetGUID = PRESET_P1_GUID;
        init.tuningInfo = nv::NV_ENC_TUNING_INFO_NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;
        init.encodeWidth = self.width;
        init.encodeHeight = self.height;
        init.darWidth = self.width;
        init.darHeight = self.height;
        init.maxEncodeWidth = self.width;
        init.maxEncodeHeight = self.height;
        init.frameRateNum = FRAME_RATE;
        init.frameRateDen = 1;
        init.enablePTD = 1;
        init.enableEncodeAsync = 0;
        init.encodeConfig = &mut config;
        // SAFETY: init points at config, which outlives the call.
        unsafe { nvcall!(self.nvEncInitializeEncoder(self.encoder, &mut init)) }?;
        // Kept for set_bitrate; the pointer is set again for each call.
        init.encodeConfig = ptr::null_mut();
        self.opened = Some(Box::new((init, config)));

        // SAFETY (zeroed): plain C parameter struct, see open_session.
        let mut input: nv::NV_ENC_CREATE_INPUT_BUFFER = unsafe { std::mem::zeroed() };
        input.version = CREATE_INPUT_BUFFER_VER;
        input.width = self.width;
        input.height = self.height;
        input.memoryHeap = nv::_NV_ENC_MEMORY_HEAP_NV_ENC_MEMORY_HEAP_AUTOSELECT;
        input.bufferFmt = nv::_NV_ENC_BUFFER_FORMAT_NV_ENC_BUFFER_FORMAT_ARGB;
        // SAFETY: live, initialized encoder; input is a versioned in/out struct.
        unsafe { nvcall!(self.nvEncCreateInputBuffer(self.encoder, &mut input)) }?;
        self.input = input.inputBuffer;

        // SAFETY (zeroed): plain C parameter struct, see open_session.
        let mut output: nv::NV_ENC_CREATE_BITSTREAM_BUFFER = unsafe { std::mem::zeroed() };
        output.version = CREATE_BITSTREAM_BUFFER_VER;
        // SAFETY: as above.
        unsafe { nvcall!(self.nvEncCreateBitstreamBuffer(self.encoder, &mut output)) }?;
        self.output = output.bitstreamBuffer;
        // The device buffer is registered against this fresh session (task
        // tr2); a failure here leaves the host input buffer in use. A resource
        // belongs to one encoder, so this runs on every open. Inlined because
        // the context guard above borrows `self.cuda` while the rest of `self`
        // is freely mutable.
        self.reg_res = None;
        if let Some(dev) = self.cu_input {
            // SAFETY (zeroed): plain C parameter struct, all-zero is "unset".
            let mut reg: nv::NV_ENC_REGISTER_RESOURCE = unsafe { std::mem::zeroed() };
            reg.version = REGISTER_RESOURCE_VER;
            reg.resourceType =
                nv::_NV_ENC_INPUT_RESOURCE_TYPE_NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR;
            reg.width = self.width;
            reg.height = self.height;
            reg.pitch = self.cu_pitch;
            reg.resourceToRegister = dev as *mut c_void;
            reg.bufferFormat = nv::_NV_ENC_BUFFER_FORMAT_NV_ENC_BUFFER_FORMAT_ARGB;
            reg.bufferUsage = nv::_NV_ENC_BUFFER_USAGE_NV_ENC_INPUT_IMAGE;
            // SAFETY: the encoder is live and initialized, the context is
            // current (the guard above), and reg is a versioned param struct.
            match unsafe { nvcall!(self.nvEncRegisterResource(self.encoder, &mut reg)) } {
                Ok(()) => self.reg_res = Some(reg.registeredResource),
                Err(_) => self.reg_res = None,
            }
        }
        Ok(())
    }

    /// Change the target bitrate while the encoder keeps running (issue #38):
    /// no IDR and no lost reference, so the picture keeps the sharpness it
    /// has. Only when the driver refuses is the session opened again.
    pub fn set_bitrate(&mut self, bitrate_kbps: u32) -> Result<()> {
        if bitrate_kbps == 0 {
            return Ok(());
        }
        if self.reconfigure(bitrate_kbps).is_ok() {
            return Ok(());
        }
        self.reopen(bitrate_kbps)
    }

    fn reconfigure(&mut self, bitrate_kbps: u32) -> Result<()> {
        let Some(mut opened) = self.opened.take() else {
            return Err(SessionError::Backend("no NVENC session is open".into()));
        };
        let (init, config) = &mut *opened;
        let bits_per_second = bitrate_kbps.saturating_mul(1000);
        config.rcParams.averageBitRate = bits_per_second;
        config.rcParams.maxBitRate = bits_per_second;
        config.rcParams.vbvBufferSize = bits_per_second / 30;
        config.rcParams.vbvInitialDelay = bits_per_second / 30;
        // SAFETY: a plain C parameter struct, for which all-zero is "unset":
        // resetEncoder and forceIDR stay 0.
        let mut params: nv::NV_ENC_RECONFIGURE_PARAMS = unsafe { std::mem::zeroed() };
        params.version = RECONFIGURE_PARAMS_VER;
        params.reInitEncodeParams = *init;
        params.reInitEncodeParams.encodeConfig = config;
        let _ctx = CtxGuard::push(&self.cuda, self.cu_ctx)?;
        // SAFETY: self.encoder is the live session `opened` belongs to; params
        // and the config it points at outlive the call.
        unsafe { nvcall!(self.nvEncReconfigureEncoder(self.encoder, &mut params)) }?;
        self.opened = Some(opened);
        Ok(())
    }

    /// Open the session again at a new bitrate; the next frame is an IDR.
    fn reopen(&mut self, bitrate_kbps: u32) -> Result<()> {
        if bitrate_kbps == 0 {
            return Ok(());
        }
        let _ctx = CtxGuard::push(&self.cuda, self.cu_ctx)?;
        // SAFETY: each handle belongs to this session and is destroyed once;
        // null handles (a session that never opened) are skipped.
        unsafe {
            if !self.encoder.is_null() {
                if !self.input.is_null() {
                    if let Some(f) = self.api.nvEncDestroyInputBuffer {
                        f(self.encoder, self.input);
                    }
                }
                if !self.output.is_null() {
                    if let Some(f) = self.api.nvEncDestroyBitstreamBuffer {
                        f(self.encoder, self.output);
                    }
                }
                if let Some(f) = self.api.nvEncDestroyEncoder {
                    f(self.encoder);
                }
            }
        }
        self.encoder = ptr::null_mut();
        self.input = ptr::null_mut();
        self.output = ptr::null_mut();
        drop(_ctx);
        self.open_session(bitrate_kbps)
    }

    /// Make the next frame an IDR (for a viewer that joins or lost a frame).
    pub fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    /// Encode one packed BGRA frame (`width * height * 4` bytes), timing the
    /// upload into the encoder and the codec pass separately (task tr2). With
    /// no B-frames and no lookahead every call returns exactly one packet.
    ///
    /// With the CUDA input resource registered (the usual case on an NVIDIA
    /// host), the frame is uploaded by one async host-to-device DMA on the copy
    /// engine and NVENC reads it from video memory, so the capture thread pays
    /// only for issuing the copy, not for moving a 1440p frame (about 14 MiB)
    /// row by row. Without it - no usable CUDA, or the driver refused the
    /// resource - the rows are copied into NVENC's locked host input buffer as
    /// before, so the encoder still works on any machine NVENC runs on.
    pub fn encode_timed(
        &mut self,
        pts_ms: i64,
        bgra: &[u8],
    ) -> Result<(Vec<Packet>, std::time::Duration, std::time::Duration)> {
        let row = self.width as usize * 4;
        if bgra.len() != row * self.height as usize {
            return Err(SessionError::Backend(format!(
                "frame is {} bytes, expected {}",
                bgra.len(),
                row * self.height as usize
            )));
        }
        let _ctx = CtxGuard::push(&self.cuda, self.cu_ctx)?;

        let copy_started = std::time::Instant::now();
        let input_buffer: nv::NV_ENC_INPUT_PTR;
        let input_pitch: u32;
        let buffer_fmt: nv::NV_ENC_BUFFER_FORMAT;
        let mapped: Option<nv::NV_ENC_INPUT_PTR>;
        if let Some(reg) = self.reg_res {
            let dev = self
                .cu_input
                .expect("a registered resource implies the device buffer exists");
            // SAFETY: dev is the live device buffer allocated in
            // allocate_cuda_input; bgra is the caller's frame of exactly
            // row * height bytes (checked above); the null stream orders the
            // copy ahead of the encode submitted below on this context.
            unsafe {
                (self.cuda.memcpy_htod_async)(
                    dev,
                    bgra.as_ptr().cast(),
                    bgra.len(),
                    ptr::null_mut(),
                )
            };
            // SAFETY (zeroed): plain C parameter struct, all-zero is "unset".
            let mut map: nv::NV_ENC_MAP_INPUT_RESOURCE = unsafe { std::mem::zeroed() };
            map.version = MAP_INPUT_RESOURCE_VER;
            map.registeredResource = reg;
            // SAFETY: the encoder is live and the resource belongs to it.
            unsafe { nvcall!(self.nvEncMapInputResource(self.encoder, &mut map)) }?;
            mapped = Some(map.mappedResource);
            input_buffer = map.mappedResource;
            input_pitch = self.cu_pitch;
            buffer_fmt = map.mappedBufferFmt;
        } else {
            // SAFETY (zeroed): plain C parameter structs, see open_session.
            let mut lock: nv::NV_ENC_LOCK_INPUT_BUFFER = unsafe { std::mem::zeroed() };
            lock.version = LOCK_INPUT_BUFFER_VER;
            lock.inputBuffer = self.input;
            // SAFETY: self.input is this session's input buffer.
            unsafe { nvcall!(self.nvEncLockInputBuffer(self.encoder, &mut lock)) }?;
            let pitch = lock.pitch as usize;
            let base = lock.bufferDataPtr as *mut u8;
            for (y, src) in bgra.chunks_exact(row).enumerate() {
                // SAFETY: the locked buffer holds `height` rows of `pitch >=
                // row` bytes (NVENC sizes it for the width/height it was
                // created with), and src is one row of the caller's frame; they
                // do not overlap.
                unsafe { ptr::copy_nonoverlapping(src.as_ptr(), base.add(y * pitch), row) };
            }
            // SAFETY: balances the lock above.
            unsafe { nvcall!(self.nvEncUnlockInputBuffer(self.encoder, self.input)) }?;
            mapped = None;
            input_buffer = self.input;
            input_pitch = lock.pitch;
            buffer_fmt = nv::_NV_ENC_BUFFER_FORMAT_NV_ENC_BUFFER_FORMAT_ARGB;
        }
        let copy = copy_started.elapsed();

        // SAFETY (zeroed): plain C parameter struct, see open_session.
        let mut pic: nv::NV_ENC_PIC_PARAMS = unsafe { std::mem::zeroed() };
        pic.version = PIC_PARAMS_VER;
        pic.inputWidth = self.width;
        pic.inputHeight = self.height;
        pic.inputPitch = input_pitch;
        pic.inputBuffer = input_buffer;
        pic.outputBitstream = self.output;
        pic.bufferFmt = buffer_fmt;
        pic.pictureStruct = nv::_NV_ENC_PIC_STRUCT_NV_ENC_PIC_STRUCT_FRAME;
        pic.frameIdx = self.frame_idx;
        pic.inputTimeStamp = pts_ms.max(0) as u64;
        if std::mem::take(&mut self.force_keyframe) {
            pic.encodePicFlags = nv::_NV_ENC_PIC_FLAGS_NV_ENC_PIC_FLAG_FORCEIDR;
        }
        self.frame_idx = self.frame_idx.wrapping_add(1);
        let encode_started = std::time::Instant::now();
        // SAFETY: input and output belong to this session; synchronous mode.
        unsafe { nvcall!(self.nvEncEncodePicture(self.encoder, &mut pic)) }?;

        // SAFETY (zeroed): plain C parameter struct, see open_session.
        let mut bits: nv::NV_ENC_LOCK_BITSTREAM = unsafe { std::mem::zeroed() };
        bits.version = LOCK_BITSTREAM_VER;
        bits.outputBitstream = self.output;
        // SAFETY: blocks until the picture just submitted is encoded.
        unsafe { nvcall!(self.nvEncLockBitstream(self.encoder, &mut bits)) }?;
        let data = if bits.bitstreamBufferPtr.is_null() {
            Vec::new()
        } else {
            // SAFETY: while locked, bitstreamBufferPtr holds
            // bitstreamSizeInBytes bytes of output.
            unsafe {
                std::slice::from_raw_parts(
                    bits.bitstreamBufferPtr as *const u8,
                    bits.bitstreamSizeInBytes as usize,
                )
            }
            .to_vec()
        };
        let key = bits.pictureType == nv::_NV_ENC_PIC_TYPE_NV_ENC_PIC_TYPE_IDR;
        // SAFETY: balances the lock above; `data` is already copied out.
        unsafe { nvcall!(self.nvEncUnlockBitstream(self.encoder, self.output)) }?;
        if let Some(mapped_ptr) = mapped {
            // SAFETY: balances the map above; the encoder is live.
            unsafe { nvcall!(self.nvEncUnmapInputResource(self.encoder, mapped_ptr)) }?;
        }
        Ok((
            if data.is_empty() {
                Vec::new()
            } else {
                vec![Packet {
                    data,
                    key,
                    pts: pts_ms,
                }]
            },
            copy,
            encode_started.elapsed(),
        ))
    }

    /// Encode one packed BGRA frame, returning its packets.
    pub fn encode(&mut self, pts_ms: i64, bgra: &[u8]) -> Result<Vec<Packet>> {
        Ok(self.encode_timed(pts_ms, bgra)?.0)
    }

    /// Nothing is ever held back (no B-frames, no lookahead).
    pub fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(Vec::new())
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }
}

impl Drop for NvencEncoder {
    fn drop(&mut self) {
        if let Ok(_ctx) = CtxGuard::push(&self.cuda, self.cu_ctx) {
            // SAFETY: each handle belongs to this session and is released once;
            // null handles (a failed open) are skipped.
            unsafe {
                if !self.encoder.is_null() {
                    if let Some(reg) = self.reg_res.take() {
                        if let Some(f) = self.api.nvEncUnregisterResource {
                            f(self.encoder, reg);
                        }
                    }
                    if !self.input.is_null() {
                        if let Some(f) = self.api.nvEncDestroyInputBuffer {
                            f(self.encoder, self.input);
                        }
                    }
                    if !self.output.is_null() {
                        if let Some(f) = self.api.nvEncDestroyBitstreamBuffer {
                            f(self.encoder, self.output);
                        }
                    }
                    if let Some(f) = self.api.nvEncDestroyEncoder {
                        f(self.encoder);
                    }
                }
                // SAFETY: the device buffer was allocated from this context,
                // which the guard above made current; free it before the
                // context is destroyed.
                if let Some(dev) = self.cu_input.take() {
                    (self.cuda.mem_free)(dev);
                }
            }
        }
        // SAFETY: the context is no longer current (the guard popped it) and
        // no NVENC object that uses it remains.
        unsafe { (self.cuda.ctx_destroy)(self.cu_ctx) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A gradient that moves with `phase`, so P-frames carry real changes.
    fn pattern(width: u32, height: u32, phase: u32) -> Vec<u8> {
        let mut out = vec![0u8; (width * height * 4) as usize];
        for (i, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = i as u32 % width;
            let y = i as u32 / width;
            px[0] = ((x + phase * 4) % 256) as u8;
            px[1] = (y % 256) as u8;
            px[2] = ((x + y) % 256) as u8;
            px[3] = 0xFF;
        }
        out
    }

    /// NVENC tests need an NVIDIA GPU and driver; elsewhere they say so and
    /// pass, the way the capture tests skip without a desktop. The gate sets
    /// `RHYDESK_REQUIRE_NVENC=1` (docs/BUILDING.md) so a missing GPU fails
    /// them rather than letting a run that skips every NVENC test pass.
    fn encoder_or_skip(width: u32, height: u32) -> Option<NvencEncoder> {
        match NvencEncoder::new(width, height, 4000) {
            Ok(encoder) => Some(encoder),
            Err(error) => {
                if std::env::var("RHYDESK_REQUIRE_NVENC")
                    .ok()
                    .as_deref()
                    .is_some_and(|value| value == "1")
                {
                    panic!("RHYDESK_REQUIRE_NVENC=1 needs NVENC, but {error}");
                }
                eprintln!("skipping: {error}");
                None
            }
        }
    }

    #[test]
    fn struct_versions_match_the_sdk_12_1_header() {
        // Spot-check against the values the C macros produce for API 12.1.
        assert_eq!(API_VERSION, 12 | (1 << 24));
        assert_eq!(FUNCTION_LIST_VER, 0x7002_0000 | API_VERSION);
        assert_eq!(CONFIG_VER, 0xF008_0000 | API_VERSION);
    }

    #[test]
    fn nvenc_is_refused_cleanly_for_odd_dimensions() {
        assert!(NvencEncoder::new(641, 480, 2000).is_err());
        assert!(NvencEncoder::new(0, 480, 2000).is_err());
    }

    #[test]
    fn nvenc_emits_a_keyframe_first_and_one_packet_per_frame() {
        let Some(mut encoder) = encoder_or_skip(640, 480) else {
            return;
        };
        for i in 0..10u32 {
            let packets = encoder
                .encode(i64::from(i) * 33, &pattern(640, 480, i))
                .unwrap();
            assert_eq!(packets.len(), 1, "frame {i}: one packet, no lag");
            assert_eq!(
                packets[0].key,
                i == 0,
                "frame {i}: only the first is an IDR"
            );
        }
        encoder.request_keyframe();
        let packets = encoder.encode(400, &pattern(640, 480, 11)).unwrap();
        assert!(packets[0].key, "a requested keyframe is an IDR");
    }

    /// A static screen of glyph-like text: lines of pseudo-random 4 px ink
    /// blocks on a light background, identical every frame. The sharp edges
    /// make every full-screen re-encode (an IDR or an intra-refresh burst)
    /// carry real bits, while the P-frames of the same screen stay tiny.
    fn static_text_pattern(width: u32, height: u32) -> Vec<u8> {
        let mut out = vec![0u8; (width * height * 4) as usize];
        for (i, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = i as u32 % width;
            let y = i as u32 / width;
            let line = y / 20; // 20 px text lines
            let in_line = y % 20;
            // Leading and descender gaps between the lines of "text".
            let blank = !(2..16).contains(&in_line);
            let col = x / 4;
            let h = (col.wrapping_mul(2654435761) ^ line.wrapping_mul(0x9E37_79B9)).rotate_left(11);
            // ~5/8 of each text line's pixels are ink: dense enough that a
            // full-screen re-encode carries real bits, sparse enough that the
            // cyclic intra-refresh slice stays under the no-burst cap.
            let ink = !blank && h % 8 < 5;
            let v = if ink { 25 } else { 240 };
            px[0] = v;
            px[1] = v;
            px[2] = v;
            px[3] = 0xFF;
        }
        out
    }

    /// A static screen must not burst into periodic IDRs: after the opening
    /// IDR every packet is a small P-frame, so neither a keyframe nor a
    /// packet larger than a quarter of the opening IDR may appear (issue #17:
    /// the 120-frame IDR froze the viewer for 100-250 ms and popped the
    /// quality of the whole screen every ~2 s).
    #[test]
    fn nvenc_static_screen_has_no_periodic_keyframe_burst() {
        let (w, h) = (1920u32, 1080u32);
        let Some(mut encoder) = encoder_or_skip(w, h) else {
            return;
        };
        let frame = static_text_pattern(w, h);
        let mut sizes: Vec<(u32, usize, bool)> = Vec::new();
        for i in 0..241u32 {
            let packets = encoder.encode(i64::from(i) * 16, &frame).unwrap();
            assert_eq!(packets.len(), 1, "frame {i}: one packet, no lag");
            sizes.push((i, packets[0].data.len(), packets[0].key));
        }
        let first = sizes[0].1;
        let mut p_sizes: Vec<usize> = sizes[1..].iter().map(|(_, s, _)| *s).collect();
        p_sizes.sort_unstable();
        let median = p_sizes[p_sizes.len() / 2];
        let (worst_i, worst_s, worst_key) = *sizes[1..]
            .iter()
            .max_by_key(|(_, s, _)| *s)
            .expect("240 packets after the first");
        eprintln!(
            "static 1080p text screen, 241 frames: opening IDR {first} B, \
             median P {median} B, largest later packet {worst_s} B at frame \
             {worst_i} (keyframe: {worst_key})"
        );
        for (i, size, key) in &sizes {
            if *key || *size > first / 4 {
                eprintln!(
                    "  frame {i}: {size} B{}",
                    if *key { " (keyframe)" } else { "" }
                );
            }
        }
        assert!(first > 0, "the stream opens on an IDR");
        assert!(sizes[0].2, "frame 0 is the stream's opening IDR");
        for (i, size, key) in &sizes[1..] {
            assert!(
                !key,
                "frame {i}: a keyframe burst on a static screen ({size} B)"
            );
            assert!(
                *size * 4 <= first,
                "frame {i}: {size} B exceeds 25% of the opening IDR's {first} B"
            );
        }
    }

    /// A viewer joining mid-stream: the stream has no periodic IDR any more
    /// (issue #17 replaced them with the cyclic intra refresh), so the only
    /// random access point is the keyframe the daemon forces when a viewer
    /// attaches or the queue overflows (the resync path in desktop.rs). A
    /// fresh openh264 decoder started at frame 37 with no stream history:
    /// frame 37 was encoded before that request, references frame 36 and is
    /// undecodable - the viewer skips it (viewer.rs) - and frame 38 is the
    /// forced IDR. From there every frame must decode at full quality: over
    /// 30 dB PSNR against the source from frame 37 + 2 * refresh period on,
    /// well inside one refresh period.
    #[test]
    fn a_viewer_joining_mid_stream_recovers_within_one_refresh_period() {
        let (w, h) = (640u32, 480u32);
        let Some(mut encoder) = encoder_or_skip(w, h) else {
            return;
        };
        let join = 37u32;
        let recovered = join + 2 * INTRA_REFRESH_PERIOD;
        let mut decoder: Option<crate::VideoDecoder> = None;
        for i in 0..200u32 {
            let frame = pattern(w, h, i);
            let packets = encoder.encode(i64::from(i) * 16, &frame).unwrap();
            assert_eq!(packets.len(), 1, "frame {i}: one packet, no lag");
            if i == join {
                // The viewer attaches here: the daemon's next frame is a
                // forced IDR and a fresh decoder starts with no history.
                encoder.request_keyframe();
                decoder =
                    Some(crate::VideoDecoder::new(crate::StreamCodec::H264).expect("openh264"));
            }
            let Some(dec) = decoder.as_mut() else {
                continue; // No viewer yet: these frames go nowhere.
            };
            match dec.decode(&packets[0].data) {
                Ok(decoded) => {
                    assert_eq!(decoded.len(), 1, "frame {i}: one decoded frame");
                    if i >= recovered {
                        let psnr = crate::psnr_bgra(&frame, &decoded[0].to_bgra());
                        assert!(
                            psnr > 30.0,
                            "frame {i}: decoded PSNR {psnr:.1} dB against the source"
                        );
                    }
                }
                Err(error) => {
                    // Frame 37 references frame 36, which this decoder never
                    // saw. From the forced IDR on, nothing may fail.
                    assert!(
                        i < recovered,
                        "frame {i}: the decoder never recovered: {error}"
                    );
                }
            }
        }
    }

    /// A static screen must not flicker in quality while it decodes. The old
    /// periodic IDR re-quantised the whole screen every 120 frames, so the
    /// decoded picture visibly popped: its PSNR against the source fell ~24 dB
    /// at each keyframe before the P-frames refined it back (issue #17). The
    /// intra-refresh stream carries no such keyframe, so the decoded quality
    /// only ever rises - after a two frame warm-up it may never drop by more
    /// than 1 dB from one frame to the next.
    #[test]
    fn a_static_screen_decodes_without_a_quality_flicker() {
        let (w, h) = (640u32, 480u32);
        let Some(mut encoder) = encoder_or_skip(w, h) else {
            return;
        };
        let mut decoder = crate::VideoDecoder::new(crate::StreamCodec::H264).expect("openh264");
        let frame = static_text_pattern(w, h);
        let mut previous_quality: Option<f64> = None;
        for i in 0..240u32 {
            let packets = encoder.encode(i64::from(i) * 16, &frame).unwrap();
            assert_eq!(packets.len(), 1, "frame {i}: one packet, no lag");
            let decoded = decoder.decode(&packets[0].data).unwrap();
            assert_eq!(decoded.len(), 1, "frame {i}: one decoded frame");
            let quality = crate::psnr_bgra(&frame, &decoded[0].to_bgra());
            if let Some(prev) = previous_quality {
                if i >= 2 {
                    assert!(
                        quality >= prev - 1.0,
                        "frame {i}: decoded quality fell from {prev:.1} dB to {quality:.1} dB \
                         - a quality pop (the old periodic IDR re-quantised the screen)"
                    );
                }
            }
            previous_quality = Some(quality);
        }
        eprintln!(
            "static 640x480 screen, 240 frames: decoded quality ends at {:.1} dB",
            previous_quality.expect("the loop ran 240 frames")
        );
    }

    #[test]
    fn nvenc_encodes_1080p_faster_than_the_60fps_capture_interval() {
        let Some(mut encoder) = encoder_or_skip(1920, 1080) else {
            return;
        };
        let frames: Vec<Vec<u8>> = (0..4).map(|i| pattern(1920, 1080, i)).collect();
        let start = std::time::Instant::now();
        for i in 0..60u32 {
            encoder
                .encode(i64::from(i) * 33, &frames[(i % 4) as usize])
                .unwrap();
        }
        let per_frame = start.elapsed() / 60;
        eprintln!("NVENC 1080p: {per_frame:?} per frame");
        // The daemon captures H.264 sessions at FRAME_RATE: each frame
        // must encode well inside one interval.
        let interval = std::time::Duration::from_secs(1) / FRAME_RATE;
        assert!(
            per_frame < interval,
            "NVENC took {per_frame:?} per 1080p frame, over {interval:?}"
        );
    }
}
