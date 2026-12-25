use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui::{self, Align, Layout, Margin, RichText, Rounding, Stroke};
use nbdigital::{ui, *};
use std::{collections::{BTreeMap, VecDeque}, io::{ErrorKind, Read, Write}, net::TcpStream,
    sync::{atomic::{AtomicBool, Ordering::Relaxed}, mpsc, Arc, Mutex}, thread, time::{Duration, Instant}};

#[derive(Clone, Copy, PartialEq)]
struct Ctl { freq: u32, rate: u32, gain: u32, agc: bool, rtl_agc: bool, sw_db: f32, sw_agc: bool,
    volume: f32, mode: Mode }
struct State { labels: BTreeMap<u8, String>, selected: u8, audio: VecDeque<f32>, audio_rate: u32,
    video: Vec<u8>, picture: Option<Vec<u8>>, picture_rgb: Option<(u32, u32, Vec<u8>)>, status: String, error: String,
    last_good: Option<Instant>, level: f32, clip: f32, spectrum: Vec<f32>, snr: f32,
    audio_level: f32, bits: usize, actual_rate: u32, beacon: f32, cfo: f32,
    meta: Option<BeaconMeta>, video_desc: String, video_frames: u64, video_fps: f32, video_last: Option<Instant> }
impl Default for State {
    fn default() -> Self {
        State { labels: Default::default(), selected: 0, audio: Default::default(), audio_rate: 0,
            video: Default::default(), picture: None, picture_rgb: None, status: String::new(), error: String::new(),
            last_good: None, level: -120.0, clip: 0.0, spectrum: Vec::new(), snr: 0.0,
            audio_level: -60.0, bits: 0, actual_rate: 0, beacon: 0.0, cfo: 0.0, meta: None,
            video_desc: String::new(), video_frames: 0, video_fps: 0.0, video_last: None }
    }
}
impl State {
    fn cut(&mut self) {
        self.audio.clear(); self.video.clear(); self.picture = None; self.picture_rgb = None;
        self.last_good = None; self.audio_level = -60.0; self.status.clear();
        self.beacon = 0.0; self.cfo = 0.0; self.meta = None;
        self.video_desc.clear(); self.video_frames = 0; self.video_fps = 0.0; self.video_last = None;
    }
    fn cut_media(&mut self) {
        self.audio.clear(); self.video.clear(); self.picture = None; self.picture_rgb = None;
        self.audio_level = -60.0;
        self.video_desc.clear(); self.video_frames = 0; self.video_fps = 0.0; self.video_last = None;
    }
    fn mark_video(&mut self, desc: String) {
        let now = Instant::now();
        if self.video_desc != desc {
            self.video_desc = desc;
            self.video_frames = 0;
            self.video_fps = 0.0;
            self.video_last = None;
        }
        if let Some(t) = self.video_last {
            let dt = now.duration_since(t).as_secs_f32();
            if dt > 0.002 && dt < 2.0 {
                let f = 1.0 / dt;
                self.video_fps = if self.video_fps > 0.0 { self.video_fps * 0.8 + f * 0.2 } else { f };
            }
        }
        self.video_last = Some(now);
        self.video_frames += 1;
    }
}
type Shared = Arc<Mutex<State>>;
type Control = Arc<Mutex<Ctl>>;
type Tx = mpsc::SyncSender<(u32, u32, Vec<C>)>;

