//! XMA2, the console's hardware audio codec: mono or stereo WMA Pro frames of
//! 512 samples per channel, packed into 2048-byte packets.
//!
//! A packet starts with a 32-bit header (MSB first): the number of frames
//! that begin in it (6 bits), the number of bits that finish the previous
//! frame before the first new one (15), metadata (3) and how many packets of
//! other streams follow before this stream's next packet (8). Every frame
//! starts with its length in bits (15) and ends with a "more frames" bit.
//!
//! The frame decoder follows FFmpeg's `wmaprodec.c` (LGPL-2.1-or-later, used
//! under GPL-3.0-or-later) restricted to what XMA needs: at most two
//! channels, four subframe sizes (512 down to 128), no LFE channel.

mod tables;

use std::sync::OnceLock;

use tables::*;

pub const PACKET_BYTES: usize = 2048;
const PACKET_BITS: usize = PACKET_BYTES * 8;
const HEADER_BITS: usize = 32;
/// Samples per channel in one frame.
pub const FRAME_SAMPLES: usize = 512;
/// Samples per channel in one subframe, the unit of skips and loop ends.
pub const SUBFRAME_SAMPLES: usize = 128;
const LENGTH_BITS: u32 = 15;
/// 512 >> 2: the smallest subframe.
const MIN_SUBFRAME: usize = SUBFRAME_SAMPLES;
const BLOCK_SIZES: usize = 3;
const MAX_BANDS: usize = 29;
const MAX_SUBFRAMES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "XMA: {}", self.0)
    }
}

impl std::error::Error for Error {}

// Packets.

/// A packet's header fields.
#[derive(Debug, Clone, Copy)]
pub struct Packet {
    pub frames: u32,
    pub first_frame_bit: u32,
    pub skip: u32,
}

fn raw_packet_header(data: &[u8], index: usize) -> Option<u32> {
    let start = index.checked_mul(PACKET_BYTES)?;
    let b = data.get(start..)?.get(..4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn decode_packet_header(h: u32) -> Packet {
    Packet {
        frames: h >> 26,
        first_frame_bit: (h >> 11) & 0x7fff,
        skip: h & 0xff,
    }
}

pub fn packet(data: &[u8], index: usize) -> Option<Packet> {
    raw_packet_header(data, index).map(decode_packet_header)
}

/// One frame's bits gathered out of its packets.
#[derive(Debug, Clone)]
pub struct Frame {
    /// The frame from its length field on, MSB first.
    pub data: Vec<u8>,
    pub bits: usize,
    /// Bit offset in the buffer where it starts, and where the next frame
    /// starts (`None` when the buffer has no further frame).
    pub start: usize,
    pub next: Option<usize>,
}

/// Borrowed view of one frame's bits gathered into a [`Framer`]'s reusable
/// scratch buffer.
#[derive(Debug, Clone, Copy)]
pub struct FrameRef<'a> {
    /// The frame from its length field on, MSB first.
    pub data: &'a [u8],
    pub bits: usize,
    /// Bit offset in the buffer where it starts, and where the next frame
    /// starts (`None` when the buffer has no further frame).
    pub start: usize,
    pub next: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
struct FramerState {
    /// Packet index holding `bit_offset`.
    packet: usize,
    /// Raw big-endian header word of `packet` (detects in-place buffer reuse).
    raw_header: u32,
    /// Parsed header of `packet`.
    header: Packet,
    /// Zero-based index of the frame starting at `bit_offset` within `packet`.
    frame_in_packet: u32,
    /// Expected bit offset of the next sequential frame.
    bit_offset: usize,
    /// Identity of the buffer passed on the previous call.
    buf_ptr: usize,
    buf_len: usize,
}

/// Reusable zero-allocation XMA2 packet framer.
///
/// Tracks `(packet, frame_in_packet, bit_offset)` across sequential frames so
/// multi-packet scans parse each packet header at most once (`O(N)`) and copy
/// frame payloads 64 bits at a time into a single reusable scratch buffer.
#[derive(Debug, Clone, Default)]
pub struct Framer {
    scratch: Vec<u8>,
    state: Option<FramerState>,
    #[cfg(test)]
    header_parses: usize,
    #[cfg(test)]
    frame_rescans: usize,
}

impl Framer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops the cached sequential position while retaining the scratch
    /// buffer's allocation.
    pub fn reset(&mut self) {
        self.state = None;
    }

    #[cfg(test)]
    fn header_parses(&self) -> usize {
        self.header_parses
    }

    #[cfg(test)]
    fn frame_rescans(&self) -> usize {
        self.frame_rescans
    }

    #[cfg(test)]
    fn scratch_ptr(&self) -> *const u8 {
        self.scratch.as_ptr()
    }

    #[cfg(test)]
    fn scratch_capacity(&self) -> usize {
        self.scratch.capacity()
    }

    /// Reads the frame starting at bit `start` of `data` into the framer's
    /// reusable scratch buffer.
    pub fn read_frame<'a>(&'a mut self, data: &[u8], start: usize) -> Option<FrameRef<'a>> {
        let index = start / PACKET_BITS;
        let cached = self.state.filter(|st| {
            st.bit_offset == start
                && st.packet == index
                && st.buf_ptr == data.as_ptr() as usize
                && st.buf_len == data.len()
                && raw_packet_header(data, index) == Some(st.raw_header)
        });
        let cached_skip = cached.map(|st| (st.packet, st.header.skip));

        let mut parses = 0usize;
        let mut cursor = Cursor { data, pos: start };
        let len_word = cursor.bits_fast(LENGTH_BITS, cached_skip, &mut parses)?;
        let bits = len_word as usize;
        if bits <= LENGTH_BITS as usize || bits == 0x7fff {
            self.state = None;
            #[cfg(test)]
            {
                self.header_parses += parses;
            }
            return None;
        }
        if cursor
            .copy_frame_into(bits, len_word, &mut self.scratch, cached_skip, &mut parses)
            .is_none()
        {
            self.state = None;
            #[cfg(test)]
            {
                self.header_parses += parses;
            }
            return None;
        }
        let end = cursor.pos;

        let mut rescans = 0usize;
        let (next, next_state) =
            resolve_next_frame(data, start, end, cached, &mut parses, &mut rescans);
        self.state = next_state;
        #[cfg(test)]
        {
            self.header_parses += parses;
            self.frame_rescans += rescans;
        }
        Some(FrameRef {
            data: &self.scratch,
            bits,
            start,
            next,
        })
    }
}

