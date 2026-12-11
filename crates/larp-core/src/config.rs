//! Where the user's files live: each from its environment variable, else
//! the default.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::policy::ensure_outside_repo;

#[derive(Debug, Default, Clone)]
pub struct Config {
    /// The user's dump of the title (`LARP_GAME_DIR`).
    pub game_dir: Option<PathBuf>,
    /// Root for all derived data (`LARP_CACHE_DIR`). Always outside the
    /// repository.
    pub cache_dir: PathBuf,
    /// What titles write and must keep, persistent local storage
    /// (`LARP_DATA_DIR`). Never inside the cache, which may be deleted at
    /// any time.
    pub data_dir: PathBuf,
}

impl Config {
    /// Loads configuration from the environment.
    pub fn load() -> Result<Self> {
        let env_path = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let cache_dir = env_path("LARP_CACHE_DIR").map_or_else(|| default_dir("cache"), Ok)?;
        let data_dir = env_path("LARP_DATA_DIR").map_or_else(|| default_dir("data"), Ok)?;
        check_roots(&cache_dir, &data_dir)?;
        Ok(Config { game_dir: env_path("LARP_GAME_DIR"), cache_dir, data_dir })
    }

    /// Returns `<cache>/<sub>`, creating it, after checking that it is outside the source tree.
    pub fn cache_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.cache_dir, sub)
    }

    /// Returns `<data>/<sub>`, creating it, after checking that it is outside the source tree.
    pub fn data_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.data_dir, sub)
    }
}

/// Refuses a data root that is the cache root or lies inside it: the cache
/// may be deleted whole, and what titles save must survive that.
fn check_roots(cache: &Path, data: &Path) -> Result<()> {
    let (cache_at, data_at) = (crate::policy::resolve(cache)?, crate::policy::resolve(data)?);
    if crate::policy::path_starts_with(&data_at, &cache_at) {
        anyhow::bail!(
            "LARP_DATA_DIR ({}) is inside LARP_CACHE_DIR ({}); the cache may be deleted, so keep saved data outside it",
            data.display(),
            cache.display()
        );
    }
    Ok(())
}

