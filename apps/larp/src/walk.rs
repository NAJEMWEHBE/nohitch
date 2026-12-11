//! The files under a path a command is given, and what the walk could not
//! read, so a scan can say its totals leave something out.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// The files under one root.
pub(crate) struct Walk {
    /// Every file under the root (the root itself, if it is one).
    pub files: Vec<walkdir::DirEntry>,
    /// Every entry below the root that could not be read: its path and why.
    pub unread: Vec<(PathBuf, String)>,
}

/// Walks `root`. An unreadable root (missing, or no access) is an error:
/// nothing was scanned.
pub(crate) fn files(root: &Path) -> Result<Walk> {
    let mut walk = Walk { files: Vec::new(), unread: Vec::new() };
    for entry in walkdir::WalkDir::new(root) {
        match entry {
            Ok(e) if e.file_type().is_file() => walk.files.push(e),
            Ok(_) => {}
            Err(e) if e.depth() == 0 => anyhow::bail!("{}: {e}", root.display()),
            Err(e) => walk.unread.push((e.path().unwrap_or(root).to_path_buf(), e.to_string())),
        }
    }
    Ok(walk)
}

/// The line that says a scan's totals leave out `unread` entries, and
/// which; nothing when there are none.
pub(crate) fn report_unread(unread: &[(PathBuf, String)]) {
    if unread.is_empty() {
        return;
    }
    println!("incomplete: {} entries could not be read, so the totals above leave them out", unread.len());
    for (path, why) in unread {
        println!("  unread {}: {why}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_root_is_an_error() {
        let missing = std::env::temp_dir().join(format!("larp-walk-missing-{}", std::process::id()));
        assert!(files(&missing).is_err());
    }

    #[test]
    fn files_below_the_root_are_listed() {
        let root = std::env::temp_dir().join(format!("larp-walk-{}", std::process::id()));
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.bin"), b"a").unwrap();
        std::fs::write(root.join("sub").join("b.bin"), b"b").unwrap();
        let walk = files(&root).unwrap();
        let mut names: Vec<_> = walk.files.iter().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["a.bin", "b.bin"]);
        assert!(walk.unread.is_empty());
        // A file given as the root is itself the one file.
        assert_eq!(files(&root.join("a.bin")).unwrap().files.len(), 1);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
