//! Which input devices are connected, without opening or locking any.
//!
//! Windows lists them through Raw Input (`GetRawInputDeviceList` and
//! `GetRawInputDeviceInfoW(RIDI_DEVICEINFO)`: vendor, product, usage page
//! and usage, read from the system's own list, no handle opened) and
//! XInput's four slots (`XInputGetCapabilities`). The Control Deck uses it
//! before a launch, and while the Runtime runs with telemetry off; it never
//! opens a pad, so it never contends with the Runtime for one.
//!
//! [`classify`] is pure and works on what a [`DeviceSource`] lists, so the
//! tests feed it fake devices. A pad is a HID device on the generic desktop
//! page (`0x01`) with the joystick, gamepad or multi-axis usage. Sony's
//! vendor ID makes it a PlayStation pad; every other pad gets the Xbox
//! prompts, as the Runtime gives them. There is no product-ID table, so
//! the probe names a family ("PlayStation controller"), never a model.

use serde::Serialize;

/// Sony's USB vendor ID.
pub const SONY_VENDOR: u32 = 0x054C;
/// Microsoft's USB vendor ID.
pub const MICROSOFT_VENDOR: u32 = 0x045E;
/// HID usage page "Generic Desktop" and its pad usages.
const GENERIC_DESKTOP: u16 = 0x01;
const PAD_USAGES: [u16; 3] = [0x04, 0x05, 0x08];
/// At most this many pads are listed.
const MAX_PADS: usize = 8;

/// One device as the system lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawDevice {
    Mouse,
    Keyboard,
    Hid {
        vendor: u32,
        product: u32,
        usage_page: u16,
        usage: u16,
    },
}

/// Where the probe reads the devices from.
pub trait DeviceSource {
    /// Raw Input's device list.
    fn raw_devices(&self) -> Vec<RawDevice>;
    /// XInput's four slots: a pad there or not.
    fn xinput_slots(&self) -> [bool; 4];
    /// The session is a Remote Desktop one (its devices are the client's).
    fn remote_session(&self) -> bool;
}

/// A connected pad: its family (`playstation`, `xbox`) and a plain name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InputPadInfo {
    pub family: String,
    pub name: String,
}

/// What `list_input_devices` returns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InputDevices {
    pub pads: Vec<InputPadInfo>,
    pub keyboard: bool,
    pub mouse: bool,
    /// Devices are not visible over Remote Desktop.
    pub remote_desktop: bool,
    /// The family the Deck shows before any input is seen: a PlayStation
    /// pad's if one is there, else an Xbox pad's, else `pc`.
    pub likely_family: String,
    /// How the list was read.
    pub source: String,
}

/// The devices `raw`, XInput's slots `xinput` and the session's kind as
/// the Deck shows them.
pub fn classify(raw: &[RawDevice], xinput: [bool; 4], remote_desktop: bool) -> InputDevices {
    let pad = |family: &str, name: &str| InputPadInfo {
        family: family.into(),
        name: name.into(),
    };
    let mut playstation = Vec::new();
    let mut others = Vec::new();
    for device in raw {
        if let RawDevice::Hid {
            vendor,
            usage_page: GENERIC_DESKTOP,
            usage,
            ..
        } = *device
        {
            if !PAD_USAGES.contains(&usage) {
                continue;
            }
            match vendor {
                SONY_VENDOR => playstation.push(pad("playstation", "PlayStation controller")),
                MICROSOFT_VENDOR => others.push(pad("xbox", "Xbox controller")),
                _ => others.push(pad("xbox", "Controller")),
            }
        }
    }
    // An Xbox pad is in both lists (Raw Input's HID device and its XInput
    // slot): XInput's slots add only the pads Raw Input did not list.
    let xinput_pads = xinput.iter().filter(|&&connected| connected).count();
    while others.len() < xinput_pads {
        others.push(pad("xbox", "Xbox controller"));
    }
    let likely_family = if !playstation.is_empty() {
        "playstation"
    } else if !others.is_empty() {
        "xbox"
    } else {
        "pc"
    };
    let mut pads = playstation;
    pads.extend(others);
    pads.truncate(MAX_PADS);
    InputDevices {
        pads,
        keyboard: raw.contains(&RawDevice::Keyboard),
        mouse: raw.contains(&RawDevice::Mouse),
        remote_desktop,
        likely_family: likely_family.into(),
        source: "raw_input+xinput".into(),
    }
}