/// Bit positions in a buffer of packets, skipping each packet's header and
/// the packets of other streams.
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Cursor<'_> {
    fn advance_boundary(
        &mut self,
        cached_skip: Option<(usize, u32)>,
        parses: &mut usize,
    ) -> Option<()> {
        if self.pos.is_multiple_of(PACKET_BITS) {
            // Leaving a packet: jump over the other streams' packets.
            let previous = self.pos / PACKET_BITS;
            if previous > 0 {
                let prev_pkt = previous - 1;
                let skip = match cached_skip {
                    Some((p, s)) if p == prev_pkt => s as usize,
                    _ => {
                        *parses += 1;
                        packet(self.data, prev_pkt)?.skip as usize
                    }
                };
                self.pos = (previous + skip).checked_mul(PACKET_BITS)?;
            }
            self.pos = self.pos.checked_add(HEADER_BITS)?;
        }
        Some(())
    }

    fn bits_fast(
        &mut self,
        mut n: u32,
        cached_skip: Option<(usize, u32)>,
        parses: &mut usize,
    ) -> Option<u32> {
        let data_bits = self.data.len().saturating_mul(8);
        let mut out = 0u32;
        while n > 0 {
            self.advance_boundary(cached_skip, parses)?;
            let pkt_end = ((self.pos / PACKET_BITS) + 1).checked_mul(PACKET_BITS)?;
            let take = (n as usize).min(pkt_end - self.pos);
            if self.pos.checked_add(take)? > data_bits {
                return None;
            }
            let byte_idx = self.pos >> 3;
            let bit_off = (self.pos & 7) as u32;
            let raw = load_be_u64(self.data, byte_idx);
            let val = ((raw << bit_off) >> (64 - take as u32)) as u32;
            out = (out << take as u32) | val;
            self.pos += take;
            n -= take as u32;
        }
        Some(out)
    }

    /// Copies a frame whose `LENGTH_BITS`-bit length prefix `len_word` was just
    /// read by `bits_fast` into `out` (reusing its allocation), 64 bits at a time.
    fn copy_frame_into(
        &mut self,
        bits: usize,
        len_word: u32,
        out: &mut Vec<u8>,
        cached_skip: Option<(usize, u32)>,
        parses: &mut usize,
    ) -> Option<()> {
        let out_bytes = bits.div_ceil(8);
        out.clear();
        out.resize(out_bytes, 0);

        let data_bits = self.data.len().saturating_mul(8);
        let mut dst_byte = 0usize;
        let mut acc: u64 = (len_word as u64) << (64 - LENGTH_BITS);
        let mut acc_bits: u32 = LENGTH_BITS;
        let mut remaining = bits - LENGTH_BITS as usize;

        while remaining > 0 {
            self.advance_boundary(cached_skip, parses)?;
            let pkt_end = ((self.pos / PACKET_BITS) + 1).checked_mul(PACKET_BITS)?;
            let mut avail = remaining.min(pkt_end - self.pos);
            if self.pos.checked_add(avail)? > data_bits {
                return None;
            }
            while avail > 0 {
                let byte_idx = self.pos >> 3;
                let bit_off = (self.pos & 7) as u32;
                let (raw, max_k) = if byte_idx + 8 <= self.data.len() {
                    let bytes: [u8; 8] = self.data[byte_idx..byte_idx + 8].try_into().unwrap();
                    (u64::from_be_bytes(bytes), 64 - bit_off as usize)
                } else {
                    let rem = self.data.len() - byte_idx;
                    let mut buf = [0u8; 8];
                    buf[..rem].copy_from_slice(&self.data[byte_idx..]);
                    (u64::from_be_bytes(buf), rem * 8 - bit_off as usize)
                };
                let k = avail.min(max_k);
                let shifted = raw << bit_off;
                let val_hi = if k == 64 {
                    shifted
                } else {
                    shifted & (!0u64 << (64 - k))
                };
                let space = 64 - acc_bits;
                if (k as u32) < space {
                    acc |= val_hi >> acc_bits;
                    acc_bits += k as u32;
                } else {
                    let full = acc | (val_hi >> acc_bits);
                    out[dst_byte..dst_byte + 8].copy_from_slice(&full.to_be_bytes());
                    dst_byte += 8;
                    acc = if space == 64 { 0 } else { val_hi << space };
                    acc_bits = k as u32 - space;
                }
                self.pos += k;
                avail -= k;
                remaining -= k;
            }
        }
        if acc_bits > 0 {
            let rem_bytes = (acc_bits as usize).div_ceil(8);
            let bytes = acc.to_be_bytes();
            out[dst_byte..dst_byte + rem_bytes].copy_from_slice(&bytes[..rem_bytes]);
        }
        Some(())
    }
}

#[inline]
fn load_be_u64(data: &[u8], byte_idx: usize) -> u64 {
    if byte_idx + 8 <= data.len() {
        u64::from_be_bytes(data[byte_idx..byte_idx + 8].try_into().unwrap())
    } else {
        let mut buf = [0u8; 8];
        let rem = data.len().saturating_sub(byte_idx);
        buf[..rem].copy_from_slice(&data[byte_idx..byte_idx + rem]);
        u64::from_be_bytes(buf)
    }
}

/// Reads the frame starting at bit `start` (a frame start inside a packet's
/// payload) of `data`, a buffer of whole packets of one stream.
pub fn read_frame(data: &[u8], start: usize) -> Option<Frame> {
    let mut framer = Framer::new();
    let frame = framer.read_frame(data, start)?;
    let bits = frame.bits;
    let start = frame.start;
    let next = frame.next;
    Some(Frame {
        data: framer.scratch,
        bits,
        start,
        next,
    })
}

/// Computes where the frame after `start..end` begins, and returns the next
/// cached [`FramerState`] when sequential framing can continue in O(1).
fn resolve_next_frame(
    data: &[u8],
    start: usize,
    end: usize,
    cached: Option<FramerState>,
    parses: &mut usize,
    rescans: &mut usize,
) -> (Option<usize>, Option<FramerState>) {
    let index = start / PACKET_BITS;
    let (raw_header, header, number) = match cached {
        Some(st) => (st.raw_header, st.header, st.frame_in_packet),
        None => {
            *parses += 1;
            let Some(raw) = raw_packet_header(data, index) else {
                return (None, None);
            };
            let header = decode_packet_header(raw);
            let mut at = index * PACKET_BITS + HEADER_BITS + header.first_frame_bit as usize;
            let mut number = 0u32;
            while at < start {
                *rescans += 1;
                let mut cursor = Cursor { data, pos: at };
                let Some(bits) =
                    cursor.bits_fast(LENGTH_BITS, Some((index, header.skip)), parses)
                else {
                    return (None, None);
                };
                let bits = bits as usize;
                // The same rule as `read_frame`: a length that does not cover its own
                // field is not a frame. A zero length would never move `at`, so a
                // damaged packet would loop here for good.
                if bits <= LENGTH_BITS as usize {
                    return (None, None);
                }
                at += bits;
                number += 1;
            }
            (raw, header, number)
        }
    };

    let last = number + 1 >= header.frames;
    let buf_ptr = data.as_ptr() as usize;
    let buf_len = data.len();

    if end.is_multiple_of(PACKET_BITS) || (last && end / PACKET_BITS == index) {
        // The next frame begins in the next packet of this stream.
        let last_pkt = (end - 1) / PACKET_BITS;
        let skip = if last_pkt == index {
            header.skip as usize
        } else {
            *parses += 1;
            let Some(p) = packet(data, last_pkt) else {
                return (None, None);
            };
            p.skip as usize
        };
        let next_pkt = last_pkt + 1 + skip;
        *parses += 1;
        let Some(next_raw) = raw_packet_header(data, next_pkt) else {
            return (None, None);
        };
        let next_header = decode_packet_header(next_raw);
        let next_pos = next_pkt * PACKET_BITS + HEADER_BITS + next_header.first_frame_bit as usize;
        if next_pos / 8 < buf_len {
            let state = FramerState {
                packet: next_pkt,
                raw_header: next_raw,
                header: next_header,
                frame_in_packet: 0,
                bit_offset: next_pos,
                buf_ptr,
                buf_len,
            };
            (Some(next_pos), Some(state))
        } else {
            (None, None)
        }
    } else if end / 8 < buf_len {
        let end_pkt = end / PACKET_BITS;
        if end_pkt == index {
            let state = FramerState {
                packet: index,
                raw_header,
                header,
                frame_in_packet: number + 1,
                bit_offset: end,
                buf_ptr,
                buf_len,
            };
            (Some(end), Some(state))
        } else {
            // Crossed into a later packet without landing on a packet boundary.
            *parses += 1;
            let state = raw_packet_header(data, end_pkt).and_then(|next_raw| {
                let next_header = decode_packet_header(next_raw);
                let first_pos =
                    end_pkt * PACKET_BITS + HEADER_BITS + next_header.first_frame_bit as usize;
                // In valid streams `end == first_pos` (first frame of `end_pkt`);
                // if `end <= first_pos`, the reference scanner also yields `number = 0`.
                (end <= first_pos).then_some(FramerState {
                    packet: end_pkt,
                    raw_header: next_raw,
                    header: next_header,
                    frame_in_packet: 0,
                    bit_offset: end,
                    buf_ptr,
                    buf_len,
                })
            });
            (Some(end), state)
        }
    } else {
        (None, None)
    }
}

// Bitstream reading inside a frame.

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    end: usize,
}

impl Bits<'_> {
    fn peek32(&self) -> u32 {
        let mut v = 0u64;
        let byte = self.pos / 8;
        for i in 0..5 {
            v = v << 8 | *self.data.get(byte + i).unwrap_or(&0) as u64;
        }
        (v << (24 + self.pos % 8) >> 32) as u32
    }

    fn read(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let v = self.peek32() >> (32 - n);
        self.pos += n as usize;
        v
    }

    fn bit(&mut self) -> bool {
        self.read(1) != 0
    }

    fn signed(&mut self, n: u32) -> i32 {
        ((self.read(n) << (32 - n)) as i32) >> (32 - n)
    }

    fn consumed(&self) -> usize {
        self.pos
    }

    fn overread(&self) -> bool {
        self.pos > self.end
    }
}

