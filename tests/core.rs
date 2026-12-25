use nbdigital::*;

#[test]
fn ofdm_roundtrip_all_constellations() {
    for bits in [2, 4, 6, 8] {
        let mut p = Vec::new();
        packet(&mut p, 1, AUDIO, b"hello radio");
        packet(&mut p, 1, LABEL, b"NBD1");
        let mut iq = modulate(&p, bits);
        iq.extend(vec![C::new(0.0, 0.0); 1024]); // receiver looks ahead past the frame
        let mut rx = Receiver::default();
        let blocks = rx.push(&iq);
        assert_eq!(blocks.len(), 1, "bits {bits}: expected one good frame");
        assert_eq!(blocks[0], p, "bits {bits}: payload mismatch");
        assert_eq!(rx.bits, bits);
    }
}

#[test]
fn channel_plan_and_modes() {
    assert_eq!(CHANNELS, 100);
    assert_eq!(channel(0), 150_000_000);
    assert_eq!(channel(1) - channel(0), 250_000);
    assert_eq!(channel(99), 174_750_000);
    assert!(Mode::Radio.audio() && !Mode::Radio.video());
    assert!(!Mode::Tv.audio() && Mode::Tv.video());
    assert!(Mode::Both.audio() && Mode::Both.video());
    assert!(Mode::Tv.accepts_audio(TV_AUDIO) && !Mode::Tv.accepts_audio(1));
    assert!(Mode::Radio.accepts_audio(1) && !Mode::Radio.accepts_audio(TV_AUDIO));
    assert!(Mode::Both.accepts_audio(TV_AUDIO) && Mode::Both.accepts_audio(1));
}

#[test]
fn spectrum_finds_tone_and_snr_is_positive() {
    let rate = 200.0; // kHz
    let mut s = Vec::new();
    for i in 0..4096 {
        let t = i as f32 / rate;
        let ph = std::f32::consts::TAU * 20.0 * t;
        s.push(C::new(ph.cos(), ph.sin()));
    }
    let spec = spectrum_db(&s, 2048);
    let (peak, _) = spec.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap();
    // 2048 FFT, +20 kHz at 200 kHz sample rate => bin 2048/2 + 204.8 = 1229
    assert!((peak as i32 - 1229).abs() <= 2, "peak bin {peak}");
    assert!(snr_estimate(&spec) > 20.0);
}
