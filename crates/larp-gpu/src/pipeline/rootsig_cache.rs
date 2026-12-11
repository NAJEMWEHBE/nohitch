//! Canonical cache of D3D12 root signatures (`pipeline::host`).
//!
//! Many of the title's 60,000+ pipelines share identical translated binding
//! layouts (same stage visibilities, root constants, root descriptors, table
//! ranges and static samplers). Caching `(ID3D12RootSignature, Arc<[u8]>)` by a
//! canonical 32-byte BLAKE3 digest over every field of the root signature
//! description avoids redundant D3D12 serialization and device calls.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, RwLock};

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// Deterministic 32-byte BLAKE3 canonical key over `(is_compute, params, samplers)`.
///
/// Hashes every field of root constants, root descriptors, descriptor table
/// ranges, parameter visibility, static samplers, and the compute flag so two
/// identical layouts always produce the same key (even when descriptor range
/// pointers live at different memory addresses) and any field difference
/// produces a distinct key.
pub(crate) fn canonical_key(
    is_compute: bool,
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&[u8::from(is_compute)]);
    h.update(&(params.len() as u32).to_le_bytes());
    for p in params {
        h.update(&p.ParameterType.0.to_le_bytes());
        h.update(&p.ShaderVisibility.0.to_le_bytes());
        match p.ParameterType {
            D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => {
                // SAFETY: `ParameterType` selects the `Constants` union field.
                let c = unsafe { p.Anonymous.Constants };
                h.update(&c.ShaderRegister.to_le_bytes());
                h.update(&c.RegisterSpace.to_le_bytes());
                h.update(&c.Num32BitValues.to_le_bytes());
            }
            D3D12_ROOT_PARAMETER_TYPE_CBV
            | D3D12_ROOT_PARAMETER_TYPE_SRV
            | D3D12_ROOT_PARAMETER_TYPE_UAV => {
                // SAFETY: `ParameterType` selects the `Descriptor` union field.
                let d = unsafe { p.Anonymous.Descriptor };
                h.update(&d.ShaderRegister.to_le_bytes());
                h.update(&d.RegisterSpace.to_le_bytes());
                h.update(&d.Flags.0.to_le_bytes());
            }
            D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => {
                // SAFETY: `ParameterType` selects the `DescriptorTable` union field.
                let t = unsafe { p.Anonymous.DescriptorTable };
                h.update(&t.NumDescriptorRanges.to_le_bytes());
                if t.NumDescriptorRanges > 0 && !t.pDescriptorRanges.is_null() {
                    // SAFETY: `pDescriptorRanges` points to `NumDescriptorRanges` live ranges.
                    let ranges = unsafe {
                        std::slice::from_raw_parts(
                            t.pDescriptorRanges,
                            t.NumDescriptorRanges as usize,
                        )
                    };
                    for r in ranges {
                        h.update(&r.RangeType.0.to_le_bytes());
                        h.update(&r.NumDescriptors.to_le_bytes());
                        h.update(&r.BaseShaderRegister.to_le_bytes());
                        h.update(&r.RegisterSpace.to_le_bytes());
                        h.update(&r.Flags.0.to_le_bytes());
                        h.update(&r.OffsetInDescriptorsFromTableStart.to_le_bytes());
                    }
                }
            }
            _ => {
                h.update(&[0xff]);
            }
        }
    }
    h.update(&(samplers.len() as u32).to_le_bytes());
    for s in samplers {
        h.update(&s.Filter.0.to_le_bytes());
        h.update(&s.AddressU.0.to_le_bytes());
        h.update(&s.AddressV.0.to_le_bytes());
        h.update(&s.AddressW.0.to_le_bytes());
        h.update(&s.MipLODBias.to_bits().to_le_bytes());
        h.update(&s.MaxAnisotropy.to_le_bytes());
        h.update(&s.ComparisonFunc.0.to_le_bytes());
        h.update(&s.BorderColor.0.to_le_bytes());
        h.update(&s.MinLOD.to_bits().to_le_bytes());
        h.update(&s.MaxLOD.to_bits().to_le_bytes());
        h.update(&s.ShaderRegister.to_le_bytes());
        h.update(&s.RegisterSpace.to_le_bytes());
        h.update(&s.ShaderVisibility.0.to_le_bytes());
    }
    *h.finalize().as_bytes()
}

