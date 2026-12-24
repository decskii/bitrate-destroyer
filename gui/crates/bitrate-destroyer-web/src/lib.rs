//! Local HTTP server serving the embedded HOLD-LINE 2006 web UI on 127.0.0.1.

use axum::extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::Router;
use bitrate_destroyer_core::{
    all_presets, check_ffmpeg_health, destroy_audio_file_with_progress, find_binary, probe_audio,
    resolve_output_path, DestroyOptions, DestroyResult, StageProgress,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use tempfile::TempDir;

const INDEX_HTML: &str = include_str!("../../../ui/index.html");
const STYLE_CSS: &str = include_str!("../../../ui/style.css");
const APP_JS: &str = include_str!("../../../ui/app.js");

struct JobRecord {
    input_path: PathBuf,
    output_path: PathBuf,
    download_name: String,
}

struct AppState {
    session_dir: TempDir,
    jobs: RwLock<HashMap<String, JobRecord>>,
    next_id: AtomicU64,
    current_stage: RwLock<Option<StageProgress>>,
}

#[derive(Deserialize)]
struct HealthQuery {
    ffmpeg_path: Option<String>,
    ffprobe_path: Option<String>,
}

#[derive(Serialize)]
struct WebDestroyResponse {
    job_id: String,
    result: DestroyResult,
}

fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("caller_audio.wav");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "caller_audio.wav".into()
    } else {
        cleaned
    }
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

async fn index_handler() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn css_handler() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], STYLE_CSS)
}

async fn js_handler() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
        APP_JS,
    )
}

async fn stage_handler(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let stage = state.current_stage.read().ok().and_then(|g| g.clone());
    Json(stage)
}

async fn presets_handler() -> impl IntoResponse {
    Json(all_presets())
}

async fn health_handler(Query(q): Query<HealthQuery>) -> impl IntoResponse {
    let h = tokio::task::spawn_blocking(move || {
        check_ffmpeg_health(q.ffmpeg_path.as_deref(), q.ffprobe_path.as_deref())
    })
    .await
    .unwrap_or_else(|e| bitrate_destroyer_core::FfmpegHealth {
        ffmpeg_found: false,
        ffprobe_found: false,
        ffmpeg_path: None,
        ffprobe_path: None,
        ffmpeg_version: None,
        has_mp3: false,
        has_alaw: false,
        has_g726: false,
        has_gsm: false,
        has_amrnb: false,
        error: Some(e.to_string()),
    });
    Json(h)
}