fn rtl(addr: &str, ctl: &Control, st: &Shared, stop: &AtomicBool, tx: &Tx) -> std::io::Result<()> {
    let mut t = TcpStream::connect(addr.trim())?;
    let mut head = [0u8; 12];
    t.read_exact(&mut head)?;
    if &head[..4] != b"RTL0" { return Err(std::io::Error::new(ErrorKind::InvalidData, "not an rtl_tcp server")); }
    t.set_read_timeout(Some(Duration::from_millis(100)))?;
    st.lock().unwrap().error.clear();
    let cmd = |t: &mut TcpStream, c: u8, v: u32| { let mut m = vec![c]; m.extend(v.to_be_bytes()); t.write_all(&m) };
    let (mut last, mut quiet) = (None::<Ctl>, Instant::now());
    let (mut b, mut pending) = ([0u8; 8192], Vec::new());
    while !stop.load(Relaxed) {
        let c = *ctl.lock().unwrap();
        if last != Some(c) {
            // only frequency/rate changes retune; mode/volume edits must not disturb the stream
            let rate_changed = last.map(|l| l.rate) != Some(c.rate);
            let freq_changed = last.map(|l| l.freq) != Some(c.freq);
            if rate_changed {
                cmd(&mut t, 2, c.rate)?;
                pending.clear();
            }
            if freq_changed { cmd(&mut t, 1, c.freq)?; }
            if rate_changed || freq_changed {
                quiet = Instant::now() + Duration::from_millis(if rate_changed { 350 } else { 300 });
            }
            if last.map(|l| (l.agc, l.gain, l.rtl_agc)) != Some((c.agc, c.gain, c.rtl_agc)) {
                cmd(&mut t, 3, (!c.agc) as u32)?;
                if !c.agc { cmd(&mut t, 4, c.gain)?; }
                cmd(&mut t, 8, c.rtl_agc as u32)?;
            }
            last = Some(c);
        }
        match t.read(&mut b) {
            Ok(0) => return Err(std::io::Error::new(ErrorKind::UnexpectedEof, "connection lost")),
            Ok(n) => pending.extend_from_slice(&b[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e),
        }
        let even = pending.len() & !1;
        let v: Vec<C> = pending.drain(..even).collect::<Vec<u8>>().chunks(2)
            .map(|p| C::new((p[0] as f32 - 127.5) / 127.5, (p[1] as f32 - 127.5) / 127.5)).collect();
        if Instant::now() > quiet && tx.send((c.freq, c.rate, v)).is_err() { break; }
    }
    Ok(())
}

fn source(kind: usize, addr: String, file: String, rate: u32, ctl: Control, st: Shared, stop: Arc<AtomicBool>, tx: Tx) -> Result<(), String> {
    let e = |e: &dyn std::fmt::Display| e.to_string();
    st.lock().unwrap().actual_rate = rate;
    match kind {
        0 => while !stop.load(Relaxed) {
            if let Err(x) = rtl(&addr, &ctl, &st, &stop, &tx) {
                st.lock().unwrap().error = format!("{x}, reconnecting...");
                thread::sleep(Duration::from_secs(1));
            }
        },
        1 => {
            let dev = cpal::default_host().default_input_device().ok_or("no sound input")?;
            let cfg = cpal::StreamConfig { channels: 2, sample_rate: cpal::SampleRate(rate), buffer_size: cpal::BufferSize::Default };
            let s = dev.build_input_stream(&cfg, move |d: &[f32], _: &cpal::InputCallbackInfo| {
                let f = ctl.lock().unwrap().freq;
                let _ = tx.try_send((f, rate, d.chunks_exact(2).map(|p| C::new(p[0], p[1])).collect()));
            }, |e| eprintln!("{e}"), None).map_err(|x| e(&x))?;
            s.play().map_err(|x| e(&x))?;
            while !stop.load(Relaxed) { thread::sleep(Duration::from_millis(100)); }
            // keep the stream alive until stopped
            drop(s);
        }
        _ => {
            let mut r = hound::WavReader::open(&file).map_err(|x| e(&x))?;
            let sp = r.spec();
            if sp.channels != 2 || sp.bits_per_sample != 16 { return Err("need a 16-bit stereo I/Q WAV".into()); }
            st.lock().unwrap().actual_rate = sp.sample_rate;
            let mut it = r.samples::<i16>().filter_map(Result::ok).map(|x| x as f32 / 32768.0);
            while !stop.load(Relaxed) {
                let v: Vec<C> = std::iter::from_fn(|| Some(C::new(it.next()?, it.next()?))).take(4096).collect();
                if v.is_empty() { break; }
                thread::sleep(Duration::from_secs_f64(v.len() as f64 / sp.sample_rate as f64));
                let f = ctl.lock().unwrap().freq;
                if tx.send((f, sp.sample_rate, v)).is_err() { break; }
            }
            let f = ctl.lock().unwrap().freq;
            let _ = tx.send((f, sp.sample_rate, vec![C::new(0.0, 0.0); FRAME + 1024]));
        }
    }
    Ok(())
}

fn decode(rx: mpsc::Receiver<(u32, u32, Vec<C>)>, ctl: Control, st: Shared) {
    let (mut r, mut tag, mut auto) = (Receiver::default(), (0u32, 0u32), 1.0f32);
    let (mut hist, mut spec) = (VecDeque::<C>::with_capacity(2048), Vec::<f32>::new());
    let mut last_spec = Instant::now() - Duration::from_secs(1);
    for (freq, rate, mut samples) in rx {
        let c = *ctl.lock().unwrap();
        if freq != c.freq || rate != c.rate || samples.is_empty() { continue; }
        if (freq, rate) != tag {
            r = Receiver::default(); tag = (freq, rate); auto = 1.0; hist.clear(); spec.clear();
        }
        let n = samples.len() as f32;
        let rms = (samples.iter().map(|v| v.norm_sqr()).sum::<f32>() / n).sqrt();
        let clip = samples.iter().filter(|v| v.re.abs() > 0.99 || v.im.abs() > 0.99).count() as f32 / n;
        // Software gain / AGC (target RMS 0.25). Slew-limit and ramp the gain
        // across the whole chunk so there is never a step change inside an OFDM
        // symbol; pilot-based per-symbol normalization then removes any residual
        // frame-to-frame level change, which keeps 16/64/256 QAM decoding.
        let g0 = if c.sw_agc { auto } else { 10f32.powf(c.sw_db / 20.0) };
        if c.sw_agc && rms > 1e-4 {
            let target = (0.25 / rms).clamp(0.01, 100.0);
            let want = auto + 0.25 * (target - auto);
            let step = (want - auto).clamp(-0.10 * auto, 0.10 * auto);
            auto = (auto + step).max(0.01);
        }
        let g1 = if c.sw_agc { auto } else { g0 };
        let n = samples.len().max(1);
        for (i, v) in samples.iter_mut().enumerate() {
            *v *= g0 + (g1 - g0) * (i as f32 / n as f32);
        }
        // live spectrum from the actual stream in use (after gain, throttled)
        hist.extend(samples.iter().copied());
        while hist.len() > 2048 { let d = hist.len() - 2048; hist.drain(..d); }
        let mut new_spec = None;
        if hist.len() == 2048 && last_spec.elapsed() >= Duration::from_millis(55) {
            let hv: Vec<C> = hist.iter().copied().collect();
            let sp = spectrum_db(&hv, 2048);
            if spec.len() != sp.len() { spec = sp; } else {
                for (a, b) in spec.iter_mut().zip(sp) { *a = 0.72 * *a + 0.28 * b; }
            }
            last_spec = Instant::now();
            new_spec = Some(spec.clone());
        }
        let blocks = r.push(&samples);
        let mut s = st.lock().unwrap();
        // retuned while decoding: throw the result away
        let now_ctl = *ctl.lock().unwrap();
        if now_ctl.freq != freq || now_ctl.rate != rate { continue; }
        s.actual_rate = rate;
        s.level = 20.0 * rms.max(1e-6).log10();
        s.clip = clip * 100.0;
        if let Some(sp) = new_spec {
            s.snr = snr_estimate(&sp);
            s.spectrum = sp;
        }
        for block in blocks {
            s.last_good = Some(Instant::now());
            let mut p = &block[..];
            while p.len() >= 4 {
                let (id, kind, len) = (p[0], p[1], u16::from_le_bytes([p[2], p[3]]) as usize);
                if p.len() < 4 + len { break; }
                let d = &p[4..4 + len];
                p = &p[4 + len..];
                match kind {
                    LABEL if c.mode.accepts_audio(id) => { s.labels.insert(id, String::from_utf8_lossy(d).into()); }
                    AUDIO if c.mode.accepts_audio(id) && id == s.selected && len >= 4 => {
                        s.audio_rate = d[0] as u32 * 1000;
                        let (mut pred, mut idx) = (i16::from_le_bytes([d[1], d[2]]) as i32, d[3].min(88) as i32);
                        let (mut sq, mut cnt) = (0.0f32, 0usize);
                        for &b in &d[4..] {
                            for code in [b & 15, b >> 4] {
                                let x = adpcm(code, &mut pred, &mut idx);
                                let f = x as f32 / 32768.0;
                                sq += f * f; cnt += 1;
                                s.audio.push_back(f);
                            }
                        }
                        if cnt > 0 {
                            let db = (10.0 * (sq / cnt as f32).max(1e-9).log10()).clamp(-60.0, 0.0);
                            s.audio_level = 0.75 * s.audio_level + 0.25 * db;
                        }
                        while s.audio.len() > s.audio_rate as usize * 2 { s.audio.pop_front(); }
                    }
                    VIDEO if c.mode.video() => {
                        s.video.extend_from_slice(d);
                        loop {
                            // raw RGB frame: "NBRV" + w(u16) + h(u16) + fmt u8 + pad u8 + pixels
                            if s.video.starts_with(b"NBRV") {
                                if s.video.len() < 10 { break; }
                                let w = u16::from_le_bytes([s.video[4], s.video[5]]) as usize;
                                let h = u16::from_le_bytes([s.video[6], s.video[7]]) as usize;
                                let fmt = s.video[8];
                                let bpp = match fmt { 0 => 1usize, 1 => 2, 2 => 3, _ => 0 };
                                let len = w.checked_mul(h).and_then(|v| v.checked_mul(bpp)).unwrap_or(0);
                                if bpp == 0 || w == 0 || h == 0 || w > 1024 || h > 768 || len == 0 {
                                    s.video.drain(..4);
                                    continue;
                                }
                                if s.video.len() < 10 + len { break; }
                                let px = &s.video[10..10 + len];
                                let mut rgb = Vec::with_capacity(w * h * 3);
                                if fmt == 0 {
                                    for &p in px {
                                        let (r, g, b) = ((p >> 5) & 7, (p >> 2) & 7, p & 3);
                                        rgb.extend([(r * 255 / 7) as u8, (g * 255 / 7) as u8, (b * 255 / 3) as u8]);
                                    }
                                } else if fmt == 1 {
                                    for p in px.chunks_exact(2) {
                                        let v = u16::from_le_bytes([p[0], p[1]]);
                                        let (r, g, b) = (((v >> 11) & 31) as u8, ((v >> 5) & 63) as u8, (v & 31) as u8);
                                        rgb.extend([(r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2)]);
                                    }
                                } else {
                                    // sRGB / RGB888, already in display order.
                                    rgb.extend_from_slice(px);
                                }
                                s.picture_rgb = Some((w as u32, h as u32, rgb));
                                let name = match fmt { 0 => "RGB332", 1 => "RGB565", _ => "sRGB888" };
                                s.mark_video(format!("{w}×{h} {name}"));
                                s.video.drain(..10 + len);
                                continue;
                            }
                            // find next raw frame start or JPEG start-of-image
                            let magic = s.video.windows(4).position(|w| w == b"NBRV");
                            let soi = s.video.windows(2).position(|w| w == [0xFF, 0xD8]);
                            match (magic, soi) {
                                (Some(m), Some(j)) => {
                                    let d = if m <= j { m } else { j };
                                    if d > 0 { s.video.drain(..d); continue; }
                                }
                                (Some(m), None) => { if m > 0 { s.video.drain(..m); continue; } }
                                (None, Some(j)) => { if j > 0 { s.video.drain(..j); } }
                                (None, None) => {
                                    if s.video.len() > 3 { let keep = s.video.len() - 3; s.video.drain(..keep); }
                                    break;
                                }
                            }
                            if s.video.starts_with(b"NBRV") { continue; }
                            if s.video.starts_with(&[0xFF, 0xD8]) {
                                if let Some(end) = s.video.windows(2).position(|w| w == [0xFF, 0xD9]) {
                                    let j: Vec<u8> = s.video.drain(..end + 2).collect();
                                    s.picture = Some(j);
                                    s.mark_video("MJPEG".into());
                                    continue;
                                }
                                break;
                            }
                            break;
                        }
                        if s.video.len() > 200_000 { s.video.clear(); }
                    }
                    _ => {}
                }
            }
            if !s.labels.contains_key(&s.selected) { if let Some(&id) = s.labels.keys().next() { s.selected = id; } }
        }
        s.bits = r.bits;
        s.beacon = r.beacon;
        s.cfo = r.cfo;
        s.meta = if r.beacon >= BEACON_LOCK { r.meta } else { None };
        s.status = format!("{} good / {} bad", r.good, r.bad);
    }
}

/// Jitter-buffered audio resampler for the soundcard callback.
/// Holds back playback until ~150 ms is queued so network/frame jitter and a
/// dropped frame do not immediately empty the queue, and nudges the playback
/// rate slightly when the queue drifts away from that target.
#[derive(Default)]
struct AudioPlay { prev: f32, cur: f32, phase: f64, primed: bool, rate: u32 }
impl AudioPlay {
    const TARGET_SECS: f64 = 0.15;
    fn fill(&mut self, q: &mut VecDeque<f32>, audio_rate: u32, out_rate: f64,
            buf: &mut [f32], channels: usize, vol: f32) {
        if self.rate != audio_rate {
            self.rate = audio_rate;
            self.primed = false;
            self.prev = 0.0; self.cur = 0.0; self.phase = 0.0;
        }
        if audio_rate == 0 || out_rate <= 0.0 {
            buf.fill(0.0);
            return;
        }
        let target = audio_rate as f64 * Self::TARGET_SECS;
        let mut step = audio_rate as f64 / out_rate;
        let len = q.len() as f64;
        if len > target * 1.6 { step *= 1.005; }
        else if len < target * 0.6 { step *= 0.995; }
        for f in buf.chunks_mut(channels) {
            if !self.primed {
                if q.len() as f64 >= target {
                    self.primed = true;
                    self.phase = 0.0;
                    self.prev = 0.0;
                    self.cur = q.pop_front().unwrap_or(0.0);
                } else {
                    f.fill(0.0);
                    continue;
                }
            }
            while self.phase >= 1.0 {
                match q.pop_front() {
                    Some(x) => { self.prev = self.cur; self.cur = x; self.phase -= 1.0; }
                    None => {
                        self.primed = false;
                        self.prev = 0.0; self.cur = 0.0; self.phase = 0.0;
                        break;
                    }
                }
            }
            if !self.primed {
                f.fill(0.0);
                continue;
            }
            let v = self.prev + (self.cur - self.prev) * self.phase as f32;
            f.fill(v * vol);
            self.phase += step;
        }
    }
}

fn speaker(ctl: Control, st: Shared) -> Option<cpal::Stream> {
    let dev = cpal::default_host().default_output_device()?;
    let cfg: cpal::StreamConfig = dev.default_output_config().ok()?.into();
    let (ch, out) = (cfg.channels as usize, cfg.sample_rate.0 as f64);
    let mut play = AudioPlay::default();
    let s = dev.build_output_stream(&cfg, move |d: &mut [f32], _: &cpal::OutputCallbackInfo| {
        let vol = ctl.lock().unwrap().volume;
        let mut s = st.lock().unwrap();
        let rate = s.audio_rate;
        play.fill(&mut s.audio, rate, out, d, ch, vol);
    }, |e| eprintln!("{e}"), None).ok()?;
    s.play().ok()?;
    Some(s)
}

fn fmt_hz(hz: u32) -> String {
    if hz >= 1_000_000 { format!("{:.3} MHz", hz as f64 / 1e6) } else { format!("{} kHz", hz / 1000) }
}

const PER_BANK: usize = 10;
/// Common NBD TX sample rates tried on each scanned channel when the current
/// rate does not lock. The current/configured rate and rates remembered from
/// already-found muxes are tried first.
const SCAN_RATES: &[u32] = &[200_000, 250_000, 128_000, 150_000, 192_000, 256_000, 100_000, 300_000];

#[derive(Clone)]
struct Found { ch: usize, name: String, rate: u32 }
#[derive(Clone)]
struct ScanState { range: (usize, usize), ch: usize, rates: Vec<u32>, ri: usize, since: Instant }

struct App { kind: usize, addr: String, file: String, rate: u32, ctl: Control, st: Shared,
    stop: Option<Arc<AtomicBool>>, scan: Option<ScanState>, scan_start_ch: usize,
    scan_start_rate: u32, scan_base_rate: u32, bank: usize, found: Vec<Found>,
    tex: Option<egui::TextureHandle>, _speaker: Option<cpal::Stream> }
fn ch_of_freq(hz: u32) -> Option<usize> { (0..CHANNELS).find(|&i| channel(i) == hz) }
impl App {
    fn tune(&mut self, hz: u32) {
        self.ctl.lock().unwrap().freq = hz;
        let mut s = self.st.lock().unwrap();
        s.cut();
        s.labels.clear();
        s.selected = 0;
        s.spectrum.clear();
        s.snr = 0.0;
        drop(s);
        self.tex = None;
    }
    fn tune_to(&mut self, ch: usize, rate: u32) {
        {
            let mut c = self.ctl.lock().unwrap();
            c.freq = channel(ch);
            c.rate = rate;
        }
        self.rate = rate;
        self.tune(channel(ch));
    }
    fn matched_rate(&self, ch: usize) -> Option<u32> {
        self.found.iter().find(|f| f.ch == ch).map(|f| f.rate)
    }
    fn rate_candidates(&self, ch: usize) -> Vec<u32> {
        let mut v = Vec::new();
        if let Some(r) = self.matched_rate(ch) { v.push(r); }
        if !v.contains(&self.scan_base_rate) { v.push(self.scan_base_rate); }
        for f in &self.found { if !v.contains(&f.rate) { v.push(f.rate); } }
        for &r in SCAN_RATES { if !v.contains(&r) { v.push(r); } }
        v
    }
    fn start(&mut self) {
        let stop: Arc<AtomicBool> = Default::default();
        self.stop = Some(stop.clone());
        self.ctl.lock().unwrap().rate = self.rate;
        self.st = Default::default();
        self.st.lock().unwrap().actual_rate = self.rate;
        self.tex = None;
        self._speaker = speaker(self.ctl.clone(), self.st.clone());
        let (tx, rx) = mpsc::sync_channel(64);
        let (k, a, f, r, c, st) = (self.kind, self.addr.clone(), self.file.clone(), self.rate, self.ctl.clone(), self.st.clone());
        thread::spawn(move || { let err = st.clone(); if let Err(e) = source(k, a, f, r, c, st, stop, tx) { err.lock().unwrap().error = e; } });
        let (c, st) = (self.ctl.clone(), self.st.clone());
        thread::spawn(move || decode(rx, c, st));
    }
    fn halt(&mut self) {
        if let Some(s) = self.stop.take() { s.store(true, Relaxed); }
        self.scan = None;
        self._speaker = None;
    }
    fn start_scan(&mut self, range: (usize, usize), c: &mut Ctl) {
        if self.stop.is_none() || range.0 >= range.1 { return; }
        let cur = ch_of_freq(c.freq).unwrap_or(range.0);
        self.scan_start_ch = cur;
        self.scan_start_rate = c.rate.max(1);
        self.scan_base_rate = c.rate.max(1);
        let rates = self.rate_candidates(range.0);
        let rate = rates[0];
        self.scan = Some(ScanState { range, ch: range.0, rates, ri: 0, since: Instant::now() });
        self.bank = range.0 / PER_BANK;
        c.freq = channel(range.0);
        c.rate = rate;
        self.rate = rate;
    }
    fn scan_step(&mut self) {
        let Some(scan) = self.scan.clone() else { return };
        let dwell = (4.0 * FRAME as f32 / self.rate.max(1) as f32 + 0.45).max(0.55);
        if scan.since.elapsed().as_secs_f32() < dwell { return; }
        let got = {
            let s = self.st.lock().unwrap();
            s.last_good.is_some().then(|| s.labels.values().next().cloned().unwrap_or_default())
        };
        let hit = got.is_some();
        if let Some(name) = got {
            let rate = self.rate;
            if let Some(f) = self.found.iter_mut().find(|f| f.ch == scan.ch) { f.name = name; f.rate = rate; }
            else { self.found.push(Found { ch: scan.ch, name, rate }); }
            self.found.sort_by_key(|f| f.ch);
        }
        if hit || scan.ri + 1 >= scan.rates.len() {
            if scan.ch + 1 < scan.range.1 {
                let next = scan.ch + 1;
                let rates = self.rate_candidates(next);
                let rate = rates[0];
                self.scan = Some(ScanState { range: scan.range, ch: next, rates, ri: 0, since: Instant::now() });
                self.tune_to(next, rate);
            } else {
                self.scan = None;
                let (start, end) = scan.range;
                let dest = self.found.iter().filter(|f| start <= f.ch && f.ch < end)
                    .min_by_key(|f| f.ch).map(|f| (f.ch, f.rate));
                let (ch, rate) = dest.unwrap_or((self.scan_start_ch, self.scan_start_rate));
                self.bank = ch / PER_BANK;
                self.tune_to(ch, rate);
            }
        } else {
            let ri = scan.ri + 1;
            let rate = scan.rates[ri];
            self.scan = Some(ScanState { range: scan.range, ch: scan.ch, rates: scan.rates, ri, since: Instant::now() });
            self.tune_to(scan.ch, rate);
        }
    }

    fn side_ui(&mut self, ui: &mut egui::Ui, running: bool) {
        let mut c = *self.ctl.lock().unwrap();
        let (before_freq, before_mode, before_rate) = (c.freq, c.mode, c.rate);

        ui::card_titled(ui, "Source", |ui| {
            ui.add_enabled_ui(!running, |ui| {
                ui::segmented(ui, &mut self.kind, &[(0, "RTL-TCP"), (1, "Sound card"), (2, "WAV file")]);
                ui.add_space(2.0);
                match self.kind {
                    0 => {
                        ui.add(egui::TextEdit::singleline(&mut self.addr)
                            .hint_text("host:port").desired_width(f32::INFINITY));
                        if cfg!(target_os = "android") {
                            for row in ["12345", "67890", ".:<"] {
                                ui.horizontal(|ui| for ch in row.chars() {
                                    let label = if ch == '<' { "DEL".to_string() } else { ch.to_string() };
                                    if ui.add_sized([52.0, 36.0], egui::Button::new(label)).clicked() {
                                        if ch == '<' { self.addr.pop(); } else { self.addr.push(ch); }
                                    }
                                });
                            }
                        }
                    }
                    1 => {
                        ui.label(RichText::new("Stereo input: I on left, Q on right.")
                            .font(ui::prop(11.0)).color(ui::MUTED));
                    }
                    _ => {
                        ui.add(egui::TextEdit::singleline(&mut self.file)
                            .hint_text("I/Q WAV path").desired_width(f32::INFINITY));
                    }
                }
            });
            if self.kind != 2 {
                ui.add_space(2.0);
                ui::metric(ui, "Sample rate", &format!("{} Hz", self.rate), ui::TEXT);
                // RTL-TCP can change sample rate live (used by per-mux rate matching).
                ui.add_enabled_ui(!running || self.kind == 0, |ui| {
                    ui.add(egui::Slider::new(&mut self.rate, 8_000..=2_400_000).logarithmic(true));
                });
                ui.label(RichText::new("OFDM occupies 78% of the sample rate (match TX).")
                    .font(ui::prop(10.5)).color(ui::MUTED));
            } else {
                ui.label(RichText::new("Sample rate is read from the WAV file.")
                    .font(ui::prop(10.5)).color(ui::MUTED));
            }
            c.rate = self.rate;
            ui.add_space(6.0);
            let (text, col) = if running { ("■  Stop receiver", ui::RED) } else { ("▶  Start receiver", ui::ACCENT) };
            let btn = egui::Button::new(RichText::new(text).font(ui::prop(13.0)).color(ui::BG).strong())
                .fill(col).stroke(Stroke::NONE).rounding(Rounding::same(9.0))
                .min_size(egui::vec2(ui.available_width(), 36.0));
            if ui.add(btn).clicked() {
                if running { self.halt(); } else { self.start(); }
            }
            let err = self.st.lock().unwrap().error.clone();
            if !err.is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new(err).font(ui::prop(11.5)).color(ui::RED));
            }
        });
        ui.add_space(10.0);

        ui::card_titled(ui, "Mode", |ui| {
            let mut m = c.mode;
            if ui::segmented(ui, &mut m, &[(Mode::Radio, "Radio"), (Mode::Tv, "TV"), (Mode::Both, "Radio + TV")]) {
                c.mode = m;
            }
            let help = match c.mode {
                Mode::Radio => "Audio services only — video packets are ignored.",
                Mode::Tv => "Video + the video's audio track — radio channels are skipped.",
                Mode::Both => "Audio services, video and video audio together.",
            };
            ui.label(RichText::new(help).font(ui::prop(11.0)).color(ui::MUTED));
        });
        ui.add_space(10.0);

        if self.kind == 0 {
            ui::card_titled(ui, "Channels", |ui| {
                let banks = (CHANNELS + PER_BANK - 1) / PER_BANK;
                let mut bank = self.bank.min(banks.saturating_sub(1));
                ui.horizontal(|ui| {
                    if ui.add_enabled(bank > 0, egui::Button::new("‹").min_size(egui::vec2(30.0, 26.0))).clicked() { bank -= 1; }
                    let first = bank * PER_BANK + 1;
                    let last = ((bank + 1) * PER_BANK).min(CHANNELS);
                    ui.label(RichText::new(format!("Bank {} / {}", bank + 1, banks)).font(ui::mono(11.5)).color(ui::TEXT).strong());
                    ui.label(RichText::new(format!("NBD{}–NBD{} · 250 kHz spacing", first, last)).font(ui::prop(10.0)).color(ui::MUTED));
                    if ui.add_enabled(bank + 1 < banks, egui::Button::new("›").min_size(egui::vec2(30.0, 26.0))).clicked() { bank += 1; }
                });
                if bank != self.bank { self.bank = bank; }

                let start = self.bank * PER_BANK;
                let end = (start + PER_BANK).min(CHANNELS);
                let gap = 6.0f32;
                let w = ((ui.available_width() - gap * 4.0) / 5.0).max(38.0);
                let mut clicked: Option<usize> = None;
                for row in 0..2 {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for col in 0..5 {
                            let i = start + row * 5 + col;
                            if i >= end { break; }
                            let active = c.freq == channel(i);
                            let found = self.found.iter().any(|f| f.ch == i);
                            let r = ui::channel_chip(ui, &format!("NBD{}", i + 1), active, found, w);
                            if r.on_hover_text(format!("{} · {:.3} MHz", channel_name(i), channel(i) as f64 / 1e6)).clicked() {
                                clicked = Some(i);
                            }
                        }
                    });
                }
                if let Some(i) = clicked {
                    self.bank = i / PER_BANK;
                    self.scan = None;
                    c.freq = channel(i);
                    if let Some(r) = self.matched_rate(i) { c.rate = r; self.rate = r; }
                }

                // prev / next + current channel
                let cur = (0..CHANNELS).find(|&i| channel(i) == c.freq);
                ui.horizontal(|ui| {
                    if ui.add_enabled(cur.is_some_and(|i| i > 0), egui::Button::new("◀ Prev")).clicked() {
                        if let Some(i) = cur { if i > 0 {
                            let n = i - 1;
                            self.bank = n / PER_BANK; self.scan = None; c.freq = channel(n);
                            if let Some(r) = self.matched_rate(n) { c.rate = r; self.rate = r; }
                        } }
                    }
                    if ui.add_enabled(cur.is_some_and(|i| i + 1 < CHANNELS), egui::Button::new("Next ▶")).clicked() {
                        if let Some(i) = cur { if i + 1 < CHANNELS {
                            let n = i + 1;
                            self.bank = n / PER_BANK; self.scan = None; c.freq = channel(n);
                            if let Some(r) = self.matched_rate(n) { c.rate = r; self.rate = r; }
                        } }
                    }
                    ui.label(RichText::new(match cur {
                        Some(i) => format!("{} tuned", channel_name(i)),
                        None => "Manual tuning".into(),
                    }).font(ui::prop(11.0)).color(ui::MUTED));
                });

                // direct tuner frequency
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Tuner").font(ui::prop(11.5)).color(ui::MUTED));
                    let mut mhz = c.freq as f64 / 1e6;
                    if ui.add(egui::DragValue::new(&mut mhz).speed(0.005)
                        .clamp_range(24.0..=1766.0).fixed_decimals(3).suffix(" MHz")).changed() {
                        c.freq = (mhz * 1e6).round() as u32;
                        self.scan = None;
                        if let Some(r) = ch_of_freq(c.freq).and_then(|i| self.matched_rate(i)) {
                            c.rate = r; self.rate = r;
                        }
                    }
                });

                // scan controls
                let scanning = self.scan.clone();
                ui.horizontal_wrapped(|ui| {
                    if let Some(scan) = scanning {
                        let stop_btn = egui::Button::new(RichText::new("■ Stop scan").font(ui::prop(12.0)).color(ui::BG).strong())
                            .fill(ui::AMBER).stroke(Stroke::NONE).rounding(Rounding::same(8.0));
                        if ui.add(stop_btn).clicked() { self.scan = None; }
                        ui.label(RichText::new(format!("{} / {} · rate {}/{} · {} kHz",
                            channel_name(scan.ch), channel_name(scan.range.1 - 1),
                            scan.ri + 1, scan.rates.len(), self.rate / 1000))
                            .font(ui::mono(10.5)).color(ui::AMBER));
                    } else {
                        // Default scan action is Bank 1 (NBD1–NBD10) with per-mux rate matching.
                        let bank1 = egui::Button::new(format!("Scan Bank 1 ({})", PER_BANK.min(CHANNELS)))
                            .rounding(Rounding::same(8.0));
                        if ui.add_enabled(running, bank1).clicked() {
                            self.start_scan((0, PER_BANK.min(CHANNELS)), &mut c);
                        }
                        if self.bank != 0 {
                            let bank_btn = egui::Button::new(format!("Scan bank ({})", self.bank + 1))
                                .rounding(Rounding::same(8.0));
                            if ui.add_enabled(running, bank_btn).clicked() {
                                let s = self.bank * PER_BANK;
                                self.start_scan((s, (s + PER_BANK).min(CHANNELS)), &mut c);
                            }
                        }
                        let all_btn = egui::Button::new(format!("Scan all {}", CHANNELS)).rounding(Rounding::same(8.0));
                        if ui.add_enabled(running, all_btn).clicked() { self.start_scan((0, CHANNELS), &mut c); }
                    }
                });
                if !running && self.scan.is_none() {
                    ui.label(RichText::new("Start the receiver to scan channels. Bank 1 scan tries common TX sample rates per mux.")
                        .font(ui::prop(10.5)).color(ui::MUTED));
                }

                if !self.found.is_empty() {
                    ui.add_space(2.0);
                    ui.label(RichText::new("FOUND STATIONS").font(ui::prop(9.5)).color(ui::MUTED).strong());
                    let found = self.found.clone();
                    ui.horizontal_wrapped(|ui| {
                        for f in &found {
                            if f.ch >= CHANNELS { continue; }
                            let active = c.freq == channel(f.ch);
                            let base = if f.name.is_empty() { channel_name(f.ch) } else { format!("{}  {}", channel_name(f.ch), f.name) };
                            let label = format!("{base} · {}k", f.rate / 1000);
                            let btn = egui::Button::new(RichText::new(label).font(ui::prop(11.0)).color(if active { ui::BG } else { ui::TEXT }))
                                .fill(if active { ui::ACCENT } else { ui::PANEL_HI })
                                .stroke(Stroke::new(1.0_f32, ui::BORDER)).rounding(Rounding::same(7.0));
                            if ui.add(btn).clicked() {
                                self.bank = f.ch / PER_BANK;
                                self.scan = None;
                                c.freq = channel(f.ch);
                                c.rate = f.rate;
                                self.rate = f.rate;
                            }
                        }
                    });
                }
            });
            ui.add_space(10.0);

            ui::card_titled(ui, "Tuner", |ui| {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut c.agc, "Tuner AGC");
                    ui.checkbox(&mut c.rtl_agc, "RTL AGC");
                });
                let mut db = c.gain as f32 / 10.0;
                if ui.add_enabled(!c.agc, egui::Slider::new(&mut db, 0.0..=49.6).text("gain dB")).changed() {
                    c.gain = (db * 10.0).round() as u32;
                }
            });
            ui.add_space(10.0);
        }

        ui::card_titled(ui, "Audio & gain", |ui| {
            ui.checkbox(&mut c.sw_agc, "Software AGC");
            ui.add_enabled_ui(!c.sw_agc, |ui| {
                ui.add(egui::Slider::new(&mut c.sw_db, -20.0..=40.0).text("software gain dB"));
            });
            ui.add(egui::Slider::new(&mut c.volume, 0.0..=1.5).text("volume"));
        });

        *self.ctl.lock().unwrap() = c;
        self.rate = c.rate;
        if c.mode != before_mode {
            let mut s = self.st.lock().unwrap();
            s.cut_media();
            s.labels.clear();
            s.selected = 0;
            if !c.mode.video() { self.tex = None; }
        }
        if c.freq != before_freq || c.rate != before_rate { self.tune(c.freq); }
    }

    fn update_app(&mut self, ctx: &egui::Context) {
        self.scan_step();
        let running = self.stop.is_some();
        let now_status = {
            let s = self.st.lock().unwrap();
            let rate = if s.actual_rate > 0 { s.actual_rate } else { self.rate };
            let limit = (4.0 * FRAME as f32 / rate.max(1) as f32).max(0.8);
            let locked = running && s.last_good.is_some_and(|t| t.elapsed().as_secs_f32() < limit);
            let beacon = running && s.beacon >= BEACON_LOCK;
            if !running { ("IDLE", ui::MUTED) }
            else if locked { ("LOCKED", ui::GREEN) }
            else if beacon { ("BEACON LOCK", ui::AMBER) }
            else if self.scan.is_some() { ("SCANNING", ui::AMBER) }
            else { ("NO SIGNAL", ui::RED) }
        };
        let source_desc = match self.kind {
            0 => format!("rtl_tcp · {}", self.addr),
            1 => "sound card input".into(),
            _ => format!("file · {}", self.file),
        };

        egui::TopBottomPanel::top("header")
            .frame(egui::Frame::none().fill(ui::BG).inner_margin(Margin { left: 16.0, right: 16.0, top: 10.0, bottom: 10.0 }))
            .show(ctx, |ui| {
                ui::header(ui, "NBDigital", "OFDM RECEIVER · CUSTOM SDR CONSOLE", |ui| {
                    ui::pill(ui, now_status.0, now_status.1);
                    ui.add_space(4.0);
                    ui.label(RichText::new(source_desc).font(ui::prop(11.0)).color(ui::MUTED));
                });
            });

        egui::SidePanel::left("controls")
            .resizable(false)
            .exact_width(360.0)
            .frame(egui::Frame::none().fill(ui::BG).inner_margin(Margin { left: 16.0, right: 8.0, top: 2.0, bottom: 14.0 }))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                    self.side_ui(ui, running);
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(ui::BG).inner_margin(Margin { left: 8.0, right: 16.0, top: 2.0, bottom: 14.0 }))
            .show(ctx, |ui| {
                let mode = self.ctl.lock().unwrap().mode;
                let mut clear_tex = false;
                let view = {
                    let mut s = self.st.lock().unwrap();
                    let rate = if s.actual_rate > 0 { s.actual_rate } else { self.rate };
                    let limit = (4.0 * FRAME as f32 / rate.max(1) as f32).max(0.8);
                    let locked = running && s.last_good.is_some_and(|t| t.elapsed().as_secs_f32() < limit);
                    let beacon = running && s.beacon >= BEACON_LOCK;
                    if !locked { s.audio.clear(); s.video.clear(); s.picture = None; s.picture_rgb = None; s.audio_level = -60.0; }
                    if !running { clear_tex = true; }
                    if !mode.video() { s.picture = None; s.picture_rgb = None; s.video.clear(); clear_tex = true; }
                    let picture = if mode.video() { s.picture.take() } else { None };
                    let picture_rgb = if mode.video() { s.picture_rgb.take() } else { None };
                    (locked, beacon, s.cfo, s.level, s.clip, s.snr, s.spectrum.clone(), rate, s.audio_level, s.bits,
                     s.status.clone(), s.labels.iter().map(|(k, v)| (*k, v.clone())).collect::<Vec<_>>(),
                     s.selected, picture, picture_rgb, s.meta)
                };
                let (locked, beacon, cfo, level, clip, snr, spectrum, srate, audio_level, bits, status, labels, selected, picture, picture_rgb, meta) = view;
                if clear_tex { self.tex = None; }
                if let Some((w, h, rgb)) = picture_rgb {
                    let cimg = egui::ColorImage::from_rgb([w as usize, h as usize], &rgb);
                    self.tex = Some(ctx.load_texture("video", cimg, egui::TextureOptions::NEAREST));
                } else if let Some(jpg) = picture {
                    if let Ok(img) = image::load_from_memory(&jpg) {
                        let img = img.to_rgb8();
                        let cimg = egui::ColorImage::from_rgb([img.width() as usize, img.height() as usize], img.as_raw());
                        self.tex = Some(ctx.load_texture("video", cimg, Default::default()));
                    }
                }

                egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                    // ---- spectrum ----
                    ui::card(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui::section_title(ui, "RF Spectrum");
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let (txt, col) = if spectrum.is_empty() { ("NO DATA", ui::MUTED) }
                                    else if running { ("AUTO-FIT · LIVE", ui::ACCENT) } else { ("AUTO-FIT", ui::MUTED) };
                                ui::pill(ui, txt, col);
                            });
                        });
                        ui::spectrum(ui, &spectrum, srate, 230.0);
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            let freq = self.ctl.lock().unwrap().freq;
                            ui.label(RichText::new(format!("CENTER {:.3} MHz", freq as f64 / 1e6))
                                .font(ui::mono(11.0)).color(ui::TEXT));
                            ui.label(RichText::new("·").color(ui::MUTED));
                            ui.label(RichText::new(format!("SAMPLE RATE {}", fmt_hz(srate)))
                                .font(ui::mono(11.0)).color(ui::MUTED));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(RichText::new(format!("OFDM band ≈ {}", fmt_hz((srate as f32 * 200.0 / 256.0) as u32)))
                                    .font(ui::prop(11.0)).color(ui::ACCENT_DIM));
                            });
                        });
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("BEACON {:.2} kHz", beacon_hz(srate) / 1000.0))
                                .font(ui::mono(11.0)).color(ui::TEXT));
                            ui::pill(ui, if beacon { "BEACON LOCK" } else if running { "SEARCHING" } else { "OFF" },
                                if beacon { ui::GREEN } else if running { ui::AMBER } else { ui::MUTED });
                            ui.label(RichText::new(format!("score {:.0}%", self.st.lock().unwrap().beacon * 100.0))
                                .font(ui::mono(10.5)).color(ui::MUTED));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(RichText::new(format!("CFO {:+.1} Hz", cfo * srate as f32))
                                    .font(ui::mono(11.0)).color(ui::MUTED));
                            });
                        });
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            let (txt, col) = if let Some(m) = meta {
                                (format!("BEACON HEADER · {} · {} · {} audio · {} video",
                                    m.modulation(), m.mode.label(), m.audio, m.video), ui::TEXT)
                            } else if beacon {
                                ("BEACON HEADER · decoding...".into(), ui::MUTED)
                            } else {
                                ("BEACON HEADER · —".into(), ui::MUTED)
                            };
                            ui.label(RichText::new(txt).font(ui::mono(11.0)).color(col));
                        });
                    });
                    ui.add_space(10.0);

                    // ---- status tiles ----
                    let status_col = if !running { ui::MUTED } else if locked { ui::GREEN }
                        else if beacon { ui::AMBER } else if self.scan.is_some() { ui::AMBER } else { ui::RED };
                    let status_txt = if !running { "IDLE" } else if locked { "LOCKED" }
                        else if beacon { "BEACON" } else if self.scan.is_some() { "SCANNING" } else { "NO SIGNAL" };
                    let status_sub = if locked { "beacon + frame sync" } else if beacon { "beacon found, waiting for frame" }
                        else if self.scan.is_some() { "searching channels" } else { "no beacon / frame sync" };
                    let snr_col = if snr > 15.0 { ui::GREEN } else if snr > 6.0 { ui::AMBER } else { ui::MUTED };
                    let lvl_col = if clip > 1.0 { ui::RED } else if level > -3.0 { ui::AMBER } else { ui::ACCENT };
                    let mod_txt = meta.map_or_else(|| constellation(bits), |m| m.modulation());
                    let cols = ui.columns(4, |cols| {
                        ui::stat_tile(&mut cols[0], "Status", status_txt, status_sub, status_col);
                        ui::stat_tile(&mut cols[1], "Signal", &if spectrum.is_empty() { "—".into() } else { format!("{snr:.1} dB") },
                            "estimated SNR", snr_col);
                        ui::stat_tile(&mut cols[2], "Input level", &format!("{level:.1} dBFS"),
                            &format!("{clip:.1}% clipped"), lvl_col);
                        ui::stat_tile(&mut cols[3], "Modulation", mod_txt,
                            if status.is_empty() { "waiting for frames" } else { &status },
                            if locked { ui::ACCENT } else { ui::MUTED });
                    });
                    let _ = cols;
                    ui.add_space(10.0);

                    // ---- video (TV / Both) ----
                    if mode.video() {
                        ui::card_titled(ui, "Video", |ui| {
                            if let Some(t) = &self.tex {
                                let sz = t.size_vec2();
                                let aspect = if sz.x > 0.0 { sz.y / sz.x } else { 0.75 };
                                let w = ui.available_width().min(720.0);
                                ui.add(egui::Image::new((t.id(), egui::vec2(w, w * aspect))));
                            } else {
                                ui::placeholder(ui, if running { "Waiting for video frames..." } else { "No video — receiver idle" }, 210.0);
                            }
                            let info = {
                                let s = self.st.lock().unwrap();
                                if s.video_desc.is_empty() { None }
                                else { Some((s.video_desc.clone(), s.video_fps, s.video_frames)) }
                            };
                            if let Some((desc, fps, frames)) = info {
                                ui.label(RichText::new(format!("STREAM {desc} · {fps:.1} fps · {frames} frames"))
                                    .font(ui::mono(10.5)).color(ui::ACCENT_DIM));
                            }
                        });
                        ui.add_space(10.0);
                    }

                    // ---- audio / station (all modes: radio channels or video soundtrack) ----
                    {
                        ui::card_titled(ui, if mode == Mode::Tv { "Video audio" } else { "Audio" }, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new("Station").font(ui::prop(11.5)).color(ui::MUTED));
                                if labels.is_empty() {
                                    ui.label(RichText::new("no station labels yet").font(ui::prop(11.5)).color(ui::MUTED));
                                }
                                for (id, name) in &labels {
                                    let sel = *id == selected;
                                    let btn = egui::Button::new(RichText::new(name).font(ui::prop(11.5))
                                        .color(if sel { ui::BG } else { ui::TEXT }).strong())
                                        .fill(if sel { ui::ACCENT } else { ui::PANEL_HI })
                                        .stroke(Stroke::new(1.0_f32, ui::BORDER)).rounding(Rounding::same(7.0));
                                    if ui.add(btn).clicked() {
                                        let mut s = self.st.lock().unwrap();
                                        s.selected = *id;
                                        s.audio.clear();
                                        s.audio_level = -60.0;
                                    }
                                }
                            });
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Output").font(ui::prop(11.5)).color(ui::MUTED));
                                ui::level_meter(ui, audio_level, 0.0, 10.0);
                            });
                        });
                    }
                });
            });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.update_app(ctx);
        ctx.request_repaint_after(Duration::from_millis(40));
    }
}