/// The devices `source` lists, classified.
pub fn list_input_devices_with(source: &dyn DeviceSource) -> InputDevices {
    classify(&source.raw_devices(), source.xinput_slots(), source.remote_session())
}

/// This PC's devices.
pub fn list_input_devices() -> InputDevices {
    list_input_devices_with(&SystemDevices)
}

/// The system's lists: Raw Input, XInput, the session's kind.
pub struct SystemDevices;

#[cfg(windows)]
impl DeviceSource for SystemDevices {
    fn raw_devices(&self) -> Vec<RawDevice> {
        use windows_sys::Win32::UI::Input::{
            GetRawInputDeviceList, RAWINPUTDEVICELIST, RIM_TYPEHID, RIM_TYPEKEYBOARD,
            RIM_TYPEMOUSE,
        };
        let entry = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
        // A device can come between the count and the list: asked again then.
        for _ in 0..3 {
            let mut count = 0u32;
            // SAFETY: a count query, no buffer.
            if unsafe { GetRawInputDeviceList(std::ptr::null_mut(), &mut count, entry) } == u32::MAX {
                return Vec::new();
            }
            let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
            // SAFETY: room for `count` entries of `entry` bytes.
            let got = unsafe { GetRawInputDeviceList(list.as_mut_ptr(), &mut count, entry) };
            if got == u32::MAX {
                continue;
            }
            list.truncate(got as usize);
            return list
                .iter()
                .filter_map(|d| match d.dwType {
                    RIM_TYPEMOUSE => Some(RawDevice::Mouse),
                    RIM_TYPEKEYBOARD => Some(RawDevice::Keyboard),
                    RIM_TYPEHID => hid_info(d.hDevice),
                    _ => None,
                })
                .collect();
        }
        Vec::new()
    }

    fn xinput_slots(&self) -> [bool; 4] {
        use windows_sys::Win32::UI::Input::XboxController::{
            XInputGetCapabilities, XINPUT_CAPABILITIES, XINPUT_FLAG_GAMEPAD,
        };
        std::array::from_fn(|slot| {
            let mut caps: XINPUT_CAPABILITIES = unsafe { std::mem::zeroed() };
            // SAFETY: room for the capabilities; an empty slot just fails.
            unsafe { XInputGetCapabilities(slot as u32, XINPUT_FLAG_GAMEPAD, &mut caps) == 0 }
        })
    }

    fn remote_session(&self) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};
        // SAFETY: a plain query.
        unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
    }
}

/// A HID device's vendor, product and usage from the system's device
/// list: `GetRawInputDeviceInfoW(RIDI_DEVICEINFO)` opens no handle.
#[cfg(windows)]
fn hid_info(device: windows_sys::Win32::Foundation::HANDLE) -> Option<RawDevice> {
    use windows_sys::Win32::UI::Input::{GetRawInputDeviceInfoW, RID_DEVICE_INFO, RIDI_DEVICEINFO, RIM_TYPEHID};
    let mut info = RID_DEVICE_INFO {
        cbSize: std::mem::size_of::<RID_DEVICE_INFO>() as u32,
        ..Default::default()
    };
    let mut size = info.cbSize;
    // SAFETY: a structure of `size` bytes with its size set, as the call asks.
    let got = unsafe {
        GetRawInputDeviceInfoW(
            device,
            RIDI_DEVICEINFO,
            (&mut info as *mut RID_DEVICE_INFO).cast(),
            &mut size,
        )
    };
    if got == u32::MAX || got == 0 || info.dwType != RIM_TYPEHID {
        return None;
    }
    // SAFETY: the HID member, as `dwType` says.
    let hid = unsafe { info.Anonymous.hid };
    Some(RawDevice::Hid {
        vendor: hid.dwVendorId,
        product: hid.dwProductId,
        usage_page: hid.usUsagePage,
        usage: hid.usUsage,
    })
}

