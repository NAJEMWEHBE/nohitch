//! Host-side audio controls: per-process Windows Core Audio session volume and
//! unfocused-mute control, live `audio.ini` reload, `LARP_AUDIO_MODE` parser,
//! and opt-in `xaudio2_9.dll` output device routing via a 13-slot COM vtable
//! shim.
//!
//! Default-OFF invariant: when none of `LARP_AUDIO_VOLUME`,
//! `LARP_AUDIO_MUTE_UNFOCUSED`, `LARP_AUDIO_DEVICE`, `LARP_AUDIO_REVERB_DSP` is
//! set and neither `audio.ini` nor `audio-muted.flag` exists in the state
//! directory, no background thread starts, COM is never initialized, and
//! `xaudio2_9.dll` is not hooked.
#![allow(non_snake_case)]

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Once, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    ISimpleAudioVolume, MMDeviceEnumerator, eRender,
};
use windows::Win32::Media::Audio::XAudio2::IXAudio2;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::core::{GUID, IUnknown, Interface, PWSTR};

use super::super::dsp;
use super::super::xgameruntime::{HRESULT, S_OK};

pub(super) const ENV_VOLUME: &str = "LARP_AUDIO_VOLUME";
pub(super) const ENV_MUTE_UNFOCUSED: &str = "LARP_AUDIO_MUTE_UNFOCUSED";
pub(super) const ENV_DEVICE: &str = "LARP_AUDIO_DEVICE";
pub(super) const ENV_MODE: &str = "LARP_AUDIO_MODE";
pub(super) const ENV_REVERB_DSP: &str = "LARP_AUDIO_REVERB_DSP";

const AUDIO_INI_FILE: &str = "audio.ini";
const MUTED_FLAG_FILE: &str = "audio-muted.flag";
const MAX_AUDIO_INI_BYTES: u64 = 16 * 1024;

const FOCUS_POLL_INTERVAL: Duration = Duration::from_millis(250);
const SCAN_INTERVAL: Duration = Duration::from_secs(1);
const ERROR_BACKOFF: Duration = Duration::from_secs(5);
const SHUTDOWN_WAIT_LIMIT: Duration = Duration::from_millis(250);
const UNFOCUSED_MUTE_THRESHOLD: u8 = 2;

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;

/// XMA decoder scheduling mode selected via `LARP_AUDIO_MODE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AudioMode {
    Safe,
    LowLatency,
}

/// Parses `LARP_AUDIO_VOLUME` / `audio.ini` `Volume` (`0..=100`).
pub(super) fn parse_volume(input: &str) -> Option<u8> {
    input.trim().parse::<u8>().ok().filter(|&v| v <= 100)
}

/// Parses `LARP_AUDIO_MUTE_UNFOCUSED` / `audio.ini` `MuteUnfocused`.
pub(super) fn parse_mute_unfocused(input: &str) -> Option<bool> {
    match input.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// Parses `LARP_AUDIO_MODE` (`safe` | `low_latency`).
pub(super) fn parse_mode(input: &str) -> Option<AudioMode> {
    match input.trim().to_ascii_lowercase().as_str() {
        "safe" => Some(AudioMode::Safe),
        "low_latency" => Some(AudioMode::LowLatency),
        _ => None,
    }
}

/// Parses `LARP_AUDIO_REVERB_DSP` / `audio.ini` `ReverbDsp` (`on` | `off`).
pub(super) fn parse_reverb(input: &str) -> Option<bool> {
    match input.trim().to_ascii_lowercase().as_str() {
        "on" | "1" | "true" | "yes" => Some(true),
        "off" | "0" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// Parsed live-reload overrides from `%LOCALAPPDATA%\NoHitch\audio.ini`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct AudioIni {
    pub volume: Option<u8>,
    pub mute_unfocused: Option<bool>,
    pub reverb_dsp: Option<bool>,
}

/// Parses `audio.ini` (`Volume`, `MuteUnfocused`, `ReverbDsp`).
pub(super) fn parse_audio_ini(text: &str) -> AudioIni {
    let mut out = AudioIni::default();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with(';')
            || (line.starts_with('[') && line.ends_with(']'))
        {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        match key.as_str() {
            "volume" => {
                if let Some(v) = parse_volume(value) {
                    out.volume = Some(v);
                }
            }
            "muteunfocused" => {
                if let Some(m) = parse_mute_unfocused(value) {
                    out.mute_unfocused = Some(m);
                }
            }
            "reverbdsp" => {
                if let Some(r) = parse_reverb(value) {
                    out.reverb_dsp = Some(r);
                }
            }
            _ => {}
        }
    }
    out
}

/// Environment-derived defaults read once when the control thread starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct EnvConfig {
    pub volume: Option<u8>,
    pub mute_unfocused: bool,
    pub reverb_dsp: Option<bool>,
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn read_env_config() -> EnvConfig {
    let volume = non_empty_env(ENV_VOLUME).and_then(|v| {
        let parsed = parse_volume(&v);
        if parsed.is_none() {
            tracing::warn!(value = %v, "host audio: ignoring invalid LARP_AUDIO_VOLUME (expected 0..=100)");
        }
        parsed
    });
    let mute_unfocused = non_empty_env(ENV_MUTE_UNFOCUSED)
        .and_then(|v| {
            let parsed = parse_mute_unfocused(&v);
            if parsed.is_none() {
                tracing::warn!(value = %v, "host audio: ignoring invalid LARP_AUDIO_MUTE_UNFOCUSED (expected 0 or 1)");
            }
            parsed
        })
        .unwrap_or(false);
    let reverb_dsp = non_empty_env(ENV_REVERB_DSP).and_then(|v| parse_reverb(&v));
    EnvConfig {
        volume,
        mute_unfocused,
        reverb_dsp,
    }
}

/// Returns the cached `LARP_AUDIO_MODE` setting (default `AudioMode::Safe`).
pub(super) fn audio_mode() -> AudioMode {
    static MODE: OnceLock<AudioMode> = OnceLock::new();
    *MODE.get_or_init(|| match non_empty_env(ENV_MODE) {
        Some(raw) => match parse_mode(&raw) {
            Some(mode) => {
                if mode == AudioMode::LowLatency {
                    tracing::info!("XMA decoder: LARP_AUDIO_MODE=low_latency enabled");
                }
                mode
            }
            None => {
                tracing::warn!(
                    value = %raw,
                    "XMA decoder: ignoring invalid LARP_AUDIO_MODE (expected safe or low_latency); using safe"
                );
                AudioMode::Safe
            }
        },
        None => AudioMode::Safe,
    })
}

/// Returns `true` iff `LARP_AUDIO_DEVICE` is set and non-empty.
pub(super) fn device_env_active() -> bool {
    non_empty_env(ENV_DEVICE).is_some()
}

fn should_start_from(has_audio_env: bool, ini_exists: bool, flag_exists: bool) -> bool {
    has_audio_env || ini_exists || flag_exists
}

fn state_paths() -> Option<(PathBuf, PathBuf)> {
    let dir = larp_keymap::state_dir_from_env()?;
    Some((dir.join(AUDIO_INI_FILE), dir.join(MUTED_FLAG_FILE)))
}

fn should_start_control_thread(ini_path: Option<&Path>, flag_path: Option<&Path>) -> bool {
    let has_env = [ENV_VOLUME, ENV_MUTE_UNFOCUSED, ENV_DEVICE, ENV_REVERB_DSP]
        .iter()
        .any(|name| non_empty_env(name).is_some());
    let ini_exists = ini_path.is_some_and(Path::exists);
    let flag_exists = flag_path.is_some_and(Path::exists);
    should_start_from(has_env, ini_exists, flag_exists)
}

/// Why `audio.ini` could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IniReadError {
    /// I/O failure such as a sharing violation while an editor writes the
    /// file: retried on the next poll even if the stat is unchanged.
    Transient,
    /// The content itself is unusable (oversized or not UTF-8): ignored and
    /// warned about once until the file's stat changes.
    Invalid,
}

fn read_audio_ini_bounded(path: &Path) -> Result<AudioIni, IniReadError> {
    let file = File::open(path).map_err(|_| IniReadError::Transient)?;
    let meta = file.metadata().map_err(|_| IniReadError::Transient)?;
    if meta.len() > MAX_AUDIO_INI_BYTES {
        tracing::warn!(bytes = meta.len(), "host audio: ignoring oversized audio.ini");
        return Err(IniReadError::Invalid);
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_AUDIO_INI_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|_| IniReadError::Transient)?;
    if buf.len() as u64 > MAX_AUDIO_INI_BYTES {
        tracing::warn!(bytes = buf.len(), "host audio: ignoring oversized audio.ini");
        return Err(IniReadError::Invalid);
    }
    let Ok(text) = String::from_utf8(buf) else {
        tracing::warn!("host audio: ignoring audio.ini that is not valid UTF-8");
        return Err(IniReadError::Invalid);
    };
    Ok(parse_audio_ini(&text))
}

/// `audio.ini` size and modification time, the key for live reload.
type IniStat = (u64, Option<SystemTime>);

/// Polls `audio.ini` and re-reads it only when its stat changes.
#[derive(Debug, Default)]
struct IniWatcher {
    last_stat: Option<IniStat>,
    #[cfg(test)]
    reads: u32,
}

impl IniWatcher {
    /// Returns the overrides to apply: the parsed file after a change, the
    /// defaults after it was deleted, or `None` when nothing new applies.
    fn poll(&mut self, path: &Path) -> Option<AudioIni> {
        match fs::metadata(path) {
            Ok(meta) => {
                let stat = Some((meta.len(), meta.modified().ok()));
                if stat == self.last_stat {
                    return None;
                }
                #[cfg(test)]
                {
                    self.reads += 1;
                }
                match read_audio_ini_bounded(path) {
                    Ok(parsed) => {
                        self.last_stat = stat;
                        Some(parsed)
                    }
                    // Bad content: remember the stat so an unchanged file is
                    // not re-read and re-warned every second; the overrides
                    // already applied stay in force.
                    Err(IniReadError::Invalid) => {
                        self.last_stat = stat;
                        None
                    }
                    // Transient I/O: keep the old stat so the next poll retries.
                    Err(IniReadError::Transient) => None,
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.last_stat.take().map(|_| AudioIni::default())
            }
            Err(_) => None,
        }
    }
}

// Pure WASAPI endpoint matching.

/// An active Windows render audio endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AudioEndpoint {
    pub id: String,
    pub friendly_name: String,
}

/// Outcome of matching a user device query against active render endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DeviceMatch<'a> {
    Matched(&'a AudioEndpoint),
    NotFound,
    Ambiguous(Vec<&'a AudioEndpoint>),
}

/// Formats a WASAPI endpoint ID as the device interface path accepted by
/// `IXAudio2::CreateMasteringVoice`.
pub(super) fn format_xaudio2_device_path(endpoint_id: &str) -> String {
    if endpoint_id.starts_with(r"\\?\") {
        endpoint_id.to_string()
    } else {
        format!(r"\\?\SWD#MMDEVAPI#{endpoint_id}#{{e6327cad-dcec-4949-ae8a-991e976a79d2}}")
    }
}

/// Matches `query` against `endpoints`:
/// 1. Exact endpoint ID (case-insensitive)
/// 2. Exact friendly name (case-insensitive)
/// 3. Unique friendly-name substring (case-insensitive)
///
/// Otherwise returns `NotFound` or `Ambiguous`.
pub(super) fn match_device<'a>(query: &str, endpoints: &'a [AudioEndpoint]) -> DeviceMatch<'a> {
    let q = query.trim();
    if q.is_empty() {
        return DeviceMatch::NotFound;
    }
    if let Some(ep) = endpoints.iter().find(|e| {
        e.id.eq_ignore_ascii_case(q) || format_xaudio2_device_path(&e.id).eq_ignore_ascii_case(q)
    }) {
        return DeviceMatch::Matched(ep);
    }
    let q_lower = q.to_lowercase();
    let exact_name: Vec<&AudioEndpoint> = endpoints
        .iter()
        .filter(|e| e.friendly_name.to_lowercase() == q_lower)
        .collect();
    match exact_name.len() {
        1 => return DeviceMatch::Matched(exact_name[0]),
        n if n > 1 => return DeviceMatch::Ambiguous(exact_name),
        _ => {}
    }
    let sub_name: Vec<&AudioEndpoint> = endpoints
        .iter()
        .filter(|e| e.friendly_name.to_lowercase().contains(&q_lower))
        .collect();
    match sub_name.len() {
        1 => DeviceMatch::Matched(sub_name[0]),
        n if n > 1 => DeviceMatch::Ambiguous(sub_name),
        _ => DeviceMatch::NotFound,
    }
}

// Pure Core Audio session & focus state machine.

pub(super) trait CoreAudioBackend {
    /// Lists distinct session instance identifiers owned by this process.
    fn list_own_sessions(&mut self) -> Result<Vec<String>, i32>;
    /// Sets master volume scalar (`0.0..=1.0`) for one session instance ID.
    fn set_session_volume(&mut self, instance_id: &str, scalar: f32) -> Result<(), i32>;
    /// Sets mute state for one session instance ID.
    fn set_session_mute(&mut self, instance_id: &str, muted: bool) -> Result<(), i32>;
    /// Returns true when the foreground window belongs to this process.
    fn is_focused(&mut self) -> bool;
    /// Writes `audio-muted.flag` before the first `SetMute(true)`.
    fn write_muted_flag(&mut self);
    /// Removes `audio-muted.flag` after unmuting cleanly.
    fn remove_muted_flag(&mut self);
    /// Returns true if `audio-muted.flag` currently exists on disk.
    fn muted_flag_exists(&mut self) -> bool;
    /// Applies a live `ReverbDsp` change.
    fn set_reverb_dsp(&mut self, _enabled: bool) {}
}

