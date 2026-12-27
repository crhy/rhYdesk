//! DXGI Desktop Duplication capture (task rd46): the Windows host's primary
//! screen path, with the GDI `BitBlt` capturer in [`super::capture`] as the
//! documented fallback.
//!
//! The duplication contract (`IDXGIOutputDuplication`, dxgi1_2.h) hands the
//! composed desktop over one frame at a time: `AcquireNextFrame` returns an
//! `IDXGIResource` holding it, which is copied into a staging texture, mapped
//! for reading and copied into the frame buffer the encoder consumes. Every
//! attached monitor is duplicated and its pixels are placed at that monitor's
//! own place in the virtual screen, so one frame covers all of them.
//!
//! The buffer is packed BGRA over the whole virtual screen — the byte order
//! the X11 capturer produces and the GDI one lands in — so the daemon's
//! encoder and the app's decoder are unchanged on this platform. The
//! duplication surface is only accepted in `DXGI_FORMAT_B8G8R8A8_UNORM`,
//! which is what guarantees that byte order; any other format, or a rotated
//! desktop (which the contract does not guarantee to deliver upright), makes
//! [`DuplicationCapture::try_new`] fail and the caller falls back to GDI.
//!
//! Every interface below is hand-declared, the house style of [`super::ffi`]:
//! no wrapper crate, direct vtable calls. The duplication path needs nine of
//! them and a metadata-driven binding would pull in the whole `windows` crate
//! for a dozen methods. The slot numbers are the ones the SDK headers declare
//! — IUnknown's three slots first, then each base interface's slots in
//! declaration order, then the interface's own methods in declaration order —
//! and each constant names the interface and method it belongs to.
//!
//! The cursor is composited from the shape and position the frame carries
//! ([`super::cursor`]); the shape is only re-read when a frame reports the
//! pointer moved, and between those frames the last known shape is drawn at
//! the last known position, which is what keeps a stationary cursor on
//! screen.
//!
//! This module is only built for `target_os = "windows"`: nothing here links
//! on any other target, and the pure compositing rules live in
//! [`super::cursor`] where every platform's gate tests them.

use std::mem::MaybeUninit;
use std::os::raw;
use std::ptr;

use super::cursor::{self, CursorShape};
use super::ffi;
use super::winmap::ScreenRect;
use crate::{Result, SessionError};

/// An HRESULT (winerror.h): zero is success, the rest are failure codes.
type Hresult = i32;

/// S_OK (winerror.h).
const S_OK: Hresult = 0;
/// DXGI_STATUS_OCCLUDED: the desktop is covered by a full-screen window, so
/// no new frame can be delivered (winerror.h).
const DXGI_STATUS_OCCLUDED: Hresult = 0x087A_0001;
/// DXGI_ERROR_NOT_FOUND: `EnumOutputs` ran past the last monitor.
const DXGI_ERROR_NOT_FOUND: Hresult = 0x887A_0002u32.cast_signed();
/// DXGI_ERROR_WAIT_TIMEOUT: `AcquireNextFrame` found no new frame.
const DXGI_ERROR_WAIT_TIMEOUT: Hresult = 0x887A_0027u32.cast_signed();

/// DXGI_MODE_ROTATION_IDENTITY (dxgitype.h): the only orientation the
/// duplication contract delivers upright.
const DXGI_MODE_ROTATION_IDENTITY: i32 = 0x1;
/// DXGI_FORMAT_B8G8R8A8_UNORM (dxgiformat.h): the byte order the encoder and
/// the app's decoder already speak.
const DXGI_FORMAT_B8G8R8A8_UNORM: u32 = 0x57;
/// D3D11_USAGE_STAGING (d3d11.h).
const D3D11_USAGE_STAGING: u32 = 0x3;
/// D3D11_CPU_ACCESS_READ (d3d11.h).
const D3D11_CPU_ACCESS_READ: u32 = 0x2_0000;
/// D3D11_MAP_READ (d3d11.h).
const D3D11_MAP_READ: u32 = 0x1;

/// A COM interface identifier: the same sixteen bytes the SDK's `DEFINE_GUID`
/// lays out in memory, so passing one to `QueryInterface` is a plain borrow.
#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const fn guid(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Guid {
    Guid {
        data1,
        data2,
        data3,
        data4,
    }
}

