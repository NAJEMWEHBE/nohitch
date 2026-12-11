//! Buffer shader resource views by byte offset.
//!
//! `ID3D12Device::CreateShaderResourceView` places a buffer view by element
//! and, on Microsoft's runtime, takes none that ends past the buffer's
//! first 4 GiB: it removes the device (DXGI_ERROR_INVALID_CALL), with or
//! without the debug layer, for raw, typed and structured views alike
//! (measured on D3D12Core 10.0.26100.9278 and on the Agility SDK's
//! 1.620.2; a raw view ending at byte
//! 0xFFFFFFC0 is taken, one ending at 0xFFFFFFF0 is not; unordered access
//! views are not held to it; vkd3d-proton takes any). A view inside a
//! host copy longer than 4 GiB needs a byte offset; the buffers of pieces
//! (`crate::pieces`) are far shorter.
//!
//! `ID3D12Device15::TryCreateShaderResourceView` with
//! `D3D12_SRV_DIMENSION_BUFFER_BYTE_OFFSET` places the view by a 64-bit
//! byte offset and size (Microsoft's `D3D12RevisedCreateViews.md`), is
//! taken anywhere in the buffer, and answers a view it refuses with an
//! error in place of the removal. It needs the Agility SDK's runtime
//! (`apps/larp` names it to the loader) and a driver that reports
//! `D3D12_OPTIONS22.CreateByteOffsetViewsSupported`. Where the device has
//! it every buffer view is made that way; where it has not (vkd3d-proton),
//! by element as before.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// `ID3D12Device15`.
const DEVICE15: GUID = GUID::from_u128(0x76cff76f_1e9b_4450_8cdc_34f1af788e5b);
/// `D3D12_FEATURE_D3D12_OPTIONS22`.
const OPTIONS22: D3D12_FEATURE = D3D12_FEATURE(65);
/// `D3D12_SRV_DIMENSION_BUFFER_BYTE_OFFSET`.
const BYTE_OFFSET: D3D12_SRV_DIMENSION = D3D12_SRV_DIMENSION(12);

/// `D3D12_SHADER_RESOURCE_VIEW_DESC` with its `D3D12_BUFFER_SRV_BYTE_OFFSET`.
#[repr(C)]
struct Desc {
    format: DXGI_FORMAT,
    dimension: D3D12_SRV_DIMENSION,
    mapping: u32,
    offset: u64,
    size: u64,
    stride: u32,
    flags: D3D12_BUFFER_SRV_FLAGS,
}
const _: () = assert!(size_of::<Desc>() == size_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>());

type TryCreate =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *const Desc, D3D12_CPU_DESCRIPTOR_HANDLE) -> HRESULT;

/// The device as `ID3D12Device15`, with its `TryCreateShaderResourceView`.
struct ByOffset {
    device: IUnknown,
    create: TryCreate,
}
// SAFETY: a D3D12 device is free-threaded.
unsafe impl Send for ByOffset {}
// SAFETY: as above.
unsafe impl Sync for ByOffset {}

/// Asked of the host device once, and said.
fn by_offset(device: &ID3D12Device) -> Option<&'static ByOffset> {
    static BY_OFFSET: OnceLock<Option<ByOffset>> = OnceLock::new();
    BY_OFFSET
        .get_or_init(|| {
            // `D3D12_FEATURE_DATA_D3D12_OPTIONS22`: BOOL ShaderExecutionReorderingActuallyReorders,
            // BOOL CreateByteOffsetViewsSupported, UINT Max1DDispatchSize, UINT Max1DDispatchMeshSize.
            let mut options = [0i32; 4];
            // SAFETY: writes `options` of the given size.
            let asked =
                unsafe { device.CheckFeatureSupport(OPTIONS22, options.as_mut_ptr().cast(), size_of_val(&options) as u32) };
            let supported = asked.is_ok() && options[1] != 0;
            let mut raw: *mut c_void = std::ptr::null_mut();
            // SAFETY: a live device; `raw` takes a reference of its own.
            let device15 = unsafe { device.query(&DEVICE15, &mut raw) }
                .ok()
                .ok()
                .filter(|()| !raw.is_null())
                // SAFETY: the reference `query` gave.
                .map(|()| unsafe { IUnknown::from_raw(raw) });
            tracing::info!(
                device15 = device15.is_some(),
                asked = ?asked.as_ref().err(),
                supported,
                "buffer views by byte offset (ID3D12Device15, D3D12_OPTIONS22): without them a view ending past a \
                 buffer's first 4 GiB is refused by Microsoft's runtime, which removes the device"
            );
            let device = device15.filter(|_| supported)?;
            // `ID3D12Device15` adds RegisterTrimNotificationCallback,
            // UnregisterTrimNotificationCallback and then
            // TryCreateShaderResourceView to `ID3D12Device14`'s methods.
            let index = size_of::<ID3D12Device14_Vtbl>() / size_of::<usize>() + 2;
            // SAFETY: a COM object's first word is its table of methods,
            // which for this interface has more than `index` entries.
            let create = unsafe { *(*device.as_raw().cast::<*const TryCreate>()).add(index) };
            Some(ByOffset { device, create })
        })
        .as_ref()
}

