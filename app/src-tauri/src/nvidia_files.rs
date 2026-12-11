//! NVIDIA's frame generation files: Streamline (`sl.interposer.dll` and its plugins) and
//! the DLSS models, which the Runtime needs for DLSS frame generation (its
//! `crates/larp-gpu/src/streamline.rs`) and DLSS upscaling.
//!
//! NVIDIA's licence for the DLSS files does not allow them inside NoHitch's GPL zip
//! (docs/adr/0006-frame-generation-runtimes.md). So the Deck fetches NVIDIA's own release,
//! pinned by version and SHA-256, only when the user clicks "Get NVIDIA frame generation
//! files" (the UI shows the size first), and places the files in `streamline` inside the
//! Deck's state folder. The launcher then names that folder to the Runtime as
//! `LARP_STREAMLINE_DIR` (and `LARP_DLSS_PATH`, for the DLSS upscaling model).
//!
//! The download and the unpacking use Windows' own `curl.exe` and `tar.exe` (in System32
//! since Windows 10 1803), started without a shell; the hash is checked here before
//! anything is unpacked. Mirrored by the UI's `contracts/nvidiaFiles.ts`.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The Streamline release the Runtime's structures are from (`SDK_VERSION` in streamline.rs).
pub const STREAMLINE_VERSION: &str = "2.14.16";
/// NVIDIA's own release on GitHub.
pub const STREAMLINE_ZIP_URL: &str =
    "https://github.com/NVIDIA-RTX/Streamline/releases/download/v2.14.16/streamline-sdk-v2.14.16.zip";
/// SHA-256 of that zip (lowercase hex).
pub const STREAMLINE_ZIP_SHA256: &str = "32041e51db0cab709a271b72a352281b690c2abbd669a827809401a5dd23956b";
/// Size of that zip in bytes, shown before the download.
pub const STREAMLINE_ZIP_BYTES: u64 = 276_016_170;
/// The folder, inside the Deck's state folder, the files are placed in.
pub const FOLDER_NAME: &str = "streamline";
/// Where the files sit in the release zip.
const ZIP_BIN: &str = "bin/x64/";
/// The files placed: what streamline.rs loads (the interposer, its plugins and the DLSS
/// frame generation model) and the DLSS upscaling model.
pub const FILES: [&str; 7] = [
    "sl.interposer.dll",
    "sl.common.dll",
    "sl.dlss_g.dll",
    "sl.reflex.dll",
    "sl.pcl.dll",
    "nvngx_dlssg.dll",
    "nvngx_dlss.dll",
];
/// The DLSS upscaling model, which the launcher names as `LARP_DLSS_PATH`'s folder.
pub const DLSS_MODEL: &str = "nvngx_dlss.dll";
/// NVIDIA's licence texts, kept beside the files: (path in the zip, name in the folder).
pub const LICENCES: [(&str, &str); 3] = [
    ("license.txt", "streamline-license.txt"),
    ("bin/x64/nvngx_dlss.license.txt", "nvngx_dlss.license.txt"),
    ("bin/x64/reflex.license.txt", "reflex.license.txt"),
];

/// Whether the files are in place. Returned by `nvidia_frame_gen_status` and
/// `get_nvidia_frame_gen_files`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvidiaFilesStatus {
    /// Every one of [`FILES`] is in `folder`.
    pub ready: bool,
    pub folder: String,
    /// The files not there yet.
    pub missing: Vec<String>,
}

/// The folder the files go to, inside the Deck's state folder.
pub fn folder_in(state_dir: &Path) -> PathBuf {
    state_dir.join(FOLDER_NAME)
}

/// What is in `folder`.
pub fn status_of(folder: &Path) -> NvidiaFilesStatus {
    let missing: Vec<String> = FILES
        .iter()
        .filter(|f| !folder.join(f).is_file())
        .map(|f| f.to_string())
        .collect();
    NvidiaFilesStatus { ready: missing.is_empty(), folder: folder.to_string_lossy().into_owned(), missing }
}

