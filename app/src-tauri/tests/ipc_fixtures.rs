//! IPC shape fixtures: one JSON sample of every struct a Tauri command returns to the UI.
//!
//! The samples are written to `app/tests/fixtures/ipc/<TypeName>.json`. The web UI's
//! `tests/ipcContract.test.ts` loads them and checks that every field its TypeScript
//! interfaces declare really exists in what the backend sends.
//!
//! - `cargo test` compares each sample with its fixture and fails on any drift.
//! - `UPDATE_IPC_FIXTURES=1 cargo test` rewrites the fixtures instead.
//!
//! Option fields carry `Some` values so the UI test can check their JSON types too.

use nohitch_control_deck_lib::dxgi_probe::{DiskSpaceStatus, HardwareProbe, VramTier};
use nohitch_control_deck_lib::launcher::{LaunchOutcome, RuntimeProcessStatus};
use nohitch_control_deck_lib::nvidia_files::NvidiaFilesStatus;
use nohitch_control_deck_lib::prewarm::{PrewarmStage, PrewarmState, PrewarmStatus};
use nohitch_control_deck_lib::{
    ActionBindingSlots, ClearCacheResult, HostProbeReport, InputDevices, InputModeState,
    InputPadInfo, InputTestPress, InputTestStatus, KeymapState, SaveProfileResult, StallEnvelope,
    TelemetryEnvelope,
    HOST_PROBE_SCHEMA_VERSION, STALL_SCHEMA_VERSION, TELEMETRY_SCHEMA_VERSION,
};
use serde::Serialize;
use std::fs;
use std::path::PathBuf;

const STATE_DIR: &str = r"D:\NoHitchState";

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("ipc")
}

fn host_probe_report() -> HostProbeReport {
    let hardware = HardwareProbe {
        adapter_name: "Example GPU".into(),
        vendor_id: 0x10DE,
        vendor_profile: "nvidia-rtx".into(),
        dedicated_vram_mb: 8_192,
        total_ram_mb: 16_384,
        vram_tier: VramTier::Mid,
        d3d12_resource_binding_tier: 3,
        dxr_tier: "1.1".into(),
        shader_model: "6.6".into(),
        display_refresh_hz: 144.0,
        free_disk_gb: 250.5,
        disk_space_status: DiskSpaceStatus::Sufficient,
        state_dir: STATE_DIR.into(),
        probe_mode: "real_dxgi".into(),
    };
    HostProbeReport {
        schema: HOST_PROBE_SCHEMA_VERSION.into(),
        os: "windows".into(),
        arch: "x86_64".into(),
        cpu_logical_cores: 16,
        state_dir: STATE_DIR.into(),
        state_dir_writable: true,
        cache_dir: format!(r"{STATE_DIR}\shader-cache"),
        save_dir: format!(r"{STATE_DIR}\saves"),
        cache_save_isolated: false,
        cache_save_isolation_reason: Some(
            "refusing operation: cache_dir and save_dir point to the same directory".into(),
        ),
        install_dir: r"C:\Games\NoHitch".into(),
        install_dir_safe: true,
        install_dir_warning: None,
        adapter_name: hardware.adapter_name.clone(),
        vendor_id: hardware.vendor_id,
        vendor_tier: hardware.vendor_profile.clone(),
        vendor_profile: hardware.vendor_profile.clone(),
        dedicated_vram_mb: hardware.dedicated_vram_mb,
        total_ram_mb: hardware.total_ram_mb,
        vram_tier: hardware.vram_tier,
        d3d12_resource_binding_tier: hardware.d3d12_resource_binding_tier,
        dxr_tier: hardware.dxr_tier.clone(),
        shader_model: hardware.shader_model.clone(),
        display_refresh_hz: hardware.display_refresh_hz,
        free_disk_gb: hardware.free_disk_gb,
        disk_space_status: hardware.disk_space_status,
        probe_mode: hardware.probe_mode.clone(),
        runtime_exe_found: true,
        streamline_dlls_present: true,
        dlss_dll_present: true,
        fsr_dll_present: true,
        shader_replace_dir_count: 85,
        hardware,
    }
}

fn telemetry_envelope() -> TelemetryEnvelope {
    TelemetryEnvelope {
        connected: true,
        fresh: true,
        stale: false,
        age_ms: Some(1_200),
        runtime_pid: Some(4_242),
        source_path: format!(r"{STATE_DIR}\telemetry.v1.json"),
        error: Some("sample error text".into()),
        payload: Some(serde_json::json!({ "schema": TELEMETRY_SCHEMA_VERSION, "frames": 300 })),
    }
}

fn input_devices() -> InputDevices {
    InputDevices {
        pads: vec![
            InputPadInfo {
                family: "playstation".into(),
                name: "PlayStation controller".into(),
            },
            InputPadInfo {
                family: "xbox".into(),
                name: "Xbox controller".into(),
            },
        ],
        keyboard: true,
        mouse: true,
        remote_desktop: false,
        likely_family: "playstation".into(),
        source: "raw_input+xinput".into(),
    }
}

