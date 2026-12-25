//! NBDigital: OFDM, 256-FFT, CP 16, 200 carriers;
//! frame = beacon + training + metadata header + 16 data symbols.
pub mod ui;
pub use rustfft::num_complex::Complex32 as C;
use rustfft::{Fft, FftPlanner};
use std::f32::consts::PI;
use std::sync::{Arc, OnceLock};
const N: usize = 256;
const CP: usize = 16;
const SYM: usize = N + CP;
const DATA: usize = 16;
/// Low-frequency frame beacon: a tone at FFT bin 4 (sample_rate / 64 Hz) with a
/// fixed length of 256 samples. Every frame starts with it, so RX can detect
/// carrier lock, estimate CFO precisely and locate the training/data symbols.
pub const BEACON_BIN: i32 = 4;
pub const BEACON_LEN: usize = 256;
const BEACON_AMP: f32 = 0.28;
/// Minimum normalized beacon correlation score for lock.
pub const BEACON_LOCK: f32 = 0.30;
/// One OFDM symbol carries the beacon header (modulation, services, station counts).
pub const META_LEN: usize = SYM;
pub const FRAME: usize = BEACON_LEN + SYM * (DATA + 2);
pub const LABEL: u8 = 0;
pub const AUDIO: u8 = 1;
pub const VIDEO: u8 = 2;
/// Audio stream id carrying the soundtrack of the video service.
pub const TV_AUDIO: u8 = 14;
pub const TV_AUDIO_RATE: u32 = 24_000;

/// NBD channel plan: 100 channels in the 150 MHz band, 250 kHz spacing.
pub const CHANNEL_BASE: u32 = 150_000_000;
pub const CHANNEL_STEP: u32 = 250_000;
pub const CHANNELS: usize = 100;
pub fn channel(i: usize) -> u32 { CHANNEL_BASE + i as u32 * CHANNEL_STEP }
pub fn channel_name(i: usize) -> String { format!("NBD{}", i + 1) }

/// What the receiver plays / the transmitter sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode { Radio, Tv, Both }
impl Mode {
    pub fn label(self) -> &'static str {
        match self { Mode::Radio => "Radio", Mode::Tv => "TV", Mode::Both => "Radio + TV" }
    }
    pub fn code(self) -> u8 {
        match self { Mode::Radio => 0, Mode::Tv => 1, Mode::Both => 2 }
    }
    pub fn from_code(c: u8) -> Option<Mode> {
        match c { 0 => Some(Mode::Radio), 1 => Some(Mode::Tv), 2 => Some(Mode::Both), _ => None }
    }
    /// Radio audio services (enabled in Radio and Both modes).
    pub fn audio(self) -> bool { matches!(self, Mode::Radio | Mode::Both) }
    pub fn video(self) -> bool { matches!(self, Mode::Tv | Mode::Both) }
    /// Whether an audio stream id is part of this mode (TV carries its own soundtrack).
    pub fn accepts_audio(self, id: u8) -> bool {
        match self {
            Mode::Radio => id != TV_AUDIO,
            Mode::Tv => id == TV_AUDIO,
            Mode::Both => true,
        }
    }
}

/// Raw coded bytes available in one frame's data symbols (before FEC).
pub fn raw_capacity(bits: usize) -> usize { 180 * DATA * bits / 8 }
/// Reed-Solomon block parameters `(message_bytes, parity_bytes)` for 16/64QAM.
/// 256QAM uses a soft-decision convolutional code (see `conv_*` below); QPSK is
/// uncoded. Reed-Solomon blocks are always 240 bytes.
fn fec_params(bits: usize) -> Option<(usize, usize)> {
    match bits {
        4 => Some((208, 32)),
        6 => Some((192, 48)),
        _ => None,
    }
}
/// 256QAM inner-code puncture pattern (rate 2/3): two input bits produce
/// three kept channel bits out of four coded positions.
const CONV_PUNCT: [u8; 4] = [1, 1, 1, 0];
/// Message bytes carried by the convolutional code. The 6 tail bits and byte
/// alignment must also make the coded-position count a multiple of the
/// puncture pattern length.
fn conv_message_bytes() -> usize {
    let raw_bits = raw_capacity(8) * 8;
    let kept = CONV_PUNCT.iter().filter(|&&b| b != 0).count();
    let mut m = raw_bits.saturating_mul(CONV_PUNCT.len() / 2) / kept;
    m = m.saturating_sub(6) / 8;
    loop {
        let positions = 2 * (8 * m + 6);
        let kept_bits = positions / CONV_PUNCT.len() * kept;
        if positions % CONV_PUNCT.len() == 0 && kept_bits <= raw_bits { return m; }
        if m == 0 { return 0; }
        m -= 1;
    }
}
/// Maximum packet-block bytes per frame after FEC, including the 6-byte
/// length/CRC header (payload packets must fit in `capacity(bits) - 6`).
pub fn capacity(bits: usize) -> usize {
    if bits == 8 { return conv_message_bytes(); }
    let raw = raw_capacity(bits);
    match fec_params(bits) {
        Some((k, parity)) => (raw / (k + parity)) * k,
        None => raw,
    }
}
/// Human-readable constellation name for a modulation bit count.
pub fn constellation(bits: usize) -> &'static str {
    match bits { 2 => "QPSK", 4 => "16QAM", 6 => "64QAM", 8 => "256QAM", _ => "—" }
}

/// Information advertised by every frame's beacon header so RX knows what the
/// station hosts before (or even without) decoding the data payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeaconMeta {
    /// Modulation bits per carrier symbol: 2=QPSK, 4=16QAM, 6=64QAM, 8=256QAM.
    pub bits: usize,
    /// Services carried: Radio, TV or Radio + TV.
    pub mode: Mode,
    /// Number of hosted audio stations (0..=15 in the header; TX has 8 slots).
    pub audio: u8,
    /// Number of hosted video stations (0..=15; current TX supports one).
    pub video: u8,
}
impl BeaconMeta {
    pub fn new(bits: usize, mode: Mode, audio: u8, video: u8) -> Self {
        BeaconMeta { bits, mode, audio: audio.min(15), video: video.min(15) }
    }
    pub fn modulation(self) -> &'static str { constellation(self.bits) }
}