pub(super) struct Controller {
    env: EnvConfig,
    ini: AudioIni,
    last_applied_reverb: Option<bool>,
    sessions: Vec<String>,
    applied_volume: HashMap<String, u8>,
    muted_sessions: HashSet<String>,
    muted_by_focus: bool,
    unfocused_streak: u8,
    flag_written: bool,
    pending_crash_unmute: bool,
    started: bool,
    last_scan_at: Option<Instant>,
    backoff_until: Option<Instant>,
    /// Set when the active backoff came from a failed unmute attempt, so
    /// focus return must not bypass it.
    backoff_blocks_unmute: bool,
    logged_hresults: HashSet<i32>,
}

impl Controller {
    pub(super) fn new(env: EnvConfig, ini: AudioIni) -> Self {
        Self {
            env,
            ini,
            last_applied_reverb: None,
            sessions: Vec::new(),
            applied_volume: HashMap::new(),
            muted_sessions: HashSet::new(),
            muted_by_focus: false,
            unfocused_streak: 0,
            flag_written: false,
            pending_crash_unmute: false,
            started: false,
            last_scan_at: None,
            backoff_until: None,
            backoff_blocks_unmute: false,
            logged_hresults: HashSet::new(),
        }
    }

    fn effective_volume(&self) -> Option<u8> {
        self.ini.volume.or(self.env.volume)
    }

    fn effective_mute_unfocused(&self) -> bool {
        self.ini.mute_unfocused.unwrap_or(self.env.mute_unfocused)
    }

    fn sync_reverb(&mut self, backend: &mut impl CoreAudioBackend) {
        let desired = self.ini.reverb_dsp.or(self.env.reverb_dsp).unwrap_or(true);
        let should_push = match self.last_applied_reverb {
            None => self.ini.reverb_dsp.is_some(),
            Some(prev) => prev != desired,
        };
        if should_push {
            backend.set_reverb_dsp(desired);
            self.last_applied_reverb = Some(desired);
        }
    }

    /// Updates live `audio.ini` overrides; the next `tick` applies volume/mute
    /// changes, while `ReverbDsp` updates immediately.
    pub(super) fn update_ini(&mut self, ini: AudioIni, backend: &mut impl CoreAudioBackend) {
        self.ini = ini;
        self.sync_reverb(backend);
    }

    /// True when focus is back and sessions this process muted still await
    /// `SetMute(false)`.
    fn unmute_pending(&self) -> bool {
        !self.muted_by_focus && !self.muted_sessions.is_empty()
    }

    fn record_error(&mut self, hr: i32, now: Instant) {
        if self.logged_hresults.insert(hr) {
            tracing::warn!(
                hresult = format_args!("0x{:08X}", hr as u32),
                "host audio: Core Audio error; backing off to 5 s retry"
            );
        }
        self.backoff_until = Some(now + ERROR_BACKOFF);
        // An error hit while an unmute was already due counts as a failed
        // unmute attempt: honour the full backoff so it never tight-loops.
        // An error hit while still unfocused must not delay the unmute that
        // focus return triggers.
        self.backoff_blocks_unmute = self.unmute_pending();
    }

    #[cfg(test)]
    pub(super) fn logged_error_count(&self) -> usize {
        self.logged_hresults.len()
    }

    /// Advances focus polling, periodic session scanning, volume application,
    /// mute hysteresis, and crash-marker recovery.
    pub(super) fn tick(&mut self, backend: &mut impl CoreAudioBackend, now: Instant) {
        if !self.started {
            self.started = true;
            self.sync_reverb(backend);
            if backend.muted_flag_exists() {
                self.pending_crash_unmute = true;
                self.flag_written = true;
            }
        }

        let mute_enabled = self.effective_mute_unfocused();
        if mute_enabled {
            if backend.is_focused() {
                self.unfocused_streak = 0;
                self.muted_by_focus = false;
            } else {
                self.unfocused_streak = self.unfocused_streak.saturating_add(1);
                if self.unfocused_streak >= UNFOCUSED_MUTE_THRESHOLD {
                    self.muted_by_focus = true;
                }
            }
        } else {
            self.unfocused_streak = 0;
            self.muted_by_focus = false;
        }

        if let Some(until) = self.backoff_until {
            // Focus return bypasses a backoff started while unfocused so the
            // unmute stays instant; a backoff from a failed unmute holds.
            if now < until && (self.backoff_blocks_unmute || !self.unmute_pending()) {
                return;
            }
            self.backoff_until = None;
            self.backoff_blocks_unmute = false;
        }

        let needs_audio = self.pending_crash_unmute
            || self.effective_volume().is_some()
            || mute_enabled
            || !self.muted_sessions.is_empty()
            || self.flag_written;
        if !needs_audio {
            return;
        }

        let scan_due = self
            .last_scan_at
            .is_none_or(|last| now.duration_since(last) >= SCAN_INTERVAL);
        if scan_due {
            match backend.list_own_sessions() {
                Ok(sessions) => {
                    self.sessions = sessions;
                    self.last_scan_at = Some(now);
                }
                Err(hr) => {
                    self.record_error(hr, now);
                    return;
                }
            }
        }

        if self.pending_crash_unmute && !self.muted_by_focus && !self.sessions.is_empty() {
            for id in &self.sessions {
                match backend.set_session_mute(id, false) {
                    Ok(()) => {
                        self.muted_sessions.remove(id);
                    }
                    Err(hr) => {
                        self.record_error(hr, now);
                        return;
                    }
                }
            }
            self.pending_crash_unmute = false;
            // Sessions this process muted that dropped out of the scan stay
            // tracked; the marker goes only once none is left.
            if self.flag_written && self.muted_sessions.is_empty() {
                backend.remove_muted_flag();
                self.flag_written = false;
            }
        }

        if let Some(vol) = self.effective_volume() {
            let scalar = f32::from(vol) / 100.0;
            for id in &self.sessions {
                if self.applied_volume.get(id).copied() != Some(vol) {
                    match backend.set_session_volume(id, scalar) {
                        Ok(()) => {
                            self.applied_volume.insert(id.clone(), vol);
                        }
                        Err(hr) => {
                            self.record_error(hr, now);
                            return;
                        }
                    }
                }
            }
        }

        if self.muted_by_focus {
            for id in &self.sessions {
                if !self.muted_sessions.contains(id) {
                    if !self.flag_written {
                        backend.write_muted_flag();
                        self.flag_written = true;
                    }
                    match backend.set_session_mute(id, true) {
                        Ok(()) => {
                            self.muted_sessions.insert(id.clone());
                        }
                        Err(hr) => {
                            self.record_error(hr, now);
                            return;
                        }
                    }
                }
            }
        } else if !self.muted_sessions.is_empty() || (self.flag_written && !self.pending_crash_unmute) {
            // Only a confirmed `SetMute(false)` untracks a session: one muted
            // while unfocused that is missing from this scan (endpoint
            // inactive) stays tracked and is unmuted when it reappears.
            for id in &self.sessions {
                if self.muted_sessions.contains(id) {
                    match backend.set_session_mute(id, false) {
                        Ok(()) => {
                            self.muted_sessions.remove(id);
                        }
                        Err(hr) => {
                            self.record_error(hr, now);
                            return;
                        }
                    }
                }
            }
            if self.muted_sessions.is_empty() && self.flag_written && !self.pending_crash_unmute {
                backend.remove_muted_flag();
                self.flag_written = false;
            }
        }
    }

    /// Unmutes every session on process exit. `audio-muted.flag` is removed
    /// only when every `SetMute(false)` succeeded and no tracked muted session
    /// (or pending crash-marker recovery) is left over; otherwise the marker
    /// stays so the next launch's startup recovery unmutes them.
    ///
    /// That includes a session muted while unfocused that never reappeared
    /// (its endpoint went away): even on an otherwise clean exit the marker is
    /// kept, because Windows may restore that session's mute when the title
    /// next opens audio, and only the marker tells the next launch to undo it.
    /// The next launch heals it and removes the marker.
    pub(super) fn shutdown(&mut self, backend: &mut impl CoreAudioBackend) {
        if !self.muted_by_focus && self.muted_sessions.is_empty() && !self.flag_written {
            return;
        }
        if let Ok(sessions) = backend.list_own_sessions() {
            self.sessions = sessions;
        }
        let mut all_unmuted = true;
        for id in &self.sessions {
            match backend.set_session_mute(id, false) {
                Ok(()) => {
                    self.muted_sessions.remove(id);
                }
                Err(hr) => {
                    all_unmuted = false;
                    tracing::warn!(
                        hresult = format_args!("0x{:08X}", hr as u32),
                        "host audio: unmute on exit failed; keeping audio-muted.flag for next launch"
                    );
                }
            }
        }
        self.muted_by_focus = false;
        if all_unmuted && !self.sessions.is_empty() {
            self.pending_crash_unmute = false;
        }
        if self.flag_written
            && all_unmuted
            && self.muted_sessions.is_empty()
            && !self.pending_crash_unmute
        {
            backend.remove_muted_flag();
            self.flag_written = false;
        }
    }
}

// Real Windows Core Audio backend and COM helpers.

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_mta() -> Result<Self, i32> {
        // SAFETY: standard per-thread COM initialization.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            // Thread already initialized COM in another apartment; usable without uninit.
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(hr.0)
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: paired with successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Converts a COM-allocated `PWSTR` to a `String` and frees it with `CoTaskMemFree`.
unsafe fn pwstr_to_string_and_free(pwstr: PWSTR) -> String {
    if pwstr.is_null() {
        return String::new();
    }
    // SAFETY: caller guarantees `pwstr` is a valid NUL-terminated COM string.
    let text = unsafe { pwstr.to_string().unwrap_or_default() };
    // SAFETY: allocated by COM task allocator.
    unsafe { CoTaskMemFree(Some(pwstr.0.cast())) };
    text
}

fn current_process_focused() -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut process = 0u32;
    // SAFETY: plain queries; a null foreground window yields process 0.
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), &mut process);
        process == GetCurrentProcessId()
    }
}

fn enumerate_render_endpoints() -> Result<Vec<AudioEndpoint>, i32> {
    let _com = ComGuard::init_mta()?;
    // SAFETY: COM initialized on this thread.
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(|e| e.code().0)?;
    // SAFETY: valid `IMMDeviceEnumerator`.
    let collection =
        unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }.map_err(|e| e.code().0)?;
    // SAFETY: valid `IMMDeviceCollection`.
    let count = unsafe { collection.GetCount() }.map_err(|e| e.code().0)?;
    let mut endpoints = Vec::with_capacity(count as usize);
    for i in 0..count {
        // SAFETY: `i < count`.
        let Ok(device) = (unsafe { collection.Item(i) }) else {
            continue;
        };
        // SAFETY: valid `IMMDevice`.
        let Ok(id_pwstr) = (unsafe { device.GetId() }) else {
            continue;
        };
        // SAFETY: `GetId` returns a COM-allocated `PWSTR`.
        let id = unsafe { pwstr_to_string_and_free(id_pwstr) };
        let friendly_name = unsafe { device.OpenPropertyStore(STGM_READ) }
            .ok()
            .and_then(|store| unsafe { store.GetValue(&PKEY_Device_FriendlyName) }.ok())
            .map(|pv| {
                if pv.vt() == VT_LPWSTR {
                    // SAFETY: `vt == VT_LPWSTR` selects `pwszVal`; `pv` frees it on drop.
                    let ptr = unsafe { pv.Anonymous.Anonymous.Anonymous.pwszVal };
                    if ptr.is_null() {
                        String::new()
                    } else {
                        unsafe { ptr.to_string().unwrap_or_default() }
                    }
                } else {
                    String::new()
                }
            })
            .unwrap_or_default();
        if !id.is_empty() {
            endpoints.push(AudioEndpoint { id, friendly_name });
        }
    }
    Ok(endpoints)
}

struct WindowsAudioBackend {
    enumerator: Option<IMMDeviceEnumerator>,
    sessions: HashMap<String, ISimpleAudioVolume>,
    flag_path: Option<PathBuf>,
}

impl WindowsAudioBackend {
    fn new(flag_path: Option<PathBuf>) -> Self {
        Self {
            enumerator: None,
            sessions: HashMap::new(),
            flag_path,
        }
    }

    fn enumerator(&mut self) -> Result<&IMMDeviceEnumerator, i32> {
        if self.enumerator.is_none() {
            // SAFETY: called on the control thread after `CoInitializeEx(COINIT_MULTITHREADED)`.
            let enumerator: IMMDeviceEnumerator =
                unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                    .map_err(|e| e.code().0)?;
            self.enumerator = Some(enumerator);
        }
        Ok(self.enumerator.as_ref().expect("just initialized"))
    }
}

