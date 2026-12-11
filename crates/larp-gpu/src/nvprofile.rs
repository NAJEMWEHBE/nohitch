//! The NVIDIA driver's shader heap setting for this program, written by
//! the program itself.
//!
//! NVIDIA's Windows driver keeps settings per application in profiles (its
//! driver settings database, by the program's file name) and applies a
//! process's profile to it. Setting [`SETTING`] is not in NVAPI's header;
//! with bit [`BIT`] the driver's heap for shaders is larger, and without it
//! the title under the layer is reported to crash on that driver. Until now
//! each user set it by hand with NVIDIA Profile Inspector (a profile, the
//! setting, the program added to it). Those steps are made here through
//! NVAPI's driver settings calls, before the host device is made:
//!
//! - The profile is the one the driver has for this program's path
//!   (`NvAPI_DRS_FindApplicationByName`): one a user made by hand is kept
//!   and used. With none, the program's file name is put into a profile of
//!   our own ([`PROFILE`]), made if it is not there, so a renamed program
//!   gets its own entry in the same profile.
//! - The bit is added to the value the profile has, and the database is
//!   saved only when the profile or the value changed: every start after
//!   the first reads and writes nothing more.
//! - The change is the user's driver configuration: it stays when the
//!   program is gone, and is undone by deleting the profile (Profile
//!   Inspector, or the driver's own settings program).
//!
//! - Writing the database needs administrator rights: NVAPI refuses
//!   `NvAPI_DRS_SetSetting` to a user without them with
//!   `NVAPI_INVALID_USER_PRIVILEGE` (-137, `nvapi_lite_common.h`), and the
//!   game is not started as administrator. So the steps are also the
//!   command `larp nvprofile` ([`command`]), whose exit code says whether
//!   it needs those rights; the Windows package's `configure.cmd` runs it
//!   as the user and, where it says so, again as administrator (one prompt
//!   of Windows'), before the game is ever started. At each start the game
//!   takes the same steps ([`apply`]): with the setting there they read and
//!   write nothing.
//!
//! Not known: whether a write takes effect in the process that made it
//! (the driver may have read the profile already), so the line of a write
//! says that the next start has it for certain. Nothing is done under Wine,
//! whose driver has no such database, nor where the driver is not NVIDIA's.

use std::ffi::c_void;

/// NVAPI's driver settings functions, by their numbers for
/// `nvapi_QueryInterface` (`nvapi_interface.h`).
const CREATE_SESSION: u32 = 0x0694_D52E;
const DESTROY_SESSION: u32 = 0xDAD9_CFF8;
const LOAD_SETTINGS: u32 = 0x375D_BD6B;
const SAVE_SETTINGS: u32 = 0xFCBC_7E14;
const CREATE_PROFILE: u32 = 0xCC17_6068;
const FIND_PROFILE_BY_NAME: u32 = 0x7E4A_9A0B;
const CREATE_APPLICATION: u32 = 0x4347_A9DE;
const FIND_APPLICATION_BY_NAME: u32 = 0xEEE5_66B2;
const SET_SETTING: u32 = 0x577D_D202;
const GET_SETTING: u32 = 0x73BF_8338;

/// The setting and the bit of its value that is set.
const SETTING: u32 = 0x001A_BC0F;
const BIT: u32 = 0x4000_0000;
/// `PS_TEXFILTER_NO_NEG_LODBIAS_ID` (`NvApiDriverSettings.h`): 0 = Allow
/// negative texture LOD bias, 1 = Clamp to 0.0.
const NEG_LOD_BIAS_SETTING: u32 = 0x0019_BB68;
const NEG_LOD_BIAS_ALLOW: u32 = 0;

/// Decides whether [`NEG_LOD_BIAS_SETTING`] needs to be written to Allow (`0`)
/// from an `NvAPI_DRS_GetSetting` result.
fn needs_neg_lod_bias_write(status: i32, kind: u32, current: u32) -> Result<bool, Refused> {
    match status {
        0 if kind == 0 => Ok(current != NEG_LOD_BIAS_ALLOW),
        0 => Err(format!("the negative LOD bias setting is of type {kind}, not a DWORD").into()),
        SETTING_NOT_FOUND => Ok(true),
        _ => Err(Refused {
            why: format!("NvAPI_DRS_GetSetting({NEG_LOD_BIAS_SETTING:#010x}): status {status}"),
            status,
        }),
    }
}

