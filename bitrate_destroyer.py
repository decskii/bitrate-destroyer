#!/usr/bin/env python3
"""bitrate-destroyer: Degrade any audio file into soul-crushing call-centre hold music.

Reproduces the multi-hop PSTN / 2000s PBX Music-on-Hold / cellular speech-vocoder
degradation chain (bandpass + plastic receiver resonance + aggressive AGC pumping +
line hiss & 50 Hz UK mains harmonic hum + logarithmic bit-crush + ITU-T G.711 A-law +
G.726 ADPCM + GSM 06.10 / OpenCORE AMR-NB + ultra-low-bitrate MPEG-2.5 Layer III MP3).
"""

from __future__ import annotations

import argparse
import contextlib
from dataclasses import dataclass, replace
import json
import math
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
from typing import Sequence

DEFAULT_PROBE_TIMEOUT_SEC = 60.0
DEFAULT_STAGE_TIMEOUT_SEC = 600.0
MAX_LOOPS = 1000
MAX_LOOP_SECONDS = 3600.0
MAX_TOTAL_LOOP_DURATION_SEC = 7200.0
MAX_CHIME_EVERY_SEC = 3600.0
MIN_OVERDRIVE_DB = -24.0
MAX_OVERDRIVE_DB = 36.0

VALID_MP3_BITRATES = ("8k", "16k", "24k", "32k", "40k", "48k", "56k", "64k")
VALID_OUTPUT_FORMATS = ("mp3", "amr", "wav")
VALID_AMR_RATES = (
    "4.75k",
    "5.15k",
    "5.9k",
    "6.7k",
    "7.4k",
    "7.95k",
    "10.2k",
    "12.2k",
    "none",
)


@dataclass(frozen=True)
class DegradationPreset:
    """DSP and codec-cascade parameters for a hold-music degradation profile."""

    name: str
    description: str
    sample_rate: int = 8000
    highpass_hz: int = 380
    lowpass_hz: int = 2950
    peak1_hz: int = 1200
    peak1_q: float = 1.1
    peak1_gain_db: float = 7.5
    peak2_hz: int = 2150
    peak2_q: float = 1.4
    peak2_gain_db: float = 5.0
    agc_threshold_db: float = -26.0
    agc_ratio: float = 12.0
    agc_attack_ms: float = 2.0
    agc_release_ms: float = 50.0
    agc_makeup_db: float = 1.5
    hiss_amplitude: float = 0.005
    hum_freq_hz: int = 150  # 3rd harmonic of 50 Hz UK mains (survives 300 Hz PSTN cut)
    hum_amplitude: float = 0.0025
    overdrive_db: float = 6.0
    crush_bits: int = 6
    use_alaw: bool = True
    g726_bits: int = 2  # 0 disables; 2 = 16 kbps, 3 = 24 kbps, 4 = 32 kbps
    use_gsm: bool = False
    amr_bitrate: str = "4.75k"  # "none" disables AMR-NB stage
    mp3_bitrate: str = "8k"


PRESETS: dict[str, DegradationPreset] = {
    "dvla-dwp": DegradationPreset(
        name="dvla-dwp",
        description=(
            "Authentic DVLA / DWP hold queue: 380-2950 Hz PSTN horn, "
            "12:1 PBX AGC, mains hum & hiss, 6-bit crush, A-law -> 2-bit G.726 -> "
            "4.75 kbps AMR-NB -> 8 kbps mono MP3."
        ),
    ),
    "nokia-3310": DegradationPreset(
        name="nokia-3310",
        description=(
            "2000s Nokia 3310 speakerphone on hold: 350-3200 Hz bandpass, 10:1 AGC, "
            "A-law -> 13 kbps GSM 06.10 Full Rate -> 16 kbps mono MP3."
        ),
        highpass_hz=350,
        lowpass_hz=3200,
        peak1_hz=1150,
        peak1_q=1.3,
        peak1_gain_db=6.0,
        peak2_hz=2150,
        peak2_q=1.5,
        peak2_gain_db=4.5,
        agc_threshold_db=-24.0,
        agc_ratio=10.0,
        agc_attack_ms=3.0,
        agc_release_ms=60.0,
        agc_makeup_db=1.0,
        hiss_amplitude=0.004,
        hum_amplitude=0.0,
        overdrive_db=4.5,
        crush_bits=7,
        g726_bits=0,
        use_gsm=True,
        amr_bitrate="none",
        mp3_bitrate="16k",
    ),
    "office-pbx": DegradationPreset(
        name="office-pbx",
        description=(
            "Office PBX Music-on-Hold trunk: 300-3400 Hz ITU-T passband, "
            "A-law -> 3-bit G.726 ADPCM (24 kbps) -> 24 kbps mono MP3."
        ),
        highpass_hz=300,
        lowpass_hz=3400,
        peak1_hz=1100,
        peak1_q=1.4,
        peak1_gain_db=4.0,
        peak2_hz=2200,
        peak2_q=1.6,
        peak2_gain_db=3.0,
        agc_threshold_db=-20.0,
        agc_ratio=6.0,
        agc_attack_ms=5.0,
        agc_release_ms=80.0,
        agc_makeup_db=0.5,
        hiss_amplitude=0.002,
        hum_amplitude=0.0,
        overdrive_db=2.5,
        crush_bits=8,
        g726_bits=3,
        use_gsm=False,
        amr_bitrate="none",
        mp3_bitrate="24k",
    ),
    "nuclear": DegradationPreset(
        name="nuclear",
        description=(
            "Maximum intelligible misery: narrow 420-2650 Hz horn, +9.0 dB hot clip, "
            "5-bit crush, A-law -> 2-bit G.726 -> GSM 06.10 -> 4.75k AMR-NB -> 8 kbps MP3."
        ),
        highpass_hz=420,
        lowpass_hz=2650,
        peak1_hz=1250,
        peak1_q=1.0,
        peak1_gain_db=9.0,
        peak2_hz=2050,
        peak2_q=1.2,
        peak2_gain_db=6.0,
        agc_threshold_db=-28.0,
        agc_ratio=16.0,
        agc_attack_ms=1.5,
        agc_release_ms=40.0,
        agc_makeup_db=2.0,
        hiss_amplitude=0.007,
        hum_amplitude=0.004,
        overdrive_db=9.0,
        crush_bits=5,
        g726_bits=2,
        use_gsm=True,
        amr_bitrate="4.75k",
        mp3_bitrate="8k",
    ),
}


