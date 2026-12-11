//! The Played Set: the keys of the title pipelines a draw or a dispatch
//! of some run really used (`make::key_of`), kept beside the Pipeline
//! Packs in `played-pipelines.txt`, one key a line.
//!
//! Smart Pre-warm holds the menu and the world's load only for these (both
//! graphics and compute, plus exact quad-mask variants in `quad-pipelines.txt`);
//! unplayed compute and graphics pipelines compile in the background tail. A first run
//! has none yet and starts from a clean-room seed list of early pipelines
//! ([`load_initial`]). A draw notes its key ([`note`]): a read-locked
//! lookup, and the write lock only for a key the set lacks, so the hot path
//! takes no exclusive lock once a run's pipelines are in. The file is
//! written whole, to a temporary name renamed over it, by the metadata
//! flusher and at the end ([`save_if_dirty`]).

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, RwLock};

/// The file in the pipelines' folder.
pub(crate) const FILE: &str = "played-pipelines.txt";

/// A Played Set: its keys, and whether it holds keys its file lacks.
pub(crate) struct PlayedSet {
    keys: RwLock<HashSet<String>>,
    dirty: AtomicBool,
}

/// The keys a saved file lists: a key a line, blank lines and `#` comments
/// skipped.
fn parse(text: &str) -> HashSet<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_owned).collect()
}

impl PlayedSet {
    pub(crate) fn new() -> PlayedSet {
        PlayedSet { keys: RwLock::new(HashSet::new()), dirty: AtomicBool::new(false) }
    }

    /// Takes the set saved in `dir`, or `early_seed` when there is none or
    /// it is empty (the seed is then saved with the set), keeping any key
    /// noted before. The set as loaded.
    pub(crate) fn load(&self, dir: Option<&Path>, early_seed: &[&str]) -> HashSet<String> {
        let saved = dir.and_then(|d| std::fs::read_to_string(d.join(FILE)).ok()).map(|t| parse(&t)).unwrap_or_default();
        let seeded = saved.is_empty() && !early_seed.is_empty();
        let mut loaded = if saved.is_empty() { early_seed.iter().map(|&k| k.to_owned()).collect() } else { saved };
        let mut keys = self.keys.write().unwrap_or_else(|e| e.into_inner());
        let noted_before = keys.iter().any(|k| !loaded.contains(k));
        loaded.extend(keys.drain());
        keys.clone_from(&loaded);
        if seeded || noted_before {
            self.dirty.store(true, Ordering::Release);
        }
        loaded
    }

    /// Notes `key`; whether it is new. A key already in the set takes the
    /// read lock only.
    pub(crate) fn note(&self, key: &str) -> bool {
        if self.contains(key) {
            return false;
        }
        let new = self.keys.write().unwrap_or_else(|e| e.into_inner()).insert(key.to_owned());
        if new {
            self.dirty.store(true, Ordering::Release);
        }
        new
    }

    pub(crate) fn contains(&self, key: &str) -> bool {
        self.keys.read().unwrap_or_else(|e| e.into_inner()).contains(key)
    }

    /// Whether keys were noted since the last save.
    pub(crate) fn dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    /// Writes the set to `dir`, sorted, to a temporary file renamed over
    /// [`FILE`], if keys were noted since the last save; whether it wrote.
    /// A failed write leaves the set to the next save.
    pub(crate) fn save_if_dirty(&self, dir: &Path) -> std::io::Result<bool> {
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return Ok(false);
        }
        let mut keys: Vec<String> = self.keys.read().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect();
        keys.sort_unstable();
        let mut text = String::with_capacity(keys.len() * 33 + 64);
        text.push_str("# NoHitch Played Set: pipelines a draw or dispatch used, one key a line\n");
        for key in &keys {
            text.push_str(key);
            text.push('\n');
        }
        let path = dir.join(FILE);
        let tmp = path.with_extension("tmp");
        let written = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &path));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            self.dirty.store(true, Ordering::Release);
            return Err(e);
        }
        Ok(true)
    }
}

/// This run's Played Set.
static PLAYED: LazyLock<PlayedSet> = LazyLock::new(PlayedSet::new);

/// Reads the Played Set saved in `dir` (`None`: no cache folder), or, when
/// there is none or it is empty, takes `early_seed`; this run's set from
/// then on, with any key noted before. The set as loaded.
#[allow(dead_code)] // Called when the pipeline list is read (lane 2, Smart Pre-warm).
pub(crate) fn load_initial(dir: Option<&Path>, early_seed: &[&str]) -> HashSet<String> {
    PLAYED.load(dir, early_seed)
}

/// A draw or a dispatch used the pipeline with `key`.
#[allow(dead_code)] // Called by draws and dispatches (lane 2, Smart Pre-warm).
pub(crate) fn note(key: &str) {
    PLAYED.note(key);
}

/// Whether a draw or a dispatch of some run used the pipeline with `key`.
#[allow(dead_code)] // Called by the Essential tier (lane 2, Smart Pre-warm).
pub(crate) fn is_played(key: &str) -> bool {
    PLAYED.contains(key)
}

