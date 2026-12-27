//! Tauri v2 desktop backend for HOLD-LINE 2006.

use bitrate_destroyer_core::{
    all_presets, check_ffmpeg_health, destroy_audio_file_with_control, find_binary, probe_audio,
    resolve_output_path, AudioStats, DegradationPreset, DestroyOptions, DestroyResult,
    FfmpegHealth,
};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use tauri::http::{header, Response, StatusCode};
use tauri::{AppHandle, DragDropEvent, Emitter, Manager, State, WindowEvent};
use tempfile::TempDir;

static PREVIEW_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_SESSION_PREVIEWS: usize = 15;

#[derive(Clone, Default)]
struct CancelFlag(Arc<AtomicBool>);

#[derive(Clone)]
struct PreviewStore {
    dir: Arc<TempDir>,
    files: Arc<RwLock<VecDeque<PathBuf>>>,
}

impl PreviewStore {
    fn new() -> Self {
        let dir = TempDir::new().expect("failed to create preview temp directory");
        Self {
            dir: Arc::new(dir),
            files: Arc::new(RwLock::new(VecDeque::new())),
        }
    }

    fn path_for(&self, filename: &str) -> PathBuf {
        self.dir.path().join(filename)
    }

    fn record_and_evict(&self, path: PathBuf) {
        if let Ok(mut queue) = self.files.write() {
            queue.push_back(path);
            while queue.len() > MAX_SESSION_PREVIEWS {
                if let Some(old) = queue.pop_front() {
                    let _ = std::fs::remove_file(old);
                }
            }
        }
    }
}

#[derive(Clone, Default)]
struct AllowedPaths {
    files: Arc<RwLock<HashSet<PathBuf>>>,
    dirs: Arc<RwLock<HashSet<PathBuf>>>,
}

impl AllowedPaths {
    fn allow(&self, path: &Path) {
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if canon.is_dir() {
            if let Ok(mut guard) = self.dirs.write() {
                guard.insert(canon);
            }
        } else if let Ok(mut guard) = self.files.write() {
            guard.insert(canon);
        }
    }

    fn is_allowed(&self, path: &Path) -> bool {
        let Ok(canon) = std::fs::canonicalize(path) else {
            return false;
        };
        self.files
            .read()
            .map(|guard| guard.contains(&canon))
            .unwrap_or(false)
    }