/// A prefix code built like FFmpeg's `ff_vlc_init_from_lengths`: codes are
/// handed out in table order, each the next free one of its length.
struct Vlc {
    /// Left-aligned code, length, symbol; sorted by code.
    codes: Vec<(u32, u8, i32)>,
}

impl Vlc {
    fn new(entries: impl Iterator<Item = (i32, u8)>) -> Vlc {
        let mut code = 0u64;
        let mut codes = Vec::new();
        for (symbol, len) in entries {
            codes.push((code as u32, len, symbol));
            code += 1 << (32 - len);
        }
        Vlc { codes }
    }

    fn read(&self, bits: &mut Bits) -> i32 {
        let v = bits.peek32();
        let i = self.codes.partition_point(|c| c.0 <= v) - 1;
        let (_, len, symbol) = self.codes[i];
        bits.pos += len as usize;
        symbol
    }
}

struct Codes {
    scale: Vlc,
    scale_rl: Vlc,
    coef: [Vlc; 2],
    vec4: Vlc,
    vec2: Vlc,
    vec1: Vlc,
}

fn codes() -> &'static Codes {
    static CODES: OnceLock<Codes> = OnceLock::new();
    CODES.get_or_init(|| {
        let pairs = |t: &'static [(u16, u8)], offset: i32| {
            Vlc::new(t.iter().map(move |&(s, l)| (s as i32 + offset, l)))
        };
        Codes {
            scale: pairs(&SCALE, -60),
            scale_rl: pairs(&SCALE_RL, 0),
            coef: [
                Vlc::new(COEF0_SYMS.iter().zip(COEF0_LENS).map(|(&s, l)| (s as i32, l))),
                pairs(&COEF1, 0),
            ],
            vec4: Vlc::new(VEC4_SYMS.iter().zip(VEC4_LENS).map(|(&s, l)| (s as i32 - 1, l))),
            vec2: pairs(&VEC2, -1),
            vec1: pairs(&VEC1, 0),
        }
    })
}

/// `ff_wma_get_large_val`.
fn large_value(bits: &mut Bits) -> u32 {
    let mut n = 8;
    if bits.bit() {
        n += 8;
        if bits.bit() {
            n += 8;
            if bits.bit() {
                n += 7;
            }
        }
    }
    bits.read(n)
}

fn log2(v: usize) -> u32 {
    usize::BITS - 1 - v.max(1).leading_zeros()
}

// The inverse transform.

/// Half-length inverse MDCT as FFmpeg defines it (`av_tx` MDCT, inverse):
/// `n` coefficients to the middle `n` samples of the 2n-sample window,
/// negated and scaled by `scale`. Computed as a DCT-IV through an
/// n/2-point complex FFT.
fn imdct_half(input: &[f32], out: &mut [f32], scale: f32) {
    let n = input.len();
    let m = n / 2;
    let mut re = vec![0f64; m];
    let mut im = vec![0f64; m];
    for k in 0..m {
        let (a, b) = (input[2 * k] as f64, input[n - 1 - 2 * k] as f64);
        let (s, c) = (-std::f64::consts::PI * k as f64 / n as f64).sin_cos();
        (re[k], im[k]) = (a * c - b * s, a * s + b * c);
    }
    fft(&mut re, &mut im);
    for k in 0..m {
        let (s, c) = (-std::f64::consts::PI * (4 * k + 1) as f64 / (4 * n) as f64).sin_cos();
        let (wr, wi) = (re[k] * c - im[k] * s, re[k] * s + im[k] * c);
        // DCT-IV: c[2k] = Re, c[n-1-2k] = -Im; output j is c[n-1-j].
        out[n - 1 - 2 * k] = (wr as f32) * scale;
        out[2 * k] = -(wi as f32) * scale;
    }
}

/// In-place radix-2 forward DFT (`exp(-2πi nk/N)`).
fn fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let (ws, wc) = (-2.0 * std::f64::consts::PI / len as f64).sin_cos();
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0, 0.0);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * cr - im[b] * ci, re[b] * ci + im[b] * cr);
                (re[b], im[b]) = (re[a] - tr, im[a] - ti);
                (re[a], im[a]) = (re[a] + tr, im[a] + ti);
                (cr, ci) = (cr * wc - ci * ws, cr * ws + ci * wc);
            }
        }
        len <<= 1;
    }
}

/// `ff_sine_windows`: the rising half of a sine window of length `n`.
fn sine_window(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| ((i as f64 + 0.5) * std::f64::consts::PI / (2.0 * n as f64)).sin() as f32)
        .collect()
}

// The frame decoder.

#[derive(Clone)]
struct Channel {
    prev_block_len: usize,
    transmit_coefs: bool,
    num_subframes: usize,
    subframe_len: [usize; MAX_SUBFRAMES],
    cur_subframe: usize,
    decoded_samples: usize,
    quant_step: i32,
    reuse_sf: bool,
    scale_factor_step: i32,
    max_scale_factor: i32,
    saved_scale_factors: [[i32; MAX_BANDS]; 2],
    scale_factor_idx: usize,
    /// Which of the two saved sets is in use for this subframe.
    scale_factors: usize,
    table_idx: usize,
    num_vec_coeffs: usize,
    coeffs: [f32; FRAME_SAMPLES],
    /// The frame's output, then half a frame of overlap for the next one.
    out: [f32; FRAME_SAMPLES + FRAME_SAMPLES / 2],
}

impl Channel {
    fn new() -> Self {
        Channel {
            prev_block_len: FRAME_SAMPLES,
            transmit_coefs: false,
            num_subframes: 0,
            subframe_len: [0; MAX_SUBFRAMES],
            cur_subframe: 0,
            decoded_samples: 0,
            quant_step: 0,
            reuse_sf: false,
            scale_factor_step: 1,
            max_scale_factor: 0,
            saved_scale_factors: [[0; MAX_BANDS]; 2],
            scale_factor_idx: 0,
            scale_factors: 0,
            table_idx: 0,
            num_vec_coeffs: 0,
            coeffs: [0.0; FRAME_SAMPLES],
            out: [0.0; FRAME_SAMPLES + FRAME_SAMPLES / 2],
        }
    }
}

/// Decodes the frames of one mono or stereo stream.
#[derive(Clone)]
pub struct Decoder {
    channels: usize,
    num_sfb: [usize; BLOCK_SIZES],
    sfb_offsets: [[usize; MAX_BANDS + 1]; BLOCK_SIZES],
    sf_offsets: [[[usize; MAX_BANDS]; BLOCK_SIZES]; BLOCK_SIZES],
    ch: [Channel; 2],
    // Per subframe.
    subframe_len: usize,
    channels_for_cur_subframe: usize,
    channel_indexes: [usize; 2],
    num_bands: usize,
    table_idx: usize,
    esc_len: u32,
    transmit_num_vec_coeffs: bool,
    transform: bool,
    transform_band: [bool; MAX_BANDS],
    parsed_all_subframes: bool,
}

