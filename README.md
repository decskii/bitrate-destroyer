![Caller #47 — Please Hold](assets/banner.jpg)

# `bitrate-destroyer`

> *"Your call is very important to us. You are currently caller number **47** in the queue."*

Degrade any audio (or video) file into soul-crushingly authentic **`<= 64 kbps` call-centre hold music** — maximum telecom crunch while keeping the underlying melody 100% recognisable.

> [!WARNING]
> Looping `dvla-dwp` for more than 20 minutes may cause flashbacks to waiting on hold with your bank, tax office, or insurance provider. Use `--loops` responsibly.

## Why Not Just Encode at `8 kbps`?

Simply encoding clean audio as a low-bitrate MP3 sounds far too modern and hi-fi. Real hold queues owe their psychological weight to a **multi-hop PBX → PSTN → cellular speech-vocoder cascade** where music is shoved through voice-only filters and codecs never designed for polyphonic instruments.

| Mode | What You Get |
| :--- | :--- |
| `--bitrate-only -b 8k` | Smooth, muddy low-bitrate MP3. Clearly compressed, zero emotional weight. |
| `--preset dvla-dwp` *(default)* | Plastic handset peaks, breathing PSTN hiss, 150 Hz UK mains hum, hot overdrive, 6-bit crush, and `A-law → G.726 → AMR-NB → 8k MP3`. |

## Included Demos

All clips are Antonio Vivaldi’s *The Four Seasons: "Spring" (Op. 8, No. 1, RV 269, I. Allegro)* (see [`samples/ATTRIBUTION.md`](samples/ATTRIBUTION.md) for CC BY-SA 4.0 credit):

| File | Preset | Length | Bitrate | Size |
| :--- | :--- | :---: | :---: | :---: |
| [`samples/vivaldi_four_seasons_dvla_dwp_8kbps.mp3`](samples/vivaldi_four_seasons_dvla_dwp_8kbps.mp3) | `dvla-dwp` | `3:35` (full) | `8.0 kbps` | `211 KB` |
| [`samples/vivaldi_four_seasons_nuclear_8kbps.mp3`](samples/vivaldi_four_seasons_nuclear_8kbps.mp3) | `nuclear` | `0:30` | `8.0 kbps` | `29.8 KB` |
| [`samples/vivaldi_four_seasons_nokia_3310_16kbps.mp3`](samples/vivaldi_four_seasons_nokia_3310_16kbps.mp3) | `nokia-3310` | `0:30` | `16.0 kbps` | `59.3 KB` |
| [`samples/vivaldi_four_seasons_office_pbx_24kbps.mp3`](samples/vivaldi_four_seasons_office_pbx_24kbps.mp3) | `office-pbx` | `0:30` | `24.0 kbps` | `88.8 KB` |

## Signal Chain (`dvla-dwp` Default Preset)

```mermaid
flowchart LR
    A["Input Audio\n(Stereo / Hi-Fi)"] --> B["8 kHz Mono\n380-2950 Hz Bandpass\n+ 1.2 / 2.15 kHz Horn Peaks"]
    B --> C["12:1 PBX AGC\n+ PSTN Pink Hiss\n+ 150 Hz Mains Hum"]
    C --> D["+6 dB Hot Overdrive\n+ 6-bit Log Crush\n+ ITU-T G.711 A-law"]
    D --> E["2-bit G.726 ADPCM\n(16 kbps Trunk)"]
    E --> F["AMR-NB Vocoder\n(4.75 kbps Cellular)"]
    F --> G["MPEG-2.5 Layer III\n8 kbps Mono MP3"]
```

1. **PSTN Passband & Plastic Receiver Resonance:** Downmixed to `8,000 Hz` mono, brickwalled to `380–2,950 Hz`, with harsh `+7.5 dB @ 1.2 kHz` and `+5.0 dB @ 2.15 kHz` handset speaker peaks.
2. **2006 PBX Music-on-Hold Box:** Aggressive `12:1` automatic gain control pumps PSTN line hiss and subtle UK 50 Hz mains 3rd-harmonic hum (`150 Hz`) up during quiet *piano* repeats while slamming *forte* peaks into `+6 dB` overdrive and `6-bit` logarithmic quantization crush.
3. **Multi-Hop Telecom Transcode:** Cascaded sequentially through European **ITU-T G.711 A-law** → **2-bit G.726 ADPCM (`16 kbps`)** → **OpenCORE AMR-NB (`4.75 kbps` ACELP speech vocoder)** → **MPEG-2.5 Layer III (`8 kbps` MP3)**.

## Requirements

- **Python 3.9+** (zero third-party Python dependencies — standard library only)
- **FFmpeg** (`ffmpeg` and `ffprobe` on `PATH`). Full builds (e.g. `winget install Gyan.FFmpeg`, `brew install ffmpeg`, or distro packages with `libopencore-amrnb` / `libgsm` / `libmp3lame`) enable every telecom codec hop; minimal builds degrade gracefully with automatic fallbacks unless `--strict-codecs` is passed.

## Quickstart

```bash
# Run directly without installing
python bitrate_destroyer.py song.flac

# Or install as a CLI command
pip install .
bitrate-destroyer song.flac -o hold_queue.mp3
```

## Desktop & Web GUI (`HOLD-LINE 2006`)

Prefer drag-and-drop over the terminal? The [`gui/`](gui/README.md) folder ships a standalone **Rust + Tauri v2** 2006 PBX switchboard (with an optional `--web` local browser mode) that runs completely locally on your device using your system FFmpeg — zero cloud uploads, zero Python required at runtime.

![HOLD-LINE 2006 — Bitrate Destroyer PBX](assets/gui.png)

- **Drag & Drop Caller Queue**: Single track or multi-file batch with per-caller selection, removal, and waveform region trimming.
- **Instant ⚡ 5s Preview & A/B Line Monitor**: Flip live between Clean Original and Destroyed Hold Line while watching the dot-matrix LCD spectrum collapse.
- **Extras**: Keep-Video MP4 mode, Cellular Signal Strength ("Tunnel Mode"), periodic Hold Chimes, custom Operator Interruption clips, optional Engineer/Torture Rack (Settings), DTMF keypad SFX, and shareable thermal **Destruction Receipts**.

```bash
# Native desktop window (requires Rust toolchain + FFmpeg on PATH)
cd gui
cargo run -p bitrate-destroyer-gui

# Or launch the local browser console on http://127.0.0.1:4747
cargo run -p bitrate-destroyer-gui -- --web
```

See [`gui/README.md`](gui/README.md) for release builds (`SHA256SUMS.txt`), security headers, and TLS/Cloudflare Tunnel notes.

## Presets

| Preset | Default MP3 | Vibe | Chain |
| :--- | :---: | :--- | :--- |
| `dvla-dwp` *(default)* | `8k` | *"You are caller number 47"* | `A-law` → `2-bit G.726` → `4.75k AMR-NB` → `8k MP3` |
| `nuclear` | `8k` | *"Your call will be answered in approx. 4 hours"* | `420–2,650 Hz`, `+9 dB`, 5-bit, `A-law` → `G.726` → `GSM` → `AMR-NB` → `8k MP3` |
| `nokia-3310` | `16k` | *"Blasted on speakerphone at the back of the bus"* | `A-law` → `13k GSM 06.10` → `16k MP3` |
| `office-pbx` | `24k` | *"Please hold while I put you through to Brenda"* | `300–3,400 Hz`, `A-law` → `3-bit G.726` → `24k MP3` |

## Build Your Own Torture

| Flag | Purpose |
| :--- | :--- |
| `-p, --preset` | Choose `dvla-dwp` (default), `nuclear`, `nokia-3310`, or `office-pbx` |
| `-b, --bitrate` | Override output MP3 bitrate (`8k`–`64k`) |
| `-f, --format` | Export as `mp3` (default), raw `amr` (AMR-NB), or `wav` (G.711 A-law) |
| `--chime-every SECONDS` | Inject a subtle two-tone PBX hold chime every `N` seconds (crunched through the codecs) |
| `--loop-seconds SECONDS` | Trim abruptly to the opening `N` seconds (e.g. `30`) |
| `--loops COUNT` | Repeat the trimmed loop `COUNT` times |
| `--bitrate-only`, `--no-chain` | Skip the telecom DSP/codec chain for plain low-bitrate A/B comparison |
| `--overdrive-db`, `--crush-bits` | Tune hot-input clipping and logarithmic quantization crush (`3`–`16`) |
| `--amr-rate`, `--g726-bits`, `--gsm` / `--no-gsm` | Override individual telecom codec hops |
| `--no-hiss`, `--no-hum` | Strip PSTN pink line hiss or `150 Hz` mains hum |
| `--strict-codecs` | Error instead of falling back if optional FFmpeg codecs are missing |
| `--dry-run` | Print the exact FFmpeg command pipeline without encoding |

### Examples

```bash
# Abrupt 30-second repeating PBX loop (repeated 4 times = 2:00)
python bitrate_destroyer.py vivaldi_spring.ogg --loop-seconds 30 --loops 4 -o dwp_loop.mp3

# Add a periodic two-tone PBX hold chime every 15 seconds
python bitrate_destroyer.py track.wav --chime-every 15 -o hold_with_chime.mp3

# Keep the DVLA / DWP codec torture but export at 24 kbps MP3
python bitrate_destroyer.py track.wav --preset dvla-dwp --bitrate 24k

# Export directly as raw cellular AMR-NB or G.711 A-law WAV
python bitrate_destroyer.py track.wav --format amr -o hold.amr
python bitrate_destroyer.py track.wav --format wav -o hold_alaw.wav

# Plain low-bitrate MP3 (skip the telecom DSP/codec chain for A/B comparison)
python bitrate_destroyer.py track.wav --bitrate-only --bitrate 8k -o plain_8k.mp3

# Batch-destroy an entire folder into ./destroyed/
python bitrate_destroyer.py ./tracks/*.mp3 -o ./destroyed/
```

## Running Tests

```bash
python -m unittest discover -s tests -v
```

> [!NOTE]
> Raw AMR-NB encoding (`--format amr` / `libopencore_amrnb`) is environment-dependent across FFmpeg builds: `test_output_format_amr` runs whenever `libopencore_amrnb` is present and skips otherwise, while `test_amr_fallback_path_and_strict_mode` always verifies fallback and `--strict-codecs` behavior unconditionally.

## License

- Code: [MIT License](LICENSE)
- Demo audio in [`samples/`](samples/ATTRIBUTION.md): [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/)