fn fft_fwd() -> &'static Arc<dyn Fft<f32>> {
    static P: OnceLock<Arc<dyn Fft<f32>>> = OnceLock::new();
    P.get_or_init(|| FftPlanner::<f32>::new().plan_fft_forward(N))
}
fn fft_inv() -> &'static Arc<dyn Fft<f32>> {
    static P: OnceLock<Arc<dyn Fft<f32>>> = OnceLock::new();
    P.get_or_init(|| FftPlanner::<f32>::new().plan_fft_inverse(N))
}
fn fft_fwd_2048() -> &'static Arc<dyn Fft<f32>> {
    static P: OnceLock<Arc<dyn Fft<f32>>> = OnceLock::new();
    P.get_or_init(|| FftPlanner::<f32>::new().plan_fft_forward(2048))
}
fn training_symbol() -> &'static [C] {
    static T: OnceLock<Vec<C>> = OnceLock::new();
    T.get_or_init(|| symbol(known(true)))
}
fn training_freq() -> &'static [C] {
    static T: OnceLock<Vec<C>> = OnceLock::new();
    T.get_or_init(|| known(true))
}

/// FFT-shifted power spectrum in dB (lowest frequency first), using the last `size` samples.
pub fn spectrum_db(samples: &[C], size: usize) -> Vec<f32> {
    let n = size.next_power_of_two().max(16);
    let m = samples.len().min(n);
    if m == 0 { return vec![-120.0; n]; }
    let mut buf = vec![C::new(0.0, 0.0); n];
    let start = samples.len() - m;
    for i in 0..m {
        let w = if m > 1 { 0.5 - 0.5 * (2.0 * PI * i as f32 / (m - 1) as f32).cos() } else { 1.0 };
        buf[i] = samples[start + i] * w;
    }
    if n == 2048 { fft_fwd_2048().process(&mut buf); }
    else { FftPlanner::<f32>::new().plan_fft_forward(n).process(&mut buf); }
    let scale = 1.0 / (m as f32).max(1.0);
    (0..n).map(|i| {
        let k = (i + n / 2) % n;
        20.0 * (buf[k].norm() * scale).max(1e-9).log10()
    }).collect()
}

/// Rough in-band SNR estimate (dB) from a spectrum: mean of the occupied upper part vs. median floor.
pub fn snr_estimate(spec: &[f32]) -> f32 {
    if spec.is_empty() { return 0.0; }
    let mut s = spec.to_vec();
    s.sort_by(f32::total_cmp);
    let floor = s[s.len() / 2];
    let lo = s.len() * 6 / 10;
    let top = &s[lo..];
    if top.is_empty() { return 0.0; }
    let mean = top.iter().map(|&d| 10f32.powf(d / 10.0)).sum::<f32>() / top.len() as f32;
    (10.0 * mean.max(1e-12).log10() - floor).max(0.0)
}
fn used() -> impl Iterator<Item = i32> { (-100..=100).filter(|&k| k != 0) }
fn pilot(k: i32) -> bool { k.abs() % 10 == 5 }
fn bin(k: i32) -> usize { (k + N as i32) as usize % N }
fn rng(s: &mut u32) -> u32 { *s ^= *s << 13; *s ^= *s >> 17; *s ^= *s << 5; *s }
fn known(training: bool) -> Vec<C> {
    let mut x = vec![C::new(0.0, 0.0); N];
    let mut s = if training { 0x1234567 } else { 0x7654321 };
    for k in used() {
        let r = rng(&mut s);
        if training || k % 2 == 0 {
            let a = if training { 1.0 } else { 2f32.sqrt() };
            x[bin(k)] = C::new(if r & 1 == 0 { a } else { -a }, 0.0);
        }
    }
    x
}
fn symbol(mut x: Vec<C>) -> Vec<C> {
    fft_inv().process(&mut x);
    for v in x.iter_mut() { *v *= 0.22 / 200f32.sqrt(); }
    let mut out = x[N - CP..].to_vec();
    out.extend(x);
    out
}
/// The low-frequency beacon tone placed at the start of every frame.
pub fn beacon() -> Vec<C> {
    (0..BEACON_LEN).map(|i| {
        let ph = std::f32::consts::TAU * BEACON_BIN as f32 * i as f32 / N as f32;
        C::from_polar(BEACON_AMP, ph)
    }).collect()
}
/// Nominal beacon frequency for a sample rate.
pub fn beacon_hz(rate: u32) -> f32 { rate as f32 * BEACON_BIN as f32 / N as f32 }
fn norm(l: usize) -> f32 { (3.0 / (2.0 * (l * l - 1) as f32)).sqrt() }
fn level(v: usize, l: usize) -> f32 {
    let (mut i, mut g) = (v, v >> 1);
    while g > 0 { i ^= g; g >>= 1; }
    (2.0 * i as f32 - (l - 1) as f32) * norm(l)
}
fn slice(x: f32, l: usize) -> usize {
    let i = ((x / norm(l) + (l - 1) as f32) / 2.0).round().clamp(0.0, (l - 1) as f32) as usize;
    i ^ (i >> 1)
}
pub fn crc32(d: &[u8]) -> u32 {
    !d.iter().fold(!0u32, |mut c, &b| {
        c ^= b as u32;
        for _ in 0..8 { c = (c >> 1) ^ (0xEDB88320 & 0u32.wrapping_sub(c & 1)); }
        c
    })
}
fn scramble(d: &mut [u8]) { let mut s = 0xACE1u32; for b in d { *b ^= rng(&mut s) as u8; } }
/// Undo the byte scrambler in the soft-bit domain (positive LLR = bit 0).
fn unscramble_llr(llr: &mut [f32]) {
    let mut s = 0xACE1u32;
    for chunk in llr.chunks_mut(8) {
        let mask = rng(&mut s) as u8;
        for (j, v) in chunk.iter_mut().enumerate() {
            if (mask >> j) & 1 != 0 { *v = -*v; }
        }
    }
}