#[cfg(not(windows))]
impl DeviceSource for SystemDevices {
    fn raw_devices(&self) -> Vec<RawDevice> {
        Vec::new()
    }
    fn xinput_slots(&self) -> [bool; 4] {
        [false; 4]
    }
    fn remote_session(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hid(vendor: u32, usage: u16) -> RawDevice {
        RawDevice::Hid { vendor, product: 0x1234, usage_page: GENERIC_DESKTOP, usage }
    }

    struct Fake {
        raw: Vec<RawDevice>,
        xinput: [bool; 4],
        remote: bool,
    }

    impl DeviceSource for Fake {
        fn raw_devices(&self) -> Vec<RawDevice> {
            self.raw.clone()
        }
        fn xinput_slots(&self) -> [bool; 4] {
            self.xinput
        }
        fn remote_session(&self) -> bool {
            self.remote
        }
    }

    fn families(d: &InputDevices) -> Vec<&str> {
        d.pads.iter().map(|p| p.family.as_str()).collect()
    }

    #[test]
    fn a_sony_gamepad_is_a_playstation_pad_named_by_family_only() {
        let d = classify(&[hid(SONY_VENDOR, 0x05), RawDevice::Keyboard, RawDevice::Mouse], [false; 4], false);
        assert_eq!(
            d.pads,
            vec![InputPadInfo { family: "playstation".into(), name: "PlayStation controller".into() }]
        );
        assert!(d.keyboard && d.mouse && !d.remote_desktop);
        assert_eq!(d.likely_family, "playstation");
        assert_eq!(d.source, "raw_input+xinput");
    }

    #[test]
    fn an_xbox_pad_seen_by_raw_input_and_xinput_is_listed_once() {
        let d = classify(&[hid(MICROSOFT_VENDOR, 0x05)], [true, false, false, false], false);
        assert_eq!(d.pads, vec![InputPadInfo { family: "xbox".into(), name: "Xbox controller".into() }]);
        assert_eq!(d.likely_family, "xbox");
    }

    #[test]
    fn an_xinput_pad_raw_input_does_not_list_is_still_an_xbox_pad() {
        let d = classify(&[], [false, true, false, true], false);
        assert_eq!(families(&d), ["xbox", "xbox"]);
        assert!(d.pads.iter().all(|p| p.name == "Xbox controller"));
    }

    #[test]
    fn a_generic_joystick_or_multi_axis_pad_gets_the_xbox_prompts() {
        let d = classify(&[hid(0x1234, 0x04), hid(0x2345, 0x08)], [false; 4], false);
        assert_eq!(families(&d), ["xbox", "xbox"]);
        assert!(d.pads.iter().all(|p| p.name == "Controller"));
    }

    #[test]
    fn a_playstation_pad_beside_an_xbox_pad_is_the_likely_family() {
        let d = classify(&[hid(MICROSOFT_VENDOR, 0x05), hid(SONY_VENDOR, 0x05)], [true, false, false, false], false);
        assert_eq!(families(&d), ["playstation", "xbox"]);
        assert_eq!(d.likely_family, "playstation");
    }

    #[test]
    fn keyboards_mice_and_other_hid_devices_are_not_pads() {
        let other = RawDevice::Hid { vendor: SONY_VENDOR, product: 1, usage_page: 0x0C, usage: 0x01 };
        let sony_mouse_usage = hid(SONY_VENDOR, 0x02);
        let d = classify(&[RawDevice::Keyboard, RawDevice::Mouse, other, sony_mouse_usage], [false; 4], false);
        assert!(d.pads.is_empty());
        assert!(d.keyboard && d.mouse);
        assert_eq!(d.likely_family, "pc");
    }

    #[test]
    fn nothing_visible_over_remote_desktop_is_said() {
        let source = Fake { raw: Vec::new(), xinput: [false; 4], remote: true };
        let d = list_input_devices_with(&source);
        assert!(d.pads.is_empty() && !d.keyboard && !d.mouse);
        assert!(d.remote_desktop);
        assert_eq!(d.likely_family, "pc");
    }

    #[test]
    fn the_list_is_capped() {
        let raw: Vec<RawDevice> = (0..20).map(|_| hid(SONY_VENDOR, 0x05)).collect();
        assert_eq!(classify(&raw, [true; 4], false).pads.len(), MAX_PADS);
    }

    /// The real lists on the PC that runs it (no device is opened): run by
    /// hand with `cargo test -- --ignored --nocapture probe_this_pc`.
    #[test]
    #[ignore = "reads this PC's devices"]
    fn probe_this_pc() {
        let d = list_input_devices();
        println!("{d:?}");
        assert_eq!(d.source, "raw_input+xinput");
    }

    #[test]
    fn the_probe_reads_through_its_source() {
        let source = Fake { raw: vec![hid(SONY_VENDOR, 0x05), RawDevice::Mouse], xinput: [false; 4], remote: false };
        let d = list_input_devices_with(&source);
        assert_eq!(families(&d), ["playstation"]);
        assert!(d.mouse && !d.keyboard);
    }
}