/// The profile a program with none is put into.
const PROFILE: &str = "larp";

/// `NvAPI_Status` values with a meaning here.
const SETTING_NOT_FOUND: i32 = -160;
const PROFILE_NOT_FOUND: i32 = -163;
const EXECUTABLE_NOT_FOUND: i32 = -166;
const INVALID_USER_PRIVILEGE: i32 = -137;

/// `NvAPI_UnicodeString`.
type Text = [u16; 2048];

/// `NVDRS_PROFILE_V1`.
#[repr(C)]
struct Profile {
    version: u32,
    name: Text,
    gpu_support: u32,
    is_predefined: u32,
    applications: u32,
    settings: u32,
}

/// `NVDRS_APPLICATION_V1`.
#[repr(C)]
struct Application {
    version: u32,
    is_predefined: u32,
    name: Text,
    friendly_name: Text,
    launcher: Text,
}

/// A value of `NVDRS_SETTING_V1`: a union whose largest member is the
/// binary one (a length and 4096 bytes), packed to 4; a DWORD is its first
/// four bytes.
#[repr(C)]
struct Value {
    dword: u32,
    rest: [u8; 4096],
}

/// `NVDRS_SETTING_V1` (packed to 4, which these fields are without it).
#[repr(C)]
struct Setting {
    version: u32,
    name: Text,
    id: u32,
    /// `NVDRS_SETTING_TYPE`: 0 is a DWORD.
    kind: u32,
    location: u32,
    is_current_predefined: u32,
    is_predefined_valid: u32,
    predefined: Value,
    current: Value,
}

const _: () = assert!(
    size_of::<Profile>() == 4116 && size_of::<Application>() == 12296 && size_of::<Setting>() == 12320
);

type Handle = *mut c_void;

/// The functions, each with its signature from NVAPI's header.
struct Api {
    create_session: unsafe extern "C" fn(*mut Handle) -> i32,
    destroy_session: unsafe extern "C" fn(Handle) -> i32,
    load_settings: unsafe extern "C" fn(Handle) -> i32,
    save_settings: unsafe extern "C" fn(Handle) -> i32,
    create_profile: unsafe extern "C" fn(Handle, *mut Profile, *mut Handle) -> i32,
    find_profile_by_name: unsafe extern "C" fn(Handle, *mut u16, *mut Handle) -> i32,
    create_application: unsafe extern "C" fn(Handle, Handle, *mut Application) -> i32,
    find_application_by_name: unsafe extern "C" fn(Handle, *mut u16, *mut Handle, *mut Application) -> i32,
    set_setting: unsafe extern "C" fn(Handle, Handle, *mut Setting) -> i32,
    get_setting: unsafe extern "C" fn(Handle, Handle, u32, *mut Setting) -> i32,
}

/// A session of the settings database, ended when dropped.
struct Session<'a> {
    api: &'a Api,
    handle: Handle,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        // SAFETY: the session this made.
        unsafe { (self.api.destroy_session)(self.handle) };
    }
}

/// What [`write`] found or did.
pub struct Done {
    /// The program was in no profile and was put into [`PROFILE`].
    pub added: bool,
    /// The setting's value in the profile before, and now.
    pub before: u32,
    pub now: u32,
    /// Whether `PS_TEXFILTER_NO_NEG_LODBIAS_ID` was written to Allow (`0`).
    pub neg_lod_bias_written: bool,
    /// Whether `PS_TEXFILTER_NO_NEG_LODBIAS_ID` is confirmed Allow (`0`) now
    /// (already Allow or just written). `false` if the best-effort step failed.
    pub neg_lod_bias_allowed: bool,
}

/// Why [`write`] did not finish: the step, and NVAPI's status where a call
/// refused (0 otherwise).
#[derive(Debug)]
struct Refused {
    why: String,
    status: i32,
}

impl From<String> for Refused {
    fn from(why: String) -> Self {
        Self { why, status: 0 }
    }
}

impl From<&str> for Refused {
    fn from(why: &str) -> Self {
        why.to_owned().into()
    }
}