/// What the decoder needs from the stream format: the channel count and
/// the sample rate, which sets the scale factor band layout.
impl Decoder {
    pub fn new(channels: usize, sample_rate: u32) -> Decoder {
        let channels = channels.clamp(1, 2);
        let rate = match sample_rate {
            r if r > 44_100 => 48_000,
            r if r > 32_000 => 44_100,
            r if r > 24_000 => 32_000,
            _ => 24_000,
        };
        let mut sfb_offsets = [[0usize; MAX_BANDS + 1]; BLOCK_SIZES];
        let mut num_sfb = [0usize; BLOCK_SIZES];
        for i in 0..BLOCK_SIZES {
            let subframe_len = FRAME_SAMPLES >> i;
            let offsets = &mut sfb_offsets[i];
            let mut band = 1;
            for &freq in CRITICAL_FREQ.iter().take(MAX_BANDS - 1) {
                if offsets[band - 1] >= subframe_len {
                    break;
                }
                let offset = ((subframe_len * 2 * freq as usize) / rate + 2) & !3;
                if offset > offsets[band - 1] {
                    offsets[band] = offset;
                    band += 1;
                }
                if offset >= subframe_len {
                    break;
                }
            }
            offsets[band - 1] = subframe_len;
            num_sfb[i] = band - 1;
        }
        let mut sf_offsets = [[[0usize; MAX_BANDS]; BLOCK_SIZES]; BLOCK_SIZES];
        for i in 0..BLOCK_SIZES {
            for b in 0..num_sfb[i] {
                let offset = ((sfb_offsets[i][b] + sfb_offsets[i][b + 1] - 1) << i) >> 1;
                for x in 0..BLOCK_SIZES {
                    let mut v = 0;
                    while v + 1 < MAX_BANDS && (sfb_offsets[x][v + 1] << x) < offset {
                        v += 1;
                    }
                    sf_offsets[i][x][b] = v;
                }
            }
        }
        Decoder {
            channels,
            num_sfb,
            sfb_offsets,
            sf_offsets,
            ch: [Channel::new(), Channel::new()],
            subframe_len: FRAME_SAMPLES,
            channels_for_cur_subframe: 0,
            channel_indexes: [0, 1],
            num_bands: 0,
            table_idx: 0,
            esc_len: 0,
            transmit_num_vec_coeffs: false,
            transform: false,
            transform_band: [false; MAX_BANDS],
            parsed_all_subframes: false,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Forgets the overlap with earlier frames (a new stream or a seek).
    pub fn reset(&mut self) {
        self.ch = [Channel::new(), Channel::new()];
    }

    /// Decodes one frame (`frame.data`, `frame.bits`) and appends
    /// `FRAME_SAMPLES` interleaved samples per channel to `out`.
    pub fn decode(&mut self, data: &[u8], bits: usize, out: &mut Vec<i16>) -> Result<(), Error> {
        let mut b = Bits {
            data,
            pos: 0,
            end: bits,
        };
        let len = b.read(LENGTH_BITS) as usize;
        let result = self.frame(&mut b, len);
        if result.is_err() {
            // Whatever the frame held is lost; keep the stream's timing.
            for c in 0..self.channels {
                self.ch[c].out = [0.0; FRAME_SAMPLES + FRAME_SAMPLES / 2];
            }
        }
        for i in 0..FRAME_SAMPLES {
            for c in 0..self.channels {
                out.push(to_i16(self.ch[c].out[i]));
            }
        }
        for c in 0..self.channels {
            self.ch[c].out.copy_within(FRAME_SAMPLES.., 0);
        }
        result
    }

    /// The overlap left after the last frame, then silence: half a frame of
    /// samples per channel.
    pub fn flush(&mut self, out: &mut Vec<i16>) {
        for i in 0..FRAME_SAMPLES / 2 {
            for c in 0..self.channels {
                out.push(to_i16(self.ch[c].out[i]));
            }
        }
        self.reset();
    }

    fn frame(&mut self, b: &mut Bits, len: usize) -> Result<(), Error> {
        self.tile_header(b)?;
        // Post-processing transform.
        if self.channels > 1 && b.bit() && b.bit() {
            b.read((self.channels * self.channels * 4) as u32);
        }
        // Dynamic range compression gain, unused.
        b.read(8);
        if b.bit() {
            // Trim at start and end, which only WMA Pro files apply.
            if b.bit() {
                b.read(log2(FRAME_SAMPLES * 2));
            }
            if b.bit() {
                b.read(log2(FRAME_SAMPLES * 2));
            }
        }
        self.parsed_all_subframes = false;
        for c in 0..self.channels {
            let ch = &mut self.ch[c];
            ch.decoded_samples = 0;
            ch.cur_subframe = 0;
            ch.reuse_sf = false;
        }
        while !self.parsed_all_subframes {
            self.subframe(b)?;
        }
        // FFmpeg flags `len != consumed + 2` but keeps the samples; so do we.
        if b.overread() || b.consumed() > len {
            return Err(Error("frame overread"));
        }
        Ok(())
    }

    fn subframe_length(&self, b: &mut Bits, offset: usize) -> Result<usize, Error> {
        if offset == FRAME_SAMPLES - MIN_SUBFRAME {
            return Ok(MIN_SUBFRAME);
        }
        // Four subframe sizes: a 1-bit "not maximal", then 1 bit of shift.
        let shift = if b.bit() { 1 + b.read(1) } else { 0 };
        let len = FRAME_SAMPLES >> shift;
        if len < MIN_SUBFRAME {
            return Err(Error("subframe length"));
        }
        Ok(len)
    }

    fn tile_header(&mut self, b: &mut Bits) -> Result<(), Error> {
        let mut num_samples = [0usize; 2];
        let mut contains = [false; 2];
        let mut channels_for_cur_subframe = self.channels;
        let mut min_channel_len = 0;
        for c in 0..self.channels {
            self.ch[c].num_subframes = 0;
        }
        let fixed = b.bit();
        loop {
            for c in 0..self.channels {
                contains[c] = num_samples[c] == min_channel_len
                    && (fixed
                        || channels_for_cur_subframe == 1
                        || min_channel_len == FRAME_SAMPLES - MIN_SUBFRAME
                        || b.bit());
            }
            let subframe_len = self.subframe_length(b, min_channel_len)?;
            min_channel_len += subframe_len;
            for c in 0..self.channels {
                let ch = &mut self.ch[c];
                if contains[c] {
                    if ch.num_subframes >= MAX_SUBFRAMES {
                        return Err(Error("too many subframes"));
                    }
                    ch.subframe_len[ch.num_subframes] = subframe_len;
                    num_samples[c] += subframe_len;
                    ch.num_subframes += 1;
                    if num_samples[c] > FRAME_SAMPLES {
                        return Err(Error("channel longer than a frame"));
                    }
                } else if num_samples[c] <= min_channel_len {
                    if num_samples[c] < min_channel_len {
                        channels_for_cur_subframe = 0;
                        min_channel_len = num_samples[c];
                    }
                    channels_for_cur_subframe += 1;
                }
            }
            if min_channel_len >= FRAME_SAMPLES || b.overread() {
                break;
            }
        }
        if b.overread() {
            return Err(Error("tile header"));
        }
        Ok(())
    }

    fn channel_transform(&mut self, b: &mut Bits) -> Result<(), Error> {
        self.transform = false;
        if self.channels == 1 {
            return Ok(());
        }
        if b.bit() {
            return Err(Error("channel transform bit"));
        }
        // One group holding every channel of the subframe.
        if self.channels_for_cur_subframe == 2 {
            if b.bit() {
                if b.bit() {
                    return Err(Error("channel transform type"));
                }
            } else {
                self.transform = true;
            }
        }
        if self.transform {
            if !b.bit() {
                for i in 0..self.num_bands {
                    self.transform_band[i] = b.bit();
                }
            } else {
                self.transform_band = [true; MAX_BANDS];
            }
        }
        Ok(())
    }

    fn coefficients(&mut self, b: &mut Bits, c: usize) -> Result<(), Error> {
        let codes = codes();
        let table = b.bit() as usize;
        let (run, level): (&[u16], &[f32]) = if table == 1 {
            (&COEF1_RUN, &COEF1_LEVEL)
        } else {
            (&COEF0_RUN, &COEF0_LEVEL)
        };
        let subframe_len = self.subframe_len;
        let ch = &mut self.ch[c];
        let mut rl_mode = false;
        let mut cur = 0;
        let mut num_zeros = 0;
        while (self.transmit_num_vec_coeffs || !rl_mode) && cur + 3 < ch.num_vec_coeffs {
            let mut vals = [0u32; 4];
            let idx = codes.vec4.read(b);
            if idx < 0 {
                for i in (0..4).step_by(2) {
                    let idx = codes.vec2.read(b);
                    if idx < 0 {
                        for v in &mut vals[i..i + 2] {
                            let mut x = codes.vec1.read(b) as u32;
                            if x as usize == VEC1.len() - 1 {
                                x += large_value(b);
                            }
                            *v = x;
                        }
                    } else {
                        vals[i] = (idx >> 4) as u32;
                        vals[i + 1] = (idx & 0xf) as u32;
                    }
                }
            } else {
                vals = [
                    (idx >> 12) as u32,
                    ((idx >> 8) & 0xf) as u32,
                    ((idx >> 4) & 0xf) as u32,
                    (idx & 0xf) as u32,
                ];
            }
            for v in vals {
                if v != 0 {
                    let negative = !b.bit();
                    ch.coeffs[cur] = if negative { -(v as f32) } else { v as f32 };
                    num_zeros = 0;
                } else {
                    ch.coeffs[cur] = 0.0;
                    num_zeros += 1;
                    rl_mode |= num_zeros > subframe_len >> 8;
                }
                cur += 1;
            }
            if b.overread() {
                return Err(Error("vector coefficients"));
            }
        }
        if cur < subframe_len {
            ch.coeffs[cur..subframe_len].fill(0.0);
            // `ff_wma_run_level_decode`, version 1.
            let mask = subframe_len - 1;
            let mut offset = cur;
            while offset < subframe_len {
                let code = codes.coef[table].read(b);
                if code > 1 {
                    offset += run[code as usize] as usize;
                    let negative = !b.bit();
                    let v = level[code as usize];
                    ch.coeffs[offset & mask] = if negative { -v } else { v };
                } else if code == 1 {
                    break;
                } else {
                    let value = large_value(b) as i32;
                    if b.bit() {
                        if b.bit() {
                            if b.bit() {
                                // A broken escape ends the channel's
                                // coefficients, as in FFmpeg.
                                break;
                            }
                            offset += b.read(self.esc_len) as usize + 4;
                        } else {
                            offset += b.read(2) as usize + 1;
                        }
                    }
                    let negative = !b.bit();
                    ch.coeffs[offset & mask] = if negative { -value } else { value } as f32;
                }
                if b.overread() {
                    return Err(Error("run level coefficients"));
                }
                offset += 1;
            }
        }
        Ok(())
    }

    fn scale_factors(&mut self, b: &mut Bits) -> Result<(), Error> {
        let codes = codes();
        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            let sf_offsets = self.sf_offsets[self.table_idx][self.ch[c].table_idx];
            let ch = &mut self.ch[c];
            let target = 1 - ch.scale_factor_idx;
            ch.scale_factors = target;
            if ch.reuse_sf {
                let from = ch.saved_scale_factors[ch.scale_factor_idx];
                for (sf, &offset) in ch.saved_scale_factors[target].iter_mut().zip(&sf_offsets).take(self.num_bands) {
                    *sf = from[offset];
                }
            }
            if ch.cur_subframe == 0 || b.bit() {
                if !ch.reuse_sf {
                    ch.scale_factor_step = b.read(2) as i32 + 1;
                    let mut val = 45 / ch.scale_factor_step;
                    for band in 0..self.num_bands {
                        val += codes.scale.read(b);
                        ch.saved_scale_factors[target][band] = val;
                    }
                } else {
                    let mut band = 0;
                    while band < self.num_bands {
                        let idx = codes.scale_rl.read(b);
                        let (skip, val, negative) = match idx {
                            0 => {
                                let code = b.read(14);
                                ((code & 0x3f) >> 1, (code >> 6) as i32, code & 1 == 0)
                            }
                            1 => break,
                            _ => (
                                SCALE_RL_RUN[idx as usize] as u32,
                                SCALE_RL_LEVEL[idx as usize] as i32,
                                !b.bit(),
                            ),
                        };
                        band += skip as usize;
                        if band >= self.num_bands {
                            return Err(Error("scale factor run"));
                        }
                        ch.saved_scale_factors[target][band] += if negative { -val } else { val };
                        band += 1;
                    }
                }
                ch.scale_factor_idx = target;
                ch.table_idx = self.table_idx;
                ch.reuse_sf = true;
            }
            let sf = &ch.saved_scale_factors[ch.scale_factors][..self.num_bands];
            ch.max_scale_factor = sf.iter().copied().max().unwrap_or(0);
        }
        Ok(())
    }

    fn subframe(&mut self, b: &mut Bits) -> Result<(), Error> {
        let mut offset = FRAME_SAMPLES;
        let mut subframe_len = FRAME_SAMPLES;
        let mut total_samples = FRAME_SAMPLES * self.channels;
        for c in 0..self.channels {
            let ch = &self.ch[c];
            if offset > ch.decoded_samples {
                offset = ch.decoded_samples;
                subframe_len = ch.subframe_len[ch.cur_subframe.min(MAX_SUBFRAMES - 1)];
            }
        }
        self.channels_for_cur_subframe = 0;
        for c in 0..self.channels {
            let ch = &mut self.ch[c];
            total_samples -= ch.decoded_samples;
            if offset == ch.decoded_samples
                && ch.cur_subframe < ch.num_subframes
                && subframe_len == ch.subframe_len[ch.cur_subframe]
            {
                total_samples -= subframe_len;
                ch.decoded_samples += subframe_len;
                self.channel_indexes[self.channels_for_cur_subframe] = c;
                self.channels_for_cur_subframe += 1;
            }
        }
        if self.channels_for_cur_subframe == 0 {
            return Err(Error("no channel in subframe"));
        }
        if total_samples == 0 {
            self.parsed_all_subframes = true;
        }
        self.table_idx = log2(FRAME_SAMPLES / subframe_len) as usize;
        self.num_bands = self.num_sfb[self.table_idx];
        self.subframe_len = subframe_len;
        self.esc_len = log2(subframe_len - 1) + 1;

        // Extended header: fill bits.
        if b.bit() {
            let mut fill = b.read(2) as usize;
            if fill == 0 {
                let len = b.read(4);
                fill = b.read(len) as usize + 1;
            }
            b.pos += fill;
        }
        if b.bit() {
            return Err(Error("reserved bit"));
        }
        self.channel_transform(b)?;

        let mut transmit_coeffs = false;
        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            self.ch[c].transmit_coefs = b.bit();
            transmit_coeffs |= self.ch[c].transmit_coefs;
        }
        if transmit_coeffs {
            self.transmit_num_vec_coeffs = b.bit();
            if self.transmit_num_vec_coeffs {
                let num_bits = log2(subframe_len.div_ceil(4)) + 1;
                for i in 0..self.channels_for_cur_subframe {
                    let c = self.channel_indexes[i];
                    let n = (b.read(num_bits) << 2) as usize;
                    if n > subframe_len {
                        return Err(Error("vector coefficient count"));
                    }
                    self.ch[c].num_vec_coeffs = n;
                }
            } else {
                for i in 0..self.channels_for_cur_subframe {
                    self.ch[self.channel_indexes[i]].num_vec_coeffs = subframe_len;
                }
            }
            // Quantisation step (16-bit samples: 90 * 16 >> 4).
            let mut quant_step = 90;
            let mut step = b.signed(6);
            quant_step += step;
            if step == -32 || step == 31 {
                let negative = step == -32;
                let mut quant = 0;
                while b.pos + 5 < b.end {
                    step = b.read(5) as i32;
                    if step != 31 {
                        break;
                    }
                    quant += 31;
                }
                quant_step += if negative { -(quant + step) } else { quant + step };
            }
            if self.channels_for_cur_subframe == 1 {
                self.ch[self.channel_indexes[0]].quant_step = quant_step;
            } else {
                let modifier_len = b.read(3);
                for i in 0..self.channels_for_cur_subframe {
                    let c = self.channel_indexes[i];
                    self.ch[c].quant_step = quant_step;
                    if b.bit() {
                        self.ch[c].quant_step += if modifier_len > 0 {
                            b.read(modifier_len) as i32 + 1
                        } else {
                            1
                        };
                    }
                }
            }
            self.scale_factors(b)?;
        }

        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            if self.ch[c].transmit_coefs && b.pos < b.end {
                self.coefficients(b, c)?;
            } else {
                self.ch[c].coeffs[..subframe_len].fill(0.0);
            }
        }

