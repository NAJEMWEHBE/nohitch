//! Rule #1, enforced at runtime: game-derived data never lands in the repo.
//!
//! Everything larp produces from the user's files (converted assets,
//! prepared images, shader caches, crash dumps) is as much "from the game"
//! as the files themselves. Every tool that writes such output must call
//! [`ensure_outside_repo`] on the destination first.

use std::path::{Component, Path, PathBuf};

/// Marker file at the root of the source tree.
pub const ROOT_MARKER: &str = ".larp-root";

/// The source tree this binary was compiled from.
fn compiled_workspace_root() -> PathBuf {
    // crates/larp-core -> workspace root
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error(
        "refusing to use {path} for game-derived data: it is inside the larp source tree \
         ({root}). Keep game files, caches and outputs outside the repository"
    )]
    InsideRepo { path: PathBuf, root: PathBuf },
    #[error("cannot resolve {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Returns `Ok` only if `path` is outside every larp source tree.
///
/// `path` does not have to exist yet. Two checks are made:
/// 1. it is not below the source tree this binary was built from;
/// 2. none of its ancestors contains the [`ROOT_MARKER`] file (catches
///    other clones/copies of the repository).
pub fn ensure_outside_repo(path: &Path) -> Result<(), PolicyError> {
    let resolved = resolve(path)?;

    if let Ok(root) = std::fs::canonicalize(compiled_workspace_root())
        && root.join(ROOT_MARKER).is_file()
        && path_starts_with(&resolved, &root)
    {
        return Err(PolicyError::InsideRepo {
            path: path.to_path_buf(),
            root,
        });
    }

    for ancestor in resolved.ancestors() {
        if ancestor.join(ROOT_MARKER).is_file() {
            return Err(PolicyError::InsideRepo {
                path: path.to_path_buf(),
                root: ancestor.to_path_buf(),
            });
        }
    }
    Ok(())
}

/// Whether `path` equals `base` or lies inside it (case-insensitive on Windows).
pub(crate) fn path_starts_with(path: &Path, base: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut path_comps = path.components();
        for base_comp in base.components() {
            let Some(path_comp) = path_comps.next() else {
                return false;
            };
            if !component_eq_windows(path_comp, base_comp) {
                return false;
            }
        }
        true
    }
    #[cfg(not(windows))]
    {
        path.starts_with(base)
    }
}

#[cfg(windows)]
fn component_eq_windows(a: Component<'_>, b: Component<'_>) -> bool {
    use std::os::windows::ffi::OsStrExt;
    if std::mem::discriminant(&a) != std::mem::discriminant(&b) {
        return false;
    }
    let (a, b) = (a.as_os_str(), b.as_os_str());
    match (a.to_str(), b.to_str()) {
        (Some(a), Some(b)) => a.to_lowercase() == b.to_lowercase(),
        _ => a
            .encode_wide()
            .map(|u| if (b'A' as u16..=b'Z' as u16).contains(&u) { u + 32 } else { u })
            .eq(b
                .encode_wide()
                .map(|u| if (b'A' as u16..=b'Z' as u16).contains(&u) { u + 32 } else { u })),
    }
}

/// Canonicalizes the longest existing prefix of `path` and re-appends the
/// rest, so that paths which do not exist yet can still be compared.
pub(crate) fn resolve(path: &Path) -> Result<PathBuf, PolicyError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|source| PolicyError::Io {
                path: path.to_path_buf(),
                source,
            })?
            .join(path)
    };

    let mut existing = absolute.as_path();
    let mut rest: Vec<Component<'_>> = Vec::new();
    loop {
        match std::fs::canonicalize(existing) {
            Ok(canon) => {
                let mut out = canon;
                for component in rest.iter().rev() {
                    match component {
                        Component::CurDir => {}
                        Component::ParentDir => {
                            out.pop();
                        }
                        Component::Normal(name) => out.push(name),
                        _ => {}
                    }
                }
                return Ok(normalize(&out));
            }
            Err(source) => {
                let mut comps = existing.components();
                match comps.next_back() {
                    Some(c @ (Component::Normal(_) | Component::CurDir | Component::ParentDir)) => {
                        rest.push(c);
                        existing = comps.as_path();
                    }
                    _ => {
                        return Err(PolicyError::Io {
                            path: path.to_path_buf(),
                            source,
                        });
                    }
                }
            }
        }
    }
}

/// Removes `.` and resolves `..` lexically (only used on the non-existing tail).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}