struct RootSigCache<V> {
    map: RwLock<HashMap<(usize, [u8; 32]), V>>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl<V: Clone> RootSigCache<V> {
    fn new() -> Self {
        Self {
            map: RwLock::new(HashMap::new()),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    fn get_or_try_insert_with<E>(
        &self,
        device_id: usize,
        key: [u8; 32],
        create: impl FnOnce() -> Result<V, E>,
    ) -> Result<V, E> {
        let map_key = (device_id, key);
        if let Some(found) = self
            .map
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&map_key)
            .cloned()
        {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(found);
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let created = create()?;
        let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
        Ok(map.entry(map_key).or_insert(created).clone())
    }

    fn counts(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }

    fn clear(&self) {
        self.map.write().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

static CACHE: LazyLock<RootSigCache<(ID3D12RootSignature, Arc<[u8]>)>> =
    LazyLock::new(RootSigCache::new);

/// Returns a cached `(ID3D12RootSignature, Arc<[u8]>)` for `device` and the
/// given root signature description, serializing and creating it once on miss.
pub(crate) fn get_or_create(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    is_compute: bool,
) -> windows::core::Result<(ID3D12RootSignature, Arc<[u8]>)> {
    let device_id = device.as_raw() as usize;
    let key = canonical_key(is_compute, params, samplers);
    CACHE.get_or_try_insert_with(device_id, key, || {
        serialize_and_create(device, params, samplers, is_compute)
    })
}

/// Clears all cached root signatures (e.g. on device reset).
#[allow(dead_code)]
pub(crate) fn clear() {
    CACHE.clear();
}

/// Cache hits and misses since process start.
#[allow(dead_code)]
pub(crate) fn counts() -> (u64, u64) {
    CACHE.counts()
}

fn serialize_and_create(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    is_compute: bool,
) -> windows::core::Result<(ID3D12RootSignature, Arc<[u8]>)> {
    let input = if is_compute {
        D3D12_ROOT_SIGNATURE_FLAG_NONE
    } else {
        D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: input
                    | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
            },
        },
    };
    // SAFETY: the description points at live arrays; the blob is read in
    // full before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error)) {
            if let Some(error) = error {
                let text = std::slice::from_raw_parts(
                    error.GetBufferPointer().cast::<u8>(),
                    error.GetBufferSize(),
                );
                tracing::warn!(
                    "host root signature: not serialized: {}",
                    String::from_utf8_lossy(text)
                );
            }
            return Err(e);
        }
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        let rs = device.CreateRootSignature(0, bytes)?;
        for s in samplers {
            crate::sampler::record_created(s.Filter, true);
        }
        Ok((rs, Arc::<[u8]>::from(bytes)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn sample_constants() -> D3D12_ROOT_PARAMETER1 {
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 16,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_VERTEX,
        }
    }

    fn sample_descriptor(kind: D3D12_ROOT_PARAMETER_TYPE) -> D3D12_ROOT_PARAMETER1 {
        D3D12_ROOT_PARAMETER1 {
            ParameterType: kind,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 3,
                    RegisterSpace: 1,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        }
    }

    fn sample_range() -> D3D12_DESCRIPTOR_RANGE1 {
        D3D12_DESCRIPTOR_RANGE1 {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: 1,
            BaseShaderRegister: 5,
            RegisterSpace: 1,
            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
            OffsetInDescriptorsFromTableStart: 0,
        }
    }

    fn table_param(ranges: &[D3D12_DESCRIPTOR_RANGE1], visibility: D3D12_SHADER_VISIBILITY) -> D3D12_ROOT_PARAMETER1 {
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: ranges.len() as u32,
                    pDescriptorRanges: ranges.as_ptr(),
                },
            },
            ShaderVisibility: visibility,
        }
    }

