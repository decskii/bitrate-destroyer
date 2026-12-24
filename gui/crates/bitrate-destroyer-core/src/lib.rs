//! Core DSP filtergraph & multi-hop FFmpeg telecom codec pipeline for bitrate-destroyer.
//!
//! Pure Rust engine supporting 9 telecom/lo-fi presets, Keep-Video remuxing,
//! cellular packet-loss ("Tunnel Mode"), custom operator interruption clips,
//! instant snippet previews, and stage-by-stage progress callbacks.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use thiserror::Error;

pub const DEFAULT_STAGE_TIMEOUT_SEC: u64 = 600;
const MAX_STDERR_BYTES: usize = 64 * 1024;
pub const MAX_LOOP_SECONDS: f64 = 3600.0;
pub const MAX_LOOPS: u32 = 1000;
pub const MAX_TOTAL_LOOP_DURATION_SEC: f64 = 7200.0;
pub const MAX_CHIME_EVERY_SEC: f64 = 3600.0;
pub const MAX_TRIM_START_SEC: f64 = 86400.0;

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
    pub extra_fx: Option<String>,
}

impl DegradationPreset {
    pub fn hold_queue() -> Self {
        Self {
            id: "dvla-dwp".into(),
            label: "DVLA / DWP Queue".into(),
            tagline: "You are currently caller number 47 in the queue.".into(),
            description: "Authentic DVLA / DWP hold queue: 380-2950 Hz PSTN horn, 12:1 PBX AGC, mains hum & hiss, 6-bit crush, A-law -> 2-bit G.726 -> 4.75 kbps AMR-NB -> 8 kbps mono MP3.".into(),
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
            extra_fx: None,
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
            extra_fx: None,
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
            extra_fx: None,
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
            extra_fx: None,
        }
    }

    pub fn drive_thru() -> Self {
        Self {
            id: "drive-thru".into(),
            label: "Drive-Thru".into(),
            tagline: "Pull forward to the second window, please.".into(),
            description: "Outdoor menu-board intercom: boxy 480-2450 Hz horn, short slapback booth echo, +10 dB clip, A-law -> 2-bit G.726 -> 5.9k AMR-NB -> 16k MP3.".into(),
            sample_rate: 8000,
            highpass_hz: 480,
            lowpass_hz: 2450,
            peak1_hz: 1450,
            peak1_q: 1.0,
            peak1_gain_db: 9.5,
            peak2_hz: 2100,
            peak2_q: 1.3,
            peak2_gain_db: 5.5,
            agc_threshold_db: -27.0,
            agc_ratio: 14.0,
            agc_attack_ms: 1.5,
            agc_release_ms: 45.0,
            agc_makeup_db: 2.0,
            hiss_amplitude: 0.008,
            hum_freq_hz: 120,
            hum_amplitude: 0.003,
            overdrive_db: 10.0,
            crush_bits: 6,
            use_alaw: true,
            g726_bits: 2,
            use_gsm: false,
            amr_bitrate: "5.9k".into(),
            mp3_bitrate: "16k".into(),
            extra_fx: Some("aecho=0.8:0.5:28:0.35".into()),
        }
    }

    pub fn gaming_headset() -> Self {
        Self {
            id: "gaming-headset".into(),
            label: "2007 Headset".into(),
            tagline: "Lobby mic hot, desk fan aimed right at the capsule.".into(),
            description: "2007 console lobby mic: boomy 520 Hz proximity bump, brittle 2.3 kHz peak, +11 dB overdrive, heavy noise floor, GSM 06.10 -> 16k MP3.".into(),
            sample_rate: 8000,
            highpass_hz: 260,
            lowpass_hz: 3100,
            peak1_hz: 520,
            peak1_q: 1.1,
            peak1_gain_db: 7.0,
            peak2_hz: 2300,
            peak2_q: 1.3,
            peak2_gain_db: 6.5,
            agc_threshold_db: -25.0,
            agc_ratio: 14.0,
            agc_attack_ms: 2.0,
            agc_release_ms: 40.0,
            agc_makeup_db: 2.0,
            hiss_amplitude: 0.009,
            hum_freq_hz: 150,
            hum_amplitude: 0.002,
            overdrive_db: 11.0,
            crush_bits: 6,
            use_alaw: true,
            g726_bits: 0,
            use_gsm: true,
            amr_bitrate: "none".into(),
            mp3_bitrate: "16k".into(),
            extra_fx: None,
        }
    }

