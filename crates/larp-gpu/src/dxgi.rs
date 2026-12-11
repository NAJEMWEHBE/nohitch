//! The DXGI side of the device: one adapter with one output, reached from
//! the device by interface query. Tables follow the PC interfaces' order
//! (IUnknown, the object methods, then each interface's methods).
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::object::{
    self, ADAPTER, DXGI_DEVICE, E_INVALIDARG, FACTORY, HRESULT, Iid, MORE_DATA, NOT_FOUND, OUTPUT,
    Object, S_OK, Table, This, guid,
};

/// The DXGI device interfaces, base first (as on PC).
pub(crate) const DEVICE_IIDS: [Iid; 3] = [
    guid(
        0x54ec77fa,
        0x1377,
        0x44e6,
        [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c],
    ),
    guid(
        0x77db970f,
        0x6276,
        0x48ba,
        [0xba, 0x28, 0x07, 0x01, 0x43, 0xb4, 0x39, 0x2c],
    ),
    guid(
        0x05008617,
        0xfbfd,
        0x4051,
        [0xa7, 0x90, 0x14, 0x48, 0x84, 0xb4, 0xf6, 0xa9],
    ),
];
const ADAPTER_IIDS: [Iid; 3] = [
    guid(
        0x2411e7e1,
        0x12ac,
        0x4ccf,
        [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
    ),
    guid(
        0x29038f61,
        0x3839,
        0x4626,
        [0x91, 0xfd, 0x08, 0x68, 0x79, 0x01, 0x1a, 0x05],
    ),
    guid(
        0x0aa1ae0a,
        0xfa0e,
        0x4b84,
        [0x86, 0x44, 0xe0, 0x5f, 0xf8, 0xe5, 0xac, 0xb5],
    ),
];
const FACTORY_IIDS: [Iid; 3] = [
    guid(
        0x7b7166ec,
        0x21c7,
        0x44ae,
        [0xb2, 0x1a, 0xc9, 0xae, 0x32, 0x1a, 0xe3, 0x69],
    ),
    guid(
        0x770aae78,
        0xf26f,
        0x4dba,
        [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
    ),
    guid(
        0x50c83a1c,
        0xe072,
        0x4c48,
        [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
    ),
];
const OUTPUT_IIDS: [Iid; 1] = [guid(
    0xae02eedb,
    0xc735,
    0x4690,
    [0x8d, 0x52, 0x5a, 0x8d, 0xc2, 0x02, 0x13, 0xaa],
)];

static DEVICE: Object = Object::new(&DEVICE_FUNCTIONS);
static ADAPTER_OBJECT: Object = Object::new(&ADAPTER_FUNCTIONS);
static FACTORY_OBJECT: Object = Object::new(&FACTORY_FUNCTIONS);
static OUTPUT_OBJECT: Object = Object::new(&OUTPUT_FUNCTIONS);

pub(crate) fn device() -> This {
    &DEVICE
}

/// `found` if `iid` is one of `known`.
fn query(kind: usize, iid: *const Iid, known: &[Iid], found: This, out: *mut This) -> HRESULT {
    object::answer(kind, iid, object::is(iid, known).then_some(found), out)
}

/// The DXGI device also answers for the D3D12 device.
extern "system" fn device_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    if crate::device::is_device(iid) {
        return object::answer(DXGI_DEVICE, iid, Some(crate::device::device()), out);
    }
    query(DXGI_DEVICE, iid, &DEVICE_IIDS, this, out)
}
extern "system" fn device_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(DXGI_DEVICE, iid, &ADAPTER_IIDS, &ADAPTER_OBJECT, out)
}
extern "system" fn device_adapter(_: This, out: *mut This) -> HRESULT {
    object::answer(DXGI_DEVICE, &ADAPTER_IIDS[0], Some(&ADAPTER_OBJECT), out)
}

extern "system" fn adapter_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(ADAPTER, iid, &ADAPTER_IIDS, this, out)
}
extern "system" fn adapter_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(ADAPTER, iid, &FACTORY_IIDS, &FACTORY_OBJECT, out)
}
extern "system" fn adapter_outputs(_: This, index: u32, out: *mut This) -> HRESULT {
    if index != 0 {
        return NOT_FOUND;
    }
    object::answer(ADAPTER, &OUTPUT_IIDS[0], Some(&OUTPUT_OBJECT), out)
}