fn input_test_status() -> InputTestStatus {
    InputTestStatus {
        state: "live".into(),
        backend: "sdl3".into(),
        pads_open: true,
        held: vec![
            InputTestPress { family: "playstation".into(), input: "A".into() },
            InputTestPress { family: "playstation".into(), input: "LS Up".into() },
        ],
        pressed: vec![InputTestPress { family: "playstation".into(), input: "A".into() }],
        pads: vec![InputPadInfo {
            family: "playstation".into(),
            name: "PlayStation controller".into(),
        }],
        hint: Some("sdl_missing".into()),
    }
}

fn stall_envelope() -> StallEnvelope {
    StallEnvelope {
        present: true,
        fresh: true,
        age_ms: Some(800),
        runtime_pid: Some(4_242),
        source_path: format!(r"{STATE_DIR}\stall.v1.json"),
        error: Some("sample error text".into()),
        payload: Some(serde_json::json!({ "schema": STALL_SCHEMA_VERSION, "stalled_ms": 48.2 })),
    }
}

fn runtime_process_status() -> RuntimeProcessStatus {
    RuntimeProcessStatus {
        running: false,
        pid: Some(4_242),
        exit_code: Some(1),
        log_tail: vec!["runtime: sample output line".into()],
        log_path: format!(r"{STATE_DIR}\runtime-launch.log"),
    }
}

fn launch_outcome() -> LaunchOutcome {
    LaunchOutcome {
        status: RuntimeProcessStatus { running: true, exit_code: None, ..runtime_process_status() },
        warnings: vec!["XeSS has no Runtime support yet; LARP_UPSCALER not sent.".into()],
        sent_env: vec![("LARP_PIPELINE_WORKERS".into(), "8".into())],
    }
}

fn clear_cache_result() -> ClearCacheResult {
    ClearCacheResult {
        cache_dir: format!(r"{STATE_DIR}\shader-cache"),
        save_dir: format!(r"{STATE_DIR}\saves"),
        removed_files: 12,
        skipped_files: 2,
        reclaimed_bytes: 3_145_728,
    }
}

fn save_profile_result() -> SaveProfileResult {
    SaveProfileResult {
        profile_name: "stock-baseline".into(),
        path: format!(r"{STATE_DIR}\profiles\stock-baseline.json"),
        bytes_written: 512,
        atomic: true,
    }
}

fn input_mode_state() -> InputModeState {
    InputModeState {
        mode: "auto".into(),
        keymap_path: format!(r"{STATE_DIR}\bindings.ini"),
        read_only: false,
        error: Some("sample error text".into()),
    }
}

fn keymap_state() -> KeymapState {
    KeymapState {
        keymap_path: format!(r"{STATE_DIR}\bindings.ini"),
        exists: true,
        read_only: false,
        input_mode: "auto".into(),
        prompt_profile: "auto".into(),
        profile_indicator: true,
        menu_mouse: true,
        sensitivity: 0.045,
        aim_sensitivity: Some(0.0025),
        native_aim: true,
        invert_y: false,
        sprint_mode: "click".into(),
        bindings: vec![ActionBindingSlots {
            output: "A".into(),
            primary: Some("Enter".into()),
            secondary: Some("Space".into()),
            extra_count: 0,
        }],
        error_line: Some(2),
        error_line_text: Some("BadAction = ???".into()),
        error: Some("Keymap line 2 is invalid: BadAction = ???".into()),
    }
}

fn nvidia_files_status() -> NvidiaFilesStatus {
    NvidiaFilesStatus {
        ready: false,
        folder: format!(r"{STATE_DIR}\streamline"),
        missing: vec!["sl.interposer.dll".into()],
    }
}

/// What the UI sees of an idle pre-compile (the state its tab opens in). `message` is `None`
/// here: an idle count has nothing to say.
fn prewarm_status() -> PrewarmStatus {
    PrewarmStatus {
        state: PrewarmState::Idle,
        total: 83_530,
        warm: 81_200,
        remaining: 2_330,
        compute_remaining: 140,
        done: 0,
        rate_per_sec: 0.0,
        stage: PrewarmStage::Idle,
        compiled: 0,
        failed: 0,
        elapsed_ms: 0,
        message: None,
    }
}

fn pretty<T: Serialize>(value: &T) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("sample serializes");
    text.push('\n');
    text
}