    pub fn airport_pa() -> Self {
        Self {
            id: "airport-pa".into(),
            label: "Airport PA".into(),
            tagline: "Final boarding call for Gate 47B.".into(),
            description: "Cavernous terminal ceiling speakers: 400-2800 Hz megaphone horn + multi-tap concourse echo -> A-law -> 3-bit G.726 -> 24k MP3.".into(),
            sample_rate: 8000,
            highpass_hz: 400,
            lowpass_hz: 2800,
            peak1_hz: 1350,
            peak1_q: 1.0,
            peak1_gain_db: 8.5,
            peak2_hz: 2250,
            peak2_q: 1.4,
            peak2_gain_db: 4.5,
            agc_threshold_db: -22.0,
            agc_ratio: 8.0,
            agc_attack_ms: 4.0,
            agc_release_ms: 90.0,
            agc_makeup_db: 1.0,
            hiss_amplitude: 0.003,
            hum_freq_hz: 150,
            hum_amplitude: 0.001,
            overdrive_db: 4.5,
            crush_bits: 7,
            use_alaw: true,
            g726_bits: 3,
            use_gsm: false,
            amr_bitrate: "none".into(),
            mp3_bitrate: "24k".into(),
            extra_fx: Some("aecho=0.8:0.65:140|290|470:0.42|0.28|0.16".into()),
        }
    }

    pub fn car_bluetooth() -> Self {
        Self {
            id: "car-bluetooth".into(),
            label: "Car Bluetooth".into(),
            tagline: "Hands-free HFP 8 kHz with complimentary road drone.".into(),
            description: "Narrowband Hands-Free Profile: 320-3150 Hz band, 110 Hz cabin rumble, 10:1 AGC, A-law -> 2-bit G.726 -> 7.4k AMR-NB -> 16k MP3.".into(),
            sample_rate: 8000,
            highpass_hz: 320,
            lowpass_hz: 3150,
            peak1_hz: 1100,
            peak1_q: 1.3,
            peak1_gain_db: 5.0,
            peak2_hz: 2350,
            peak2_q: 1.5,
            peak2_gain_db: 4.0,
            agc_threshold_db: -24.0,
            agc_ratio: 10.0,
            agc_attack_ms: 2.5,
            agc_release_ms: 55.0,
            agc_makeup_db: 1.5,
            hiss_amplitude: 0.005,
            hum_freq_hz: 110,
            hum_amplitude: 0.008,
            overdrive_db: 5.0,
            crush_bits: 7,
            use_alaw: true,
            g726_bits: 2,
            use_gsm: false,
            amr_bitrate: "7.4k".into(),
            mp3_bitrate: "16k".into(),
            extra_fx: None,
        }
    }

    pub fn answering_machine() -> Self {
        Self {
            id: "answering-machine".into(),
            label: "1994 Tape".into(),
            tagline: "Leave a message after the microcassette wobble.".into(),
            description: "Microcassette answering machine: tape wow & flutter pitch wobble, warm 280-2900 Hz rolloff, tape hiss, A-law -> 24k MP3.".into(),
            sample_rate: 8000,
            highpass_hz: 280,
            lowpass_hz: 2900,
            peak1_hz: 950,
            peak1_q: 1.2,
            peak1_gain_db: 4.5,
            peak2_hz: 1950,
            peak2_q: 1.5,
            peak2_gain_db: 3.0,
            agc_threshold_db: -21.0,
            agc_ratio: 7.0,
            agc_attack_ms: 5.0,
            agc_release_ms: 85.0,
            agc_makeup_db: 1.0,
            hiss_amplitude: 0.009,
            hum_freq_hz: 150,
            hum_amplitude: 0.003,
            overdrive_db: 4.0,
            crush_bits: 7,
            use_alaw: true,
            g726_bits: 0,
            use_gsm: false,
            amr_bitrate: "none".into(),
            mp3_bitrate: "24k".into(),
            extra_fx: Some("vibrato=f=3.2:d=0.18".into()),
        }
    }
}

pub fn all_presets() -> Vec<DegradationPreset> {
    vec![
        DegradationPreset::hold_queue(),
        DegradationPreset::nuclear(),
        DegradationPreset::nokia_3310(),
        DegradationPreset::office_pbx(),
        DegradationPreset::drive_thru(),
        DegradationPreset::gaming_headset(),
        DegradationPreset::airport_pa(),
        DegradationPreset::car_bluetooth(),
        DegradationPreset::answering_machine(),
    ]
}