fn subdir(root: &Path, sub: &str) -> Result<PathBuf> {
    let dir = root.join(sub);
    ensure_outside_repo(&dir)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// `%LOCALAPPDATA%/larp/<name>` (elsewhere the XDG or home cache).
fn default_dir(name: &str) -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .context("cannot determine a user directory; set LARP_CACHE_DIR and LARP_DATA_DIR")?;
    Ok(base.join("larp").join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_inside_cache_err(res: Result<()>) {
        let err = res.expect_err("expected inside-cache error");
        let msg = err.to_string();
        assert!(msg.contains("is inside LARP_CACHE_DIR"), "unexpected error: {msg}");
    }

    #[test]
    fn data_root_may_not_be_the_cache_or_inside_it() {
        let base = std::env::temp_dir().join("larp-config-roots");
        let cache = base.join("cache");
        assert_inside_cache_err(check_roots(&cache, &cache));
        assert_inside_cache_err(check_roots(&cache, &cache.join("data")));
        assert_inside_cache_err(check_roots(&cache, &cache.join("x").join("..").join("data")));
        assert!(check_roots(&cache, &base.join("data")).is_ok());
        assert!(check_roots(&cache, &base.join("cache-data")).is_ok());
        assert!(check_roots(&cache.join("inner"), &cache).is_ok());
        // A non-existent path with `..` that lands outside the cache must resolve cleanly and pass.
        assert!(check_roots(&cache, &base.join("nonexistent").join("..").join("data")).is_ok());
        assert!(check_roots(&cache, &cache.join("x").join("..").join("..").join("data")).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn data_root_check_is_case_insensitive_on_windows() {
        let base = std::env::temp_dir().join("larp-config-roots-case");
        let cache = base.join("Cache");
        let data = base.join("cache").join("data");
        assert_inside_cache_err(check_roots(&cache, &data));
        assert_inside_cache_err(check_roots(&base.join("CACHE"), &base.join("cache")));
    }

    #[test]
    fn parent_dir_before_junction_cannot_escape_policy_or_root_checks() {
        if !cfg!(windows) {
            eprintln!("skipping NTFS junction test on non-Windows platform");
            return;
        }

        struct Cleanup {
            junctions: Vec<PathBuf>,
            root: PathBuf,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                for link in &self.junctions {
                    let _ = std::fs::remove_dir(link);
                }
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        let unique = format!(
            "larp-junction-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let root = std::env::temp_dir().join(unique);
        let outside = root.join("outside");
        let cache = root.join("cache");
        std::fs::create_dir_all(&outside).expect("create outside dir");
        std::fs::create_dir_all(&cache).expect("create cache dir");

        let mut cleanup = Cleanup {
            junctions: Vec::new(),
            root: root.clone(),
        };

        let make_junction = |link: &Path, target: &Path| {
            let output = std::process::Command::new("cmd")
                .arg("/c")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .output()
                .expect("run cmd /c mklink /J");
            assert!(
                output.status.success(),
                "mklink /J failed: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        };

        let repo_crates = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .canonicalize()
            .expect("canonicalize repo crates dir");
        let link_to_crates = outside.join("link_to_crates");
        cleanup.junctions.push(link_to_crates.clone());
        make_junction(&link_to_crates, &repo_crates);

        let repo_larp_core = Path::new(env!("CARGO_MANIFEST_DIR"))
            .canonicalize()
            .expect("canonicalize larp-core dir");
        let link_to_larp_core = outside.join("link_to_larp_core");
        cleanup.junctions.push(link_to_larp_core.clone());
        make_junction(&link_to_larp_core, &repo_larp_core);

        let link_to_cache = outside.join("link_to_cache");
        cleanup.junctions.push(link_to_cache.clone());
        make_junction(&link_to_cache, &cache);

        let outside_canon = std::fs::canonicalize(&outside).expect("canonicalize outside");

        let repo_via_verbatim = PathBuf::from(format!(
            r"{}\nonexistent\..\link_to_crates\evil.bin",
            outside_canon.display()
        ));
        let err = ensure_outside_repo(&repo_via_verbatim)
            .expect_err("verbatim path with .. before junction into repo must be refused");
        assert!(
            matches!(err, crate::policy::PolicyError::InsideRepo { .. }),
            "expected InsideRepo, got: {err}"
        );

        let repo_via_nested = PathBuf::from(format!(
            r"{}\a\b\..\..\link_to_crates\evil.bin",
            outside_canon.display()
        ));
        let err = ensure_outside_repo(&repo_via_nested)
            .expect_err("verbatim path with nested .. before junction into repo must be refused");
        assert!(
            matches!(err, crate::policy::PolicyError::InsideRepo { .. }),
            "expected InsideRepo, got: {err}"
        );

        let repo_via_junction_then_parent = PathBuf::from(format!(
            r"{}\nonexistent\..\link_to_larp_core\..\evil.bin",
            outside_canon.display()
        ));
        let err = ensure_outside_repo(&repo_via_junction_then_parent)
            .expect_err("verbatim path with .. after junction into repo must be refused");
        assert!(
            matches!(err, crate::policy::PolicyError::InsideRepo { .. }),
            "expected InsideRepo, got: {err}"
        );

        let repo_via_plain = PathBuf::from(format!(
            r"{}\nonexistent\..\link_to_crates\evil.bin",
            outside.display()
        ));
        let err = ensure_outside_repo(&repo_via_plain)
            .expect_err("plain path with .. before junction into repo must be refused");
        assert!(
            matches!(err, crate::policy::PolicyError::InsideRepo { .. }),
            "expected InsideRepo, got: {err}"
        );

        let cache_via_verbatim = PathBuf::from(format!(
            r"{}\nonexistent\..\link_to_cache\data",
            outside_canon.display()
        ));
        assert_inside_cache_err(check_roots(&cache, &cache_via_verbatim));

        let cache_exact_via_verbatim = PathBuf::from(format!(
            r"{}\nonexistent\..\link_to_cache",
            outside_canon.display()
        ));
        assert_inside_cache_err(check_roots(&cache, &cache_exact_via_verbatim));

        let cache_via_plain = PathBuf::from(format!(
            r"{}\nonexistent\..\link_to_cache\data",
            outside.display()
        ));
        assert_inside_cache_err(check_roots(&cache, &cache_via_plain));
    }
}