#[repr(C)]
struct AdapterDescription {
    name: [u16; 128],
    vendor: u32,
    device: u32,
    subsystem: u32,
    revision: u32,
    dedicated_video_memory: usize,
    dedicated_system_memory: usize,
    shared_system_memory: usize,
    luid: [u32; 2],
}
const _: () = assert!(size_of::<AdapterDescription>() == 0x130);

const AMD: u32 = 0x1002;

extern "system" fn adapter_description(_: This, out: *mut AdapterDescription) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let mut name = [0; 128];
    for (slot, unit) in name.iter_mut().zip("larp console GPU".encode_utf16()) {
        *slot = unit;
    }
    // shortcut: memory sizes are the title's split (GPU-optimal, standard),
    // not measured; revisit once memory is emulated.
    let (gpu_optimal, standard) = crate::console::current().title_memory();
    let description = AdapterDescription {
        name,
        vendor: AMD,
        device: 0,
        subsystem: 0,
        revision: 0,
        dedicated_video_memory: gpu_optimal,
        dedicated_system_memory: 0,
        shared_system_memory: standard,
        luid: [1, 0],
    };
    // SAFETY: checked non-null; the title passes room for the description.
    unsafe { out.write(description) };
    S_OK
}

extern "system" fn factory_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(FACTORY, iid, &FACTORY_IIDS, this, out)
}
extern "system" fn factory_adapters(_: This, index: u32, out: *mut This) -> HRESULT {
    if index != 0 {
        return NOT_FOUND;
    }
    object::answer(FACTORY, &ADAPTER_IIDS[0], Some(&ADAPTER_OBJECT), out)
}

extern "system" fn output_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(OUTPUT, iid, &OUTPUT_IIDS, this, out)
}
extern "system" fn output_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(OUTPUT, iid, &ADAPTER_IIDS, &ADAPTER_OBJECT, out)
}

/// IUnknown 3, object 4, device 5 + 2 + 3.
static DEVICE_FUNCTIONS: Table<32> = {
    let mut f = object::missing_table::<DXGI_DEVICE, 32>();
    f[0] = device_query as *const ();
    f[6] = device_parent as *const (); // 0x30
    f[7] = device_adapter as *const (); // 0x38
    Table(f)
};

/// IUnknown 3, object 4, adapter 3 + 1 + 1.
static ADAPTER_FUNCTIONS: Table<24> = {
    let mut f = object::missing_table::<ADAPTER, 24>();
    f[0] = adapter_query as *const ();
    f[6] = adapter_parent as *const (); // 0x30
    f[7] = adapter_outputs as *const (); // 0x38
    f[8] = adapter_description as *const (); // 0x40
    Table(f)
};

/// IUnknown 3, object 4, factory 5 + 2 + 11.
static FACTORY_FUNCTIONS: Table<32> = {
    let mut f = object::missing_table::<FACTORY, 32>();
    f[0] = factory_query as *const ();
    f[7] = factory_adapters as *const (); // 0x38
    f[12] = factory_adapters as *const (); // 0x60, the same for version 1
    Table(f)
};

/// A display mode as the console lists it: size, refresh rate (numerator,
/// denominator), format, scanline order, scaling, flags.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh: [u32; 2],
    pub format: u32,
    pub scanlines: u32,
    pub scaling: u32,
    pub flags: u32,
}
const _: () = assert!(size_of::<Mode>() == 32);

/// Scanline orders as DXGI numbers them.
const SCANLINE_UNSPECIFIED: u32 = 0;
const SCANLINE_PROGRESSIVE: u32 = 1;

/// The most modes reported: a monitor lists a hundred or more (every size
/// times every rate and scaling); a console lists a handful, and a title
/// may pass room for no more than that.
const MOST_MODES: usize = 16;