def _load_shared_presets() -> None:
    """Sync CLI preset parameters from presets.json (repo root or installed wheel data dir)."""
    candidates = (
        Path(__file__).with_name("presets.json"),
        Path(sys.prefix) / "share" / "bitrate-destroyer" / "presets.json",
    )
    catalog_path = next((p for p in candidates if p.is_file()), None)
    if catalog_path is None:
        return
    try:
        raw = json.loads(catalog_path.read_text(encoding="utf-8"))
        for entry in raw.get("presets", []):
            pid = entry.get("id")
            if pid not in PRESETS:
                continue
            PRESETS[pid] = DegradationPreset(
                name=pid,
                description=str(entry.get("description", PRESETS[pid].description)),
                sample_rate=int(entry.get("sample_rate", 8000)),
                highpass_hz=int(entry.get("highpass_hz", 380)),
                lowpass_hz=int(entry.get("lowpass_hz", 2950)),
                peak1_hz=int(entry.get("peak1_hz", 1200)),
                peak1_q=float(entry.get("peak1_q", 1.1)),
                peak1_gain_db=float(entry.get("peak1_gain_db", 7.5)),
                peak2_hz=int(entry.get("peak2_hz", 2150)),
                peak2_q=float(entry.get("peak2_q", 1.4)),
                peak2_gain_db=float(entry.get("peak2_gain_db", 5.0)),
                agc_threshold_db=float(entry.get("agc_threshold_db", -26.0)),
                agc_ratio=float(entry.get("agc_ratio", 12.0)),
                agc_attack_ms=float(entry.get("agc_attack_ms", 2.0)),
                agc_release_ms=float(entry.get("agc_release_ms", 50.0)),
                agc_makeup_db=float(entry.get("agc_makeup_db", 1.5)),
                hiss_amplitude=float(entry.get("hiss_amplitude", 0.005)),
                hum_freq_hz=int(entry.get("hum_freq_hz", 150)),
                hum_amplitude=float(entry.get("hum_amplitude", 0.0025)),
                overdrive_db=float(entry.get("overdrive_db", 6.0)),
                crush_bits=int(entry.get("crush_bits", 6)),
                use_alaw=bool(entry.get("use_alaw", True)),
                g726_bits=int(entry.get("g726_bits", 2)),
                use_gsm=bool(entry.get("use_gsm", False)),
                amr_bitrate=str(entry.get("amr_bitrate", "4.75k")),
                mp3_bitrate=str(entry.get("mp3_bitrate", "8k")),
            )
    except (OSError, ValueError, TypeError, json.JSONDecodeError):
        # Standalone fallback: keep built-in PRESETS unchanged.
        return


_load_shared_presets()


@dataclass(frozen=True)
class AudioStats:
    """Probed media metadata for summary reporting."""

    duration_sec: float
    size_bytes: int
    bitrate_bps: int
    sample_rate: int
    channels: int
    codec_name: str


class BitrateDestroyerError(RuntimeError):
    """Raised when FFmpeg is missing or an audio processing step fails."""


def find_binary(name: str, explicit_path: str | None = None) -> str:
    """Locate ffmpeg or ffprobe binary on PATH or from an explicit override."""
    if explicit_path:
        resolved = shutil.which(explicit_path) or (
            explicit_path if Path(explicit_path).is_file() else None
        )
        if not resolved:
            raise BitrateDestroyerError(f"Binary not found at '{explicit_path}'.")
        return resolved

    resolved = shutil.which(name)
    if not resolved:
        raise BitrateDestroyerError(
            f"Required binary '{name}' was not found on PATH. "
            "Install FFmpeg (https://ffmpeg.org/download.html) and try again."
        )
    return resolved


def get_available_encoders(
    ffmpeg_bin: str, timeout_sec: float = DEFAULT_PROBE_TIMEOUT_SEC
) -> set[str]:
    """Query `ffmpeg -encoders` and return the set of supported audio encoder names."""
    try:
        proc = subprocess.run(
            [ffmpeg_bin, "-hide_banner", "-encoders"],
            capture_output=True,
            text=True,
            check=False,
            timeout=timeout_sec,
        )
    except subprocess.TimeoutExpired as exc:
        raise BitrateDestroyerError(
            f"Timed out querying FFmpeg encoders after {timeout_sec:.0f}s."
        ) from exc
    if proc.returncode != 0:
        raise BitrateDestroyerError(
            f"Failed to query FFmpeg encoders: {proc.stderr.strip()}"
        )

    encoders: set[str] = set()
    for line in proc.stdout.splitlines():
        match = re.match(r"^\s*[A-Z.]{6}\s+(\S+)\s+", line)
        if match:
            encoders.add(match.group(1))
    return encoders