// ---- Reed-Solomon over GF(256) ----
// Shortened systematic RS codes with block length 240 (GF(256), primitive
// polynomial 0x11d, first consecutive root alpha^0). Each 240-byte block is
// split into K message bytes and 2t parity bytes; up to t byte errors restore it.
struct Gf { exp: [u8; 512], log: [u8; 256] }
fn gf() -> &'static Gf {
    static G: OnceLock<Gf> = OnceLock::new();
    G.get_or_init(|| {
        let mut exp = [0u8; 512];
        let mut log = [0u8; 256];
        let mut x = 1u16;
        for i in 0..255 {
            exp[i] = x as u8;
            log[x as usize] = i as u8;
            x <<= 1;
            if x & 0x100 != 0 { x ^= 0x11d; }
        }
        for i in 255..512 { exp[i] = exp[i - 255]; }
        Gf { exp, log }
    })
}
fn gm(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 { return 0; }
    let g = gf();
    let i = g.log[a as usize] as usize + g.log[b as usize] as usize;
    g.exp[i]
}
fn ginv(a: u8) -> u8 {
    let g = gf();
    if a == 0 { 0 } else { let i = 255 - g.log[a as usize] as usize; g.exp[i] }
}
fn gpow(a: u8, e: usize) -> u8 {
    if a == 0 { return if e == 0 { 1 } else { 0 }; }
    let g = gf();
    let i = (g.log[a as usize] as usize * (e % 255)) % 255;
    g.exp[i]
}
fn rs_gen(parity: usize) -> Vec<u8> {
    let mut g = vec![1u8];
    for i in 0..parity {
        let root = gf().exp[i];
        let mut ng = vec![0u8; g.len() + 1];
        for (j, &c) in g.iter().enumerate() {
            ng[j] ^= c;
            ng[j + 1] ^= gm(c, root);
        }
        g = ng;
    }
    g
}
fn rs_encode(msg: &[u8], parity: usize) -> Vec<u8> {
    let n = msg.len() + parity;
    let g = rs_gen(parity);
    // Long-divide msg(x) * x^parity by the generator; keep the message intact
    // and append the remainder from the low positions.
    let mut work = vec![0u8; n];
    work[..msg.len()].copy_from_slice(msg);
    for i in 0..msg.len() {
        let coef = work[i];
        if coef != 0 {
            for j in 1..=parity { work[i + j] ^= gm(g[j], coef); }
        }
    }
    let mut out = vec![0u8; n];
    out[..msg.len()].copy_from_slice(msg);
    out[msg.len()..].copy_from_slice(&work[msg.len()..]);
    out
}
fn rs_syndromes(rec: &[u8], parity: usize) -> Vec<u8> {
    let g = gf();
    (0..parity).map(|i| {
        let root = g.exp[i];
        rec.iter().fold(0u8, |s, &b| gm(s, root) ^ b)
    }).collect()
}
fn rs_decode(rec: &mut [u8], parity: usize) -> bool {
    let syn = rs_syndromes(rec, parity);
    if syn.iter().all(|&x| x == 0) { return true; }
    let two_t = parity;
    // Berlekamp-Massey on syndromes S_0..S_(2t-1).
    let mut c = vec![0u8; two_t + 1];
    let mut bpoly = vec![0u8; two_t + 1];
    c[0] = 1; bpoly[0] = 1;
    let (mut l, mut m, mut b) = (0usize, 1usize, 1u8);
    for n in 0..two_t {
        let mut d = syn[n];
        for i in 1..=l { d ^= gm(c[i], syn[n - i]); }
        if d == 0 { m += 1; continue; }
        let coef = gm(d, ginv(b));
        let t = c.clone();
        for j in 0..=two_t.saturating_sub(m) {
            if bpoly[j] != 0 { c[j + m] ^= gm(coef, bpoly[j]); }
        }
        if 2 * l <= n {
            l = n + 1 - l;
            bpoly = t;
            b = d;
            m = 1;
        } else { m += 1; }
    }
    if l == 0 || l > two_t / 2 { return false; }
    let n = rec.len();
    // Chien search for roots x = alpha^(-p), where p is the coefficient degree.
    let mut loc = Vec::new();
    for idx in 0..n {
        let p = n - 1 - idx;
        let x = gpow(2, (255 - (p % 255)) % 255); // alpha^-p
        let mut v = 0u8;
        for i in (0..=l).rev() { v = gm(v, x) ^ c[i]; }
        if v == 0 { loc.push((idx, p)); }
    }
    if loc.len() != l { return false; }
    // Solve the Vandermonde system for error magnitudes using the first L syndromes.
    let mut a = vec![vec![0u8; l + 1]; l];
    for row in 0..l {
        for (col, &(_, p)) in loc.iter().enumerate() {
            a[row][col] = gpow(2, (p * (row)) % 255);
        }
        a[row][l] = syn[row];
    }
    for col in 0..l {
        let Some(piv) = (col..l).find(|&r| a[r][col] != 0) else { return false; };
        a.swap(col, piv);
        let inv = ginv(a[col][col]);
        for j in col..=l { a[col][j] = gm(a[col][j], inv); }
        for r in 0..l {
            if r == col || a[r][col] == 0 { continue; }
            let f = a[r][col];
            for j in col..=l { a[r][j] ^= gm(f, a[col][j]); }
        }
    }
    for (col, &(idx, _)) in loc.iter().enumerate() {
        rec[idx] ^= a[col][l];
    }
    rs_syndromes(rec, parity).iter().all(|&x| x == 0)
}
// ---- Rate-2/3 convolutional inner code for 256QAM ----
// K=7 with the standard (171, 133) octal generators, punctured 1110 and
// decoded with soft-decision Viterbi. Soft metrics keep the information that
// hard byte slicing throws away, giving 256QAM several dB more margin than
// hard-decision Reed-Solomon while keeping higher throughput than 64QAM.
const CONV_G0: u16 = 0b1111001;
const CONV_G1: u16 = 0b1011011;
fn parity8(mut x: u16) -> u8 {
    x ^= x >> 4; x ^= x >> 2; x ^= x >> 1;
    (x & 1) as u8
}
fn conv_encode(msg: &[u8]) -> Vec<u8> {
    let raw = raw_capacity(8);
    let mut out = vec![0u8; raw];
    let (mut state, mut coded_pos, mut kept) = (0u16, 0usize, 0usize);
    let mut emit = |b: u8| {
        if b != 0 { out[kept / 8] |= 1 << (kept % 8); }
        kept += 1;
    };
    let feed = |bit: u8, state: &mut u16, coded_pos: &mut usize, emit: &mut dyn FnMut(u8)| {
        let reg = ((*state) << 1) | bit as u16;
        for o in [parity8(reg & CONV_G0), parity8(reg & CONV_G1)] {
            if CONV_PUNCT[*coded_pos % CONV_PUNCT.len()] != 0 { emit(o); }
            *coded_pos += 1;
        }
        *state = reg & 0x3F;
    };
    for &byte in msg {
        for j in 0..8 { feed((byte >> j) & 1, &mut state, &mut coded_pos, &mut emit); }
    }
    for _ in 0..6 { feed(0, &mut state, &mut coded_pos, &mut emit); }
    out
}
/// Soft PAM bit LLRs for one axis of a QAM symbol. Positive means bit 0.
fn soft_axis(x: f32, bits: usize, out: &mut Vec<f32>) {
    let (half, l) = (bits / 2, 1usize << (bits / 2));
    let mut min0 = [f32::INFINITY; 4];
    let mut min1 = [f32::INFINITY; 4];
    for v in 0..l {
        let d = x - level(v, l);
        let d2 = d * d;
        for j in 0..half {
            if (v >> j) & 1 == 0 { min0[j] = min0[j].min(d2); }
            else { min1[j] = min1[j].min(d2); }
        }
    }
    for j in 0..half { out.push(min1[j] - min0[j]); }
}
fn conv_decode(llr: &[f32], message_bytes: usize) -> Option<Vec<u8>> {
    let info_bits = message_bytes * 8 + 6;
    let positions = info_bits * 2;
    let p = CONV_PUNCT.len();
    if positions % p != 0 { return None; }
    let kept_needed = positions / p * CONV_PUNCT.iter().filter(|&&b| b != 0).count();
    if llr.len() < kept_needed { return None; }
    // Insert zero-cost erasures where the encoder punctured bits.
    let mut dep = Vec::with_capacity(positions);
    let mut src = 0usize;
    for pos in 0..positions {
        if CONV_PUNCT[pos % p] != 0 {
            dep.push(llr[src]);
            src += 1;
        } else {
            dep.push(0.0);
        }
    }
    let mut pair = [(0u8, 0u8); 128];
    for (reg, out) in pair.iter_mut().enumerate() {
        *out = (parity8(reg as u16 & CONV_G0), parity8(reg as u16 & CONV_G1));
    }
    const INF: f32 = 1.0e30;
    let mut metrics = [INF; 64];
    metrics[0] = 0.0;
    let mut trace = vec![0u64; info_bits];
    let mut next = [INF; 64];
    for t in 0..info_bits {
        let (l0, l1) = (dep[2 * t], dep[2 * t + 1]);
        // Branch cost for expected output bits (o0, o1): lower is more likely.
        let br = [
            [-l0 - l1, -l0 + l1],
            [l0 - l1, l0 + l1],
        ];
        let mut mask = 0u64;
        for ns in 0..64usize {
            let b = (ns & 1) as usize;
            let s0 = ns >> 1;
            let s1 = s0 | 32;
            let (a0, a1) = pair[(s0 << 1) | b];
            let (c0, c1) = pair[(s1 << 1) | b];
            let m0 = metrics[s0] + br[a0 as usize][a1 as usize];
            let m1 = metrics[s1] + br[c0 as usize][c1 as usize];
            if m0 <= m1 {
                next[ns] = m0;
            } else {
                next[ns] = m1;
                mask |= 1u64 << ns;
            }
        }
        trace[t] = mask;
        metrics = next;
    }
    let mut out = vec![0u8; message_bytes];
    let msg_bits = message_bytes * 8;
    let mut state = 0usize;
    for t in (0..info_bits).rev() {
        let b = (state & 1) as u8;
        if t < msg_bits && b != 0 { out[t / 8] |= 1 << (t % 8); }
        let choice = ((trace[t] >> state) & 1) as usize;
        state = (state >> 1) | (choice << 5);
    }
    Some(out)
}
/// Spread 256QAM convolutional-code bytes across all 16 OFDM data symbols:
/// each symbol carries every 16th coded byte, so a destroyed symbol removes a
/// thin slice from the whole codestream instead of a contiguous block. Byte
/// granularity keeps each code bit on the same QAM significance position.
fn interleave_256(src: &[u8]) -> Vec<u8> {
    let raw = raw_capacity(8);
    let cols = raw / DATA;
    let mut out = vec![0u8; raw];
    for i in 0..raw {
        let j = (i % cols) * DATA + i / cols;
        out[i] = src[j];
    }
    out
}
fn deinterleave_256_llr(channel: &[f32]) -> Vec<f32> {
    let raw = raw_capacity(8);
    let cols = raw / DATA;
    let mut out = vec![0.0f32; raw * 8];
    for j in 0..raw {
        let i = (j % DATA) * cols + j / DATA;
        for bit in 0..8 { out[j * 8 + bit] = channel[i * 8 + bit]; }
    }
    out
}
fn fec_encode(msg: &[u8], bits: usize) -> Vec<u8> {
    if bits == 8 { return conv_encode(msg); }
    let raw = raw_capacity(bits);
    let Some((k, parity)) = fec_params(bits) else { return msg.to_vec(); };
    let n = k + parity;
    let blocks = raw / n;
    debug_assert_eq!(msg.len(), blocks * k);
    let mut out = vec![0u8; raw];
    for b in 0..blocks {
        let code = rs_encode(&msg[b * k..(b + 1) * k], parity);
        // Column-major interleave so one corrupted OFDM symbol hits every block.
        for col in 0..n { out[col * blocks + b] = code[col]; }
    }
    out
}
fn fec_decode(raw: &[u8], bits: usize) -> Option<Vec<u8>> {
    if bits == 8 {
        let raw_bits = raw_capacity(8) * 8;
        if raw.len() * 8 < raw_bits { return None; }
        let llr: Vec<f32> = (0..raw_bits).map(|i| {
            if (raw[i / 8] >> (i % 8)) & 1 == 0 { 1.0 } else { -1.0 }
        }).collect();
        return conv_decode(&llr, capacity(8));
    }
    let Some((k, parity)) = fec_params(bits) else { return Some(raw.to_vec()); };
    let n = k + parity;
    if raw.len() != raw_capacity(bits) || raw.len() % n != 0 { return None; }
    let blocks = raw.len() / n;
    let mut msg = Vec::with_capacity(blocks * k);
    for b in 0..blocks {
        let mut code = vec![0u8; n];
        for col in 0..n { code[col] = raw[col * blocks + b]; }
        if !rs_decode(&mut code, parity) { return None; }
        msg.extend_from_slice(&code[..k]);
    }
    Some(msg)
}