/// Whether keys were noted since the last save.
pub(crate) fn dirty() -> bool {
    PLAYED.dirty()
}

/// Writes the set to `dir` if keys were noted since the last save.
pub(crate) fn save_if_dirty(dir: &Path) {
    match PLAYED.save_if_dirty(dir) {
        Ok(true) => tracing::debug!("played set: saved for the next start"),
        Ok(false) => {}
        Err(e) => tracing::warn!(error = %e, "played set: not saved, kept for the next save"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::pack::tests::scratch;

    #[test]
    fn a_first_run_starts_from_the_seed() {
        let dir = scratch("played-seed");
        let set = PlayedSet::new();
        let loaded = set.load(Some(&dir), &["aa", "bb"]);
        assert_eq!(loaded, HashSet::from(["aa".to_owned(), "bb".to_owned()]));
        assert!(set.contains("aa") && set.contains("bb") && !set.contains("cc"));
        // The seed is saved with the set, so the next run keeps it.
        assert!(set.dirty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_cache_folder_also_takes_the_seed() {
        let set = PlayedSet::new();
        assert_eq!(set.load(None, &["aa"]), HashSet::from(["aa".to_owned()]));
    }

    #[test]
    fn an_empty_file_takes_the_seed() {
        let dir = scratch("played-empty");
        std::fs::write(dir.join(FILE), "# nothing yet\n\n   \n").unwrap();
        let set = PlayedSet::new();
        assert_eq!(set.load(Some(&dir), &["aa"]), HashSet::from(["aa".to_owned()]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_saved_set_wins_over_the_seed_and_skips_comments() {
        let dir = scratch("played-saved");
        std::fs::write(dir.join(FILE), "# played\r\nk1\n\n  k2  \n#k3\n").unwrap();
        let set = PlayedSet::new();
        let loaded = set.load(Some(&dir), &["seed"]);
        assert_eq!(loaded, HashSet::from(["k1".to_owned(), "k2".to_owned()]));
        assert!(!set.contains("seed") && !set.contains("k3"));
        assert!(!set.dirty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn notes_mark_the_set_dirty_once_per_new_key() {
        let set = PlayedSet::new();
        set.load(None, &[]);
        assert!(!set.dirty());
        assert!(set.note("k1"));
        assert!(set.dirty());
        assert!(!set.note("k1"), "a key noted twice");
        assert!(set.contains("k1"));
    }

    #[test]
    fn saves_round_trip_and_only_when_dirty() {
        let dir = scratch("played-save");
        let set = PlayedSet::new();
        set.load(Some(&dir), &["seed"]);
        set.note("k2");
        set.note("k1");
        assert!(set.save_if_dirty(&dir).unwrap());
        assert!(!set.dirty());
        assert!(!set.save_if_dirty(&dir).unwrap(), "saved with nothing new");
        let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
        let lines: Vec<&str> = text.lines().filter(|l| !l.starts_with('#') && !l.is_empty()).collect();
        assert_eq!(lines, ["k1", "k2", "seed"], "keys not one a line, in order");
        // No temporary file is left beside it.
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, [std::ffi::OsString::from(FILE)]);
        // The next run reads it back, the seed no longer needed.
        let next = PlayedSet::new();
        let loaded = next.load(Some(&dir), &["other"]);
        assert_eq!(loaded, HashSet::from(["k1".to_owned(), "k2".to_owned(), "seed".to_owned()]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_save_stays_dirty() {
        let dir = scratch("played-fail");
        let set = PlayedSet::new();
        set.load(None, &[]);
        set.note("k1");
        // A folder that does not exist: the write fails.
        assert!(set.save_if_dirty(&dir.join("missing").join("deeper")).is_err());
        assert!(set.dirty());
        assert!(set.save_if_dirty(&dir).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keys_noted_before_loading_are_kept() {
        let dir = scratch("played-early");
        std::fs::write(dir.join(FILE), "k1\n").unwrap();
        let set = PlayedSet::new();
        set.note("k0");
        let loaded = set.load(Some(&dir), &[]);
        assert!(loaded.contains("k0") && loaded.contains("k1"));
        assert!(set.dirty(), "the early note is not in the file yet");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn notes_from_many_threads_all_land() {
        let set = PlayedSet::new();
        set.load(None, &[]);
        std::thread::scope(|s| {
            for t in 0..8 {
                let set = &set;
                s.spawn(move || {
                    for i in 0..500 {
                        set.note(&format!("k{}", i % 250 + t * 100));
                        assert!(set.contains(&format!("k{}", i % 250 + t * 100)));
                    }
                });
            }
        });
        // Keys k0..k949 by construction.
        assert!((0..950).all(|i| set.contains(&format!("k{i}"))));
    }

    #[test]
    fn the_global_set_notes_and_answers() {
        // A key no other test uses: the global set is shared by the tests.
        let key = "global-played-test-key-0d1f";
        assert!(!is_played(key));
        note(key);
        assert!(is_played(key));
        assert!(dirty());
    }
}
