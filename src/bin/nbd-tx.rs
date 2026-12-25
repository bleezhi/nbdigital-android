use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui::{self, Align, Layout, Margin, RichText, Rounding, Stroke};
use nbdigital::{ui, *};
use std::{collections::VecDeque, io::{Read, Write}, net::TcpStream, process::{Command, Stdio},
    sync::{atomic::{AtomicBool, Ordering::Relaxed}, mpsc, Arc, Mutex}, thread, time::{Duration, Instant}};

#[derive(Clone)]
struct Service { on: bool, label: String, wav: String, rate: u32 }
#[derive(Clone)]
struct Cfg { out: usize, port: u16, file: String, rate: u32, bits: usize, services: Vec<Service>,
    video_on: bool, video: String, mode: Mode, video_raw: bool, video_w: u32,
    video_fps: u32, video_fmt: u8 }
enum AudioSrc { File(Vec<i16>), Stream(Arc<Mutex<VecDeque<i16>>>) }
struct AudioTx { id: u8, svc: Service, src: AudioSrc, pos: usize, acc: f64, pred: i32, idx: i32 }

/// True for web/network URLs that ffmpeg should open as streams rather than local files.
fn is_url(s: &str) -> bool {
    match s.split_once("://") {
        Some((scheme, rest)) => !scheme.is_empty() && !rest.is_empty()
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)),
        None => false,
    }
}

/// HLS playlists need their nested segment references opened too, and some
/// servers use segment extensions ffmpeg's HLS demuxer does not whitelist by default.
fn is_hls(s: &str) -> bool {
    let path = s.split(['?', '#']).next().unwrap_or(s).to_ascii_lowercase();
    path.ends_with(".m3u8") || path.ends_with(".m3u")
}

/// Prefer ffmpeg from PATH, but fall back to standard install locations for
/// GUI-launched apps whose PATH may be minimal.
fn ffmpeg_cmd() -> Command {
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in ["ffmpeg", "ffmpeg.exe"] {
                let p = dir.join(name);
                if p.is_file() { return Command::new(p); }
            }
        }
    }
    let fallbacks: &[&str] = if cfg!(windows) {
        &[r"C:\ffmpeg\bin\ffmpeg.exe", r"C:\Program Files\ffmpeg\bin\ffmpeg.exe"]
    } else {
        &["/usr/bin/ffmpeg", "/usr/local/bin/ffmpeg", "/opt/homebrew/bin/ffmpeg", "/snap/bin/ffmpeg"]
    };
    for p in fallbacks {
        if std::path::Path::new(p).is_file() { return Command::new(p); }
    }
    Command::new(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" })
}

/// Common ffmpeg input options for local files and URLs (including HLS).
fn ffmpeg_input_args(cmd: &mut Command, input: &str, pace_urls: bool) {
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
    if is_url(input) {
        // Backpressure paces audio; for video keep URL playback realtime unless it
        // is HLS (its own segment timing already paces live playlists).
        if pace_urls && !is_hls(input) { cmd.arg("-re"); }
        if is_hls(input) {
            cmd.args(["-http_persistent", "0",
                "-protocol_whitelist",
                "file,crypto,data,http,https,tcp,tls,udp,rtp,rtmp,rtsp,httpproxy,unix,pipe",
                "-allowed_extensions", "ALL", "-live_start_index", "-1"]);
        }
    } else {
        cmd.args(["-re", "-stream_loop", "-1"]);
    }
}

/// Spawn ffmpeg with stdin null and collect its last error line on a reader thread.
fn spawn_ffmpeg(mut cmd: Command) -> Result<(std::process::Child, thread::JoinHandle<Option<String>>), std::io::Error> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let mut err = child.stderr.take().unwrap();
    let h = thread::spawn(move || {
        let mut s = String::new();
        let mut buf = [0u8; 1024];
        loop {
            match err.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    s.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if s.len() > 4096 { let d = s.len() - 4096; s.drain(..d); }
                }
            }
        }
        s.lines().rev().find(|l| !l.trim().is_empty())
            .map(|l| l.trim().chars().take(180).collect())
    });
    Ok((child, h))
}

fn stream_error(st: &Shared, msg: &str) {
    let mut s = st.lock().unwrap();
    if s.source_error.starts_with("ffmpeg:") || s.source_error.is_empty() {
        s.source_error = format!("ffmpeg: {msg}");
    }
}

struct TxState { status: String, error: String, source_error: String, spectrum: Vec<f32>, rate: u32, frames: u64, peak: f32 }
impl Default for TxState {
    fn default() -> Self {
        TxState { status: "Ready — configure and press Transmit".into(), error: String::new(),
            source_error: String::new(), spectrum: Vec::new(), rate: 200_000, frames: 0, peak: 0.0 }
    }
}
type Shared = Arc<Mutex<TxState>>;

fn load(s: &Service) -> Result<Vec<i16>, String> {
    if s.wav.is_empty() {
        return Ok((0..s.rate).map(|i| ((i as f32 * 440.0 * std::f32::consts::TAU / s.rate as f32).sin() * 8000.0) as i16).collect());
    }
    let mut r = hound::WavReader::open(&s.wav).map_err(|e| e.to_string())?;
    let sp = r.spec();
    let v: Vec<f32> = match sp.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().filter_map(Result::ok).collect(),
        _ => r.samples::<i32>().filter_map(Result::ok).map(|x| x as f32 / (1i64 << (sp.bits_per_sample - 1)) as f32).collect(),
    };
    let mono: Vec<f32> = v.chunks(sp.channels as usize).map(|c| c.iter().sum::<f32>() / c.len() as f32).collect();
    let n = mono.len() as u64 * s.rate as u64 / sp.sample_rate as u64;
    if n == 0 { return Err("empty WAV".into()); }
    Ok((0..n).map(|i| (mono[(i * sp.sample_rate as u64 / s.rate as u64) as usize] * 32767.0) as i16).collect())
}

/// Bytes per pixel for raw NBRV formats: 0=RGB332, 1=RGB565, 2=sRGB (RGB888).
fn video_bpp(fmt: u8) -> usize {
    match fmt { 1 => 2, 2 => 3, _ => 1 }
}
fn raw_header(out: &mut Vec<u8>, w: usize, h: usize, fmt: u8) {
    out.extend_from_slice(b"NBRV");
    out.extend((w as u16).to_le_bytes());
    out.extend((h as u16).to_le_bytes());
    out.extend([fmt, 0u8]);
}
fn push_rgb(out: &mut Vec<u8>, fmt: u8, r: u8, g: u8, b: u8) {
    match fmt {
        1 => {
            let v = (((r >> 3) as u16) << 11) | (((g >> 2) as u16) << 5) | ((b >> 3) as u16);
            out.extend(v.to_le_bytes());
        }
        2 => out.extend([r, g, b]),
        _ => out.push((r & 0xE0) | ((g & 0xE0) >> 3) | (b >> 6)),
    }
}
fn sleep_until(start: Instant, dur: Duration, stop: &AtomicBool) {
    loop {
        let now = start.elapsed();
        if now >= dur || stop.load(Relaxed) { break; }
        thread::sleep((dur - now).min(Duration::from_millis(20)));
    }
}

