//! Golden files for the data the Runtime hands the Control Deck.
//!
//! Each case below builds a report with the Runtime's own types and writes
//! it with the Runtime's own writer (`TelemetrySnapshot::to_json`,
//! `StallReport::to_json`). The bytes are kept in
//! `app/tests/fixtures/runtime/<name>.json`, and the Control Deck's adapter
//! tests (`app/tests/runtimeFeed.test.ts`) read those same files. A change
//! to the writer fails here; a change to the adapter fails there.
//!
//! After a deliberate change to the format, rewrite the files with
//! `UPDATE_RUNTIME_FIXTURES=1 cargo test -p larp-core --test runtime_fixtures`
//! and update the Control Deck to match.

use std::path::{Path, PathBuf};

use larp_core::telemetry::{
    InputFamily, InputPad, InputTelemetry, PresentMode, SdlTypes, StallInputs, StallKind, StallReport, TelemetrySample, TelemetrySnapshot,
    UpscalerMode, WarningFlags, WatchdogState, classify_stall,
};

/// Set to `1` to write the files instead of comparing them.
const UPDATE_VAR: &str = "UPDATE_RUNTIME_FIXTURES";

/// The folder the Control Deck's tests read, from the repository's root.
const FIXTURE_DIR: &str = "app/tests/fixtures/runtime";

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(FIXTURE_DIR)
}

/// A stall's inputs with nothing wrong: a live window, plenty of commit, no
/// hang, free compile slots, a ticking mixer.
fn calm() -> StallInputs {
    StallInputs {
        fence_stuck_ms: 0,
        last_hr: 0,
        compiles_in_flight: 0,
        compile_slots: 8,
        compiles_queued: 0,
        window_alive: true,
        commit_avail_bytes: 8 << 30,
        audio_idle_ms: 0,
    }
}

/// A 120 Hz run with slow frames, ending on a frame that carries warnings
/// (one of them, `frame_gen_stuck`, has no Control Deck code). Every figure
/// the Control Deck reads differs from its fallback and from the others
/// (target 8.333 ms, not the 16.667 the Deck assumes when it is missing;
/// 1% low 50 fps, 0.1% low 40 fps, p95 jitter 1.667 ms), so a key renamed
/// or two keys swapped cannot pass unseen on the Control Deck's side.
fn frame_with_warnings() -> TelemetrySnapshot {
    let paced = |frame: u64, frame_time_us: u32| TelemetrySample {
        frame,
        timestamp_us: frame * 8_333,
        frame_time_us,
        ..TelemetrySample::ZERO
    };
    let mut samples: Vec<TelemetrySample> = (0..270).map(|k| paced(k, 8_333)).collect();
    samples.extend((270..295).map(|k| paced(k, 10_000)));
    samples.extend((295..298).map(|k| paced(k, 20_000)));
    samples.push(paced(298, 25_000));
    samples.push(TelemetrySample {
        frame: 299,
        timestamp_us: 2_590_000,
        frame_time_us: 8_400,
        cpu_submit_us: 2_100,
        gpu_busy_us: 6_500,
        pso_queue: 3,
        pso_in_flight: 2,
        vram_used_mib: 6_100,
        vram_budget_mib: 8_000,
        commit_avail_mib: 9_000,
        warnings: WarningFlags::COMMIT_LOW
            | WarningFlags::PSO_BACKLOG
            | WarningFlags::FRAME_GEN_STUCK,
        upscaler: UpscalerMode::Dlss,
        present: PresentMode::AllowTearing,
        watchdog: WatchdogState::Starving,
        generated_frames: 1,
    });
    TelemetrySnapshot::from_samples(&samples, 8.333, 2, 2_600_000)
}

/// What the Runtime writes before its first frame: statistics and `last` null.
fn no_frames_yet() -> TelemetrySnapshot {
    TelemetrySnapshot::from_samples(&[], 16.667, 0, 250_000)
}

/// A period with no frame (a loading screen) that still says what input
/// sees: a DualSense pressed last beside an Xbox pad, SDL types known.
fn input_no_frames() -> TelemetrySnapshot {
    TelemetrySnapshot {
        input: Some(InputTelemetry {
            active_family: InputFamily::PlayStation,
            mode: "auto",
            prompt_profile: "auto",
            pads: vec![
                InputPad {
                    family: InputFamily::PlayStation,
                    name: "DualSense Wireless Controller".into(),
                },
                InputPad {
                    family: InputFamily::Xbox,
                    name: "Xbox Series X Controller".into(),
                },
            ],
            sdl_types: SdlTypes::Ok,
        }),
        ..TelemetrySnapshot::from_samples(&[], 16.667, 0, 500_000)
    }
}

