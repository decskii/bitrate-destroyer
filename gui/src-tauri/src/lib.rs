//! Tauri v2 desktop backend for HOLD-LINE 2006.

use bitrate_destroyer_core::{
    all_presets, check_ffmpeg_health, destroy_audio_file, resolve_output_path, DegradationPreset,
    DestroyOptions, DestroyResult, FfmpegHealth,
};
use std::path::{Path, PathBuf};
use tauri::http::{header, Response, StatusCode};

#[tauri::command]
fn get_presets() -> Vec<DegradationPreset> {
    all_presets()
}

#[tauri::command]
async fn check_health(
    ffmpeg_path: Option<String>,
    ffprobe_path: Option<String>,
) -> Result<FfmpegHealth, String> {
    tokio::task::spawn_blocking(move || {
        check_ffmpeg_health(ffmpeg_path.as_deref(), ffprobe_path.as_deref())
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_files() -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(|| {
        let files = rfd::FileDialog::new()
            .set_title("Select Audio / Video Files to Destroy")
            .add_filter(
                "Audio & Video",
                &[
                    "mp3", "wav", "flac", "ogg", "m4a", "aac", "opus", "wma", "mp4", "mkv", "webm",
                    "mov",
                ],
            )
            .add_filter("All Files", &["*"])
            .pick_files();
        files
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.display().to_string())
            .collect()
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_folder() -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("Select Default Output Folder")
            .pick_folder()
            .map(|p| p.display().to_string())
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn destroy_file(
    input_path: String,
    output_dir: Option<String>,
    options: DestroyOptions,
) -> Result<DestroyResult, String> {
    tokio::task::spawn_blocking(move || {
        let in_path = PathBuf::from(&input_path);
        let preset = options.resolve_preset().map_err(|e| e.to_string())?;
        let fmt = options.resolved_format().map_err(|e| e.to_string())?;
        let out_dir_pb = output_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let out_path = resolve_output_path(&in_path, out_dir_pb.as_deref(), &preset, &fmt);
        destroy_audio_file(&in_path, &out_path, &options).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_as_copy(source_path: String) -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(move || {
        let src = PathBuf::from(&source_path);
        if !src.is_file() {
            return Err(format!("Output file no longer exists: '{}'", src.display()));
        }
        let default_name = src
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("destroyed.mp3");
        let dest = rfd::FileDialog::new()
            .set_title("Save Destroyed Audio As")
            .set_file_name(default_name)
            .save_file();
        if let Some(target) = dest {
            std::fs::copy(&src, &target).map_err(|e| e.to_string())?;
            Ok(Some(target.display().to_string()))
        } else {
            Ok(None)
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn reveal_in_folder(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(format!("/select,{}", p.display()))
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .args(["-R", &p.display().to_string()])
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(parent) = p.parent() {
            std::process::Command::new("xdg-open")
                .arg(parent)
                .spawn()
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn guess_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("m4a") | Some("aac") => "audio/mp4",
        Some("amr") => "audio/amr",
        Some("opus") => "audio/opus",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        _ => "application/octet-stream",
    }
}

pub fn run() {
    tauri::Builder::default()
        .register_uri_scheme_protocol("pbx", |_ctx, req| {
            let uri_str = req.uri().to_string();
            let parsed = url::Url::parse(&uri_str).ok();
            let file_path = parsed.and_then(|u| {
                u.query_pairs()
                    .find(|(k, _)| k == "path")
                    .map(|(_, v)| PathBuf::from(v.into_owned()))
            });

            let Some(path) = file_path else {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(Vec::new())
                    .unwrap();
            };

            match std::fs::read(&path) {
                Ok(bytes) => Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, guess_mime(&path))
                    .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                    .body(bytes)
                    .unwrap(),
                Err(_) => Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(Vec::new())
                    .unwrap(),
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_presets,
            check_health,
            pick_files,
            pick_folder,
            destroy_file,
            save_as_copy,
            reveal_in_folder
        ])
        .run(tauri::generate_context!())
        .expect("error while running HOLD-LINE 2006 desktop application");
}