def probe_audio(
    ffprobe_bin: str, path: Path, timeout_sec: float = DEFAULT_PROBE_TIMEOUT_SEC
) -> AudioStats:
    """Probe duration, stream codec, sample rate, channels, and bitrate via ffprobe."""
    resolved = path.resolve()
    try:
        proc = subprocess.run(
            [
                ffprobe_bin,
                "-v",
                "error",
                "-protocol_whitelist",
                "file,pipe",
                "-select_streams",
                "a:0",
                "-show_entries",
                "stream=codec_name,sample_rate,channels,bit_rate:format=duration,size,bit_rate",
                "-of",
                "json",
                str(resolved),
            ],
            capture_output=True,
            text=True,
            check=False,
            timeout=timeout_sec,
        )
    except subprocess.TimeoutExpired as exc:
        raise BitrateDestroyerError(
            f"ffprobe timed out on '{path}' after {timeout_sec:.0f}s."
        ) from exc
    if proc.returncode != 0:
        raise BitrateDestroyerError(
            f"ffprobe failed on '{path}': {proc.stderr.strip()}"
        )

    try:
        data = json.loads(proc.stdout or "{}")
    except json.JSONDecodeError as exc:
        raise BitrateDestroyerError(
            f"ffprobe returned invalid JSON for '{path}': {exc}"
        ) from exc
    streams = data.get("streams") or []
    if not streams:
        raise BitrateDestroyerError(f"No audio stream found in '{path}'.")

    stream = streams[0]
    fmt = data.get("format") or {}

    def _safe_float(val: object, default: float = 0.0) -> float:
        if val is None or val == "":
            return default
        try:
            parsed = float(val)
            return parsed if math.isfinite(parsed) else default
        except (ValueError, TypeError):
            return default

    def _safe_int(val: object, default: int = 0) -> int:
        if val is None or val == "":
            return default
        try:
            return int(val)
        except (ValueError, TypeError):
            try:
                parsed = float(val)
                return int(parsed) if math.isfinite(parsed) else default
            except (ValueError, TypeError):
                return default

    duration = max(0.0, _safe_float(fmt.get("duration"), 0.0))
    try:
        file_size = path.stat().st_size if path.is_file() else 0
    except OSError as exc:
        raise BitrateDestroyerError(
            f"Failed to read file metadata for '{path}': {exc}"
        ) from exc
    size_bytes = _safe_int(fmt.get("size"), 0) or file_size
    bitrate_bps = (
        _safe_int(stream.get("bit_rate"), 0)
        or _safe_int(fmt.get("bit_rate"), 0)
        or (int(size_bytes * 8 / duration) if duration > 0 else 0)
    )
    return AudioStats(
        duration_sec=duration,
        size_bytes=size_bytes,
        bitrate_bps=bitrate_bps,
        sample_rate=_safe_int(stream.get("sample_rate"), 0),
        channels=_safe_int(stream.get("channels"), 0),
        codec_name=str(stream.get("codec_name") or "unknown"),
    )


def build_chime_expr(interval_sec: float) -> str:
    """Build an FFmpeg aevalsrc expression for a periodic two-tone PBX hold chime."""
    t_mod = f"mod(t\\,{interval_sec:.3f})"
    # Two-note soft hold chime (C5 -> E5) starting after the first full interval
    note1 = f"between({t_mod}\\,0\\,0.14)*sin(2*PI*523.25*t)*exp(-10*{t_mod})"
    note2 = f"between({t_mod}\\,0.14\\,0.34)*sin(2*PI*659.25*t)*exp(-9*({t_mod}-0.14))"
    return f"gte(t\\,{interval_sec:.3f})*0.16*({note1}+{note2})"


def build_pstn_filtergraph(
    preset: DegradationPreset,
    duration_hint_sec: float,
    loop_seconds: float | None = None,
    loops: int = 1,
    chime_every: float | None = None,
) -> str:
    """Construct the FFmpeg filter_complex string for the analog PBX/PSTN front-end."""
    sr = preset.sample_rate
    noise_dur = max(duration_hint_sec + 10.0, 60.0)
    if loop_seconds is not None and loop_seconds > 0:
        noise_dur = max(loop_seconds * max(loops, 1) + 5.0, 30.0)

    input_chain: list[str] = []
    if loop_seconds is not None and loop_seconds > 0:
        input_chain.append(f"atrim=0:{loop_seconds:.3f}")
        input_chain.append("asetpts=PTS-STARTPTS")
        if loops > 1:
            # aloop size is in samples at the input's resampled rate, so resample first
            input_chain.insert(0, f"aformat=channel_layouts=mono:sample_rates={sr}")
            loop_samples = int(round(loop_seconds * sr))
            input_chain.append(f"aloop=loop={loops - 1}:size={loop_samples}")
        else:
            input_chain.append(f"aformat=channel_layouts=mono:sample_rates={sr}")
    else:
        input_chain.append(f"aformat=channel_layouts=mono:sample_rates={sr}")

    input_chain.extend(
        [
            f"highpass=f={preset.highpass_hz}:poles=2",
            f"lowpass=f={preset.lowpass_hz}:poles=2",
            (
                f"equalizer=f={preset.peak1_hz}:t=q:"
                f"w={preset.peak1_q:.2f}:g={preset.peak1_gain_db:.2f}"
            ),
            (
                f"equalizer=f={preset.peak2_hz}:t=q:"
                f"w={preset.peak2_q:.2f}:g={preset.peak2_gain_db:.2f}"
            ),
            (
                f"acompressor=threshold={preset.agc_threshold_db:.1f}dB:"
                f"ratio={preset.agc_ratio:.1f}:"
                f"attack={preset.agc_attack_ms:.1f}:"
                f"release={preset.agc_release_ms:.1f}:"
                f"makeup={preset.agc_makeup_db:.1f}dB"
            ),
        ]
    )

    branches = [f"[0:a]{','.join(input_chain)}[sig]"]
    mix_labels = ["[sig]"]

    if preset.hiss_amplitude > 0:
        hiss_hp = max(preset.highpass_hz - 30, 200)
        branches.append(
            f"anoisesrc=r={sr}:c=pink:a={preset.hiss_amplitude:.4f}:d={noise_dur:.1f},"
            f"highpass=f={hiss_hp},lowpass=f={preset.lowpass_hz}[hiss]"
        )
        mix_labels.append("[hiss]")

    if preset.hum_amplitude > 0:
        branches.append(
            f"sine=f={preset.hum_freq_hz}:r={sr}:d={noise_dur:.1f},"
            f"volume={preset.hum_amplitude:.4f}[hum]"
        )
        mix_labels.append("[hum]")

    if chime_every is not None and chime_every > 0:
        chime_expr = build_chime_expr(chime_every)
        branches.append(
            f"aevalsrc='{chime_expr}':s={sr}:d={noise_dur:.1f}[chime]"
        )
        mix_labels.append("[chime]")

    post_chain: list[str] = []
    if len(mix_labels) > 1:
        post_chain.append(
            f"{''.join(mix_labels)}amix=inputs={len(mix_labels)}:"
            "duration=first:dropout_transition=0:normalize=0"
        )
    else:
        # Strip [sig] label on single branch and attach post-processing directly
        branches[0] = f"[0:a]{','.join(input_chain)}"

    if preset.overdrive_db != 0.0:
        post_chain.append(f"volume={preset.overdrive_db:.2f}dB")

    if 1 <= preset.crush_bits < 16:
        post_chain.append(f"acrusher=bits={preset.crush_bits}:mode=log:aa=0")

    if len(mix_labels) > 1:
        return ";".join(branches + [",".join(post_chain)])
    return ",".join(branches + post_chain)