/// A rate within this share of a whole number of Hz is reported as that
/// number: a monitor's timing gives 59.997 or 143.981 Hz where a television
/// (and so a console) says 60 or 144, and a title that looks for an exact
/// 120 Hz must find it. The NTSC rates (60000/1001: 0.1% off) stay as they
/// are.
const WHOLE_HZ_SHARE: f64 = 0.0005;

/// `refresh` as the console reports it: a rate a hair off a whole number of
/// Hz as that number over 1 ([`WHOLE_HZ_SHARE`]), any other as given.
pub(crate) fn snapped(refresh: [u32; 2]) -> [u32; 2] {
    let [n, d] = refresh;
    if d == 0 || n % d == 0 {
        return refresh;
    }
    let hz = f64::from(n) / f64::from(d);
    let whole = hz.round();
    if whole >= 1.0 && (hz - whole).abs() <= WHOLE_HZ_SHARE * whole { [whole as u32, 1] } else { refresh }
}

/// The smallest mode reported: a console lists none under 720p.
const LEAST_SIZE: (u32, u32) = (1280, 720);

impl Mode {
    const fn new(width: u32, height: u32, numerator: u32, denominator: u32) -> Mode {
        Mode {
            width,
            height,
            refresh: [numerator, denominator],
            format: 0,
            scanlines: SCANLINE_PROGRESSIVE,
            scaling: 0,
            flags: 0,
        }
    }

    /// The refresh rate in Hz (0 for a rate of 0 or with no denominator).
    pub(crate) fn hz(&self) -> f64 {
        match self.refresh {
            [_, 0] | [0, _] => 0.0,
            [n, d] => f64::from(n) / f64::from(d),
        }
    }