/// Beacon header payload: 16 bits (mod 2, mode 2, audio 4, video 4, version 4)
/// plus an 8-bit checksum, BPSK-modulated over all 200 carriers with a fixed
/// pseudorandom mask and 8x repetition for robustness.
const META_BITS: usize = 24;
const META_SEED: u32 = 0x9E37_79B9;

fn meta_bits(meta: BeaconMeta) -> [u8; META_BITS] {
    let mc = match meta.bits { 2 => 0u16, 4 => 1, 6 => 2, 8 => 3, _ => 0 };
    let payload: u16 = (mc & 3)
        | ((meta.mode.code() as u16 & 3) << 2)
        | ((meta.audio.min(15) as u16) << 4)
        | ((meta.video.min(15) as u16) << 8)
        | (1u16 << 12); // header version 1
    let crc = crc32(&payload.to_le_bytes()) as u8;
    let mut out = [0u8; META_BITS];
    for i in 0..16 { out[i] = ((payload >> i) & 1) as u8; }
    for i in 0..8 { out[16 + i] = ((crc >> i) & 1) as u8; }
    out
}

fn meta_symbol(meta: BeaconMeta) -> Vec<C> {
    let bits = meta_bits(meta);
    let mut x = vec![C::new(0.0, 0.0); N];
    let mut s = META_SEED;
    for (j, k) in used().enumerate() {
        let mask = if rng(&mut s) & 1 == 0 { 1.0 } else { -1.0 };
        let b = if bits[j % META_BITS] == 0 { 1.0 } else { -1.0 };
        x[bin(k)] = C::new(mask * b, 0.0);
    }
    symbol(x)
}

