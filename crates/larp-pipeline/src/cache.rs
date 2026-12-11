use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::Converter;

/// Identifies one conversion result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey(blake3::Hash);

impl CacheKey {
    pub fn new(converter: &dyn Converter, input: &[u8]) -> Self {
        Self::new_parts(converter, &[input])
    }

    pub fn new_parts(converter: &dyn Converter, parts: &[&[u8]]) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(converter.id().as_bytes());
        h.update(&[0]);
        h.update(&converter.version().to_le_bytes());
        for part in parts {
            h.update(part);
        }
        CacheKey(h.finalize())
    }

    pub fn to_hex(&self) -> String {
        self.0.to_hex().to_string()
    }
}

/// Content-addressed store under the user's cache directory.
#[derive(Debug, Clone)]
pub struct Cache {
    root: PathBuf,
}

impl Cache {
    /// Opens (creating) a cache at `root`. Refuses locations inside the repo.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        larp_core::ensure_outside_repo(&root)?;
        std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        Ok(Cache { root })
    }

    pub fn path_for(&self, key: &CacheKey) -> PathBuf {
        let hex = key.to_hex();
        self.root.join(&hex[..2]).join(&hex[2..])
    }

    /// Returns the cached output for `input`, converting it first if needed.
    pub fn get_or_convert(&self, converter: &dyn Converter, input: &[u8]) -> Result<PathBuf> {
        self.get_or_convert_parts(converter, &[input], input)
    }

    /// Returns the cached output keyed by streaming `key_parts` directly into
    /// BLAKE3, passing `input` to `converter.convert` only on a cache miss.
    pub fn get_or_convert_parts(
        &self,
        converter: &dyn Converter,
        key_parts: &[&[u8]],
        input: &[u8],
    ) -> Result<PathBuf> {
        let looking = larp_tracy::zone!("cache: look up");
        let key = CacheKey::new_parts(converter, key_parts);
        let path = self.path_for(&key);
        let found = path.is_file();
        drop(looking);
        if found {
            tracing::trace!(converter = converter.id(), key = %key.to_hex(), "cache: hit");
            return Ok(path);
        }
        let output = converter
            .convert(input)
            .with_context(|| format!("converter {} v{}", converter.id(), converter.version()))?;
        let _zone = larp_tracy::zone!("cache: write");
        let dir = path.parent().expect("hashed path has a parent");
        std::fs::create_dir_all(dir)?;
        // Write-then-rename so readers never see partial output.
        let tmp = tempfile_in(dir);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        let written = file.write_all(&output);
        drop(file);
        let published = written.and_then(|()| std::fs::rename(&tmp, &path));
        if published.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        published?;
        Ok(path)
    }
}

fn tempfile_in(dir: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".tmp-{}-{n}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct DummyConverter {
        id: &'static str,
        version: u32,
        calls: AtomicUsize,
        last_input: Mutex<Vec<u8>>,
    }

    impl DummyConverter {
        fn new(id: &'static str, version: u32) -> Self {
            Self {
                id,
                version,
                calls: AtomicUsize::new(0),
                last_input: Mutex::new(Vec::new()),
            }
        }
    }

    impl Converter for DummyConverter {
        fn id(&self) -> &'static str {
            self.id
        }
        fn version(&self) -> u32 {
            self.version
        }
        fn convert(&self, input: &[u8]) -> Result<Vec<u8>> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            *self.last_input.lock().unwrap() = input.to_vec();
            Ok(input.iter().rev().copied().collect())
        }
    }

    fn temp_cache() -> (Cache, PathBuf) {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "nohitch-pipeline-cache-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        (Cache::open(&dir).expect("temp cache outside repo"), dir)
    }

    #[test]
    fn cache_key_new_parts_matches_new_byte_for_byte() {
        let conv = DummyConverter::new("shader.dxil", 2);
        let build = [0xABu8; 32];
        let wave32 = [1u8];
        let diag = [0u8];
        let rules = [0xCDu8; 32];
        let container: Vec<u8> = (0..1024).map(|i| (i * 37 % 251) as u8).collect();

        let parts: [&[u8]; 5] = [&build[..], &wave32, &diag, &rules[..], &container];
        let joined = parts.concat();

        let streamed = CacheKey::new_parts(&conv, &parts);
        let monolithic = CacheKey::new(&conv, &joined);
        assert_eq!(streamed, monolithic);
        assert_eq!(streamed.to_hex(), monolithic.to_hex());

        // Empty slices scattered between parts do not alter the digest.
        let with_empties = CacheKey::new_parts(
            &conv,
            &[b"", &build[..], b"", &wave32, &diag, &rules[..], b"", &container, b""],
        );
        assert_eq!(with_empties, monolithic);

        // Empty parts list matches empty input.
        assert_eq!(CacheKey::new_parts(&conv, &[]), CacheKey::new(&conv, b""));

        // Distinct version or id yields distinct keys.
        let conv_v3 = DummyConverter::new("shader.dxil", 3);
        let conv_other = DummyConverter::new("shader-quad-mask.dxil", 2);
        assert_ne!(CacheKey::new_parts(&conv_v3, &parts), streamed);
        assert_ne!(CacheKey::new_parts(&conv_other, &parts), streamed);
    }

    #[test]
    fn get_or_convert_parts_shares_existing_cache_entries_and_avoids_concat() {
        let (cache, dir) = temp_cache();
        let conv = DummyConverter::new("shader.dxil", 2);
        let prefix = b"build-stamp-and-flags";
        let payload = b"dxbc-container-payload";
        let joined = [prefix.as_slice(), payload.as_slice()].concat();

        // Miss via streaming parts: converter receives only `payload`, path matches `CacheKey::new(&joined)`.
        let path = cache
            .get_or_convert_parts(&conv, &[prefix, payload], payload)
            .unwrap();
        assert_eq!(path, cache.path_for(&CacheKey::new(&conv, &joined)));
        assert_eq!(conv.calls.load(Ordering::Relaxed), 1);
        assert_eq!(*conv.last_input.lock().unwrap(), payload);

        // Hit via streaming parts: converter is not invoked again.
        let path2 = cache
            .get_or_convert_parts(&conv, &[prefix, payload], payload)
            .unwrap();
        assert_eq!(path2, path);
        assert_eq!(conv.calls.load(Ordering::Relaxed), 1);

        // Hit via legacy `get_or_convert(&joined)`: exact same cache path, zero re-conversion!
        let path3 = cache.get_or_convert(&conv, &joined).unwrap();
        assert_eq!(path3, path);
        assert_eq!(conv.calls.load(Ordering::Relaxed), 1);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