    /// The refresh rate in lowest terms, for comparing two modes.
    fn reduced(&self) -> (u32, u32) {
        let [n, d] = self.refresh;
        let g = gcd(n, d).max(1);
        (n / g, d / g)
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// What is reported where the host has no display (a headless PC, a
/// remote session with no output): 4K and 1080p at 60 Hz.
pub(crate) const FALLBACK_MODES: [Mode; 2] = [Mode::new(3840, 2160, 60, 1), Mode::new(1920, 1080, 60, 1)];

/// The console's list from the host output's modes `raw`: progressive (or
/// unspecified) modes of 720p and up, each size and rate once whatever its
/// scaling (rates a hair off a whole number of Hz made that number,
/// [`snapped`]; others compared in lowest terms, the first rational kept as
/// the output gave it: 60000/1001 stays 59.94 Hz), largest first and fastest
/// first within a size, at most [`MOST_MODES`]. The first mode is the
/// display's own size at its fastest rate, which the title takes for the
/// display's size (a console reports the television it is plugged into: a
/// Series X on a 1080p set lists a 1080p mode). [`FALLBACK_MODES`] when
/// nothing is left.
#[cfg(test)]
pub(crate) fn console_modes(raw: &[Mode]) -> Vec<Mode> {
    console_modes_for(raw, None)
}

/// As [`console_modes`], capped and led by `target` when set: modes larger
/// than `target` (e.g. driver super-resolution modes above the monitor's
/// native size, or above an explicit `LARP_RESOLUTION` override) are excluded,
/// and if `raw` does not list `target` directly, a progressive mode of
/// `target`'s size is placed first at the host's fastest refresh rate so the
/// title sees `target` as the display's native size.
pub(crate) fn console_modes_for(raw: &[Mode], target: Option<(u32, u32)>) -> Vec<Mode> {
    let target = target.filter(|&(w, h)| w > 0 && h > 0);
    let mut modes: Vec<Mode> = Vec::new();
    let mut fastest_refresh: Option<[u32; 2]> = None;
    let mut fastest_hz = 0.0f64;
    for m in raw {
        let m = &Mode { refresh: snapped(m.refresh), ..*m };
        let usable = matches!(m.scanlines, SCANLINE_UNSPECIFIED | SCANLINE_PROGRESSIVE)
            && m.width >= LEAST_SIZE.0
            && m.height >= LEAST_SIZE.1
            && m.hz() > 0.0;
        if !usable {
            continue;
        }
        if m.hz() > fastest_hz {
            fastest_hz = m.hz();
            fastest_refresh = Some(m.refresh);
        }
        if let Some((tw, th)) = target
            && (m.width > tw || m.height > th)
        {
            continue;
        }
        if modes.iter().any(|k| (k.width, k.height, k.reduced()) == (m.width, m.height, m.reduced())) {
            continue;
        }
        modes.push(Mode { format: 0, scanlines: SCANLINE_PROGRESSIVE, scaling: 0, flags: 0, ..*m });
    }
    if let Some((tw, th)) = target
        && !modes.iter().any(|m| (m.width, m.height) == (tw, th))
    {
        let [num, den] = fastest_refresh.unwrap_or([60, 1]);
        modes.push(Mode::new(tw, th, num, den));
    }
    modes.sort_by(|a, b| {
        (u64::from(b.width) * u64::from(b.height), b.width)
            .cmp(&(u64::from(a.width) * u64::from(a.height), a.width))
            .then(b.hz().total_cmp(&a.hz()))
    });
    modes.truncate(MOST_MODES);
    if modes.is_empty() {
        return FALLBACK_MODES.to_vec();
    }
    modes
}

/// Copies `modes` into room for `room` of them, as DXGI's
/// `GetDisplayModeList` does: how many were written, and whether all fit
/// (else the call says "more data", with the room filled).
pub(crate) fn fill(modes: &[Mode], room: u32) -> (usize, bool) {
    let written = modes.len().min(room as usize);
    (written, written == modes.len())
}

/// The modes of the host's display: the first output of the first adapter
/// that has one attached to the desktop, in a common 8-bit format. Empty
/// where there is none or DXGI says nothing.
fn host_modes() -> Vec<Mode> {
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_MODE_DESC};
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ENUM_MODES, IDXGIFactory1};
    // SAFETY: plain DXGI queries into buffers of ours.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return Vec::new() };
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                if !output.GetDesc().is_ok_and(|d| d.AttachedToDesktop.as_bool()) {
                    continue;
                }
                let mut n = 0u32;
                let format = DXGI_FORMAT_R8G8B8A8_UNORM;
                if output.GetDisplayModeList(format, DXGI_ENUM_MODES(0), &mut n, None).is_err() || n == 0 {
                    continue;
                }
                let mut list = vec![DXGI_MODE_DESC::default(); n as usize];
                if output.GetDisplayModeList(format, DXGI_ENUM_MODES(0), &mut n, Some(list.as_mut_ptr())).is_err() {
                    continue;
                }
                list.truncate(n as usize);
                return list
                    .iter()
                    .map(|d| Mode {
                        width: d.Width,
                        height: d.Height,
                        refresh: [d.RefreshRate.Numerator, d.RefreshRate.Denominator],
                        format: 0,
                        scanlines: d.ScanlineOrdering.0 as u32,
                        scaling: d.Scaling.0 as u32,
                        flags: 0,
                    })
                    .collect();
            }
        }
    }
    Vec::new()
}

/// The modes the console reports, found once: the host display's
/// ([`host_modes`], [`console_modes`]), or [`FALLBACK_MODES`].
pub(crate) fn reported_modes() -> &'static [Mode] {
    static MODES: std::sync::OnceLock<Vec<Mode>> = std::sync::OnceLock::new();
    MODES.get_or_init(|| {
        let raw = host_modes();
        let target = crate::display::decided().map(|d| d.title_output);
        let modes = console_modes_for(&raw, target);
        let rates: Vec<String> = modes.iter().map(|m| format!("{}x{}@{:.3}", m.width, m.height, m.hz())).collect();
        tracing::info!(
            host_modes = raw.len(),
            reported = modes.len(),
            first = rates.first().map_or("", String::as_str),
            "display: the modes reported to the title{}: {}",
            if raw.is_empty() { " (no host display found: the fallback list)" } else { "" },
            rates.join(", ")
        );
        modes
    })
}

/// The host display's fastest refresh at its own size, in Hz (the first
/// reported mode's): what [`pick_sync_interval`] compares the title's rate
/// with.
pub(crate) fn host_refresh_hz() -> f64 {
    reported_modes().first().map_or(60.0, Mode::hz)
}

