use nbdigital::*;

fn quantize(iq: &[C]) -> Vec<C> {
    iq.iter().map(|v| {
        let to_u8 = |x: f32| (x * 127.5 + 127.5).round().clamp(0.0, 255.0) as u8;
        C::new((to_u8(v.re) as f32 - 127.5) / 127.5, (to_u8(v.im) as f32 - 127.5) / 127.5)
    }).collect()
}

/// Frequency-shift a baseband stream (cycles/sample), then add noise and quantize.
fn channelize(iq: &[C], cfo: f32, noise: f32, seed: &mut u32) -> Vec<C> {
    let mut rnd = || { *seed ^= *seed << 13; *seed ^= *seed >> 17; *seed ^= *seed << 5; (*seed as f32 / u32::MAX as f32) - 0.5 };
    let out: Vec<C> = iq.iter().enumerate().map(|(i, v)| {
        let ph = std::f32::consts::TAU * cfo * i as f32;
        let n = C::new(rnd() + rnd(), rnd() + rnd()) * noise;
        *v * C::from_polar(1.0, ph) + n
    }).collect();
    quantize(&out)
}

#[test]
fn max_payload_roundtrip() {
    let mut seed = 123u32;
    let mut rnd = || { seed = seed.wrapping_mul(1664525).wrapping_add(1013904223); (seed >> 16) as u8 };
    for bits in [2, 4, 6, 8] {
        for trial in 0..5 {
            let len = (capacity(bits) - 6).saturating_sub(trial * 13);
            let p: Vec<u8> = (0..len).map(|_| rnd()).collect();
            let iq = modulate(&p, bits);
            let mut stream = quantize(&iq);
            stream.extend(vec![C::new(0.0, 0.0); 1024]);
            let mut rx = Receiver::default();
            let blocks = rx.push(&stream);
            assert_eq!(blocks.len(), 1, "bits {bits} trial {trial} len {len} good {} bad {}", rx.good, rx.bad);
            assert_eq!(blocks[0], p);
        }
    }
}

#[test]
fn continuous_multi_frame() {
    for bits in [2, 4, 6, 8] {
        let mut stream = Vec::new();
        let mut expected = Vec::new();
        for k in 0..8u8 {
            let mut p = Vec::new();
            packet(&mut p, 1, AUDIO, &vec![k; 300]);
            expected.push(p.clone());
            stream.extend(quantize(&modulate(&p, bits)));
        }
        stream.extend(vec![C::new(0.0, 0.0); 1024]);
        let mut rx = Receiver::default();
        let blocks = rx.push(&stream);
        println!("bits {bits}: decoded {} expected {} good {} bad {}", blocks.len(), expected.len(), rx.good, rx.bad);
        assert_eq!(blocks.len(), expected.len(), "bits {bits} continuous failed");
    }
}

/// Live-like stream: continuous frames, carrier offset, 8-bit quantization, noise,
/// arbitrary chunking and a tune-in point in the middle of a frame.
#[test]
fn live_stream_all_constellations_with_cfo_noise() {
    let rate = 200_000.0f32;
    for bits in [2, 4, 6, 8] {
        let mut frame_stream = Vec::new();
        let mut expected = Vec::new();
        for k in 0..8u8 {
            let mut p = Vec::new();
            packet(&mut p, 1, AUDIO, &vec![k; 300]);
            expected.push(p.clone());
            frame_stream.extend(modulate(&p, bits));
        }
        // Tune-in starts halfway through frame 0, so that frame is unrecoverable.
        expected.remove(0);
        let cfo_hz = 137.0f32;
        let mut seed = 0x1234_5678u32 ^ bits as u32;
        let iq = channelize(&frame_stream, cfo_hz / rate, 0.001, &mut seed);
        assert!(iq.len() > FRAME);
        // Tune in halfway through the first frame, then feed live-sized chunks.
        let mut start = FRAME / 2;
        let mut rx = Receiver::default();
        let mut decoded = Vec::new();
        while start < iq.len() {
            let end = (start + 1024).min(iq.len());
            decoded.extend(rx.push(&iq[start..end]));
            start = end;
        }
        decoded.extend(rx.push(&vec![C::new(0.0, 0.0); FRAME]));
        println!("live bits {bits}: decoded {} expected {} good {} bad {} beacon {:.2} cfo {:.1} Hz",
            decoded.len(), expected.len(), rx.good, rx.bad, rx.beacon, rx.cfo * rate);
        assert_eq!(decoded.len(), expected.len(), "bits {bits} live decode failed (cfo estimate {:.1} Hz)",
            rx.cfo * rate);
        assert_eq!(decoded, expected, "bits {bits} payload mismatch");
        assert!((rx.cfo * rate - cfo_hz).abs() < 5.0, "bits {bits} cfo estimate {:.1} Hz", rx.cfo * rate);
    }
}