impl CoreAudioBackend for WindowsAudioBackend {
    fn list_own_sessions(&mut self) -> Result<Vec<String>, i32> {
        let pid = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() };
        let enumerator = self.enumerator()?.clone();
        // SAFETY: valid `IMMDeviceEnumerator`.
        let collection = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }
            .map_err(|e| {
                self.enumerator = None;
                e.code().0
            })?;
        // SAFETY: valid `IMMDeviceCollection`.
        let count = unsafe { collection.GetCount() }.map_err(|e| e.code().0)?;

        let mut found = HashMap::new();
        let mut ids = Vec::new();
        let mut succeeded_endpoints = 0u32;
        let mut last_err = None;

        for i in 0..count {
            // SAFETY: `i < count`.
            let device = match unsafe { collection.Item(i) } {
                Ok(d) => d,
                Err(e) => {
                    last_err = Some(e.code().0);
                    continue;
                }
            };
            // SAFETY: valid `IMMDevice`.
            let mgr: IAudioSessionManager2 = match unsafe { device.Activate(CLSCTX_ALL, None) } {
                Ok(m) => m,
                Err(e) => {
                    last_err = Some(e.code().0);
                    continue;
                }
            };
            // SAFETY: valid `IAudioSessionManager2`.
            let sess_enum = match unsafe { mgr.GetSessionEnumerator() } {
                Ok(se) => se,
                Err(e) => {
                    last_err = Some(e.code().0);
                    continue;
                }
            };
            // SAFETY: valid `IAudioSessionEnumerator`.
            let sess_count = match unsafe { sess_enum.GetCount() } {
                Ok(c) => c,
                Err(e) => {
                    last_err = Some(e.code().0);
                    continue;
                }
            };
            succeeded_endpoints += 1;

            for s in 0..sess_count {
                // SAFETY: `0 <= s < sess_count`.
                let Ok(ctrl) = (unsafe { sess_enum.GetSession(s) }) else {
                    continue;
                };
                let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                // SAFETY: valid `IAudioSessionControl2`.
                let Ok(session_pid) = (unsafe { ctrl2.GetProcessId() }) else {
                    continue;
                };
                if session_pid != pid {
                    continue;
                }
                // SAFETY: valid `IAudioSessionControl2`.
                let Ok(id_pwstr) = (unsafe { ctrl2.GetSessionInstanceIdentifier() }) else {
                    continue;
                };
                // SAFETY: COM-allocated `PWSTR`.
                let id = unsafe { pwstr_to_string_and_free(id_pwstr) };
                if id.is_empty() || found.contains_key(&id) {
                    continue;
                }
                let Ok(vol) = ctrl.cast::<ISimpleAudioVolume>() else {
                    continue;
                };
                ids.push(id.clone());
                found.insert(id, vol);
            }
        }

        if count > 0 && succeeded_endpoints == 0
            && let Some(hr) = last_err
        {
            self.enumerator = None;
            return Err(hr);
        }
        self.sessions = found;
        Ok(ids)
    }

    fn set_session_volume(&mut self, instance_id: &str, scalar: f32) -> Result<(), i32> {
        let Some(vol) = self.sessions.get(instance_id) else {
            return Ok(());
        };
        // SAFETY: valid `ISimpleAudioVolume`; null event context is permitted by Core Audio.
        unsafe { vol.SetMasterVolume(scalar.clamp(0.0, 1.0), std::ptr::null()) }
            .map_err(|e| e.code().0)
    }

    fn set_session_mute(&mut self, instance_id: &str, muted: bool) -> Result<(), i32> {
        let Some(vol) = self.sessions.get(instance_id) else {
            return Ok(());
        };
        // SAFETY: valid `ISimpleAudioVolume`; null event context is permitted by Core Audio.
        unsafe { vol.SetMute(muted, std::ptr::null()) }.map_err(|e| e.code().0)
    }

    fn is_focused(&mut self) -> bool {
        current_process_focused()
    }

    fn write_muted_flag(&mut self) {
        let Some(path) = self.flag_path.as_ref() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, b"muted\n");
    }

    fn remove_muted_flag(&mut self) {
        let Some(path) = self.flag_path.as_ref() else {
            return;
        };
        let _ = fs::remove_file(path);
    }

    fn muted_flag_exists(&mut self) -> bool {
        self.flag_path.as_deref().is_some_and(Path::exists)
    }

    fn set_reverb_dsp(&mut self, enabled: bool) {
        dsp::set_reverb(enabled);
    }
}

// Background control thread lifecycle.

struct ControlSignal {
    stop: Mutex<bool>,
    stop_cv: Condvar,
    done: Mutex<bool>,
    done_cv: Condvar,
}

static CONTROL_SIGNAL: OnceLock<Arc<ControlSignal>> = OnceLock::new();
static START_ONCE: Once = Once::new();

/// Lazily starts the `"larp audio control"` background thread if any host audio
/// feature is active (env var, `audio.ini`, or leftover `audio-muted.flag`).
pub(super) fn ensure_started() {
    START_ONCE.call_once(|| {
        let (ini_path, flag_path) = match state_paths() {
            Some((ini, flag)) => (Some(ini), Some(flag)),
            None => (None, None),
        };
        if !should_start_control_thread(ini_path.as_deref(), flag_path.as_deref()) {
            return;
        }
        let env = read_env_config();
        let mut ini_watcher = IniWatcher::default();
        let initial_ini = ini_path
            .as_deref()
            .and_then(|path| ini_watcher.poll(path))
            .unwrap_or_default();
        // Apply initial `audio.ini` ReverbDsp synchronously before DSP commands run.
        if let Some(reverb) = initial_ini.reverb_dsp {
            dsp::set_reverb(reverb);
        }

        let signal = Arc::new(ControlSignal {
            stop: Mutex::new(false),
            stop_cv: Condvar::new(),
            done: Mutex::new(false),
            done_cv: Condvar::new(),
        });
        let thread_signal = Arc::clone(&signal);
        let spawned = std::thread::Builder::new()
            .name("larp audio control".into())
            .spawn(move || {
                run_control_thread(env, initial_ini, ini_watcher, ini_path, flag_path, thread_signal);
            });
        match spawned {
            Ok(_) => {
                let _ = CONTROL_SIGNAL.set(signal);
            }
            Err(e) => {
                tracing::warn!(%e, "host audio: failed to spawn control thread");
            }
        }
    });
}

/// Signals the background audio control thread to unmute cleanly and waits up
/// to 250 ms. Instant no-op when the thread was never started.
pub(super) fn shutdown() {
    let Some(signal) = CONTROL_SIGNAL.get() else {
        return;
    };
    {
        let mut stop = signal.stop.lock().unwrap_or_else(|e| e.into_inner());
        *stop = true;
        signal.stop_cv.notify_all();
    }
    let deadline = Instant::now() + SHUTDOWN_WAIT_LIMIT;
    let mut done = signal.done.lock().unwrap_or_else(|e| e.into_inner());
    while !*done {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        let (guard, timeout) = signal
            .done_cv
            .wait_timeout(done, remaining)
            .unwrap_or_else(|e| e.into_inner());
        done = guard;
        if timeout.timed_out() {
            break;
        }
    }
}

fn run_control_thread(
    env: EnvConfig,
    initial_ini: AudioIni,
    mut ini_watcher: IniWatcher,
    ini_path: Option<PathBuf>,
    flag_path: Option<PathBuf>,
    signal: Arc<ControlSignal>,
) {
    let _com = match ComGuard::init_mta() {
        Ok(guard) => Some(guard),
        Err(hr) => {
            tracing::warn!(
                hresult = format_args!("0x{:08X}", hr as u32),
                "host audio: CoInitializeEx(COINIT_MULTITHREADED) failed; control thread exiting"
            );
            let mut done = signal.done.lock().unwrap_or_else(|e| e.into_inner());
            *done = true;
            signal.done_cv.notify_all();
            return;
        }
    };

    let mut backend = WindowsAudioBackend::new(flag_path);
    let mut controller = Controller::new(env, initial_ini);
    let mut last_ini_check = Instant::now();

    loop {
        let now = Instant::now();
        if let Some(path) = ini_path.as_deref()
            && now.duration_since(last_ini_check) >= SCAN_INTERVAL
        {
            last_ini_check = now;
            if let Some(parsed) = ini_watcher.poll(path) {
                controller.update_ini(parsed, &mut backend);
            }
        }

        controller.tick(&mut backend, now);

        let guard = signal.stop.lock().unwrap_or_else(|e| e.into_inner());
        if *guard {
            break;
        }
        let (guard, _) = signal
            .stop_cv
            .wait_timeout(guard, FOCUS_POLL_INTERVAL)
            .unwrap_or_else(|e| e.into_inner());
        if *guard {
            break;
        }
    }

    controller.shutdown(&mut backend);
    drop(backend);
    let mut done = signal.done.lock().unwrap_or_else(|e| e.into_inner());
    *done = true;
    signal.done_cv.notify_all();
}

// XAudio2 2.9 13-slot COM vtable shim for LARP_AUDIO_DEVICE routing.

/// Exact 13-slot vtable layout of `IXAudio2` (`xaudio2_9.dll`), matching
/// `windows::Win32::Media::Audio::XAudio2::IXAudio2_Vtbl`.
#[repr(C)]
pub(super) struct IXAudio2Vtbl {
    pub query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    pub add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    pub release: unsafe extern "system" fn(*mut c_void) -> u32,
    pub register_for_callbacks: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub unregister_for_callbacks: unsafe extern "system" fn(*mut c_void, *mut c_void),
    pub create_source_voice: unsafe extern "system" fn(
        *mut c_void,
        *mut *mut c_void,
        *const c_void,
        u32,
        f32,
        *mut c_void,
        *const c_void,
        *const c_void,
    ) -> HRESULT,
    pub create_submix_voice: unsafe extern "system" fn(
        *mut c_void,
        *mut *mut c_void,
        u32,
        u32,
        u32,
        u32,
        *const c_void,
        *const c_void,
    ) -> HRESULT,
    pub create_mastering_voice: unsafe extern "system" fn(
        *mut c_void,
        *mut *mut c_void,
        u32,
        u32,
        u32,
        *const u16,
        *const c_void,
        i32,
    ) -> HRESULT,
    pub start_engine: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub stop_engine: unsafe extern "system" fn(*mut c_void),
    pub commit_changes: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    pub get_performance_data: unsafe extern "system" fn(*mut c_void, *mut c_void),
    pub set_debug_configuration:
        unsafe extern "system" fn(*mut c_void, *const c_void, *const c_void),
}

#[repr(C)]
pub(super) struct XAudio2Shim {
    vtable: &'static IXAudio2Vtbl,
    inner: *mut c_void,
    ref_count: AtomicU32,
    device_wide: Vec<u16>,
    fallback_logged: AtomicBool,
}

static XAUDIO2_SHIM_VTBL: IXAudio2Vtbl = IXAudio2Vtbl {
    query_interface: shim_query_interface,
    add_ref: shim_add_ref,
    release: shim_release,
    register_for_callbacks: shim_register_for_callbacks,
    unregister_for_callbacks: shim_unregister_for_callbacks,
    create_source_voice: shim_create_source_voice,
    create_submix_voice: shim_create_submix_voice,
    create_mastering_voice: shim_create_mastering_voice,
    start_engine: shim_start_engine,
    stop_engine: shim_stop_engine,
    commit_changes: shim_commit_changes,
    get_performance_data: shim_get_performance_data,
    set_debug_configuration: shim_set_debug_configuration,
};

#[inline]
unsafe fn inner_vtbl(inner: *mut c_void) -> &'static IXAudio2Vtbl {
    // SAFETY: `inner` is a valid COM `IXAudio2*` whose first field is its vtable pointer.
    unsafe { &*(*inner.cast::<*const IXAudio2Vtbl>()) }
}

unsafe extern "system" fn shim_query_interface(
    this: *mut c_void,
    riid: *const GUID,
    ppv_object: *mut *mut c_void,
) -> HRESULT {
    if ppv_object.is_null() {
        return E_POINTER;
    }
    if !riid.is_null() {
        // SAFETY: checked non-null; valid IID pointer from COM caller.
        let iid = unsafe { *riid };
        if iid == IUnknown::IID || iid == IXAudio2::IID {
            // SAFETY: `ppv_object` is checked non-null; `this` is a live `XAudio2Shim`.
            unsafe {
                ppv_object.write(this);
                shim_add_ref(this);
            }
            return S_OK;
        }
    }
    // SAFETY: `this` is a live `XAudio2Shim` holding a valid `inner` pointer.
    let inner = unsafe { (*this.cast::<XAudio2Shim>()).inner };
    // SAFETY: forwarding to `inner`'s `QueryInterface`.
    unsafe { (inner_vtbl(inner).query_interface)(inner, riid, ppv_object) }
}

unsafe extern "system" fn shim_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: `this` is a live `XAudio2Shim`.
    let shim = unsafe { &*this.cast::<XAudio2Shim>() };
    let new_count = shim.ref_count.fetch_add(1, Ordering::Relaxed) + 1;
    // SAFETY: mirror reference count onto `inner`.
    unsafe { (inner_vtbl(shim.inner).add_ref)(shim.inner) };
    new_count
}

unsafe extern "system" fn shim_release(this: *mut c_void) -> u32 {
    // SAFETY: `this` is a live `XAudio2Shim`.
    let shim_ptr = this.cast::<XAudio2Shim>();
    // SAFETY: read fields before potential deallocation.
    let (inner, prev) = unsafe {
        let shim = &*shim_ptr;
        (shim.inner, shim.ref_count.fetch_sub(1, Ordering::AcqRel))
    };
    // SAFETY: release our matching reference on `inner`.
    unsafe { (inner_vtbl(inner).release)(inner) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        // SAFETY: last reference to `XAudio2Shim` created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(shim_ptr) });
        0
    } else {
        prev.saturating_sub(1)
    }
}

unsafe extern "system" fn shim_register_for_callbacks(
    this: *mut c_void,
    p_callback: *mut c_void,
) -> HRESULT {
    // SAFETY: `this` is a live `XAudio2Shim`.
    let inner = unsafe { (*this.cast::<XAudio2Shim>()).inner };
    // SAFETY: forward slot 3 to `inner`.
    unsafe { (inner_vtbl(inner).register_for_callbacks)(inner, p_callback) }
}