fn new_app(ctl: Ctl) -> App {
    let (freq, rate) = (ctl.freq, ctl.rate);
    let bank = ch_of_freq(freq).map_or(0, |i| i / PER_BANK);
    App { kind: 0, addr: "127.0.0.1:1234".into(), file: "nbd.wav".into(),
        rate, ctl: Arc::new(Mutex::new(ctl)), st: Default::default(), stop: None,
        scan: None, scan_start_ch: 0, scan_start_rate: rate, scan_base_rate: rate,
        bank, found: Vec::new(), tex: None, _speaker: None }
}

#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(droid: winit::platform::android::activity::AndroidApp) {
    use winit::platform::android::EventLoopBuilderExtAndroid;
    let app = new_app(Ctl { freq: channel(0), rate: 200_000, gain: 200, agc: false,
        rtl_agc: false, sw_db: 0.0, sw_agc: false, volume: 0.8, mode: Mode::Both });
    let options = eframe::NativeOptions {
        event_loop_builder: Some(Box::new(move |b| { b.with_android_app(droid); })),
        ..Default::default()
    };
    let _ = eframe::run_native("NBDigital RX", options, Box::new(|cc| {
        ui::install(&cc.egui_ctx);
        cc.egui_ctx.set_zoom_factor(0.85);
        Box::new(app)
    }));
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let arg = |n: &str| args.iter().position(|a| a == n).and_then(|i| args.get(i + 1)).cloned();
    let freq = arg("--freq").and_then(|f| f.parse::<f64>().ok()).map_or(channel(0), |f| (f * 1e6).round() as u32);
    // Manual fixed tuner gain by default: hardware AGC swings the level between
    // the training symbol and the data symbols, which QPSK survives but higher
    // QAM constellations cannot without pilot amplitude tracking.
    let rate = arg("--rate").and_then(|r| r.parse().ok()).unwrap_or(200_000);
    let ctl = Ctl { freq, rate, gain: 200, agc: false, rtl_agc: false, sw_db: 0.0, sw_agc: false, volume: 0.8, mode: Mode::Both };
    let mut app = new_app(ctl);
    if let Some(a) = arg("--rtl-tcp") { app.addr = a; app.start(); }
    else if let Some(f) = arg("--file") { app.kind = 2; app.file = f; app.start(); }
    else if args.iter().any(|a| a == "--soundcard") { app.kind = 1; app.start(); }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 820.0])
            .with_min_inner_size([920.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native("NBDigital RX", options, Box::new(|cc| {
        ui::install(&cc.egui_ctx);
        Box::new(app)
    }))
}


#[cfg(test)]
mod tests {
    use super::*;

    fn test_app(rate: u32) -> App {
        let ctl = Arc::new(Mutex::new(Ctl { freq: channel(0), rate, gain: 200, agc: false,
            rtl_agc: false, sw_db: 0.0, sw_agc: false, volume: 0.8, mode: Mode::Both }));
        App { kind: 0, addr: String::new(), file: String::new(), rate, ctl,
            st: Default::default(), stop: None, scan: None, scan_start_ch: 0,
            scan_start_rate: rate, scan_base_rate: rate, bank: 0, found: Vec::new(),
            tex: None, _speaker: None }
    }

    #[test]
    fn scan_rate_candidates_try_matched_rate_first() {
        let mut app = test_app(200_000);
        app.found.push(Found { ch: 3, name: "Mux".into(), rate: 250_000 });
        let r = app.rate_candidates(3);
        assert_eq!(r[0], 250_000);
        assert_eq!(r.iter().filter(|&&x| x == 250_000).count(), 1);
        let r2 = app.rate_candidates(4);
        assert_eq!(r2[0], 200_000);
        assert!(r2.contains(&250_000));
        assert!(r2.len() < SCAN_RATES.len() + 4);
    }

    #[test]
    fn bank1_scan_matches_and_restores_per_mux_rate() {
        let mut app = test_app(200_000);
        app.stop = Some(Arc::new(AtomicBool::new(false)));
        let mut c = *app.ctl.lock().unwrap();
        app.start_scan((0, 1), &mut c);
        *app.ctl.lock().unwrap() = c;
        assert_eq!(app.scan.as_ref().unwrap().ch, 0);
        assert_eq!(app.rate, 200_000);

        // No lock at 200 kHz: scanner tries the next candidate rate on the same mux.
        app.scan.as_mut().unwrap().since = Instant::now() - Duration::from_secs(5);
        app.scan_step();
        let scan = app.scan.as_ref().unwrap();
        assert_eq!(scan.ch, 0);
        assert_eq!(scan.ri, 1);
        assert_eq!(app.rate, 250_000);
        assert_eq!(app.ctl.lock().unwrap().rate, 250_000);

        // Lock at 250 kHz: remembered, then restored when scan returns to it.
        {
            let mut s = app.st.lock().unwrap();
            s.last_good = Some(Instant::now());
            s.labels.insert(1, "Matched mux".into());
        }
        app.scan.as_mut().unwrap().since = Instant::now() - Duration::from_secs(5);
        app.scan_step();
        assert!(app.scan.is_none());
        let f = app.found.iter().find(|f| f.ch == 0).expect("mux not remembered");
        assert_eq!((f.name.as_str(), f.rate), ("Matched mux", 250_000));
        assert_eq!(app.rate, 250_000);
        assert_eq!(app.ctl.lock().unwrap().rate, 250_000);
        assert_eq!(app.ctl.lock().unwrap().freq, channel(0));

        // Re-tuning to the remembered mux uses its matched rate.
        app.rate = 200_000;
        let r = app.rate_candidates(0);
        assert_eq!(r[0], 250_000);
    }

    #[test]
    fn video_stats_track_stream_changes() {
        let mut s = State::default();
        s.mark_video("64×48 RGB332".into());
        s.mark_video("64×48 RGB332".into());
        assert_eq!(s.video_desc, "64×48 RGB332");
        assert_eq!(s.video_frames, 2);
        s.mark_video("160×120 RGB565".into());
        assert_eq!(s.video_frames, 1, "stream change must reset frame count");
    }

    #[test]
    fn audio_play_prebuffers_and_survives_gaps() {
        let rate = 12_000u32;
        let out = 48_000.0;
        let mut play = AudioPlay::default();
        let mut q: VecDeque<f32> = (0..rate as usize * 3 / 10)
            .map(|i| (i as f32 * 0.05).sin()).collect();
        let len = q.len();
        let mut buf = vec![0f32; 480];
        // First 10 ms: queue has 300 ms (target 150 ms), so it should start and consume.
        play.fill(&mut q, rate, out, &mut buf, 1, 1.0);
        assert!(play.primed);
        assert!(q.len() < len);
        assert!(buf.iter().any(|x| x.abs() > 0.0));

        // Simulate a 30 ms gap where no new audio is decoded: must stay continuous.
        let before = q.len();
        for _ in 0..3 { play.fill(&mut q, rate, out, &mut buf, 1, 1.0); }
        assert!(play.primed, "jitter buffer underran on a short gap");
        let consumed = before - q.len();
        assert!((355..=365).contains(&consumed), "consumed {consumed} samples");

        // A fresh player must not consume a tiny queue before prefill is reached.
        let mut play2 = AudioPlay::default();
        let mut small: VecDeque<f32> = (0..100).map(|i| i as f32).collect();
        play2.fill(&mut small, rate, out, &mut buf, 1, 1.0);
        assert!(!play2.primed);
        assert_eq!(small.len(), 100);
    }
}