def build_bitrate_only_filtergraph(
    sample_rate: int,
    duration_hint_sec: float,
    loop_seconds: float | None = None,
    loops: int = 1,
    chime_every: float | None = None,
) -> str:
    """Minimal mono downmix filtergraph for A/B comparison without telecom processing."""
    noise_dur = max(duration_hint_sec + 10.0, 60.0)
    if loop_seconds is not None and loop_seconds > 0:
        noise_dur = max(loop_seconds * max(loops, 1) + 5.0, 30.0)

    input_chain: list[str] = [f"aformat=channel_layouts=mono:sample_rates={sample_rate}"]
    if loop_seconds is not None and loop_seconds > 0:
        input_chain.append(f"atrim=0:{loop_seconds:.3f}")
        input_chain.append("asetpts=PTS-STARTPTS")
        if loops > 1:
            loop_samples = int(round(loop_seconds * sample_rate))
            input_chain.append(f"aloop=loop={loops - 1}:size={loop_samples}")

    if chime_every is not None and chime_every > 0:
        chime_expr = build_chime_expr(chime_every)
        return (
            f"[0:a]{','.join(input_chain)}[sig];"
            f"aevalsrc='{chime_expr}':s={sample_rate}:d={noise_dur:.1f}[chime];"
            "[sig][chime]amix=inputs=2:duration=first:dropout_transition=0:normalize=0"
        )
    return ",".join(input_chain)


def resolve_mp3_encoder(encoders: set[str], strict: bool = False) -> str:
    """Pick the best available MP3 encoder in FFmpeg."""
    for candidate in ("libmp3lame", "libshine", "mp3_mf"):
        if candidate in encoders:
            return candidate
    if strict:
        raise BitrateDestroyerError(
            "No MP3 encoder (libmp3lame / libshine / mp3_mf) available in FFmpeg."
        )
    raise BitrateDestroyerError("FFmpeg installation lacks an MP3 audio encoder.")