unsafe extern "system" fn shim_unregister_for_callbacks(
    this: *mut c_void,
    p_callback: *mut c_void,
) {
    // SAFETY: `this` is a live `XAudio2Shim`.
    let inner = unsafe { (*this.cast::<XAudio2Shim>()).inner };
    // SAFETY: forward slot 4 to `inner`.
    unsafe { (inner_vtbl(inner).unregister_for_callbacks)(inner, p_callback) };
}

unsafe extern "system" fn shim_create_source_voice(
    this: *mut c_void,
    pp_source_voice: *mut *mut c_void,
    p_source_format: *const c_void,
    flags: u32,
    max_frequency_ratio: f32,
    p_callback: *mut c_void,
    p_send_list: *const c_void,
    p_effect_chain: *const c_void,
) -> HRESULT {
    // SAFETY: `this` is a live `XAudio2Shim`.
    let inner = unsafe { (*this.cast::<XAudio2Shim>()).inner };
    // SAFETY: forward slot 5 to `inner`.
    unsafe {
        (inner_vtbl(inner).create_source_voice)(
            inner,
            pp_source_voice,
            p_source_format,
            flags,
            max_frequency_ratio,
            p_callback,
            p_send_list,
            p_effect_chain,
        )
    }
}

unsafe extern "system" fn shim_create_submix_voice(
    this: *mut c_void,
    pp_submix_voice: *mut *mut c_void,
    input_channels: u32,
    input_sample_rate: u32,
    flags: u32,
    processing_stage: u32,
    p_send_list: *const c_void,
    p_effect_chain: *const c_void,
) -> HRESULT {
    // SAFETY: `this` is a live `XAudio2Shim`.
    let inner = unsafe { (*this.cast::<XAudio2Shim>()).inner };
    // SAFETY: forward slot 6 to `inner`.
    unsafe {
        (inner_vtbl(inner).create_submix_voice)(
            inner,
            pp_submix_voice,
            input_channels,
            input_sample_rate,
            flags,
            processing_stage,
            p_send_list,
            p_effect_chain,
        )
    }
}

unsafe extern "system" fn shim_create_mastering_voice(
    this: *mut c_void,
    pp_mastering_voice: *mut *mut c_void,
    input_channels: u32,
    input_sample_rate: u32,
    flags: u32,
    sz_device_id: *const u16,
    p_effect_chain: *const c_void,
    stream_category: i32,
) -> HRESULT {
    // SAFETY: `this` is a live `XAudio2Shim`.
    let shim = unsafe { &*this.cast::<XAudio2Shim>() };
    let inner = shim.inner;
    // SAFETY: `inner` is a valid `IXAudio2*`.
    let vtbl = unsafe { inner_vtbl(inner) };

    if sz_device_id.is_null() && !shim.device_wide.is_empty() {
        // SAFETY: `device_wide` is NUL-terminated UTF-16 owned by `shim`.
        let hr = unsafe {
            (vtbl.create_mastering_voice)(
                inner,
                pp_mastering_voice,
                input_channels,
                input_sample_rate,
                flags,
                shim.device_wide.as_ptr(),
                p_effect_chain,
                stream_category,
            )
        };
        if hr >= 0 {
            return hr;
        }
        if !shim.fallback_logged.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                hresult = format_args!("0x{:08X}", hr as u32),
                "host audio: CreateMasteringVoice failed for requested device; retrying with default device"
            );
        }
    }

    // SAFETY: forward slot 7 to `inner` with original `sz_device_id`.
    unsafe {
        (vtbl.create_mastering_voice)(
            inner,
            pp_mastering_voice,
            input_channels,
            input_sample_rate,
            flags,
            sz_device_id,
            p_effect_chain,
            stream_category,
        )
    }
}

unsafe extern "system" fn shim_start_engine(this: *mut c_void) -> HRESULT {
    // SAFETY: `this` is a live `XAudio2Shim`.
    let inner = unsafe { (*this.cast::<XAudio2Shim>()).inner };
    // SAFETY: forward slot 8 to `inner`.
    unsafe { (inner_vtbl(inner).start_engine)(inner) }
}

unsafe extern "system" fn shim_stop_engine(this: *mut c_void) {
    // SAFETY: `this` is a live `XAudio2Shim`.
    let inner = unsafe { (*this.cast::<XAudio2Shim>()).inner };
    // SAFETY: forward slot 9 to `inner`.
    unsafe { (inner_vtbl(inner).stop_engine)(inner) };
}

unsafe extern "system" fn shim_commit_changes(this: *mut c_void, operation_set: u32) -> HRESULT {
    // SAFETY: `this` is a live `XAudio2Shim`.
    let inner = unsafe { (*this.cast::<XAudio2Shim>()).inner };
    // SAFETY: forward slot 10 to `inner`.
    unsafe { (inner_vtbl(inner).commit_changes)(inner, operation_set) }
}

unsafe extern "system" fn shim_get_performance_data(this: *mut c_void, p_perf_data: *mut c_void) {
    // SAFETY: `this` is a live `XAudio2Shim`.
    let inner = unsafe { (*this.cast::<XAudio2Shim>()).inner };
    // SAFETY: forward slot 11 to `inner`.
    unsafe { (inner_vtbl(inner).get_performance_data)(inner, p_perf_data) };
}

unsafe extern "system" fn shim_set_debug_configuration(
    this: *mut c_void,
    p_debug_configuration: *const c_void,
    p_reserved: *const c_void,
) {
    // SAFETY: `this` is a live `XAudio2Shim`.
    let inner = unsafe { (*this.cast::<XAudio2Shim>()).inner };
    // SAFETY: forward slot 12 to `inner`.
    unsafe { (inner_vtbl(inner).set_debug_configuration)(inner, p_debug_configuration, p_reserved) };
}

/// Wraps a host `IXAudio2*` in our 13-slot COM vtable shim.
pub(super) fn wrap_xaudio2(inner: *mut c_void, device_path: Option<&str>) -> *mut c_void {
    let device_wide = device_path
        .map(|p| p.encode_utf16().chain([0]).collect())
        .unwrap_or_default();
    let shim = Box::new(XAudio2Shim {
        vtable: &XAUDIO2_SHIM_VTBL,
        inner,
        ref_count: AtomicU32::new(1),
        device_wide,
        fallback_logged: AtomicBool::new(false),
    });
    Box::into_raw(shim).cast()
}

fn resolve_configured_device_path() -> Option<String> {
    let query = non_empty_env(ENV_DEVICE)?;
    let endpoints = match enumerate_render_endpoints() {
        Ok(eps) => eps,
        Err(hr) => {
            static ENUM_WARNED: AtomicBool = AtomicBool::new(false);
            if !ENUM_WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    hresult = format_args!("0x{:08X}", hr as u32),
                    "host audio: failed to enumerate render devices for LARP_AUDIO_DEVICE; using default"
                );
            }
            return None;
        }
    };
    match match_device(&query, &endpoints) {
        DeviceMatch::Matched(ep) => {
            static MATCH_LOGGED: AtomicBool = AtomicBool::new(false);
            if !MATCH_LOGGED.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    device = %ep.friendly_name,
                    "host audio: routing XAudio2 mastering voice to requested output device"
                );
            }
            Some(format_xaudio2_device_path(&ep.id))
        }
        DeviceMatch::NotFound => {
            static NOT_FOUND_WARNED: AtomicBool = AtomicBool::new(false);
            if !NOT_FOUND_WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    query = %query,
                    "host audio: LARP_AUDIO_DEVICE matched no active render endpoint; using default"
                );
            }
            None
        }
        DeviceMatch::Ambiguous(matches) => {
            static AMBIGUOUS_WARNED: AtomicBool = AtomicBool::new(false);
            if !AMBIGUOUS_WARNED.swap(true, Ordering::Relaxed) {
                let names: Vec<&str> = matches.iter().map(|e| e.friendly_name.as_str()).collect();
                tracing::warn!(
                    query = %query,
                    matches = ?names,
                    "host audio: LARP_AUDIO_DEVICE matched multiple render endpoints; using default"
                );
            }
            None
        }
    }
}

/// Export hook for `xaudio2_9.dll` (`XAudio2Create` and ordinal `#1`), registered
/// only when `LARP_AUDIO_DEVICE` is set and non-empty, like
/// `XAudio2CreateWithVersionInfo` below. The other `XAudio2Create*` exports
/// have no public SDK declaration, so they stay with the host and
/// `note_host_resolution` warns about them.
pub(super) extern "system" fn XAudio2Create(
    pp_xaudio2: *mut *mut c_void,
    flags: u32,
    xaudio2_processor: u32,
) -> HRESULT {
    ensure_started();
    let Some(host_addr) = crate::host::function("xaudio2_9.dll", "XAudio2Create") else {
        tracing::error!("host audio: host xaudio2_9.dll!XAudio2Create could not be resolved");
        return E_FAIL;
    };
    // SAFETY: `host_addr` is the exact `XAudio2Create` export from System32 `xaudio2_9.dll`.
    let host_fn: CreateFn = unsafe { std::mem::transmute(host_addr) };
    // SAFETY: forwarding caller's arguments to the host `XAudio2Create`.
    let hr = unsafe { host_fn(pp_xaudio2, flags, xaudio2_processor) };
    // SAFETY: `pp_xaudio2` is the caller's out pointer the host just filled.
    unsafe { route_created(hr, pp_xaudio2, resolve_configured_device_path) }
}

/// After a host creation export returned `hr`, swaps the engine in
/// `*pp_xaudio2` for the device shim when `device_path()` names a device.
/// A failed call, a null out pointer or a null engine is left as is, and
/// `device_path` is then never called.
///
/// # Safety
/// `pp_xaudio2` is null or valid for a read and a write of one pointer.
unsafe fn route_created(
    hr: HRESULT,
    pp_xaudio2: *mut *mut c_void,
    device_path: impl FnOnce() -> Option<String>,
) -> HRESULT {
    if hr < 0 || pp_xaudio2.is_null() {
        return hr;
    }
    // SAFETY: `pp_xaudio2` is non-null and the host call succeeded.
    let inner = unsafe { *pp_xaudio2 };
    if inner.is_null() {
        return hr;
    }
    if let Some(device_path) = device_path() {
        let wrapped = wrap_xaudio2(inner, Some(&device_path));
        // SAFETY: `pp_xaudio2` is valid and non-null.
        unsafe { pp_xaudio2.write(wrapped) };
    }
    hr
}

/// `xaudio2_9.dll` creation exports that `LARP_AUDIO_DEVICE` routes.
pub(super) const ROUTED_CREATE_EXPORTS: &[&str] = &["XAudio2Create", "XAudio2CreateWithVersionInfo"];

/// Host `XAudio2CreateWithVersionInfo`, as the public Windows SDK `xaudio2.h`
/// declares it: `(IXAudio2**, UINT32 Flags, XAUDIO2_PROCESSOR, DWORD ntddiVersion)`.
type CreateWithVersionInfoFn = unsafe extern "system" fn(*mut *mut c_void, u32, u32, u32) -> HRESULT;

/// Export hook for `xaudio2_9.dll!XAudio2CreateWithVersionInfo` (and its
/// ordinal `#9`), which the SDK's inline `XAudio2Create` calls first when
/// built for Windows 10 RS5 or later. Registered only when
/// `LARP_AUDIO_DEVICE` is set and non-empty. On a host without that export
/// (Windows 10 before RS5) it calls the host `XAudio2Create` instead, as the
/// SDK's inline `XAudio2Create` does.
pub(super) extern "system" fn XAudio2CreateWithVersionInfo(
    pp_xaudio2: *mut *mut c_void,
    flags: u32,
    xaudio2_processor: u32,
    ntddi_version: u32,
) -> HRESULT {
    ensure_started();
    let with_version = crate::host::function("xaudio2_9.dll", "XAudio2CreateWithVersionInfo").map(
        // SAFETY: `addr` is the exact `XAudio2CreateWithVersionInfo` export from
        // System32 `xaudio2_9.dll`; `CreateWithVersionInfoFn` is its SDK signature.
        |addr| unsafe { std::mem::transmute::<usize, CreateWithVersionInfoFn>(addr) },
    );
    let plain = || {
        crate::host::function("xaudio2_9.dll", "XAudio2Create").map(
            // SAFETY: `addr` is the exact `XAudio2Create` export from System32
            // `xaudio2_9.dll`; `CreateFn` is its SDK signature.
            |addr| unsafe { std::mem::transmute::<usize, CreateFn>(addr) },
        )
    };
    // SAFETY: forwarding the caller's arguments to the host export.
    unsafe {
        create_with_version_info_or_fallback(
            with_version,
            plain,
            pp_xaudio2,
            flags,
            xaudio2_processor,
            ntddi_version,
            resolve_configured_device_path,
        )
    }
}

/// Calls `host_fn` with the caller's arguments unchanged, then routes the
/// created engine to `device_path()`.
///
/// # Safety
/// `host_fn` must be an `XAudio2CreateWithVersionInfo`-compatible function and
/// `pp_xaudio2` valid for it.
pub(super) unsafe fn create_with_version_info_via(
    host_fn: CreateWithVersionInfoFn,
    pp_xaudio2: *mut *mut c_void,
    flags: u32,
    xaudio2_processor: u32,
    ntddi_version: u32,
    device_path: impl FnOnce() -> Option<String>,
) -> HRESULT {
    // SAFETY: the caller guarantees `host_fn` and `pp_xaudio2` match.
    let hr = unsafe { host_fn(pp_xaudio2, flags, xaudio2_processor, ntddi_version) };
    // SAFETY: `pp_xaudio2` is the out pointer the host just filled.
    unsafe { route_created(hr, pp_xaudio2, device_path) }
}