#[test]
fn beacon_lock_and_cfo() {
    let mut p = Vec::new();
    packet(&mut p, 1, AUDIO, &[0x55; 300]);
    for bits in [2, 4, 6, 8] {
        let iq = modulate(&p, bits);
        // low-Hz tone at sample_rate / 64: at 200 kHz that is 3.125 kHz
        assert!((beacon_hz(200_000) - 3125.0).abs() < 0.01);
        let mut pads = iq.clone();
        pads.extend(vec![C::new(0.0, 0.0); 1024]);
        let mut rx = Receiver::default();
        let blocks = rx.push(&iq[..FRAME]);
        assert_eq!(blocks.len(), 0); // needs one look-ahead chunk to resolve the peak
        let blocks = rx.push(&pads[FRAME..]);
        assert_eq!(blocks.len(), 1);
        assert!(rx.beacon > 0.8, "beacon score {}", rx.beacon);
        assert!(rx.cfo.abs() < 1e-3, "cfo {}", rx.cfo);
    }
    // Noise-only input must not report beacon lock.
    let mut rx = Receiver::default();
    let noise: Vec<C> = (0..FRAME * 2).map(|i| C::new(((i * 37) % 100) as f32 / 300.0 - 0.16, ((i * 91) % 100) as f32 / 300.0 - 0.16)).collect();
    let _ = rx.push(&noise);
    assert!(rx.beacon < BEACON_LOCK, "false beacon lock {}", rx.beacon);
}

/// Regression: with a moderate/large carrier offset (300 Hz .. 1.5 kHz at 200 kHz),
/// the old coherent beacon score pulled the peak off the true frame start and left
/// residual CFO that only QPSK tolerated. Every constellation must decode.
#[test]
fn high_cfo_and_partial_frames_all_constellations() {
    let rate = 200_000.0f32;
    for cfo_hz in [280.0f32, 360.0, 600.0, -900.0, 1500.0] {
        for bits in [2usize, 4, 6, 8] {
            let mut p0 = Vec::new();
            packet(&mut p0, 1, AUDIO, &[0x11; 300]);
            let pre = modulate(&p0, bits);
            let mut p = Vec::new();
            packet(&mut p, 1, AUDIO, &vec![0x5au8; 300]);
            let mut raw = Vec::new();
            // Tune in partway through a frame, then send 4 complete frames.
            raw.extend_from_slice(&pre[FRAME * 2 / 3..]);
            for k in 0..4u8 {
                let mut q = Vec::new();
                packet(&mut q, 1, AUDIO, &vec![k ^ 0x5a; 300]);
                raw.extend(modulate(&q, bits));
            }
            raw.extend(vec![C::new(0.0, 0.0); FRAME]);
            let mut seed = 0x9e37_79b9u32 ^ bits as u32;
            let iq = channelize(&raw, cfo_hz / rate, 0.001, &mut seed);
            let mut rx = Receiver::default();
            let mut decoded = Vec::new();
            for chunk in iq.chunks(1024) { decoded.extend(rx.push(chunk)); }
            assert_eq!(decoded.len(), 4,
                "cfo {cfo_hz} Hz bits {bits}: decoded {} good {} bad {} (est {:.1} Hz)",
                decoded.len(), rx.good, rx.bad, rx.cfo * rate);
            assert!((rx.cfo * rate - cfo_hz).abs() < 5.0,
                "cfo {cfo_hz} Hz bits {bits}: estimate {:.1} Hz", rx.cfo * rate);
        }
    }
}

