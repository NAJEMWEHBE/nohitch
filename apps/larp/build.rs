//! Exports the two data symbols the D3D12 loader reads to pick the Agility
//! SDK's runtime (`src/agility.rs`), and compiles the replacement shaders.
//!
//! The replacement shaders (`shaders/replace/`, its `README.md`) are loaded
//! by the layer from `target/shader-replace/` (`$CARGO_TARGET_DIR/shader-replace/`
//! when that is set), compiled. Beside each whose source has the host's view
//! heap slots written in goes a `.slots` note naming them. They are compiled
//! here so that no build of the program leaves them out or behind their
//! sources: each `<16 hex>.<stage>.hlsl` into `<16 hex>.<stage>.dxil` when
//! that is missing or older than the source or than any include (`*.hlsli`,
//! `*.h` under `shaders/`, and `nohitch_slots.hlsli`), and every one when
//! the compiler or its flags differ from the last full build's (noted in
//! `shader-replace.stamp` beside the folder); and a `.views` or
//! `.interface` file beside a source is copied beside the output. An
//! output whose source is gone (taken out or renamed) is removed. A file
//! that fails, or is misnamed, fails the build, with every failure named.
//!
//! The sources take the host's view heap slots from `nohitch_slots.hlsli`,
//! which this script writes into `$OUT_DIR/hlsl/` from
//! `crates/larp-gpu/src/descriptor/slots.in.rs`, the file the layer takes
//! them from too, and names to the compiler (`-I`).
//!
//! The compiler is dxc: the one `DXC` names, else on a Windows host the
//! newest of the Windows Kits, else `dxc` on the path. Flags: `-O3` (dxc's
//! default, stated); validation on, which also writes the container's hash
//! (native D3D12 refuses a container without one outside developer mode);
//! `-Qstrip_reflect` drops the reflection part, which no runtime reads.
//! The files are compiled on as many threads at once as cargo's jobs
//! (`NUM_JOBS`) and the machine's threads allow, or as `LARP_SHADER_JOBS`
//! names; each output is written beside itself under a name of its own and
//! renamed, so a reader (or a second build into the same folder) never sees
//! half a file. What a run compiled, on how many threads and in how long is
//! written to `$OUT_DIR/replace-shaders.txt`.
//!
//! The script runs again when anything under `shaders/` changes, and when
//! the output folder does: a compiled file taken out of it (to see a fault
//! go with a replacement) is put back by the next build. A build that
//! wrote into that folder is therefore followed by one more run of the
//! script, which writes nothing.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Instant, SystemTime};

#[path = "src/replace_out.rs"]
mod replace_out;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
    }
    replacements();
}

/// A replacement's stage names and dxc's target profiles.
const STAGES: [(&str, &str); 4] = [("compute", "cs_6_6"), ("pixel", "ps_6_6"), ("vertex", "vs_6_6"), ("mesh", "ms_6_6")];

/// The target profile of a file named `<16 hex>.<stage>` (without its
/// extension); `None` for any other name.
fn profile(name: &str) -> Option<&'static str> {
    let (hash, stage) = name.split_once('.')?;
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    STAGES.iter().find(|(s, _)| *s == stage).map(|(_, p)| *p)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The newest include under `dir`, by modification time.
fn newest_include(dir: &Path, newest: &mut Option<SystemTime>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            newest_include(&path, newest);
        } else if matches!(path.extension().and_then(|e| e.to_str()), Some("hlsli" | "h")) {
            *newest = (*newest).max(modified(&path));
        }
    }
}

fn dxc() -> PathBuf {
    if let Some(named) = std::env::var_os("DXC").filter(|d| !d.is_empty()) {
        return named.into();
    }
    #[cfg(windows)]
    {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
            .into_iter()
            .flatten()
            .flatten()
            .map(|version| version.path().join("x64").join("dxc.exe"))
            .filter(|exe| exe.is_file())
            .collect();
        found.sort();
        if let Some(newest) = found.pop() {
            return newest;
        }
    }
    "dxc".into()
}

/// dxc's flags for every file, besides its profile and include folder.
const FLAGS: [&str; 6] = ["-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect"];