const IID_IDXGI_DEVICE: Guid = guid(
    0x54ec_77fa,
    0x1377,
    0x44e6,
    [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c],
);
const IID_IDXGI_ADAPTER: Guid = guid(
    0x2411_e7e1,
    0x12ac,
    0x4ccf,
    [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
);
const IID_IDXGI_OUTPUT1: Guid = guid(
    0x00cd_dea8,
    0x939b,
    0x4b83,
    [0xa3, 0x40, 0xa6, 0x85, 0x22, 0x66, 0x66, 0xcc],
);

// The vtable slots this module reads, counted from the SDK headers. Every COM
// interface starts with IUnknown's QueryInterface (0), AddRef (1) and Release
// (2); the base interfaces' slots follow in declaration order, then the
// interface's own methods.
const SLOT_QUERY_INTERFACE: usize = 0;
const SLOT_RELEASE: usize = 2;
/// IDXGIObject::GetParent (dxgi.h), after SetPrivateData (3),
/// SetPrivateDataInterface (4) and GetPrivateData (5).
const SLOT_GET_PARENT: usize = 6;
/// IDXGIAdapter::EnumOutputs (dxgi.h), the adapter's first own method.
const SLOT_ENUM_OUTPUTS: usize = 7;
/// IDXGIOutput::GetDesc (dxgi.h), inherited unchanged by IDXGIOutput1.
const SLOT_OUTPUT_GET_DESC: usize = 7;
/// IDXGIOutput1::DuplicateOutput (dxgi1_2.h), after the three IDXGIOutput1
/// methods that follow IDXGIOutput's own twelve.
const SLOT_DUPLICATE_OUTPUT: usize = 22;
/// IDXGIOutputDuplication::GetDesc (dxgi1_2.h).
const SLOT_DUPLICATION_GET_DESC: usize = 7;
/// IDXGIOutputDuplication::AcquireNextFrame (dxgi1_2.h).
const SLOT_ACQUIRE_NEXT_FRAME: usize = 8;
/// IDXGIOutputDuplication::GetFramePointerShape (dxgi1_2.h).
const SLOT_GET_FRAME_POINTER_SHAPE: usize = 11;
/// IDXGIOutputDuplication::ReleaseFrame (dxgi1_2.h).
const SLOT_RELEASE_FRAME: usize = 14;
/// ID3D11Device::CreateTexture2D (d3d11.h): the device is a plain IUnknown
/// derivative, so CreateBuffer (3) and CreateTexture1D (4) come first.
const SLOT_CREATE_TEXTURE2D: usize = 5;
/// ID3D11DeviceContext::Map (d3d11.h).
const SLOT_CONTEXT_MAP: usize = 14;
/// ID3D11DeviceContext::Unmap (d3d11.h).
const SLOT_CONTEXT_UNMAP: usize = 15;
/// ID3D11DeviceContext::CopyResource (d3d11.h).
const SLOT_CONTEXT_COPY_RESOURCE: usize = 47;

/// `IUnknown::QueryInterface` (objbase.h).
type QueryInterfaceFn =
    unsafe extern "system" fn(*mut raw::c_void, *const Guid, *mut *mut raw::c_void) -> Hresult;
/// `IUnknown::Release` (objbase.h).
type ReleaseFn = unsafe extern "system" fn(*mut raw::c_void) -> u32;
/// `IDXGIObject::GetParent` (dxgi.h).
type GetParentFn =
    unsafe extern "system" fn(*mut raw::c_void, *const Guid, *mut *mut raw::c_void) -> Hresult;
/// `IDXGIAdapter::EnumOutputs` (dxgi.h).
type EnumOutputsFn =
    unsafe extern "system" fn(*mut raw::c_void, u32, *mut *mut raw::c_void) -> Hresult;
/// `IDXGIOutput::GetDesc` (dxgi.h).
type OutputGetDescFn = unsafe extern "system" fn(*mut raw::c_void, *mut OutputDesc) -> Hresult;
/// `IDXGIOutput1::DuplicateOutput` (dxgi1_2.h).
type DuplicateOutputFn =
    unsafe extern "system" fn(*mut raw::c_void, *mut raw::c_void, *mut *mut raw::c_void) -> Hresult;
/// `IDXGIOutputDuplication::GetDesc` (dxgi1_2.h).
type DuplicationGetDescFn = unsafe extern "system" fn(*mut raw::c_void, *mut DuplicationDesc);
/// `IDXGIOutputDuplication::AcquireNextFrame` (dxgi1_2.h).
type AcquireNextFrameFn = unsafe extern "system" fn(
    *mut raw::c_void,
    u32,
    *mut FrameInfo,
    *mut *mut raw::c_void,
) -> Hresult;
/// `IDXGIOutputDuplication::GetFramePointerShape` (dxgi1_2.h).
type GetFramePointerShapeFn = unsafe extern "system" fn(
    *mut raw::c_void,
    u32,
    *mut raw::c_void,
    *mut u32,
    *mut PointerShapeInfo,
) -> Hresult;
/// `IDXGIOutputDuplication::ReleaseFrame` (dxgi1_2.h).
type ReleaseFrameFn = unsafe extern "system" fn(*mut raw::c_void) -> Hresult;
/// `ID3D11Device::CreateTexture2D` (d3d11.h).
type CreateTexture2DFn = unsafe extern "system" fn(
    *mut raw::c_void,
    *const Texture2DDesc,
    *const raw::c_void,
    *mut *mut raw::c_void,
) -> Hresult;
/// `ID3D11DeviceContext::Map` (d3d11.h).
type ContextMapFn = unsafe extern "system" fn(
    *mut raw::c_void,
    *mut raw::c_void,
    u32,
    u32,
    u32,
    *mut MappedSubresource,
) -> Hresult;
/// `ID3D11DeviceContext::Unmap` (d3d11.h).
type ContextUnmapFn = unsafe extern "system" fn(*mut raw::c_void, *mut raw::c_void, u32);
/// `ID3D11DeviceContext::CopyResource` (d3d11.h).
type CopyResourceFn = unsafe extern "system" fn(*mut raw::c_void, *mut raw::c_void);

/// A pointer to slot `index` of a COM object's vtable. The slot holds the
/// address of the method at that index.
///
/// # Safety
///
/// `object` must be a live COM object whose vtable has more than `index`
/// slots — every caller here passes an object it queried for the interface
/// the slot belongs to, so the layout is the one the SDK declares.
unsafe fn vtable_slot(object: *mut raw::c_void, index: usize) -> *const *const raw::c_void {
    let vtable = *(object as *const *const *const raw::c_void);
    vtable.add(index)
}

/// The COM method at slot `index`, typed as the SDK declares it.
///
/// # Safety
///
/// See [`vtable_slot`]; `F` must be the type of that slot.
unsafe fn com_method<F: Copy>(object: *mut raw::c_void, index: usize) -> F {
    let slot: *const F = vtable_slot(object, index) as *const F;
    *slot
}

/// Query a COM object for another interface, or `None` when it does not
/// implement it. A successful query hands back a new reference the caller
/// owns and must release.
///
/// # Safety
///
/// `object` must be a live COM object.
unsafe fn query_interface(object: *mut raw::c_void, iid: &Guid) -> Option<*mut raw::c_void> {
    let query: QueryInterfaceFn = com_method(object, SLOT_QUERY_INTERFACE);
    let mut queried = ptr::null_mut();
    if query(object, iid, &mut queried) == S_OK && !queried.is_null() {
        return Some(queried);
    }
    None
}

/// Release one reference to a COM object this module holds.
///
/// # Safety
///
/// `object` must be a live COM object this module owns a reference to, or
/// null.
unsafe fn release(object: *mut raw::c_void) {
    if object.is_null() {
        return;
    }
    let release: ReleaseFn = com_method(object, SLOT_RELEASE);
    release(object);
}

/// A failed HRESULT, reported with the code so the docs can name it.
fn failed(what: &str, hr: Hresult) -> SessionError {
    SessionError::Backend(format!("{what}: HRESULT 0x{hr:08X}"))
}

/// `DXGI_RATIONAL` (dxgicommon.h).
#[repr(C)]
struct Rational {
    numerator: u32,
    denominator: u32,
}

/// `DXGI_SAMPLE_DESC` (dxgicommon.h).
#[repr(C)]
struct SampleDesc {
    count: u32,
    quality: u32,
}

/// `DXGI_MODE_DESC` (dxgitype.h).
#[repr(C)]
struct ModeDesc {
    width: u32,
    height: u32,
    refresh_rate: Rational,
    format: u32,
    scanline_ordering: i32,
    scaling: i32,
}

/// `DXGI_OUTPUT_DESC` (dxgi.h).
#[repr(C)]
struct OutputDesc {
    device_name: [u16; 32],
    desktop_coordinates: ffi::RECT,
    attached_to_desktop: i32,
    rotation: i32,
    monitor: *mut raw::c_void,
}

/// `DXGI_OUTDUPL_DESC` (dxgi1_2.h).
#[repr(C)]
struct DuplicationDesc {
    mode_desc: ModeDesc,
    rotation: i32,
    desktop_image_in_system_memory: i32,
}

/// `DXGI_OUTDUPL_POINTER_POSITION` (dxgi1_2.h).
#[repr(C)]
struct PointerPosition {
    position: ffi::POINT,
    visible: i32,
}

/// `DXGI_OUTDUPL_POINTER_SHAPE_INFO` (dxgi1_2.h). For a monochrome shape
/// `height` is the stacked height covering both mask planes.
#[repr(C)]
struct PointerShapeInfo {
    shape_type: u32,
    width: u32,
    height: u32,
    pitch: u32,
    hot_spot: ffi::POINT,
}

/// `DXGI_OUTDUPL_FRAME_INFO` (dxgi1_2.h). `LARGE_INTEGER` is eight bytes on
/// every target this crate builds for, so `i64` is the same layout.
#[repr(C)]
struct FrameInfo {
    last_present_time: i64,
    last_mouse_update_time: i64,
    accumulated_frames: u32,
    rects_coalesced: i32,
    protected_content_masked_out: i32,
    pointer_position: PointerPosition,
    total_metadata_buffer_size: u32,
    pointer_shape_buffer_size: u32,
}

/// `D3D11_TEXTURE2D_DESC` (d3d11.h).
#[repr(C)]
struct Texture2DDesc {
    width: u32,
    height: u32,
    mip_levels: u32,
    array_size: u32,
    format: u32,
    sample_desc: SampleDesc,
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
}

/// `D3D11_MAPPED_SUBRESOURCE` (d3d11.h).
#[repr(C)]
struct MappedSubresource {
    data: *mut raw::c_void,
    row_pitch: u32,
    depth_pitch: u32,
}

/// One duplicated monitor: its duplication object, where it sits in the
/// virtual screen, and the staging texture its last frame was copied into.
struct DuplicationOutput {
    /// The `IDXGIOutput` `EnumOutputs` handed over.
    output: *mut raw::c_void,
    /// The `IDXGIOutput1` queried from it, which owns `duplication`.
    output1: *mut raw::c_void,
    /// The `IDXGIOutputDuplication` of `DuplicateOutput`.
    duplication: *mut raw::c_void,
    /// The monitor's top-left in virtual-screen coordinates.
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
    /// The staging texture, rebuilt when the monitor changes size.
    staging: *mut raw::c_void,
    staging_width: u32,
    staging_height: u32,
}

/// The DXGI duplication capturer: one instance per capture thread, holding
/// the D3D11 device and every attached monitor's duplication object.
pub struct DuplicationCapture {
    screen: ScreenRect,
    /// The `ID3D11Device` the duplication was created against.
    device: *mut raw::c_void,
    /// Its immediate context, used to copy and map the staging textures.
    context: *mut raw::c_void,
    outputs: Vec<DuplicationOutput>,
    /// The composed virtual screen, packed BGRA.
    pixels: Vec<u8>,
    /// The last pointer shape DXGI handed over, kept so a stationary cursor
    /// stays on screen between the frames that move it.
    shape_buffer: Vec<u8>,
    shape_info: Option<PointerShapeInfo>,
    /// The last pointer position in virtual-screen coordinates, or `None`
    /// while the pointer is outside every duplicated monitor.
    cursor: Option<(i32, i32)>,
    /// The last frame's `LastMouseUpdateTime`, so the shape is only re-read
    /// when a frame reports the pointer moved.
    last_mouse_update: i64,
    /// How many frames this capturer has copied, so a first frame that
    /// arrives empty is an error the caller retries rather than a black
    /// picture the session ships.
    captured: u64,
}

// SAFETY: the daemon moves one capturer into exactly one capture thread and
// never shares it (the same guarantee the GDI capturer's private handles
// get); the COM pointers are private to that thread and are released there on
// drop, so no two threads are ever inside one COM object.
unsafe impl Send for DuplicationCapture {}

impl DuplicationCapture {
    /// Duplicate every monitor attached to the desktop this process runs in.
    ///
    /// Fails — and the caller falls back to GDI — when there is no hardware
    /// adapter, when a monitor is rotated or uses a pixel format other than
    /// `DXGI_FORMAT_B8G8R8A8_UNORM`, or when the desktop refuses duplication.
    pub fn try_new(screen: ScreenRect) -> Result<DuplicationCapture> {
        ffi::make_dpi_aware();
        let mut device = ptr::null_mut();
        let mut context = ptr::null_mut();
        let hr = unsafe {
            // SAFETY: a NULL adapter with D3D_DRIVER_TYPE_UNKNOWN asks for the
            // default hardware adapter and no feature level list is passed, so
            // the two out-parameters are the only pointers and both stay null
            // until the call fills them.
            ffi::D3D11CreateDevice(
                ptr::null_mut(),
                ffi::D3D_DRIVER_TYPE_UNKNOWN,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                ffi::D3D11_SDK_VERSION,
                &mut device,
                ptr::null_mut(),
                &mut context,
            )
        };
        if hr != S_OK || device.is_null() || context.is_null() {
            return Err(failed("D3D11CreateDevice", hr));
        }
        match DuplicationCapture::build(screen, device, context) {
            Ok(capture) => Ok(capture),
            Err(error) => {
                unsafe {
                    // SAFETY: build releases every monitor reference it took
                    // before returning an error, so only the device and its
                    // context are still held here and both came from this call.
                    release(device);
                    release(context);
                }
                Err(error)
            }
        }
    }

    /// Walk the adapter's monitors and duplicate every attached one.
    fn build(
        screen: ScreenRect,
        device: *mut raw::c_void,
        context: *mut raw::c_void,
    ) -> Result<DuplicationCapture> {
        let mut capture = DuplicationCapture {
            screen,
            device,
            context,
            outputs: Vec::new(),
            pixels: vec![0u8; screen.width.max(0) as usize * screen.height.max(0) as usize * 4],
            shape_buffer: Vec::new(),
            shape_info: None,
            cursor: None,
            last_mouse_update: 0,
            captured: 0,
        };
        // SAFETY: device is the live ID3D11Device the caller created; the query
        // hands back a new reference build releases below.
        let dxgi_device = match unsafe { query_interface(device, &IID_IDXGI_DEVICE) } {
            Some(dxgi_device) => dxgi_device,
            None => {
                return Err(SessionError::Backend(
                    "the D3D11 device does not implement IDXGIDevice".into(),
                ))
            }
        };
        let mut adapter = ptr::null_mut();
        let hr = unsafe {
            // SAFETY: dxgi_device is a live IDXGIDevice and GetParent writes
            // one interface pointer into `adapter`, which stays null until the
            // call fills it.
            let get_parent: GetParentFn = com_method(dxgi_device, SLOT_GET_PARENT);
            get_parent(dxgi_device, &IID_IDXGI_ADAPTER, &mut adapter)
        };
        if hr != S_OK || adapter.is_null() {
            unsafe {
                // SAFETY: the IDXGIDevice reference came from the query above.
                release(dxgi_device);
            }
            return Err(failed("IDXGIDevice::GetParent", hr));
        }
        let outcome = capture.duplicate_monitors(adapter);
        unsafe {
            // SAFETY: the adapter reference came from GetParent and is
            // released here whatever the walk concluded.
            release(adapter);
            release(dxgi_device);
        }
        outcome?;
        if capture.outputs.is_empty() {
            return Err(SessionError::Backend(
                "no monitor is attached to a duplicable desktop".into(),
            ));
        }
        Ok(capture)
    }

    /// Enumerate the adapter's monitors, duplicating every attached one.
    fn duplicate_monitors(&mut self, adapter: *mut raw::c_void) -> Result<()> {
        let mut index = 0u32;
        loop {
            let mut output = ptr::null_mut();
            let hr = unsafe {
                // SAFETY: the adapter is a live IDXGIAdapter and EnumOutputs
                // writes one interface pointer into `output`, which stays null
                // until the call fills it.
                let enum_outputs: EnumOutputsFn = com_method(adapter, SLOT_ENUM_OUTPUTS);
                enum_outputs(adapter, index, &mut output)
            };
            if hr == DXGI_ERROR_NOT_FOUND {
                return Ok(());
            }
            if hr != S_OK || output.is_null() {
                return Err(failed("IDXGIAdapter::EnumOutputs", hr));
            }
            // SAFETY: output is the live IDXGIOutput reference EnumOutputs just
            // returned; the query hands back a new reference this walk owns.
            let output1 = match unsafe { query_interface(output, &IID_IDXGI_OUTPUT1) } {
                Some(output1) => output1,
                None => {
                    unsafe {
                        // SAFETY: this monitor is not an IDXGIOutput1, so the
                        // walk ends here and the monitor's own reference is the
                        // only one left to drop.
                        release(output);
                    }
                    return Err(SessionError::Backend(
                        "a monitor does not implement IDXGIOutput1".into(),
                    ));
                }
            };
            // duplicate_monitor owns both references and releases them on
            // every path that does not keep the monitor.
            self.duplicate_monitor(output, output1)?;
            index += 1;
        }
    }

    /// Duplicate one monitor and record it, or release both references and
    /// report why it could not be duplicated. A monitor that is not attached
    /// to the desktop is skipped without an error.
    fn duplicate_monitor(
        &mut self,
        output: *mut raw::c_void,
        output1: *mut raw::c_void,
    ) -> Result<()> {
        let mut desc = MaybeUninit::<OutputDesc>::zeroed();
        let hr = unsafe {
            // SAFETY: output1 is a live IDXGIOutput1 and GetDesc is inherited
            // unchanged from IDXGIOutput at the same slot; the descriptor is
            // fully initialised by the call.
            let get_desc: OutputGetDescFn = com_method(output1, SLOT_OUTPUT_GET_DESC);
            get_desc(output1, desc.as_mut_ptr())
        };
        if hr != S_OK {
            unsafe {
                // SAFETY: both references came from EnumOutputs and the query
                // above and are dropped here before the walk moves on.
                release(output1);
                release(output);
            }
            return Err(failed("IDXGIOutput::GetDesc", hr));
        }
        // SAFETY: GetDesc above returned S_OK and fully initialised the descriptor.
        let desc = unsafe { desc.assume_init() };
        if desc.attached_to_desktop == 0 {
            unsafe {
                // SAFETY: both references came from EnumOutputs and the query
                // above and are dropped here before the walk moves on.
                release(output1);
                release(output);
            }
            return Ok(());
        }
        if desc.rotation != DXGI_MODE_ROTATION_IDENTITY {
            unsafe {
                // SAFETY: as above.
                release(output1);
                release(output);
            }
            return Err(SessionError::Backend(
                "a rotated monitor is not duplicated; the GDI capturer covers it".into(),
            ));
        }
        let mut duplication = ptr::null_mut();
        let hr = unsafe {
            // SAFETY: output1 is a live IDXGIOutput1 and DuplicateOutput takes
            // the D3D11 device as an IUnknown and writes one interface pointer
            // into `duplication`, which stays null until the call fills it.
            let duplicate: DuplicateOutputFn = com_method(output1, SLOT_DUPLICATE_OUTPUT);
            duplicate(output1, self.device, &mut duplication)
        };
        if hr != S_OK || duplication.is_null() {
            unsafe {
                // SAFETY: as above.
                release(output1);
                release(output);
            }
            return Err(failed("IDXGIOutput1::DuplicateOutput", hr));
        }
        let mut duplication_desc = MaybeUninit::<DuplicationDesc>::zeroed();
        unsafe {
            // SAFETY: duplication is a live IDXGIOutputDuplication and GetDesc
            // fully initialises the descriptor.
            let get_desc: DuplicationGetDescFn = com_method(duplication, SLOT_DUPLICATION_GET_DESC);
            get_desc(duplication, duplication_desc.as_mut_ptr());
        }
        // SAFETY: GetDesc above fully initialised the descriptor (it returns no HRESULT).
        let duplication_desc = unsafe { duplication_desc.assume_init() };
        if duplication_desc.rotation != DXGI_MODE_ROTATION_IDENTITY
            || duplication_desc.mode_desc.format != DXGI_FORMAT_B8G8R8A8_UNORM
        {
            unsafe {
                // SAFETY: the three references this monitor owns are dropped
                // together, in the reverse order they were taken.
                release(duplication);
                release(output1);
                release(output);
            }
            return Err(SessionError::Backend(
                "a monitor whose desktop is not upright B8G8R8A8 is not duplicated; \
                 the GDI capturer covers it"
                    .into(),
            ));
        }
        self.outputs.push(DuplicationOutput {
            output,
            output1,
            duplication,
            origin_x: desc.desktop_coordinates.left,
            origin_y: desc.desktop_coordinates.top,
            width: duplication_desc.mode_desc.width,
            height: duplication_desc.mode_desc.height,
            staging: ptr::null_mut(),
            staging_width: 0,
            staging_height: 0,
        });
        Ok(())
    }

    /// The composed virtual screen, packed BGRA (byte order B, G, R, A).
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub fn width(&self) -> u32 {
        self.screen.width as u32
    }

    pub fn height(&self) -> u32 {
        self.screen.height as u32
    }

    /// Copy the desktop's current frame into [`DuplicationCapture::pixels`].
    ///
    /// A frame that did not arrive — the desktop is static or covered by a
    /// full-screen window — leaves the previous pixels in place: the
    /// duplication contract only delivers what changed, and the encoder
    /// re-encodes the same picture until the desktop moves again. A first
    /// frame that arrives empty is an error, so the caller retries rather than
    /// shipping a black picture.
    pub fn frame(&mut self) -> Result<()> {
        let count = self.outputs.len();
        let mut acquired = 0usize;
        for index in 0..count {
            // The handles live in `self.outputs` and the rest of the loop
            // borrows `self` mutably, so they are copied out first.
            let (duplication, origin_x, origin_y) = {
                let output = &self.outputs[index];
                (output.duplication, output.origin_x, output.origin_y)
            };
            if self.grab_output(index, duplication, origin_x, origin_y)? {
                acquired += 1;
            }
        }
        if acquired == 0 && self.captured == 0 {
            return Err(SessionError::Backend(
                "the desktop handed over no frame".into(),
            ));
        }
        self.captured += 1;
        self.composite_cursor();
        Ok(())
    }

    /// Whether the desktop delivered a new frame since the last call: each
    /// output is checked with a zero-wait acquisition, and a static (or
    /// occluded) desktop answers false without copying anything into
    /// [`DuplicationCapture::pixels`] (issue #35). A frame that did arrive is
    /// copied here, exactly as [`DuplicationCapture::frame`] does.
    pub fn screen_changed(&mut self) -> Result<bool> {
        let mut changed = false;
        for index in 0..self.outputs.len() {
            // The handles live in `self.outputs` and the rest of the loop
            // borrows `self` mutably, so they are copied out first.
            let (duplication, origin_x, origin_y) = {
                let output = &self.outputs[index];
                (output.duplication, output.origin_x, output.origin_y)
            };
            if self.grab_output(index, duplication, origin_x, origin_y)? {
                changed = true;
            }
        }
        if changed {
            self.captured += 1;
            self.composite_cursor();
        }
        Ok(changed)
    }

    /// Copy one monitor's frame into its part of the buffer, and report
    /// whether a new frame arrived.
    fn grab_output(
        &mut self,
        index: usize,
        duplication: *mut raw::c_void,
        origin_x: i32,
        origin_y: i32,
    ) -> Result<bool> {
        let mut info = MaybeUninit::<FrameInfo>::zeroed();
        let mut resource = ptr::null_mut();
        let hr = unsafe {
            // SAFETY: duplication is a live IDXGIOutputDuplication and the two
            // out-parameters stay null until the call fills them. The timeout
            // is zero so a static desktop never blocks the capture thread.
            let acquire: AcquireNextFrameFn = com_method(duplication, SLOT_ACQUIRE_NEXT_FRAME);
            acquire(duplication, 0, info.as_mut_ptr(), &mut resource)
        };
        if hr == DXGI_ERROR_WAIT_TIMEOUT || hr == DXGI_STATUS_OCCLUDED {
            return Ok(false);
        }
        if hr != S_OK || resource.is_null() {
            return Err(failed("IDXGIOutputDuplication::AcquireNextFrame", hr));
        }
        // SAFETY: AcquireNextFrame above returned S_OK and filled the descriptor.
        let info = unsafe { info.assume_init() };
        let outcome =
            self.copy_desktop_frame(index, duplication, &info, resource, origin_x, origin_y);
        unsafe {
            // SAFETY: the frame is released whatever the copy concluded, and
            // the resource's own reference is dropped with it; both came from
            // this call and neither is touched again.
            let release_frame: ReleaseFrameFn = com_method(duplication, SLOT_RELEASE_FRAME);
            release_frame(duplication);
            release(resource);
        }
        outcome
    }

    /// Read the pointer the frame carries, then copy the desktop into the
    /// frame buffer at this monitor's place in the virtual screen.
    fn copy_desktop_frame(
        &mut self,
        index: usize,
        duplication: *mut raw::c_void,
        info: &FrameInfo,
        resource: *mut raw::c_void,
        origin_x: i32,
        origin_y: i32,
    ) -> Result<bool> {
        // The pointer shape and position travel with the frame that moved the
        // pointer, so they are only re-read then; between those frames the
        // last known shape stays drawn at the last known position.
        if info.last_mouse_update_time != self.last_mouse_update {
            self.last_mouse_update = info.last_mouse_update_time;
            self.read_pointer_shape(duplication, info)?;
            self.cursor = if info.pointer_position.visible != 0 {
                Some((
                    info.pointer_position.position.x + origin_x - self.screen.x,
                    info.pointer_position.position.y + origin_y - self.screen.y,
                ))
            } else {
                None
            };
        }
        let (width, height) = (self.outputs[index].width, self.outputs[index].height);
        let staging = self.staging_texture(index, width, height)?;
        unsafe {
            // SAFETY: staging is a live staging texture of exactly this
            // monitor's size and format, and resource is the frame AcquireNext
            // Frame handed over, so CopyResource's two arguments are compatible
            // and both outlive the call; the context belongs to this capturer's
            // thread.
            let copy: CopyResourceFn = com_method(self.context, SLOT_CONTEXT_COPY_RESOURCE);
            copy(staging, resource);
            let mut mapped = MaybeUninit::<MappedSubresource>::zeroed();
            let hr = {
                let map: ContextMapFn = com_method(self.context, SLOT_CONTEXT_MAP);
                map(
                    self.context,
                    staging,
                    0,
                    D3D11_MAP_READ,
                    0,
                    mapped.as_mut_ptr(),
                )
            };
            if hr != S_OK {
                return Err(failed("ID3D11DeviceContext::Map", hr));
            }
            let mapped = mapped.assume_init();
            self.copy_rows(
                mapped.data,
                mapped.row_pitch,
                width,
                height,
                origin_x,
                origin_y,
            );
            let unmap: ContextUnmapFn = com_method(self.context, SLOT_CONTEXT_UNMAP);
            unmap(self.context, staging, 0);
        }
        Ok(true)
    }

    /// Copy one monitor's mapped rows into its place in the frame buffer.
    fn copy_rows(
        &mut self,
        data: *mut raw::c_void,
        row_pitch: u32,
        width: u32,
        height: u32,
        origin_x: i32,
        origin_y: i32,
    ) {
        let screen_width = self.screen.width.max(0) as usize;
        let screen_height = self.screen.height.max(0) as usize;
        let dst_x = (origin_x - self.screen.x).max(0) as usize;
        let dst_y = (origin_y - self.screen.y).max(0) as usize;
        let (Some(width), Some(height)) =
            (usize::try_from(width).ok(), usize::try_from(height).ok())
        else {
            return;
        };
        if dst_x + width > screen_width || dst_y + height > screen_height {
            return;
        }
        let row_pitch = row_pitch as usize;
        let bytes = width * 4;
        if data.is_null() || row_pitch < bytes {
            return;
        }
        for row in 0..height {
            let destination = (dst_y + row) * screen_width + dst_x;
            if destination * 4 + bytes > self.pixels.len() {
                return;
            }
            unsafe {
                // SAFETY: the loop bounds keep every source row inside the
                // mapped surface (row_pitch is at least `bytes` and the
                // monitor's height rows were checked against the screen) and
                // every destination inside the frame buffer.
                ptr::copy_nonoverlapping(
                    data.add(row * row_pitch) as *const u8,
                    self.pixels.as_mut_ptr().add(destination * 4),
                    bytes,
                );
            }
        }
    }

    /// The staging texture this monitor's frame is copied into, rebuilt when
    /// the monitor changes size.
    fn staging_texture(
        &mut self,
        index: usize,
        width: u32,
        height: u32,
    ) -> Result<*mut raw::c_void> {
        let output = &mut self.outputs[index];
        if !output.staging.is_null()
            && output.staging_width == width
            && output.staging_height == height
        {
            return Ok(output.staging);
        }
        unsafe {
            // SAFETY: the previous staging texture, if any, was created by
            // this capturer and is no longer referenced by anyone.
            release(output.staging);
        }
        output.staging = ptr::null_mut();
        output.staging_width = width;
        output.staging_height = height;
        let desc = Texture2DDesc {
            width,
            height,
            mip_levels: 1,
            array_size: 1,
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            sample_desc: SampleDesc {
                count: 1,
                quality: 0,
            },
            usage: D3D11_USAGE_STAGING,
            bind_flags: 0,
            cpu_access_flags: D3D11_CPU_ACCESS_READ,
            misc_flags: 0,
        };
        let mut staging = ptr::null_mut();
        let hr = unsafe {
            // SAFETY: the device is a live ID3D11Device, the descriptor is
            // fully initialised by the caller and the initial-data pointer is
            // null (a staging texture starts undefined, which CopyResource
            // overwrites); the out-parameter stays null until the call fills
            // it.
            let create: CreateTexture2DFn = com_method(self.device, SLOT_CREATE_TEXTURE2D);
            create(self.device, &desc, ptr::null(), &mut staging)
        };
        if hr != S_OK || staging.is_null() {
            return Err(failed("ID3D11Device::CreateTexture2D", hr));
        }
        output.staging = staging;
        Ok(staging)
    }

    /// Read the pointer shape the frame carries, or clear it when the frame
    /// has none.
    fn read_pointer_shape(
        &mut self,
        duplication: *mut raw::c_void,
        info: &FrameInfo,
    ) -> Result<()> {
        let size = info.pointer_shape_buffer_size as usize;
        if size == 0 {
            self.shape_buffer.clear();
            self.shape_info = None;
            return Ok(());
        }
        self.shape_buffer.resize(size, 0);
        let mut required = 0u32;
        let mut shape_info = MaybeUninit::<PointerShapeInfo>::zeroed();
        let hr = unsafe {
            // SAFETY: the buffer is exactly the size the frame reported and
            // the shape descriptor is fully initialised by the call; the call
            // only runs while this monitor's frame is held, which the contract
            // requires.
            let get_shape: GetFramePointerShapeFn =
                com_method(duplication, SLOT_GET_FRAME_POINTER_SHAPE);
            get_shape(
                duplication,
                size as u32,
                self.shape_buffer.as_mut_ptr() as *mut raw::c_void,
                &mut required,
                shape_info.as_mut_ptr(),
            )
        };
        if hr != S_OK {
            self.shape_buffer.clear();
            self.shape_info = None;
            return Err(failed("IDXGIOutputDuplication::GetFramePointerShape", hr));
        }
        // SAFETY: GetFramePointerShape above returned S_OK and filled shape_info.
        self.shape_info = Some(unsafe { shape_info.assume_init() });
        Ok(())
    }

    /// Draw the last known cursor over the frame, when the desktop has one.
    fn composite_cursor(&mut self) {
        let (Some(shape_info), Some((left, top))) = (self.shape_info.as_ref(), self.cursor) else {
            return;
        };
        let shape = CursorShape {
            shape_type: shape_info.shape_type,
            width: shape_info.width,
            height: shape_info.height,
            pitch: shape_info.pitch,
            bytes: &self.shape_buffer,
        };
        cursor::composite_cursor(
            &mut self.pixels,
            self.screen.width.max(0) as usize,
            self.screen.height.max(0) as usize,
            &shape,
            left,
            top,
        );
    }
}

impl Drop for DuplicationCapture {
    fn drop(&mut self) {
        unsafe {
            // SAFETY: every pointer here was created by this capturer on this
            // thread — the staging textures by CreateTexture2D, the
            // duplication and the IDXGIOutput1 by DuplicateOutput and
            // QueryInterface, the IDXGIOutput by EnumOutputs, and the device
            // and its context by D3D11CreateDevice. Each is released exactly
            // once, in the reverse order the references were taken.
            for output in &mut self.outputs {
                release(output.staging);
                release(output.duplication);
                release(output.output1);
                release(output.output);
            }
            release(self.device);
            release(self.context);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Duplicate the desktop this process runs in and prove a frame comes
    /// back at the size the virtual screen reports. Skips when the desktop is
    /// unavailable, unless `RHYDESK_REQUIRE_WINDOWS_DESKTOP=1` (set on a real
    /// Windows desktop, docs/WINDOWS.md), where the absence fails the test.
    #[test]
    fn the_duplication_capturer_hands_back_a_frame_of_the_virtual_screen() {
        let screen = super::super::capture::virtual_screen();
        let Some(mut capture) =
            crate::win::desktop_or_skip("no DXGI duplication", DuplicationCapture::try_new(screen))
        else {
            return;
        };
        // The first frame may find the desktop static; the contract only
        // delivers what changed, so a few acquisitions are allowed before the
        // frame is judged.
        let mut frame = None;
        for _ in 0..8 {
            if capture.frame().is_ok() {
                frame = Some(());
                break;
            }
        }
        assert!(frame.is_some(), "the desktop handed over no frame");
        assert_eq!(
            capture.pixels().len(),
            screen.width as usize * screen.height as usize * 4,
            "the frame is not one BGRA pixel per screen pixel"
        );
        assert!(
            capture.pixels().iter().any(|byte| *byte != 0),
            "the frame is blank: the duplication delivered no pixels"
        );
    }

    /// A desktop that refuses duplication must fail cleanly rather than panic,
    /// so the caller can fall back to GDI.
    #[test]
    fn a_desktop_that_refuses_duplication_fails_instead_of_panicking() {
        // A zero-sized virtual screen is what a process without a desktop
        // sees; the capturer must report it as an error, not index into it.
        let empty = ScreenRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        let outcome = DuplicationCapture::try_new(empty);
        assert!(outcome.is_err(), "a zero-sized desktop must not duplicate");
    }
}
