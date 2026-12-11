//! The performance overlay's pass at the present: the panel's picture and
//! the graph's strip blended over the final picture, in the swap chain's
//! buffer, after the upscaler and after frame generation.
//!
//! The pictures are premultiplied RGBA in upload buffers of ours, read by
//! the pixel shader as raw buffers through a root view (no descriptor
//! heap, no texture, no copy): a triangle over the output, cut by the
//! scissor to the picture's place, each pixel loading its texel by its
//! place. The panel's buffer is filled when the overlay's thread draws a
//! new panel (four times a second); the strip's at every present (a few
//! kilobytes). The buffers come from a small pool of ours: a buffer goes
//! back to it when the last list that read it has run (the caller keeps
//! what [`record`] returns until then).
//!
//! Into a float back buffer (scRGB) the colours are made linear; into the
//! eight- and ten-bit ones they are stored as they are, as the layer's
//! other panels are.
//!
//! The card's time for the pass is taken by two timestamps around it and
//! read back sixteen presents later, never waited for ([`card_ms`]).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{Image, Rect};

const SOURCE: &str = r#"
ByteAddressBuffer picture : register(t0);
cbuffer Place : register(b0) {
    uint left;
    uint top;
    uint width;
    uint linear_out;
};
float4 corner(uint i : SV_VertexID) : SV_Position {
    float2 uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    return float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}
float4 texel(float4 p : SV_Position) : SV_Target {
    uint2 at = uint2(p.xy) - uint2(left, top);
    uint v = picture.Load((at.y * width + at.x) * 4);
    float4 c = float4(v & 0xFF, (v >> 8) & 0xFF, (v >> 16) & 0xFF, v >> 24) / 255.0;
    if (linear_out != 0 && c.a > 0.0) {
        float3 s = c.rgb / c.a;
        float3 lo = s / 12.92;
        float3 hi = pow((s + 0.055) / 1.055, 2.4);
        c.rgb = (s <= 0.04045 ? lo : hi) * c.a;
    }
    return c;
}
"#;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// An upload buffer of the pool's, mapped, lent out until dropped.
pub(crate) struct Lease {
    buffer: Option<ID3D12Resource>,
    data: *mut u8,
    size: u64,
}

// SAFETY: D3D12 objects are free-threaded; `data` is the buffer's own
// persistent mapping, written only by the one who took the lease.
unsafe impl Send for Lease {}
// SAFETY: as above.
unsafe impl Sync for Lease {}

/// The pool's free buffers: the buffer, its mapping, its size.
struct Free(Vec<(ID3D12Resource, usize, u64)>);

static FREE: Mutex<Free> = Mutex::new(Free(Vec::new()));
/// At most this many buffers wait in the pool.
const POOL: usize = 12;

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(buffer) = self.buffer.take() {
            let mut free = lock(&FREE);
            if free.0.len() < POOL {
                free.0.push((buffer, self.data as usize, self.size));
            }
        }
    }
}

impl Lease {
    /// A buffer of at least `size` bytes: one of the pool's (no more than
    /// four times as large), or a new one.
    fn take(host: &crate::host::Host, size: u64) -> Option<Arc<Lease>> {
        let size = size.max(256);
        let found = {
            let mut free = lock(&FREE);
            let at = free.0.iter().position(|&(_, _, s)| s >= size && s <= 4 * size);
            at.map(|at| free.0.swap_remove(at))
        };
        let (buffer, data, size) = match found {
            Some((buffer, data, size)) => (buffer, data as *mut u8, size),
            None => {
                let size = size.next_multiple_of(64 << 10);
                let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, size)?;
                crate::host::name(&buffer, || "performance overlay".into());
                (buffer, data, size)
            }
        };
        Some(Arc::new(Lease { buffer: Some(buffer), data, size }))
    }

    /// Writes `image`'s texels at the buffer's start.
    fn write(&self, image: &Image) {
        let bytes = image.texels.len() * 4;
        debug_assert!(bytes as u64 <= self.size);
        // SAFETY: the buffer's mapping, at least `size` bytes; no list reads
        // a lent buffer before it is written (it was lent for this).
        unsafe { std::ptr::copy_nonoverlapping(image.texels.as_ptr().cast::<u8>(), self.data, bytes.min(self.size as usize)) };
    }

    fn address(&self) -> u64 {
        // SAFETY: a live buffer's address.
        self.buffer.as_ref().map_or(0, |b| unsafe { b.GetGPUVirtualAddress() })
    }
}