def plan_pipeline_commands(
    ffmpeg_bin: str,
    input_path: Path,
    output_path: Path,
    work_dir: Path,
    preset: DegradationPreset,
    encoders: set[str],
    duration_hint_sec: float = 240.0,
    loop_seconds: float | None = None,
    loops: int = 1,
    strict_codecs: bool = False,
    title_tag: str | None = None,
    output_format: str = "mp3",
    bitrate_only: bool = False,
    chime_every: float | None = None,
) -> tuple[list[list[str]], list[str]]:
    """Build the ordered sequence of FFmpeg commands for the codec cascade.

    Returns (commands, warnings).
    """
    warnings: list[str] = []
    commands: list[list[str]] = []
    sr = str(preset.sample_rate)

    if bitrate_only:
        filtergraph = build_bitrate_only_filtergraph(
            sample_rate=preset.sample_rate,
            duration_hint_sec=duration_hint_sec,
            loop_seconds=loop_seconds,
            loops=loops,
            chime_every=chime_every,
        )
        mode_label = f"bitrate-only {preset.mp3_bitrate}"
        if output_format == "amr":
            if "libopencore_amrnb" not in encoders:
                raise BitrateDestroyerError(
                    "FFmpeg lacks 'libopencore_amrnb' encoder required for --format amr."
                )
            amr_out_rate = preset.amr_bitrate if preset.amr_bitrate != "none" else "4.75k"
            commands.append(
                [
                    ffmpeg_bin,
                    "-y",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-protocol_whitelist",
                    "file,pipe",
                    "-i",
                    str(input_path),
                    "-filter_complex",
                    filtergraph,
                    "-vn",
                    "-map_metadata",
                    "-1",
                    "-c:a",
                    "libopencore_amrnb",
                    "-b:a",
                    amr_out_rate,
                    "-ar",
                    "8000",
                    "-ac",
                    "1",
                    str(output_path),
                ]
            )
            return commands, warnings
        if output_format == "wav":
            wav_codec = "pcm_alaw" if "pcm_alaw" in encoders else "pcm_s16le"
            if wav_codec != "pcm_alaw":
                if strict_codecs:
                    raise BitrateDestroyerError("FFmpeg lacks required 'pcm_alaw' encoder.")
                warnings.append("'pcm_alaw' unavailable; falling back to 'pcm_s16le'.")
            commands.append(
                [
                    ffmpeg_bin,
                    "-y",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-protocol_whitelist",
                    "file,pipe",
                    "-i",
                    str(input_path),
                    "-filter_complex",
                    filtergraph,
                    "-vn",
                    "-map_metadata",
                    "-1",
                    "-c:a",
                    wav_codec,
                    "-ar",
                    sr,
                    "-ac",
                    "1",
                    str(output_path),
                ]
            )
            return commands, warnings

        mp3_encoder = resolve_mp3_encoder(encoders, strict=strict_codecs)
        metadata_args: list[str] = [
            "-metadata",
            f"comment=Processed by bitrate-destroyer (preset={preset.name}, {mode_label})",
        ]
        if title_tag:
            metadata_args.extend(["-metadata", f"title={title_tag}"])
        commands.append(
            [
                ffmpeg_bin,
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-protocol_whitelist",
                "file,pipe",
                "-i",
                str(input_path),
                "-filter_complex",
                filtergraph,
                "-vn",
                "-map_metadata",
                "-1",
                "-c:a",
                mp3_encoder,
                "-b:a",
                preset.mp3_bitrate,
                "-ar",
                sr,
                "-ac",
                "1",
                *metadata_args,
                str(output_path),
            ]
        )
        return commands, warnings

    filtergraph = build_pstn_filtergraph(
        preset=preset,
        duration_hint_sec=duration_hint_sec,
        loop_seconds=loop_seconds,
        loops=loops,
        chime_every=chime_every,
    )

    # Stage 1: Analog PBX front-end -> G.711 A-law (or 16-bit PCM fallback)
    stage1_codec = "pcm_alaw"
    if preset.use_alaw:
        if "pcm_alaw" not in encoders:
            if strict_codecs:
                raise BitrateDestroyerError("FFmpeg lacks required 'pcm_alaw' encoder.")
            warnings.append("'pcm_alaw' unavailable; falling back to 'pcm_s16le'.")
            stage1_codec = "pcm_s16le"
    else:
        stage1_codec = "pcm_s16le"

    current_file = work_dir / "01_pbx_alaw.wav"
    commands.append(
        [
            ffmpeg_bin,
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-i",
            str(input_path),
            "-filter_complex",
            filtergraph,
            "-c:a",
            stage1_codec,
            "-ar",
            sr,
            "-ac",
            "1",
            str(current_file),
        ]
    )

    # Stage 2: Optional ITU-T G.726 ADPCM hop (2-bit = 16 kbps, 3-bit = 24 kbps)
    want_g726_bits = preset.g726_bits
    use_gsm = preset.use_gsm
    amr_rate = preset.amr_bitrate

    # Graceful fallback if AMR-NB is requested on a minimal FFmpeg build
    if amr_rate != "none" and "libopencore_amrnb" not in encoders:
        if strict_codecs:
            raise BitrateDestroyerError(
                "FFmpeg lacks 'libopencore_amrnb' encoder (required with --strict-codecs)."
            )
        if "libgsm" in encoders:
            warnings.append(
                "'libopencore_amrnb' unavailable in FFmpeg; falling back to 'libgsm' (13 kbps GSM)."
            )
            use_gsm = True
        elif "g726" in encoders and want_g726_bits == 0:
            warnings.append(
                "'libopencore_amrnb' unavailable in FFmpeg; falling back to 2-bit 'g726' (16 kbps ADPCM)."
            )
            want_g726_bits = 2
        else:
            warnings.append(
                "'libopencore_amrnb' unavailable in FFmpeg; skipping AMR-NB vocoder hop."
            )
        amr_rate = "none"

    if want_g726_bits > 0:
        if "g726" in encoders:
            stage2_file = work_dir / "02_trunk_g726.wav"
            commands.append(
                [
                    ffmpeg_bin,
                    "-y",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-protocol_whitelist",
                    "file,pipe",
                    "-i",
                    str(current_file),
                    "-c:a",
                    "g726",
                    "-code_size",
                    str(want_g726_bits),
                    "-ar",
                    sr,
                    "-ac",
                    "1",
                    str(stage2_file),
                ]
            )
            current_file = stage2_file
        elif strict_codecs:
            raise BitrateDestroyerError("FFmpeg lacks required 'g726' encoder.")
        else:
            warnings.append("'g726' encoder unavailable; skipping G.726 ADPCM hop.")

    # Stage 3: Optional GSM 06.10 Full Rate (13 kbps) hop
    current_input_args: list[str] = [
        "-protocol_whitelist",
        "file,pipe",
        "-i",
        str(current_file),
    ]
    if use_gsm:
        if "libgsm" in encoders:
            stage3_file = work_dir / "03_cellular.gsm"
            commands.append(
                [
                    ffmpeg_bin,
                    "-y",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    *current_input_args,
                    "-c:a",
                    "libgsm",
                    "-ar",
                    "8000",
                    "-ac",
                    "1",
                    str(stage3_file),
                ]
            )
            current_file = stage3_file
            current_input_args = [
                "-protocol_whitelist",
                "file,pipe",
                "-f",
                "gsm",
                "-i",
                str(current_file),
            ]
        elif strict_codecs:
            raise BitrateDestroyerError("FFmpeg lacks required 'libgsm' encoder.")
        else:
            warnings.append("'libgsm' encoder unavailable; skipping GSM 06.10 hop.")

    # Stage 4: Optional OpenCORE AMR-NB cellular vocoder hop (4.75k - 12.2k)
    if amr_rate != "none":
        stage4_file = work_dir / "04_vocoder.amr"
        commands.append(
            [
                ffmpeg_bin,
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                *current_input_args,
                "-c:a",
                "libopencore_amrnb",
                "-b:a",
                amr_rate,
                "-ar",
                "8000",
                "-ac",
                "1",
                str(stage4_file),
            ]
        )
        current_file = stage4_file
        current_input_args = [
            "-protocol_whitelist",
            "file,pipe",
            "-i",
            str(current_file),
        ]

    # Stage 5: Final output encoding (mp3, amr, or G.711 A-law wav)
    if output_format == "amr":
        if "libopencore_amrnb" not in encoders:
            raise BitrateDestroyerError(
                "FFmpeg lacks 'libopencore_amrnb' encoder required for --format amr."
            )
        amr_out_rate = preset.amr_bitrate if preset.amr_bitrate != "none" else "4.75k"
        commands.append(
            [
                ffmpeg_bin,
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                *current_input_args,
                "-vn",
                "-map_metadata",
                "-1",
                "-c:a",
                "libopencore_amrnb",
                "-b:a",
                amr_out_rate,
                "-ar",
                "8000",
                "-ac",
                "1",
                str(output_path),
            ]
        )
        return commands, warnings

    if output_format == "wav":
        wav_codec = "pcm_alaw" if "pcm_alaw" in encoders else "pcm_s16le"
        if wav_codec != "pcm_alaw":
            if strict_codecs:
                raise BitrateDestroyerError("FFmpeg lacks required 'pcm_alaw' encoder.")
            warnings.append("'pcm_alaw' unavailable; falling back to 'pcm_s16le'.")
        commands.append(
            [
                ffmpeg_bin,
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                *current_input_args,
                "-vn",
                "-map_metadata",
                "-1",
                "-c:a",
                wav_codec,
                "-ar",
                sr,
                "-ac",
                "1",
                str(output_path),
            ]
        )
        return commands, warnings

    # Default: low-bitrate Mono MP3 output (<= 64 kbps, default 8 kbps)
    mp3_encoder = resolve_mp3_encoder(encoders, strict=strict_codecs)
    metadata_args: list[str] = [
        "-metadata",
        f"comment=Processed by bitrate-destroyer (preset={preset.name}, target={preset.mp3_bitrate})",
    ]
    if title_tag:
        metadata_args.extend(["-metadata", f"title={title_tag}"])

    commands.append(
        [
            ffmpeg_bin,
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            *current_input_args,
            "-vn",
            "-map_metadata",
            "-1",
            "-c:a",
            mp3_encoder,
            "-b:a",
            preset.mp3_bitrate,
            "-ar",
            sr,
            "-ac",
            "1",
            *metadata_args,
            str(output_path),
        ]
    )

    return commands, warnings