        // Where this subframe's samples go in the channel output.
        let at = offset + FRAME_SAMPLES / 2;
        if transmit_coeffs {
            self.inverse_channel_transform();
            // Output in [-1, 1] for 16-bit streams.
            let scale = 2.0 / subframe_len as f32 / 32768.0;
            let sfb = self.sfb_offsets[self.table_idx];
            let mut tmp = [0f32; FRAME_SAMPLES];
            for i in 0..self.channels_for_cur_subframe {
                let ch = &mut self.ch[self.channel_indexes[i]];
                let sf = ch.saved_scale_factors[ch.scale_factors];
                for band in 0..self.num_bands {
                    let end = sfb[band + 1].min(subframe_len);
                    let exp = ch.quant_step - (ch.max_scale_factor - sf[band]) * ch.scale_factor_step;
                    let quant = 10f32.powf(exp as f32 / 20.0);
                    for (t, &c) in tmp[sfb[band]..end].iter_mut().zip(&ch.coeffs[sfb[band]..end]) {
                        *t = c * quant;
                    }
                }
                imdct_half(&tmp[..subframe_len], &mut ch.out[at..at + subframe_len], scale);
            }
        } else {
            for i in 0..self.channels_for_cur_subframe {
                self.ch[self.channel_indexes[i]].out[at..at + subframe_len].fill(0.0);
            }
        }