/// SHA-256 of a file, lowercase hex.
pub fn sha256_hex(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Ok when `path` is the pinned download: its size first (cheap), then its SHA-256.
pub fn check_download(path: &Path, bytes: u64, sha256: &str) -> Result<(), String> {
    let len = fs::metadata(path).map_err(|e| format!("The download is not there ({e}).")).map(|m| m.len())?;
    if len != bytes {
        return Err(format!("The download is {len} bytes, not the {bytes} of NVIDIA's release; nothing was installed."));
    }
    let got = sha256_hex(path).map_err(|e| format!("The download could not be read ({e})."))?;
    if !got.eq_ignore_ascii_case(sha256) {
        return Err(format!(
            "The download's SHA-256 is {got}, not the {sha256} of NVIDIA's release; nothing was installed."
        ));
    }
    Ok(())
}

/// A program of Windows' own System32 (never one found on PATH).
fn system32(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| OsString::from(r"C:\Windows"));
    PathBuf::from(root).join("System32").join(name)
}

/// `curl.exe`'s arguments for the download: HTTPS only (redirects too), fail on an HTTP
/// error, no larger than the pinned size.
pub fn curl_args(url: &str, out: &Path, bytes: u64) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "--fail",
        "--location",
        "--silent",
        "--show-error",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--retry",
        "2",
        "--max-filesize",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.push(OsString::from(bytes.to_string()));
    args.push(OsString::from("--output"));
    args.push(out.as_os_str().to_os_string());
    args.push(OsString::from(url));
    args
}

/// The zip entries unpacked: [`FILES`] from `bin/x64/` and the licence texts.
pub fn zip_entries() -> Vec<String> {
    FILES
        .iter()
        .map(|f| format!("{ZIP_BIN}{f}"))
        .chain(LICENCES.iter().map(|(path, _)| (*path).to_string()))
        .collect()
}

/// `tar.exe`'s arguments to unpack only [`zip_entries`] of `zip` into `into`.
pub fn tar_args(zip: &Path, into: &Path) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("-x"),
        OsString::from("-f"),
        zip.as_os_str().to_os_string(),
        OsString::from("-C"),
        into.as_os_str().to_os_string(),
    ];
    args.extend(zip_entries().into_iter().map(OsString::from));
    args
}

/// Copies the unpacked files from `unpacked` (the zip's layout) into `folder`: first into a
/// new folder beside it, then swapped in, so a failure leaves the old folder as it was.
pub fn install(unpacked: &Path, folder: &Path) -> Result<NvidiaFilesStatus, String> {
    install_with(unpacked, folder, rename)
}

fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::rename(from, to)
}