/// 5x7 pixel font rows for the built-in test card (MSB = leftmost pixel).
fn glyph(c: char) -> [u8; 7] {
    match c.to_ascii_uppercase() {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b11111],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b10101, 0b01010],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111],
        '3' => [0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        ':' => [0b00000, 0b01100, 0b01100, 0b00000, 0b01100, 0b01100, 0b00000],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        '+' => [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000],
        '=' => [0b00000, 0b00000, 0b11111, 0b00000, 0b11111, 0b00000, 0b00000],
        _ => [0; 7],
    }
}
fn draw_text(buf: &mut [u8], w: usize, h: usize, x0: i32, y0: i32, scale: usize, text: &str, color: [u8; 3]) {
    let scale = scale.max(1);
    let mut x = x0;
    for ch in text.chars() {
        let rows = glyph(ch);
        for (ry, row) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (row >> (4 - rx)) & 1 == 0 { continue; }
                for sy in 0..scale {
                    let py = y0 + (ry * scale + sy) as i32;
                    if py < 0 || py >= h as i32 { continue; }
                    for sx in 0..scale {
                        let px = x + (rx * scale + sx) as i32;
                        if px < 0 || px >= w as i32 { continue; }
                        let p = (py as usize * w + px as usize) * 3;
                        buf[p..p + 3].copy_from_slice(&color);
                    }
                }
            }
        }
        x += (6 * scale) as i32;
    }
}

/// Built-in full test card for video/audio debugging: color bars, stream info,
/// grayscale ramp, EARLY/LATE sync sweep, and a 1 s flash aligned with the
/// 1 kHz sync beep from `test_tone`.
fn test_card_rgb(c: &Cfg, w: usize, h: usize, frame: u64) -> Vec<u8> {
    let mut buf = vec![18u8; w * h * 3];
    for p in buf.chunks_exact_mut(3) { p.copy_from_slice(&[18, 22, 30]); }
    const BARS: [[u8; 3]; 8] = [
        [235, 235, 235], [235, 235, 16], [16, 235, 235], [16, 235, 16],
        [235, 16, 235], [235, 16, 16], [16, 16, 235], [16, 16, 16],
    ];
    let bar_h = (h / 5).max(6);
    for y in 0..bar_h.min(h) {
        for x in 0..w {
            let b = (x * 8 / w.max(1)).min(7);
            let p = (y * w + x) * 3;
            buf[p..p + 3].copy_from_slice(&BARS[b]);
        }
    }
    let gray_h = (h / 12).max(3);
    let gray_y = h.saturating_sub(gray_h);
    for y in gray_y..h {
        for x in 0..w {
            let v = (x * 255 / w.saturating_sub(1).max(1)) as u8;
            let p = (y * w + x) * 3;
            buf[p] = v; buf[p + 1] = v; buf[p + 2] = v;
        }
    }
    let sync_h = (h / 10).max(7);
    let sync_y = gray_y.saturating_sub(sync_h);
    for y in sync_y..sync_y + sync_h {
        for x in 0..w {
            let p = (y * w + x) * 3;
            buf[p..p + 3].copy_from_slice(&[44, 54, 76]);
        }
    }
    let fps = c.video_fps.max(1) as f64;
    let phase = ((frame as f64 / fps) % 1.0) as f32;
    let flash = phase < 0.10;
    if flash {
        let t = (w / 48).max(1);
        for y in 0..h {
            for x in 0..w {
                if x < t || y < t || x + t >= w || y + t >= h {
                    let p = (y * w + x) * 3;
                    buf[p..p + 3].copy_from_slice(&[240, 48, 48]);
                }
            }
        }
    }
    let mx = ((phase * w.saturating_sub(1) as f32) as usize).min(w.saturating_sub(1));
    let thick = (w / 32).max(2);
    for y in sync_y..sync_y + sync_h {
        for d in 0..thick {
            let x = (mx + d).min(w.saturating_sub(1));
            let p = (y * w + x) * 3;
            let col = if flash { [255, 255, 255] } else { [255, 220, 40] };
            buf[p..p + 3].copy_from_slice(&col);
        }
    }
    let fmt_name = match c.video_fmt.min(2) { 0 => "RGB332", 1 => "RGB565", _ => "SRGB888" };
    let mod_name = match c.bits { 2 => "QPSK", 4 => "16QAM", 6 => "64QAM", 8 => "256QAM", _ => "?" };
    let mod_short = match c.bits { 2 => "QPSK", 4 => "16Q", 6 => "64Q", 8 => "256Q", _ => "?" };
    let mode_name = match c.mode { Mode::Radio => "RADIO", Mode::Tv => "TV", Mode::Both => "BOTH" };
    let scale = if w >= 144 { 2 } else { 1 };
    let line_h = 7 * scale;
    let avail = sync_y.saturating_sub(bar_h);
    let lines: Vec<(String, [u8; 3])> = if w >= 96 {
        vec![
            (format!("NBD FULL TEST"), [255, 255, 255]),
            (format!("{w}X{h} {}FPS", c.video_fps), [120, 255, 160]),
            (format!("{} {}", fmt_name, mod_short), [120, 210, 255]),
            (format!("{}K {}", c.rate / 1000, mode_name), [255, 220, 120]),
            ("AUDIO 440HZ".into(), [255, 180, 220]),
            ("SYNC BEEP 1K".into(), [255, 140, 140]),
        ]
    } else if w >= 80 {
        vec![
            ("NBD TEST".into(), [255, 255, 255]),
            (format!("{w}X{h} {}FPS", c.video_fps), [120, 255, 160]),
            (format!("{} {}", fmt_name, mod_short), [120, 210, 255]),
            (format!("{}K AUDIO", c.rate / 1000), [255, 220, 120]),
        ]
    } else {
        vec![
            ("NBD TEST".into(), [255, 255, 255]),
            (format!("{w}X{h} {}F", c.video_fps), [120, 255, 160]),
            (format!("{} {}", fmt_name, mod_short), [120, 210, 255]),
            (format!("{}K AUD", c.rate / 1000), [255, 220, 120]),
        ]
    };
    let mut y = bar_h as i32 + 1;
    for (i, (line, col)) in lines.iter().enumerate() {
        if (i + 1) * line_h > avail { break; }
        draw_text(&mut buf, w, h, 2, y, scale, line, *col);
        y += line_h as i32;
    }
    let (early, late) = if w >= 96 { ("EARLY", "LATE") } else { ("E", "L") };
    let ly = sync_y as i32 + (sync_h.saturating_sub(7 * scale) as i32) / 2;
    draw_text(&mut buf, w, h, 1, ly, scale, early, [120, 255, 160]);
    let lw = late.chars().count() * 6 * scale;
    draw_text(&mut buf, w, h, w as i32 - lw as i32 - 1, ly, scale, late, [255, 120, 120]);
    let _ = mod_name;
    buf
}

/// Synthetic video soundtrack: continuous 440 Hz tone plus a 1 kHz beep during
/// the first 100 ms of every second, aligned with the test-card sync flash.
fn test_tone(stop: Arc<AtomicBool>, rate: u32) -> Arc<Mutex<VecDeque<i16>>> {
    let q: Arc<Mutex<VecDeque<i16>>> = Default::default();
    let out = q.clone();
    thread::spawn(move || {
        let chunk = (rate as usize / 50).max(48);
        let mut n = 0u64;
        let mut phase = 0.0f32;
        let mut chunk_idx = 0u64;
        let start = Instant::now();
        while !stop.load(Relaxed) {
            if chunk_idx >= 5 {
                let target = Duration::from_secs_f64(chunk_idx as f64 * chunk as f64 / rate as f64);
                let now = start.elapsed();
                if now < target {
                    thread::sleep((target - now).min(Duration::from_millis(20)));
                    continue;
                }
            }
            let mut buf = Vec::with_capacity(chunk);
            for _ in 0..chunk {
                let t = n as f64 / rate as f64;
                let beep = t.fract() < 0.10;
                let f = if beep { 1000.0f32 } else { 440.0f32 };
                phase += std::f32::consts::TAU * f / rate as f32;
                if phase >= std::f32::consts::TAU { phase -= std::f32::consts::TAU; }
                let amp = if beep { 0.38 } else { 0.12 };
                buf.push((phase.sin() * amp * 32767.0) as i16);
                n += 1;
            }
            let mut q = out.lock().unwrap();
            let cap = (rate as usize * 2).max(chunk * 4);
            while q.len() + buf.len() > cap { q.pop_front(); }
            q.extend(buf);
            chunk_idx += 1;
        }
    });
    q
}

