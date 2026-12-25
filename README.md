# NBDigital

    cargo build --release
    cargo run --release --bin nbd-bridge -- 1234 5000=150.000 5001=150.250
    cargo run --release --bin nbd-rx -- --rtl-tcp 127.0.0.1:1234 --rate 200000
    cargo run --release --bin nbd-tx        # TCP port 5000, press Transmit
Other RX options: --file nbd.wav, --soundcard.
Linux needs libasound2-dev. Video files need ffmpeg on PATH.

Windows binaries:
- GitHub Actions (`.github/workflows/windows.yml`) builds and tests on every push/PR
  and uploads `nbdigital-<version>-windows-x64.zip` as an artifact; version tags `v*`
  also attach the zip to a GitHub Release.
- On Windows, run `powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1`
  (`-Test` to run tests first). Output goes to `dist\nbdigital-<version>-windows-x64\`.
- To cross-build from Linux/macOS: install `cargo-xwin` and run
  `scripts/build-windows.sh`.

UI: custom dark theme in both apps.
RX: 100 channels (NBD1..NBD100, 150.000 MHz + 250 kHz steps, same channel spacing),
bank paging, prev/next, manual tuning, bank/all scan with found-station list (the default scan
button scans Bank 1 / NBD1-NBD10; each scanned channel tries the current rate, rates remembered
from already-found muxes, and common TX rates such as 100/128/150/192/200/250/256/300 kHz, then
remembers the rate that locked and restores it whenever that mux is tuned again),
Radio / TV / Radio+TV modes, live auto-fitting RF spectrum from the active source
(RTL-TCP, sound card or WAV), SNR / level / clip / modulation tiles.
TX: 8 audio channels, Radio / TV / Both modes, capacity/load meter,
live transmit-frame spectrum, 440 Hz test tone or WAV per channel, video test pattern or file.
Video: any input ffmpeg can decode (incl. AV1) is transcoded with ffmpeg to raw frames
(64x48 / 80x60 / 96x72 selectable) with a choice of color formats: RGB332 (1 byte/pixel, default),
RGB565 (16-bit) or sRGB 24-bit RGB888 (3 bytes/pixel, highest bandwidth); 5 / 10 / 15 / 20 / 30 fps
is selectable in the TX panel (10 fps default), so no JPEG encode/decode is needed on TX or RX.
MJPEG 160x120 is still available as an option at the selected frame rate. With an empty video path
TX emits a built-in full test source: color bars, grayscale ramp, stream info (resolution, fps,
format, modulation, sample rate, mode), a 440 Hz tone with a 1 kHz sync beep every second, a red
flash border aligned with the beep, and an EARLY/LATE sweep marker for A/V sync debugging. Video
files keep their soundtrack: TX extracts it with ffmpeg and sends it as 24 kHz ADPCM (id 14) with
the video; RX plays it alongside the picture and shows received stream info (format, resolution,
measured fps, frame count) under the video.
Audio channels and the video source accept web links (http/https/rtsp/rtmp/udp/etc.) as well as
local files: ffmpeg opens the link, streams it in real time, and reconnects/loops if the link ends.
Audio links are decoded to mono PCM at the channel rate; video links use the same raw/MJPEG path.
Sample rate is set in Hz in both apps (OFDM occupies 78% of the sample rate). RTL-TCP rate changes
while running are supported, which lets RX switch to each mux's matched sample rate automatically.

Signal: OFDM, FFT 256, CP 16, 200 carriers (occupies 78% of the sample rate), 20 pilots.
Each frame starts with a low-frequency beacon tone (FFT bin 4 = sample_rate/64 Hz, 256 samples /
4 cycles; 3.125 kHz at 200 kHz) that marks the frame start, so RX locks onto it, knows where the
training and data symbols are, and measures CFO from it before demodulating. The RX UI shows
beacon score, BEACON LOCK and CFO; frame sync and all constellations (QPSK through 256QAM) use it.
Beacon detection is block-based (4 x 64 samples, DC-immune) and CFO is measured coarse/fine, so
large carrier offsets (tested to ±1.5 kHz at 200 kHz) and mid-frame tune-in still decode cleanly.
Right after the training symbol, the beacon header symbol advertises the modulation
(QPSK/16QAM/64QAM/256QAM), hosted services (Radio, TV or Radio + TV) and the number of hosted
audio and video stations, BPSK-spread across all carriers with 8x repetition and a checksum. RX
displays it as `BEACON HEADER · <modulation> · <services> · <n> audio · <n> video` as soon as the
beacon locks, even before a payload frame passes CRC.
Frame = 256 beacon + 272 training + 272 beacon header + 16*272 data = 5152 samples.
Error correction: QPSK is uncoded; 16QAM/64QAM use shortened systematic Reed-Solomon over
GF(256) in 240-byte blocks (6/9 blocks per frame, correcting 16/24 byte errors per block),
byte-interleaved across all data symbols so a fully damaged OFDM symbol is recoverable.
256QAM uses a rate-2/3, K=7 (171,133) punctured convolutional inner code with soft-decision
Viterbi decoding and byte interleaving across data symbols, which preserves soft bit information
and is far more noise-tolerant than hard-decision RS at 256QAM. CRC32 verifies the payload after
FEC, and a frame that still fails is dropped.
Coded rate after FEC = frame capacity * 8 / (5152 / sample_rate). At 200 kHz: QPSK 223.6,
16QAM 387.6, 64QAM 536.6, 256QAM 596.0 kbit/s (max packet payload is 6 bytes less per frame).
Sound card and WAV carry I on left, Q on right.