/// The sync interval to present at: how many of the host display's
/// refreshes each of the title's frames stays on screen.
///
/// - Tearing allowed (a variable-refresh display or a tearing present): 0,
///   the frame pacer alone gives the cadence.
/// - The host's rate a whole multiple of the title's (within 0.5%: 59.94
///   against 60 counts, 144 against 60 does not): that multiple, at most 4
///   (60 on 120 Hz: 2; 30 on 120 Hz: 4), each frame on screen equally long.
/// - Otherwise (no multiple, the title faster than the display, a rate
///   unknown): 1, the next refresh.
pub fn pick_sync_interval(host_hz: f64, guest_hz: f64, tearing: bool) -> u32 {
    if tearing {
        return 0;
    }
    if !(host_hz.is_finite() && guest_hz.is_finite() && host_hz > 0.0 && guest_hz > 0.0) {
        return 1;
    }
    let ratio = host_hz / guest_hz;
    let whole = ratio.round();
    if whole >= 1.0 && (ratio - whole).abs() <= 0.005 * whole {
        (whole as u32).min(4)
    } else {
        1
    }
}

/// The console's mode list: the host display's modes ([`reported_modes`];
/// the title looks for a 120 Hz one to allow 120 Hz frame intervals).
extern "system" fn modes(_: This, _format: u32, _flags: u32, count: *mut u32, out: *mut Mode) -> HRESULT {
    // SAFETY: the title passes its count (null is tolerated).
    let Some(count) = (unsafe { count.as_mut() }) else {
        return E_INVALIDARG;
    };
    let modes = reported_modes();
    if out.is_null() {
        *count = modes.len() as u32;
        return S_OK;
    }
    let (written, all) = fill(modes, *count);
    // SAFETY: checked non-null; the title passes room for `*count` modes,
    // and no more than that are written.
    unsafe { std::ptr::copy_nonoverlapping(modes.as_ptr(), out, written) };
    *count = written as u32;
    if all { S_OK } else { MORE_DATA }
}