fn decode_meta(y: &[C], h: &[C]) -> Option<BeaconMeta> {
    let mut soft = [0.0f32; META_BITS];
    let mut s = META_SEED;
    for (j, k) in used().enumerate() {
        let mask = if rng(&mut s) & 1 == 0 { 1.0 } else { -1.0 };
        let z = y[bin(k)] / h[bin(k)];
        soft[j % META_BITS] += z.re * mask;
    }
    let mut word = 0u32;
    for i in 0..META_BITS { if soft[i] < 0.0 { word |= 1 << i; } }
    let payload = (word & 0xFFFF) as u16;
    let crc = (word >> 16) as u8;
    if crc != crc32(&payload.to_le_bytes()) as u8 { return None; }
    if (payload >> 12) & 0xF != 1 { return None; }
    let bits = match payload & 3 { 0 => 2, 1 => 4, 2 => 6, 3 => 8, _ => return None };
    let mode = Mode::from_code(((payload >> 2) & 3) as u8)?;
    Some(BeaconMeta {
        bits,
        mode,
        audio: ((payload >> 4) & 0xF) as u8,
        video: ((payload >> 8) & 0xF) as u8,
    })
}

/// `packets` must be at most capacity(bits) - 6 bytes.
pub fn modulate(packets: &[u8], bits: usize) -> Vec<C> {
    modulate_with_meta(packets, bits, BeaconMeta::new(bits, Mode::Both, 1, 1))
}

/// Modulate a frame carrying an explicit beacon header (`BeaconMeta`).
pub fn modulate_with_meta(packets: &[u8], bits: usize, meta: BeaconMeta) -> Vec<C> {
    let mut f = vec![0u8; capacity(bits)];
    let n = packets.len();
    f[..2].copy_from_slice(&(n as u16).to_le_bytes());
    f[2..2 + n].copy_from_slice(packets);
    let crc = crc32(&f[..2 + n]);
    f[2 + n..6 + n].copy_from_slice(&crc.to_le_bytes());
    let mut f = fec_encode(&f, bits);
    scramble(&mut f);
    if bits == 8 { f = interleave_256(&f); }
    let mut bit = (0..f.len() * 8).map(|i| (f[i / 8] >> (i % 8)) as usize & 1);
    let (half, l) = (bits / 2, 1usize << (bits / 2));
    let mut meta = meta;
    meta.bits = bits;
    let mut out = beacon();
    out.extend(symbol(known(true)));
    out.extend(meta_symbol(meta));
    for _ in 0..DATA {
        let mut x = vec![C::new(0.0, 0.0); N];
        for k in used() {
            x[bin(k)] = if pilot(k) { C::new(1.0, 0.0) } else {
                let mut axis = || level((0..half).fold(0, |v, j| v | bit.next().unwrap_or(0) << j), l);
                let re = axis();
                C::new(re, axis())
            };
        }
        out.extend(symbol(x));
    }
    out
}