/// (fixture name = Rust type name, pretty JSON of the sample)
fn samples() -> Vec<(&'static str, String)> {
    vec![
        ("HostProbeReport", pretty(&host_probe_report())),
        ("TelemetryEnvelope", pretty(&telemetry_envelope())),
        ("StallEnvelope", pretty(&stall_envelope())),
        ("RuntimeProcessStatus", pretty(&runtime_process_status())),
        ("LaunchOutcome", pretty(&launch_outcome())),
        ("ClearCacheResult", pretty(&clear_cache_result())),
        ("SaveProfileResult", pretty(&save_profile_result())),
        ("InputModeState", pretty(&input_mode_state())),
        ("KeymapState", pretty(&keymap_state())),
        ("InputDevices", pretty(&input_devices())),
        ("InputTestStatus", pretty(&input_test_status())),
        ("NvidiaFilesStatus", pretty(&nvidia_files_status())),
        ("PrewarmStatus", pretty(&prewarm_status())),
    ]
}

#[test]
fn ipc_fixtures_match_backend_serialization() {
    let dir = fixture_dir();
    let update = std::env::var("UPDATE_IPC_FIXTURES").is_ok_and(|v| v == "1");
    if update {
        fs::create_dir_all(&dir).expect("create fixture dir");
    }

    let mut drift = Vec::new();
    for (name, json) in samples() {
        let path = dir.join(format!("{name}.json"));
        if update {
            fs::write(&path, &json).expect("write fixture");
            continue;
        }
        let expected: serde_json::Value = serde_json::from_str(&json).expect("sample parses");
        match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(on_disk) if on_disk == expected => {}
                Ok(_) => drift.push(format!(
                    "{name}.json differs from the backend's serialization"
                )),
                Err(e) => drift.push(format!("{name}.json is not valid JSON: {e}")),
            },
            Err(_) => drift.push(format!("{name}.json is missing")),
        }
    }

    assert!(
        drift.is_empty(),
        "IPC fixtures in {} are out of date:\n  {}\nRun `UPDATE_IPC_FIXTURES=1 cargo test --test ipc_fixtures` in app/src-tauri, \
         then run `npx vitest run` in app/ to see whether the UI still matches.",
        dir.display(),
        drift.join("\n  ")
    );
}

#[test]
fn prewarm_status_fixture_round_trips_and_has_the_documented_shape() {
    let text = fs::read_to_string(fixture_dir().join("PrewarmStatus.json"))
        .expect("PrewarmStatus.json (UPDATE_IPC_FIXTURES=1 cargo test --test ipc_fixtures writes it)");
    let on_disk: PrewarmStatus = serde_json::from_str(&text).expect("the fixture is a PrewarmStatus");
    assert_eq!(on_disk, prewarm_status());
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    let keys: std::collections::BTreeSet<&str> =
        value.as_object().expect("an object").keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "compiled", "compute_remaining", "done", "elapsed_ms", "failed", "message", "rate_per_sec",
            "remaining", "stage", "state", "total", "warm",
        ]
        .into()
    );
    assert_eq!(value["state"], "idle");
    assert_eq!(value["stage"], "idle");
    assert!(value["message"].is_null());
    // A running state keeps the same fields, with the lower-case names the UI switches on.
    let mut running = on_disk.clone();
    running.state = PrewarmState::Running;
    running.stage = PrewarmStage::Compute;
    running.rate_per_sec = 12.5;
    running.message = Some("Stopped — completed shaders are saved.".into());
    let json = serde_json::to_value(&running).unwrap();
    assert_eq!((json["state"].as_str(), json["stage"].as_str()), (Some("running"), Some("compute")));
    assert_eq!(serde_json::from_value::<PrewarmStatus>(json).unwrap(), running);
}

#[test]
fn no_stale_ipc_fixtures() {
    let names: Vec<String> = samples()
        .into_iter()
        .map(|(name, _)| format!("{name}.json"))
        .collect();
    let Ok(entries) = fs::read_dir(fixture_dir()) else {
        return; // first run before UPDATE_IPC_FIXTURES=1; the drift test reports it
    };
    let stale: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|f| f.ends_with(".json") && !names.contains(f))
        .collect();
    assert!(
        stale.is_empty(),
        "fixtures with no backend sample (delete them or add a sample): {stale:?}"
    );
}

#[test]
fn host_probe_fixture_install_dir_state_is_consistent_and_unsafe_round_trips() {
    let sample = host_probe_report();
    assert!(sample.install_dir_safe);
    assert!(
        sample.install_dir_warning.is_none(),
        "safe install_dir fixture must pair with null warning"
    );

    let mut unsafe_sample = sample;
    unsafe_sample.install_dir = r"C:\Program Files\NoHitch".into();
    unsafe_sample.install_dir_safe = false;
    unsafe_sample.install_dir_warning = Some(
        r"NoHitch is inside Program Files, where Windows restricts write access. Move the folder to a plain local path like C:\Games\NoHitch."
            .into(),
    );
    let json = serde_json::to_string(&unsafe_sample).expect("unsafe report serializes");
    let round_tripped: HostProbeReport =
        serde_json::from_str(&json).expect("unsafe report deserializes");
    assert!(!round_tripped.install_dir_safe);
    assert_eq!(round_tripped.install_dir_warning, unsafe_sample.install_dir_warning);
}
