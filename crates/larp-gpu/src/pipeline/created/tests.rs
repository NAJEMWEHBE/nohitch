use super::*;

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("nohitch-created-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn hash_of(container: &[u8]) -> String {
    blake3::hash(container).to_hex()[..16].to_owned()
}

fn containers_of(sizes: &[usize]) -> Vec<(String, Vec<u8>)> {
    sizes
        .iter()
        .enumerate()
        .map(|(i, &n)| {
            let container: Vec<u8> = (0..n)
                .map(|b| (b + i * 7) as u8)
                .chain([i as u8, 0xAA])
                .collect();
            (hash_of(&container), container)
        })
        .collect()
}

fn saved(dir: &Path, bodies: &[(String, Vec<u8>)]) -> ShaderFiles {
    let mut files = ShaderFiles::default();
    append_shaders(dir, &mut files, bodies).unwrap();
    files
}

#[test]
fn saved_shaders_round_trip_through_the_lazy_store() {
    let dir = temp_dir("round-trip");
    let bodies = containers_of(&[10, 300, 4096]);
    saved(&dir, &bodies);
    let store = ShaderStore::open_in(&dir);
    assert_eq!(store.len(), 3);
    for (hash, container) in &bodies {
        assert!(store.contains(hash));
        assert_eq!(store.read(hash).as_deref(), Some(container.as_slice()));
    }
    assert!(!store.contains("0000000000000000"));
    assert_eq!(store.read("0000000000000000"), None);
    assert_eq!(
        store.scanned(),
        0,
        "an intact index is opened without a look into the containers' file"
    );
}

#[test]
fn a_second_save_appends_to_both_files() {
    let dir = temp_dir("second-save");
    let all = containers_of(&[16, 32, 48, 64]);
    let mut files = saved(&dir, &all[..2]);
    append_shaders(&dir, &mut files, &all[2..]).unwrap();
    let store = ShaderStore::open_in(&dir);
    assert_eq!(store.len(), 4);
    assert_eq!(store.scanned(), 0);
    for (hash, container) in &all {
        assert_eq!(store.read(hash).as_deref(), Some(container.as_slice()));
    }
    let idx = std::fs::read(dir.join(INDEX_FILE)).unwrap();
    assert!(idx.starts_with(INDEX_TAG));
    assert_eq!(idx.len(), INDEX_TAG.len() + 4 * INDEX_ENTRY);
}

#[test]
fn index_entries_are_hash_offset_and_length_little_endian() {
    let dir = temp_dir("layout");
    let bodies = containers_of(&[5]);
    saved(&dir, &bodies);
    let idx = std::fs::read(dir.join(INDEX_FILE)).unwrap();
    let entry = &idx[8..];
    let hash = u64::from_str_radix(&bodies[0].0, 16).unwrap();
    assert_eq!(u64::from_le_bytes(entry[..8].try_into().unwrap()), hash);
    // The payload follows the file's tag and the container's own 4-byte length.
    assert_eq!(u64::from_le_bytes(entry[8..16].try_into().unwrap()), 8 + 4);
    assert_eq!(
        u32::from_le_bytes(entry[16..20].try_into().unwrap()) as usize,
        bodies[0].1.len()
    );
}

#[test]
fn a_missing_index_is_rebuilt_once_from_the_containers_file() {
    let dir = temp_dir("rebuild");
    let bodies = containers_of(&[20, 21, 22]);
    saved(&dir, &bodies);
    std::fs::remove_file(dir.join(INDEX_FILE)).unwrap();
    let store = ShaderStore::open_in(&dir);
    assert_eq!(store.len(), 3);
    assert!(store.scanned() > 0);
    for (hash, container) in &bodies {
        assert_eq!(store.read(hash).as_deref(), Some(container.as_slice()));
    }
    assert!(
        dir.join(INDEX_FILE).is_file(),
        "the rebuilt index is written"
    );
    let again = ShaderStore::open_in(&dir);
    assert_eq!(again.len(), 3);
    assert_eq!(again.scanned(), 0, "the second open does not scan");
}

#[test]
fn an_index_behind_the_containers_file_is_caught_up() {
    let dir = temp_dir("catch-up");
    let all = containers_of(&[11, 12, 13, 14]);
    let files = saved(&dir, &all[..2]);
    // The containers are appended, the index not (a run that was killed between the two).
    append(&dir.join(SHADERS_FILE), files.whole, SHADERS_TAG, &all[2..]).unwrap();
    let store = ShaderStore::open_in(&dir);
    assert_eq!(store.len(), 4);
    assert!(store.scanned() > 0);
    for (hash, container) in &all {
        assert_eq!(store.read(hash).as_deref(), Some(container.as_slice()));
    }
    let idx = std::fs::read(dir.join(INDEX_FILE)).unwrap();
    assert_eq!(idx.len(), INDEX_TAG.len() + 4 * INDEX_ENTRY);
    assert_eq!(ShaderStore::open_in(&dir).scanned(), 0);
}