    fn is_allowed_dir(&self, path: &Path) -> bool {
        let Ok(canon) = std::fs::canonicalize(path) else {
            return false;
        };
        canon.is_dir()
            && self
                .dirs
                .read()
                .map(|guard| guard.contains(&canon))
                .unwrap_or(false)
    }
}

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
async fn probe_file(
    allowed: State<'_, AllowedPaths>,
    input_path: String,
    ffprobe_path: Option<String>,
) -> Result<AudioStats, String> {
    let allowed = allowed.inner().clone();
    tokio::task::spawn_blocking(move || {
        let p = Path::new(&input_path);
        if !allowed.is_allowed(p) {
            return Err("Access denied: path is not in the active session allowlist.".into());
        }
        let ffprobe_exe =
            find_binary("ffprobe", ffprobe_path.as_deref()).map_err(|e| e.to_string())?;
        probe_audio(&ffprobe_exe, p).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn expand_paths(
    allowed: State<'_, AllowedPaths>,
    paths: Vec<String>,
) -> Result<Vec<String>, String> {
    let allowed = allowed.inner().clone();
    tokio::task::spawn_blocking(move || {
        const MEDIA_EXTS: &[&str] = &[
            "mp3", "wav", "flac", "ogg", "m4a", "aac", "opus", "wma", "amr", "aiff", "mp4", "mkv",
            "webm", "mov", "avi", "m4v",
        ];
        let mut out = Vec::new();
        for raw in paths {
            let p = PathBuf::from(&raw);
            // Only expand files/directories previously authorized by native OS drag-drop or file dialog.
            if p.is_file() {
                if allowed.is_allowed(&p) {
                    out.push(p.display().to_string());
                }
            } else if p.is_dir() && allowed.is_allowed_dir(&p) {
                if let Ok(entries) = std::fs::read_dir(&p) {
                    let mut dir_files: Vec<PathBuf> = entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|child| {
                            child.is_file()
                                && child
                                    .extension()
                                    .and_then(|e| e.to_str())
                                    .map(|e| MEDIA_EXTS.contains(&e.to_ascii_lowercase().as_str()))
                                    .unwrap_or(false)
                        })
                        .collect();
                    dir_files.sort();
                    for c in dir_files {
                        allowed.allow(&c);
                        out.push(c.display().to_string());
                    }
                }
            }
        }
        out
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_files(allowed: State<'_, AllowedPaths>) -> Result<Vec<String>, String> {
    let allowed = allowed.inner().clone();
    tokio::task::spawn_blocking(move || {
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
            .map(|p| {
                allowed.allow(&p);
                p.display().to_string()
            })
            .collect()
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_interruption_file(
    allowed: State<'_, AllowedPaths>,
) -> Result<Option<String>, String> {
    let allowed = allowed.inner().clone();
    tokio::task::spawn_blocking(move || {
        rfd::FileDialog::new()
            .set_title("Select Custom Operator Interruption Audio Clip")
            .add_filter(
                "Audio",
                &["mp3", "wav", "flac", "ogg", "m4a", "aac", "opus"],
            )
            .add_filter("All Files", &["*"])
            .pick_file()
            .map(|p| {
                allowed.allow(&p);
                p.display().to_string()
            })
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_folder(allowed: State<'_, AllowedPaths>) -> Result<Option<String>, String> {
    let allowed = allowed.inner().clone();
    tokio::task::spawn_blocking(move || {
        rfd::FileDialog::new()
            .set_title("Select Default Output Folder")
            .pick_folder()
            .map(|p| {
                allowed.allow(&p);
                p.display().to_string()
            })
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn cancel_processing(cancel: State<'_, CancelFlag>) {
    cancel.0.store(true, Ordering::Relaxed);
}

#[tauri::command]
async fn destroy_file(
    app: AppHandle,
    allowed: State<'_, AllowedPaths>,
    cancel: State<'_, CancelFlag>,
    input_path: String,
    output_dir: Option<String>,
    options: DestroyOptions,
) -> Result<DestroyResult, String> {
    let allowed = allowed.inner().clone();
    let cancel_arc = cancel.0.clone();
    cancel_arc.store(false, Ordering::Relaxed);
    tokio::task::spawn_blocking(move || {
        let in_path = PathBuf::from(&input_path);
        if !allowed.is_allowed(&in_path) {
            return Err("Access denied: input path is not in the active session allowlist.".into());
        }
        if let Some(ref intr) = options.interruption_path {
            let intr_trimmed = intr.trim();
            if !intr_trimmed.is_empty() && !allowed.is_allowed(Path::new(intr_trimmed)) {
                return Err(
                    "Access denied: interruption clip is not in the active session allowlist."
                        .into(),
                );
            }
        }
        options.validate().map_err(|e| e.to_string())?;
        let preset = options.resolve_preset().map_err(|e| e.to_string())?;
        let fmt = options.resolved_format().map_err(|e| e.to_string())?;
        let has_video = if options.preserve_video {
            find_binary("ffprobe", options.ffprobe_path.as_deref())
                .ok()
                .and_then(|fp| probe_audio(&fp, &in_path).ok())
                .map(|s| s.has_video)
                .unwrap_or(false)
        } else {
            false
        };
        let out_dir_pb = output_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        if let Some(ref dir) = out_dir_pb {
            if !allowed.is_allowed_dir(dir) {
                return Err(
                    "Access denied: output folder must be selected via Browse… in this session."
                        .into(),
                );
            }
        }
        let out_path =
            resolve_output_path(&in_path, out_dir_pb.as_deref(), &preset, &fmt, has_video);
        let res = destroy_audio_file_with_control(
            &in_path,
            &out_path,
            &options,
            Some(&cancel_arc),
            |progress| {
                let _ = app.emit("destroy-stage", &progress);
            },
        )
        .map_err(|e| e.to_string())?;
        allowed.allow(&out_path);
        Ok(res)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn preview_file(
    app: AppHandle,
    allowed: State<'_, AllowedPaths>,
    previews: State<'_, PreviewStore>,
    cancel: State<'_, CancelFlag>,
    input_path: String,
    mut options: DestroyOptions,
) -> Result<DestroyResult, String> {
    let allowed = allowed.inner().clone();
    let previews = previews.inner().clone();
    let cancel_arc = cancel.0.clone();
    cancel_arc.store(false, Ordering::Relaxed);
    tokio::task::spawn_blocking(move || {
        let in_path = PathBuf::from(&input_path);
        if !allowed.is_allowed(&in_path) {
            return Err("Access denied: input path is not in the active session allowlist.".into());
        }
        if let Some(ref intr) = options.interruption_path {
            let intr_trimmed = intr.trim();
            if !intr_trimmed.is_empty() && !allowed.is_allowed(Path::new(intr_trimmed)) {
                return Err(
                    "Access denied: interruption clip is not in the active session allowlist."
                        .into(),
                );
            }
        }
        options.preserve_video = false;
        options.loop_seconds = Some(options.loop_seconds.unwrap_or(5.0).clamp(2.0, 5.0));
        options.loops = Some(1);
        options.validate().map_err(|e| e.to_string())?;
        let preset = options.resolve_preset().map_err(|e| e.to_string())?;
        let fmt = options.resolved_format().map_err(|e| e.to_string())?;
        let seq = PREVIEW_COUNTER.fetch_add(1, Ordering::Relaxed) + 1;
        let out_path = previews.path_for(&format!("preview_{seq}_{}.{fmt}", preset.id));
        let res = destroy_audio_file_with_control(
            &in_path,
            &out_path,
            &options,
            Some(&cancel_arc),
            |progress| {
                let _ = app.emit("destroy-stage", &progress);
            },
        )
        .map_err(|e| e.to_string())?;
        allowed.allow(&out_path);
        previews.record_and_evict(out_path);
        Ok(res)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_as_copy(
    allowed: State<'_, AllowedPaths>,
    source_path: String,
) -> Result<Option<String>, String> {
    let allowed = allowed.inner().clone();
    tokio::task::spawn_blocking(move || {
        let src = PathBuf::from(&source_path);
        if !allowed.is_allowed(&src) {
            return Err("Access denied: path is not in the active session allowlist.".into());
        }
        if !src.is_file() {
            return Err(format!("Output file no longer exists: '{}'", src.display()));
        }
        let default_name = src
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("destroyed.mp3");
        let dest = rfd::FileDialog::new()
            .set_title("Save Destroyed File As")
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
async fn save_receipt_png(png_bytes: Vec<u8>) -> Result<Option<String>, String> {
    const MAX_RECEIPT_PNG_BYTES: usize = 10 * 1024 * 1024;
    const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
    if png_bytes.len() > MAX_RECEIPT_PNG_BYTES {
        return Err("Receipt PNG exceeds maximum allowed size (10 MB).".into());
    }
    if !png_bytes.starts_with(PNG_MAGIC) {
        return Err("Invalid receipt PNG payload.".into());
    }
    tokio::task::spawn_blocking(move || {
        let dest = rfd::FileDialog::new()
            .set_title("Save Destruction Receipt PNG")
            .set_file_name("holdline2006_receipt.png")
            .add_filter("PNG Image", &["png"])
            .save_file();
        if let Some(target) = dest {
            std::fs::write(&target, &png_bytes).map_err(|e| e.to_string())?;
            Ok(Some(target.display().to_string()))
        } else {
            Ok(None)
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn reveal_in_folder(allowed: State<'_, AllowedPaths>, path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if !allowed.is_allowed(&p) {
        return Err("Access denied: path is not in the active session allowlist.".into());
    }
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

fn handle_pbx_request(
    allowed: &AllowedPaths,
    uri_str: &str,
    range_hdr: Option<&str>,
    tauri_origin: &str,
) -> Response<Vec<u8>> {
    let parsed = url::Url::parse(uri_str).ok();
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

    if !allowed.is_allowed(&path) {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .body(Vec::new())
            .unwrap();
    }

    match std::fs::read(&path) {
        Ok(bytes) => {
            let total = bytes.len();
            let mime = guess_mime(&path);
            if let Some(range_hdr) = range_hdr {
                if let Some(spec) = range_hdr.strip_prefix("bytes=") {
                    let first_range = spec.split(',').next().unwrap_or("").trim();
                    let range_opt = if total == 0 {
                        None
                    } else if let Some((start_raw, end_raw)) = first_range.split_once('-') {
                        let start_str = start_raw.trim();
                        let end_str = end_raw.trim();
                        let (start_opt, end_opt) = if start_str.is_empty() {
                            match end_str.parse::<usize>().ok().filter(|&n| n > 0) {
                                Some(suffix) => (
                                    Some(total.saturating_sub(suffix)),
                                    Some(total.saturating_sub(1)),
                                ),
                                None => (None, None),
                            }
                        } else {
                            let s = start_str.parse::<usize>().ok();
                            let e = if end_str.is_empty() {
                                Some(total.saturating_sub(1))
                            } else {
                                end_str
                                    .parse::<usize>()
                                    .ok()
                                    .map(|e| e.min(total.saturating_sub(1)))
                            };
                            (s, e)
                        };
                        match (start_opt, end_opt) {
                            (Some(start), Some(end)) if start <= end && start < total => {
                                Some((start, end))
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let Some((start, end)) = range_opt else {
                        return Response::builder()
                            .status(StatusCode::RANGE_NOT_SATISFIABLE)
                            .header(header::ACCEPT_RANGES, "bytes")
                            .header(header::CONTENT_RANGE, format!("bytes */{total}"))
                            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, tauri_origin)
                            .body(Vec::new())
                            .unwrap();
                    };
                    let slice = bytes[start..=end].to_vec();
                    return Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(header::CONTENT_TYPE, mime)
                        .header(header::ACCEPT_RANGES, "bytes")
                        .header(
                            header::CONTENT_RANGE,
                            format!("bytes {start}-{end}/{total}"),
                        )
                        .header(header::CONTENT_LENGTH, slice.len().to_string())
                        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, tauri_origin)
                        .body(slice)
                        .unwrap();
                }
            }
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime)
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::CONTENT_LENGTH, total.to_string())
                .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, tauri_origin)
                .body(bytes)
                .unwrap()
        }
        Err(_) => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Vec::new())
            .unwrap(),
    }
}

pub fn run() {
    let allowed_paths = AllowedPaths::default();
    let preview_store = PreviewStore::new();
    let cancel_flag = CancelFlag::default();
    let allowed_for_proto = allowed_paths.clone();
    #[cfg(windows)]
    let tauri_origin = "http://tauri.localhost";
    #[cfg(not(windows))]
    let tauri_origin = "tauri://localhost";

    tauri::Builder::default()
        .manage(allowed_paths)
        .manage(preview_store)
        .manage(cancel_flag)
        .on_window_event(|window, event| {
            if let WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }) = event {
                let allowed = window.state::<AllowedPaths>();
                for p in paths {
                    allowed.allow(p);
                }
            }
        })
        .register_uri_scheme_protocol("pbx", move |_ctx, req| {
            let uri_str = req.uri().to_string();
            let range_hdr = req
                .headers()
                .get(header::RANGE)
                .and_then(|v| v.to_str().ok());
            handle_pbx_request(&allowed_for_proto, &uri_str, range_hdr, tauri_origin)
        })
        .invoke_handler(tauri::generate_handler![
            get_presets,
            check_health,
            probe_file,
            expand_paths,
            pick_files,
            pick_interruption_file,
            pick_folder,
            cancel_processing,
            destroy_file,
            preview_file,
            save_as_copy,
            save_receipt_png,
            reveal_in_folder
        ])
        .run(tauri::generate_context!())
        .expect("error while running HOLD-LINE 2006 desktop application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_allowed_paths_enforces_session_allowlist_and_parent_dir() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("song.mp3");
        let unlisted = TempDir::new().unwrap();
        let secret = unlisted.path().join("secret.txt");
        std::fs::write(&file, b"audio").unwrap();
        std::fs::write(&secret, b"nope").unwrap();

        let allowed = AllowedPaths::default();
        assert!(!allowed.is_allowed(&file));
        assert!(!allowed.is_allowed(&secret));

        allowed.allow(&file);
        assert!(allowed.is_allowed(&file));
        assert!(!allowed.is_allowed(&secret));

        // Dropping a directory authorizes ONLY directory expansion, NOT arbitrary sibling files.
        let dir_drop = TempDir::new().unwrap();
        let child = dir_drop.path().join("track.wav");
        let secret_sibling = dir_drop.path().join("secrets.txt");
        std::fs::write(&child, b"wav").unwrap();
        std::fs::write(&secret_sibling, b"top-secret").unwrap();
        allowed.allow(dir_drop.path());
        assert!(allowed.is_allowed_dir(dir_drop.path()));
        assert!(!allowed.is_allowed(&secret_sibling));
        assert!(!allowed.is_allowed(&child));
        // Only once expand_paths explicitly allows a media child does it gain file access.
        allowed.allow(&child);
        assert!(allowed.is_allowed(&child));
        assert!(!allowed.is_allowed(&secret_sibling));

        // Unauthorized output directory must be rejected until explicitly allowed via pick_folder.
        let unauth_out = TempDir::new().unwrap();
        assert!(!allowed.is_allowed_dir(unauth_out.path()));
        allowed.allow(unauth_out.path());
        assert!(allowed.is_allowed_dir(unauth_out.path()));
    }

    #[test]
    fn test_preview_store_evicts_old_files_and_cleans_on_drop() {
        let store = PreviewStore::new();
        let dir_path = store.dir.path().to_path_buf();
        let mut created = Vec::new();
        for i in 0..(MAX_SESSION_PREVIEWS + 3) {
            let p = store.path_for(&format!("preview_{i}.mp3"));
            std::fs::write(&p, b"data").unwrap();
            store.record_and_evict(p.clone());
            created.push(p);
        }
        assert!(!created[0].exists());
        assert!(!created[1].exists());
        assert!(!created[2].exists());
        assert!(created.last().unwrap().exists());
        drop(store);
        assert!(!dir_path.exists());
    }

    #[test]
    fn test_pbx_protocol_enforces_allowlist_and_range_requests() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("clip.mp3");
        let payload: Vec<u8> = (0u8..100).collect();
        std::fs::write(&file, &payload).unwrap();

        let allowed = AllowedPaths::default();
        let encoded = url::form_urlencoded::byte_serialize(file.to_string_lossy().as_bytes())
            .collect::<String>();
        let uri = format!("pbx://localhost/file?path={encoded}");

        // Missing path -> 400
        let r_bad = handle_pbx_request(
            &allowed,
            "pbx://localhost/file",
            None,
            "http://tauri.localhost",
        );
        assert_eq!(r_bad.status(), StatusCode::BAD_REQUEST);

        // Unlisted path -> 403
        let r_forb = handle_pbx_request(&allowed, &uri, None, "http://tauri.localhost");
        assert_eq!(r_forb.status(), StatusCode::FORBIDDEN);

        // Allowed path -> 200 with nosniff & full bytes
        allowed.allow(&file);
        let r_ok = handle_pbx_request(&allowed, &uri, None, "http://tauri.localhost");
        assert_eq!(r_ok.status(), StatusCode::OK);
        assert_eq!(
            r_ok.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );
        assert_eq!(r_ok.body(), &payload);

        // Range request -> 206 Partial Content
        let r_range = handle_pbx_request(
            &allowed,
            &uri,
            Some("bytes=10-19"),
            "http://tauri.localhost",
        );
        assert_eq!(r_range.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            r_range.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes 10-19/100"
        );
        assert_eq!(r_range.body(), &payload[10..=19]);
    }
}