/// One file compiled, with `include` named for `#include`; written beside
/// the output under a name no other compile has (this process, this
/// thread) and renamed, so a reader never sees half a file, and on failure
/// the old output stays and the part goes.
fn compile(dxc: &Path, from: &Path, to: &Path, profile: &str, include: &Path, thread: usize) -> Result<(), String> {
    let part = to.with_extension(format!("dxil.{}-{thread}.part", std::process::id()));
    let run = Command::new(dxc)
        .args(["-nologo", "-T", profile])
        .args(FLAGS)
        .arg("-I")
        .arg(include)
        .arg(from)
        .arg("-Fo")
        .arg(&part)
        .output()
        .map_err(|e| format!("dxc ({}) did not start: {e}; name the compiler in DXC", dxc.display()));
    let done = match run {
        Ok(run) if run.status.success() => std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display())),
        Ok(run) => Err(format!("{}:\n{}", from.display(), String::from_utf8_lossy(&run.stderr))),
        Err(e) => Err(e),
    };
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

/// How many files to compile at once: `LARP_SHADER_JOBS` if set, else
/// cargo's jobs (`NUM_JOBS`), at most the machine's threads; at least one,
/// at most `files`.
fn jobs(files: usize) -> usize {
    let named = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|&n| n > 0);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let jobs = named("LARP_SHADER_JOBS").unwrap_or_else(|| named("NUM_JOBS").unwrap_or(threads).min(threads));
    jobs.clamp(1, files.max(1))
}

/// A replacement to compile: its source, its output and its profile.
struct Job {
    from: PathBuf,
    to: PathBuf,
    profile: &'static str,
}

/// Compiles `jobs` on `threads` threads at once, each taking the next file
/// not yet taken; every failure, in the order of the files.
fn compile_all(dxc: &Path, include: &Path, jobs: &[Job], threads: usize) -> Vec<String> {
    let next = AtomicUsize::new(0);
    let failed: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for thread in 0..threads {
            let (next, failed) = (&next, &failed);
            s.spawn(move || {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(i) else { break };
                    if let Err(e) = compile(dxc, &job.from, &job.to, job.profile, include, thread) {
                        failed.lock().unwrap_or_else(|e| e.into_inner()).push((i, e));
                    }
                }
            });
        }
    });
    let mut failed = failed.into_inner().unwrap_or_else(|e| e.into_inner());
    failed.sort_by_key(|(i, _)| *i);
    failed.into_iter().map(|(_, e)| e).collect()
}

/// Writes `nohitch_slots.hlsli` into `dir` (`replace_out::slots_header`),
/// only when its text changes, so its time says when the slots last did.
fn write_slots_header(dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(replace_out::SLOTS_HEADER);
    let text = replace_out::slots_header();
    if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(path)
}

/// Writes `note`, the `.slots` note of the replacement compiled from
/// `source`: the NVIDIA view heap slots its source or its includes have
/// written in (`replace_out::nv_slot_note`), which the layer refuses on a
/// host whose heap is laid out otherwise. Removed when there are none;
/// written only when it changes, so the run after a write writes nothing.
fn note_nv_slots(source: &Path, note: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(source).map_err(|e| format!("{}: {e}", source.display()))?;
    let dir = source.parent().unwrap_or(Path::new("."));
    // Includes beside the source, and theirs; the slots header is not
    // there (it is in `$OUT_DIR/hlsl`), so its names are not counted.
    let all = replace_out::with_includes(&text, |name| std::fs::read_to_string(dir.join(name)).ok());
    match replace_out::nv_slot_note(&all) {
        Some(wanted) => {
            if std::fs::read_to_string(note).ok().as_deref() != Some(wanted.as_str()) {
                std::fs::write(note, wanted).map_err(|e| format!("{}: {e}", note.display()))?;
            }
        }
        None if note.exists() => std::fs::remove_file(note).map_err(|e| format!("{}: {e}", note.display()))?,
        None => {}
    }
    Ok(())
}