/// Regression: silence (or a DC offset) before the beacon must not create a false
/// partial-window peak or false beacon lock, even with a large CFO.
#[test]
fn silence_prefix_alignment_at_high_cfo() {
    let rate = 200_000.0f32;
    for cfo_hz in [0.0f32, 360.0, 1000.0] {
        for bits in [2usize, 6, 8] {
            let mut p = Vec::new();
            packet(&mut p, 1, AUDIO, &vec![0x5a; 300]);
            let iq = modulate(&p, bits);
            let step = cfo_hz / rate;
            let mut raw = vec![C::new(0.0, 0.0); 500];
            raw.extend(iq.iter().enumerate().map(|(i, v)| v * C::from_polar(1.0, std::f32::consts::TAU * step * i as f32)));
            raw.extend(vec![C::new(0.0, 0.0); FRAME]);
            let iq = quantize(&raw);
            let mut rx = Receiver::default();
            let mut decoded = Vec::new();
            for chunk in iq.chunks(1024) { decoded.extend(rx.push(chunk)); }
            assert_eq!(decoded.len(), 1,
                "cfo {cfo_hz} Hz bits {bits}: decoded {} good {} bad {}", decoded.len(), rx.good, rx.bad);
            assert_eq!(decoded[0], p);
        }
    }
}

/// The beacon header must report modulation, services and station counts for
/// every constellation and mode, including over CFO/noise. RX should expose the
/// header even if the payload itself fails its CRC.
#[test]
fn beacon_header_reports_modulation_services_and_stations() {
    for bits in [2usize, 4, 6, 8] {
        for (mode, audio, video) in [(Mode::Radio, 3u8, 0u8), (Mode::Tv, 0, 1), (Mode::Both, 5, 1)] {
            let meta = BeaconMeta::new(bits, mode, audio, video);
            let mut p = Vec::new();
            packet(&mut p, 1, AUDIO, &vec![0x3cu8; 200]);
            let mut raw = modulate_with_meta(&p, bits, meta);
            let step = 450.0f32 / 200_000.0;
            raw = raw.iter().enumerate()
                .map(|(i, v)| v * C::from_polar(1.0, std::f32::consts::TAU * step * i as f32)).collect();
            raw.extend(vec![C::new(0.0, 0.0); FRAME]);
            let mut seed = 0x1234_5678u32 ^ bits as u32;
            let iq = channelize(&raw, 0.0, 0.001, &mut seed);
            let mut rx = Receiver::default();
            let mut decoded = Vec::new();
            for chunk in iq.chunks(1024) { decoded.extend(rx.push(chunk)); }
            assert_eq!(decoded, vec![p.clone()], "bits {bits} mode {mode:?}");
            assert_eq!(rx.meta, Some(meta), "bits {bits} mode {mode:?}");
            assert_eq!(rx.meta.unwrap().modulation(), constellation(bits));
        }
    }

    // Truncate the payload after the beacon header so only the header can decode.
    let meta = BeaconMeta::new(6, Mode::Both, 7, 1);
    let mut p = Vec::new();
    packet(&mut p, 1, AUDIO, &vec![0x11u8; 200]);
    let frame = modulate_with_meta(&p, 6, meta);
    let cut = 256 + 272 * 3; // beacon + training + header + a partial data symbol
    let mut truncated = frame[..cut].to_vec();
    truncated.resize(FRAME + 256, C::new(0.0, 0.0));
    let mut rx = Receiver::default();
    let _ = rx.push(&truncated);
    assert!(rx.good == 0);
    assert_eq!(rx.meta, Some(meta));
}