/// [`install`] with the folder moves done by `rename` (the tests make them fail).
fn install_with(
    unpacked: &Path,
    folder: &Path,
    rename: fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<NvidiaFilesStatus, String> {
    let parent = folder.parent().ok_or("The NVIDIA files folder has no parent folder.")?;
    let name = folder.file_name().ok_or("The NVIDIA files folder has no name.")?.to_string_lossy().into_owned();
    let fresh = parent.join(format!("{name}.new"));
    let old = parent.join(format!("{name}.old"));
    let _ = fs::remove_dir_all(&fresh);
    fs::create_dir_all(&fresh).map_err(|e| format!("Cannot make {} ({e}).", fresh.display()))?;
    let copies = FILES
        .iter()
        .map(|f| (format!("{ZIP_BIN}{f}"), (*f).to_string()))
        .chain(LICENCES.iter().map(|(path, to)| ((*path).to_string(), (*to).to_string())));
    for (from, to) in copies {
        let src = unpacked.join(&from);
        if !src.is_file() {
            let _ = fs::remove_dir_all(&fresh);
            return Err(format!("NVIDIA's release has no {from}; nothing was installed."));
        }
        if let Err(e) = fs::copy(&src, fresh.join(&to)) {
            let _ = fs::remove_dir_all(&fresh);
            return Err(format!("Cannot copy {from} ({e}); nothing was installed."));
        }
    }
    let _ = fs::remove_dir_all(&old);
    let moved_old = if folder.exists() { rename(folder, &old) } else { Ok(()) };
    if let Err(e) = moved_old {
        // Most often a running game has the old DLLs loaded. The fresh copy is over 100 MB:
        // never leave it behind.
        let _ = fs::remove_dir_all(&fresh);
        return Err(format!(
            "Cannot replace {} ({e}): a running game may be using NVIDIA's files there. Please close the game first, \
             then try again; nothing was installed.",
            folder.display()
        ));
    }
    if let Err(e) = rename(&fresh, folder) {
        // Put the old files back.
        let _ = rename(&old, folder);
        let _ = fs::remove_dir_all(&fresh);
        return Err(format!("Cannot place the files in {} ({e}); nothing was installed.", folder.display()));
    }
    let _ = fs::remove_dir_all(&old);
    Ok(status_of(folder))
}

/// Runs a System32 program with `args`, no console window; Err with its error output.
fn run(program: &str, args: &[OsString]) -> Result<(), String> {
    let mut cmd = Command::new(system32(program));
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = cmd.spawn().map_err(|e| format!("Cannot start {program} ({e})."))?;
    // Dies with the Deck: closing the Deck mid-download must not leave curl.exe running.
    let _job = kill_on_close::Job::holding(&child);
    let out = child.wait_with_output().map_err(|e| format!("{program} did not finish ({e})."))?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(format!("{program} failed ({}): {why}", out.status))
}

/// A Job Object that ends its processes when its handle closes. Windows closes it when the
/// Deck exits, however it exits, so a download never outlives the Deck. (The Runtime's job
/// in launcher.rs is the opposite: a game keeps running when the Deck closes.)
#[cfg(windows)]
mod kill_on_close {
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    pub struct Job(HANDLE);

    impl Job {
        /// Puts `child` in a new kill-on-close job. None when Windows refuses; the program
        /// still runs, only without that guard.
        pub fn holding(child: &Child) -> Option<Job> {
            // SAFETY: null attributes and name are allowed; the handle is owned by the Job.
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return None;
            }
            let job = Job(handle);
            let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
                BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                    LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: the job handle is open; `info` is a readable structure of the class and
            // size passed.
            let limited = unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if limited == 0 {
                return None;
            }
            // SAFETY: both handles are open for the duration of the call.
            let assigned = unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) };
            (assigned != 0).then_some(job)
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle is owned by this Job and closed once.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// Without Job Objects the program is not tied to the Deck.
#[cfg(not(windows))]
mod kill_on_close {
    pub struct Job;

    impl Job {
        pub fn holding(_child: &std::process::Child) -> Option<Job> {
            None
        }
    }
}

/// Downloads NVIDIA's release into the state folder, checks it against the pinned size and
/// SHA-256, unpacks only the files needed and places them in [`folder_in`]. The zip and the
/// unpacked copy are removed either way. Only ever called on the user's click.
pub fn fetch(state_dir: &Path) -> Result<NvidiaFilesStatus, String> {
    let work = state_dir.join(format!("{FOLDER_NAME}-download"));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(|e| format!("Cannot make {} ({e}).", work.display()))?;
    let result = (|| {
        let zip = work.join(format!("streamline-sdk-v{STREAMLINE_VERSION}.zip"));
        run("curl.exe", &curl_args(STREAMLINE_ZIP_URL, &zip, STREAMLINE_ZIP_BYTES))?;
        check_download(&zip, STREAMLINE_ZIP_BYTES, STREAMLINE_ZIP_SHA256)?;
        let unpacked = work.join("unpacked");
        fs::create_dir_all(&unpacked).map_err(|e| format!("Cannot make {} ({e}).", unpacked.display()))?;
        run("tar.exe", &tar_args(&zip, &unpacked))?;
        install(&unpacked, &folder_in(state_dir))
    })();
    let _ = fs::remove_dir_all(&work);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn temp_dir(tag: &str) -> TempDir {
        let d = std::env::temp_dir().join(format!("nohitch-nvidia-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        TempDir(d)
    }

    /// A folder laid out as NVIDIA's zip, with `skip` left out.
    fn fake_release(root: &Path, skip: Option<&str>) {
        for entry in zip_entries() {
            if skip == Some(entry.as_str()) {
                continue;
            }
            let path = root.join(&entry);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, format!("fake {entry}")).unwrap();
        }
    }

    #[test]
    fn places_every_file_the_runtime_loads() {
        // streamline.rs loads these; nvngx_dlss.dll is the DLSS upscaling model.
        for f in ["sl.interposer.dll", "sl.common.dll", "sl.dlss_g.dll", "sl.reflex.dll", "sl.pcl.dll", "nvngx_dlssg.dll"] {
            assert!(FILES.contains(&f), "{f}");
        }
        assert!(FILES.contains(&DLSS_MODEL));
        assert!(STREAMLINE_ZIP_URL.starts_with("https://github.com/NVIDIA-RTX/Streamline/releases/download/"));
        assert!(STREAMLINE_ZIP_URL.contains(STREAMLINE_VERSION));
        assert_eq!(STREAMLINE_ZIP_SHA256.len(), 64);
        assert!(STREAMLINE_ZIP_SHA256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    }

    #[test]
    fn status_lists_what_is_missing() {
        let dir = temp_dir("status");
        let folder = folder_in(&dir.0);
        let none = status_of(&folder);
        assert!(!none.ready);
        assert_eq!(none.missing.len(), FILES.len());
        fs::create_dir_all(&folder).unwrap();
        for f in FILES {
            fs::write(folder.join(f), b"x").unwrap();
        }
        let all = status_of(&folder);
        assert!(all.ready);
        assert!(all.missing.is_empty());
        fs::remove_file(folder.join("sl.pcl.dll")).unwrap();
        assert_eq!(status_of(&folder).missing, vec!["sl.pcl.dll".to_string()]);
    }

    #[test]
    fn sha256_matches_a_known_value() {
        let dir = temp_dir("sha");
        let file = dir.0.join("abc.txt");
        fs::write(&file, b"abc").unwrap();
        assert_eq!(
            sha256_hex(&file).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_download_of_the_wrong_size_or_hash_is_refused() {
        let dir = temp_dir("check");
        let file = dir.0.join("release.zip");
        fs::write(&file, b"abc").unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(check_download(&file, 3, abc).is_ok());
        assert!(check_download(&file, 3, &abc.to_uppercase()).is_ok());
        assert!(check_download(&file, 4, abc).unwrap_err().contains("not the 4"));
        let wrong = "0".repeat(64);
        assert!(check_download(&file, 3, &wrong).unwrap_err().contains("SHA-256"));
        assert!(check_download(&dir.0.join("missing.zip"), 3, abc).is_err());
    }

    #[test]
    fn curl_is_https_only_and_capped_at_the_pinned_size() {
        let args: Vec<String> = curl_args(STREAMLINE_ZIP_URL, Path::new(r"D:\s\x.zip"), STREAMLINE_ZIP_BYTES)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let after = |flag: &str| args.iter().position(|a| a == flag).map(|i| args[i + 1].clone());
        assert_eq!(after("--proto").as_deref(), Some("=https"));
        assert_eq!(after("--proto-redir").as_deref(), Some("=https"));
        assert_eq!(after("--max-filesize"), Some(STREAMLINE_ZIP_BYTES.to_string()));
        assert_eq!(after("--output").as_deref(), Some(r"D:\s\x.zip"));
        assert!(args.contains(&"--fail".to_string()));
        assert_eq!(args.last().map(String::as_str), Some(STREAMLINE_ZIP_URL));
    }

    #[test]
    fn tar_unpacks_only_the_needed_entries() {
        let args: Vec<String> = tar_args(Path::new(r"D:\s\x.zip"), Path::new(r"D:\s\u"))
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(&args[..5], ["-x", "-f", r"D:\s\x.zip", "-C", r"D:\s\u"]);
        assert_eq!(args[5..].to_vec(), zip_entries());
        assert!(args.contains(&"bin/x64/sl.interposer.dll".to_string()));
        assert!(args.contains(&"license.txt".to_string()));
    }

    #[test]
    fn install_places_the_files_and_licences_and_replaces_an_old_copy() {
        let dir = temp_dir("install");
        let unpacked = dir.0.join("unpacked");
        fake_release(&unpacked, None);
        let folder = folder_in(&dir.0);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("stale.dll"), b"old").unwrap();
        let status = install(&unpacked, &folder).unwrap();
        assert!(status.ready, "{status:?}");
        assert!(!folder.join("stale.dll").exists());
        for (_, name) in LICENCES {
            assert!(folder.join(name).is_file(), "{name}");
        }
        assert_eq!(fs::read_to_string(folder.join("sl.interposer.dll")).unwrap(), "fake bin/x64/sl.interposer.dll");
        assert!(!dir.0.join(format!("{FOLDER_NAME}.new")).exists());
        assert!(!dir.0.join(format!("{FOLDER_NAME}.old")).exists());
    }

    #[test]
    fn install_with_a_file_missing_keeps_the_old_folder() {
        let dir = temp_dir("partial");
        let unpacked = dir.0.join("unpacked");
        fake_release(&unpacked, Some("bin/x64/sl.dlss_g.dll"));
        let folder = folder_in(&dir.0);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("keep.dll"), b"old").unwrap();
        assert!(install(&unpacked, &folder).unwrap_err().contains("sl.dlss_g.dll"));
        assert!(folder.join("keep.dll").is_file());
        assert!(!dir.0.join(format!("{FOLDER_NAME}.new")).exists());
    }

    #[test]
    fn install_that_cannot_move_the_old_folder_cleans_up_and_says_close_the_game() {
        let dir = temp_dir("busy");
        let unpacked = dir.0.join("unpacked");
        fake_release(&unpacked, None);
        let folder = folder_in(&dir.0);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("keep.dll"), b"old").unwrap();
        // What Windows answers while a running Runtime has the old DLLs loaded.
        fn busy(from: &Path, to: &Path) -> std::io::Result<()> {
            if from.extension().is_none() {
                return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
            }
            fs::rename(from, to)
        }
        let err = install_with(&unpacked, &folder, busy).unwrap_err();
        assert!(err.contains("close the game first"), "{err}");
        assert!(folder.join("keep.dll").is_file());
        // The 100 MB-plus fresh copy is not left behind.
        assert!(!dir.0.join(format!("{FOLDER_NAME}.new")).exists());
    }

    #[test]
    fn install_that_cannot_place_the_new_folder_puts_the_old_one_back_and_cleans_up() {
        let dir = temp_dir("place");
        let unpacked = dir.0.join("unpacked");
        fake_release(&unpacked, None);
        let folder = folder_in(&dir.0);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("keep.dll"), b"old").unwrap();
        fn refuse_new(from: &Path, to: &Path) -> std::io::Result<()> {
            if from.extension().is_some_and(|e| e == "new") {
                return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
            }
            fs::rename(from, to)
        }
        assert!(install_with(&unpacked, &folder, refuse_new).is_err());
        assert!(folder.join("keep.dll").is_file());
        assert!(!dir.0.join(format!("{FOLDER_NAME}.new")).exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_download_dies_with_the_deck() {
        let mut child = Command::new(system32("PING.EXE"))
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let job = kill_on_close::Job::holding(&child);
        assert!(job.is_some(), "the child was not put in a kill-on-close job");
        // Windows closes the Deck's handles when it exits, as this drop does.
        let started = std::time::Instant::now();
        drop(job);
        // PING -n 30 runs about 29 s on its own, so ending inside 10 s proves the
        // job killed it. The exit code proves nothing: a process ended by a
        // kill-on-close job can report 0.
        child.wait().unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
    }
}