pub fn get_preset(id: &str) -> Result<DegradationPreset> {
    match id {
        "hold-queue" | "dvla-dwp" => Ok(DegradationPreset::hold_queue()),
        "nuclear" => Ok(DegradationPreset::nuclear()),
        "nokia-3310" => Ok(DegradationPreset::nokia_3310()),
        "office-pbx" => Ok(DegradationPreset::office_pbx()),
        "drive-thru" => Ok(DegradationPreset::drive_thru()),
        "gaming-headset" => Ok(DegradationPreset::gaming_headset()),
        "airport-pa" => Ok(DegradationPreset::airport_pa()),
        "car-bluetooth" => Ok(DegradationPreset::car_bluetooth()),
        "answering-machine" => Ok(DegradationPreset::answering_machine()),
        other => Err(DestroyerError::Message(format!(
            "Unknown preset '{other}'."
        ))),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DestroyOptions {
    pub preset: String,
    pub bitrate: Option<String>,
    pub output_format: Option<String>,
    pub trim_start_sec: Option<f64>,
    pub loop_seconds: Option<f64>,
    pub loops: Option<u32>,
    pub chime_every: Option<f64>,
    pub interruption_path: Option<String>,
    pub interruption_every: Option<f64>,
    pub signal_bars: Option<u8>, // 1..=5 (5 = clean link, 1 = tunnel mode)
    pub preserve_video: bool,
    pub bitrate_only: bool,
    pub overdrive_db: Option<f64>,
    pub crush_bits: Option<u32>,
    pub amr_rate: Option<String>,
    pub g726_bits: Option<u32>,
    pub use_gsm: Option<bool>,
    pub no_hiss: bool,
    pub no_hum: bool,
    pub strict_codecs: bool,
    pub stage_timeout_sec: Option<u64>,
    pub ffmpeg_path: Option<String>,
    pub ffprobe_path: Option<String>,
}

impl DestroyOptions {
    pub fn validate(&self) -> Result<()> {
        if let Some(ts) = self.trim_start_sec {
            if !ts.is_finite() || !(0.0..=MAX_TRIM_START_SEC).contains(&ts) {
                return Err(DestroyerError::Message(format!(
                    "Invalid trim_start_sec: must be finite and between 0 and {MAX_TRIM_START_SEC:.0}s."
                )));
            }
        }
        if let Some(ls) = self.loop_seconds {
            if !ls.is_finite() || ls <= 0.0 || ls > MAX_LOOP_SECONDS {
                return Err(DestroyerError::Message(format!(
                    "Invalid loop_seconds: must be finite and between 0 and {MAX_LOOP_SECONDS:.0}s."
                )));
            }
        }
        if let Some(loops) = self.loops {
            if !(1..=MAX_LOOPS).contains(&loops) {
                return Err(DestroyerError::Message(format!(
                    "Invalid loops: must be between 1 and {MAX_LOOPS}."
                )));
            }
        }
        if let Some(ls) = self.loop_seconds {
            let total = ls * f64::from(self.loops.unwrap_or(1).max(1));
            if total > MAX_TOTAL_LOOP_DURATION_SEC {
                return Err(DestroyerError::Message(format!(
                    "Total looped duration ({total:.1}s) exceeds maximum of {MAX_TOTAL_LOOP_DURATION_SEC:.0}s."
                )));
            }
        }
        if let Some(chime) = self.chime_every {
            if !chime.is_finite() || chime <= 0.0 || chime > MAX_CHIME_EVERY_SEC {
                return Err(DestroyerError::Message(format!(
                    "Invalid chime_every: must be finite and between 0 and {MAX_CHIME_EVERY_SEC:.0}s."
                )));
            }
        }
        if let Some(intr) = self.interruption_every {
            if !intr.is_finite() || intr <= 0.0 || intr > MAX_CHIME_EVERY_SEC {
                return Err(DestroyerError::Message(format!(
                    "Invalid interruption_every: must be finite and between 0 and {MAX_CHIME_EVERY_SEC:.0}s."
                )));
            }
        }
        if let Some(od) = self.overdrive_db {
            if !od.is_finite() {
                return Err(DestroyerError::Message(
                    "Invalid overdrive_db: must be a finite number.".into(),
                ));
            }
        }
        Ok(())
    }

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

    pub fn resolved_signal_bars(&self) -> u8 {
        self.signal_bars.unwrap_or(5).clamp(1, 5)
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
    pub has_video: bool,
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
pub struct StageProgress {
    pub stage_index: usize,
    pub total_stages: usize,
    pub code: String,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct PlannedStage {
    pub code: String,
    pub label: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DestroyResult {
    pub input_path: String,
    pub output_path: String,
    pub preset_id: String,
    pub output_format: String,
    pub preserved_video: bool,
    pub signal_bars: u8,
    pub in_stats: AudioStats,
    pub out_stats: AudioStats,
    pub warnings: Vec<String>,
    pub stages_run: usize,
    pub stage_codes: Vec<String>,
}

fn hidden_command(program: &str) -> Command {
    #[allow(unused_mut)]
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
            "-show_entries",
            "stream=codec_type,codec_name,sample_rate,channels,bit_rate,disposition:format=duration,size,bit_rate",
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
            DestroyerError::Message(format!("No streams found in '{}'.", path.display()))
        })?;

    let audio_stream = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(|v| v.as_str()) == Some("audio"))
        .ok_or_else(|| {
            DestroyerError::Message(format!("No audio stream found in '{}'.", path.display()))
        })?;

    // Real video stream (exclude attached album-art cover pictures on MP3s!)
    let has_video = streams.iter().any(|s| {
        let is_video = s.get("codec_type").and_then(|v| v.as_str()) == Some("video");
        let is_attached_pic = s
            .get("disposition")
            .and_then(|d| d.get("attached_pic"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            == 1;
        is_video && !is_attached_pic
    });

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
        if probed > 0 {
            probed
        } else {
            file_size
        }
    };
    let bitrate_bps = {
        let s_br = parse_u64(audio_stream.get("bit_rate"));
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
        sample_rate: parse_u64(audio_stream.get("sample_rate")) as u32,
        channels: parse_u64(audio_stream.get("channels")) as u32,
        codec_name: audio_stream
            .get("codec_name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string(),
        has_video,
    })
}

pub fn build_chime_expr(interval_sec: f64) -> String {
    let t_mod = format!("mod(t\\,{interval_sec:.3})");
    let note1 = format!("between({t_mod}\\,0\\,0.14)*sin(2*PI*523.25*t)*exp(-10*{t_mod})");
    let note2 = format!("between({t_mod}\\,0.14\\,0.34)*sin(2*PI*659.25*t)*exp(-9*({t_mod}-0.14))");
    format!("gte(t\\,{interval_sec:.3})*0.16*({note1}+{note2})")
}

/// Build an FFmpeg volume filter that simulates cellular packet-loss dropouts ("Tunnel Mode").
pub fn build_signal_dropout_filter(signal_bars: u8) -> Option<String> {
    let threshold = match signal_bars {
        5..=u8::MAX => return None,
        4 => 1.24,
        3 => 0.96,
        2 => 0.68,
        _ => 0.36, // 1 bar: deep tunnel chaos
    };
    Some(format!(
        "volume='if(gt(sin(t*13.7)*sin(t*31.3)+sin(t*7.1)*0.5,{threshold:.2}),0.02,1.0)':eval=frame"
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn build_pstn_filtergraph(
    preset: &DegradationPreset,
    duration_hint_sec: f64,
    trim_start_sec: Option<f64>,
    loop_seconds: Option<f64>,
    loops: u32,
    chime_every: Option<f64>,
    has_interruption: bool,
    interruption_every: Option<f64>,
    signal_bars: u8,
) -> String {
    let sr = preset.sample_rate;
    let start_sec = trim_start_sec.unwrap_or(0.0).max(0.0);
    let mut noise_dur = (duration_hint_sec + 10.0).max(60.0);
    if let Some(ls) = loop_seconds.filter(|&v| v > 0.0) {
        noise_dur = (ls * f64::from(loops.max(1)) + 5.0).max(30.0);
    }

    let mut input_chain: Vec<String> = Vec::new();
    if let Some(ls) = loop_seconds.filter(|&v| v > 0.0) {
        if loops > 1 {
            input_chain.push(format!("aformat=channel_layouts=mono:sample_rates={sr}"));
            input_chain.push(format!("atrim=start={start_sec:.3}:duration={ls:.3}"));
            input_chain.push("asetpts=PTS-STARTPTS".into());
            let loop_samples = (ls * f64::from(sr)).round() as u64;
            input_chain.push(format!("aloop=loop={}:size={loop_samples}", loops - 1));
        } else {
            input_chain.push(format!("atrim=start={start_sec:.3}:duration={ls:.3}"));
            input_chain.push("asetpts=PTS-STARTPTS".into());
            input_chain.push(format!("aformat=channel_layouts=mono:sample_rates={sr}"));
        }
    } else {
        if start_sec > 0.0 {
            input_chain.push(format!("atrim=start={start_sec:.3}"));
            input_chain.push("asetpts=PTS-STARTPTS".into());
        }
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

    if let Some(ref fx) = preset.extra_fx {
        if !fx.trim().is_empty() {
            input_chain.push(fx.trim().to_string());
        }
    }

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

    if has_interruption {
        let interval = interruption_every.unwrap_or(15.0).max(2.0);
        let max_clip = (interval - 0.25).max(1.0);
        let interval_samples = (interval * f64::from(sr)).round() as u64;
        let delay_ms = ((interval * 0.5).min(interval) * 1000.0).round() as u64;
        branches.push(format!(
            "[1:a]aformat=channel_layouts=mono:sample_rates={sr},atrim=0:{max_clip:.3},asetpts=PTS-STARTPTS,apad=whole_dur={interval:.3},aloop=loop=-1:size={interval_samples},atrim=0:{noise_dur:.1},adelay={delay_ms}|{delay_ms},highpass=f={},lowpass=f={},volume=0.85[intr]",
            preset.highpass_hz, preset.lowpass_hz
        ));
        mix_labels.push("[intr]".into());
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

    if let Some(dropout) = build_signal_dropout_filter(signal_bars) {
        post_chain.push(dropout);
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
    trim_start_sec: Option<f64>,
    loop_seconds: Option<f64>,
    loops: u32,
    chime_every: Option<f64>,
) -> String {
    let start_sec = trim_start_sec.unwrap_or(0.0).max(0.0);
    let mut noise_dur = (duration_hint_sec + 10.0).max(60.0);
    if let Some(ls) = loop_seconds.filter(|&v| v > 0.0) {
        noise_dur = (ls * f64::from(loops.max(1)) + 5.0).max(30.0);
    }

    let mut input_chain = vec![format!(
        "aformat=channel_layouts=mono:sample_rates={sample_rate}"
    )];
    if let Some(ls) = loop_seconds.filter(|&v| v > 0.0) {
        input_chain.push(format!("atrim=start={start_sec:.3}:duration={ls:.3}"));
        input_chain.push("asetpts=PTS-STARTPTS".into());
        if loops > 1 {
            let loop_samples = (ls * f64::from(sample_rate)).round() as u64;
            input_chain.push(format!("aloop=loop={}:size={loop_samples}", loops - 1));
        }
    } else if start_sec > 0.0 {
        input_chain.push(format!("atrim=start={start_sec:.3}"));
        input_chain.push("asetpts=PTS-STARTPTS".into());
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
    preserve_video: bool,
) -> PathBuf {
    let stem = input_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("caller_audio");
    let filename = if preserve_video {
        format!("{stem}_{}_holdline.mp4", preset.id)
    } else {
        let ext = output_format.to_lowercase();
        if ext == "mp3" {
            format!("{stem}_{}_{}bps.{ext}", preset.id, preset.mp3_bitrate)
        } else {
            format!("{stem}_{}.{ext}", preset.id)
        }
    };

    if let Some(dir) = output_dir {
        dir.join(filename)
    } else {
        input_path.with_file_name(filename)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn plan_pipeline_stages(
    ffmpeg_bin: &Path,
    input_path: &Path,
    output_path: &Path,
    work_dir: &Path,
    preset: &DegradationPreset,
    encoders: &HashSet<String>,
    duration_hint_sec: f64,
    input_has_video: bool,
    options: &DestroyOptions,
) -> Result<(Vec<PlannedStage>, Vec<String>, bool)> {
    options.validate()?;
    let mut warnings = Vec::new();
    let mut stages: Vec<PlannedStage> = Vec::new();
    let ffmpeg = ffmpeg_bin.to_string_lossy().into_owned();
    let sr = preset.sample_rate.to_string();
    let keep_video = options.preserve_video && input_has_video;
    let output_format = if keep_video {
        "mp3".to_string()
    } else {
        options.resolved_format()?
    };
    let loops = options.loops.unwrap_or(1).max(1);
    let signal_bars = options.resolved_signal_bars();
    let interruption_file = options
        .interruption_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_file());

    let audio_target = if keep_video {
        work_dir.join("05_destroyed_audio.mp3")
    } else {
        output_path.to_path_buf()
    };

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
            options.trim_start_sec,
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
            stages.push(PlannedStage {
                code: "encode".into(),
                label: format!("AMR-NB {amr_out} Encode"),
                args: vec![
                    ffmpeg.clone(),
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
                    audio_target.to_string_lossy().into_owned(),
                ],
            });
            return Ok((stages, warnings, false));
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
            stages.push(PlannedStage {
                code: "encode".into(),
                label: "WAV A-law Encode".into(),
                args: vec![
                    ffmpeg.clone(),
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
                    audio_target.to_string_lossy().into_owned(),
                ],
            });
            return Ok((stages, warnings, false));
        }

        let mp3_enc = resolve_mp3_encoder(encoders)?;
        stages.push(PlannedStage {
            code: "encode".into(),
            label: format!("MP3 {} Encode", preset.mp3_bitrate),
            args: vec![
                ffmpeg.clone(),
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
                audio_target.to_string_lossy().into_owned(),
            ],
        });
    } else {
        let filtergraph = build_pstn_filtergraph(
            preset,
            duration_hint_sec,
            options.trim_start_sec,
            options.loop_seconds,
            loops,
            options.chime_every,
            interruption_file.is_some(),
            options.interruption_every,
            signal_bars,
        );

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
        let mut s1_args = vec![
            ffmpeg.clone(),
            "-y".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-i".into(),
            input_path.to_string_lossy().into_owned(),
        ];
        if let Some(ref intr) = interruption_file {
            s1_args.push("-i".into());
            s1_args.push(intr.to_string_lossy().into_owned());
        }
        s1_args.extend([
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
        stages.push(PlannedStage {
            code: "pstn".into(),
            label: "PSTN EQ + A-law".into(),
            args: s1_args,
        });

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
                    "'libopencore_amrnb' unavailable; falling back to 'libgsm' (13 kbps GSM)."
                        .into(),
                );
                use_gsm = true;
            } else if encoders.contains("g726") && want_g726_bits == 0 {
                warnings.push(
                    "'libopencore_amrnb' unavailable; falling back to 2-bit 'g726' (16 kbps ADPCM)."
                        .into(),
                );
                want_g726_bits = 2;
            } else {
                warnings
                    .push("'libopencore_amrnb' unavailable; skipping AMR-NB vocoder hop.".into());
            }
            amr_rate = "none".into();
        }

        if want_g726_bits > 0 {
            if encoders.contains("g726") {
                let stage2_file = work_dir.join("02_trunk_g726.wav");
                stages.push(PlannedStage {
                    code: "g726".into(),
                    label: format!("{want_g726_bits}-bit G.726 ADPCM"),
                    args: vec![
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
                    ],
                });
                current_file = stage2_file;
            } else if options.strict_codecs {
                return Err(DestroyerError::Message(
                    "FFmpeg lacks required 'g726' encoder.".into(),
                ));
            } else {
                warnings.push("'g726' encoder unavailable; skipping G.726 ADPCM hop.".into());
            }
        }

        let mut current_input_args = vec![
            "-i".to_string(),
            current_file.to_string_lossy().into_owned(),
        ];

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
                stages.push(PlannedStage {
                    code: "gsm".into(),
                    label: "GSM 06.10 Full Rate".into(),
                    args: cmd,
                });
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
                amr_rate.clone(),
                "-ar".into(),
                "8000".into(),
                "-ac".into(),
                "1".into(),
                stage4_file.to_string_lossy().into_owned(),
            ]);
            stages.push(PlannedStage {
                code: "amr".into(),
                label: format!("AMR-NB {amr_rate}"),
                args: cmd,
            });
            current_file = stage4_file;
            current_input_args = vec!["-i".into(), current_file.to_string_lossy().into_owned()];
        }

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
                ffmpeg.clone(),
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
                audio_target.to_string_lossy().into_owned(),
            ]);
            stages.push(PlannedStage {
                code: "encode".into(),
                label: format!("AMR-NB {amr_out} Out"),
                args: cmd,
            });
        } else if output_format == "wav" {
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
                ffmpeg.clone(),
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
                audio_target.to_string_lossy().into_owned(),
            ]);
            stages.push(PlannedStage {
                code: "encode".into(),
                label: "WAV A-law Out".into(),
                args: cmd,
            });
        } else {
            let mp3_enc = resolve_mp3_encoder(encoders)?;
            let mut cmd = vec![
                ffmpeg.clone(),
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
                audio_target.to_string_lossy().into_owned(),
            ]);
            stages.push(PlannedStage {
                code: "encode".into(),
                label: format!("MP3 {} Out", preset.mp3_bitrate),
                args: cmd,
            });
        }
    }

    // Optional Keep-Video Remux stage (preserves pristine video with destroyed audio!)
    if keep_video {
        let mut remux_args = vec![
            ffmpeg,
            "-y".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
        ];
        if let Some(start) = options.trim_start_sec.filter(|&v| v > 0.0) {
            remux_args.push("-ss".into());
            remux_args.push(format!("{start:.3}"));
        }
        remux_args.extend([
            "-i".into(),
            input_path.to_string_lossy().into_owned(),
            "-i".into(),
            audio_target.to_string_lossy().into_owned(),
            "-map".into(),
            "0:v:0".into(),
            "-map".into(),
            "1:a:0".into(),
            "-c:v".into(),
            "copy".into(),
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            "32k".into(),
            "-ar".into(),
            "22050".into(),
            "-ac".into(),
            "1".into(),
            "-shortest".into(),
            "-movflags".into(),
            "+faststart".into(),
            output_path.to_string_lossy().into_owned(),
        ]);
        stages.push(PlannedStage {
            code: "remux".into(),
            label: "Video Remux (-c:v copy)".into(),
            args: remux_args,
        });
    }

    Ok((stages, warnings, keep_video))
}