/// Regression: noisy QAM frames that used to fail CRC must be recovered by the
/// Reed-Solomon FEC, including a whole destroyed data symbol (spread across
/// every FEC block by the byte interleaver).
#[test]
fn qam_fec_recovers_noise_and_a_destroyed_data_symbol() {
    for (bits, noise) in [(4usize, 0.035f32), (6, 0.025), (8, 0.015)] {
        for trial in 0..8u32 {
            let mut p = Vec::new();
            packet(&mut p, 1, AUDIO, &vec![(trial as u8).wrapping_mul(17); 400]);
            let base = modulate(&p, bits);
            let mut seed = 0x1234_5678u32 ^ (bits as u32 * 977) ^ (trial + 1);
            let mut stream = channelize(&base, 0.0, noise, &mut seed);
            stream.extend(vec![C::new(0.0, 0.0); FRAME + 300]);
            let mut rx = Receiver::default();
            let mut out = Vec::new();
            for ch in stream.chunks(1024) { out.extend(rx.push(ch)); }
            assert_eq!(out, vec![p.clone()],
                "bits {bits} trial {trial} noise {noise}: good {} bad {}", rx.good, rx.bad);
        }

        let mut p = Vec::new();
        packet(&mut p, 1, AUDIO, &vec![0x5au8; 400]);
        let mut damaged = modulate(&p, bits);
        let sym_start = BEACON_LEN + (2 + 7) * META_LEN;
        for v in &mut damaged[sym_start..sym_start + META_LEN] { *v = C::new(0.0, 0.0); }
        let mut stream = quantize(&damaged);
        stream.extend(vec![C::new(0.0, 0.0); FRAME + 300]);
        let mut rx = Receiver::default();
        let mut out = Vec::new();
        for ch in stream.chunks(1024) { out.extend(rx.push(ch)); }
        assert_eq!(out, vec![p], "bits {bits}: FEC failed on a destroyed data symbol (good {} bad {})",
            rx.good, rx.bad);
    }
}

/// Regression: higher QAM must survive level changes between the training
/// symbol and the data symbols (hardware/software AGC), which used to make
/// every non-QPSK frame fail CRC while QPSK survived.
#[test]
fn all_constellations_tolerate_agc_level_changes() {
    let mut p = Vec::new();
    packet(&mut p, 1, AUDIO, &vec![0x5au8; 300]);
    for bits in [2usize, 4, 6, 8] {
        let base = modulate(&p, bits);
        // Smooth AGC ramp across the whole frame and a per-frame gain offset.
        for gain in [1.0f32, 1.4, 1.8] {
            let ramp: Vec<C> = base.iter().enumerate().map(|(i, v)| {
                let g = gain * (1.0 + 0.5 * i as f32 / base.len() as f32);
                *v * g / 1.5
            }).collect();
            let mut s = ramp;
            s.extend(vec![C::new(0.0, 0.0); FRAME]);
            let q = quantize(&s);
            let mut rx = Receiver::default();
            let mut out = Vec::new();
            for ch in q.chunks(4096) { out.extend(rx.push(ch)); }
            assert!(out.iter().any(|x| x == &p) && rx.bad == 0,
                "{bits}-bit frame failed with gain ramp x{gain} (good {} bad {})", rx.good, rx.bad);
        }
        // Per-frame gain steps (AGC reacting between frames, no clipping).
        let mut stream = Vec::new();
        for k in 0..4 {
            let g = [1.0f32, 1.25, 1.1, 1.2][k];
            stream.extend(base.iter().map(|v| *v * g));
        }
        stream.extend(vec![C::new(0.0, 0.0); FRAME]);
        let q = quantize(&stream);
        let mut rx = Receiver::default();
        let mut out = Vec::new();
        for ch in q.chunks(4096) { out.extend(rx.push(ch)); }
        assert!(out.iter().any(|x| x == &p) && rx.bad == 0,
            "{bits}-bit frames failed with per-frame AGC steps (good {} bad {})", rx.good, rx.bad);
    }
}