        // Window and overlap-add with the previous block.
        for i in 0..self.channels_for_cur_subframe {
            let ch = &mut self.ch[self.channel_indexes[i]];
            let mut winlen = ch.prev_block_len;
            let mut start = at - winlen / 2;
            if subframe_len < winlen {
                start += (winlen - subframe_len) / 2;
                winlen = subframe_len;
            }
            window_overlap(&mut ch.out[start..start + winlen], &windows()[log2(winlen) as usize - 7]);
            ch.prev_block_len = subframe_len;
        }

        for i in 0..self.channels_for_cur_subframe {
            let ch = &mut self.ch[self.channel_indexes[i]];
            if ch.cur_subframe >= ch.num_subframes {
                return Err(Error("subframe overrun"));
            }
            ch.cur_subframe += 1;
        }
        if b.overread() {
            return Err(Error("subframe overread"));
        }
        Ok(())
    }

    fn inverse_channel_transform(&mut self) {
        if !self.transform || self.channels_for_cur_subframe != 2 {
            return;
        }
        let sfb = self.sfb_offsets[self.table_idx];
        let [a, b] = &mut self.ch;
        for band in 0..self.num_bands {
            let range = sfb[band]..sfb[band + 1].min(self.subframe_len);
            if self.transform_band[band] {
                for y in range {
                    let (l, r) = (a.coeffs[y], b.coeffs[y]);
                    (a.coeffs[y], b.coeffs[y]) = (l - r, l + r);
                }
            } else {
                for y in range {
                    a.coeffs[y] *= 181.0 / 128.0;
                    b.coeffs[y] *= 181.0 / 128.0;
                }
            }
        }
    }
}

/// Sine windows for blocks of 128, 256 and 512 samples.
fn windows() -> &'static [Vec<f32>; 3] {
    static WINDOWS: OnceLock<[Vec<f32>; 3]> = OnceLock::new();
    WINDOWS.get_or_init(|| [sine_window(128), sine_window(256), sine_window(512)])
}

/// FFmpeg's `vector_fmul_window` in place: the first half of `block` holds
/// the previous block's tail, the second half the current block's head.
fn window_overlap(block: &mut [f32], window: &[f32]) {
    let len = block.len() / 2;
    for k in 0..len {
        let (i, j) = (k, 2 * len - 1 - k);
        let (s0, s1) = (block[i], block[2 * len - 1 - k]);
        let (wi, wj) = (window[i], window[j]);
        block[i] = s0 * wj - s1 * wi;
        block[j] = s0 * wi + s1 * wj;
    }
}