/// What the lists that drew the overlay read: kept by the caller until
/// they have run, then dropped (the buffers go back to the pool).
pub(crate) struct Keep(#[allow(dead_code)] Vec<Arc<Lease>>);

/// Timestamps around the pass, two a present in a ring of [`RING`].
struct Timer {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    at: *const u64,
    next: u32,
    frequency: u64,
}

const RING: u32 = 16;

/// The card's ticks for the pass read back since [`card_ms`] last asked,
/// and how many passes they are of.
static CARD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The last average, as f32 bits (NaN: none yet).
static CARD_LAST: AtomicU64 = AtomicU64::new(u64::MAX);
static FREQUENCY: AtomicU64 = AtomicU64::new(0);

/// The card's milliseconds for the pass, on average over those read back
/// since the last asking (or the last average, if none were).
pub(crate) fn card_ms() -> Option<f32> {
    let ticks = CARD[0].swap(0, Ordering::Relaxed);
    let n = CARD[1].swap(0, Ordering::Relaxed);
    let frequency = FREQUENCY.load(Ordering::Relaxed);
    if n > 0 && frequency > 0 {
        let ms = ticks as f64 * 1000.0 / frequency as f64 / n as f64;
        CARD_LAST.store(u64::from((ms as f32).to_bits()), Ordering::Relaxed);
    }
    let last = CARD_LAST.load(Ordering::Relaxed);
    (last != u64::MAX).then(|| f32::from_bits(last as u32))
}

impl Timer {
    fn new(host: &crate::host::Host) -> Option<Timer> {
        let frequency = host.graphics_timestamp_frequency().filter(|&f| f > 0)?;
        let mut heap: Option<ID3D12QueryHeap> = None;
        let back = host.read_back_buffer(crate::hostmem::Pool::Diagnostics, u64::from(2 * RING) * 8)?;
        let mut at = std::ptr::null_mut();
        // SAFETY: plain object creation; a read-back buffer may stay mapped.
        unsafe {
            host.device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2 * RING, NodeMask: 0 },
                    &mut heap,
                )
                .ok()?;
            back.Map(0, None, Some(&mut at)).ok()?;
        }
        FREQUENCY.store(frequency, Ordering::Relaxed);
        Some(Timer { heap: heap?, back, at: at.cast(), next: 0, frequency })
    }

    /// Before the pass: its first timestamp; and the slot written a ring
    /// ago, read (long run by now; a pair not yet written reads as a
    /// stale or empty one, which is left out).
    fn begin(&mut self, list: &ID3D12GraphicsCommandList) -> u32 {
        let slot = self.next % RING;
        self.next = self.next.wrapping_add(1);
        if self.next > RING {
            let old = (slot + 1) % RING;
            // SAFETY: inside the mapped read back, 2 * RING timestamps.
            let (a, b) = unsafe { (self.at.add(2 * old as usize).read_volatile(), self.at.add(2 * old as usize + 1).read_volatile()) };
            // A pass of under a tenth of a second.
            if b > a && b - a < self.frequency / 10 {
                CARD[0].fetch_add(b - a, Ordering::Relaxed);
                CARD[1].fetch_add(1, Ordering::Relaxed);
            }
        }
        // SAFETY: an open direct list; a query of our heap.
        unsafe { list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * slot) };
        slot
    }

    fn end(&self, list: &ID3D12GraphicsCommandList, slot: u32) {
        // SAFETY: an open direct list; queries of our heap; our read back,
        // in the copy-destination state it stays in.
        unsafe {
            list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * slot + 1);
            list.ResolveQueryData(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * slot, 2, &self.back, u64::from(2 * slot) * 8);
        }
    }
}

/// The pass's objects: the root signature, a pipeline for each back
/// buffer format (`None`: the host refused), the panel's buffer and the
/// number of the panel in it, and the timer.
struct Pass {
    root: ID3D12RootSignature,
    made: Vec<(i32, Option<ID3D12PipelineState>)>,
    body: Option<(u64, Arc<Lease>)>,
    timer: Option<Timer>,
}

// SAFETY: D3D12 objects are free-threaded; the timer's mapping is read
// under the pass's lock only.
unsafe impl Send for Pass {}

/// The pass, once made (the inner `None`: it could not be).
static PASS: Mutex<Option<Option<Pass>>> = Mutex::new(None);