fn replacements() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let shaders = repo.join("shaders");
    let sources = shaders.join("replace");
    // `<CARGO_TARGET_DIR>\shader-replace` when that is set, where the layer
    // looks beside its executable (`larp_gpu` `shader_replace`).
    let out = replace_out::shader_replace_out(&repo, std::env::var_os("CARGO_TARGET_DIR").as_deref());
    let slots = repo.join("crates").join("larp-gpu").join("src").join("descriptor").join("slots.in.rs");
    println!("cargo:rerun-if-changed={}", shaders.display());
    println!("cargo:rerun-if-changed={}", out.display());
    println!("cargo:rerun-if-changed={}", slots.display());
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:rerun-if-env-changed=CARGO_TARGET_DIR");
    println!("cargo:rerun-if-env-changed=LARP_SHADER_JOBS");
    // The slots header, for the sources' `#include "nohitch_slots.hlsli"`.
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let hlsl = out_dir.join("hlsl");
    let header = write_slots_header(&hlsl).unwrap_or_else(|e| panic!("replacement shaders: {e}"));
    // A tree without replacement sources builds without them; one whose
    // sources cannot be read does not build.
    let entries = match std::fs::read_dir(&sources) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("cargo:warning=replacement shaders: {} not found; none compiled", sources.display());
            return;
        }
        Err(e) => panic!("replacement shaders: {}: {e}", sources.display()),
    };
    let mut files: Vec<PathBuf> = entries
        .map(|e| e.map(|e| e.path()).unwrap_or_else(|e| panic!("replacement shaders: {}: {e}", sources.display())))
        .collect();
    files.sort();
    std::fs::create_dir_all(&out).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    let mut failed: Vec<String> = Vec::new();
    // Outputs whose source was taken out or renamed: the layer would load them.
    let names = |paths: &[PathBuf]| -> Vec<String> {
        paths.iter().filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned)).collect()
    };
    let source_names = names(&files);
    let made: Vec<PathBuf> = std::fs::read_dir(&out).into_iter().flatten().flatten().map(|e| e.path()).collect();
    let made_names = names(&made);
    let sources_by_name: Vec<&str> = source_names.iter().map(String::as_str).collect();
    let made_by_name: Vec<&str> = made_names.iter().map(String::as_str).collect();
    for stale in replace_out::orphaned_outputs(&made_by_name, &sources_by_name) {
        if let Err(e) = std::fs::remove_file(out.join(stale)) {
            failed.push(format!("{}: a stale output not removed: {e}", out.join(stale).display()));
        }
    }
    let mut include = modified(&header);
    newest_include(&shaders, &mut include);
    // A compiler or flags other than the last full build's: every output is stale.
    let dxc = dxc();
    let stamp_path = out.with_extension("stamp");
    let stamp = replace_out::compiler_stamp(&dxc, &FLAGS);
    let same_compiler = std::fs::read_to_string(&stamp_path).ok().as_deref() == Some(stamp.as_str());
    let mut stale: Vec<Job> = Vec::new();
    let mut sources_seen = 0;
    for path in &files {
        let (Some(name), Some(kind)) =
            (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str()))
        else {
            continue;
        };
        if !matches!(kind, "hlsl" | "views" | "interface") {
            continue;
        }
        let Some(profile) = profile(name) else {
            failed.push(format!("{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}", path.display()));
            continue;
        };
        let from = modified(path);
        if kind != "hlsl" {
            let to = out.join(format!("{name}.{kind}"));
            if modified(&to) < from
                && let Err(e) = std::fs::copy(path, &to)
            {
                failed.push(format!("{}: {e}", to.display()));
            }
            continue;
        }
        sources_seen += 1;
        if let Err(e) = note_nv_slots(path, &out.join(format!("{name}.slots"))) {
            failed.push(e);
        }
        let to = out.join(format!("{name}.dxil"));
        if same_compiler && modified(&to).is_some_and(|made| Some(made) >= from && Some(made) >= include) {
            continue;
        }
        stale.push(Job { from: path.clone(), to, profile });
    }
    let threads = jobs(stale.len());
    let started = Instant::now();
    if !stale.is_empty() {
        failed.extend(compile_all(&dxc, &hlsl, &stale, threads));
    }
    if failed.is_empty() && !same_compiler {
        std::fs::write(&stamp_path, &stamp).unwrap_or_else(|e| panic!("{}: {e}", stamp_path.display()));
    }
    let secs = started.elapsed().as_secs_f64();
    let report = format!(
        "replacement shaders: {} of {sources_seen} compiled on {threads} threads in {secs:.2} s, {} failed\n",
        stale.len(),
        failed.len()
    );
    let _ = std::fs::write(out_dir.join("replace-shaders.txt"), report);
    assert!(failed.is_empty(), "replacement shaders ({} failed):\n{}", failed.len(), failed.join("\n"));
}