/// Whether a view by element of `count` elements of `element` bytes from
/// element `first` ends within a buffer's first 4 GiB, as Microsoft's
/// runtime requires of a view not made by byte offset.
fn legacy_view_fits(first: u64, count: u32, element: u64) -> bool {
    first
        .checked_add(u64::from(count))
        .and_then(|end| end.checked_mul(element))
        .is_some_and(|end| end <= 1 << 32)
}

/// For a view by element of `element`-byte elements that ends past the
/// buffer's first 4 GiB: the null view of its kind (same format, stride and
/// flags, one element from the start) that takes its slot, so the slot
/// never keeps an earlier buffer's view. None for a view that fits.
fn refused_legacy_null(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC, element: u64) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
    // SAFETY: the caller's view is a buffer's.
    let view = unsafe { desc.Anonymous.Buffer };
    if element == 0 || legacy_view_fits(view.FirstElement, view.NumElements, element) {
        return None;
    }
    Some(null_of_kind(desc))
}

/// For a view by byte offset that the runtime answered with `made`: the
/// null view of its kind (as above) that takes its slot when it was
/// refused, so the slot never keeps an earlier buffer's view. None for a
/// view the runtime made.
fn refused_offset_null(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC, made: HRESULT) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
    made.is_err().then(|| null_of_kind(desc))
}

/// The null view of `desc`'s kind, by element: same format, stride and
/// flags, one element from the start, which reads zeros and ends within any
/// buffer's first 4 GiB.
fn null_of_kind(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    // SAFETY: the caller's view is a buffer's.
    let view = unsafe { desc.Anonymous.Buffer };
    let mut null = *desc;
    null.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
    null.Anonymous.Buffer = D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 1, ..view };
    null
}

/// The buffer view `desc` (dimension BUFFER) of `buffer` into the slot `at`:
/// by byte offset where the device has it, else by element. `element` is the
/// bytes of one of its elements (4 for a raw view, the stride of a
/// structured one, the format's size of a typed one). A view the runtime
/// refuses by byte offset, and one by element ending past the buffer's
/// first 4 GiB (which the runtime answers by removing the device), are made
/// a null view that reads zeros. Each is said once.
pub(crate) fn srv(
    device: &ID3D12Device,
    buffer: &ID3D12Resource,
    desc: &D3D12_SHADER_RESOURCE_VIEW_DESC,
    element: u64,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let Some(by_offset) = by_offset(device).filter(|_| element > 0) else {
        if let Some(null) = refused_legacy_null(desc, element) {
            // SAFETY: the caller's view is a buffer's.
            let view = unsafe { desc.Anonymous.Buffer };
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    first = view.FirstElement,
                    elements = view.NumElements,
                    element,
                    "buffer view by element: ends past the buffer's first 4 GiB, which the host refuses by removing \
                     the device; its slot reads zeros instead (said once)"
                );
            });
            // SAFETY: a slot of a heap of ours; a null resource is allowed with a desc.
            unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null), at) };
            crate::shows::wrote(at, None, "null");
            return;
        }
        // SAFETY: a live buffer and a slot of a heap of ours.
        unsafe { device.CreateShaderResourceView(buffer, Some(desc), at) };
        crate::shows::wrote(at, Some(buffer), "as a buffer view");
        return;
    };
    // SAFETY: the caller's view is a buffer's.
    let view = unsafe { desc.Anonymous.Buffer };
    let by_bytes = Desc {
        format: desc.Format,
        dimension: BYTE_OFFSET,
        mapping: desc.Shader4ComponentMapping,
        offset: view.FirstElement * element,
        size: u64::from(view.NumElements) * element,
        stride: view.StructureByteStride,
        flags: view.Flags,
    };
    // SAFETY: the device's own method, a live buffer, a slot of a heap of ours.
    let made = unsafe { (by_offset.create)(by_offset.device.as_raw(), buffer.as_raw(), &by_bytes, at) };
    let Some(null) = refused_offset_null(desc, made) else {
        crate::shows::wrote(at, Some(buffer), "as a buffer view");
        return;
    };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            error = %windows::core::Error::from(made),
            format = desc.Format.0,
            offset = format_args!("{:#x}", by_bytes.offset),
            size = format_args!("{:#x}", by_bytes.size),
            stride = by_bytes.stride,
            flags = by_bytes.flags.0,
            "buffer view by byte offset: refused, its slot reads zeros instead (said once)"
        );
    });
    // SAFETY: a slot of a heap of ours; a null resource is allowed with a desc.
    unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null), at) };
    crate::shows::wrote(at, None, "null");
}