def destroy_audio_file(
    input_path: Path,
    output_path: Path,
    preset: DegradationPreset,
    ffmpeg_bin: str | None = None,
    ffprobe_bin: str | None = None,
    loop_seconds: float | None = None,
    loops: int = 1,
    strict_codecs: bool = False,
    dry_run: bool = False,
    verbose: bool = False,
    output_format: str = "mp3",
    bitrate_only: bool = False,
    chime_every: float | None = None,
    stage_timeout_sec: float = DEFAULT_STAGE_TIMEOUT_SEC,
) -> tuple[AudioStats | None, AudioStats | None, list[str]]:
    """Run the full hold-music degradation cascade on a single input audio/video file."""
    if not input_path.is_file():
        raise BitrateDestroyerError(f"Input file does not exist: '{input_path}'")

    resolved_input = input_path.resolve()
    resolved_output = output_path.resolve()
    ffmpeg_exe = find_binary("ffmpeg", ffmpeg_bin)
    ffprobe_exe = find_binary("ffprobe", ffprobe_bin)
    encoders = get_available_encoders(ffmpeg_exe)
    in_stats = probe_audio(ffprobe_exe, resolved_input)

    try:
        resolved_output.parent.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise BitrateDestroyerError(
            f"Failed to create output directory '{resolved_output.parent}': {exc}"
        ) from exc

    if dry_run:
        with tempfile.TemporaryDirectory(prefix="bitrate_destroyer_") as tmp:
            commands, warnings = plan_pipeline_commands(
                ffmpeg_bin=ffmpeg_exe,
                input_path=resolved_input,
                output_path=resolved_output,
                work_dir=Path(tmp),
                preset=preset,
                encoders=encoders,
                duration_hint_sec=in_stats.duration_sec,
                loop_seconds=loop_seconds,
                loops=loops,
                strict_codecs=strict_codecs,
                title_tag=f"{input_path.stem} [{preset.name} {preset.mp3_bitrate}]",
                output_format=output_format,
                bitrate_only=bitrate_only,
                chime_every=chime_every,
            )
            for idx, cmd in enumerate(commands, start=1):
                print(f"[dry-run stage {idx}/{len(commands)}] { _format_cmd(cmd) }")
            return in_stats, None, warnings

    # Transaction-style output: encode into a temp file in the destination directory,
    # verify it with ffprobe, then atomically replace resolved_output.
    staged_path: Path | None = None
    committed = False
    try:
        try:
            with tempfile.NamedTemporaryFile(
                dir=resolved_output.parent,
                prefix=".bitrate_destroyer_",
                suffix=resolved_output.suffix or f".{output_format}",
                delete=False,
            ) as staged_file:
                staged_path = Path(staged_file.name)
        except OSError as exc:
            raise BitrateDestroyerError(
                f"Failed to create staged output file in '{resolved_output.parent}': {exc}"
            ) from exc

        with tempfile.TemporaryDirectory(prefix="bitrate_destroyer_") as tmp:
            work_dir = Path(tmp)
            commands, warnings = plan_pipeline_commands(
                ffmpeg_bin=ffmpeg_exe,
                input_path=resolved_input,
                output_path=staged_path,
                work_dir=work_dir,
                preset=preset,
                encoders=encoders,
                duration_hint_sec=in_stats.duration_sec,
                loop_seconds=loop_seconds,
                loops=loops,
                strict_codecs=strict_codecs,
                title_tag=f"{input_path.stem} [{preset.name} {preset.mp3_bitrate}]",
                output_format=output_format,
                bitrate_only=bitrate_only,
                chime_every=chime_every,
            )

            for idx, cmd in enumerate(commands, start=1):
                if verbose:
                    print(
                        f"[stage {idx}/{len(commands)}] { _format_cmd(cmd) }",
                        file=sys.stderr,
                    )
                try:
                    proc = subprocess.run(
                        cmd,
                        capture_output=True,
                        text=True,
                        check=False,
                        timeout=stage_timeout_sec,
                    )
                except subprocess.TimeoutExpired as exc:
                    raise BitrateDestroyerError(
                        f"FFmpeg timed out at stage {idx}/{len(commands)} after {stage_timeout_sec:.0f}s."
                    ) from exc
                if proc.returncode != 0:
                    raise BitrateDestroyerError(
                        f"FFmpeg failed at stage {idx}/{len(commands)}:\n{proc.stderr.strip()}"
                    )

        out_stats = probe_audio(ffprobe_exe, staged_path)
        try:
            os.replace(staged_path, resolved_output)
            committed = True
        except OSError as exc:
            raise BitrateDestroyerError(
                f"Failed to commit output file '{resolved_output}': {exc}"
            ) from exc
    finally:
        if staged_path is not None and not committed:
            with contextlib.suppress(OSError):
                staged_path.unlink(missing_ok=True)

    return in_stats, out_stats, warnings