async fn handle_process(
    state: Arc<AppState>,
    mut multipart: Multipart,
    is_preview: bool,
) -> Response {
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut file_name = String::from("caller_audio.wav");
    let mut intr_bytes: Option<Vec<u8>> = None;
    let mut intr_name = String::from("interruption.wav");
    let mut options = DestroyOptions::default();

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            if let Some(fname) = field.file_name() {
                file_name = sanitize_filename(fname);
            }
            match field.bytes().await {
                Ok(b) => file_bytes = Some(b.to_vec()),
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "error": format!("Upload error: {e}") })),
                    )
                        .into_response();
                }
            }
        } else if name == "interruption" {
            if let Some(fname) = field.file_name() {
                intr_name = sanitize_filename(fname);
            }
            if let Ok(b) = field.bytes().await {
                if !b.is_empty() {
                    intr_bytes = Some(b.to_vec());
                }
            }
        } else if name == "options" {
            match field.text().await {
                Ok(text) => match serde_json::from_str::<DestroyOptions>(&text) {
                    Ok(parsed) => options = parsed,
                    Err(e) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({ "error": format!("Invalid options JSON: {e}") })),
                        )
                            .into_response();
                    }
                },
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "error": format!("Failed reading options: {e}") })),
                    )
                        .into_response();
                }
            }
        }
    }

    let Some(bytes) = file_bytes else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Missing uploaded 'file' field." })),
        )
            .into_response();
    };

    let job_num = state.next_id.fetch_add(1, Ordering::Relaxed) + 1;
    let job_id = format!("job_{job_num}");
    let job_dir = state.session_dir.path().join(&job_id);
    if let Err(e) = std::fs::create_dir_all(&job_dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    let input_path = job_dir.join(&file_name);
    if let Err(e) = tokio::fs::write(&input_path, &bytes).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    if let Some(ib) = intr_bytes {
        let intr_path = job_dir.join(format!("intr_{intr_name}"));
        if tokio::fs::write(&intr_path, &ib).await.is_ok() {
            options.interruption_path = Some(intr_path.display().to_string());
        }
    }

    if is_preview {
        options.preserve_video = false;
        options.loop_seconds = Some(options.loop_seconds.unwrap_or(5.0).min(8.0).max(2.0));
        options.loops = Some(1);
    }

    let preset = match options.resolve_preset() {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let output_format = match options.resolved_format() {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let in_clone = input_path.clone();
    let out_dir = job_dir.join("out");
    let opts_clone = options.clone();
    let state_for_progress = Arc::clone(&state);

    let res = tokio::task::spawn_blocking(move || {
        let has_video = if opts_clone.preserve_video {
            find_binary("ffprobe", opts_clone.ffprobe_path.as_deref())
                .ok()
                .and_then(|fp| probe_audio(&fp, &in_clone).ok())
                .map(|s| s.has_video)
                .unwrap_or(false)
        } else {
            false
        };
        let output_path =
            resolve_output_path(&in_clone, Some(&out_dir), &preset, &output_format, has_video);
        let download_name = output_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("destroyed.mp3")
            .to_string();
        let result = destroy_audio_file_with_progress(
            &in_clone,
            &output_path,
            &opts_clone,
            |progress| {
                if let Ok(mut g) = state_for_progress.current_stage.write() {
                    *g = Some(progress);
                }
            },
        )?;
        if let Ok(mut g) = state_for_progress.current_stage.write() {
            *g = None;
        }
        Ok::<_, bitrate_destroyer_core::DestroyerError>((output_path, download_name, result))
    })
    .await;

    match res {
        Ok(Ok((output_path, download_name, result))) => {
            if let Ok(mut guard) = state.jobs.write() {
                guard.insert(
                    job_id.clone(),
                    JobRecord {
                        input_path,
                        output_path,
                        download_name,
                    },
                );
            }
            (StatusCode::OK, Json(WebDestroyResponse { job_id, result })).into_response()
        }
        Ok(Err(e)) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn destroy_handler(State(state): State<Arc<AppState>>, multipart: Multipart) -> Response {
    handle_process(state, multipart, false).await
}

async fn preview_handler(State(state): State<Arc<AppState>>, multipart: Multipart) -> Response {
    handle_process(state, multipart, true).await
}

async fn audio_handler(
    State(state): State<Arc<AppState>>,
    AxumPath((job_id, kind)): AxumPath<(String, String)>,
) -> Response {
    let path = {
        let Ok(guard) = state.jobs.read() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let Some(rec) = guard.get(&job_id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        match kind.as_str() {
            "original" => rec.input_path.clone(),
            "destroyed" => rec.output_path.clone(),
            _ => return StatusCode::NOT_FOUND.into_response(),
        }
    };

    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, guess_mime(&path).parse().unwrap());
            headers.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
            (StatusCode::OK, headers, bytes).into_response()
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn download_handler(
    State(state): State<Arc<AppState>>,
    AxumPath(job_id): AxumPath<String>,
) -> Response {
    let (path, name) = {
        let Ok(guard) = state.jobs.read() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let Some(rec) = guard.get(&job_id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        (rec.output_path.clone(), rec.download_name.clone())
    };

    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, guess_mime(&path).parse().unwrap());
            let disp = format!("attachment; filename=\"{name}\"");
            if let Ok(val) = disp.parse() {
                headers.insert(header::CONTENT_DISPOSITION, val);
            }
            (StatusCode::OK, headers, bytes).into_response()
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

pub fn build_router() -> std::io::Result<Router> {
    let state = Arc::new(AppState {
        session_dir: TempDir::new()?,
        jobs: RwLock::new(HashMap::new()),
        next_id: AtomicU64::new(0),
        current_stage: RwLock::new(None),
    });

    Ok(Router::new()
        .route("/", get(index_handler))
        .route("/style.css", get(css_handler))
        .route("/app.js", get(js_handler))
        .route("/api/presets", get(presets_handler))
        .route("/api/health", get(health_handler))
        .route("/api/stage", get(stage_handler))
        .route("/api/destroy", post(destroy_handler))
        .route("/api/preview", post(preview_handler))
        .route("/api/audio/{job_id}/{kind}", get(audio_handler))
        .route("/api/download/{job_id}", get(download_handler))
        .layer(DefaultBodyLimit::max(512 * 1024 * 1024))
        .with_state(state))
}

pub async fn serve(port: u16, open_browser: bool) -> std::io::Result<()> {
    let app = build_router()?;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let bound_port = listener.local_addr()?.port();
    let url = format!("http://127.0.0.1:{bound_port}");
    println!("HOLD-LINE 2006 Web Console listening on {url}");
    println!("Press Ctrl+C to hang up.");

    if open_browser {
        let _ = open::that(&url);
    }

    axum::serve(listener, app).await
}