#[cfg(test)]
mod tests {
    use super::{legacy_view_fits, refused_legacy_null, refused_offset_null};
    use windows::Win32::Foundation::{E_INVALIDARG, S_OK};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_UNKNOWN};

    #[test]
    fn a_refused_legacy_view_is_replaced_by_a_null_view_that_fits() {
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 1,
                    NumElements: 1 << 30,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        let null = refused_legacy_null(&desc, 4).expect("a view ending past 4 GiB is refused");
        // SAFETY: a buffer view's description.
        let buffer = unsafe { null.Anonymous.Buffer };
        assert!(legacy_view_fits(buffer.FirstElement, buffer.NumElements, 4));
        assert_eq!((null.Format, null.ViewDimension), (desc.Format, desc.ViewDimension));
        assert_eq!(buffer.Flags, D3D12_BUFFER_SRV_FLAG_RAW);

        let mut fits = desc;
        fits.Anonymous.Buffer.FirstElement = 0;
        assert!(refused_legacy_null(&fits, 4).is_none(), "a view ending at 4 GiB is made as asked");
    }

    #[test]
    fn a_refused_byte_offset_view_is_replaced_by_a_null_view_that_fits() {
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 1 << 30,
                    NumElements: 1 << 20,
                    StructureByteStride: 16,
                    Flags: D3D12_BUFFER_SRV_FLAG_NONE,
                },
            },
        };
        let null = refused_offset_null(&desc, E_INVALIDARG).expect("a refused view does not leave its slot as it was");
        // SAFETY: a buffer view's description.
        let buffer = unsafe { null.Anonymous.Buffer };
        assert!(legacy_view_fits(buffer.FirstElement, buffer.NumElements, 16));
        assert_eq!((null.Format, null.ViewDimension), (desc.Format, D3D12_SRV_DIMENSION_BUFFER));
        assert_eq!((buffer.StructureByteStride, buffer.Flags), (16, D3D12_BUFFER_SRV_FLAG_NONE));

        assert!(refused_offset_null(&desc, S_OK).is_none(), "a view the runtime made keeps its slot");
    }

    #[test]
    fn a_legacy_view_must_end_within_the_first_4_gib() {
        assert!(legacy_view_fits(0, 1 << 30, 4), "ending exactly at 4 GiB");
        assert!(legacy_view_fits(16, 4, 16));
        assert!(!legacy_view_fits(1, 1 << 30, 4), "ending 4 bytes past 4 GiB");
        assert!(!legacy_view_fits((1 << 32) / 16, 1, 16), "starting at 4 GiB");
    }

    #[test]
    fn a_huge_first_element_does_not_wrap_into_range() {
        assert!(!legacy_view_fits(u64::MAX, 1, 4));
        assert!(!legacy_view_fits(u64::MAX / 4 + 1, 0, 4));
    }
}