    fn sample_sampler() -> D3D12_STATIC_SAMPLER_DESC {
        D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_MIRROR,
            MipLODBias: 0.5,
            MaxAnisotropy: 8,
            ComparisonFunc: D3D12_COMPARISON_FUNC_LESS_EQUAL,
            BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_BLACK,
            MinLOD: 0.0,
            MaxLOD: 12.0,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        }
    }

    #[test]
    fn canonical_key_matches_for_identical_layouts_across_different_range_addresses() {
        let range_a = Box::new([sample_range()]);
        let range_b = Box::new([sample_range()]);
        assert_ne!(range_a.as_ptr(), range_b.as_ptr());

        let params_a = [
            sample_constants(),
            sample_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV),
            table_param(&*range_a, D3D12_SHADER_VISIBILITY_PIXEL),
        ];
        let params_b = [
            sample_constants(),
            sample_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV),
            table_param(&*range_b, D3D12_SHADER_VISIBILITY_PIXEL),
        ];
        let samplers = [sample_sampler()];

        let key_a = canonical_key(false, &params_a, &samplers);
        let key_b = canonical_key(false, &params_b, &samplers);
        assert_eq!(key_a, key_b);
        assert_ne!(key_a, [0u8; 32]);
    }

    #[test]
    fn canonical_key_is_sensitive_to_compute_flag() {
        let params = [sample_constants()];
        let samplers = [sample_sampler()];
        assert_ne!(
            canonical_key(false, &params, &samplers),
            canonical_key(true, &params, &samplers)
        );
    }

    #[test]
    fn canonical_key_is_sensitive_to_every_constant_field() {
        let base_param = sample_constants();
        let base = canonical_key(false, &[base_param], &[]);

        let mut p = base_param;
        p.ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;
        assert_ne!(base, canonical_key(false, &[p], &[]), "visibility");

        let mut p = base_param;
        p.Anonymous.Constants.ShaderRegister = 1;
        assert_ne!(base, canonical_key(false, &[p], &[]), "register");

        let mut p = base_param;
        p.Anonymous.Constants.RegisterSpace = 2;
        assert_ne!(base, canonical_key(false, &[p], &[]), "space");

        let mut p = base_param;
        p.Anonymous.Constants.Num32BitValues = 20;
        assert_ne!(base, canonical_key(false, &[p], &[]), "num_values");
    }

    #[test]
    fn canonical_key_is_sensitive_to_every_descriptor_field() {
        let base_param = sample_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV);
        let base = canonical_key(false, &[base_param], &[]);

        let mut p = base_param;
        p.ParameterType = D3D12_ROOT_PARAMETER_TYPE_CBV;
        assert_ne!(base, canonical_key(false, &[p], &[]), "kind cbv");

        let mut p = base_param;
        p.ParameterType = D3D12_ROOT_PARAMETER_TYPE_UAV;
        assert_ne!(base, canonical_key(false, &[p], &[]), "kind uav");

        let mut p = base_param;
        p.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        assert_ne!(base, canonical_key(false, &[p], &[]), "visibility");

        let mut p = base_param;
        p.Anonymous.Descriptor.ShaderRegister = 9;
        assert_ne!(base, canonical_key(false, &[p], &[]), "register");

        let mut p = base_param;
        p.Anonymous.Descriptor.RegisterSpace = 4;
        assert_ne!(base, canonical_key(false, &[p], &[]), "space");

        let mut p = base_param;
        p.Anonymous.Descriptor.Flags = D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC;
        assert_ne!(base, canonical_key(false, &[p], &[]), "flags");
    }

    #[test]
    fn canonical_key_is_sensitive_to_every_descriptor_table_range_field() {
        let base_ranges = [sample_range()];
        let base = canonical_key(
            false,
            &[table_param(&base_ranges, D3D12_SHADER_VISIBILITY_PIXEL)],
            &[],
        );

        assert_ne!(
            base,
            canonical_key(
                false,
                &[table_param(&base_ranges, D3D12_SHADER_VISIBILITY_VERTEX)],
                &[]
            ),
            "table visibility"
        );

        let two = [sample_range(), sample_range()];
        assert_ne!(
            base,
            canonical_key(false, &[table_param(&two, D3D12_SHADER_VISIBILITY_PIXEL)], &[]),
            "range count"
        );

        let mut r = sample_range();
        r.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
        assert_ne!(
            base,
            canonical_key(false, &[table_param(&[r], D3D12_SHADER_VISIBILITY_PIXEL)], &[]),
            "range type"
        );

        let mut r = sample_range();
        r.NumDescriptors = 4;
        assert_ne!(
            base,
            canonical_key(false, &[table_param(&[r], D3D12_SHADER_VISIBILITY_PIXEL)], &[]),
            "num descriptors"
        );

        let mut r = sample_range();
        r.BaseShaderRegister = 6;
        assert_ne!(
            base,
            canonical_key(false, &[table_param(&[r], D3D12_SHADER_VISIBILITY_PIXEL)], &[]),
            "base register"
        );

        let mut r = sample_range();
        r.RegisterSpace = 3;
        assert_ne!(
            base,
            canonical_key(false, &[table_param(&[r], D3D12_SHADER_VISIBILITY_PIXEL)], &[]),
            "range space"
        );

        let mut r = sample_range();
        r.Flags = D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC;
        assert_ne!(
            base,
            canonical_key(false, &[table_param(&[r], D3D12_SHADER_VISIBILITY_PIXEL)], &[]),
            "range flags"
        );

        let mut r = sample_range();
        r.OffsetInDescriptorsFromTableStart = 2;
        assert_ne!(
            base,
            canonical_key(false, &[table_param(&[r], D3D12_SHADER_VISIBILITY_PIXEL)], &[]),
            "range offset"
        );
    }

    #[test]
    fn canonical_key_is_sensitive_to_every_sampler_field() {
        let base_s = sample_sampler();
        let base = canonical_key(false, &[], &[base_s]);

        let mut s = base_s;
        s.Filter = D3D12_FILTER_ANISOTROPIC;
        assert_ne!(base, canonical_key(false, &[], &[s]), "filter");

        let mut s = base_s;
        s.AddressU = D3D12_TEXTURE_ADDRESS_MODE_BORDER;
        assert_ne!(base, canonical_key(false, &[], &[s]), "address u");

        let mut s = base_s;
        s.AddressV = D3D12_TEXTURE_ADDRESS_MODE_WRAP;
        assert_ne!(base, canonical_key(false, &[], &[s]), "address v");

        let mut s = base_s;
        s.AddressW = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
        assert_ne!(base, canonical_key(false, &[], &[s]), "address w");

        let mut s = base_s;
        s.MipLODBias = -1.0;
        assert_ne!(base, canonical_key(false, &[], &[s]), "mip lod bias");

        let mut s = base_s;
        s.MaxAnisotropy = 16;
        assert_ne!(base, canonical_key(false, &[], &[s]), "max anisotropy");

        let mut s = base_s;
        s.ComparisonFunc = D3D12_COMPARISON_FUNC_GREATER;
        assert_ne!(base, canonical_key(false, &[], &[s]), "comparison func");

        let mut s = base_s;
        s.BorderColor = D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE;
        assert_ne!(base, canonical_key(false, &[], &[s]), "border color");

        let mut s = base_s;
        s.MinLOD = 1.0;
        assert_ne!(base, canonical_key(false, &[], &[s]), "min lod");

        let mut s = base_s;
        s.MaxLOD = 4.0;
        assert_ne!(base, canonical_key(false, &[], &[s]), "max lod");

        let mut s = base_s;
        s.ShaderRegister = 1;
        assert_ne!(base, canonical_key(false, &[], &[s]), "shader register");

        let mut s = base_s;
        s.RegisterSpace = 2;
        assert_ne!(base, canonical_key(false, &[], &[s]), "register space");

        let mut s = base_s;
        s.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        assert_ne!(base, canonical_key(false, &[], &[s]), "shader visibility");
    }

    #[test]
    fn cache_deduplicates_per_device_and_never_caches_errors() {
        let cache: RootSigCache<Arc<[u8]>> = RootSigCache::new();
        let created = AtomicUsize::new(0);
        let key = [42u8; 32];

        let err: Result<Arc<[u8]>, &str> = cache.get_or_try_insert_with(0x1000, key, || {
            created.fetch_add(1, Ordering::Relaxed);
            Err("boom")
        });
        assert_eq!(err.unwrap_err(), "boom");
        assert_eq!(created.load(Ordering::Relaxed), 1);

        let a = cache
            .get_or_try_insert_with(0x1000, key, || -> Result<Arc<[u8]>, &str> {
                created.fetch_add(1, Ordering::Relaxed);
                Ok(Arc::from(&b"blob-a"[..]))
            })
            .unwrap();
        let b = cache
            .get_or_try_insert_with(0x1000, key, || -> Result<Arc<[u8]>, &str> {
                created.fetch_add(1, Ordering::Relaxed);
                Ok(Arc::from(&b"blob-should-not-run"[..]))
            })
            .unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(created.load(Ordering::Relaxed), 2);
        assert_eq!(cache.counts(), (1, 2));

        // Different device pointer with the same canonical key never collides.
        let other = cache
            .get_or_try_insert_with(0x2000, key, || -> Result<Arc<[u8]>, &str> {
                created.fetch_add(1, Ordering::Relaxed);
                Ok(Arc::from(&b"blob-dev2"[..]))
            })
            .unwrap();
        assert_eq!(&*other, b"blob-dev2");
        assert_eq!(created.load(Ordering::Relaxed), 3);

        // Clearing forces recreation.
        cache.clear();
        let after_clear = cache
            .get_or_try_insert_with(0x1000, key, || -> Result<Arc<[u8]>, &str> {
                created.fetch_add(1, Ordering::Relaxed);
                Ok(Arc::from(&b"blob-fresh"[..]))
            })
            .unwrap();
        assert_eq!(&*after_clear, b"blob-fresh");
        assert_eq!(created.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn cache_handles_concurrent_lookups_safely() {
        let cache = Arc::new(RootSigCache::<Arc<[u8]>>::new());
        let key = [9u8; 32];
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let cache = cache.clone();
                std::thread::spawn(move || {
                    for _ in 0..50 {
                        let val = cache
                            .get_or_try_insert_with(0xdeadbeef, key, || -> Result<Arc<[u8]>, ()> {
                                Ok(Arc::from(&b"shared-root-sig"[..]))
                            })
                            .unwrap();
                        assert_eq!(&*val, b"shared-root-sig");
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let (hits, misses) = cache.counts();
        assert!(hits >= 390, "expected mostly hits, got hits={hits} misses={misses}");
    }
}