def _format_cmd(cmd: Sequence[str]) -> str:
    if os.name == "nt":
        return subprocess.list2cmdline(list(cmd))
    return " ".join(shlex.quote(part) for part in cmd)


def _format_size(num_bytes: int) -> str:
    if num_bytes < 1024:
        return f"{num_bytes} B"
    if num_bytes < 1024 * 1024:
        return f"{num_bytes / 1024:.1f} KB"
    return f"{num_bytes / (1024 * 1024):.2f} MB"


def resolve_output_path(
    input_path: Path,
    output_arg: Path | None,
    multi_input: bool,
    preset: DegradationPreset,
    output_format: str = "mp3",
) -> Path:
    """Determine output path for single-file or batch mode."""
    ext = f".{output_format.lower()}"
    if output_format == "mp3":
        default_name = f"{input_path.stem}_{preset.name}_{preset.mp3_bitrate}bps{ext}"
    else:
        default_name = f"{input_path.stem}_{preset.name}{ext}"
    if output_arg is None:
        return input_path.with_name(default_name)
    if multi_input or output_arg.is_dir() or str(output_arg).endswith(("/", "\\")):
        if output_arg.is_file():
            raise BitrateDestroyerError(
                f"Output path '{output_arg}' is an existing file; expected an output directory for batch mode."
            )
        return output_arg / default_name
    if output_arg.suffix.lower() != ext:
        return output_arg.with_suffix(ext)
    return output_arg


def build_arg_parser() -> argparse.ArgumentParser:
    """Create the CLI argument parser."""
    preset_help = "; ".join(f"{k}: {v.description}" for k, v in PRESETS.items())
    parser = argparse.ArgumentParser(
        prog="bitrate-destroyer",
        description=(
            "Degrade any audio file into soul-crushing <= 64 kbps call-centre / "
            "DVLA / DWP hold music while keeping the melody recognisable."
        ),
    )
    parser.add_argument(
        "inputs",
        nargs="+",
        type=Path,
        help="One or more input audio/video files (MP3, WAV, FLAC, OGG, M4A, MP4, etc.).",
    )
    parser.add_argument(
        "-o",
        "--output",
        type=Path,
        default=None,
        help="Output .mp3 file path (or output directory when processing multiple inputs).",
    )
    parser.add_argument(
        "-p",
        "--preset",
        choices=tuple(PRESETS.keys()),
        default="dvla-dwp",
        help=f"Degradation preset (default: dvla-dwp). Available: {preset_help}",
    )
    parser.add_argument(
        "-b",
        "--bitrate",
        choices=VALID_MP3_BITRATES,
        default=None,
        help="Override final MP3 bitrate (8k..64k; preset default is 8k for dvla-dwp).",
    )
    parser.add_argument(
        "--amr-rate",
        choices=VALID_AMR_RATES,
        default=None,
        help="Override AMR-NB cellular vocoder bitrate (4.75k..12.2k, or 'none' to bypass).",
    )
    parser.add_argument(
        "--g726-bits",
        type=int,
        choices=(0, 2, 3, 4),
        default=None,
        help="Override ITU-T G.726 ADPCM bits per sample (2=16k, 3=24k, 4=32k, 0=bypass).",
    )
    parser.add_argument(
        "--gsm",
        dest="use_gsm",
        action="store_true",
        default=None,
        help="Force-enable the 13 kbps GSM 06.10 cellular transcode stage.",
    )
    parser.add_argument(
        "--no-gsm",
        dest="use_gsm",
        action="store_false",
        help="Disable the 13 kbps GSM 06.10 cellular transcode stage.",
    )
    parser.add_argument(
        "--overdrive-db",
        type=float,
        default=None,
        help="Override PBX hot-input overdrive gain in dB (e.g. 8.0).",
    )
    parser.add_argument(
        "--crush-bits",
        type=int,
        choices=range(3, 17),
        metavar="{3..16}",
        default=None,
        help="Override logarithmic quantization bit depth (16 disables bit-crushing).",
    )
    parser.add_argument(
        "--no-hiss",
        action="store_true",
        help="Disable synthetic PSTN pink line hiss.",
    )
    parser.add_argument(
        "--no-hum",
        action="store_true",
        help="Disable 150 Hz (50 Hz UK mains 3rd-harmonic) background hum.",
    )
    parser.add_argument(
        "-f",
        "--format",
        choices=VALID_OUTPUT_FORMATS,
        default="mp3",
        help="Output format: 'mp3' (default), 'amr' (raw AMR-NB), or 'wav' (G.711 A-law).",
    )
    parser.add_argument(
        "--bitrate-only",
        "--no-chain",
        dest="bitrate_only",
        action="store_true",
        help="Skip telecom DSP/codec chain for plain low-bitrate A/B comparison.",
    )
    parser.add_argument(
        "--chime-every",
        type=float,
        default=None,
        metavar="SECONDS",
        help="Inject a subtle two-tone PBX hold chime every N seconds (e.g. 15).",
    )
    parser.add_argument(
        "--loop-seconds",
        type=float,
        default=None,
        help="Trim to the opening N seconds (e.g. 30 for an authentic abrupt DWP loop).",
    )
    parser.add_argument(
        "--loops",
        type=int,
        default=1,
        help="Number of times to repeat the --loop-seconds snippet (default: 1).",
    )
    parser.add_argument(
        "--strict-codecs",
        action="store_true",
        help="Fail instead of falling back if optional telecom codecs (AMR-NB/GSM/G.726) are missing.",
    )
    parser.add_argument(
        "--ffmpeg",
        default=None,
        help="Explicit path to ffmpeg executable.",
    )
    parser.add_argument(
        "--ffprobe",
        default=None,
        help="Explicit path to ffprobe executable.",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print the planned FFmpeg command pipeline without encoding.",
    )
    parser.add_argument(
        "-v",
        "--verbose",
        action="store_true",
        help="Log every FFmpeg stage command to stderr.",
    )
    return parser