fn demod(r: &[C]) -> (Option<(Vec<u8>, usize)>, Option<BeaconMeta>) {
    let fft = fft_fwd();
    let get = |start: usize| { let mut v = r[start..start + N].to_vec(); fft.process(&mut v); v };
    let tr = get(CP - 4);
    let ky = training_freq();
    let raw: Vec<C> = (0..N).map(|i| if ky[i].norm() > 0.0 { tr[i] / ky[i] } else { C::new(1.0, 0.0) }).collect();
    // The FFT window starts 4 samples before the nominal symbol boundary, which
    // adds a known linear phase ramp across carriers. Remove it before smoothing
    // so the edge subcarriers are not scaled differently from the middle ones.
    let ramp_step = std::f32::consts::TAU * 4.0 / N as f32;
    const R: i32 = 4;
    let mut h = vec![C::new(1.0, 0.0); N];
    for k in used() {
        let (mut sum, mut ws) = (C::new(0.0, 0.0), 0.0f32);
        for d in -R..=R {
            let kk = k + d;
            if kk == 0 || kk < -100 || kk > 100 { continue; }
            let w = (R + 1 - d.abs()) as f32;
            sum += raw[bin(kk)] * C::from_polar(1.0, ramp_step * kk as f32) * w;
            ws += w;
        }
        h[bin(k)] = sum / ws * C::from_polar(1.0, -ramp_step * k as f32);
    }
    let meta = decode_meta(&get(META_LEN + CP - 4), &h);
    let mut eqs = Vec::new();
    for s in 0..DATA {
        let y = get((s + 2) * SYM + CP - 4);
        let p: Vec<(f32, C)> = used().filter(|&k| pilot(k)).map(|k| (k as f32, y[bin(k)] / h[bin(k)])).collect();
        // Pilots scatter across the band in every data symbol, so they measure
        // both the timing/sample-rate phase slope and the *complex* per-symbol
        // gain (magnitude + phase). Normalizing by the full complex gain makes
        // higher QAM immune to AGC / level changes between training and data.
        let slope = p.windows(2).map(|w| w[1].1 * w[0].1.conj()).sum::<C>().arg() / 10.0;
        let sum: C = p.iter().map(|&(k, v)| v * C::from_polar(1.0, -slope * k)).sum();
        let common = sum / p.len().max(1) as f32;
        let common = if common.norm_sqr() > 1e-12 { common } else { C::new(1.0, 0.0) };
        for k in used() {
            if pilot(k) { continue; }
            let v = y[bin(k)] / h[bin(k)] * C::from_polar(1.0, -slope * k as f32) / common;
            eqs.push(v);
        }
    }
    // The beacon header advertises the constellation; try that first, then the
    // rest as a fallback if the header was damaged, until a CRC passes.
    let mut order = [6usize, 4, 8, 2];
    if let Some(m) = meta {
        if let Some(pos) = order.iter().position(|&b| b == m.bits) {
            order[..=pos].rotate_right(1);
        }
    }
    for bits in order {
        let decoded = if bits == 8 {
            // Keep the soft bit metrics for the convolutional decoder. A data
            // symbol with almost no equalized energy was erased (fade/impulse);
            // mark its bits as neutral erasures instead of confident garbage.
            let mut llr = Vec::with_capacity(raw_capacity(8) * 8);
            for sym in eqs.chunks(eqs.len() / DATA) {
                let energy = sym.iter().map(|v| v.norm_sqr()).sum::<f32>() / sym.len().max(1) as f32;
                if energy < 0.2 {
                    llr.extend(std::iter::repeat(0.0).take(sym.len() * 8));
                } else {
                    for e in sym {
                        soft_axis(e.re, 8, &mut llr);
                        soft_axis(e.im, 8, &mut llr);
                    }
                }
            }
            let mut llr = deinterleave_256_llr(&llr);
            unscramble_llr(&mut llr);
            conv_decode(&llr, capacity(8))
        } else {
            let (half, l) = (bits / 2, 1usize << (bits / 2));
            let mut f = vec![0u8; raw_capacity(bits)];
            let mut i = 0;
            for e in &eqs {
                for v in [slice(e.re, l), slice(e.im, l)] {
                    for j in 0..half { f[i / 8] |= ((v >> j & 1) as u8) << (i % 8); i += 1; }
                }
            }
            scramble(&mut f);
            fec_decode(&f, bits)
        };
        let Some(f) = decoded else { continue; };
        let n = u16::from_le_bytes([f[0], f[1]]) as usize;
        if n + 6 <= f.len() && crc32(&f[..2 + n]).to_le_bytes() == f[2 + n..6 + n] {
            return (Some((f[2..2 + n].to_vec(), bits)), meta);
        }
    }
    (None, meta)
}

/// Beacon blocks are non-coherently combined over 64-sample chunks (4 of them in
/// the 256-sample beacon). That keeps the score high for large CFO values, avoids
/// inflated scores from partial windows over silence, and makes the correlation
/// orthogonal to DC (one full tone cycle per block).
const BEACON_BLK: usize = 64;
const BEACON_BLKS: usize = BEACON_LEN / BEACON_BLK;

/// Normalized 0..1 beacon score for a 256-sample window, tolerant to CFO.
/// Each 64-sample block is scored on its own and the block scores are averaged
/// (not energy-weighted), so silent/empty blocks count as zero instead of being
/// ignored. That prevents partial beacon windows over silence from scoring high.
fn beacon_score(w: &[C]) -> f32 {
    let step = C::from_polar(1.0, -std::f32::consts::TAU * BEACON_BIN as f32 / N as f32);
    let mut total = 0.0f32;
    for j in 0..BEACON_BLKS {
        let (mut c, mut e, mut rot) = (C::new(0.0, 0.0), 0.0f32, C::new(1.0, 0.0));
        for &v in &w[j * BEACON_BLK..(j + 1) * BEACON_BLK] {
            c += v * rot;
            e += v.norm_sqr();
            rot *= step;
        }
        if e > 1e-9 { total += c.norm_sqr() / (BEACON_BLK as f32 * e); }
    }
    total / BEACON_BLKS as f32
}

/// Correlate a beacon window with the nominal low-frequency tone.
/// Returns `(normalized score 0..1, residual CFO in cycles/sample)`.
/// A lag-16 correlation gives the coarse CFO (wide range, ±1/32 cycles/sample);
/// after derotating by it, the two beacon halves measure the residual precisely
/// without the coherence loss a direct half-split suffers near the wrap limit.
fn beacon_stats(w: &[C]) -> (f32, f32) {
    let score = beacon_score(w);
    const L: usize = 16;
    let mut sum = C::new(0.0, 0.0);
    for i in 0..BEACON_LEN - L { sum += w[i] * w[i + L].conj(); }
    // The tone advances a quarter turn over L=16 samples at bin 4; rotate it out.
    let tone_lag = std::f32::consts::TAU * BEACON_BIN as f32 * L as f32 / N as f32;
    let coarse = -(sum * C::from_polar(1.0, tone_lag)).arg() / (std::f32::consts::TAU * L as f32);
    let step = C::from_polar(
        1.0,
        -std::f32::consts::TAU * (coarse + BEACON_BIN as f32 / N as f32),
    );
    let (half, mut rot) = (BEACON_LEN / 2, C::new(1.0, 0.0));
    let (mut c0, mut c1) = (C::new(0.0, 0.0), C::new(0.0, 0.0));
    for (i, &v) in w.iter().take(BEACON_LEN).enumerate() {
        let x = v * rot;
        if i < half { c0 += x; } else { c1 += x; }
        rot *= step;
    }
    let fine = if c0.norm_sqr() > 1e-12 {
        (c1 * c0.conj()).arg() / (std::f32::consts::TAU * half as f32)
    } else { 0.0 };
    (score, coarse + fine)
}