#[test]
fn a_torn_index_tail_is_cut_and_the_rest_kept() {
    let dir = temp_dir("torn");
    let bodies = containers_of(&[30, 31, 32]);
    saved(&dir, &bodies);
    let path = dir.join(INDEX_FILE);
    let mut idx = std::fs::read(&path).unwrap();
    idx.extend_from_slice(&[0xFF; 7]);
    std::fs::write(&path, &idx).unwrap();
    let store = ShaderStore::open_in(&dir);
    assert_eq!(store.len(), 3);
    assert_eq!(
        store.scanned(),
        0,
        "whole entries are trusted, only the torn bytes go"
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().len() as usize,
        INDEX_TAG.len() + 3 * INDEX_ENTRY
    );
    // A tear into the last entry loses that entry, which is scanned back from the containers.
    let mut idx = std::fs::read(&path).unwrap();
    idx.truncate(idx.len() - 9);
    std::fs::write(&path, &idx).unwrap();
    let store = ShaderStore::open_in(&dir);
    assert_eq!(store.len(), 3);
    assert!(store.scanned() > 0);
    for (hash, container) in &bodies {
        assert_eq!(store.read(hash).as_deref(), Some(container.as_slice()));
    }
    assert_eq!(
        std::fs::metadata(&path).unwrap().len() as usize,
        INDEX_TAG.len() + 3 * INDEX_ENTRY
    );
}

#[test]
fn an_index_that_points_past_the_containers_file_is_rebuilt() {
    let dir = temp_dir("past-end");
    let bodies = containers_of(&[40, 41]);
    saved(&dir, &bodies);
    // The containers' file is replaced by a shorter one (a cache cleared and refilled).
    let fresh = containers_of(&[9]);
    std::fs::remove_file(dir.join(SHADERS_FILE)).unwrap();
    append(&dir.join(SHADERS_FILE), 0, SHADERS_TAG, &fresh).unwrap();
    let store = ShaderStore::open_in(&dir);
    assert_eq!(store.len(), 1);
    assert_eq!(
        store.read(&fresh[0].0).as_deref(),
        Some(fresh[0].1.as_slice())
    );
    assert!(!store.contains(&bodies[0].0));
}

#[test]
fn a_container_that_no_longer_matches_its_hash_is_not_given() {
    let dir = temp_dir("mismatch");
    let bodies = containers_of(&[64]);
    saved(&dir, &bodies);
    let path = dir.join(SHADERS_FILE);
    let mut bin = std::fs::read(&path).unwrap();
    let last = bin.len() - 1;
    bin[last] ^= 0xFF;
    std::fs::write(&path, &bin).unwrap();
    let store = ShaderStore::open_in(&dir);
    assert!(store.contains(&bodies[0].0));
    assert_eq!(store.read(&bodies[0].0), None);
}

#[test]
fn only_a_requested_shader_is_read() {
    let dir = temp_dir("lazy");
    let bodies = containers_of(&[100, 2000, 30000]);
    saved(&dir, &bodies);
    let store = ShaderStore::open_in(&dir);
    assert_eq!(store.bytes_read(), 0);
    assert!(store.contains(&bodies[2].0));
    assert_eq!(
        store.bytes_read(),
        0,
        "asking whether a shader is there reads none of it"
    );
    assert!(store.read(&bodies[1].0).is_some());
    assert_eq!(
        store.bytes_read(),
        bodies[1].1.len() as u64,
        "one shader's bytes, no more"
    );
}

#[test]
fn a_torn_last_container_is_left_out_and_written_over() {
    let dir = temp_dir("torn-bin");
    let all = containers_of(&[50, 51]);
    let files = saved(&dir, &all[..1]);
    let path = dir.join(SHADERS_FILE);
    // A kill cut the second container short: its length is there, its bytes are not.
    let mut bin = std::fs::read(&path).unwrap();
    bin.extend_from_slice(&1000u32.to_le_bytes());
    bin.extend_from_slice(&[1, 2, 3]);
    std::fs::write(&path, &bin).unwrap();
    let store = ShaderStore::open_in(&dir);
    assert_eq!(store.len(), 1);
    assert_eq!(store.whole(), files.whole);
    let mut files = store.files();
    append_shaders(&dir, &mut files, &all[1..]).unwrap();
    let store = ShaderStore::open_in(&dir);
    assert_eq!(store.len(), 2);
    assert_eq!(store.read(&all[1].0).as_deref(), Some(all[1].1.as_slice()));
}

#[test]
fn no_folder_or_no_files_is_an_empty_store() {
    let dir = temp_dir("empty");
    let store = ShaderStore::open_in(&dir);
    assert_eq!(store.len(), 0);
    assert!(!store.contains("0123456789abcdef"));
    assert!(
        !dir.join(INDEX_FILE).exists(),
        "nothing is written for nothing"
    );
}

/// A reader backed by bytes that injects a non-EOF I/O error once a read crosses `fail_read_at`
/// or when `fail_seek_at` is sought to.
struct FaultyReader {
    data: Vec<u8>,
    pos: usize,
    fail_read_at: Option<usize>,
    fail_seek_at: Option<u64>,
}