def apply_cli_overrides(
    base: DegradationPreset, args: argparse.Namespace
) -> DegradationPreset:
    """Apply optional CLI flag overrides on top of a named preset."""
    updated = base
    if args.bitrate is not None:
        updated = replace(updated, mp3_bitrate=args.bitrate)
    if args.amr_rate is not None:
        updated = replace(updated, amr_bitrate=args.amr_rate)
    if args.g726_bits is not None:
        updated = replace(updated, g726_bits=args.g726_bits)
    if args.use_gsm is not None:
        updated = replace(updated, use_gsm=args.use_gsm)
    if args.overdrive_db is not None:
        updated = replace(updated, overdrive_db=args.overdrive_db)
    if args.crush_bits is not None:
        updated = replace(updated, crush_bits=args.crush_bits)
    if args.no_hiss:
        updated = replace(updated, hiss_amplitude=0.0)
    if args.no_hum:
        updated = replace(updated, hum_amplitude=0.0)
    return updated


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entrypoint."""
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.loop_seconds is not None and (
        not math.isfinite(args.loop_seconds)
        or args.loop_seconds <= 0
        or args.loop_seconds > MAX_LOOP_SECONDS
    ):
        parser.error(
            f"--loop-seconds must be a finite number between 0 and {MAX_LOOP_SECONDS:.0f}."
        )
    if args.loops < 1 or args.loops > MAX_LOOPS:
        parser.error(f"--loops must be between 1 and {MAX_LOOPS}.")
    if (
        args.loop_seconds is not None
        and args.loop_seconds * args.loops > MAX_TOTAL_LOOP_DURATION_SEC
    ):
        parser.error(
            f"Total looped duration (--loop-seconds * --loops) cannot exceed {MAX_TOTAL_LOOP_DURATION_SEC:.0f}s."
        )
    if args.chime_every is not None and (
        not math.isfinite(args.chime_every)
        or args.chime_every <= 0
        or args.chime_every > MAX_CHIME_EVERY_SEC
    ):
        parser.error(
            f"--chime-every must be a finite number between 0 and {MAX_CHIME_EVERY_SEC:.0f}."
        )
    if args.overdrive_db is not None and (
        not math.isfinite(args.overdrive_db)
        or not (MIN_OVERDRIVE_DB <= args.overdrive_db <= MAX_OVERDRIVE_DB)
    ):
        parser.error(
            f"--overdrive-db must be a finite number between {MIN_OVERDRIVE_DB} and {MAX_OVERDRIVE_DB}."
        )

    preset = apply_cli_overrides(PRESETS[args.preset], args)
    multi = len(args.inputs) > 1

    try:
        for input_path in args.inputs:
            out_path = resolve_output_path(
                input_path,
                args.output,
                multi,
                preset,
                output_format=args.format,
            )
            if not args.dry_run and input_path.resolve() == out_path.resolve():
                raise BitrateDestroyerError(
                    f"Output path '{out_path}' must differ from input path."
                )

            in_stats, out_stats, warnings = destroy_audio_file(
                input_path=input_path,
                output_path=out_path,
                preset=preset,
                ffmpeg_bin=args.ffmpeg,
                ffprobe_bin=args.ffprobe,
                loop_seconds=args.loop_seconds,
                loops=args.loops,
                strict_codecs=args.strict_codecs,
                dry_run=args.dry_run,
                verbose=args.verbose,
                output_format=args.format,
                bitrate_only=args.bitrate_only,
                chime_every=args.chime_every,
            )

            for warning in warnings:
                print(f"warning: {warning}", file=sys.stderr)

            if out_stats is not None and in_stats is not None:
                ratio = (
                    in_stats.size_bytes / out_stats.size_bytes
                    if out_stats.size_bytes > 0
                    else 0.0
                )
                print(
                    f"{input_path.name} -> {out_path}\n"
                    f"  preset : {preset.name}\n"
                    f"  input  : {in_stats.codec_name}, {in_stats.sample_rate} Hz, "
                    f"{in_stats.channels} ch, {in_stats.bitrate_bps / 1000:.1f} kbps "
                    f"({_format_size(in_stats.size_bytes)})\n"
                    f"  output : {out_stats.codec_name}, {out_stats.sample_rate} Hz, "
                    f"{out_stats.channels} ch, {out_stats.bitrate_bps / 1000:.2f} kbps "
                    f"({_format_size(out_stats.size_bytes)}, {ratio:.1f}x smaller)"
                )
    except BitrateDestroyerError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