/// `text` as NVAPI takes a string; `None` if it does not fit.
fn text(text: &str) -> Option<Box<Text>> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut out: Box<Text> = Box::new([0; 2048]);
    // One unit at least stays the terminator.
    out.get_mut(..units.len()).filter(|_| units.len() < 2048)?.copy_from_slice(&units);
    Some(out)
}

/// A structure of NVAPI's, zeroed.
fn zeroed<T>() -> Box<T> {
    // SAFETY: called for the structures above, plain integers throughout.
    Box::new(unsafe { std::mem::zeroed() })
}

/// The functions; `Err` where NVAPI or its driver is not there.
fn load() -> Result<Api, String> {
    let query = crate::reflex::interface()?;
    let find = |id: u32, name: &str| {
        // SAFETY: NVAPI's one export, which takes a function's number and
        // returns the function or null.
        let f = unsafe { query(id) };
        if f.is_null() { Err(format!("NVAPI has no {name}")) } else { Ok(f) }
    };
    // SAFETY: each is NVAPI's function of that number, with its signature
    // from NVAPI's header.
    let api = unsafe {
        Api {
            create_session: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut Handle) -> i32>(find(
                CREATE_SESSION,
                "NvAPI_DRS_CreateSession",
            )?),
            destroy_session: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle) -> i32>(find(
                DESTROY_SESSION,
                "NvAPI_DRS_DestroySession",
            )?),
            load_settings: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle) -> i32>(find(
                LOAD_SETTINGS,
                "NvAPI_DRS_LoadSettings",
            )?),
            save_settings: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle) -> i32>(find(
                SAVE_SETTINGS,
                "NvAPI_DRS_SaveSettings",
            )?),
            create_profile: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(Handle, *mut Profile, *mut Handle) -> i32,
            >(find(CREATE_PROFILE, "NvAPI_DRS_CreateProfile")?),
            find_profile_by_name: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(Handle, *mut u16, *mut Handle) -> i32,
            >(find(FIND_PROFILE_BY_NAME, "NvAPI_DRS_FindProfileByName")?),
            create_application: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(Handle, Handle, *mut Application) -> i32,
            >(find(CREATE_APPLICATION, "NvAPI_DRS_CreateApplication")?),
            find_application_by_name: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(Handle, *mut u16, *mut Handle, *mut Application) -> i32,
            >(find(FIND_APPLICATION_BY_NAME, "NvAPI_DRS_FindApplicationByName")?),
            set_setting: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle, Handle, *mut Setting) -> i32>(
                find(SET_SETTING, "NvAPI_DRS_SetSetting")?,
            ),
            get_setting: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(Handle, Handle, u32, *mut Setting) -> i32,
            >(find(GET_SETTING, "NvAPI_DRS_GetSetting")?),
        }
    };
    Ok(api)
}

/// `Ok` for status 0, else the call and its status.
fn ok(status: i32, call: &str) -> Result<(), Refused> {
    if status == 0 { Ok(()) } else { Err(Refused { why: format!("{call}: status {status}"), status }) }
}