pub fn destroy_audio_file(
    input_path: &Path,
    output_path: &Path,
    options: &DestroyOptions,
) -> Result<DestroyResult> {
    destroy_audio_file_with_progress(input_path, output_path, options, |_| {})
}

pub fn destroy_audio_file_with_progress<F>(
    input_path: &Path,
    output_path: &Path,
    options: &DestroyOptions,
    mut on_stage: F,
) -> Result<DestroyResult>
where
    F: FnMut(StageProgress),
{
    if !input_path.is_file() {
        return Err(DestroyerError::Message(format!(
            "Input file does not exist: '{}'",
            input_path.display()
        )));
    }

    let preset = options.resolve_preset()?;
    let ffmpeg_exe = find_binary("ffmpeg", options.ffmpeg_path.as_deref())?;
    let ffprobe_exe = find_binary("ffprobe", options.ffprobe_path.as_deref())?;
    let encoders = get_available_encoders(&ffmpeg_exe)?;
    let in_stats = probe_audio(&ffprobe_exe, input_path)?;

    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let tmp = TempDir::new()?;
    let (stages, warnings, preserved_video) = plan_pipeline_stages(
        &ffmpeg_exe,
        input_path,
        output_path,
        tmp.path(),
        &preset,
        &encoders,
        in_stats.duration_sec,
        in_stats.has_video,
        options,
    )?;

    let total_stages = stages.len();
    let stage_codes: Vec<String> = stages.iter().map(|s| s.code.clone()).collect();
    let timeout = Duration::from_secs(
        options
            .stage_timeout_sec
            .unwrap_or(DEFAULT_STAGE_TIMEOUT_SEC)
            .clamp(5, 3600),
    );

    for (idx, stage) in stages.iter().enumerate() {
        on_stage(StageProgress {
            stage_index: idx + 1,
            total_stages,
            code: stage.code.clone(),
            label: stage.label.clone(),
        });

        let mut cmd = hidden_command(&stage.args[0]);
        cmd.args(&stage.args[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn()?;
        let stderr_handle = child.stderr.take().map(|mut stderr| {
            std::thread::spawn(move || {
                let mut captured = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match stderr.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if captured.len() < MAX_STDERR_BYTES {
                                let remaining = MAX_STDERR_BYTES - captured.len();
                                captured.extend_from_slice(&chunk[..n.min(remaining)]);
                            }
                            // Continue draining to EOF even after cap so FFmpeg never blocks on a full pipe.
                        }
                    }
                }
                String::from_utf8_lossy(&captured).into_owned()
            })
        });

        let started = Instant::now();
        let status = loop {
            if let Some(st) = child.try_wait()? {
                break st;
            }
            if started.elapsed() >= timeout {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = stderr_handle {
                    let _ = h.join();
                }
                return Err(DestroyerError::Message(format!(
                    "FFmpeg timed out after {}s at stage {}/{} ({}).",
                    timeout.as_secs(),
                    idx + 1,
                    total_stages,
                    stage.label
                )));
            }
            std::thread::sleep(Duration::from_millis(40));
        };

        let err_buf = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        if !status.success() {
            return Err(DestroyerError::Message(format!(
                "FFmpeg failed at stage {}/{} ({}): {}",
                idx + 1,
                total_stages,
                stage.label,
                err_buf.trim()
            )));
        }
    }

    let out_stats = probe_audio(&ffprobe_exe, output_path)?;
    let output_format = if preserved_video {
        "mp4".to_string()
    } else {
        options.resolved_format()?
    };

    Ok(DestroyResult {
        input_path: input_path.display().to_string(),
        output_path: output_path.display().to_string(),
        preset_id: preset.id,
        output_format,
        preserved_video,
        signal_bars: options.resolved_signal_bars(),
        in_stats,
        out_stats,
        warnings,
        stages_run: total_stages,
        stage_codes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_presets_present_and_default_resolves() {
        let presets = all_presets();
        assert_eq!(presets.len(), 9);
        assert_eq!(presets[0].id, "dvla-dwp");
        assert_eq!(presets[0].label, "DVLA / DWP Queue");
        assert_eq!(get_preset("dvla-dwp").unwrap().id, "dvla-dwp");
        assert_eq!(get_preset("hold-queue").unwrap().id, "dvla-dwp");
    }

    #[test]
    fn test_pstn_filtergraph_with_tunnel_mode_and_extra_fx() {
        let preset = DegradationPreset::drive_thru();
        let fg = build_pstn_filtergraph(
            &preset,
            30.0,
            Some(2.0),
            Some(10.0),
            2,
            Some(5.0),
            false,
            None,
            2,
        );
        assert!(fg.contains("atrim=start=2.000:duration=10.000"));
        assert!(fg.contains("aecho="));
        assert!(fg.contains("eval=frame"));
        assert!(fg.contains("aevalsrc="));
    }

    #[test]
    fn test_pipeline_plan_with_video_remux() {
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
            preserve_video: true,
            ..Default::default()
        };
        let preset = opts.resolve_preset().unwrap();
        let (stages, warnings, kept_video) = plan_pipeline_stages(
            Path::new("ffmpeg"),
            Path::new("clip.mp4"),
            Path::new("clip_nuclear_holdline.mp4"),
            Path::new("tmp"),
            &preset,
            &encoders,
            30.0,
            true,
            &opts,
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert!(kept_video);
        assert_eq!(stages.len(), 6);
        assert_eq!(stages.last().unwrap().code, "remux");
    }

    #[test]
    fn test_resolve_output_path() {
        let preset = DegradationPreset::hold_queue();
        let out = resolve_output_path(Path::new("/tmp/song.flac"), None, &preset, "mp3", false);
        assert_eq!(
            out.file_name().unwrap().to_str().unwrap(),
            "song_dvla-dwp_8kbps.mp3"
        );
        let out_vid = resolve_output_path(Path::new("/tmp/meme.mp4"), None, &preset, "mp3", true);
        assert_eq!(
            out_vid.file_name().unwrap().to_str().unwrap(),
            "meme_dvla-dwp_holdline.mp4"
        );
    }

    #[test]
    fn test_validate_rejects_unbounded_loop_and_non_finite_options() {
        let huge_loops = DestroyOptions {
            preset: "dvla-dwp".into(),
            loops: Some(5000),
            ..Default::default()
        };
        assert!(huge_loops.validate().is_err());

        let huge_loop_sec = DestroyOptions {
            preset: "dvla-dwp".into(),
            loop_seconds: Some(99_999.0),
            ..Default::default()
        };
        assert!(huge_loop_sec.validate().is_err());

        let huge_total = DestroyOptions {
            preset: "dvla-dwp".into(),
            loop_seconds: Some(600.0),
            loops: Some(20),
            ..Default::default()
        };
        assert!(huge_total.validate().is_err());

        let nan_chime = DestroyOptions {
            preset: "dvla-dwp".into(),
            chime_every: Some(f64::NAN),
            ..Default::default()
        };
        assert!(nan_chime.validate().is_err());

        let ok_opts = DestroyOptions {
            preset: "dvla-dwp".into(),
            loop_seconds: Some(30.0),
            loops: Some(4),
            chime_every: Some(15.0),
            ..Default::default()
        };
        assert!(ok_opts.validate().is_ok());
    }
}