impl Pass {
    fn new(host: &crate::host::Host) -> windows::core::Result<Pass> {
        use crate::host::{root_param_constants, root_param_descriptor, root_signature_from_params};
        let root = root_signature_from_params(
            &host.device,
            &[root_param_constants(0, 4), root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0)],
        )?;
        Ok(Pass { root, made: Vec::new(), body: None, timer: Timer::new(host) })
    }

    fn pipeline(&mut self, device: &ID3D12Device, format: DXGI_FORMAT) -> Option<ID3D12PipelineState> {
        if let Some((_, pipeline)) = self.made.iter().find(|m| m.0 == format.0) {
            return pipeline.clone();
        }
        let pipeline = match self.make(device, format) {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::warn!(error = %e, format = format.0, "performance overlay: no pipeline to draw it with, it is not shown");
                None
            }
        };
        self.made.push((format.0, pipeline.clone()));
        pipeline
    }

    fn make(&self, device: &ID3D12Device, format: DXGI_FORMAT) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let vs = crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1"))?;
        let ps = crate::host::compile(SOURCE, s!("texel"), s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() };
        let mut blending = D3D12_BLEND_DESC::default();
        // Premultiplied over what is there; the buffer's alpha is left as
        // it is.
        blending.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ZERO,
            DestBlendAlpha: D3D12_BLEND_ONE,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: (D3D12_COLOR_WRITE_ENABLE_RED.0 | D3D12_COLOR_WRITE_ENABLE_GREEN.0 | D3D12_COLOR_WRITE_ENABLE_BLUE.0)
                as u8,
            ..Default::default()
        };
        let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
        targets[0] = format;
        // SAFETY: the description points at live data through the call.
        unsafe {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                BlendState: blending,
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: targets,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            device.CreateGraphicsPipelineState(&desc)
        }
    }
}

/// Whether the pass can draw into a back buffer of `format`.
fn drawable(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R16G16B16A16_FLOAT
    )
}

/// Records into `list`, a list of the layer's own, the overlay over
/// `back` (a render target of `width` x `height` and `format`): the
/// panel the overlay's thread drew last and the graph's strip of the last
/// frames. Sets the list's root signature, pipeline, target, viewport,
/// scissor and topology and puts none of them back. Returns what the
/// caller keeps until the list has run; `None` if nothing was recorded.
pub(crate) fn record(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
) -> Option<Keep> {
    let started = Instant::now();
    let kept = record_timed(host, list, back, format, width, height);
    super::PRESENT_US.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
    kept
}

fn record_timed(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
) -> Option<Keep> {
    super::note_output(width, height);
    if !drawable(format) {
        return None;
    }
    let body = super::body()?;
    let image = &body.drawn.image;
    let (corner, inset) = super::corner_and_inset(body.k);
    let (x, y) = super::place(corner, (image.width, image.height), (width, height), inset)?;
    let mut held = lock(&PASS);
    let pass = held
        .get_or_insert_with(|| match Pass::new(host) {
            Ok(pass) => Some(pass),
            Err(e) => {
                tracing::warn!(error = %e, "performance overlay: nothing to draw it with, it is not shown");
                None
            }
        })
        .as_mut()?;
    let pipeline = pass.pipeline(&host.device, format)?;
    if pass.body.as_ref().is_none_or(|b| b.0 != body.number) {
        let lease = Lease::take(host, image.texels.len() as u64 * 4)?;
        lease.write(image);
        pass.body = Some((body.number, lease));
    }
    let panel = pass.body.as_ref()?.1.clone();
    let mut keep = vec![panel.clone()];
    let mut draws: Vec<(Rect, u64)> = vec![((x, y, image.width, image.height), panel.address())];
    if let Some((gx, gy, gw, gh)) = body.drawn.graph {
        let k = body.k.max(1);
        let slot = k + (k / 2).max(1);
        let frames = super::graph_frames((gw / slot) as usize + 1);
        let strip = super::strip(&frames, super::target(), gw, gh, k);
        if let Some(lease) = Lease::take(host, strip.texels.len() as u64 * 4) {
            lease.write(&strip);
            draws.push(((x + gx, y + gy, gw, gh), lease.address()));
            keep.push(lease);
        }
    }
    let linear = u32::from(format == DXGI_FORMAT_R16G16B16A16_FLOAT);
    let target = host.rtv(0, Some(back), None);
    let slot = pass.timer.as_mut().map(|t| t.begin(list));
    // SAFETY: an open list of ours; the back buffer a render target; the
    // pass's objects live as long as the process; the buffers read live
    // until the caller drops what is returned, after the list has run.
    unsafe {
        list.SetGraphicsRootSignature(&pass.root);
        list.SetPipelineState(&pipeline);
        list.OMSetRenderTargets(1, Some(&target), false, None);
        list.RSSetViewports(&[D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: width as f32,
            Height: height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        for ((left, top, w, h), address) in draws {
            let right = (left + w).min(width);
            let bottom = (top + h).min(height);
            list.RSSetScissorRects(&[RECT { left: left as i32, top: top as i32, right: right as i32, bottom: bottom as i32 }]);
            let place = [left, top, w, linear];
            list.SetGraphicsRoot32BitConstants(0, 4, place.as_ptr().cast(), 0);
            list.SetGraphicsRootShaderResourceView(1, address);
            list.DrawInstanced(3, 1, 0, 0);
        }
    }
    if let (Some(timer), Some(slot)) = (pass.timer.as_ref(), slot) {
        timer.end(list, slot);
    }
    Some(Keep(keep))
}