/// Frames and input together: keyboard and mouse last, a locked profile,
/// Controller Only, no `SDL3.dll` (the Xbox fallback).
fn input_with_frames() -> TelemetrySnapshot {
    TelemetrySnapshot {
        input: Some(InputTelemetry {
            active_family: InputFamily::Pc,
            mode: "controller",
            prompt_profile: "playstation",
            pads: vec![InputPad {
                family: InputFamily::Xbox,
                name: "Controller".into(),
            }],
            sdl_types: SdlTypes::Missing,
        }),
        ..frame_with_warnings()
    }
}

fn shader_compile_stall() -> StallReport {
    StallReport {
        taken_us: 7_000_000,
        frame: 410,
        stalled_ms: 950,
        inputs: StallInputs {
            compiles_in_flight: 8,
            compiles_queued: 40,
            commit_avail_bytes: 2 << 30,
            ..calm()
        },
    }
}

/// A long frame with no cause the Runtime can name; its result code is one
/// the Runtime has no name for (`E_OUTOFMEMORY`), so `hresult_name` is null.
fn unclassified_stall() -> StallReport {
    StallReport {
        taken_us: 7_500_000,
        frame: 455,
        stalled_ms: 180,
        inputs: StallInputs {
            last_hr: 0x8007_000E,
            ..calm()
        },
    }
}

fn commit_exhaustion_stall() -> StallReport {
    StallReport {
        taken_us: 8_000_000,
        frame: 512,
        stalled_ms: 1_200,
        inputs: StallInputs {
            commit_avail_bytes: 256 << 20,
            ..calm()
        },
    }
}

/// Every golden file: its name and the bytes the Runtime writes for it.
fn cases() -> Vec<(&'static str, String)> {
    // Each stall file's name says what it holds; check the classifier agrees,
    // so a name cannot drift from its content.
    assert_eq!(
        classify_stall(&shader_compile_stall().inputs),
        Some(StallKind::ShaderCompileSaturation)
    );
    assert_eq!(classify_stall(&unclassified_stall().inputs), None);
    assert_eq!(
        classify_stall(&commit_exhaustion_stall().inputs),
        Some(StallKind::CommitBudgetExhaustion)
    );
    assert!(
        frame_with_warnings()
            .last
            .is_some_and(|s| !s.warnings.is_empty())
    );
    assert!(no_frames_yet().last.is_none());

    vec![
        (
            "telemetry-frame-with-warnings",
            frame_with_warnings().to_json(),
        ),
        ("telemetry-no-frames-yet", no_frames_yet().to_json()),
        ("telemetry-input-no-frames", input_no_frames().to_json()),
        ("telemetry-input-with-frames", input_with_frames().to_json()),
        (
            "stall-shader-compile-saturation",
            shader_compile_stall().to_json(),
        ),
        ("stall-unclassified", unclassified_stall().to_json()),
        (
            "stall-commit-budget-exhaustion",
            commit_exhaustion_stall().to_json(),
        ),
    ]
}

#[test]
fn runtime_reports_match_the_control_deck_fixtures() {
    let dir = fixture_dir();
    let cases = cases();
    let update = std::env::var(UPDATE_VAR).as_deref() == Ok("1");
    let mut problems = Vec::new();

    if update {
        std::fs::create_dir_all(&dir).unwrap();
    }
    for (name, json) in &cases {
        let file = format!("{name}.json");
        let shown = format!("{FIXTURE_DIR}/{file}");
        let path = dir.join(&file);
        if update {
            std::fs::write(&path, json.as_bytes()).unwrap();
            continue;
        }
        match std::fs::read(&path) {
            Ok(bytes) if bytes == json.as_bytes() => {}
            Ok(bytes) => problems.push(format!(
                "{shown} differs from what the Runtime writes now.\n  file:    {}\n  runtime: {json}",
                String::from_utf8_lossy(&bytes),
            )),
            Err(err) => problems.push(format!("{shown} cannot be read: {err}")),
        }
    }

    // A file no case writes is a report shape the Control Deck still tests
    // but the Runtime no longer produces.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            let stem = file.strip_suffix(".json");
            if stem.is_some_and(|s| !cases.iter().any(|(name, _)| *name == s)) {
                problems.push(format!(
                    "{FIXTURE_DIR}/{file} is not written by any case here: delete it or add its case"
                ));
            }
        }
    }

    assert!(
        problems.is_empty(),
        "The Runtime's report format drifted from the Control Deck's fixtures:\n\n{}\n\n\
         If the change is deliberate, rewrite the fixtures with \
         `{UPDATE_VAR}=1 cargo test -p larp-core --test runtime_fixtures`, \
         then update app/src/contracts/runtimeFeed.ts and app/tests/runtimeFeed.test.ts to match.",
        problems.join("\n\n")
    );
}