#[derive(Default)]
pub struct Receiver {
    buf: Vec<C>, pub good: u64, pub bad: u64, pub bits: usize,
    /// Latest beacon correlation score (0..1); >= BEACON_LOCK means beacon lock.
    pub beacon: f32,
    /// Carrier frequency offset from the latest beacon, cycles/sample.
    pub cfo: f32,
    /// Beacon header from the latest frame (modulation, services, station counts).
    /// Decoded even if the data payload fails its CRC.
    pub meta: Option<BeaconMeta>,
}
impl Receiver {
    /// Feed samples, get the packet blocks of every good frame.
    pub fn push(&mut self, s: &[C]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(s);
        let mut out = Vec::new();
        let training = training_symbol();
        // Extra samples kept after the first beacon hit so the true score peak
        // (beacon start) is visible within the current buffer. A window can exceed
        // the lock threshold up to ~180 samples before the beacon starts.
        const LOOK: usize = 256;
        let w_step = C::from_polar(1.0, -std::f32::consts::TAU * BEACON_BIN as f32 / N as f32);
        let w_inv = w_step.conj();
        while self.buf.len() >= FRAME {
            let b = &self.buf;
            let o_max = b.len() - FRAME;
            // Sliding per-block beacon correlation (8 blocks of 32 samples) in
            // O(1) per sample; stop at the first lock-level hit so earlier frames
            // in the buffer are not skipped.
            let (mut cblk, mut eblk) = ([C::new(0.0, 0.0); BEACON_BLKS], [0.0f32; BEACON_BLKS]);
            for j in 0..BEACON_BLKS {
                let mut rot = C::new(1.0, 0.0);
                for &v in &b[j * BEACON_BLK..(j + 1) * BEACON_BLK] {
                    cblk[j] += v * rot;
                    eblk[j] += v.norm_sqr();
                    rot *= w_step;
                }
            }
            let (mut hint, mut best_score) = (None, 0.0f32);
            for o in 0..=o_max {
                let mut score = 0.0f32;
                for j in 0..BEACON_BLKS {
                    if eblk[j] > 1e-9 { score += cblk[j].norm_sqr() / (BEACON_BLK as f32 * eblk[j]); }
                }
                score /= BEACON_BLKS as f32;
                if score >= BEACON_LOCK { hint = Some(o); break; }
                if score > best_score { best_score = score; }
                if o < o_max {
                    // w^BEACON_BLK = 1: one full tone cycle per 64-sample block.
                    for j in 0..BEACON_BLKS {
                        let old = b[o + j * BEACON_BLK];
                        let new = b[o + (j + 1) * BEACON_BLK];
                        cblk[j] = (cblk[j] - old + new) * w_inv;
                        eblk[j] += new.norm_sqr() - old.norm_sqr();
                    }
                }
            }
            let Some(hint_o) = hint else {
                self.beacon = best_score;
                let keep = (FRAME - 1).min(self.buf.len());
                let drop = self.buf.len() - keep;
                if drop > 0 { self.buf.drain(..drop); }
                break;
            };
            if hint_o + LOOK > o_max { break; } // wait for more samples to resolve the peak
            // Find the exact beacon start near the first hit (score peaks at 1 when
            // the window aligns with the beacon), then take CFO from that window.
            let (lo, hi) = (hint_o.saturating_sub(8), (hint_o + LOOK).min(o_max));
            let (mut frame_start, mut best_sc) = (hint_o, -1.0f32);
            for p in lo..=hi {
                let sc = beacon_score(&b[p..p + BEACON_LEN]);
                if sc > best_sc { best_sc = sc; frame_start = p; }
            }
            let (_, mut cfo) = beacon_stats(&b[frame_start..frame_start + BEACON_LEN]);
            // Fine timing: the known training symbol follows the beacon. Derotate by
            // the beacon CFO first so the correlation stays coherent for high QAM.
            let t0 = frame_start + BEACON_LEN;
            let (tlo, thi) = (t0.saturating_sub(16), (t0 + 16).min(b.len() - training.len()));
            if tlo <= thi {
                let step = C::from_polar(1.0, -std::f32::consts::TAU * cfo);
                let mut best_t = frame_start;
                let mut best_corr = -1.0f32;
                for p in tlo..=thi {
                    let (mut acc, mut r) = (C::new(0.0, 0.0), C::new(1.0, 0.0));
                    for (i, a) in training.iter().enumerate() {
                        acc += b[p + i] * r * a.conj();
                        r *= step;
                    }
                    let m = acc.norm();
                    if m > best_corr { best_corr = m; best_t = p.saturating_sub(BEACON_LEN); }
                }
                frame_start = best_t;
            }
            // Re-measure CFO and score on the exact, sample-aligned beacon.
            let (best_sc, cfo2) = beacon_stats(&b[frame_start..frame_start + BEACON_LEN]);
            cfo = cfo2;
            let seg: Vec<C> = (0..FRAME)
                .map(|i| b[frame_start + i] * C::from_polar(1.0, -std::f32::consts::TAU * cfo * i as f32))
                .collect();
            self.beacon = best_sc;
            self.cfo = cfo;
            let (result, meta) = demod(&seg[BEACON_LEN..]);
            self.meta = meta;
            match result {
                Some((data, bits)) => {
                    if meta.is_some_and(|m| m.bits != bits) { self.meta = None; }
                    self.good += 1; self.bits = bits; out.push(data);
                }
                None => self.bad += 1,
            }
            self.buf.drain(..frame_start + FRAME);
        }
        out
    }
}