/// Video frame producer. Raw frames use NBRV headers with RGB332/RGB565/RGB888
/// pixels; MJPEG mode sends whole JPEG frames. A full queue drops frames so
/// video never lags. Local files loop via ffmpeg; URLs stream live and reconnect.
fn video(c: &Cfg, stop: Arc<AtomicBool>, st: Shared) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::sync_channel(2);
    let path = c.video.clone();
    let raw = c.video_raw;
    let w = c.video_w.max(16) as usize;
    let h = (w * 3 / 4).max(12);
    let fps = c.video_fps.max(1);
    let fmt = c.video_fmt.min(2);
    let cfg = c.clone();
    let frame_dur = Duration::from_secs_f64(1.0 / fps as f64);
    thread::spawn(move || {
        if raw && path.is_empty() {
            let mut frame = 0u64;
            while !stop.load(Relaxed) {
                let started = Instant::now();
                let rgb = test_card_rgb(&cfg, w, h, frame);
                let mut f = Vec::with_capacity(10 + w * h * video_bpp(fmt));
                raw_header(&mut f, w, h, fmt);
                if fmt == 2 {
                    f.extend_from_slice(&rgb);
                } else {
                    for p in rgb.chunks_exact(3) { push_rgb(&mut f, fmt, p[0], p[1], p[2]); }
                }
                let _ = tx.try_send(f);
                frame += 1;
                sleep_until(started, frame_dur, &stop);
            }
            return;
        }
        if !raw && path.is_empty() {
            let (tw, th) = (160usize, 120usize);
            let mut frame = 0u64;
            while !stop.load(Relaxed) {
                let started = Instant::now();
                let rgb = test_card_rgb(&cfg, tw, th, frame);
                if let Some(img) = image::RgbImage::from_raw(tw as u32, th as u32, rgb) {
                    let mut j = Vec::new();
                    let _ = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut j, 55).encode_image(&img);
                    let _ = tx.try_send(j);
                }
                frame += 1;
                sleep_until(started, frame_dur, &stop);
            }
            return;
        }
        let url = is_url(&path);
        while !stop.load(Relaxed) {
            let mut cmd = ffmpeg_cmd();
            ffmpeg_input_args(&mut cmd, &path, true);
            if raw {
                cmd.args(["-i", &path, "-an", "-vf", &format!("fps={fps},scale={w}:{h}"),
                    "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]);
            } else {
                cmd.args(["-i", &path, "-an", "-vf", &format!("fps={fps},scale=160:120"),
                    "-q:v", "12", "-f", "mjpeg", "-"]);
            }
            let (mut child, err_h) = match spawn_ffmpeg(cmd) {
                Ok(x) => x,
                Err(e) => {
                    st.lock().unwrap().source_error = format!("ffmpeg: {e}");
                    break;
                }
            };
            let Some(mut pipe) = child.stdout.take() else { break };
            if raw {
                let frame_bytes = w * h * 3;
                let (mut buf, mut chunk) = (Vec::new(), vec![0u8; 16 * 1024]);
                while !stop.load(Relaxed) {
                    let Ok(n @ 1..) = pipe.read(&mut chunk) else { break };
                    buf.extend_from_slice(&chunk[..n]);
                    while buf.len() >= frame_bytes {
                        let frame: Vec<u8> = buf.drain(..frame_bytes).collect();
                        let mut out = Vec::with_capacity(10 + w * h * video_bpp(fmt));
                        raw_header(&mut out, w, h, fmt);
                        if fmt == 2 {
                            out.extend_from_slice(&frame);
                        } else {
                            for p in frame.chunks_exact(3) {
                                push_rgb(&mut out, fmt, p[0], p[1], p[2]);
                            }
                        }
                        let _ = tx.try_send(out);
                    }
                }
            } else {
                let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
                while !stop.load(Relaxed) {
                    let Ok(n @ 1..) = pipe.read(&mut chunk) else { break };
                    buf.extend_from_slice(&chunk[..n]);
                    while let Some(e) = buf.windows(2).position(|w| w == [0xFF, 0xD9]) {
                        let _ = tx.try_send(buf.drain(..e + 2).collect());
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            if let Ok(Some(msg)) = err_h.join() {
                if !stop.load(Relaxed) { stream_error(&st, &msg); }
            }
            if !url || stop.load(Relaxed) { break; }
            thread::sleep(Duration::from_millis(400));
        }
    });
    rx
}

/// Decode an audio file or web link with ffmpeg to mono s16le at `rate` in real time.
/// Local files loop via ffmpeg; URLs stream live and reconnect if the link drops.
/// Backpressure keeps at most ~2 s queued without dropping samples.
fn ffmpeg_pcm(input: String, stop: Arc<AtomicBool>, rate: u32, st: Shared) -> Arc<Mutex<VecDeque<i16>>> {
    let q: Arc<Mutex<VecDeque<i16>>> = Default::default();
    let q2 = q.clone();
    thread::spawn(move || {
        let url = is_url(&input);
        let cap = rate as usize * 2;
        while !stop.load(Relaxed) {
            let mut cmd = ffmpeg_cmd();
            ffmpeg_input_args(&mut cmd, &input, false);
            cmd.args(["-i", &input, "-vn", "-ac", "1", "-ar", &rate.to_string(), "-f", "s16le", "-"]);
            let (mut child, err_h) = match spawn_ffmpeg(cmd) {
                Ok(x) => x,
                Err(e) => {
                    st.lock().unwrap().source_error = format!("ffmpeg: {e}");
                    break;
                }
            };
            let Some(mut pipe) = child.stdout.take() else { break };
            let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
            while !stop.load(Relaxed) {
                if q2.lock().unwrap().len() >= cap {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
                let Ok(n @ 1..) = pipe.read(&mut chunk) else { break };
                buf.extend_from_slice(&chunk[..n]);
                let even = buf.len() & !1;
                if even > 0 {
                    let mut q = q2.lock().unwrap();
                    for p in buf[..even].chunks_exact(2) { q.push_back(i16::from_le_bytes([p[0], p[1]])); }
                    buf.drain(..even);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            if let Ok(Some(msg)) = err_h.join() {
                if !stop.load(Relaxed) { stream_error(&st, &msg); }
            }
            if !url || stop.load(Relaxed) { break; }
            thread::sleep(Duration::from_millis(500));
        }
    });
    q
}

/// Build one ADPCM audio payload: rate-kHz byte + predictor state + 4-bit codes.
fn encode_audio(rate: u32, n: usize, pred: &mut i32, idx: &mut i32, mut sample: impl FnMut() -> i16) -> Vec<u8> {
    let mut d = vec![(rate / 1000) as u8];
    d.extend((*pred as i16).to_le_bytes());
    d.push(*idx as u8);
    for _ in 0..n / 2 {
        let mut byte = 0;
        for h in 0..2 {
            let x = sample();
            let code = adpcm_code(x, *pred, *idx);
            adpcm(code, pred, idx);
            byte |= code << (4 * h);
        }
        d.push(byte);
    }
    d
}

fn run(c: Cfg, stop: Arc<AtomicBool>, st: Shared) -> Result<(), String> {
    let err = |e: &dyn std::fmt::Display| e.to_string();
    st.lock().unwrap().source_error.clear();
    let mut tcp = None;
    let mut wav = None;
    let card: Arc<Mutex<VecDeque<f32>>> = Default::default();
    let mut _stream = None;
    match c.out {
        0 => tcp = Some(TcpStream::connect(("127.0.0.1", c.port)).map_err(|e| err(&e))?),
        1 => wav = Some(hound::WavWriter::create(&c.file, hound::WavSpec { channels: 2, sample_rate: c.rate,
            bits_per_sample: 16, sample_format: hound::SampleFormat::Int }).map_err(|e| err(&e))?),
        _ => {
            let dev = cpal::default_host().default_output_device().ok_or("no sound output")?;
            let q = card.clone();
            let cfg = cpal::StreamConfig { channels: 2, sample_rate: cpal::SampleRate(c.rate), buffer_size: cpal::BufferSize::Default };
            let s = dev.build_output_stream(&cfg, move |d: &mut [f32], _: &cpal::OutputCallbackInfo| {
                let mut q = q.lock().unwrap();
                for x in d { *x = q.pop_front().unwrap_or(0.0); }
            }, |e| eprintln!("{e}"), None).map_err(|e| err(&e))?;
            s.play().map_err(|e| err(&e))?;
            _stream = Some(s);
        }
    }
    let mut audio: Vec<AudioTx> = Vec::new();
    if c.mode.audio() {
        for (i, s) in c.services.iter().enumerate().filter(|(_, s)| s.on) {
            let src = if is_url(&s.wav) {
                AudioSrc::Stream(ffmpeg_pcm(s.wav.clone(), stop.clone(), s.rate, st.clone()))
            } else {
                AudioSrc::File(load(s)?)
            };
            audio.push(AudioTx { id: i as u8, svc: s.clone(), src, pos: 0, acc: 0.0, pred: 0, idx: 0 });
        }
    }
    let video_on = c.mode.video() && c.video_on;
    let tv_audio = video_on.then(|| if c.video.is_empty() {
        test_tone(stop.clone(), TV_AUDIO_RATE)
    } else {
        ffmpeg_pcm(c.video.clone(), stop.clone(), TV_AUDIO_RATE, st.clone())
    });
    let tv_name = if video_on && c.video.is_empty() {
        "Video audio · test tone".into()
    } else {
        std::path::Path::new(&c.video).file_name().and_then(|s| s.to_str())
            .map(|s| format!("Video audio · {s}")).unwrap_or_else(|| "Video audio".into())
    };
    let frames = video_on.then(|| video(&c, stop.clone(), st.clone()));
    let (mut tv_acc, mut tv_pred, mut tv_idx) = (0f64, 0i32, 0i32);
    let mut vq: VecDeque<u8> = VecDeque::new();
    let dur = FRAME as f64 / c.rate as f64;
    let room = capacity(c.bits) - 6;
    let frame_room = if c.video_raw {
        let w = c.video_w.max(16) as usize;
        let h = (w * 3 / 4).max(12);
        (10 + w * h * video_bpp(c.video_fmt.min(2))) * 2
    } else { 8192 };
    let vq_cap = (room * 3).max(frame_room);
    let gross = capacity(c.bits) as f64 * 8.0 / dur / 1000.0;
    let audio_stations = if c.mode.audio() { c.services.iter().filter(|s| s.on).count() as u8 } else { 0 };
    let video_stations = if c.mode.video() && c.video_on { 1 } else { 0 };
    let beacon_meta = BeaconMeta::new(c.bits, c.mode, audio_stations, video_stations);
    st.lock().unwrap().rate = c.rate;
    let start = Instant::now();
    let mut count = 0u64;
    let mut last_spec = Vec::new();
    let mut last_spec_at = Instant::now() - Duration::from_secs(1);
    let mut raw_buf = Vec::with_capacity(FRAME * 8);
    while !stop.load(Relaxed) {
        let mut p = Vec::new();
        let mut dropped = false;
        for a in audio.iter_mut() {
            if count % 4 == 0 && p.len() + 4 + a.svc.label.len() <= room {
                packet(&mut p, a.id, LABEL, a.svc.label.as_bytes());
            }
            a.acc += a.svc.rate as f64 * dur;
            let n = a.acc as usize & !1;
            a.acc -= n as f64;
            let (mut pred, mut idx, mut pos) = (a.pred, a.idx, a.pos);
            let d = match &a.src {
                AudioSrc::File(pcm) => encode_audio(a.svc.rate, n, &mut pred, &mut idx, || {
                    let x = pcm[pos % pcm.len()];
                    pos += 1;
                    x
                }),
                AudioSrc::Stream(q) => {
                    let mut q = q.lock().unwrap();
                    encode_audio(a.svc.rate, n, &mut pred, &mut idx, || q.pop_front().unwrap_or(0))
                }
            };
            a.pred = pred; a.idx = idx; a.pos = pos;
            if p.len() + 4 + d.len() <= room { packet(&mut p, a.id, AUDIO, &d); } else { dropped = true; }
        }
        if let Some(q) = &tv_audio {
            if count % 4 == 0 && p.len() + 4 + tv_name.len() <= room {
                packet(&mut p, TV_AUDIO, LABEL, tv_name.as_bytes());
            }
            tv_acc += TV_AUDIO_RATE as f64 * dur;
            let n = tv_acc as usize & !1;
            tv_acc -= n as f64;
            let mut guard = q.lock().unwrap();
            let d = encode_audio(TV_AUDIO_RATE, n, &mut tv_pred, &mut tv_idx, || guard.pop_front().unwrap_or(0));
            drop(guard);
            if p.len() + 4 + d.len() <= room { packet(&mut p, TV_AUDIO, AUDIO, &d); } else { dropped = true; }
        }
        if let Some(rx) = &frames {
            if let Ok(j) = rx.try_recv() { if vq.len() < vq_cap { vq.extend(j); } }
            let n = vq.len().min(room.saturating_sub(p.len() + 4));
            if n > 0 { let v: Vec<u8> = vq.drain(..n).collect(); packet(&mut p, 15, VIDEO, &v); }
        }
        let iq = modulate_with_meta(&p, c.bits, beacon_meta);
        if let Some(t) = &mut tcp {
            raw_buf.clear();
            for v in &iq {
                raw_buf.extend_from_slice(&v.re.to_le_bytes());
                raw_buf.extend_from_slice(&v.im.to_le_bytes());
            }
            t.write_all(&raw_buf).map_err(|e| err(&e))?;
        }
        if let Some(w) = &mut wav {
            for v in &iq { for x in [v.re, v.im] { w.write_sample((x.clamp(-1.0, 1.0) * 32767.0) as i16).map_err(|e| err(&e))?; } }
        }
        if c.out == 2 { card.lock().unwrap().extend(iq.iter().flat_map(|v| [v.re, v.im])); }
        let peak = iq.iter().map(|v| v.re.abs().max(v.im.abs())).fold(0.0f32, f32::max);
        if last_spec_at.elapsed() >= Duration::from_millis(50) {
            last_spec = spectrum_db(&iq, 2048);
            last_spec_at = Instant::now();
        }
        count += 1;
        {
            let mut s = st.lock().unwrap();
            s.frames = count;
            s.peak = peak;
            if !last_spec.is_empty() { s.spectrum = last_spec.clone(); }
            s.status = format!("ON AIR · {:.1} kbit/s gross · {} frames", gross, count);
            if dropped {
                s.error = "AUDIO DOES NOT FIT: raise sample rate or choose a denser constellation".into();
            } else {
                s.error.clear();
            }
        }
        let target = Duration::from_secs_f64(count as f64 * dur);
        while !stop.load(Relaxed) {
            let now = start.elapsed();
            if now >= target { break; }
            thread::sleep((target - now).min(Duration::from_millis(15)));
        }
    }
    if let Some(w) = wav { w.finalize().map_err(|e| err(&e))?; }
    let mut s = st.lock().unwrap();
    s.status = format!("Stopped · {} frames sent", count);
    Ok(())
}

/// Estimated audio bytes per frame vs. available payload bytes per frame.
fn usage(c: &Cfg) -> (f32, f32) {
    let dur = FRAME as f64 / c.rate as f64;
    let mut bytes = 0.0f32;
    if c.mode.audio() {
        for s in c.services.iter().filter(|s| s.on) {
            bytes += 4.0 + s.label.len() as f32 / 4.0;
            bytes += 4.0 + 4.0 + (s.rate as f32 / 2.0) * dur as f32;
        }
    }
    if c.mode.video() && c.video_on {
        let fps = c.video_fps.max(1) as f32;
        if c.video_raw {
            let w = c.video_w.max(16) as f32;
            let h = (c.video_w.max(16) * 3 / 4).max(12) as f32;
            let bpp = video_bpp(c.video_fmt.min(2)) as f32;
            bytes += (w * h * bpp + 10.0) * fps * dur as f32;
        } else {
            bytes += 2500.0 * fps * dur as f32; // rough MJPEG estimate
        }
        bytes += 4.0 + 16.0 / 4.0;
        bytes += 4.0 + 4.0 + (TV_AUDIO_RATE as f32 / 2.0) * dur as f32;
    }
    let room = capacity(c.bits).saturating_sub(6) as f32;
    (bytes, room)
}

fn fmt_hz(hz: u32) -> String {
    if hz >= 1_000_000 { format!("{:.3} MHz", hz as f64 / 1e6) } else { format!("{:.1} kHz", hz as f64 / 1000.0) }
}

struct App { cfg: Cfg, stop: Arc<AtomicBool>, state: Shared, worker: Option<thread::JoinHandle<()>> }
impl App {
    fn start(&mut self) {
        let st = self.state.clone();
        {
            let mut s = st.lock().unwrap();
            s.spectrum.clear(); s.status = "Starting transmitter...".into(); s.error.clear(); s.source_error.clear();
            s.frames = 0; s.peak = 0.0; s.rate = self.cfg.rate;
        }
        self.stop = Default::default();
        let (c, stop) = (self.cfg.clone(), self.stop.clone());
        self.worker = Some(thread::spawn(move || {
            if let Err(e) = run(c, stop, st.clone()) {
                let mut s = st.lock().unwrap();
                s.error = e;
                s.status = "Stopped with error".into();
            }
        }));
    }

    fn side_ui(&mut self, ui: &mut egui::Ui, live: bool) {
        let c = &mut self.cfg;
        ui::card_titled(ui, "Output", |ui| {
            ui.add_enabled_ui(!live, |ui| {
                ui::segmented(ui, &mut c.out, &[(0, "TCP cf32"), (1, "WAV file"), (2, "Sound card")]);
                ui.add_space(2.0);
                if c.out == 0 {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("localhost port").font(ui::prop(12.0)).color(ui::MUTED));
                        ui.add(egui::DragValue::new(&mut c.port).clamp_range(1..=65535));
                    });
                    ui.label(RichText::new("Point nbd-bridge at this port to put it on the air.")
                        .font(ui::prop(10.5)).color(ui::MUTED));
                }
                if c.out == 1 {
                    ui.add(egui::TextEdit::singleline(&mut c.file).desired_width(f32::INFINITY));
                }
                ui.add_space(2.0);
                ui::metric(ui, "Sample rate", &format!("{} Hz", c.rate), ui::TEXT);
                ui.add(egui::Slider::new(&mut c.rate, 8_000..=2_400_000).logarithmic(true));
                ui.label(RichText::new("OFDM occupies 78% of the sample rate (match RX).")
                    .font(ui::prop(10.5)).color(ui::MUTED));
            });
        });
        ui.add_space(10.0);

        ui::card_titled(ui, "Signal", |ui| {
            ui.add_enabled_ui(!live, |ui| {
                ui::segmented(ui, &mut c.bits, &[(2, "QPSK"), (4, "16QAM"), (6, "64QAM"), (8, "256QAM")]);
            });
            let dur = FRAME as f64 / c.rate as f64;
            let gross = capacity(c.bits) as f64 * 8.0 / dur / 1000.0;
            let (used, room) = usage(c);
            ui.add_space(2.0);
            ui::metric(ui, "Gross bitrate", &format!("{gross:.1} kbit/s"), ui::ACCENT);
            ui::metric(ui, "Payload / frame", &format!("{} bytes", room as usize), ui::TEXT);
            ui::metric(ui, "Frame duration", &format!("{:.1} ms", dur * 1000.0), ui::TEXT);
            ui::metric(ui, "Occupied band", &fmt_hz((c.rate as f32 * 200.0 / 256.0) as u32), ui::MUTED);
            ui::metric(ui, "Frame beacon", &format!("{:.2} kHz", beacon_hz(c.rate) / 1000.0), ui::ACCENT_DIM);
            ui.add_space(4.0);
            let frac = if room > 0.0 { used / room } else { 1.0 };
            let col = if frac > 1.0 { ui::RED } else if frac > 0.8 { ui::AMBER } else { ui::GREEN };
            ui::bar(ui, frac, col, &format!("est. load {:.0}% · {:.0} / {:.0} B/frame", frac * 100.0, used, room));
            ui.label(RichText::new("Estimate includes enabled audio, video and video soundtrack.").font(ui::prop(10.5)).color(ui::MUTED));
        });
        ui.add_space(10.0);

        ui::card_titled(ui, "Mode", |ui| {
            ui.add_enabled_ui(!live, |ui| {
                ui::segmented(ui, &mut c.mode, &[(Mode::Radio, "Radio"), (Mode::Tv, "TV"), (Mode::Both, "Radio + TV")]);
            });
            let help = match c.mode {
                Mode::Radio => "Transmits audio services only.",
                Mode::Tv => "Transmits video + the video file's audio track.",
                Mode::Both => "Transmits audio services, video and video audio together.",
            };
            ui.label(RichText::new(help).font(ui::prop(11.0)).color(ui::MUTED));
        });
        ui.add_space(10.0);

        let err = self.state.lock().unwrap().error.clone();
        let (text, col) = if live { ("■  Stop transmitting", ui::RED) } else { ("▶  Transmit", ui::ACCENT) };
        let btn = egui::Button::new(RichText::new(text).font(ui::prop(13.0)).color(ui::BG).strong())
            .fill(col).stroke(Stroke::NONE).rounding(Rounding::same(9.0))
            .min_size(egui::vec2(ui.available_width(), 38.0));
        if ui.add(btn).clicked() {
            if live { self.stop.store(true, Relaxed); } else { self.start(); }
        }
        if !err.is_empty() {
            ui.add_space(4.0);
            ui.label(RichText::new(err).font(ui::prop(11.5)).color(ui::RED));
        }
        let source_error = self.state.lock().unwrap().source_error.clone();
        if !source_error.is_empty() {
            ui.add_space(4.0);
            ui.label(RichText::new(source_error).font(ui::prop(10.5)).color(ui::AMBER));
        }
        ui.add_space(6.0);
        let status = self.state.lock().unwrap().status.clone();
        ui.label(RichText::new(status).font(ui::prop(11.0)).color(ui::MUTED));
    }

    fn central_ui(&mut self, ui: &mut egui::Ui, live: bool) {
        let (spectrum, srate, peak, frames) = {
            let s = self.state.lock().unwrap();
            (s.spectrum.clone(), s.rate, s.peak, s.frames)
        };
        ui::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui::section_title(ui, "Transmit Spectrum");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (t, col) = if live { ("LIVE FRAME · AUTO-FIT", ui::ACCENT) }
                        else if spectrum.is_empty() { ("IDLE", ui::MUTED) } else { ("LAST FRAME · AUTO-FIT", ui::MUTED) };
                    ui::pill(ui, t, col);
                });
            });
            ui::spectrum(ui, &spectrum, srate, 220.0);
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("SAMPLE RATE {}", fmt_hz(srate))).font(ui::mono(11.0)).color(ui::MUTED));
                ui.label(RichText::new("·").color(ui::MUTED));
                ui.label(RichText::new(format!("OFDM band ≈ {}", fmt_hz((srate as f32 * 200.0 / 256.0) as u32)))
                    .font(ui::prop(11.0)).color(ui::ACCENT_DIM));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(format!("PEAK {:.2} · {} FRAMES", peak, frames))
                        .font(ui::mono(11.0)).color(if peak > 0.99 { ui::RED } else { ui::MUTED }));
                });
            });
        });
        ui.add_space(10.0);

        // ---- audio services ----
        let audio_mode = self.cfg.mode.audio();
        ui::card_titled(ui, "Audio channels", |ui| {
            if !audio_mode {
                ui.label(RichText::new("Audio is disabled in TV mode.").font(ui::prop(11.5)).color(ui::MUTED));
            } else {
                ui.label(RichText::new("Local WAV files loop; web links (http/https/HLS .m3u8/rtsp/…) stream live through ffmpeg.")
                    .font(ui::prop(10.5)).color(ui::MUTED));
            }
            ui.add_enabled_ui(!live && audio_mode, |ui| {
                for (i, s) in self.cfg.services.iter_mut().enumerate() {
                    egui::Frame::none()
                        .fill(ui::BG_DEEP)
                        .stroke(Stroke::new(1.0_f32, if s.on { ui::ACCENT_DIM } else { ui::BORDER }))
                        .rounding(Rounding::same(9.0))
                        .inner_margin(Margin::symmetric(10.0, 8.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.checkbox(&mut s.on, "");
                                ui.label(RichText::new(format!("Audio {}", i + 1)).font(ui::prop(11.5))
                                    .color(if s.on { ui::ACCENT } else { ui::MUTED }).strong());
                                ui.add(egui::TextEdit::singleline(&mut s.label).desired_width(120.0)
                                    .hint_text("station label"));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(RichText::new(if s.on { "ON" } else { "off" }).font(ui::mono(10.0))
                                        .color(if s.on { ui::GREEN } else { ui::MUTED }));
                                });
                            });
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Rate").font(ui::prop(10.5)).color(ui::MUTED));
                                for r in [8000u32, 12000, 24000, 48000] {
                                    let sel = s.rate == r;
                                    let b = egui::Button::new(RichText::new(format!("{}k", r / 1000))
                                        .font(ui::mono(10.5)).color(if sel { ui::BG } else { ui::TEXT }))
                                        .fill(if sel { ui::ACCENT } else { ui::PANEL_HI })
                                        .stroke(Stroke::new(1.0_f32, ui::BORDER))
                                        .rounding(Rounding::same(6.0));
                                    if ui.add(b).clicked() { s.rate = r; }
                                }
                            });
                            ui.add(egui::TextEdit::singleline(&mut s.wav).desired_width(f32::INFINITY)
                                .hint_text("WAV path or web link / URL (empty = 440 Hz test tone)"));
                        });
                    ui.add_space(4.0);
                }
            });
        });
        ui.add_space(10.0);

        // ---- video ----
        let video_mode = self.cfg.mode.video();
        ui::card_titled(ui, "Video", |ui| {
            ui.add_enabled_ui(!live && video_mode, |ui| {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.cfg.video_on, format!("Transmit video · {} fps", self.cfg.video_fps));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new("file or URL (incl. HLS .m3u8) · any format ffmpeg decodes").font(ui::prop(10.5)).color(ui::MUTED));
                    });
                });
                ui::segmented(ui, &mut self.cfg.video_raw, &[(true, "Raw (fast)"), (false, "MJPEG")]);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Frame rate").font(ui::prop(11.0)).color(ui::MUTED));
                    for fps in [5u32, 10, 15, 20, 30] {
                        let sel = self.cfg.video_fps == fps;
                        let b = egui::Button::new(RichText::new(format!("{fps}")).font(ui::mono(10.5))
                            .color(if sel { ui::BG } else { ui::TEXT }))
                            .fill(if sel { ui::ACCENT } else { ui::PANEL_HI })
                            .stroke(Stroke::new(1.0_f32, ui::BORDER))
                            .rounding(Rounding::same(6.0));
                        if ui.add(b).clicked() { self.cfg.video_fps = fps; }
                    }
                });
                if self.cfg.video_raw {
                    ui::segmented(ui, &mut self.cfg.video_fmt, &[(0, "RGB332"), (1, "RGB565"), (2, "sRGB 24-bit")]);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Raw size").font(ui::prop(11.0)).color(ui::MUTED));
                        for w in [64u32, 80, 96] {
                            let sel = self.cfg.video_w == w;
                            let h = w * 3 / 4;
                            let b = egui::Button::new(RichText::new(format!("{w}×{h}")).font(ui::mono(10.5))
                                .color(if sel { ui::BG } else { ui::TEXT }))
                                .fill(if sel { ui::ACCENT } else { ui::PANEL_HI })
                                .stroke(Stroke::new(1.0_f32, ui::BORDER))
                                .rounding(Rounding::same(6.0));
                            if ui.add(b).clicked() { self.cfg.video_w = w; }
                        }
                    });
                }
                ui.add(egui::TextEdit::singleline(&mut self.cfg.video).desired_width(f32::INFINITY)
                    .hint_text("video file or web link / URL (needs ffmpeg), empty = full test card (info + audio + sync)"));
            });
            if !video_mode {
                ui.label(RichText::new("Video is disabled in Radio mode.").font(ui::prop(11.0)).color(ui::MUTED));
            } else {
                if self.cfg.video_raw {
                    let note = match self.cfg.video_fmt {
                        1 => "RGB565: 2 bytes/pixel, much richer color than RGB332 at double the raw bandwidth.",
                        2 => "sRGB 24-bit (RGB888): full color, 3 bytes/pixel — highest bandwidth, lower fps recommended.",
                        _ => "RGB332: 1 byte/pixel, lowest bandwidth — fast and tolerant of weak signals.",
                    };
                    ui.label(RichText::new(note).font(ui::prop(10.5)).color(ui::ACCENT_DIM));
                } else {
                    ui.label(RichText::new(format!("MJPEG mode: 160×120 JPEG @ {} fps, smaller frames, slower.", self.cfg.video_fps))
                        .font(ui::prop(10.5)).color(ui::MUTED));
                }
                if self.cfg.video.is_empty() {
                    ui.label(RichText::new("Full test source: color bars, stream info, grayscale, 440 Hz tone + 1 kHz sync beep, EARLY/LATE sweep marker.")
                        .font(ui::prop(10.5)).color(ui::MUTED));
                } else {
                    ui.label(RichText::new("Video file audio track is embedded as 24 kHz ADPCM (with the picture).")
                        .font(ui::prop(10.5)).color(ui::ACCENT_DIM));
                }
            }
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let live = self.worker.as_ref().is_some_and(|w| !w.is_finished());
        let (err, mode, rate) = {
            let st = self.state.lock().unwrap();
            (st.error.clone(), self.cfg.mode, self.cfg.rate)
        };
        let (pill_txt, pill_col) = if live { ("ON AIR", ui::RED) }
            else if !err.is_empty() { ("ERROR", ui::AMBER) } else { ("IDLE", ui::MUTED) };

        egui::TopBottomPanel::top("header")
            .frame(egui::Frame::none().fill(ui::BG).inner_margin(Margin { left: 16.0, right: 16.0, top: 10.0, bottom: 10.0 }))
            .show(ctx, |ui| {
                ui::header(ui, "NBDigital", "OFDM TRANSMITTER · CUSTOM SDR CONSOLE", |ui| {
                    ui::pill(ui, pill_txt, pill_col);
                    ui.add_space(4.0);
                    ui.label(RichText::new(format!("{} · {}", mode.label(), fmt_hz(rate)))
                        .font(ui::prop(11.0)).color(ui::MUTED));
                });
            });

        egui::SidePanel::left("controls")
            .resizable(false)
            .exact_width(360.0)
            .frame(egui::Frame::none().fill(ui::BG).inner_margin(Margin { left: 16.0, right: 8.0, top: 2.0, bottom: 14.0 }))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                    self.side_ui(ui, live);
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(ui::BG).inner_margin(Margin { left: 8.0, right: 16.0, top: 2.0, bottom: 14.0 }))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                    self.central_ui(ui, live);
                });
            });
        ctx.request_repaint_after(Duration::from_millis(50));
    }
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.stop.store(true, Relaxed);
        if let Some(w) = self.worker.take() { let _ = w.join(); }
    }
}