/// Host `XAudio2Create`: `(IXAudio2**, UINT32 Flags, XAUDIO2_PROCESSOR)`.
pub(super) type CreateFn = unsafe extern "system" fn(*mut *mut c_void, u32, u32) -> HRESULT;

/// Creates an engine through the host `XAudio2CreateWithVersionInfo`
/// (`with_version`, all four arguments unchanged) or, when the host lacks it,
/// through the host `XAudio2Create` from `plain()` without `ntddi_version`,
/// as the SDK's inline `XAudio2Create` falls back; then routes the engine to
/// `device_path()`. `plain` is only called when `with_version` is `None`;
/// with neither export this returns `E_FAIL` and never calls `device_path`.
///
/// # Safety
/// `with_version` and `plain()` must be the matching host exports (or
/// compatible functions) and `pp_xaudio2` valid for them.
pub(super) unsafe fn create_with_version_info_or_fallback(
    with_version: Option<CreateWithVersionInfoFn>,
    plain: impl FnOnce() -> Option<CreateFn>,
    pp_xaudio2: *mut *mut c_void,
    flags: u32,
    xaudio2_processor: u32,
    ntddi_version: u32,
    device_path: impl FnOnce() -> Option<String>,
) -> HRESULT {
    if let Some(host_fn) = with_version {
        // SAFETY: the caller guarantees `host_fn` and `pp_xaudio2` match.
        return unsafe {
            create_with_version_info_via(
                host_fn,
                pp_xaudio2,
                flags,
                xaudio2_processor,
                ntddi_version,
                device_path,
            )
        };
    }
    let Some(host_fn) = plain() else {
        tracing::error!(
            "host audio: host xaudio2_9.dll has neither XAudio2CreateWithVersionInfo nor XAudio2Create"
        );
        return E_FAIL;
    };
    static FALLBACK_NOTED: AtomicBool = AtomicBool::new(false);
    if !FALLBACK_NOTED.swap(true, Ordering::Relaxed) {
        tracing::info!(
            "host audio: host xaudio2_9.dll has no XAudio2CreateWithVersionInfo; \
             using XAudio2Create"
        );
    }
    // SAFETY: the caller guarantees `host_fn` and `pp_xaudio2` match.
    let hr = unsafe { host_fn(pp_xaudio2, flags, xaudio2_processor) };
    // SAFETY: `pp_xaudio2` is the out pointer the host just filled.
    unsafe { route_created(hr, pp_xaudio2, device_path) }
}

/// Ordinals of the `xaudio2_9.dll` creation exports: the SDK import library
/// binds them by ordinal, and the system DLL's export table agrees.
const CREATE_EXPORT_ORDINALS: &[(&str, &str)] = &[
    ("#1", "XAudio2Create"),
    ("#8", "XAudio2CreateV2_9"),
    ("#9", "XAudio2CreateWithVersionInfo"),
    ("#10", "XAudio2CreateWithSharedContexts"),
];

/// The export name behind `symbol` (a name, or a creation export's `#n`).
fn create_export_name(symbol: &str) -> &str {
    CREATE_EXPORT_ORDINALS
        .iter()
        .find(|(ordinal, _)| *ordinal == symbol)
        .map_or(symbol, |(_, name)| name)
}

/// True when `symbol` (a name or `#n`) of `dll` is an `xaudio2_9.dll`
/// creation export that device routing does not cover.
pub(super) fn is_unrouted_create_export(dll: &str, symbol: &str) -> bool {
    if !dll.eq_ignore_ascii_case("xaudio2_9.dll") {
        return false;
    }
    let name = create_export_name(symbol);
    name.starts_with("XAudio2Create") && !ROUTED_CREATE_EXPORTS.contains(&name)
}

/// True the first time (per export, by name or ordinal alike) an unrouted
/// creation export is resolved while `LARP_AUDIO_DEVICE` is active: the
/// caller warns then.
pub(super) fn unrouted_warning_due(
    seen: &Mutex<HashSet<String>>,
    device_active: bool,
    dll: &str,
    symbol: &str,
) -> bool {
    if !device_active || !is_unrouted_create_export(dll, symbol) {
        return false;
    }
    seen.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(create_export_name(symbol).to_string())
}

