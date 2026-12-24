//! Core DSP filtergraph & multi-hop FFmpeg telecom codec pipeline for bitrate-destroyer.
//!
//! Faithful Rust port of `bitrate_destroyer.py` with zero Python runtime dependency.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;
use thiserror::Error;

pub const VALID_MP3_BITRATES: &[&str] = &["8k", "16k", "24k", "32k", "40k", "48k", "56k", "64k"];
pub const VALID_OUTPUT_FORMATS: &[&str] = &["mp3", "amr", "wav"];
pub const VALID_AMR_RATES: &[&str] = &[
    "4.75k", "5.15k", "5.9k", "6.7k", "7.4k", "7.95k", "10.2k", "12.2k", "none",
];

#[derive(Debug, Error)]
pub enum DestroyerError {
    #[error("{0}")]
    Message(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, DestroyerError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DegradationPreset {
    pub id: String,
    pub label: String,
    pub tagline: String,
    pub description: String,
    pub sample_rate: u32,
    pub highpass_hz: u32,
    pub lowpass_hz: u32,
    pub peak1_hz: u32,
    pub peak1_q: f64,
    pub peak1_gain_db: f64,
    pub peak2_hz: u32,
    pub peak2_q: f64,
    pub peak2_gain_db: f64,
    pub agc_threshold_db: f64,
    pub agc_ratio: f64,
    pub agc_attack_ms: f64,
    pub agc_release_ms: f64,
    pub agc_makeup_db: f64,
    pub hiss_amplitude: f64,
    pub hum_freq_hz: u32,
    pub hum_amplitude: f64,
    pub overdrive_db: f64,
    pub crush_bits: u32,
    pub use_alaw: bool,
    pub g726_bits: u32,
    pub use_gsm: bool,
    pub amr_bitrate: String,
    pub mp3_bitrate: String,
}

impl DegradationPreset {
    pub fn hold_queue() -> Self {
        Self {
            id: "hold-queue".into(),
            label: "Hold Queue 2006".into(),
            tagline: "You are currently caller number 47 in the queue.".into(),
            description: "Authentic 2006 call-centre hold queue: 380-2950 Hz PSTN horn, 12:1 PBX AGC, mains hum & hiss, 6-bit crush, A-law -> 2-bit G.726 -> 4.75 kbps AMR-NB -> 8 kbps mono MP3.".into(),
            sample_rate: 8000,
            highpass_hz: 380,
            lowpass_hz: 2950,
            peak1_hz: 1200,
            peak1_q: 1.1,
            peak1_gain_db: 7.5,
            peak2_hz: 2150,
            peak2_q: 1.4,
            peak2_gain_db: 5.0,
            agc_threshold_db: -26.0,
            agc_ratio: 12.0,
            agc_attack_ms: 2.0,
            agc_release_ms: 50.0,
            agc_makeup_db: 1.5,
            hiss_amplitude: 0.005,
            hum_freq_hz: 150,
            hum_amplitude: 0.0025,
            overdrive_db: 6.0,
            crush_bits: 6,
            use_alaw: true,
            g726_bits: 2,
            use_gsm: false,
            amr_bitrate: "4.75k".into(),
            mp3_bitrate: "8k".into(),
        }
    }

    pub fn nuclear() -> Self {
        Self {
            id: "nuclear".into(),
            label: "Nuclear".into(),
            tagline: "Your call will be answered in approx. 4 hours.".into(),
            description: "Maximum intelligible misery: narrow 420-2650 Hz horn, +9.0 dB hot clip, 5-bit crush, A-law -> 2-bit G.726 -> GSM 06.10 -> 4.75k AMR-NB -> 8 kbps MP3.".into(),
            sample_rate: 8000,
            highpass_hz: 420,
            lowpass_hz: 2650,
            peak1_hz: 1250,
            peak1_q: 1.0,
            peak1_gain_db: 9.0,
            peak2_hz: 2050,
            peak2_q: 1.2,
            peak2_gain_db: 6.0,
            agc_threshold_db: -28.0,
            agc_ratio: 16.0,
            agc_attack_ms: 1.5,
            agc_release_ms: 40.0,
            agc_makeup_db: 2.0,
            hiss_amplitude: 0.007,
            hum_freq_hz: 150,
            hum_amplitude: 0.004,
            overdrive_db: 9.0,
            crush_bits: 5,
            use_alaw: true,
            g726_bits: 2,
            use_gsm: true,
            amr_bitrate: "4.75k".into(),
            mp3_bitrate: "8k".into(),
        }
    }

    pub fn nokia_3310() -> Self {
        Self {
            id: "nokia-3310".into(),
            label: "Nokia 3310".into(),
            tagline: "Blasted on speakerphone at the back of the bus.".into(),
            description: "2000s Nokia 3310 speakerphone on hold: 350-3200 Hz bandpass, 10:1 AGC, A-law -> 13 kbps GSM 06.10 Full Rate -> 16 kbps mono MP3.".into(),
            sample_rate: 8000,
            highpass_hz: 350,
            lowpass_hz: 3200,
            peak1_hz: 1150,
            peak1_q: 1.3,
            peak1_gain_db: 6.0,
            peak2_hz: 2150,
            peak2_q: 1.5,
            peak2_gain_db: 4.5,
            agc_threshold_db: -24.0,
            agc_ratio: 10.0,
            agc_attack_ms: 3.0,
            agc_release_ms: 60.0,
            agc_makeup_db: 1.0,
            hiss_amplitude: 0.004,
            hum_freq_hz: 150,
            hum_amplitude: 0.0,
            overdrive_db: 4.5,
            crush_bits: 7,
            use_alaw: true,
            g726_bits: 0,
            use_gsm: true,
            amr_bitrate: "none".into(),
            mp3_bitrate: "16k".into(),
        }
    }

    pub fn office_pbx() -> Self {
        Self {
            id: "office-pbx".into(),
            label: "Office PBX".into(),
            tagline: "Please hold while I put you through to Brenda.".into(),
            description: "Office PBX Music-on-Hold trunk: 300-3400 Hz ITU-T passband, A-law -> 3-bit G.726 ADPCM (24 kbps) -> 24 kbps mono MP3.".into(),
            sample_rate: 8000,
            highpass_hz: 300,
            lowpass_hz: 3400,
            peak1_hz: 1100,
            peak1_q: 1.4,
            peak1_gain_db: 4.0,
            peak2_hz: 2200,
            peak2_q: 1.6,
            peak2_gain_db: 3.0,
            agc_threshold_db: -20.0,
            agc_ratio: 6.0,
            agc_attack_ms: 5.0,
            agc_release_ms: 80.0,
            agc_makeup_db: 0.5,
            hiss_amplitude: 0.002,
            hum_freq_hz: 150,
            hum_amplitude: 0.0,
            overdrive_db: 2.5,
            crush_bits: 8,
            use_alaw: true,
            g726_bits: 3,
            use_gsm: false,
            amr_bitrate: "none".into(),
            mp3_bitrate: "24k".into(),
        }
    }
}

pub fn all_presets() -> Vec<DegradationPreset> {
    vec![
        DegradationPreset::hold_queue(),
        DegradationPreset::nuclear(),
        DegradationPreset::nokia_3310(),
        DegradationPreset::office_pbx(),
    ]
}

pub fn get_preset(id: &str) -> Result<DegradationPreset> {
    match id {
        "hold-queue" | "dvla-dwp" => Ok(DegradationPreset::hold_queue()),
        "nuclear" => Ok(DegradationPreset::nuclear()),
        "nokia-3310" => Ok(DegradationPreset::nokia_3310()),
        "office-pbx" => Ok(DegradationPreset::office_pbx()),
        other => Err(DestroyerError::Message(format!("Unknown preset '{other}'."))),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DestroyOptions {
    pub preset: String,
    pub bitrate: Option<String>,
    pub output_format: Option<String>,
    pub loop_seconds: Option<f64>,
    pub loops: Option<u32>,
    pub chime_every: Option<f64>,
    pub bitrate_only: bool,
    pub overdrive_db: Option<f64>,
    pub crush_bits: Option<u32>,
    pub amr_rate: Option<String>,
    pub g726_bits: Option<u32>,
    pub use_gsm: Option<bool>,
    pub no_hiss: bool,
    pub no_hum: bool,
    pub strict_codecs: bool,
    pub ffmpeg_path: Option<String>,
    pub ffprobe_path: Option<String>,
}

impl DestroyOptions {
    pub fn resolve_preset(&self) -> Result<DegradationPreset> {
        let mut p = get_preset(if self.preset.is_empty() {
            "hold-queue"
        } else {
            &self.preset
        })?;

        if let Some(ref br) = self.bitrate {
            if !VALID_MP3_BITRATES.contains(&br.as_str()) {
                return Err(DestroyerError::Message(format!(
                    "Invalid MP3 bitrate '{br}'. Allowed: {}",
                    VALID_MP3_BITRATES.join(", ")
                )));
            }
            p.mp3_bitrate = br.clone();
        }
        if let Some(od) = self.overdrive_db {
            p.overdrive_db = od.clamp(-12.0, 24.0);
        }
        if let Some(cb) = self.crush_bits {
            p.crush_bits = cb.clamp(3, 16);
        }
        if let Some(ref amr) = self.amr_rate {
            if !VALID_AMR_RATES.contains(&amr.as_str()) {
                return Err(DestroyerError::Message(format!(
                    "Invalid AMR rate '{amr}'."
                )));
            }
            p.amr_bitrate = amr.clone();
        }
        if let Some(g) = self.g726_bits {
            if !matches!(g, 0 | 2 | 3 | 4) {
                return Err(DestroyerError::Message(format!(
                    "Invalid G.726 bits '{g}'. Allowed: 0, 2, 3, 4."
                )));
            }
            p.g726_bits = g;
        }
        if let Some(gsm) = self.use_gsm {
            p.use_gsm = gsm;
        }
        if self.no_hiss {
            p.hiss_amplitude = 0.0;
        }
        if self.no_hum {
            p.hum_amplitude = 0.0;
        }

        Ok(p)
    }

    pub fn resolved_format(&self) -> Result<String> {
        let fmt = self
            .output_format
            .as_deref()
            .unwrap_or("mp3")
            .to_lowercase();
        if !VALID_OUTPUT_FORMATS.contains(&fmt.as_str()) {
            return Err(DestroyerError::Message(format!(
                "Invalid output format '{fmt}'. Allowed: mp3, amr, wav."
            )));
        }
        Ok(fmt)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioStats {
    pub duration_sec: f64,
    pub size_bytes: u64,
    pub bitrate_bps: u64,
    pub sample_rate: u32,
    pub channels: u32,
    pub codec_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FfmpegHealth {
    pub ffmpeg_found: bool,
    pub ffprobe_found: bool,
    pub ffmpeg_path: Option<String>,
    pub ffprobe_path: Option<String>,
    pub ffmpeg_version: Option<String>,
    pub has_mp3: bool,
    pub has_alaw: bool,
    pub has_g726: bool,
    pub has_gsm: bool,
    pub has_amrnb: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DestroyResult {
    pub input_path: String,
    pub output_path: String,
    pub preset_id: String,
    pub output_format: String,
    pub in_stats: AudioStats,
    pub out_stats: AudioStats,
    pub warnings: Vec<String>,
    pub stages_run: usize,
}

fn hidden_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

pub fn find_binary(name: &str, explicit_path: Option<&str>) -> Result<PathBuf> {
    if let Some(explicit) = explicit_path.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Ok(p);
        }
        if let Ok(found) = which::which(explicit) {
            return Ok(found);
        }
        return Err(DestroyerError::Message(format!(
            "Binary not found at '{explicit}'."
        )));
    }

    which::which(name).map_err(|_| {
        DestroyerError::Message(format!(
            "Required binary '{name}' was not found on PATH. Install FFmpeg and try again."
        ))
    })
}

pub fn get_available_encoders(ffmpeg_bin: &Path) -> Result<HashSet<String>> {
    let output = hidden_command(ffmpeg_bin.to_string_lossy().as_ref())
        .args(["-hide_banner", "-encoders"])
        .output()?;

    if !output.status.success() {
        return Err(DestroyerError::Message(format!(
            "Failed to query FFmpeg encoders: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut encoders = HashSet::new();
    for line in stdout.lines() {
        let trimmed = line.trim_start();
        let mut parts = trimmed.split_whitespace();
        if let (Some(flags), Some(name)) = (parts.next(), parts.next()) {
            if flags.len() == 6 && flags.chars().all(|c| c.is_ascii_uppercase() || c == '.') {
                encoders.insert(name.to_string());
            }
        }
    }
    Ok(encoders)
}

pub fn check_ffmpeg_health(
    ffmpeg_override: Option<&str>,
    ffprobe_override: Option<&str>,
) -> FfmpegHealth {
    let ffmpeg_res = find_binary("ffmpeg", ffmpeg_override);
    let ffprobe_res = find_binary("ffprobe", ffprobe_override);

    let mut health = FfmpegHealth {
        ffmpeg_found: ffmpeg_res.is_ok(),
        ffprobe_found: ffprobe_res.is_ok(),
        ffmpeg_path: ffmpeg_res.as_ref().ok().map(|p| p.display().to_string()),
        ffprobe_path: ffprobe_res.as_ref().ok().map(|p| p.display().to_string()),
        ffmpeg_version: None,
        has_mp3: false,
        has_alaw: false,
        has_g726: false,
        has_gsm: false,
        has_amrnb: false,
        error: None,
    };

    if let Err(e) = &ffmpeg_res {
        health.error = Some(e.to_string());
        return health;
    }
    if let Err(e) = &ffprobe_res {
        health.error = Some(e.to_string());
    }

    if let Ok(ffmpeg_bin) = ffmpeg_res {
        if let Ok(out) = hidden_command(ffmpeg_bin.to_string_lossy().as_ref())
            .arg("-version")
            .output()
        {
            if let Some(first_line) = String::from_utf8_lossy(&out.stdout).lines().next() {
                health.ffmpeg_version = Some(first_line.trim().to_string());
            }
        }

        match get_available_encoders(&ffmpeg_bin) {
            Ok(enc) => {
                health.has_mp3 = enc.contains("libmp3lame")
                    || enc.contains("libshine")
                    || enc.contains("mp3_mf");
                health.has_alaw = enc.contains("pcm_alaw");
                health.has_g726 = enc.contains("g726");
                health.has_gsm = enc.contains("libgsm");
                health.has_amrnb = enc.contains("libopencore_amrnb");
            }
            Err(e) => {
                health.error = Some(e.to_string());
            }
        }
    }

    health
}

pub fn probe_audio(ffprobe_bin: &Path, path: &Path) -> Result<AudioStats> {
    let output = hidden_command(ffprobe_bin.to_string_lossy().as_ref())
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=codec_name,sample_rate,channels,bit_rate:format=duration,size,bit_rate",
            "-of",
            "json",
        ])
        .arg(path)
        .output()?;

    if !output.status.success() {
        return Err(DestroyerError::Message(format!(
            "ffprobe failed on '{}': {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    let data: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let streams = data
        .get("streams")
        .and_then(|v| v.as_array())
        .ok_or_else(|| {
            DestroyerError::Message(format!("No audio stream found in '{}'.", path.display()))
        })?;
    let stream = streams.first().ok_or_else(|| {
        DestroyerError::Message(format!("No audio stream found in '{}'.", path.display()))
    })?;
    let fmt = data.get("format");

    let parse_f64 = |v: Option<&serde_json::Value>| -> f64 {
        v.and_then(|x| {
            x.as_f64()
                .or_else(|| x.as_str().and_then(|s| s.parse::<f64>().ok()))
        })
        .unwrap_or(0.0)
    };
    let parse_u64 = |v: Option<&serde_json::Value>| -> u64 {
        v.and_then(|x| {
            x.as_u64()
                .or_else(|| x.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .unwrap_or(0)
    };

    let duration_sec = parse_f64(fmt.and_then(|f| f.get("duration")));
    let file_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let size_bytes = {
        let probed = parse_u64(fmt.and_then(|f| f.get("size")));
        if probed > 0 { probed } else { file_size }
    };
    let bitrate_bps = {
        let s_br = parse_u64(stream.get("bit_rate"));
        let f_br = parse_u64(fmt.and_then(|f| f.get("bit_rate")));
        if s_br > 0 {
            s_br
        } else if f_br > 0 {
            f_br
        } else if duration_sec > 0.0 {
            ((size_bytes as f64 * 8.0) / duration_sec) as u64
        } else {
            0
        }
    };

    Ok(AudioStats {
        duration_sec,
        size_bytes,
        bitrate_bps,
        sample_rate: parse_u64(stream.get("sample_rate")) as u32,
        channels: parse_u64(stream.get("channels")) as u32,
        codec_name: stream
            .get("codec_name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string(),
    })
}

pub fn build_chime_expr(interval_sec: f64) -> String {
    let t_mod = format!("mod(t\\,{interval_sec:.3})");
    let note1 = format!("between({t_mod}\\,0\\,0.14)*sin(2*PI*523.25*t)*exp(-10*{t_mod})");
    let note2 =
        format!("between({t_mod}\\,0.14\\,0.34)*sin(2*PI*659.25*t)*exp(-9*({t_mod}-0.14))");
    format!("gte(t\\,{interval_sec:.3})*0.16*({note1}+{note2})")
}

pub fn build_pstn_filtergraph(
    preset: &DegradationPreset,
    duration_hint_sec: f64,
    loop_seconds: Option<f64>,
    loops: u32,
    chime_every: Option<f64>,
) -> String {
    let sr = preset.sample_rate;
    let mut noise_dur = (duration_hint_sec + 10.0).max(60.0);
    if let Some(ls) = loop_seconds.filter(|&v| v > 0.0) {
        noise_dur = (ls * f64::from(loops.max(1)) + 5.0).max(30.0);
    }

    let mut input_chain: Vec<String> = Vec::new();
    if let Some(ls) = loop_seconds.filter(|&v| v > 0.0) {
        if loops > 1 {
            input_chain.push(format!("aformat=channel_layouts=mono:sample_rates={sr}"));
            input_chain.push(format!("atrim=0:{ls:.3}"));
            input_chain.push("asetpts=PTS-STARTPTS".into());
            let loop_samples = (ls * f64::from(sr)).round() as u64;
            input_chain.push(format!("aloop=loop={}:size={loop_samples}", loops - 1));
        } else {
            input_chain.push(format!("atrim=0:{ls:.3}"));
            input_chain.push("asetpts=PTS-STARTPTS".into());
            input_chain.push(format!("aformat=channel_layouts=mono:sample_rates={sr}"));
        }
    } else {
        input_chain.push(format!("aformat=channel_layouts=mono:sample_rates={sr}"));
    }

    input_chain.extend([
        format!("highpass=f={}:poles=2", preset.highpass_hz),
        format!("lowpass=f={}:poles=2", preset.lowpass_hz),
        format!(
            "equalizer=f={}:t=q:w={:.2}:g={:.2}",
            preset.peak1_hz, preset.peak1_q, preset.peak1_gain_db
        ),
        format!(
            "equalizer=f={}:t=q:w={:.2}:g={:.2}",
            preset.peak2_hz, preset.peak2_q, preset.peak2_gain_db
        ),
        format!(
            "acompressor=threshold={:.1}dB:ratio={:.1}:attack={:.1}:release={:.1}:makeup={:.1}dB",
            preset.agc_threshold_db,
            preset.agc_ratio,
            preset.agc_attack_ms,
            preset.agc_release_ms,
            preset.agc_makeup_db
        ),
    ]);

    let joined_input = input_chain.join(",");
    let mut branches = vec![format!("[0:a]{joined_input}[sig]")];
    let mut mix_labels = vec!["[sig]".to_string()];

    if preset.hiss_amplitude > 0.0 {
        let hiss_hp = preset.highpass_hz.saturating_sub(30).max(200);
        branches.push(format!(
            "anoisesrc=r={sr}:c=pink:a={:.4}:d={noise_dur:.1},highpass=f={hiss_hp},lowpass=f={}[hiss]",
            preset.hiss_amplitude, preset.lowpass_hz
        ));
        mix_labels.push("[hiss]".into());
    }

    if preset.hum_amplitude > 0.0 {
        branches.push(format!(
            "sine=f={}:r={sr}:d={noise_dur:.1},volume={:.4}[hum]",
            preset.hum_freq_hz, preset.hum_amplitude
        ));
        mix_labels.push("[hum]".into());
    }

    if let Some(interval) = chime_every.filter(|&v| v > 0.0) {
        let expr = build_chime_expr(interval);
        branches.push(format!("aevalsrc='{expr}':s={sr}:d={noise_dur:.1}[chime]"));
        mix_labels.push("[chime]".into());
    }

    let mut post_chain: Vec<String> = Vec::new();
    if mix_labels.len() > 1 {
        post_chain.push(format!(
            "{}amix=inputs={}:duration=first:dropout_transition=0:normalize=0",
            mix_labels.join(""),
            mix_labels.len()
        ));
    } else {
        branches[0] = format!("[0:a]{joined_input}");
    }

    if preset.overdrive_db.abs() > f64::EPSILON {
        post_chain.push(format!("volume={:.2}dB", preset.overdrive_db));
    }

    if (1..16).contains(&preset.crush_bits) {
        post_chain.push(format!("acrusher=bits={}:mode=log:aa=0", preset.crush_bits));
    }

    if mix_labels.len() > 1 {
        branches.push(post_chain.join(","));
        branches.join(";")
    } else {
        let mut all = branches;
        all.extend(post_chain);
        all.join(",")
    }
}

pub fn build_bitrate_only_filtergraph(
    sample_rate: u32,
    duration_hint_sec: f64,
    loop_seconds: Option<f64>,
    loops: u32,
    chime_every: Option<f64>,
) -> String {
    let mut noise_dur = (duration_hint_sec + 10.0).max(60.0);
    if let Some(ls) = loop_seconds.filter(|&v| v > 0.0) {
        noise_dur = (ls * f64::from(loops.max(1)) + 5.0).max(30.0);
    }

    let mut input_chain = vec![format!(
        "aformat=channel_layouts=mono:sample_rates={sample_rate}"
    )];
    if let Some(ls) = loop_seconds.filter(|&v| v > 0.0) {
        input_chain.push(format!("atrim=0:{ls:.3}"));
        input_chain.push("asetpts=PTS-STARTPTS".into());
        if loops > 1 {
            let loop_samples = (ls * f64::from(sample_rate)).round() as u64;
            input_chain.push(format!("aloop=loop={}:size={loop_samples}", loops - 1));
        }
    }

    if let Some(interval) = chime_every.filter(|&v| v > 0.0) {
        let expr = build_chime_expr(interval);
        format!(
            "[0:a]{}[sig];aevalsrc='{expr}':s={sample_rate}:d={noise_dur:.1}[chime];[sig][chime]amix=inputs=2:duration=first:dropout_transition=0:normalize=0",
            input_chain.join(",")
        )
    } else {
        input_chain.join(",")
    }
}

pub fn resolve_mp3_encoder(encoders: &HashSet<String>) -> Result<&'static str> {
    for candidate in ["libmp3lame", "libshine", "mp3_mf"] {
        if encoders.contains(candidate) {
            return Ok(candidate);
        }
    }
    Err(DestroyerError::Message(
        "No MP3 encoder (libmp3lame / libshine / mp3_mf) available in FFmpeg.".into(),
    ))
}

pub fn resolve_output_path(
    input_path: &Path,
    output_dir: Option<&Path>,
    preset: &DegradationPreset,
    output_format: &str,
) -> PathBuf {
    let ext = output_format.to_lowercase();
    let stem = input_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("caller_audio");
    let filename = if ext == "mp3" {
        format!("{stem}_{}_{}bps.{ext}", preset.id, preset.mp3_bitrate)
    } else {
        format!("{stem}_{}.{ext}", preset.id)
    };

    if let Some(dir) = output_dir {
        dir.join(filename)
    } else {
        input_path.with_file_name(filename)
    }
}

pub fn plan_pipeline_commands(
    ffmpeg_bin: &Path,
    input_path: &Path,
    output_path: &Path,
    work_dir: &Path,
    preset: &DegradationPreset,
    encoders: &HashSet<String>,
    duration_hint_sec: f64,
    options: &DestroyOptions,
) -> Result<(Vec<Vec<String>>, Vec<String>)> {
    let mut warnings = Vec::new();
    let mut commands: Vec<Vec<String>> = Vec::new();
    let ffmpeg = ffmpeg_bin.to_string_lossy().into_owned();
    let sr = preset.sample_rate.to_string();
    let output_format = options.resolved_format()?;
    let loops = options.loops.unwrap_or(1).max(1);
    let title_tag = format!(
        "{} [{} {}]",
        input_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("hold_music"),
        preset.id,
        preset.mp3_bitrate
    );

    if options.bitrate_only {
        let fg = build_bitrate_only_filtergraph(
            preset.sample_rate,
            duration_hint_sec,
            options.loop_seconds,
            loops,
            options.chime_every,
        );
        if output_format == "amr" {
            if !encoders.contains("libopencore_amrnb") {
                return Err(DestroyerError::Message(
                    "FFmpeg lacks 'libopencore_amrnb' encoder required for AMR output.".into(),
                ));
            }
            let amr_out = if preset.amr_bitrate == "none" {
                "4.75k"
            } else {
                &preset.amr_bitrate
            };
            commands.push(vec![
                ffmpeg,
                "-y".into(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "error".into(),
                "-i".into(),
                input_path.to_string_lossy().into_owned(),
                "-filter_complex".into(),
                fg,
                "-vn".into(),
                "-c:a".into(),
                "libopencore_amrnb".into(),
                "-b:a".into(),
                amr_out.into(),
                "-ar".into(),
                "8000".into(),
                "-ac".into(),
                "1".into(),
                output_path.to_string_lossy().into_owned(),
            ]);
            return Ok((commands, warnings));
        }

        if output_format == "wav" {
            let wav_codec = if encoders.contains("pcm_alaw") {
                "pcm_alaw"
            } else {
                if options.strict_codecs {
                    return Err(DestroyerError::Message(
                        "FFmpeg lacks required 'pcm_alaw' encoder.".into(),
                    ));
                }
                warnings.push("'pcm_alaw' unavailable; falling back to 'pcm_s16le'.".into());
                "pcm_s16le"
            };
            commands.push(vec![
                ffmpeg,
                "-y".into(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "error".into(),
                "-i".into(),
                input_path.to_string_lossy().into_owned(),
                "-filter_complex".into(),
                fg,
                "-vn".into(),
                "-c:a".into(),
                wav_codec.into(),
                "-ar".into(),
                sr,
                "-ac".into(),
                "1".into(),
                output_path.to_string_lossy().into_owned(),
            ]);
            return Ok((commands, warnings));
        }

        let mp3_enc = resolve_mp3_encoder(encoders)?;
        commands.push(vec![
            ffmpeg,
            "-y".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-i".into(),
            input_path.to_string_lossy().into_owned(),
            "-filter_complex".into(),
            fg,
            "-vn".into(),
            "-c:a".into(),
            mp3_enc.into(),
            "-b:a".into(),
            preset.mp3_bitrate.clone(),
            "-ar".into(),
            sr,
            "-ac".into(),
            "1".into(),
            "-metadata".into(),
            format!(
                "comment=Processed by bitrate-destroyer (preset={}, bitrate-only {})",
                preset.id, preset.mp3_bitrate
            ),
            "-metadata".into(),
            format!("title={title_tag}"),
            output_path.to_string_lossy().into_owned(),
        ]);
        return Ok((commands, warnings));
    }

    let filtergraph = build_pstn_filtergraph(
        preset,
        duration_hint_sec,
        options.loop_seconds,
        loops,
        options.chime_every,
    );

    // Stage 1: Analog PBX front-end -> G.711 A-law (or PCM fallback)
    let stage1_codec = if preset.use_alaw {
        if encoders.contains("pcm_alaw") {
            "pcm_alaw"
        } else {
            if options.strict_codecs {
                return Err(DestroyerError::Message(
                    "FFmpeg lacks required 'pcm_alaw' encoder.".into(),
                ));
            }
            warnings.push("'pcm_alaw' unavailable; falling back to 'pcm_s16le'.".into());
            "pcm_s16le"
        }
    } else {
        "pcm_s16le"
    };

    let mut current_file = work_dir.join("01_pbx_alaw.wav");
    commands.push(vec![
        ffmpeg.clone(),
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-i".into(),
        input_path.to_string_lossy().into_owned(),
        "-filter_complex".into(),
        filtergraph,
        "-c:a".into(),
        stage1_codec.into(),
        "-ar".into(),
        sr.clone(),
        "-ac".into(),
        "1".into(),
        current_file.to_string_lossy().into_owned(),
    ]);

    // Stage 2..4 codec resolution with graceful fallbacks
    let mut want_g726_bits = preset.g726_bits;
    let mut use_gsm = preset.use_gsm;
    let mut amr_rate = preset.amr_bitrate.clone();

    if amr_rate != "none" && !encoders.contains("libopencore_amrnb") {
        if options.strict_codecs {
            return Err(DestroyerError::Message(
                "FFmpeg lacks 'libopencore_amrnb' encoder (strict codecs enabled).".into(),
            ));
        }
        if encoders.contains("libgsm") {
            warnings.push(
                "'libopencore_amrnb' unavailable; falling back to 'libgsm' (13 kbps GSM).".into(),
            );
            use_gsm = true;
        } else if encoders.contains("g726") && want_g726_bits == 0 {
            warnings.push(
                "'libopencore_amrnb' unavailable; falling back to 2-bit 'g726' (16 kbps ADPCM)."
                    .into(),
            );
            want_g726_bits = 2;
        } else {
            warnings.push("'libopencore_amrnb' unavailable; skipping AMR-NB vocoder hop.".into());
        }
        amr_rate = "none".into();
    }

    if want_g726_bits > 0 {
        if encoders.contains("g726") {
            let stage2_file = work_dir.join("02_trunk_g726.wav");
            commands.push(vec![
                ffmpeg.clone(),
                "-y".into(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "error".into(),
                "-i".into(),
                current_file.to_string_lossy().into_owned(),
                "-c:a".into(),
                "g726".into(),
                "-code_size".into(),
                want_g726_bits.to_string(),
                "-ar".into(),
                sr.clone(),
                "-ac".into(),
                "1".into(),
                stage2_file.to_string_lossy().into_owned(),
            ]);
            current_file = stage2_file;
        } else if options.strict_codecs {
            return Err(DestroyerError::Message(
                "FFmpeg lacks required 'g726' encoder.".into(),
            ));
        } else {
            warnings.push("'g726' encoder unavailable; skipping G.726 ADPCM hop.".into());
        }
    }

    let mut current_input_args = vec!["-i".to_string(), current_file.to_string_lossy().into_owned()];

    if use_gsm {
        if encoders.contains("libgsm") {
            let stage3_file = work_dir.join("03_cellular.gsm");
            let mut cmd = vec![
                ffmpeg.clone(),
                "-y".into(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "error".into(),
            ];
            cmd.extend(current_input_args.clone());
            cmd.extend([
                "-c:a".into(),
                "libgsm".into(),
                "-ar".into(),
                "8000".into(),
                "-ac".into(),
                "1".into(),
                stage3_file.to_string_lossy().into_owned(),
            ]);
            commands.push(cmd);
            current_file = stage3_file;
            current_input_args = vec![
                "-f".into(),
                "gsm".into(),
                "-i".into(),
                current_file.to_string_lossy().into_owned(),
            ];
        } else if options.strict_codecs {
            return Err(DestroyerError::Message(
                "FFmpeg lacks required 'libgsm' encoder.".into(),
            ));
        } else {
            warnings.push("'libgsm' encoder unavailable; skipping GSM 06.10 hop.".into());
        }
    }

    if amr_rate != "none" {
        let stage4_file = work_dir.join("04_vocoder.amr");
        let mut cmd = vec![
            ffmpeg.clone(),
            "-y".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
        ];
        cmd.extend(current_input_args.clone());
        cmd.extend([
            "-c:a".into(),
            "libopencore_amrnb".into(),
            "-b:a".into(),
            amr_rate,
            "-ar".into(),
            "8000".into(),
            "-ac".into(),
            "1".into(),
            stage4_file.to_string_lossy().into_owned(),
        ]);
        commands.push(cmd);
        current_file = stage4_file;
        current_input_args = vec!["-i".into(), current_file.to_string_lossy().into_owned()];
    }

    // Stage 5: Final output encoding
    if output_format == "amr" {
        if !encoders.contains("libopencore_amrnb") {
            return Err(DestroyerError::Message(
                "FFmpeg lacks 'libopencore_amrnb' encoder required for AMR output.".into(),
            ));
        }
        let amr_out = if preset.amr_bitrate == "none" {
            "4.75k"
        } else {
            &preset.amr_bitrate
        };
        let mut cmd = vec![
            ffmpeg,
            "-y".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
        ];
        cmd.extend(current_input_args);
        cmd.extend([
            "-vn".into(),
            "-c:a".into(),
            "libopencore_amrnb".into(),
            "-b:a".into(),
            amr_out.into(),
            "-ar".into(),
            "8000".into(),
            "-ac".into(),
            "1".into(),
            output_path.to_string_lossy().into_owned(),
        ]);
        commands.push(cmd);
        return Ok((commands, warnings));
    }

    if output_format == "wav" {
        let wav_codec = if encoders.contains("pcm_alaw") {
            "pcm_alaw"
        } else {
            if options.strict_codecs {
                return Err(DestroyerError::Message(
                    "FFmpeg lacks required 'pcm_alaw' encoder.".into(),
                ));
            }
            warnings.push("'pcm_alaw' unavailable; falling back to 'pcm_s16le'.".into());
            "pcm_s16le"
        };
        let mut cmd = vec![
            ffmpeg,
            "-y".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
        ];
        cmd.extend(current_input_args);
        cmd.extend([
            "-vn".into(),
            "-c:a".into(),
            wav_codec.into(),
            "-ar".into(),
            sr,
            "-ac".into(),
            "1".into(),
            output_path.to_string_lossy().into_owned(),
        ]);
        commands.push(cmd);
        return Ok((commands, warnings));
    }

    let mp3_enc = resolve_mp3_encoder(encoders)?;
    let mut cmd = vec![
        ffmpeg,
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
    ];
    cmd.extend(current_input_args);
    cmd.extend([
        "-vn".into(),
        "-c:a".into(),
        mp3_enc.into(),
        "-b:a".into(),
        preset.mp3_bitrate.clone(),
        "-ar".into(),
        sr,
        "-ac".into(),
        "1".into(),
        "-metadata".into(),
        format!(
            "comment=Processed by bitrate-destroyer (preset={}, target={})",
            preset.id, preset.mp3_bitrate
        ),
        "-metadata".into(),
        format!("title={title_tag}"),
        output_path.to_string_lossy().into_owned(),
    ]);
    commands.push(cmd);
    Ok((commands, warnings))
}

pub fn destroy_audio_file(
    input_path: &Path,
    output_path: &Path,
    options: &DestroyOptions,
) -> Result<DestroyResult> {
    if !input_path.is_file() {
        return Err(DestroyerError::Message(format!(
            "Input file does not exist: '{}'",
            input_path.display()
        )));
    }

    let preset = options.resolve_preset()?;
    let output_format = options.resolved_format()?;
    let ffmpeg_exe = find_binary("ffmpeg", options.ffmpeg_path.as_deref())?;
    let ffprobe_exe = find_binary("ffprobe", options.ffprobe_path.as_deref())?;
    let encoders = get_available_encoders(&ffmpeg_exe)?;
    let in_stats = probe_audio(&ffprobe_exe, input_path)?;

    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let tmp = TempDir::new()?;
    let (commands, warnings) = plan_pipeline_commands(
        &ffmpeg_exe,
        input_path,
        output_path,
        tmp.path(),
        &preset,
        &encoders,
        in_stats.duration_sec,
        options,
    )?;

    let stages_run = commands.len();
    for (idx, cmd_args) in commands.iter().enumerate() {
        let mut cmd = hidden_command(&cmd_args[0]);
        cmd.args(&cmd_args[1..]);
        let output = cmd.output()?;
        if !output.status.success() {
            return Err(DestroyerError::Message(format!(
                "FFmpeg failed at stage {}/{}: {}",
                idx + 1,
                stages_run,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
    }

    let out_stats = probe_audio(&ffprobe_exe, output_path)?;
    Ok(DestroyResult {
        input_path: input_path.display().to_string(),
        output_path: output_path.display().to_string(),
        preset_id: preset.id,
        output_format,
        in_stats,
        out_stats,
        warnings,
        stages_run,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_presets_have_no_government_references() {
        for preset in all_presets() {
            let combined = format!(
                "{} {} {} {}",
                preset.id, preset.label, preset.tagline, preset.description
            )
            .to_lowercase();
            assert!(!combined.contains("gov.uk"));
            assert!(!combined.contains("dvla"));
            assert!(!combined.contains("dwp"));
            assert!(!combined.contains("hmrc"));
        }
    }

    #[test]
    fn test_pstn_filtergraph_contains_expected_stages() {
        let preset = DegradationPreset::hold_queue();
        let fg = build_pstn_filtergraph(&preset, 30.0, Some(15.0), 2, Some(10.0));
        assert!(fg.contains("highpass=f=380"));
        assert!(fg.contains("lowpass=f=2950"));
        assert!(fg.contains("acompressor="));
        assert!(fg.contains("anoisesrc="));
        assert!(fg.contains("sine=f=150"));
        assert!(fg.contains("aevalsrc="));
        assert!(fg.contains("aloop=loop=1"));
        assert!(fg.contains("acrusher=bits=6"));
    }

    #[test]
    fn test_pipeline_plan_full_encoders() {
        let encoders: HashSet<String> = [
            "pcm_alaw",
            "g726",
            "libgsm",
            "libopencore_amrnb",
            "libmp3lame",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let opts = DestroyOptions {
            preset: "nuclear".into(),
            ..Default::default()
        };
        let preset = opts.resolve_preset().unwrap();
        let (cmds, warnings) = plan_pipeline_commands(
            Path::new("ffmpeg"),
            Path::new("in.wav"),
            Path::new("out.mp3"),
            Path::new("tmp"),
            &preset,
            &encoders,
            30.0,
            &opts,
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert_eq!(cmds.len(), 5);
    }

    #[test]
    fn test_resolve_output_path() {
        let preset = DegradationPreset::hold_queue();
        let out = resolve_output_path(Path::new("/tmp/song.flac"), None, &preset, "mp3");
        assert_eq!(
            out.file_name().unwrap().to_str().unwrap(),
            "song_hold-queue_8kbps.mp3"
        );
    }
}