impl FaultyReader {
    fn fail_read_at(data: Vec<u8>, offset: usize) -> Self {
        Self { data, pos: 0, fail_read_at: Some(offset), fail_seek_at: None }
    }

    fn fail_seek_at(data: Vec<u8>, offset: u64) -> Self {
        Self { data, pos: 0, fail_read_at: None, fail_seek_at: Some(offset) }
    }
}

impl Read for FaultyReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(limit) = self.fail_read_at {
            if self.pos >= limit {
                return Err(std::io::Error::other("simulated mid-file read I/O error"));
            }
            let allowed = (limit - self.pos).min(buf.len()).min(self.data.len().saturating_sub(self.pos));
            if allowed == 0 {
                return Ok(0);
            }
            buf[..allowed].copy_from_slice(&self.data[self.pos..self.pos + allowed]);
            self.pos += allowed;
            return Ok(allowed);
        }
        let avail = self.data.len().saturating_sub(self.pos).min(buf.len());
        buf[..avail].copy_from_slice(&self.data[self.pos..self.pos + avail]);
        self.pos += avail;
        Ok(avail)
    }
}

impl Seek for FaultyReader {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let next = match pos {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(d) => self.data.len() as i128 + i128::from(d),
            SeekFrom::Current(d) => self.pos as i128 + i128::from(d),
        };
        if next < 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "negative seek"));
        }
        let next = next as u64;
        if self.fail_seek_at == Some(next) {
            return Err(std::io::Error::other("simulated seek I/O error"));
        }
        self.pos = next as usize;
        Ok(next)
    }
}

#[test]
fn try_open_in_returns_err_when_shaders_path_is_a_directory() {
    let dir = temp_dir("dir-at-shaders-file");
    std::fs::create_dir_all(dir.join(SHADERS_FILE)).unwrap();
    assert!(
        ShaderStore::try_open_in(&dir).is_err(),
        "an unreadable path (directory at created-shaders.bin) must return Err, not an empty store"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn try_open_propagates_mid_file_scan_and_kept_index_io_errors_without_truncating() {
    let dir = temp_dir("io-error-no-truncate");
    let bodies = containers_of(&[32, 64, 96]);
    saved(&dir, &bodies);
    let bin_bytes = std::fs::read(dir.join(SHADERS_FILE)).unwrap();
    let file_len = bin_bytes.len() as u64;
    let first_end = SHADERS_TAG.len() + 4 + bodies[0].1.len();

    // 1. Mid-file read error inside `scan` (index absent -> must scan from tag end).
    std::fs::remove_file(dir.join(INDEX_FILE)).unwrap();
    let mut mid_body = FaultyReader::fail_read_at(bin_bytes.clone(), first_end + 10);
    let res = ShaderStore::try_open_with_reader(&dir, &mut mid_body, file_len);
    assert!(
        res.is_err(),
        "a mid-file read I/O error during scan must propagate as Err so save() cannot truncate created-shaders.bin"
    );
    assert!(
        !dir.join(INDEX_FILE).exists(),
        "a failed scan must not write a partial index"
    );

    // 2. Read error on container length header inside `scan`.
    let mut at_len = FaultyReader::fail_read_at(bin_bytes.clone(), first_end);
    assert!(
        ShaderStore::try_open_with_reader(&dir, &mut at_len, file_len).is_err(),
        "an I/O error reading the next container length in scan must propagate as Err"
    );

    // 3. Seek error entering `scan`.
    let mut bad_seek = FaultyReader::fail_seek_at(bin_bytes.clone(), SHADERS_TAG.len() as u64);
    assert!(
        ShaderStore::try_open_with_reader(&dir, &mut bad_seek, file_len).is_err(),
        "a seek I/O error entering scan must propagate as Err"
    );

    // 4. Mid-file read error inside `kept_index` when verifying the last entry's length prefix.
    saved(&dir, &bodies);
    let last_len_offset = bin_bytes.len() - bodies[2].1.len() - 4;
    let mut kept_err = FaultyReader::fail_read_at(bin_bytes.clone(), last_len_offset);
    assert!(
        ShaderStore::try_open_with_reader(&dir, &mut kept_err, file_len).is_err(),
        "a read I/O error inside kept_index must propagate as Err instead of treating the file as torn"
    );

    // 5. Genuine EOF mid-container (torn tail) still succeeds and stops at the last whole container.
    std::fs::remove_file(dir.join(INDEX_FILE)).unwrap();
    let mut torn = FaultyReader {
        data: bin_bytes[..first_end + 10].to_vec(),
        pos: 0,
        fail_read_at: None,
        fail_seek_at: None,
    };
    let store = ShaderStore::try_open_with_reader(&dir, &mut torn, file_len).unwrap();
    assert_eq!(store.len(), 1);
    assert_eq!(store.whole(), first_end as u64);

    let _ = std::fs::remove_dir_all(&dir);
}