/// Warns once per export when a title resolves (by name or ordinal) an
/// `xaudio2_9.dll` creation export that `LARP_AUDIO_DEVICE` does not route:
/// engines it creates play on the default output device.
pub(super) fn note_host_resolution(dll: &str, symbol: &str) {
    static SEEN: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
    // Cheap name check first: this runs on every host `GetProcAddress`.
    if is_unrouted_create_export(dll, symbol)
        && unrouted_warning_due(&SEEN, device_env_active(), dll, symbol)
    {
        tracing::warn!(
            export = create_export_name(symbol),
            symbol,
            "host audio: LARP_AUDIO_DEVICE routing does not cover this xaudio2_9.dll export; \
             engines it creates use the default output device"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- Parser tests ---

    #[test]
    fn parse_volume_validates_range_and_format() {
        assert_eq!(parse_volume("0"), Some(0));
        assert_eq!(parse_volume("50"), Some(50));
        assert_eq!(parse_volume("100"), Some(100));
        assert_eq!(parse_volume("  75 \r\n"), Some(75));
        assert_eq!(parse_volume("101"), None);
        assert_eq!(parse_volume("-1"), None);
        assert_eq!(parse_volume(""), None);
        assert_eq!(parse_volume("80%"), None);
        assert_eq!(parse_volume("abc"), None);
    }

    #[test]
    fn parse_mode_accepts_safe_and_low_latency_only() {
        assert_eq!(parse_mode("safe"), Some(AudioMode::Safe));
        assert_eq!(parse_mode(" SAFE "), Some(AudioMode::Safe));
        assert_eq!(parse_mode("low_latency"), Some(AudioMode::LowLatency));
        assert_eq!(parse_mode("LOW_LATENCY"), Some(AudioMode::LowLatency));
        assert_eq!(parse_mode(""), None);
        assert_eq!(parse_mode("turbo"), None);
        assert_eq!(parse_mode("low-latency"), None);
    }

    #[test]
    fn parse_reverb_accepts_on_off_and_rejects_garbage() {
        assert_eq!(parse_reverb("on"), Some(true));
        assert_eq!(parse_reverb("ON"), Some(true));
        assert_eq!(parse_reverb("1"), Some(true));
        assert_eq!(parse_reverb("off"), Some(false));
        assert_eq!(parse_reverb("Off"), Some(false));
        assert_eq!(parse_reverb("0"), Some(false));
        assert_eq!(parse_reverb(""), None);
        assert_eq!(parse_reverb("maybe"), None);
    }

    #[test]
    fn parse_audio_ini_parses_keys_and_ignores_comments_and_invalid_values() {
        let text = "\u{feff}# Audio settings\n\
                    [Audio]\n\
                    ; comment\n\
                    Volume = 65\n\
                    MuteUnfocused = 1\n\
                    ReverbDsp = off\n\
                    UnknownKey = 999\n";
        assert_eq!(
            parse_audio_ini(text),
            AudioIni {
                volume: Some(65),
                mute_unfocused: Some(true),
                reverb_dsp: Some(false),
            }
        );

        let partial = "volume=999\nmuteunfocused=0\nreverbdsp=on\n";
        assert_eq!(
            parse_audio_ini(partial),
            AudioIni {
                volume: None,
                mute_unfocused: Some(false),
                reverb_dsp: Some(true),
            }
        );
    }

    #[test]
    fn default_off_invariant_requires_env_or_ini_or_crash_flag() {
        assert!(!should_start_from(false, false, false));
        assert!(should_start_from(true, false, false));
        assert!(should_start_from(false, true, false));
        assert!(should_start_from(false, false, true));
    }

    // --- Device matching tests ---

    #[test]
    fn match_device_follows_id_exact_name_unique_substring_and_ambiguity_rules() {
        let endpoints = vec![
            AudioEndpoint {
                id: "{0.0.0.00000000}.{11111111-1111-1111-1111-111111111111}".into(),
                friendly_name: "Speakers (USB Audio)".into(),
            },
            AudioEndpoint {
                id: "{0.0.0.00000000}.{22222222-2222-2222-2222-222222222222}".into(),
                friendly_name: "Headphones (USB Audio)".into(),
            },
            AudioEndpoint {
                id: "{0.0.0.00000000}.{33333333-3333-3333-3333-333333333333}".into(),
                friendly_name: "HDMI Monitor".into(),
            },
        ];

        // Exact ID (case-insensitive).
        assert_eq!(
            match_device(
                "{0.0.0.00000000}.{22222222-2222-2222-2222-222222222222}",
                &endpoints
            ),
            DeviceMatch::Matched(&endpoints[1])
        );
        // Exact friendly name (case-insensitive).
        assert_eq!(
            match_device("hdmi monitor", &endpoints),
            DeviceMatch::Matched(&endpoints[2])
        );
        // Unique friendly-name substring.
        assert_eq!(
            match_device("Headphones", &endpoints),
            DeviceMatch::Matched(&endpoints[1])
        );
        // Ambiguous substring.
        assert_eq!(
            match_device("USB Audio", &endpoints),
            DeviceMatch::Ambiguous(vec![&endpoints[0], &endpoints[1]])
        );
        // Missing / empty.
        assert_eq!(match_device("Bluetooth", &endpoints), DeviceMatch::NotFound);
        assert_eq!(match_device("   ", &endpoints), DeviceMatch::NotFound);
    }

    #[test]
    fn format_xaudio2_device_path_wraps_endpoint_id() {
        let id = "{0.0.0.00000000}.{aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}";
        assert_eq!(
            format_xaudio2_device_path(id),
            r"\\?\SWD#MMDEVAPI#{0.0.0.00000000}.{aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}#{e6327cad-dcec-4949-ae8a-991e976a79d2}"
        );
    }

    // --- Controller state machine tests with FakeBackend ---

    #[derive(Debug, Clone, PartialEq)]
    enum Event {
        ListSessions,
        SetVolume(String, u32), // scalar * 100 rounded
        SetMute(String, bool),
        WriteFlag,
        RemoveFlag,
        SetReverb(bool),
    }

    struct FakeBackend {
        sessions: Vec<String>,
        focused: bool,
        flag_exists: bool,
        list_error: Option<i32>,
        volume_error: Option<i32>,
        mute_error: Option<i32>,
        events: Vec<Event>,
    }

    impl FakeBackend {
        fn new(sessions: &[&str]) -> Self {
            Self {
                sessions: sessions.iter().map(|s| (*s).to_string()).collect(),
                focused: true,
                flag_exists: false,
                list_error: None,
                volume_error: None,
                mute_error: None,
                events: Vec::new(),
            }
        }
    }

    impl CoreAudioBackend for FakeBackend {
        fn list_own_sessions(&mut self) -> Result<Vec<String>, i32> {
            self.events.push(Event::ListSessions);
            if let Some(hr) = self.list_error {
                return Err(hr);
            }
            Ok(self.sessions.clone())
        }

        fn set_session_volume(&mut self, instance_id: &str, scalar: f32) -> Result<(), i32> {
            self.events
                .push(Event::SetVolume(instance_id.to_string(), (scalar * 100.0).round() as u32));
            if let Some(hr) = self.volume_error {
                return Err(hr);
            }
            Ok(())
        }

        fn set_session_mute(&mut self, instance_id: &str, muted: bool) -> Result<(), i32> {
            self.events.push(Event::SetMute(instance_id.to_string(), muted));
            if let Some(hr) = self.mute_error {
                return Err(hr);
            }
            Ok(())
        }

        fn is_focused(&mut self) -> bool {
            self.focused
        }

        fn write_muted_flag(&mut self) {
            self.flag_exists = true;
            self.events.push(Event::WriteFlag);
        }

        fn remove_muted_flag(&mut self) {
            self.flag_exists = false;
            self.events.push(Event::RemoveFlag);
        }

        fn muted_flag_exists(&mut self) -> bool {
            self.flag_exists
        }

        fn set_reverb_dsp(&mut self, enabled: bool) {
            self.events.push(Event::SetReverb(enabled));
        }
    }

    #[test]
    fn controller_applies_volume_once_per_session_preserves_mixer_and_updates_on_change() {
        let mut backend = FakeBackend::new(&["sess-1"]);
        let mut ctrl = Controller::new(
            EnvConfig {
                volume: Some(80),
                mute_unfocused: false,
                reverb_dsp: None,
            },
            AudioIni::default(),
        );
        let t0 = Instant::now();

        // First tick discovers sess-1 and sets volume to 80.
        ctrl.tick(&mut backend, t0);
        assert_eq!(
            backend.events,
            vec![Event::ListSessions, Event::SetVolume("sess-1".into(), 80)]
        );
        backend.events.clear();

        // Subsequent 1 s scans must NOT re-apply volume to sess-1 (preserves manual mixer tweaks).
        ctrl.tick(&mut backend, t0 + Duration::from_secs(1));
        assert_eq!(backend.events, vec![Event::ListSessions]);
        backend.events.clear();

        // A new session appears: only the new session receives volume.
        backend.sessions.push("sess-2".into());
        ctrl.tick(&mut backend, t0 + Duration::from_secs(2));
        assert_eq!(
            backend.events,
            vec![Event::ListSessions, Event::SetVolume("sess-2".into(), 80)]
        );
        backend.events.clear();

        // Live audio.ini changes volume to 45 and turns reverb off: both sessions update.
        ctrl.update_ini(
            AudioIni {
                volume: Some(45),
                mute_unfocused: None,
                reverb_dsp: Some(false),
            },
            &mut backend,
        );
        ctrl.tick(&mut backend, t0 + Duration::from_millis(2250));
        assert_eq!(
            backend.events,
            vec![
                Event::SetReverb(false),
                Event::SetVolume("sess-1".into(), 45),
                Event::SetVolume("sess-2".into(), 45),
            ]
        );
    }

    #[test]
    fn controller_mute_hysteresis_instant_unmute_and_crash_marker_order() {
        let mut backend = FakeBackend::new(&["sess-1"]);
        let mut ctrl = Controller::new(
            EnvConfig {
                volume: None,
                mute_unfocused: true,
                reverb_dsp: None,
            },
            AudioIni::default(),
        );
        let t0 = Instant::now();

        // Focused initial tick: scans sessions, does not mute.
        ctrl.tick(&mut backend, t0);
        assert_eq!(backend.events, vec![Event::ListSessions]);
        assert!(!backend.flag_exists);
        backend.events.clear();

        // 1st unfocused poll (250 ms): still not muted.
        backend.focused = false;
        ctrl.tick(&mut backend, t0 + Duration::from_millis(250));
        assert!(backend.events.is_empty());
        assert!(!backend.flag_exists);

        // Brief focus return resets streak.
        backend.focused = true;
        ctrl.tick(&mut backend, t0 + Duration::from_millis(500));
        assert!(backend.events.is_empty());

        // 1st unfocused poll again (750 ms): still not muted.
        backend.focused = false;
        ctrl.tick(&mut backend, t0 + Duration::from_millis(750));
        assert!(backend.events.is_empty());

        // 2nd consecutive unfocused poll (1000 ms): writes flag BEFORE SetMute(true).
        ctrl.tick(&mut backend, t0 + Duration::from_millis(1000));
        assert_eq!(
            backend.events,
            vec![
                Event::ListSessions,
                Event::WriteFlag,
                Event::SetMute("sess-1".into(), true),
            ]
        );
        assert!(backend.flag_exists);
        backend.events.clear();

        // Instant unmute on 1st focused poll (1250 ms) and flag removed after unmute.
        backend.focused = true;
        ctrl.tick(&mut backend, t0 + Duration::from_millis(1250));
        assert_eq!(
            backend.events,
            vec![Event::SetMute("sess-1".into(), false), Event::RemoveFlag]
        );
        assert!(!backend.flag_exists);
    }

    #[test]
    fn controller_backs_off_five_seconds_on_error_and_recovers() {
        let mut backend = FakeBackend::new(&["sess-1"]);
        backend.list_error = Some(0x8889_0010_u32 as i32); // AUDCLNT_E_SERVICE_NOT_RUNNING
        let mut ctrl = Controller::new(
            EnvConfig {
                volume: Some(60),
                mute_unfocused: false,
                reverb_dsp: None,
            },
            AudioIni::default(),
        );
        let t0 = Instant::now();

        ctrl.tick(&mut backend, t0);
        assert_eq!(backend.events, vec![Event::ListSessions]);
        assert_eq!(ctrl.logged_error_count(), 1);
        backend.events.clear();

        // During the 5 s backoff window, Core Audio is not polled.
        ctrl.tick(&mut backend, t0 + Duration::from_secs(1));
        ctrl.tick(&mut backend, t0 + Duration::from_secs(4));
        assert!(backend.events.is_empty());

        // At +5 s, retry runs; same HRESULT does not add a second distinct log entry.
        ctrl.tick(&mut backend, t0 + Duration::from_secs(5));
        assert_eq!(backend.events, vec![Event::ListSessions]);
        assert_eq!(ctrl.logged_error_count(), 1);
        backend.events.clear();

        // Recovery at +10 s applies volume and resumes 1 s cadence.
        backend.list_error = None;
        ctrl.tick(&mut backend, t0 + Duration::from_secs(10));
        assert_eq!(
            backend.events,
            vec![Event::ListSessions, Event::SetVolume("sess-1".into(), 60)]
        );
        backend.events.clear();

        ctrl.tick(&mut backend, t0 + Duration::from_secs(11));
        assert_eq!(backend.events, vec![Event::ListSessions]);
    }

    #[test]
    fn controller_recovers_crash_mute_marker_on_startup_and_unmutes_on_shutdown() {
        // Crash recovery when marker exists on startup.
        let mut backend = FakeBackend::new(&["sess-crash"]);
        backend.flag_exists = true;
        let mut ctrl = Controller::new(EnvConfig::default(), AudioIni::default());
        let t0 = Instant::now();

        ctrl.tick(&mut backend, t0);
        assert_eq!(
            backend.events,
            vec![
                Event::ListSessions,
                Event::SetMute("sess-crash".into(), false),
                Event::RemoveFlag,
            ]
        );
        assert!(!backend.flag_exists);

        // Shutdown while muted unmutes and clears marker.
        let mut backend2 = FakeBackend::new(&["sess-live"]);
        let mut ctrl2 = Controller::new(
            EnvConfig {
                volume: None,
                mute_unfocused: true,
                reverb_dsp: None,
            },
            AudioIni::default(),
        );
        backend2.focused = false;
        ctrl2.tick(&mut backend2, t0);
        ctrl2.tick(&mut backend2, t0 + Duration::from_millis(250));
        assert!(backend2.flag_exists);
        backend2.events.clear();

        ctrl2.shutdown(&mut backend2);
        assert_eq!(
            backend2.events,
            vec![
                Event::ListSessions,
                Event::SetMute("sess-live".into(), false),
                Event::RemoveFlag,
            ]
        );
        assert!(!backend2.flag_exists);
    }

    fn mute_unfocused_controller() -> Controller {
        Controller::new(
            EnvConfig {
                volume: None,
                mute_unfocused: true,
                reverb_dsp: None,
            },
            AudioIni::default(),
        )
    }

    #[test]
    fn controller_keeps_unreachable_muted_session_tracked_until_it_returns() {
        let mut backend = FakeBackend::new(&["sess-a", "sess-b"]);
        let mut ctrl = mute_unfocused_controller();
        let t0 = Instant::now();

        ctrl.tick(&mut backend, t0);
        backend.focused = false;
        ctrl.tick(&mut backend, t0 + Duration::from_millis(250));
        ctrl.tick(&mut backend, t0 + Duration::from_millis(1000));
        assert_eq!(
            backend.events,
            vec![
                Event::ListSessions,
                Event::ListSessions,
                Event::WriteFlag,
                Event::SetMute("sess-a".into(), true),
                Event::SetMute("sess-b".into(), true),
            ]
        );
        backend.events.clear();

        // sess-b's endpoint goes inactive while unfocused: it drops out of one scan.
        backend.sessions = vec!["sess-a".into()];
        ctrl.tick(&mut backend, t0 + Duration::from_millis(2000));
        assert_eq!(backend.events, vec![Event::ListSessions]);
        backend.events.clear();

        // Focus returns: only the reachable session can be unmuted, so the
        // crash marker must stay on disk and sess-b must stay tracked.
        backend.focused = true;
        ctrl.tick(&mut backend, t0 + Duration::from_millis(2250));
        assert_eq!(backend.events, vec![Event::SetMute("sess-a".into(), false)]);
        assert!(backend.flag_exists, "marker must survive while sess-b is still muted");
        backend.events.clear();

        // The endpoint comes back: sess-b is unmuted and only then is the marker removed.
        backend.sessions = vec!["sess-a".into(), "sess-b".into()];
        ctrl.tick(&mut backend, t0 + Duration::from_millis(3000));
        assert_eq!(
            backend.events,
            vec![
                Event::ListSessions,
                Event::SetMute("sess-b".into(), false),
                Event::RemoveFlag,
            ]
        );
        assert!(!backend.flag_exists);
        backend.events.clear();

        // Nothing left to unmute: later scans make no mute calls.
        ctrl.tick(&mut backend, t0 + Duration::from_millis(4000));
        assert_eq!(backend.events, vec![Event::ListSessions]);
    }

    #[test]
    fn controller_unmutes_immediately_on_focus_return_despite_scan_backoff() {
        let mut backend = FakeBackend::new(&["sess-1"]);
        let mut ctrl = mute_unfocused_controller();
        let t0 = Instant::now();

        ctrl.tick(&mut backend, t0);
        backend.focused = false;
        ctrl.tick(&mut backend, t0 + Duration::from_millis(250));
        ctrl.tick(&mut backend, t0 + Duration::from_millis(1000));
        assert!(backend.flag_exists);
        backend.events.clear();

        // One failed scan while unfocused starts the 5 s backoff.
        backend.list_error = Some(0x8889_0010_u32 as i32);
        ctrl.tick(&mut backend, t0 + Duration::from_millis(2000));
        assert_eq!(backend.events, vec![Event::ListSessions]);
        backend.events.clear();
        backend.list_error = None;

        // Still unfocused inside the backoff window: Core Audio is not polled.
        ctrl.tick(&mut backend, t0 + Duration::from_millis(2250));
        assert!(backend.events.is_empty());

        // Focus returns inside the backoff window: unmute runs on this very poll.
        backend.focused = true;
        ctrl.tick(&mut backend, t0 + Duration::from_millis(2500));
        assert_eq!(
            backend.events,
            vec![
                Event::ListSessions,
                Event::SetMute("sess-1".into(), false),
                Event::RemoveFlag,
            ]
        );
        assert!(!backend.flag_exists);
        backend.events.clear();

        // Mute again, then make the unmute attempt itself fail.
        backend.focused = false;
        ctrl.tick(&mut backend, t0 + Duration::from_millis(3250));
        ctrl.tick(&mut backend, t0 + Duration::from_millis(3500));
        assert!(backend.events.contains(&Event::SetMute("sess-1".into(), true)));
        backend.events.clear();
        backend.mute_error = Some(E_FAIL);
        backend.focused = true;
        ctrl.tick(&mut backend, t0 + Duration::from_millis(3750));
        assert_eq!(backend.events, vec![Event::SetMute("sess-1".into(), false)]);
        backend.events.clear();

        // A failed unmute backs off for the full 5 s: no tight retry loop.
        ctrl.tick(&mut backend, t0 + Duration::from_millis(4000));
        ctrl.tick(&mut backend, t0 + Duration::from_millis(8500));
        assert!(backend.events.is_empty());
        assert!(backend.flag_exists);

        backend.mute_error = None;
        ctrl.tick(&mut backend, t0 + Duration::from_millis(8750));
        assert_eq!(
            backend.events,
            vec![
                Event::ListSessions,
                Event::SetMute("sess-1".into(), false),
                Event::RemoveFlag,
            ]
        );
    }

    #[test]
    fn controller_shutdown_keeps_marker_when_exit_unmute_fails_or_session_unreachable() {
        let t0 = Instant::now();

        // SetMute(false) fails on exit: marker stays for startup recovery.
        let mut backend = FakeBackend::new(&["sess-live"]);
        let mut ctrl = mute_unfocused_controller();
        backend.focused = false;
        ctrl.tick(&mut backend, t0);
        ctrl.tick(&mut backend, t0 + Duration::from_millis(250));
        assert!(backend.flag_exists);
        backend.events.clear();
        backend.mute_error = Some(E_FAIL);
        ctrl.shutdown(&mut backend);
        assert_eq!(
            backend.events,
            vec![Event::ListSessions, Event::SetMute("sess-live".into(), false)]
        );
        assert!(backend.flag_exists, "failed exit unmute must leave the marker");

        // A tracked muted session is missing from the exit scan: marker stays.
        let mut backend2 = FakeBackend::new(&["sess-a", "sess-b"]);
        let mut ctrl2 = mute_unfocused_controller();
        backend2.focused = false;
        ctrl2.tick(&mut backend2, t0);
        ctrl2.tick(&mut backend2, t0 + Duration::from_millis(250));
        assert!(backend2.flag_exists);
        backend2.events.clear();
        backend2.sessions = vec!["sess-a".into()];
        ctrl2.shutdown(&mut backend2);
        assert_eq!(
            backend2.events,
            vec![Event::ListSessions, Event::SetMute("sess-a".into(), false)]
        );
        assert!(backend2.flag_exists, "unreachable muted session must leave the marker");
    }

    /// Contract: a session muted while unfocused that never reappears keeps
    /// `audio-muted.flag` through an otherwise clean exit (no unmute failed),
    /// and the next launch's startup recovery unmutes the title's sessions and
    /// removes the marker.
    #[test]
    fn muted_session_that_never_returns_keeps_marker_through_clean_exit_and_next_launch_heals_it() {
        let t0 = Instant::now();
        let mut backend = FakeBackend::new(&["sess-gone"]);
        let mut ctrl = mute_unfocused_controller();
        backend.focused = false;
        ctrl.tick(&mut backend, t0);
        ctrl.tick(&mut backend, t0 + Duration::from_millis(250));
        assert!(backend.flag_exists);

        // The muted session's endpoint goes away and never comes back; the
        // title then exits cleanly with no session left to unmute.
        backend.sessions.clear();
        backend.events.clear();
        ctrl.shutdown(&mut backend);
        assert_eq!(backend.events, vec![Event::ListSessions]);
        assert!(backend.flag_exists, "the marker outlives a clean exit");

        // Next launch: the marker is on disk and the title's audio session is
        // back, so startup recovery unmutes it and only then drops the marker.
        backend.sessions = vec!["sess-next".into()];
        backend.focused = true;
        backend.events.clear();
        let mut next = Controller::new(EnvConfig::default(), AudioIni::default());
        next.tick(&mut backend, t0 + Duration::from_secs(60));
        assert_eq!(
            backend.events,
            vec![
                Event::ListSessions,
                Event::SetMute("sess-next".into(), false),
                Event::RemoveFlag,
            ]
        );
        assert!(!backend.flag_exists);
    }

    // --- audio.ini live-reload watcher tests ---

    fn ini_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "larp-audio-ini-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    #[test]
    fn ini_watcher_reads_unchanged_oversized_audio_ini_only_once() {
        let dir = ini_test_dir("oversized");
        let path = dir.join(AUDIO_INI_FILE);
        let mut body = b"Volume=40\n".to_vec();
        body.resize(20 * 1024, b'#');
        fs::write(&path, &body).expect("write oversized ini");

        let mut watcher = IniWatcher::default();
        for _ in 0..3 {
            assert_eq!(watcher.poll(&path), None);
        }
        assert_eq!(watcher.reads, 1, "unchanged oversized audio.ini must be read once");

        // Fixing the file changes its stat and is picked up.
        fs::write(&path, b"Volume=40\n").expect("rewrite ini");
        assert_eq!(watcher.poll(&path).and_then(|ini| ini.volume), Some(40));
        assert_eq!(watcher.reads, 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ini_watcher_reads_unchanged_non_utf8_audio_ini_only_once() {
        let dir = ini_test_dir("non-utf8");
        let path = dir.join(AUDIO_INI_FILE);
        fs::write(&path, b"Volume=\xff\xfe50\n").expect("write non-UTF-8 ini");

        let mut watcher = IniWatcher::default();
        for _ in 0..3 {
            assert_eq!(watcher.poll(&path), None);
        }
        assert_eq!(watcher.reads, 1, "unchanged non-UTF-8 audio.ini must be read once");

        fs::write(&path, b"Volume=55\nMuteUnfocused=1\n").expect("rewrite ini");
        let parsed = watcher.poll(&path).expect("valid ini applies");
        assert_eq!(parsed.volume, Some(55));
        assert_eq!(parsed.mute_unfocused, Some(true));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ini_watcher_retries_transient_read_errors_without_caching_stat() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = ini_test_dir("transient");
        let path = dir.join(AUDIO_INI_FILE);
        fs::write(&path, b"Volume=30\n").expect("write ini");

        // An exclusive handle (share mode 0) makes the read fail with a
        // sharing violation, as a mid-write editor can.
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .expect("open exclusive");
        let mut watcher = IniWatcher::default();
        assert_eq!(watcher.poll(&path), None);
        assert_eq!(watcher.poll(&path), None);
        assert_eq!(watcher.reads, 2, "a transient error must not cache the stat");
        drop(lock);

        assert_eq!(watcher.poll(&path).and_then(|ini| ini.volume), Some(30));
        assert_eq!(watcher.poll(&path), None);
        assert_eq!(watcher.reads, 3);

        // Deleting the file resets to defaults once.
        fs::remove_file(&path).expect("remove ini");
        assert_eq!(watcher.poll(&path), Some(AudioIni::default()));
        assert_eq!(watcher.poll(&path), None);
        let _ = fs::remove_dir_all(&dir);
    }

    // --- XAudio2 13-slot COM vtable shim tests ---

    #[repr(C)]
    struct FakeXAudio2 {
        vtable: &'static IXAudio2Vtbl,
        ref_count: AtomicU32,
        fail_non_null_device: bool,
        mastering_device_calls: Mutex<Vec<Option<String>>>,
        start_calls: AtomicU32,
        stop_calls: AtomicU32,
        commit_sets: Mutex<Vec<u32>>,
        released_to_zero: AtomicBool,
    }

    unsafe fn wide_to_option_string(ptr: *const u16) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        // SAFETY: NUL-terminated UTF-16 string in test.
        while unsafe { *ptr.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: slice of length `len` before NUL terminator.
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        Some(String::from_utf16_lossy(slice))
    }

    unsafe extern "system" fn fake_qi(
        _this: *mut c_void,
        _riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        if !ppv.is_null() {
            // SAFETY: checked non-null.
            unsafe { ppv.write(std::ptr::null_mut()) };
        }
        0x8000_4002_u32 as i32 // E_NOINTERFACE
    }

    unsafe extern "system" fn fake_add_ref(this: *mut c_void) -> u32 {
        // SAFETY: `this` points to `FakeXAudio2`.
        unsafe { (*this.cast::<FakeXAudio2>()).ref_count.fetch_add(1, Ordering::Relaxed) + 1 }
    }

    unsafe extern "system" fn fake_release(this: *mut c_void) -> u32 {
        // SAFETY: `this` points to `FakeXAudio2`.
        let fake = unsafe { &*this.cast::<FakeXAudio2>() };
        let prev = fake.ref_count.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            fake.released_to_zero.store(true, Ordering::Release);
            0
        } else {
            prev.saturating_sub(1)
        }
    }

    unsafe extern "system" fn fake_reg_cb(_this: *mut c_void, _cb: *mut c_void) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn fake_unreg_cb(_this: *mut c_void, _cb: *mut c_void) {}

    unsafe extern "system" fn fake_create_src(
        _this: *mut c_void,
        _out: *mut *mut c_void,
        _fmt: *const c_void,
        _flags: u32,
        _ratio: f32,
        _cb: *mut c_void,
        _sends: *const c_void,
        _fx: *const c_void,
    ) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn fake_create_submix(
        _this: *mut c_void,
        _out: *mut *mut c_void,
        _ch: u32,
        _rate: u32,
        _flags: u32,
        _stage: u32,
        _sends: *const c_void,
        _fx: *const c_void,
    ) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn fake_create_mastering(
        this: *mut c_void,
        pp_mastering: *mut *mut c_void,
        _ch: u32,
        _rate: u32,
        _flags: u32,
        sz_device_id: *const u16,
        _fx: *const c_void,
        _cat: i32,
    ) -> HRESULT {
        // SAFETY: `this` points to `FakeXAudio2`.
        let fake = unsafe { &*this.cast::<FakeXAudio2>() };
        // SAFETY: `sz_device_id` is null or NUL-terminated UTF-16.
        let dev = unsafe { wide_to_option_string(sz_device_id) };
        let is_some = dev.is_some();
        fake.mastering_device_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(dev);
        if fake.fail_non_null_device && is_some {
            return E_FAIL;
        }
        if !pp_mastering.is_null() {
            // SAFETY: non-null test out pointer.
            unsafe { pp_mastering.write(0x1234_usize as *mut c_void) };
        }
        S_OK
    }

    unsafe extern "system" fn fake_start(this: *mut c_void) -> HRESULT {
        // SAFETY: `this` points to `FakeXAudio2`.
        unsafe { (*this.cast::<FakeXAudio2>()).start_calls.fetch_add(1, Ordering::Relaxed) };
        S_OK
    }

    unsafe extern "system" fn fake_stop(this: *mut c_void) {
        // SAFETY: `this` points to `FakeXAudio2`.
        unsafe { (*this.cast::<FakeXAudio2>()).stop_calls.fetch_add(1, Ordering::Relaxed) };
    }

    unsafe extern "system" fn fake_commit(this: *mut c_void, op_set: u32) -> HRESULT {
        // SAFETY: `this` points to `FakeXAudio2`.
        unsafe {
            (*this.cast::<FakeXAudio2>())
                .commit_sets
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(op_set);
        }
        S_OK
    }

    unsafe extern "system" fn fake_perf(_this: *mut c_void, _out: *mut c_void) {}

    unsafe extern "system" fn fake_debug(
        _this: *mut c_void,
        _cfg: *const c_void,
        _reserved: *const c_void,
    ) {
    }

    static FAKE_VTBL: IXAudio2Vtbl = IXAudio2Vtbl {
        query_interface: fake_qi,
        add_ref: fake_add_ref,
        release: fake_release,
        register_for_callbacks: fake_reg_cb,
        unregister_for_callbacks: fake_unreg_cb,
        create_source_voice: fake_create_src,
        create_submix_voice: fake_create_submix,
        create_mastering_voice: fake_create_mastering,
        start_engine: fake_start,
        stop_engine: fake_stop,
        commit_changes: fake_commit,
        get_performance_data: fake_perf,
        set_debug_configuration: fake_debug,
    };

    #[test]
    fn xaudio2_vtable_size_matches_windows_crate_ixaudio2_vtbl() {
        assert_eq!(
            std::mem::size_of::<IXAudio2Vtbl>(),
            std::mem::size_of::<windows::Win32::Media::Audio::XAudio2::IXAudio2_Vtbl>(),
            "IXAudio2Vtbl must match exact 13-slot IXAudio2_Vtbl layout"
        );
        assert_eq!(
            std::mem::size_of::<IXAudio2Vtbl>(),
            13 * std::mem::size_of::<usize>()
        );
    }

    #[test]
    fn xaudio2_shim_replaces_null_preserves_explicit_retries_on_failure_and_releases_cleanly() {
        let target = format_xaudio2_device_path("{0.0.0.00000000}.{11111111-2222-3333-4444-555555555555}");

        // 1) Null szDeviceId is replaced; non-null szDeviceId is preserved; forwarding + Release work.
        let mut fake = FakeXAudio2 {
            vtable: &FAKE_VTBL,
            ref_count: AtomicU32::new(1),
            fail_non_null_device: false,
            mastering_device_calls: Mutex::new(Vec::new()),
            start_calls: AtomicU32::new(0),
            stop_calls: AtomicU32::new(0),
            commit_sets: Mutex::new(Vec::new()),
            released_to_zero: AtomicBool::new(false),
        };
        let shim = wrap_xaudio2((&mut fake as *mut FakeXAudio2).cast(), Some(&target));
        let vtbl = unsafe { inner_vtbl(shim) };

        let mut out = std::ptr::null_mut();
        let hr = unsafe {
            (vtbl.create_mastering_voice)(
                shim,
                &mut out,
                2,
                48_000,
                0,
                std::ptr::null(),
                std::ptr::null(),
                6,
            )
        };
        assert_eq!(hr, S_OK);
        assert_eq!(out as usize, 0x1234);

        let explicit: Vec<u16> = "explicit-dev".encode_utf16().chain([0]).collect();
        let hr = unsafe {
            (vtbl.create_mastering_voice)(
                shim,
                &mut out,
                2,
                48_000,
                0,
                explicit.as_ptr(),
                std::ptr::null(),
                6,
            )
        };
        assert_eq!(hr, S_OK);

        assert_eq!(unsafe { (vtbl.start_engine)(shim) }, S_OK);
        unsafe { (vtbl.stop_engine)(shim) };
        assert_eq!(unsafe { (vtbl.commit_changes)(shim, 42) }, S_OK);

        // QI for IXAudio2 returns shim itself and bumps refcount.
        let mut qi_out = std::ptr::null_mut();
        assert_eq!(unsafe { (vtbl.query_interface)(shim, &IXAudio2::IID, &mut qi_out) }, S_OK);
        assert_eq!(qi_out, shim);
        assert_eq!(unsafe { (vtbl.release)(qi_out) }, 1);
        assert!(!fake.released_to_zero.load(Ordering::Acquire));

        // Final Release frees shim and releases inner.
        assert_eq!(unsafe { (vtbl.release)(shim) }, 0);
        assert!(fake.released_to_zero.load(Ordering::Acquire));
        assert_eq!(fake.start_calls.load(Ordering::Relaxed), 1);
        assert_eq!(fake.stop_calls.load(Ordering::Relaxed), 1);
        assert_eq!(*fake.commit_sets.lock().unwrap(), vec![42]);
        assert_eq!(
            *fake.mastering_device_calls.lock().unwrap(),
            vec![Some(target.clone()), Some("explicit-dev".to_string())]
        );

        // 2) Failure with target device retries once with null and succeeds.
        let mut fake_fail = FakeXAudio2 {
            vtable: &FAKE_VTBL,
            ref_count: AtomicU32::new(1),
            fail_non_null_device: true,
            mastering_device_calls: Mutex::new(Vec::new()),
            start_calls: AtomicU32::new(0),
            stop_calls: AtomicU32::new(0),
            commit_sets: Mutex::new(Vec::new()),
            released_to_zero: AtomicBool::new(false),
        };
        let shim2 = wrap_xaudio2((&mut fake_fail as *mut FakeXAudio2).cast(), Some(&target));
        let vtbl2 = unsafe { inner_vtbl(shim2) };
        let mut out2 = std::ptr::null_mut();
        let hr2 = unsafe {
            (vtbl2.create_mastering_voice)(
                shim2,
                &mut out2,
                2,
                48_000,
                0,
                std::ptr::null(),
                std::ptr::null(),
                6,
            )
        };
        assert_eq!(hr2, S_OK);
        assert_eq!(out2 as usize, 0x1234);
        assert_eq!(unsafe { (vtbl2.release)(shim2) }, 0);
        assert!(fake_fail.released_to_zero.load(Ordering::Acquire));
        assert_eq!(
            *fake_fail.mastering_device_calls.lock().unwrap(),
            vec![Some(target), None]
        );
    }

    // --- XAudio2CreateWithVersionInfo forwarding and unrouted variants ---

    fn new_fake_xaudio2() -> FakeXAudio2 {
        FakeXAudio2 {
            vtable: &FAKE_VTBL,
            ref_count: AtomicU32::new(1),
            fail_non_null_device: false,
            mastering_device_calls: Mutex::new(Vec::new()),
            start_calls: AtomicU32::new(0),
            stop_calls: AtomicU32::new(0),
            commit_sets: Mutex::new(Vec::new()),
            released_to_zero: AtomicBool::new(false),
        }
    }

    /// What the fake host `XAudio2CreateWithVersionInfo` saw and returns.
    struct FakeHostCreate {
        calls: Mutex<Vec<(usize, u32, u32, u32)>>,
        engine: std::sync::atomic::AtomicUsize,
        result: std::sync::atomic::AtomicI32,
    }

    static FAKE_HOST_CREATE: FakeHostCreate = FakeHostCreate {
        calls: Mutex::new(Vec::new()),
        engine: std::sync::atomic::AtomicUsize::new(0),
        result: std::sync::atomic::AtomicI32::new(S_OK),
    };

    unsafe extern "system" fn fake_host_create_with_version_info(
        pp: *mut *mut c_void,
        flags: u32,
        processor: u32,
        ntddi: u32,
    ) -> HRESULT {
        FAKE_HOST_CREATE
            .calls
            .lock()
            .unwrap()
            .push((pp as usize, flags, processor, ntddi));
        let hr = FAKE_HOST_CREATE.result.load(Ordering::SeqCst);
        if hr >= 0 {
            // SAFETY: the test passes a valid out pointer.
            unsafe { pp.write(FAKE_HOST_CREATE.engine.load(Ordering::SeqCst) as *mut c_void) };
        }
        hr
    }

    #[test]
    fn create_with_version_info_forwards_all_four_arguments_and_routes_the_engine() {
        let target = format_xaudio2_device_path("{0.0.0.00000000}.{aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}");
        let mut fake = new_fake_xaudio2();
        let fake_ptr = (&mut fake as *mut FakeXAudio2).cast::<c_void>();
        FAKE_HOST_CREATE.engine.store(fake_ptr as usize, Ordering::SeqCst);

        // 1) Success with a configured device: every argument reaches the host
        //    unchanged and the caller gets the shim, which targets the device.
        FAKE_HOST_CREATE.result.store(S_OK, Ordering::SeqCst);
        let mut engine: *mut c_void = std::ptr::null_mut();
        let pp = &mut engine as *mut *mut c_void;
        let hr = unsafe {
            create_with_version_info_via(
                fake_host_create_with_version_info,
                pp,
                0x8000,
                0x0000_0001,
                0x0A00_000C,
                || Some(target.clone()),
            )
        };
        assert_eq!(hr, S_OK);
        assert_eq!(
            *FAKE_HOST_CREATE.calls.lock().unwrap(),
            vec![(pp as usize, 0x8000, 0x0000_0001, 0x0A00_000C)]
        );
        assert!(!engine.is_null());
        assert_ne!(engine, fake_ptr, "a configured device must hand back the shim");
        let vtbl = unsafe { inner_vtbl(engine) };
        let mut voice = std::ptr::null_mut();
        let hr = unsafe {
            (vtbl.create_mastering_voice)(
                engine,
                &mut voice,
                2,
                48_000,
                0,
                std::ptr::null(),
                std::ptr::null(),
                6,
            )
        };
        assert_eq!(hr, S_OK);
        assert_eq!(*fake.mastering_device_calls.lock().unwrap(), vec![Some(target.clone())]);
        assert_eq!(unsafe { (vtbl.release)(engine) }, 0);
        assert!(fake.released_to_zero.load(Ordering::Acquire));

        // 2) No device resolved: the host engine is handed back untouched.
        let mut fake2 = new_fake_xaudio2();
        let fake2_ptr = (&mut fake2 as *mut FakeXAudio2).cast::<c_void>();
        FAKE_HOST_CREATE.engine.store(fake2_ptr as usize, Ordering::SeqCst);
        let mut engine2: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            create_with_version_info_via(
                fake_host_create_with_version_info,
                &mut engine2,
                0,
                0x0000_0001,
                0x0A00_000F,
                || None,
            )
        };
        assert_eq!(hr, S_OK);
        assert_eq!(engine2, fake2_ptr);

        // 3) Host failure: its HRESULT passes through, nothing is wrapped and
        //    the device is never looked up.
        FAKE_HOST_CREATE.result.store(E_FAIL, Ordering::SeqCst);
        let mut engine3: *mut c_void = std::ptr::null_mut();
        let looked_up = AtomicBool::new(false);
        let hr = unsafe {
            create_with_version_info_via(
                fake_host_create_with_version_info,
                &mut engine3,
                0,
                0,
                0,
                || {
                    looked_up.store(true, Ordering::SeqCst);
                    Some(target.clone())
                },
            )
        };
        assert_eq!(hr, E_FAIL);
        assert!(engine3.is_null());
        assert!(!looked_up.load(Ordering::SeqCst));
        assert_eq!(FAKE_HOST_CREATE.calls.lock().unwrap().len(), 3);
    }

    #[test]
    fn unrouted_xaudio2_create_variants_warn_once_each_only_while_device_routing_is_on() {
        // Not in the public SDK `xaudio2.h`, so their arguments cannot be
        // forwarded faithfully: left to the host, and flagged.
        assert!(is_unrouted_create_export("xaudio2_9.dll", "XAudio2CreateWithSharedContexts"));
        assert!(is_unrouted_create_export("XAudio2_9.DLL", "XAudio2CreateV2_9"));
        for routed in ROUTED_CREATE_EXPORTS {
            assert!(!is_unrouted_create_export("xaudio2_9.dll", routed));
        }
        assert!(!is_unrouted_create_export("xaudio2_9.dll", "#1"));
        assert!(!is_unrouted_create_export("xaudio2_9.dll", "CreateAudioReverb"));
        assert!(!is_unrouted_create_export("xaudio2_8.dll", "XAudio2CreateV2_9"));
        assert!(!is_unrouted_create_export("kernel32.dll", "XAudio2CreateWithSharedContexts"));

        let seen = Mutex::new(HashSet::new());
        // Routing off: never a warning, and nothing is remembered.
        assert!(!unrouted_warning_due(&seen, false, "xaudio2_9.dll", "XAudio2CreateV2_9"));
        // Routing on: once per variant.
        assert!(unrouted_warning_due(&seen, true, "xaudio2_9.dll", "XAudio2CreateV2_9"));
        assert!(!unrouted_warning_due(&seen, true, "xaudio2_9.dll", "XAudio2CreateV2_9"));
        assert!(!unrouted_warning_due(&seen, true, "XAUDIO2_9.dll", "XAudio2CreateV2_9"));
        assert!(unrouted_warning_due(
            &seen,
            true,
            "xaudio2_9.dll",
            "XAudio2CreateWithSharedContexts"
        ));
        assert!(!unrouted_warning_due(
            &seen,
            true,
            "xaudio2_9.dll",
            "XAudio2CreateWithSharedContexts"
        ));
        // Routed exports never warn.
        assert!(!unrouted_warning_due(&seen, true, "xaudio2_9.dll", "XAudio2CreateWithVersionInfo"));
        assert!(!unrouted_warning_due(&seen, true, "xaudio2_9.dll", "XAudio2Create"));
    }

    /// The SDK import library binds every `xaudio2_9.dll` export by ordinal
    /// (`XAudio2Create` #1, `XAudio2CreateV2_9` #8,
    /// `XAudio2CreateWithVersionInfo` #9, `XAudio2CreateWithSharedContexts`
    /// #10), so an ordinal import or `GetProcAddress` by ordinal of an unrouted
    /// variant warns like its name, and shares its name's once-only warning.
    #[test]
    fn unrouted_create_ordinals_warn_like_their_names() {
        assert!(is_unrouted_create_export("xaudio2_9.dll", "#8"));
        assert!(is_unrouted_create_export("XAUDIO2_9.DLL", "#10"));
        assert!(!is_unrouted_create_export("xaudio2_9.dll", "#1"));
        assert!(!is_unrouted_create_export("xaudio2_9.dll", "#9"));
        assert!(!is_unrouted_create_export("xaudio2_9.dll", "#2"));
        assert!(!is_unrouted_create_export("xaudio2_8.dll", "#8"));
        assert!(!is_unrouted_create_export("acphal.dll", "#10"));

        let seen = Mutex::new(HashSet::new());
        assert!(unrouted_warning_due(&seen, true, "xaudio2_9.dll", "#8"));
        assert!(!unrouted_warning_due(&seen, true, "xaudio2_9.dll", "XAudio2CreateV2_9"));
        assert!(unrouted_warning_due(
            &seen,
            true,
            "xaudio2_9.dll",
            "XAudio2CreateWithSharedContexts"
        ));
        assert!(!unrouted_warning_due(&seen, true, "xaudio2_9.dll", "#10"));
        assert!(!unrouted_warning_due(&seen, true, "xaudio2_9.dll", "#9"));
        assert!(!unrouted_warning_due(&seen, false, "xaudio2_9.dll", "#8"));
    }

    // --- XAudio2CreateWithVersionInfo on a host without that export ---

    /// What the fake host `XAudio2Create` saw.
    static FAKE_PLAIN_CALLS: Mutex<Vec<(usize, u32, u32)>> = Mutex::new(Vec::new());
    static FAKE_PLAIN_ENGINE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    unsafe extern "system" fn fake_host_plain_create(
        pp: *mut *mut c_void,
        flags: u32,
        processor: u32,
    ) -> HRESULT {
        FAKE_PLAIN_CALLS.lock().unwrap().push((pp as usize, flags, processor));
        // SAFETY: the test passes a valid out pointer.
        unsafe { pp.write(FAKE_PLAIN_ENGINE.load(Ordering::SeqCst) as *mut c_void) };
        S_OK
    }

    static PRESENT_WITH_VERSION_CALLS: AtomicU32 = AtomicU32::new(0);

    /// A host `XAudio2CreateWithVersionInfo` that succeeds and leaves the
    /// caller's engine pointer as the test set it.
    unsafe extern "system" fn present_with_version_info(
        _pp: *mut *mut c_void,
        _flags: u32,
        _processor: u32,
        _ntddi: u32,
    ) -> HRESULT {
        PRESENT_WITH_VERSION_CALLS.fetch_add(1, Ordering::SeqCst);
        S_OK
    }

    /// Windows 10 before RS5 has no `XAudio2CreateWithVersionInfo`; the SDK's
    /// inline `XAudio2Create` then calls `XAudio2Create`. The hook does the
    /// same (dropping `ntddiVersion`) and still routes the engine.
    #[test]
    fn create_with_version_info_falls_back_to_host_xaudio2create_when_the_export_is_missing() {
        let target = format_xaudio2_device_path("{0.0.0.00000000}.{11111111-2222-3333-4444-555555555555}");
        let mut fake = new_fake_xaudio2();
        let fake_ptr = (&mut fake as *mut FakeXAudio2).cast::<c_void>();
        FAKE_PLAIN_ENGINE.store(fake_ptr as usize, Ordering::SeqCst);

        // 1) No host `XAudio2CreateWithVersionInfo`: host `XAudio2Create` gets
        //    the first three arguments and the caller gets the routed shim.
        let mut engine: *mut c_void = std::ptr::null_mut();
        let pp = &mut engine as *mut *mut c_void;
        let hr = unsafe {
            create_with_version_info_or_fallback(
                None,
                || Some(fake_host_plain_create as CreateFn),
                pp,
                0x8000,
                0x0000_0001,
                0x0A00_0005,
                || Some(target.clone()),
            )
        };
        assert_eq!(hr, S_OK);
        assert_eq!(*FAKE_PLAIN_CALLS.lock().unwrap(), vec![(pp as usize, 0x8000, 0x0000_0001)]);
        assert!(!engine.is_null());
        assert_ne!(engine, fake_ptr, "a configured device must hand back the shim");
        let vtbl = unsafe { inner_vtbl(engine) };
        let mut voice = std::ptr::null_mut();
        let hr = unsafe {
            (vtbl.create_mastering_voice)(
                engine,
                &mut voice,
                2,
                48_000,
                0,
                std::ptr::null(),
                std::ptr::null(),
                6,
            )
        };
        assert_eq!(hr, S_OK);
        assert_eq!(*fake.mastering_device_calls.lock().unwrap(), vec![Some(target.clone())]);
        assert_eq!(unsafe { (vtbl.release)(engine) }, 0);
        assert!(fake.released_to_zero.load(Ordering::Acquire));

        // 2) Neither export on the host: E_FAIL, the device is never looked up.
        let mut engine2: *mut c_void = std::ptr::null_mut();
        let looked_up = AtomicBool::new(false);
        let hr = unsafe {
            create_with_version_info_or_fallback(
                None,
                || None,
                &mut engine2,
                0,
                0x0000_0001,
                0x0A00_0005,
                || {
                    looked_up.store(true, Ordering::SeqCst);
                    Some(target.clone())
                },
            )
        };
        assert_eq!(hr, E_FAIL);
        assert!(engine2.is_null());
        assert!(!looked_up.load(Ordering::SeqCst));

        // 3) Export present: it is used and `XAudio2Create` is never resolved.
        let resolved_plain = AtomicBool::new(false);
        let mut fake3 = new_fake_xaudio2();
        let fake3_ptr = (&mut fake3 as *mut FakeXAudio2).cast::<c_void>();
        let mut engine3: *mut c_void = fake3_ptr;
        let hr = unsafe {
            create_with_version_info_or_fallback(
                Some(present_with_version_info),
                || {
                    resolved_plain.store(true, Ordering::SeqCst);
                    None
                },
                &mut engine3,
                0,
                0x0000_0001,
                0x0A00_000C,
                || None,
            )
        };
        assert_eq!(hr, S_OK);
        assert_eq!(PRESENT_WITH_VERSION_CALLS.load(Ordering::SeqCst), 1);
        assert!(!resolved_plain.load(Ordering::SeqCst));
        assert_eq!(engine3, fake3_ptr);
        assert_eq!(FAKE_PLAIN_CALLS.lock().unwrap().len(), 1);
    }
}