/// Has the bit in the setting of this program's profile (the module's
/// comment), through `api`.
fn write(api: &Api) -> Result<Done, Refused> {
    let path = std::env::current_exe().map_err(|e| format!("the program's path: {e}"))?;
    let file = path.file_name().and_then(|n| n.to_str()).ok_or("the program's file name is not text")?;
    let mut full = path.to_str().and_then(text).ok_or("the program's path does not fit an NVAPI string")?;
    let name = text(file).ok_or("the program's file name does not fit an NVAPI string")?;

    let mut handle: Handle = std::ptr::null_mut();
    // SAFETY: an out pointer for the session's handle.
    ok(unsafe { (api.create_session)(&mut handle) }, "NvAPI_DRS_CreateSession")?;
    let session = Session { api, handle };
    // SAFETY: the session.
    ok(unsafe { (api.load_settings)(session.handle) }, "NvAPI_DRS_LoadSettings")?;

    // The profile the driver has for this program, else ours with the
    // program put into it.
    let mut profile: Handle = std::ptr::null_mut();
    let mut application = zeroed::<Application>();
    application.version = crate::reflex::version::<Application>();
    // SAFETY: the session, a terminated string of NVAPI's length, and out
    // pointers for the profile and the application's record.
    let found =
        unsafe { (api.find_application_by_name)(session.handle, full.as_mut_ptr(), &mut profile, &mut *application) };
    let added = found == EXECUTABLE_NOT_FOUND;
    if added {
        let mut ours = text(PROFILE).expect("a short name");
        // SAFETY: the session, a terminated string and an out pointer.
        let status = unsafe { (api.find_profile_by_name)(session.handle, ours.as_mut_ptr(), &mut profile) };
        if status == PROFILE_NOT_FOUND {
            let mut made = zeroed::<Profile>();
            made.version = crate::reflex::version::<Profile>();
            made.name = *ours;
            // SAFETY: the session, the profile's description and an out pointer.
            ok(unsafe { (api.create_profile)(session.handle, &mut *made, &mut profile) }, "NvAPI_DRS_CreateProfile")?;
        } else {
            ok(status, "NvAPI_DRS_FindProfileByName")?;
        }
        let mut application = zeroed::<Application>();
        application.version = crate::reflex::version::<Application>();
        application.name = *name;
        // SAFETY: the session, the profile and the application's record.
        ok(
            unsafe { (api.create_application)(session.handle, profile, &mut *application) },
            "NvAPI_DRS_CreateApplication",
        )?;
    } else {
        ok(found, "NvAPI_DRS_FindApplicationByName")?;
    }

    let mut setting = zeroed::<Setting>();
    setting.version = crate::reflex::version::<Setting>();
    // SAFETY: the session, the profile and an out structure.
    let status = unsafe { (api.get_setting)(session.handle, profile, SETTING, &mut *setting) };
    let before = match status {
        0 if setting.kind == 0 => setting.current.dword,
        0 => return Err(format!("the setting is of type {}, not a DWORD", setting.kind).into()),
        SETTING_NOT_FOUND => 0,
        _ => return Err(Refused { why: format!("NvAPI_DRS_GetSetting: status {status}"), status }),
    };
    let now = before | BIT;
    if now != before {
        let mut setting = zeroed::<Setting>();
        setting.version = crate::reflex::version::<Setting>();
        setting.id = SETTING;
        setting.current.dword = now;
        // SAFETY: the session, the profile and the setting.
        ok(unsafe { (api.set_setting)(session.handle, profile, &mut *setting) }, "NvAPI_DRS_SetSetting")?;
    }

    // Ensure negative texture LOD bias is allowed (not clamped to 0.0 by the driver),
    // as required by NVIDIA DLSS Programming Guide §3.5. Best-effort: a read or write
    // failure here must not skip SaveSettings for the shader-heap bit or turn an
    // already-set profile into Refused.
    let mut neg_setting = zeroed::<Setting>();
    neg_setting.version = crate::reflex::version::<Setting>();
    // SAFETY: the session, the profile and an out structure.
    let neg_status = unsafe { (api.get_setting)(session.handle, profile, NEG_LOD_BIAS_SETTING, &mut *neg_setting) };
    let (neg_lod_bias_written, neg_lod_bias_allowed) =
        match needs_neg_lod_bias_write(neg_status, neg_setting.kind, neg_setting.current.dword) {
            Ok(false) => (false, true),
            Ok(true) => {
                let mut setting = zeroed::<Setting>();
                setting.version = crate::reflex::version::<Setting>();
                setting.id = NEG_LOD_BIAS_SETTING;
                setting.current.dword = NEG_LOD_BIAS_ALLOW;
                // SAFETY: the session, the profile and the setting.
                match ok(
                    unsafe { (api.set_setting)(session.handle, profile, &mut *setting) },
                    "NvAPI_DRS_SetSetting(negative LOD bias)",
                ) {
                    Ok(()) => (true, true),
                    Err(e) => {
                        tracing::warn!(
                            setting = format_args!("{NEG_LOD_BIAS_SETTING:#010x}"),
                            why = %e.why,
                            "NVIDIA driver profile: negative LOD bias setting could not be written; keeping shader heap setting"
                        );
                        (false, false)
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    setting = format_args!("{NEG_LOD_BIAS_SETTING:#010x}"),
                    why = %e.why,
                    "NVIDIA driver profile: negative LOD bias setting could not be read; keeping shader heap setting"
                );
                (false, false)
            }
        };

    let (mut neg_lod_bias_written, mut neg_lod_bias_allowed) = (neg_lod_bias_written, neg_lod_bias_allowed);
    if added || now != before {
        // SAFETY: the session.
        ok(unsafe { (api.save_settings)(session.handle) }, "NvAPI_DRS_SaveSettings")?;
    } else if neg_lod_bias_written {
        // Only the best-effort LOD bias setting changed: a refused save must not
        // turn an already-set shader heap profile into Refused.
        // SAFETY: the session.
        if let Err(e) = ok(unsafe { (api.save_settings)(session.handle) }, "NvAPI_DRS_SaveSettings") {
            tracing::warn!(
                setting = format_args!("{NEG_LOD_BIAS_SETTING:#010x}"),
                why = %e.why,
                "NVIDIA driver profile: negative LOD bias setting could not be saved; keeping shader heap setting"
            );
            neg_lod_bias_written = false;
            neg_lod_bias_allowed = false;
        }
    }
    Ok(Done {
        added,
        before,
        now,
        neg_lod_bias_written,
        neg_lod_bias_allowed,
    })
}

/// What [`ensure`] found or did.
pub enum Outcome {
    /// No NVAPI driver settings here (Wine, another card's driver): why.
    NotHere(String),
    /// The bit was in the profile already: the setting's value.
    Set(u32),
    /// The bit was written.
    Written(Done),
    /// A step failed: why, and whether it was refused for want of
    /// administrator rights.
    Refused { why: String, needs_administrator: bool },
}

fn detail_from(result: Result<Done, Refused>) -> EnsureDetail {
    match result {
        Ok(Done {
            added: false,
            before,
            now,
            neg_lod_bias_written: false,
            neg_lod_bias_allowed,
        }) if before == now => EnsureDetail::Set { value: now, neg_lod_bias_allowed },
        Ok(done) => EnsureDetail::Written(done),
        Err(Refused { why, status }) => EnsureDetail::Refused {
            why,
            needs_administrator: status == INVALID_USER_PRIVILEGE,
        },
    }
}

fn outcome_from(detail: EnsureDetail) -> Outcome {
    match detail {
        EnsureDetail::NotHere(why) => Outcome::NotHere(why),
        EnsureDetail::Set { value, .. } => Outcome::Set(value),
        EnsureDetail::Written(done) => Outcome::Written(done),
        EnsureDetail::Refused { why, needs_administrator } => Outcome::Refused { why, needs_administrator },
    }
}

enum EnsureDetail {
    NotHere(String),
    Set { value: u32, neg_lod_bias_allowed: bool },
    Written(Done),
    Refused { why: String, needs_administrator: bool },
}

fn ensure_detail() -> EnsureDetail {
    if crate::host::on_wine() {
        return EnsureDetail::NotHere("under Wine, whose driver has no settings database".to_owned());
    }
    let api = match load() {
        Ok(api) => api,
        Err(why) => return EnsureDetail::NotHere(why),
    };
    detail_from(write(&api))
}

/// Has the bit in this program's profile (the module's comment), saying
/// what was found or done.
pub fn ensure() -> Outcome {
    outcome_from(ensure_detail())
}

/// Before the host device is made: the setting is in this program's driver
/// profile from here on (the module's comment). What was found or done is
/// said in one line; a failure leaves the steps to the user.
pub(crate) fn apply() {
    let setting = format_args!("{SETTING:#010x}");
    match ensure_detail() {
        EnsureDetail::NotHere(why) => tracing::debug!(why, "NVIDIA driver profile: nothing set, no NVAPI driver settings here"),
        EnsureDetail::Set { value: now, neg_lod_bias_allowed } => {
            let neg_lod_bias = if neg_lod_bias_allowed { "allow" } else { "unchanged" };
            tracing::info!(
                %setting,
                value = format_args!("{now:#010x}"),
                neg_lod_bias,
                "NVIDIA driver profile: shader heap setting is set"
            );
        }
        EnsureDetail::Written(Done {
            added,
            before,
            now,
            neg_lod_bias_written,
            ..
        }) => tracing::info!(
            %setting,
            before = format_args!("{before:#010x}"),
            now = format_args!("{now:#010x}"),
            neg_lod_bias_written,
            program_added_to_profile = added.then_some(PROFILE),
            "NVIDIA driver profile: driver settings were written for this program; the driver may have read \
             the profile before this, the next start has them for certain"
        ),
        EnsureDetail::Refused { why, needs_administrator: true } => tracing::warn!(
            %setting,
            bit = format_args!("{BIT:#010x}"),
            why,
            "NVIDIA driver profile: the shader heap setting is not set, and writing it needs administrator rights: \
             run `larp nvprofile` as administrator once (the package's configure.cmd does, with one prompt), or set \
             it by hand in this program's profile (NVIDIA Profile Inspector)"
        ),
        EnsureDetail::Refused { why, needs_administrator: false } => tracing::warn!(
            %setting,
            bit = format_args!("{BIT:#010x}"),
            why,
            "NVIDIA driver profile: the shader heap setting could not be written; set it by hand in this program's \
             profile (NVIDIA Profile Inspector)"
        ),
    }
}

/// `larp nvprofile`: [`ensure`], said in one line on standard output. The
/// exit code: 0 the setting is set (now or before), 1 a step failed, 2 the
/// write needs administrator rights, 3 nothing to do here (no NVIDIA
/// driver settings).
pub fn command() -> i32 {
    let path = std::env::current_exe().map_or_else(|_| "this program".to_owned(), |p| p.display().to_string());
    match ensure_detail() {
        EnsureDetail::NotHere(why) => {
            println!("NVIDIA driver profile: nothing to set here ({why})");
            3
        }
        EnsureDetail::Set { value: now, neg_lod_bias_allowed } => {
            if neg_lod_bias_allowed {
                println!(
                    "NVIDIA driver profile: shader heap ({SETTING:#010x} = {now:#010x}) and negative LOD bias ({NEG_LOD_BIAS_SETTING:#010x} = Allow) are set for {path}"
                );
            } else {
                println!(
                    "NVIDIA driver profile: shader heap ({SETTING:#010x} = {now:#010x}) is set for {path} (negative LOD bias check skipped)"
                );
            }
            0
        }
        EnsureDetail::Written(Done {
            added,
            before,
            now,
            neg_lod_bias_written,
            ..
        }) => {
            let profile = if added { format!(" in profile \"{PROFILE}\", the program added to it") } else { String::new() };
            let neg = if neg_lod_bias_written {
                format!(", negative LOD bias {NEG_LOD_BIAS_SETTING:#010x} -> Allow")
            } else {
                String::new()
            };
            println!(
                "NVIDIA driver profile: driver settings written for {path}{profile} ({SETTING:#010x}: \
                 {before:#010x} -> {now:#010x}{neg})"
            );
            0
        }
        EnsureDetail::Refused { why, needs_administrator } => {
            if needs_administrator {
                println!("NVIDIA driver profile: writing the shader heap setting needs administrator rights ({why})");
                2
            } else {
                println!("NVIDIA driver profile: the shader heap setting could not be written ({why})");
                1
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicI32, AtomicU32, Ordering::SeqCst};

    static FAKE_LOCK: Mutex<()> = Mutex::new(());
    static FAKE_HEAP_STATUS: AtomicI32 = AtomicI32::new(0);
    static FAKE_HEAP_VALUE: AtomicU32 = AtomicU32::new(0);
    static FAKE_NEG_GET_STATUS: AtomicI32 = AtomicI32::new(0);
    static FAKE_NEG_GET_VALUE: AtomicU32 = AtomicU32::new(0);
    static FAKE_NEG_SET_STATUS: AtomicI32 = AtomicI32::new(0);
    static FAKE_SAVE_COUNT: AtomicU32 = AtomicU32::new(0);
    static FAKE_SAVE_STATUS: AtomicI32 = AtomicI32::new(0);

    unsafe extern "C" fn fake_create_session(out: *mut Handle) -> i32 {
        unsafe { *out = std::ptr::dangling_mut::<c_void>() };
        0
    }
    unsafe extern "C" fn fake_destroy_session(_h: Handle) -> i32 {
        0
    }
    unsafe extern "C" fn fake_load_settings(_h: Handle) -> i32 {
        0
    }
    unsafe extern "C" fn fake_save_settings(_h: Handle) -> i32 {
        FAKE_SAVE_COUNT.fetch_add(1, SeqCst);
        FAKE_SAVE_STATUS.load(SeqCst)
    }
    unsafe extern "C" fn fake_create_profile(_h: Handle, _p: *mut Profile, out: *mut Handle) -> i32 {
        unsafe { *out = std::ptr::dangling_mut::<c_void>() };
        0
    }
    unsafe extern "C" fn fake_find_profile(_h: Handle, _n: *mut u16, out: *mut Handle) -> i32 {
        unsafe { *out = std::ptr::dangling_mut::<c_void>() };
        0
    }
    unsafe extern "C" fn fake_create_app(_h: Handle, _p: Handle, _a: *mut Application) -> i32 {
        0
    }
    unsafe extern "C" fn fake_find_app(_h: Handle, _n: *mut u16, out: *mut Handle, _a: *mut Application) -> i32 {
        unsafe { *out = std::ptr::dangling_mut::<c_void>() };
        0
    }
    unsafe extern "C" fn fake_get_setting(_h: Handle, _p: Handle, id: u32, out: *mut Setting) -> i32 {
        let s = unsafe { &mut *out };
        s.kind = 0;
        if id == SETTING {
            s.current.dword = FAKE_HEAP_VALUE.load(SeqCst);
            FAKE_HEAP_STATUS.load(SeqCst)
        } else if id == NEG_LOD_BIAS_SETTING {
            s.current.dword = FAKE_NEG_GET_VALUE.load(SeqCst);
            FAKE_NEG_GET_STATUS.load(SeqCst)
        } else {
            SETTING_NOT_FOUND
        }
    }
    unsafe extern "C" fn fake_set_setting(_h: Handle, _p: Handle, s: *mut Setting) -> i32 {
        let id = unsafe { (*s).id };
        if id == NEG_LOD_BIAS_SETTING {
            FAKE_NEG_SET_STATUS.load(SeqCst)
        } else {
            0
        }
    }

    fn fake_api() -> Api {
        Api {
            create_session: fake_create_session,
            destroy_session: fake_destroy_session,
            load_settings: fake_load_settings,
            save_settings: fake_save_settings,
            create_profile: fake_create_profile,
            find_profile_by_name: fake_find_profile,
            create_application: fake_create_app,
            find_application_by_name: fake_find_app,
            set_setting: fake_set_setting,
            get_setting: fake_get_setting,
        }
    }

    #[test]
    fn neg_lod_bias_setting_needs_write_when_missing_or_clamped() {
        assert_eq!(NEG_LOD_BIAS_SETTING, 0x0019_BB68);
        assert_eq!(NEG_LOD_BIAS_ALLOW, 0);
        // Missing in application profile -> write Allow (0) so global Clamp cannot override.
        assert!(needs_neg_lod_bias_write(SETTING_NOT_FOUND, 0, 0).unwrap());
        // Explicitly set to Clamp (1) -> write Allow (0).
        assert!(needs_neg_lod_bias_write(0, 0, 1).unwrap());
        // Already Allow (0) -> no write needed.
        assert!(!needs_neg_lod_bias_write(0, 0, 0).unwrap());
        // Non-DWORD type or unexpected NVAPI error -> Err.
        assert!(needs_neg_lod_bias_write(0, 1, 0).is_err());
        assert!(needs_neg_lod_bias_write(-1, 0, 0).is_err());
    }

    #[test]
    fn neg_lod_bias_failure_is_best_effort_and_preserves_shader_heap_save_and_set_outcome() {
        let _guard = FAKE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let api = fake_api();

        // Case 1: shader heap bit was missing and written, then GetSetting(NEG_LOD_BIAS) fails.
        // SaveSettings must still run so the shader heap bit is not lost.
        FAKE_HEAP_STATUS.store(SETTING_NOT_FOUND, SeqCst);
        FAKE_HEAP_VALUE.store(0, SeqCst);
        FAKE_NEG_GET_STATUS.store(-1, SeqCst);
        FAKE_NEG_GET_VALUE.store(0, SeqCst);
        FAKE_NEG_SET_STATUS.store(0, SeqCst);
        FAKE_SAVE_COUNT.store(0, SeqCst);

        let done = write(&api).expect("neg LOD bias read failure must not abort shader heap write");
        assert_eq!(done.before, 0);
        assert_eq!(done.now, BIT);
        assert!(!done.neg_lod_bias_written);
        assert_eq!(FAKE_SAVE_COUNT.load(SeqCst), 1, "SaveSettings must still be called");

        // Case 2: shader heap bit was missing and written, then SetSetting(NEG_LOD_BIAS) fails.
        FAKE_HEAP_STATUS.store(SETTING_NOT_FOUND, SeqCst);
        FAKE_NEG_GET_STATUS.store(SETTING_NOT_FOUND, SeqCst);
        FAKE_NEG_SET_STATUS.store(INVALID_USER_PRIVILEGE, SeqCst);
        FAKE_SAVE_COUNT.store(0, SeqCst);

        let done = write(&api).expect("neg LOD bias write failure must not abort shader heap write");
        assert_eq!(done.now, BIT);
        assert!(!done.neg_lod_bias_written);
        assert_eq!(FAKE_SAVE_COUNT.load(SeqCst), 1, "SaveSettings must still be called");

        // Case 3: shader heap bit is ALREADY set, and SetSetting(NEG_LOD_BIAS) fails (e.g. non-admin).
        // Must NOT turn Outcome::Set into Outcome::Refused, and must not call SaveSettings.
        FAKE_HEAP_STATUS.store(0, SeqCst);
        FAKE_HEAP_VALUE.store(BIT, SeqCst);
        FAKE_NEG_GET_STATUS.store(SETTING_NOT_FOUND, SeqCst);
        FAKE_NEG_SET_STATUS.store(INVALID_USER_PRIVILEGE, SeqCst);
        FAKE_SAVE_COUNT.store(0, SeqCst);

        let outcome = outcome_from(detail_from(write(&api)));
        assert!(matches!(outcome, Outcome::Set(v) if v == BIT), "already-set profile must stay Outcome::Set");
        assert_eq!(FAKE_SAVE_COUNT.load(SeqCst), 0);

        // Case 4: shader heap bit is ALREADY set, and GetSetting(NEG_LOD_BIAS) returns an error.
        FAKE_NEG_GET_STATUS.store(-1, SeqCst);
        FAKE_SAVE_COUNT.store(0, SeqCst);
        let outcome = outcome_from(detail_from(write(&api)));
        assert!(matches!(outcome, Outcome::Set(v) if v == BIT), "neg LOD bias read failure must keep Outcome::Set");
        assert_eq!(FAKE_SAVE_COUNT.load(SeqCst), 0);
    }

    #[test]
    fn save_failure_when_only_neg_lod_bias_changed_keeps_an_already_set_profile_set() {
        let _guard = FAKE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let api = fake_api();

        // The shader heap bit is already set; only the negative LOD bias setting is
        // written, and SaveSettings is refused (no administrator rights).
        FAKE_HEAP_STATUS.store(0, SeqCst);
        FAKE_HEAP_VALUE.store(BIT, SeqCst);
        FAKE_NEG_GET_STATUS.store(SETTING_NOT_FOUND, SeqCst);
        FAKE_NEG_GET_VALUE.store(0, SeqCst);
        FAKE_NEG_SET_STATUS.store(0, SeqCst);
        FAKE_SAVE_STATUS.store(INVALID_USER_PRIVILEGE, SeqCst);
        FAKE_SAVE_COUNT.store(0, SeqCst);

        let outcome = outcome_from(detail_from(write(&api)));
        FAKE_SAVE_STATUS.store(0, SeqCst);
        assert_eq!(FAKE_SAVE_COUNT.load(SeqCst), 1, "SaveSettings is tried once");
        assert!(
            matches!(outcome, Outcome::Set(v) if v == BIT),
            "a refused save of the best-effort LOD bias setting must keep Outcome::Set"
        );

        // When the shader heap bit itself changed, a refused save is still Refused.
        FAKE_HEAP_STATUS.store(SETTING_NOT_FOUND, SeqCst);
        FAKE_HEAP_VALUE.store(0, SeqCst);
        FAKE_SAVE_STATUS.store(INVALID_USER_PRIVILEGE, SeqCst);
        let outcome = outcome_from(detail_from(write(&api)));
        FAKE_SAVE_STATUS.store(0, SeqCst);
        assert!(matches!(outcome, Outcome::Refused { needs_administrator: true, .. }));
    }
}