const STEPS: [i32; 89] = [7,8,9,10,11,12,13,14,16,17,19,21,23,25,28,31,34,37,41,45,50,55,60,66,73,80,88,97,107,118,130,143,157,173,190,209,230,253,279,307,337,371,408,449,494,544,598,658,724,796,876,963,1060,1166,1282,1411,1552,1707,1878,2066,2272,2499,2749,3024,3327,3660,4026,4428,4871,5358,5894,6484,7132,7845,8630,9493,10442,11487,12635,13899,15289,16818,18500,20350,22385,24623,27086,29794,32767];
/// IMA ADPCM step: applies a 4-bit code to the predictor state.
pub fn adpcm(code: u8, pred: &mut i32, idx: &mut i32) -> i16 {
    let s = STEPS[*idx as usize];
    let mut d = s >> 3;
    if code & 4 != 0 { d += s; }
    if code & 2 != 0 { d += s >> 1; }
    if code & 1 != 0 { d += s >> 2; }
    *pred = (*pred + if code & 8 != 0 { -d } else { d }).clamp(-32768, 32767);
    *idx = (*idx + [-1, -1, -1, -1, 2, 4, 6, 8][(code & 7) as usize]).clamp(0, 88);
    *pred as i16
}
pub fn adpcm_code(x: i16, pred: i32, idx: i32) -> u8 {
    let d = x as i32 - pred;
    let c = (d.abs() * 4 / STEPS[idx as usize]).min(7) as u8;
    if d < 0 { c | 8 } else { c }
}
pub fn packet(out: &mut Vec<u8>, id: u8, kind: u8, data: &[u8]) {
    out.extend([id, kind]);
    out.extend((data.len() as u16).to_le_bytes());
    out.extend_from_slice(data);
}


#[cfg(test)]
mod fec_tests {
    use super::*;

    fn lfsr(seed: &mut u32) -> u32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed
    }

    #[test]
    fn rs_corrects_up_to_half_parity_byte_errors() {
        for (k, parity) in [(208usize, 32usize), (192, 48), (176, 64)] {
            let mut seed = 0x1234_5678u32 ^ k as u32;
            for trial in 0..16 {
                let msg: Vec<u8> = (0..k).map(|_| (lfsr(&mut seed) >> 8) as u8).collect();
                let mut code = rs_encode(&msg, parity);
                assert_eq!(code.len(), 240);
                assert!(rs_syndromes(&code, parity).iter().all(|&s| s == 0));
                if trial > 0 {
                    let t = parity / 2;
                    let nerr = (trial % t) + 1;
                    let mut used = std::collections::BTreeSet::new();
                    let mut s2 = seed.max(1);
                    while used.len() < nerr { used.insert((lfsr(&mut s2) as usize) % 240); }
                    for &pos in &used {
                        let mag = (lfsr(&mut s2) >> 16) as u8 | 1;
                        code[pos] ^= mag;
                    }
                }
                let mut rx = code;
                assert!(rs_decode(&mut rx, parity), "decode k={k} trial={trial}");
                assert_eq!(&rx[..k], &msg[..]);
            }
        }
    }

    #[test]
    fn rs_does_not_claim_an_uncorrectable_block_succeeded() {
        for (k, parity) in [(208usize, 32usize), (192, 48), (176, 64)] {
            let msg: Vec<u8> = (0..k).map(|i| i as u8).collect();
            let mut code = rs_encode(&msg, parity);
            for i in 0..(parity / 2 + 5) {
                code[(i * 7) % 240] ^= 0x55;
            }
            let mut rx = code;
            if rs_decode(&mut rx, parity) {
                assert_ne!(&rx[..k], &msg[..]);
            }
        }
    }

    #[test]
    fn interleaved_rs_fec_recovers_message_blocks() {
        for bits in [4usize, 6] {
            let (k, parity) = fec_params(bits).unwrap();
            let mut seed = 0x9e37_79b9u32 ^ bits as u32;
            let msg: Vec<u8> = (0..capacity(bits)).map(|_| (lfsr(&mut seed) >> 8) as u8).collect();
            let mut coded = fec_encode(&msg, bits);
            assert_eq!(coded.len(), raw_capacity(bits));
            assert_eq!(fec_decode(&coded, bits).as_deref(), Some(&msg[..]));

            let blocks = coded.len() / (k + parity);
            for b in 0..blocks {
                // Corrupt t byte positions in this interleaved block.
                for col in 0..(parity / 2) {
                    coded[col * blocks + b] ^= (col as u8).wrapping_mul(37).wrapping_add(1);
                }
            }
            assert_eq!(fec_decode(&coded, bits).as_deref(), Some(&msg[..]),
                "bits {bits}: FEC failed to undo interleaved errors");
        }
    }

    #[test]
    fn convolutional_256qam_fec_roundtrip_and_soft_noise() {
        let mut seed = 0x51f2_7a3du32;
        let msg: Vec<u8> = (0..capacity(8)).map(|_| (lfsr(&mut seed) >> 8) as u8).collect();
        let coded = fec_encode(&msg, 8);
        assert_eq!(coded.len(), raw_capacity(8));
        assert_eq!(fec_decode(&coded, 8).as_deref(), Some(&msg[..]));

        // Soft decoder recovers the message with substantial noise on every bit.
        let raw_bits = raw_capacity(8) * 8;
        let mut seed = 0xabcdef01u32;
        let llr: Vec<f32> = (0..raw_bits).map(|i| {
            let bit = (coded[i / 8] >> (i % 8)) & 1;
            let sign = if bit == 0 { 1.0 } else { -1.0 };
            let noise = ((lfsr(&mut seed) >> 8) as f32 / 16_777_216.0 - 0.5) * 1.6;
            sign + noise
        }).collect();
        assert_eq!(conv_decode(&llr, capacity(8)).as_deref(), Some(&msg[..]),
            "soft Viterbi failed under noisy bit metrics");
    }

    #[test]
    fn convolutional_byte_interleaver_is_reversible() {
        let raw_bits = raw_capacity(8) * 8;
        let mut seed = 0x1357_9bdfu32;
        let src: Vec<u8> = (0..raw_capacity(8)).map(|_| (lfsr(&mut seed) >> 8) as u8).collect();
        let tx = interleave_256(&src);
        let channel: Vec<f32> = (0..raw_bits).map(|i| {
            if (tx[i / 8] >> (i % 8)) & 1 == 0 { 1.0 } else { -1.0 }
        }).collect();
        let back = deinterleave_256_llr(&channel);
        for i in 0..raw_bits {
            let want = if (src[i / 8] >> (i % 8)) & 1 == 0 { 1.0 } else { -1.0 };
            assert_eq!(back[i], want, "bit {i}");
        }
    }
}

// Android loads the receiver as a shared library.
#[cfg(target_os = "android")]
extern crate self as nbdigital;
#[cfg(target_os = "android")]
#[path = "bin/nbd-rx.rs"]
mod rx_app;
