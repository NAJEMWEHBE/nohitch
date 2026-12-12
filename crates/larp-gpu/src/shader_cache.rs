//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it (the BLAKE3 of its sources and settings, [`build`]),
//! and by the rules by hash that apply to the container's program
//! (`larp_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, one that did not change keeps its translations
//! through a rebuild, and a rule by hash edited, added or removed translates
//! again only the programs it applies to. Entries go through
//! `larp-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use larp_pipeline::{Cache, Converter};
use larp_shader::emit::{HostShader, StaticSampler, UserData, Wave64Form};
use larp_shader::resource::RootIndexedView;
use larp_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// What identifies this translator: the BLAKE3 of its sources
/// (`larp_shader::sources`: the rules by hash are not among them, each
/// program's key takes its own, [`cached`]), of this file (the entries' encoding), of
/// the package version, and of the translation settings it runs with (the loop limit, the view heap's null slot and the
/// end of the title's slots there and where they go on past the host's slots, the clean-up passes, and every
/// `LARP_` switch a translation reads, `larp_shader::SWITCHES`).
fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        let limit = larp_shader::emit::loop_limit();
        if limit != larp_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::info!(
                limit,
                "LARP_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut hash = blake3::Hasher::new();
        for source in larp_shader::sources().iter().copied().chain([include_str!("shader_cache.rs")]) {
            hash.update(&(source.len() as u64).to_le_bytes());
            hash.update(source.as_bytes());
        }
        hash.update(env!("CARGO_PKG_VERSION").as_bytes());
        hash.update(&limit.to_le_bytes());
        // So are the view heap's null slot (it differs by host GPU) and the
        // null slot that ends the title's slots there (it follows from the
        // host's own regions, `descriptor/host.rs`): a translation cached
        // with another clamp must not be served.
        crate::descriptor::host::probe_view_limit();
        hash.update(&larp_shader::emit::view_heap_limit().to_le_bytes());
        hash.update(&larp_shader::emit::view_title_limit().to_le_bytes());
        hash.update(&larp_shader::emit::view_title_resume().to_le_bytes());
        // And whether the host runs waves of 32 (wave64 programs are made
        // for them then): known once the host is made, as it is now.
        hash.update(&[u8::from(larp_shader::emit::host_uses_wave32())]);
        // So are the switches a translation reads: without them here a
        // run with a translator switch set is served the translations an
        // earlier run of the same executable cached with the switch unset.
        for name in larp_shader::SWITCHES {
            hash.update(name.as_bytes());
            hash.update(b"=");
            if let Some(value) = std::env::var_os(name) {
                hash.update(value.as_encoded_bytes());
            }
            hash.update(&[0]);
        }
        // And which clean-up passes ran over the translated code.
        hash.update(&larp_shader::emit::shader_opt().to_le_bytes());
        *hash.finalize().as_bytes()
    })
}

/// Combined build stamp for the pipeline warm index: BLAKE3 over the
/// translator's [`build`] digest, the loaded shader replacements'
/// [`crate::shader_replace::stamp`], and `pipeline/host.rs` (root-signature / PSO state).
pub(crate) fn build_stamp() -> &'static [u8; 32] {
    static STAMP: OnceLock<[u8; 32]> = OnceLock::new();
    STAMP.get_or_init(|| {
        combine_build_stamp(
            build(),
            crate::shader_replace::stamp(),
            include_str!("pipeline/host.rs").as_bytes(),
        )
    })
}

fn combine_build_stamp(translator_build: &[u8; 32], replace_stamp: &[u8; 32], host_source: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(translator_build);
    h.update(replace_stamp);
    h.update(host_source);
    *h.finalize().as_bytes()
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| larp_shader::emit::translate(c).map_err(|e| e.to_string());
    translation(container, "shader.dxil", translate)
}

/// The quad mask variant of a pixel program's translation
/// (`larp_shader::emit::translate_quad_masked`), from the cache when there
/// is one: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_quad_masked(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| larp_shader::emit::translate_quad_masked(c).map_err(|e| e.to_string());
    translation(container, "shader-quad-mask.dxil", translate)
}

fn translation(
    container: &[u8],
    id: &'static str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    match CACHE.get() {
        Some(cache) => cached(
            cache,
            id,
            build(),
            larp_shader::emit::host_uses_wave32(),
            larp_shader::emit::differs_by_diagnostics(container),
            &larp_shader::emit::rules_for(container),
            container,
            translate,
        ),
        None => translate(container),
    }
}