fn to_i16(v: f32) -> i16 {
    (v * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

/// Synthetic XMA2 data for tests: whole packets of one mono 48 kHz
/// stream, one frame starting in each packet. Every frame is a valid WMA
/// Pro frame with four low coefficients, so it decodes to sound (not
/// silence) and leaves an overlap tail for the frame after it. Written
/// with the decoder's own code tables; no title's data.
#[cfg(any(test, feature = "test-support"))]
pub mod synth {
    use super::{Decoder, LENGTH_BITS, PACKET_BYTES, Vlc, codes};

    struct Writer {
        bytes: Vec<u8>,
        bits: usize,
    }

    impl Writer {
        fn new() -> Writer {
            Writer { bytes: Vec::new(), bits: 0 }
        }

        /// `n` bits of `value`, MSB first.
        fn put(&mut self, value: u32, n: u32) {
            for i in (0..n).rev() {
                if self.bits.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                if (value >> i) & 1 != 0 {
                    let last = self.bytes.len() - 1;
                    self.bytes[last] |= 0x80 >> (self.bits % 8);
                }
                self.bits += 1;
            }
        }

        /// The shortest code of `symbol` in `vlc`.
        fn code(&mut self, vlc: &Vlc, symbol: i32) {
            let &(code, len, _) = vlc
                .codes
                .iter()
                .filter(|c| c.2 == symbol)
                .min_by_key(|c| c.1)
                .expect("the symbol is in the table");
            self.put(code >> (32 - u32::from(len)), u32::from(len));
        }
    }

    /// One frame's bits, its length field first, and how many bits it
    /// has. `seed` picks the coefficients and their signs.
    pub fn frame(seed: u32) -> (Vec<u8>, usize) {
        let codes = codes();
        let bands = Decoder::new(1, 48_000).num_sfb[0];
        // Vector codes whose four values are not all zero, shortest first.
        let mut tones: Vec<i32> = codes.vec4.codes.iter().filter(|c| c.2 > 0).map(|c| c.2).collect();
        tones.sort_unstable();
        tones.dedup();
        let symbol = tones[seed as usize % tones.len()];
        let mut body = Writer::new();
        body.put(1, 1); // tile header: fixed subframe sizes
        body.put(0, 1); // one subframe of 512 samples
        body.put(0, 8); // dynamic range gain
        body.put(0, 1); // no trim
        body.put(0, 1); // no fill bits
        body.put(0, 1); // the reserved bit
        body.put(1, 1); // coefficients transmitted
        body.put(1, 1); // the count of vector-coded coefficients follows
        body.put(1, 8); // 4 of them
        body.put(12, 6); // quantisation step +12
        body.put(0, 2); // scale factor step 1
        for _ in 0..bands {
            body.code(&codes.scale, 0); // every band's scale factor unchanged
        }
        body.put(0, 1); // run-level table 0
        body.code(&codes.vec4, symbol);
        for (i, shift) in [12, 8, 4, 0].into_iter().enumerate() {
            if (symbol >> shift) & 0xf != 0 {
                body.put((seed >> i) & 1, 1); // its sign
            }
        }
        body.code(&codes.coef[0], 1); // end of the coefficients
        body.put(0, 1); // no more frames in this packet
        let bits = LENGTH_BITS as usize + body.bits;
        let mut frame = Writer::new();
        frame.put(bits as u32, LENGTH_BITS);
        for i in 0..body.bits {
            frame.put(u32::from(body.bytes[i / 8] >> (7 - i % 8)) & 1, 1);
        }
        (frame.bytes, bits)
    }

    /// `frames` packets, each holding one frame ([`frame`] with `seed + i`),
    /// as a title's input buffer would hold them.
    pub fn packets(frames: usize, seed: u32) -> Vec<u8> {
        let mut data = vec![0u8; frames * PACKET_BYTES];
        for i in 0..frames {
            let (bytes, _) = frame(seed.wrapping_add(i as u32));
            let packet = &mut data[i * PACKET_BYTES..(i + 1) * PACKET_BYTES];
            // One frame begins here, right after the header.
            packet[..4].copy_from_slice(&(1u32 << 26).to_be_bytes());
            packet[4..4 + bytes.len()].copy_from_slice(&bytes);
        }
        data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Original bit-by-bit stateless reference implementation for differential testing.
    struct RefCursor<'a> {
        data: &'a [u8],
        pos: usize,
    }

    impl RefCursor<'_> {
        fn bit(&mut self) -> Option<u32> {
            if self.pos.is_multiple_of(PACKET_BITS) {
                let previous = self.pos / PACKET_BITS;
                if previous > 0 {
                    let skip = packet(self.data, previous - 1)?.skip as usize;
                    self.pos = (previous + skip) * PACKET_BITS;
                }
                self.pos += HEADER_BITS;
            }
            let byte = *self.data.get(self.pos / 8)?;
            let bit = (byte >> (7 - self.pos % 8)) & 1;
            self.pos += 1;
            Some(bit as u32)
        }

        fn bits(&mut self, n: u32) -> Option<u32> {
            (0..n).try_fold(0, |v, _| Some(v << 1 | self.bit()?))
        }
    }

    fn ref_read_frame(data: &[u8], start: usize) -> Option<Frame> {
        let mut cursor = RefCursor { data, pos: start };
        let bits = cursor.bits(LENGTH_BITS)? as usize;
        if bits <= LENGTH_BITS as usize || bits == 0x7fff {
            return None;
        }
        let mut out = vec![0u8; bits.div_ceil(8)];
        let mut cursor = RefCursor { data, pos: start };
        for i in 0..bits {
            out[i / 8] |= (cursor.bit()? as u8) << (7 - i % 8);
        }
        let end = cursor.pos;
        let next = ref_next_frame(data, start, end);
        Some(Frame {
            data: out,
            bits,
            start,
            next,
        })
    }

    fn ref_next_frame(data: &[u8], start: usize, end: usize) -> Option<usize> {
        let index = start / PACKET_BITS;
        let header = packet(data, index)?;
        let mut at = index * PACKET_BITS + HEADER_BITS + header.first_frame_bit as usize;
        let mut number = 0;
        while at < start {
            let mut cursor = RefCursor { data, pos: at };
            let bits = cursor.bits(LENGTH_BITS)? as usize;
            if bits <= LENGTH_BITS as usize {
                return None;
            }
            at += bits;
            number += 1;
        }
        let last = number + 1 >= header.frames;
        let mut end = end;
        if end.is_multiple_of(PACKET_BITS) || (last && end / PACKET_BITS == index) {
            let next =
                (end - 1) / PACKET_BITS + 1 + packet(data, (end - 1) / PACKET_BITS)?.skip as usize;
            let header = packet(data, next)?;
            end = next * PACKET_BITS + HEADER_BITS + header.first_frame_bit as usize;
        }
        (end / 8 < data.len()).then_some(end)
    }

    /// Deterministic PRNG (xorshift64*) for synthetic XMA2 packet streams.
    struct Rng(u64);
    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
    }

    fn write_bits_msb(buf: &mut [u8], bit_pos: usize, value: u64, count: usize) {
        for i in 0..count {
            let bit = ((value >> (count - 1 - i)) & 1) as u8;
            let pos = bit_pos + i;
            if bit != 0 {
                buf[pos / 8] |= 1 << (7 - (pos % 8));
            } else {
                buf[pos / 8] &= !(1 << (7 - (pos % 8)));
            }
        }
    }

    fn write_packet_header(buf: &mut [u8], pkt: usize, frames: u32, first_frame_bit: u32, skip: u32) {
        let h = ((frames & 0x3f) << 26) | ((first_frame_bit & 0x7fff) << 11) | (skip & 0xff);
        let off = pkt * PACKET_BYTES;
        buf[off..off + 4].copy_from_slice(&h.to_be_bytes());
    }

    /// Builds a valid multi-packet XMA2 stream with arbitrary frame lengths,
    /// cross-packet frames, packet-boundary-aligned frames, trailing padding,
    /// and interleaved skipped packets of other streams.
    fn build_synthetic_stream(
        frame_lens: &[usize],
        skips: &[u32],
        pad_after_indices: &[usize],
        seed: u64,
    ) -> Vec<u8> {
        let mut rng = Rng(seed);
        let payload_bits = PACKET_BITS - HEADER_BITS;

        // First lay out packets for our stream and track header metadata.
        struct PktMeta {
            frames: u32,
            first_frame_bit: Option<u32>,
            skip: u32,
            data: Vec<u8>,
        }

        let mut pkts: Vec<PktMeta> = vec![PktMeta {
            frames: 0,
            first_frame_bit: None,
            skip: skips.first().copied().unwrap_or(0),
            data: vec![0u8; PACKET_BYTES],
        }];
        let mut cur_pkt = 0usize;
        let mut bit_in_payload = 0usize;

        for (fi, &flen) in frame_lens.iter().enumerate() {
            assert!(flen > LENGTH_BITS as usize && flen < 0x7fff);
            // Start a new packet if at the end of the current payload.
            if bit_in_payload == payload_bits {
                cur_pkt += 1;
                pkts.push(PktMeta {
                    frames: 0,
                    first_frame_bit: None,
                    skip: skips.get(cur_pkt).copied().unwrap_or(0),
                    data: vec![0u8; PACKET_BYTES],
                });
                bit_in_payload = 0;
            }
            if pkts[cur_pkt].first_frame_bit.is_none() {
                pkts[cur_pkt].first_frame_bit = Some(bit_in_payload as u32);
            }
            pkts[cur_pkt].frames += 1;

            // Emit the 15-bit length field followed by random payload bits.
            let mut left = flen;
            let mut is_len = true;
            while left > 0 {
                if bit_in_payload == payload_bits {
                    cur_pkt += 1;
                    pkts.push(PktMeta {
                        frames: 0,
                        first_frame_bit: None,
                        skip: skips.get(cur_pkt).copied().unwrap_or(0),
                        data: vec![0u8; PACKET_BYTES],
                    });
                    bit_in_payload = 0;
                }
                let room = payload_bits - bit_in_payload;
                if is_len {
                    let take = (LENGTH_BITS as usize).min(room);
                    let shift = LENGTH_BITS as usize - take;
                    let val = (flen as u64) >> shift;
                    write_bits_msb(&mut pkts[cur_pkt].data, HEADER_BITS + bit_in_payload, val, take);
                    bit_in_payload += take;
                    left -= take;
                    if take < LENGTH_BITS as usize {
                        // Finish the rest of the 15-bit length in the next packet.
                        let rem_len = LENGTH_BITS as usize - take;
                        cur_pkt += 1;
                        pkts.push(PktMeta {
                            frames: 0,
                            first_frame_bit: None,
                            skip: skips.get(cur_pkt).copied().unwrap_or(0),
                            data: vec![0u8; PACKET_BYTES],
                        });
                        bit_in_payload = 0;
                        let mask = (1u64 << rem_len) - 1;
                        write_bits_msb(
                            &mut pkts[cur_pkt].data,
                            HEADER_BITS,
                            (flen as u64) & mask,
                            rem_len,
                        );
                        bit_in_payload += rem_len;
                        left -= rem_len;
                    }
                    is_len = false;
                } else {
                    let take = left.min(room).min(64);
                    let word = rng.next_u64();
                    write_bits_msb(&mut pkts[cur_pkt].data, HEADER_BITS + bit_in_payload, word, take);
                    bit_in_payload += take;
                    left -= take;
                }
            }

            // Optionally leave padding at the end of this packet and force the next frame to a new packet.
            if pad_after_indices.contains(&fi) && bit_in_payload < payload_bits {
                bit_in_payload = payload_bits;
            }
        }

        // Flatten into a single buffer with `skip` dummy packets between stream packets.
        let mut out = Vec::new();
        for (i, p) in pkts.iter().enumerate() {
            let skip = if i + 1 < pkts.len() { p.skip } else { 0 };
            let mut pkt_bytes = p.data.clone();
            let ffb = p.first_frame_bit.unwrap_or(0);
            write_packet_header(&mut pkt_bytes, 0, p.frames, ffb, skip);
            out.extend_from_slice(&pkt_bytes);
            for _ in 0..skip {
                // Other stream's garbage packet.
                out.extend_from_slice(&[0xA5; PACKET_BYTES]);
            }
        }
        out
    }

    #[test]
    fn differential_old_vs_new_across_edge_cases() {
        // Covers:
        // - tiny frames (16..23 bits), unaligned bit offsets (0..7)
        // - frames straddling 1 packet boundary and 2 packet boundaries (> 20000 bits)
        // - frames whose 15-bit length field itself straddles a packet boundary
        // - frames ending exactly on a packet boundary
        // - packets with trailing padding (`last == true` before packet end)
        // - non-zero `skip` (interleaved other-stream packets)
        let payload_bits = PACKET_BITS - HEADER_BITS;
        let frame_lens = vec![
            16,
            17,
            19,
            63,
            64,
            65,
            127,
            128,
            129,
            513,
            1024,
            // Force a frame to end exactly at `payload_bits` of packet 0 (sum so far = 1956):
            payload_bits - 1956,
            // Next packet starts cleanly at bit 0:
            // Fill up to 7 bits before the end of packet 1 so the NEXT frame's 15-bit length straddles!
            payload_bits - 7,
            // Length field straddles packet 1 -> packet 2, plus payload:
            777,
            // Huge frame spanning 2 packet boundaries:
            20_000,
            // Several unaligned frames + trailing padded packet:
            311,
            419,
            523,
            // Final frames after padding:
            1000,
            37,
        ];
        let skips = vec![0, 2, 1, 0, 3, 0, 1];
        let pad_after = vec![16]; // pad after frame 16 before frame 17
        let data = build_synthetic_stream(&frame_lens, &skips, &pad_after, 0xCAFE_BABE_1234_5678);

        let first = HEADER_BITS + packet(&data, 0).unwrap().first_frame_bit as usize;
        let mut at = Some(first);
        let mut framer = Framer::new();
        let mut count = 0usize;

        while let Some(pos) = at {
            let old = ref_read_frame(&data, pos).expect("reference failed");
            let new_stateless = read_frame(&data, pos).expect("stateless read_frame failed");
            let new_stateful = framer.read_frame(&data, pos).expect("Framer::read_frame failed");

            assert_eq!(new_stateless.bits, old.bits, "frame {count} bits mismatch");
            assert_eq!(new_stateless.start, old.start, "frame {count} start mismatch");
            assert_eq!(new_stateless.next, old.next, "frame {count} next mismatch");
            assert_eq!(new_stateless.data, old.data, "frame {count} stateless data mismatch");

            assert_eq!(new_stateful.bits, old.bits, "frame {count} stateful bits mismatch");
            assert_eq!(new_stateful.start, old.start, "frame {count} stateful start mismatch");
            assert_eq!(new_stateful.next, old.next, "frame {count} stateful next mismatch");
            assert_eq!(new_stateful.data, old.data.as_slice(), "frame {count} stateful data mismatch");

            assert_eq!(old.bits, frame_lens[count]);
            at = old.next;
            count += 1;
        }
        assert_eq!(count, frame_lens.len());
    }

    #[test]
    fn differential_corrupt_and_truncated_inputs() {
        let mut data = build_synthetic_stream(&[200, 300, 400], &[0], &[], 42);
        // Truncate mid-frame and compare old vs new at every frame start.
        data.truncate(100);
        let mut framer = Framer::new();
        for start in [0, 32, 33, 232, 700, 799, 800, 16384] {
            let old = ref_read_frame(&data, start);
            let new = framer.read_frame(&data, start);
            assert_eq!(new.is_some(), old.is_some(), "presence mismatch at start={start}");
            if let (Some(o), Some(n)) = (old, new) {
                assert_eq!(n.bits, o.bits);
                assert_eq!(n.start, o.start);
                assert_eq!(n.next, o.next);
                assert_eq!(n.data, o.data.as_slice());
            }
        }

        // 0x7fff sentinel length must return None in both.
        let mut sentinel = vec![0u8; PACKET_BYTES];
        write_packet_header(&mut sentinel, 0, 1, 0, 0);
        write_bits_msb(&mut sentinel, HEADER_BITS, 0x7fff, LENGTH_BITS as usize);
        assert!(ref_read_frame(&sentinel, HEADER_BITS).is_none());
        assert!(framer.read_frame(&sentinel, HEADER_BITS).is_none());

        // Length <= 15 must return None in both.
        write_bits_msb(&mut sentinel, HEADER_BITS, 15, LENGTH_BITS as usize);
        assert!(ref_read_frame(&sentinel, HEADER_BITS).is_none());
        assert!(framer.read_frame(&sentinel, HEADER_BITS).is_none());
    }

    #[test]
    fn linear_header_parses_and_zero_per_frame_allocs_across_512_packets() {
        // 512 packets, ~10 frames per packet (~5,120 frames total).
        let target_packets = 530usize;
        let frames_per_packet = 10usize;
        let mut rng = Rng(0x1337_BEEF_9999_0001);
        let mut frame_lens = Vec::with_capacity(target_packets * frames_per_packet);
        for _ in 0..target_packets * frames_per_packet {
            // ~1500..1700 bits each (~10 frames per 16,352-bit packet payload).
            let len = 1500 + (rng.next_u64() as usize % 200);
            frame_lens.push(len);
        }
        let data = build_synthetic_stream(&frame_lens, &[], &[], 0xABCD_EF01_2345_6789);
        let actual_packets = data.len() / PACKET_BYTES;
        assert!(actual_packets >= 512, "expected >= 512 packets, got {actual_packets}");

        let first = HEADER_BITS + packet(&data, 0).unwrap().first_frame_bit as usize;
        let mut framer = Framer::new();

        // Warm up scratch to max frame size once, then verify zero reallocations across all remaining frames.
        let mut at = Some(first);
        let mut count = 0usize;
        let mut stable_ptr: Option<*const u8> = None;
        let mut stable_cap = 0usize;

        while let Some(pos) = at {
            let f = framer.read_frame(&data, pos).expect("valid frame");
            let (bits, next) = (f.bits, f.next);
            assert_eq!(bits, frame_lens[count]);
            if count == 0 {
                // Pre-size check: after the first high-water frame, the scratch
                // buffer must never reallocate again.
                stable_cap = framer.scratch_capacity();
                stable_ptr = Some(framer.scratch_ptr());
            } else if framer.scratch_capacity() > stable_cap {
                stable_cap = framer.scratch_capacity();
                stable_ptr = Some(framer.scratch_ptr());
            } else {
                assert_eq!(
                    Some(framer.scratch_ptr()),
                    stable_ptr,
                    "scratch buffer reallocated on frame {count}"
                );
            }
            at = next;
            count += 1;
        }
        assert_eq!(count, frame_lens.len());
        // O(N) guarantee: at most 1 packet header parse per packet (with <= 1 slack),
        // and ZERO backward frame rescans!
        assert!(
            framer.header_parses() <= actual_packets + 1,
            "expected O(N) header parses (<= {}), got {}",
            actual_packets + 1,
            framer.header_parses()
        );
        assert_eq!(
            framer.frame_rescans(),
            0,
            "expected zero backward frame rescans during sequential framing"
        );

        // Second pass over all 512 packets after reset(): scratch pointer & capacity
        // must remain 100% invariant (strictly zero heap allocations per frame).
        let warmed_ptr = framer.scratch_ptr();
        let warmed_cap = framer.scratch_capacity();
        framer.reset();
        let mut at = Some(first);
        let mut pass2 = 0usize;
        while let Some(pos) = at {
            let f = framer.read_frame(&data, pos).expect("valid frame pass 2");
            let next = f.next;
            assert_eq!(framer.scratch_ptr(), warmed_ptr);
            assert_eq!(framer.scratch_capacity(), warmed_cap);
            at = next;
            pass2 += 1;
        }
        assert_eq!(pass2, frame_lens.len());
    }

    /// Decodes every frame of `data` (one stream of whole packets) with
    /// `decoder`, from the first packet's first frame.
    fn decode_all(decoder: &mut Decoder, data: &[u8]) -> Vec<i16> {
        let mut framer = Framer::new();
        let mut out = Vec::new();
        let mut at = Some(HEADER_BITS + packet(data, 0).unwrap().first_frame_bit as usize);
        while let Some(pos) = at {
            let frame = framer.read_frame(data, pos).expect("a synthetic frame");
            at = frame.next;
            decoder.decode(frame.data, frame.bits, &mut out).expect("a synthetic frame decodes");
        }
        out
    }

    /// The synthetic frames are real frames: they decode without error to
    /// sound, a frame's worth each.
    #[test]
    fn synthetic_frames_decode_to_sound() {
        let data = synth::packets(6, 3);
        let out = decode_all(&mut Decoder::new(1, 48_000), &data);
        assert_eq!(out.len(), 6 * FRAME_SAMPLES);
        assert!(out.iter().any(|&s| s.unsigned_abs() > 16), "the frames decode to silence");
    }

    /// What a seam between two input blocks costs when the second block is
    /// decoded from a cold state: its first frame, which a full-length
    /// window overlaps with the first block's last frame, differs from the
    /// continuous decode; a decoder carried over from the first block gives
    /// the continuous samples.
    #[test]
    fn a_cold_decoder_at_a_block_join_loses_the_overlap() {
        let (first, second) = (synth::packets(3, 5), synth::packets(3, 8));
        let joined = [first.as_slice(), second.as_slice()].concat();
        let continuous = decode_all(&mut Decoder::new(1, 48_000), &joined);
        let mut carried = Decoder::new(1, 48_000);
        decode_all(&mut carried, &first);
        let warm = decode_all(&mut carried, &second);
        let cold = decode_all(&mut Decoder::new(1, 48_000), &second);
        let seam = &continuous[3 * FRAME_SAMPLES..];
        assert_eq!(warm, seam, "a carried decoder continues the stream exactly");
        let first = FRAME_SAMPLES;
        assert_ne!(cold[..first], seam[..first], "a cold decoder's first frame is not the stream's");
        assert_eq!(cold[first..], seam[first..], "after its first frame a cold decoder agrees");
    }
}