fn main() -> eframe::Result<()> {
    let services = (1..=8).map(|i| Service { on: i == 1, label: format!("Channel {i}"), wav: String::new(), rate: 12000 }).collect();
    let cfg = Cfg { out: 0, port: 5000, file: "nbd.wav".into(), rate: 200_000, bits: 6, services,
        video_on: true, video: String::new(), mode: Mode::Both, video_raw: true, video_w: 64, video_fps: 10, video_fmt: 0 };
    let app = App { cfg, stop: Default::default(), state: Default::default(), worker: None };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 820.0])
            .with_min_inner_size([920.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native("NBDigital TX", options, Box::new(|cc| {
        ui::install(&cc.egui_ctx);
        Box::new(app)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_links_as_urls() {
        assert!(is_url("https://example.com/radio.mp3"));
        assert!(is_url("http://127.0.0.1:8080/live.mp4"));
        assert!(is_url("rtsp://host/stream"));
        assert!(is_url("rtmp://host/live"));
        assert!(is_url("udp://@239.0.0.1:1234"));
        assert!(!is_url("/tmp/song.wav"));
        assert!(!is_url("video.mp4"));
        assert!(!is_url(""));
    }

    #[test]
    fn streams_audio_from_http_link() {
        if Command::new("ffmpeg").arg("-version").output().is_err() { return; }
        // Build a small 8 kHz mono PCM WAV in memory (0.5 s sine).
        let rate = 8000u32;
        let n = rate / 2;
        let mut wav = Vec::new();
        let data_len = n * 2;
        wav.extend_from_slice(b"RIFF");
        wav.extend((36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * 2).to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend(data_len.to_le_bytes());
        for i in 0..n {
            let t = i as f32 / rate as f32;
            let s = (t * 440.0 * std::f32::consts::TAU).sin() * 12000.0;
            wav.extend((s as i16).to_le_bytes());
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut s = stream;
                let mut req = [0u8; 1024];
                let _ = s.read(&mut req);
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", wav.len());
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&wav);
            }
        });
        let stop: Arc<AtomicBool> = Default::default();
        let q = ffmpeg_pcm(format!("http://{addr}/radio.wav"), stop.clone(), 8000, Default::default());
        let mut got = 0;
        for _ in 0..80 {
            thread::sleep(Duration::from_millis(50));
            got = q.lock().unwrap().len();
            if got > 1000 { break; }
        }
        stop.store(true, Relaxed);
        assert!(got > 1000, "no samples streamed from http link, got {got}");
    }
    #[test]
    fn streams_video_from_http_link() {
        if Command::new("ffmpeg").arg("-version").output().is_err() { return; }
        let tmp = std::env::temp_dir().join(format!("nbd-url-video-{}.avi", std::process::id()));
        let ok = Command::new("ffmpeg").args(["-loglevel", "quiet", "-y", "-f", "lavfi",
            "-i", "testsrc=size=160x120:rate=10", "-t", "0.5", "-c:v", "mjpeg", "-f", "avi"])
            .arg(&tmp).status().map(|st| st.success()).unwrap_or(false);
        let Ok(data) = std::fs::read(&tmp) else { return };
        let _ = std::fs::remove_file(&tmp);
        if !ok || data.is_empty() { return; }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut s = stream;
                let mut req = [0u8; 1024];
                let _ = s.read(&mut req);
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: video/x-msvideo\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len());
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&data);
            }
        });
        let services = Vec::new();
        let cfg = Cfg { out: 0, port: 5000, file: String::new(), rate: 200_000, bits: 2, services,
            video_on: true, video: format!("http://{addr}/clip.avi"), mode: Mode::Tv, video_raw: true, video_w: 64, video_fps: 10, video_fmt: 0 };
        let stop: Arc<AtomicBool> = Default::default();
        let rx = video(&cfg, stop.clone(), Default::default());
        let frame = rx.recv_timeout(Duration::from_secs(5)).ok();
        stop.store(true, Relaxed);
        let frame = frame.expect("no video frame received from http link");
        assert!(frame.starts_with(b"NBRV"), "bad raw frame header");
    }

    #[test]
    fn streams_hls_from_localhost_http_link() {
        if Command::new("ffmpeg").arg("-version").output().is_err() { return; }
        let dir = std::env::temp_dir().join(format!("nbd-hls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let list = dir.join("mpx.m3u8");
        let seg = dir.join("seg%03d.ts");
        let ok = Command::new("ffmpeg").args(["-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "testsrc=size=160x120:rate=10",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-t", "2", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-preset", "ultrafast", "-g", "10",
            "-c:a", "aac", "-f", "hls", "-hls_time", "1", "-hls_list_size", "0"])
            .arg("-hls_segment_filename").arg(&seg).arg(&list)
            .status().map(|s| s.success()).unwrap_or(false);
        if !ok || std::fs::read(&list).map(|d| d.is_empty()).unwrap_or(true) {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let root = dir.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut s = stream;
                let mut req = [0u8; 2048];
                let n = s.read(&mut req).unwrap_or(0);
                let req = String::from_utf8_lossy(&req[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/")
                    .split('?').next().unwrap_or("/").trim_start_matches('/').to_string();
                let data = std::fs::read(root.join(&path)).unwrap_or_default();
                if data.is_empty() {
                    let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    continue;
                }
                let ctype = if path.ends_with(".m3u8") { "application/vnd.apple.mpegurl" } else { "video/mp2t" };
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len());
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&data);
            }
        });

        // Exercise the exact localhost/.m3u8 form the user reported.
        let url = format!("http://localhost:{port}/mpx.m3u8");
        assert!(is_hls(&url));
        let stop: Arc<AtomicBool> = Default::default();
        let st: Shared = Default::default();
        let q = ffmpeg_pcm(url.clone(), stop.clone(), 12000, st.clone());
        let mut got = 0;
        for _ in 0..100 {
            thread::sleep(Duration::from_millis(50));
            got = q.lock().unwrap().len();
            if got > 2000 { break; }
        }
        stop.store(true, Relaxed);
        assert!(got > 2000, "no HLS audio from {url}, got {got}; error: {}", st.lock().unwrap().source_error);

        let stop: Arc<AtomicBool> = Default::default();
        let st: Shared = Default::default();
        let cfg = Cfg { out: 0, port: 5000, file: String::new(), rate: 200_000, bits: 2, services: Vec::new(),
            video_on: true, video: url.clone(), mode: Mode::Tv, video_raw: true, video_w: 64, video_fps: 10, video_fmt: 0 };
        let rx = video(&cfg, stop.clone(), st.clone());
        let frame = rx.recv_timeout(Duration::from_secs(5)).ok();
        stop.store(true, Relaxed);
        let frame = frame.unwrap_or_else(|| panic!("no HLS video from {url}; error: {}", st.lock().unwrap().source_error));
        assert!(frame.starts_with(b"NBRV"), "bad raw frame header from HLS");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_test_card_reports_stream_and_sync_state() {
        let cfg = Cfg { out: 0, port: 5000, file: String::new(), rate: 200_000, bits: 6,
            services: Vec::new(), video_on: true, video: String::new(), mode: Mode::Both,
            video_raw: true, video_w: 64, video_fps: 10, video_fmt: 0 };
        let a = test_card_rgb(&cfg, 64, 48, 0);
        let b = test_card_rgb(&cfg, 64, 48, 5); // 0.5 s later: no flash
        assert_eq!(a.len(), 64 * 48 * 3);
        assert_eq!(&a[..3], &[240, 48, 48], "sync flash frame should have a red border");
        assert_ne!(&b[..3], &[240, 48, 48], "mid-second frame should not flash");
        assert_ne!(a, b, "sync sweep must move between frames");
        // Top row has 8 color bars, bottom row is a grayscale ramp (non-flash frame).
        assert_ne!(&b[2 * 64 * 3..2 * 64 * 3 + 3], &b[(2 * 64 + 12) * 3..(2 * 64 + 12) * 3 + 3]);
        let bottom = (47 * 64 + 10) * 3;
        assert_eq!(b[bottom], b[bottom + 1]);
        assert_eq!(b[bottom + 1], b[bottom + 2]);
        // Wider MJPEG-style card renders the same test source at 160x120.
        assert_eq!(test_card_rgb(&cfg, 160, 120, 2).len(), 160 * 120 * 3);
    }

    #[test]
    fn full_test_source_emits_jpeg_and_audio() {
        let cfg = Cfg { out: 0, port: 5000, file: String::new(), rate: 200_000, bits: 6,
            services: Vec::new(), video_on: true, video: String::new(), mode: Mode::Tv,
            video_raw: false, video_w: 64, video_fps: 20, video_fmt: 0 };
        let stop: Arc<AtomicBool> = Default::default();
        let rx = video(&cfg, stop.clone(), Default::default());
        let frame = rx.recv_timeout(Duration::from_secs(2)).expect("no test JPEG");
        stop.store(true, Relaxed);
        assert!(frame.starts_with(&[0xFF, 0xD8]), "not a JPEG frame");
        assert!(frame.ends_with(&[0xFF, 0xD9]), "truncated JPEG frame");
        // Synthetic soundtrack produces both low-tone and 1 kHz beep regions.
        let stop: Arc<AtomicBool> = Default::default();
        let q = test_tone(stop.clone(), TV_AUDIO_RATE);
        thread::sleep(Duration::from_millis(150));
        let peak = {
            let q = q.lock().unwrap();
            q.iter().map(|&v| (v as i32).abs()).max().unwrap_or(0)
        };
        stop.store(true, Relaxed);
        assert!(peak > 8000, "test tone is silent (peak {peak})");
    }

    #[test]
    fn raw_video_formats_and_fps() {
        let mut prev_usage = 0.0f32;
        for (fmt, bpp) in [(0u8, 1usize), (1, 2), (2, 3)] {
            let cfg = Cfg { out: 0, port: 5000, file: String::new(), rate: 200_000, bits: 6,
                services: Vec::new(), video_on: true, video: String::new(), mode: Mode::Tv,
                video_raw: true, video_w: 64, video_fps: 30, video_fmt: fmt };
            let stop: Arc<AtomicBool> = Default::default();
            let rx = video(&cfg, stop.clone(), Default::default());
            let start = Instant::now();
            let frame = rx.recv_timeout(Duration::from_secs(2)).expect("no raw frame");
            let second = rx.recv_timeout(Duration::from_secs(2)).expect("no second raw frame");
            stop.store(true, Relaxed);
            assert_eq!(&frame[..4], b"NBRV");
            assert_eq!(u16::from_le_bytes([frame[4], frame[5]]), 64);
            assert_eq!(u16::from_le_bytes([frame[6], frame[7]]), 48);
            assert_eq!(frame[8], fmt);
            assert_eq!(frame.len(), 10 + 64 * 48 * bpp);
            assert_eq!(second.len(), frame.len());
            assert!(start.elapsed() < Duration::from_secs(2));
            let (used, room) = usage(&cfg);
            assert!(used > prev_usage, "usage should grow with bytes per pixel ({fmt}): {used} vs {prev_usage}");
            assert!(room > 0.0);
            prev_usage = used;
        }
    }

    #[test]
    fn real_run_tx_output_decodes() {
        for bits in [2usize, 4, 6, 8] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let services = (1..=8).map(|i| Service { on: i == 1, label: format!("Channel {i}"), wav: String::new(), rate: 12000 }).collect();
            let cfg = Cfg { out: 0, port, file: String::new(), rate: 200_000, bits, services,
                video_on: true, video: String::new(), mode: Mode::Both, video_raw: true, video_w: 64, video_fps: 10, video_fmt: 0 };
            let stop: Arc<AtomicBool> = Default::default();
            let st: Shared = Default::default();
            let (c, sp, st2) = (cfg, stop.clone(), st.clone());
            let worker = thread::spawn(move || { let _ = run(c, sp, st2); });
            let (mut sock, _) = listener.accept().unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 65536];
            let target = FRAME * 8 * 8; // 8 frames * 2 f32 * 4 bytes
            while raw.len() < target {
                let n = sock.read(&mut buf).unwrap();
                if n == 0 { break; }
                raw.extend_from_slice(&buf[..n]);
            }
            stop.store(true, Relaxed);
            let _ = worker.join();
            let mut stream = Vec::new();
            for ch in raw[..(raw.len()/4)*4].chunks_exact(4) {
                let f = f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]);
                let u = (f * 127.5 + 127.5).round().clamp(0.0, 255.0) as u8;
                stream.push(((u as f32 - 127.5) / 127.5) as f32);
            }
            let iq: Vec<C> = stream.chunks_exact(2).map(|p| C::new(p[0], p[1])).collect();
            let mut rx = Receiver::default();
            let mut decoded = Vec::new();
            for chunk in iq.chunks(4096) { decoded.extend(rx.push(chunk)); }
            decoded.extend(rx.push(&vec![C::new(0.0,0.0); FRAME]));
            println!("REAL bits {bits}: raw {} samples {} decoded {} good {} bad {} beacon {:.2}", raw.len(), iq.len(), decoded.len(), rx.good, rx.bad, rx.beacon);
            assert!(decoded.len() >= 5, "bits {bits} only {} decoded (good {} bad {})", decoded.len(), rx.good, rx.bad);
            assert_eq!(rx.meta, Some(BeaconMeta::new(bits, Mode::Both, 1, 1)),
                "bits {bits}: beacon header not advertised by TX");
        }
    }

}