/// The cache entry's converter: the container in, the encoded translation out.
/// `ran` tells a miss from a hit; `made` keeps the translation a miss made,
/// which [`cached`] returns as it is once the entry is written, rather than
/// read it back from disk and decode it again.
struct Translate<F> {
    /// The converter's name: the translation or its quad mask variant.
    id: &'static str,
    translate: F,
    ran: AtomicBool,
    made: std::sync::Mutex<Option<HostShader>>,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        // Version 1 did not distinguish translations made for 32-lane hosts.
        2
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(input).map_err(anyhow::Error::msg)?;
        let encoded = {
            let _zone = larp_tracy::zone!("shader cache: encode");
            encode(&shader)
        };
        *self.made.lock().unwrap_or_else(|e| e.into_inner()) = Some(shader);
        Ok(encoded)
    }
}

/// `diagnostics`: whether this build's translation of the container is one a
/// build without the diagnostics feature does not make
/// (`larp_shader::emit::differs_by_diagnostics`). Only those entries are
/// kept apart: every other translation is the same in both builds, which
/// share them. `rules`: the digest of the rules by hash that apply to the
/// container's program (`larp_shader::emit::rules_for`).
fn cached(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let wave32_byte = [u8::from(wave32)];
    let diagnostics_byte = [u8::from(diagnostics)];
    let key_parts: [&[u8]; 5] = [&build[..], &wave32_byte, &diagnostics_byte, &rules[..], container];
    let converter = Translate {
        id,
        translate,
        ran: AtomicBool::new(false),
        made: std::sync::Mutex::new(None),
    };
    for _ in 0..2 {
        let path = match cache.get_or_convert_parts(&converter, &key_parts, container) {
            Ok(path) => path,
            Err(e) => {
                // A translation made but not written (a full disk, a folder
                // that cannot be written) is still the shader.
                let made = converter.made.lock().unwrap_or_else(|e| e.into_inner()).take();
                let Some(shader) = made else { return Err(format!("{e:#}")) };
                MISSES.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(error = %format!("{e:#}"), "shader cache: translated, the entry not written");
                return Ok(shader);
            }
        };
        // A miss: the translation just made and written, as it is.
        if let Some(shader) = converter.made.lock().unwrap_or_else(|e| e.into_inner()).take() {
            MISSES.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(path = %path.display(), "shader cache: translated and cached");
            return Ok(shader);
        }
        let read = {
            let _zone = larp_tracy::zone!("shader cache: read");
            #[cfg(test)]
            tests::DISK_READS.set(tests::DISK_READS.get() + 1);
            std::fs::read(&path).ok().and_then(|b| decode(&b))
        };
        if let Some(shader) = read {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(path = %path.display(), "shader cache: {what}");
            return Ok(shader);
        }
        tracing::debug!(path = %path.display(), "shader cache: entry unreadable, translated again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container)
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    let wave64_flags = u32::from(s.wave64_form.as_u8()) | (u32::from(s.wave64_rule_fell_through) << 8);
    word(&mut out, wave64_flags);
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let wave64_flags = r.word()?;
    if wave64_flags & !0x1FF != 0 {
        return None;
    }
    let wave64_form = Wave64Form::from_u8((wave64_flags & 0xFF) as u8)?;
    let wave64_rule_fell_through = (wave64_flags >> 8) & 1 != 0;
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
        half_accesses,
        lds_meetings,
        constant_reads,
        slot_views,
        wave64_form,
        wave64_rule_fell_through,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    thread_local! {
        /// Entries [`cached`] read from disk on this thread.
        pub(crate) static DISK_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    fn shader() -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: b"DXBC-not-really-but-bytes".to_vec(),
            user_data: vec![UserData { index: 3, slot: 1, root: RootType::Constants, dword: 3 }],
            samplers: vec![[1, 2, 3, 4]],
            static_samplers: Vec::new(),
            root_cbvs: vec![2],
            root_srvs: Vec::new(),
            root_uavs: vec![5],
            root_indexed_views: Vec::new(),
            half_views: vec![(1, 7)],
            half_accesses: 4,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            wave64_form: Wave64Form::NotApplicable,
            wave64_rule_fell_through: false,
        }
    }

    fn cache() -> (Cache, PathBuf) {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "kerosene-shader-cache-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        (Cache::open(&dir).expect("a cache outside the repository"), dir)
    }

    #[test]
    fn a_miss_returns_the_translation_without_reading_it_back() {
        let (cache, dir) = cache();
        let runs = AtomicUsize::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        let reads = DISK_READS.get();
        let got = cached(&cache, "test.dxil", &[7; 32], false, false, &[0; 32], b"container", translate).unwrap();
        assert_eq!(got, shader());
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert_eq!(DISK_READS.get(), reads, "a miss read its entry back from disk");
        // The entry was still written: a second ask is a hit, read from disk and not
        // translated, and gives the same shader.
        let got = cached(&cache, "test.dxil", &[7; 32], false, false, &[0; 32], b"container", translate).unwrap();
        assert_eq!(got, shader());
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert_eq!(DISK_READS.get(), reads + 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cache_that_cannot_be_written_still_gives_the_translation() {
        let (cache, dir) = cache();
        // Every entry's folder name is taken by a file: no entry can be written.
        for i in 0..=255u8 {
            std::fs::write(dir.join(format!("{i:02x}")), b"").unwrap();
        }
        let got = cached(&cache, "test.dxil", &[9; 32], false, false, &[0; 32], b"container", |_: &[u8]| Ok(shader()));
        assert_eq!(got, Ok(shader()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_translation_is_an_error_and_writes_nothing() {
        let (cache, dir) = cache();
        let failed = cached(&cache, "test.dxil", &[1; 32], false, false, &[0; 32], b"c", |_: &[u8]| {
            Err("no".to_owned())
        });
        assert!(failed.unwrap_err().contains("no"));
        let written = walk_files(&dir);
        assert_eq!(written, 0, "an entry was written for a failed translation");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_encoding_round_trips() {
        assert_eq!(decode(&encode(&shader())), Some(shader()));
    }

    #[test]
    fn wave64_form_and_rule_fallthrough_round_trip() {
        let mut s = shader();
        s.wave64_form = Wave64Form::LocalWavesAnyApprox;
        s.wave64_rule_fell_through = true;
        assert_eq!(decode(&encode(&s)), Some(s));
    }

    #[test]
    fn decode_rejects_truncated_invalid_form_and_reserved_wave64_flags() {
        let encoded = encode(&shader());
        assert!(encoded.len() >= 4);

        // (a) Pre-PR entry layout (4 bytes shorter, missing wave64_flags trailing word).
        assert_eq!(decode(&encoded[..encoded.len() - 4]), None);

        // (b) Out-of-range wave64 form byte (>= Wave64Form::COUNT).
        for bad_form in [Wave64Form::COUNT as u8, 255u8] {
            let mut bytes = encoded.clone();
            let tail = bytes.len() - 4;
            bytes[tail..].copy_from_slice(&u32::from(bad_form).to_le_bytes());
            assert_eq!(decode(&bytes), None, "form byte {bad_form} must be rejected");
        }

        // (c) Nonzero reserved bits (bits 9..31) in wave64_flags.
        for bad_flags in [1u32 << 9, 1u32 << 31, (1u32 << 9) | 0x100 | 1] {
            let mut bytes = encoded.clone();
            let tail = bytes.len() - 4;
            bytes[tail..].copy_from_slice(&bad_flags.to_le_bytes());
            assert_eq!(
                decode(&bytes),
                None,
                "reserved wave64_flags {bad_flags:#x} must be rejected"
            );
        }
    }

    #[test]
    fn build_stamp_combines_translator_build_and_replacement_stamp() {
        let a = combine_build_stamp(&[1u8; 32], &[2u8; 32], b"host-v1");
        let b = combine_build_stamp(&[1u8; 32], &[2u8; 32], b"host-v1");
        let diff_build = combine_build_stamp(&[3u8; 32], &[2u8; 32], b"host-v1");
        let diff_replace = combine_build_stamp(&[1u8; 32], &[4u8; 32], b"host-v1");
        let diff_host = combine_build_stamp(&[1u8; 32], &[2u8; 32], b"host-v2");
        assert_eq!(a, b);
        assert_ne!(a, [0u8; 32]);
        assert_ne!(a, diff_build);
        assert_ne!(a, diff_replace);
        assert_ne!(a, diff_host);
        assert_eq!(
            *build_stamp(),
            combine_build_stamp(
                build(),
                crate::shader_replace::stamp(),
                include_str!("pipeline/host.rs").as_bytes(),
            )
        );
    }

    #[test]
    fn cached_hits_entries_written_with_legacy_concatenated_key() {
        struct LegacyWriter(&'static str);
        impl Converter for LegacyWriter {
            fn id(&self) -> &'static str {
                self.0
            }
            fn version(&self) -> u32 {
                2
            }
            fn convert(&self, _: &[u8]) -> anyhow::Result<Vec<u8>> {
                Ok(encode(&shader()))
            }
        }
        let (cache, dir) = cache();
        let build_hash = [9u8; 32];
        let rules_hash = [5u8; 32];
        let container = b"legacy-shader-container-bytes";
        let legacy_input = [&build_hash[..], &[1u8], &[0u8], &rules_hash[..], container].concat();
        cache.get_or_convert(&LegacyWriter("test.dxil"), &legacy_input).unwrap();

        let runs = AtomicUsize::new(0);
        let got = cached(
            &cache,
            "test.dxil",
            &build_hash,
            true,
            false,
            &rules_hash,
            container,
            |_| {
                runs.fetch_add(1, Ordering::Relaxed);
                Ok(shader())
            },
        )
        .unwrap();
        assert_eq!(got, shader());
        assert_eq!(runs.load(Ordering::Relaxed), 0, "streaming cache key must hit legacy entry");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn walk_files(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| if e.path().is_dir() { walk_files(&e.path()) } else { 1 })
            .sum()
    }
}