/// IUnknown 3, object 4, output 15 (12 as on PC, then 3 console ones).
static OUTPUT_FUNCTIONS: Table<32> = {
    let mut f = object::missing_table::<OUTPUT, 32>();
    f[0] = output_query as *const ();
    f[6] = output_parent as *const (); // 0x30
    f[21] = modes as *const (); // 0xa8
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(width: u32, height: u32, n: u32, d: u32, scanlines: u32, scaling: u32) -> Mode {
        Mode { width, height, refresh: [n, d], format: 28, scanlines, scaling, flags: 0 }
    }

    #[test]
    fn modes_are_largest_first_fastest_first_and_rational() {
        let list = [
            raw(1920, 1080, 60000, 1001, 1, 0),
            raw(1920, 1080, 60, 1, 1, 0),
            raw(3840, 2160, 60000, 1000, 1, 0),
            raw(3840, 2160, 120000, 1000, 1, 0),
            raw(3840, 2160, 144000, 1000, 1, 0),
            raw(2560, 1440, 165, 1, 1, 0),
            raw(1920, 1080, 240, 1, 1, 0),
            raw(3840, 2160, 59940, 1000, 1, 0),
        ];
        let modes = console_modes(&list);
        let got: Vec<(u32, u32, [u32; 2])> = modes.iter().map(|m| (m.width, m.height, m.refresh)).collect();
        assert_eq!(
            got,
            [
                (3840, 2160, [144000, 1000]),
                (3840, 2160, [120000, 1000]),
                (3840, 2160, [60000, 1000]),
                (3840, 2160, [59940, 1000]),
                (2560, 1440, [165, 1]),
                (1920, 1080, [240, 1]),
                (1920, 1080, [60, 1]),
                (1920, 1080, [60000, 1001]),
            ]
        );
        // The rationals are kept as the output gave them.
        assert!((modes[3].hz() - 59.94).abs() < 1e-9);
        assert!((modes[7].hz() - 59.94006).abs() < 1e-4);
        // Console fields: progressive, no format, no scaling.
        assert!(modes.iter().all(|m| m.scanlines == 1 && m.format == 0 && m.scaling == 0));
    }

    #[test]
    fn monitor_timings_a_hair_off_whole_rates_are_reported_whole() {
        assert_eq!(snapped([59997, 1000]), [60, 1]);
        assert_eq!(snapped([119982, 1000]), [120, 1]);
        assert_eq!(snapped([143981, 1000]), [144, 1]);
        assert_eq!(snapped([239990, 1000]), [240, 1]);
        // 239.76 is NTSC's 240 (240000/1001): not a hair off.
        assert_eq!(snapped([239760, 1000]), [239760, 1000]);
        // NTSC rates and exact ones stay as given.
        assert_eq!(snapped([60000, 1001]), [60000, 1001]);
        assert_eq!(snapped([59940, 1000]), [59940, 1000]);
        assert_eq!(snapped([120000, 1001]), [120000, 1001]);
        assert_eq!(snapped([60000, 1000]), [60000, 1000]);
        assert_eq!(snapped([165, 1]), [165, 1]);
        assert_eq!(snapped([1, 0]), [1, 0]);
        // A monitor's 59.997 and 60 are one mode, reported as 60/1; its
        // 119.982 is the 120 Hz a title looks for.
        let modes = console_modes(&[
            raw(3840, 2160, 59997, 1000, 1, 0),
            raw(3840, 2160, 60, 1, 1, 0),
            raw(3840, 2160, 119982, 1000, 1, 0),
        ]);
        let got: Vec<[u32; 2]> = modes.iter().map(|m| m.refresh).collect();
        assert_eq!(got, [[120, 1], [60, 1]]);
    }

    #[test]
    fn duplicates_interlaced_and_small_modes_are_left_out() {
        let list = [
            raw(3840, 2160, 60, 1, 1, 0),
            // The same size and rate with another scaling, and in other terms.
            raw(3840, 2160, 60, 1, 1, 1),
            raw(3840, 2160, 120, 2, 0, 2),
            // Interlaced (upper and lower field first).
            raw(1920, 1080, 60, 1, 2, 0),
            raw(1920, 1080, 50, 1, 3, 0),
            // Under 720p, and a rate of nothing.
            raw(1024, 768, 60, 1, 1, 0),
            raw(1280, 720, 0, 1, 1, 0),
            raw(1280, 720, 60, 0, 1, 0),
        ];
        let modes = console_modes(&list);
        assert_eq!(modes.len(), 1, "{modes:?}");
        assert_eq!((modes[0].width, modes[0].height, modes[0].refresh), (3840, 2160, [60, 1]));
    }

    #[test]
    fn no_host_display_falls_back_to_4k_and_1080p_at_60() {
        let fallback = console_modes(&[]);
        assert_eq!(fallback, FALLBACK_MODES.to_vec());
        assert_eq!(
            fallback.iter().map(|m| (m.width, m.height, m.refresh)).collect::<Vec<_>>(),
            [(3840, 2160, [60, 1]), (1920, 1080, [60, 1])]
        );
        // Nothing usable is the same as nothing.
        assert_eq!(console_modes(&[raw(640, 480, 60, 1, 1, 0)]), FALLBACK_MODES.to_vec());
    }

    #[test]
    fn a_long_host_list_is_cut_to_the_largest() {
        let list: Vec<Mode> = (0..200).map(|k| raw(1280 + k * 8, 720 + k * 4, 60, 1, 1, 0)).collect();
        let modes = console_modes(&list);
        assert_eq!(modes.len(), MOST_MODES);
        assert_eq!(modes[0].width, 1280 + 199 * 8);
    }

    #[test]
    fn fill_follows_dxgis_count_protocol() {
        let modes = FALLBACK_MODES;
        assert_eq!(fill(&modes, 0), (0, false));
        assert_eq!(fill(&modes, 1), (1, false));
        assert_eq!(fill(&modes, 2), (2, true));
        assert_eq!(fill(&modes, 99), (2, true));
    }

    #[test]
    fn the_modes_method_counts_fills_and_says_more_data() {
        let n = reported_modes().len() as u32;
        assert!(n >= 1);
        let mut count = 0u32;
        assert_eq!(modes(&DEVICE, 0, 0, &mut count, std::ptr::null_mut()), S_OK);
        assert_eq!(count, n);
        let mut out = vec![Mode::new(0, 0, 0, 0); n as usize + 1];
        let mut room = n + 1;
        assert_eq!(modes(&DEVICE, 0, 0, &mut room, out.as_mut_ptr()), S_OK);
        assert_eq!(room, n);
        assert_eq!(&out[..n as usize], reported_modes());
        if n > 1 {
            let mut room = 1;
            assert_eq!(modes(&DEVICE, 0, 0, &mut room, out.as_mut_ptr()), MORE_DATA);
            assert_eq!(room, 1);
        }
        assert_eq!(modes(&DEVICE, 0, 0, std::ptr::null_mut(), out.as_mut_ptr()), E_INVALIDARG);
        // The display's rate is the first mode's: its own size, fastest.
        assert_eq!(host_refresh_hz(), reported_modes()[0].hz());
        assert!(host_refresh_hz() > 0.0);
    }

    #[test]
    fn sync_interval_is_the_whole_multiple_or_one() {
        // Tearing (variable refresh): the pacer alone.
        assert_eq!(pick_sync_interval(144.0, 60.0, true), 0);
        assert_eq!(pick_sync_interval(60.0, 60.0, true), 0);
        // Whole multiples.
        assert_eq!(pick_sync_interval(60.0, 60.0, false), 1);
        assert_eq!(pick_sync_interval(120.0, 60.0, false), 2);
        assert_eq!(pick_sync_interval(240.0, 60.0, false), 4);
        assert_eq!(pick_sync_interval(120.0, 30.0, false), 4);
        assert_eq!(pick_sync_interval(240.0, 30.0, false), 4, "at most 4");
        assert_eq!(pick_sync_interval(240.0, 120.0, false), 2);
        // NTSC rates count as their whole ones.
        assert_eq!(pick_sync_interval(60000.0 / 1001.0, 60.0, false), 1);
        assert_eq!(pick_sync_interval(120.0, 60000.0 / 1001.0, false), 2);
        assert_eq!(pick_sync_interval(119.88, 59.94, false), 2);
        // No multiple: the next refresh.
        assert_eq!(pick_sync_interval(144.0, 60.0, false), 1);
        assert_eq!(pick_sync_interval(165.0, 60.0, false), 1);
        assert_eq!(pick_sync_interval(75.0, 60.0, false), 1);
        // The title faster than the display.
        assert_eq!(pick_sync_interval(60.0, 120.0, false), 1);
        // Unknown rates.
        assert_eq!(pick_sync_interval(0.0, 60.0, false), 1);
        assert_eq!(pick_sync_interval(f64::NAN, 60.0, false), 1);
        assert_eq!(pick_sync_interval(144.0, 0.0, false), 1);
        assert_eq!(pick_sync_interval(f64::INFINITY, 60.0, false), 1);
    }

    #[test]
    fn target_size_caps_larger_dsr_modes_and_leads_the_list() {
        let list = [
            raw(3840, 2160, 60, 1, 1, 0),
            raw(2560, 1440, 165, 1, 1, 0),
            raw(2560, 1440, 60, 1, 1, 0),
            raw(1920, 1080, 165, 1, 1, 0),
        ];
        let modes = console_modes_for(&list, Some((2560, 1440)));
        assert_eq!((modes[0].width, modes[0].height, modes[0].refresh), (2560, 1440, [165, 1]));
        assert!(modes.iter().all(|m| m.width <= 2560 && m.height <= 1440));

        // When the target size is not listed by the host output, it is synthesized at the host's fastest rate.
        let synthetic = console_modes_for(&[raw(3840, 2160, 144, 1, 1, 0)], Some((2560, 1440)));
        assert_eq!((synthetic[0].width, synthetic[0].height, synthetic[0].refresh), (2560, 1440, [144, 1]));
    }
}
