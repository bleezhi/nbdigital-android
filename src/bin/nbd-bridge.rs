//! cf32 stations in, rtl_tcp out. usage: nbd-bridge 1234 5000=150.000 5001=150.250
use std::{io::{Read, Write}, net::{TcpListener, TcpStream}, thread,
    sync::{atomic::{AtomicBool, AtomicU32, Ordering::Relaxed}, mpsc, Arc, Mutex}};
struct Tune { freq: AtomicU32, gain: AtomicU32, manual: AtomicBool }
type Clients = Arc<Mutex<Vec<(mpsc::SyncSender<Vec<u8>>, Arc<Tune>)>>>;

fn client(mut s: TcpStream, list: Clients) {
    // Large cushion so a brief RX/decoder stall does not make us drop IQ buffers
    // (which would corrupt frames); 2048 x 1024 samples ≈ 0.87 s even at 2.4 MHz.
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(2048);
    let t = Arc::new(Tune { freq: AtomicU32::new(150_000_000), gain: AtomicU32::new(200), manual: AtomicBool::new(false) });
    list.lock().unwrap().push((tx, t.clone()));
    let Ok(mut reader) = s.try_clone() else { return };
    thread::spawn(move || {
        let mut c = [0u8; 5];
        while reader.read_exact(&mut c).is_ok() {
            let v = u32::from_be_bytes([c[1], c[2], c[3], c[4]]);
            match c[0] { 1 => t.freq.store(v, Relaxed), 3 => t.manual.store(v == 1, Relaxed), 4 => t.gain.store(v, Relaxed), _ => {} }
        }
    });
    if s.write_all(b"RTL0\0\0\0\x05\0\0\0\x1d").is_err() { return; }
    for b in rx { if s.write_all(&b).is_err() { break; } }
}

fn station(port: u16, hz: u32, list: Clients) -> std::io::Result<()> {
    for mut s in TcpListener::bind(("127.0.0.1", port))?.incoming().flatten() {
        let mut b = [0u8; 8192];
        while s.read_exact(&mut b).is_ok() {
            list.lock().unwrap().retain(|(tx, t)| {
                if t.freq.load(Relaxed).abs_diff(hz) > 5000 { return true; }
                let k = if t.manual.load(Relaxed) { 10f32.powf((t.gain.load(Relaxed) as f32 / 10.0 - 20.0) / 20.0) } else { 1.0 };
                let out = b.chunks(4).map(|c| (f32::from_le_bytes([c[0], c[1], c[2], c[3]]) * k * 127.5 + 127.5).round() as u8).collect();
                !matches!(tx.try_send(out), Err(mpsc::TrySendError::Disconnected(_)))
            });
        }
    }
    Ok(())
}

fn main() -> std::io::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let rtl_port = a.first().map_or("1234", |s| s);
    let rtl = TcpListener::bind(format!("127.0.0.1:{rtl_port}"))?;
    let clients: Clients = Default::default();
    let mut stations: Vec<String> = a.iter().skip(1).cloned().collect();
    if stations.is_empty() { stations.push("5000=150.000".into()); }
    for st in stations {
        let (p, f) = st.split_once('=').expect("station is port=MHz");
        let (p, hz) = (p.parse().expect("port"), (f.parse::<f64>().expect("MHz") * 1e6).round() as u32);
        println!("station: cf32 on 127.0.0.1:{p} -> {f} MHz");
        let list = clients.clone();
        thread::spawn(move || if let Err(e) = station(p, hz, list) { eprintln!("{p}: {e}"); });
    }
    for s in rtl.incoming().flatten() { let list = clients.clone(); thread::spawn(move || client(s, list)); }
    Ok(())
}
