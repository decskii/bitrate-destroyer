//! Hardened local HTTP server serving the embedded HOLD-LINE 2006 web UI on 127.0.0.1.
//!
//! Security controls:
//! - Strict loopback binding (127.0.0.1) + Host header validation (blocks DNS rebinding)
//! - Origin & Sec-Fetch-Site validation on POST (blocks cross-origin CSRF from other tabs)
//! - Opaque random job IDs + bounded concurrency (defense in depth; NOT authentication)
//! - OWASP security response headers (CSP, nosniff, X-Frame-Options, CORP, Referrer-Policy)
//! - Strips HTTP-supplied binary/file path overrides (no remote binary execution or local file read)
//! - Bounded temp job retention (evicts oldest jobs beyond MAX_SESSION_JOBS)
//!
//! IMPORTANT: Host/Origin checks do not authenticate callers. Exposing web mode via
//! `--allowed-host` without an external authentication gate (e.g. Cloudflare Access or
//! reverse-proxy auth) is unsupported.

use axum::extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::Router;
use bitrate_destroyer_core::{
    all_presets, check_ffmpeg_health, destroy_audio_file_with_control, find_binary, probe_audio,
    resolve_output_path, DestroyOptions, DestroyResult, DestroyerError, StageProgress,
};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, Hasher};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;

const INDEX_HTML: &str = include_str!("../../../ui/index.html");
const STYLE_CSS: &str = include_str!("../../../ui/style.css");
const APP_JS: &str = include_str!("../../../ui/app.js");
const MAX_SESSION_JOBS: usize = 25;
const MAX_CONCURRENT_JOBS: usize = 4;
const MAX_UPLOAD_BYTES: usize = 100 * 1024 * 1024; // 100 MB per media upload
const MAX_INTERRUPTION_BYTES: usize = 15 * 1024 * 1024; // 15 MB per interruption clip
const MAX_BODY_LIMIT: usize = MAX_UPLOAD_BYTES + MAX_INTERRUPTION_BYTES + 2 * 1024 * 1024;

const WEB_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; media-src 'self' blob:; img-src 'self' data: blob:; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

struct JobRecord {
    job_dir: PathBuf,
    input_path: PathBuf,
    output_path: PathBuf,
    download_name: String,
}

struct AppState {
    session_dir: TempDir,
    jobs: RwLock<HashMap<String, JobRecord>>,
    job_order: RwLock<VecDeque<String>>,
    next_id: AtomicU64,
    active_jobs: AtomicUsize,
    current_stage: RwLock<Option<StageProgress>>,
    active_cancels: RwLock<HashMap<String, Arc<AtomicBool>>>,
    allowed_host: Option<String>,
}

#[derive(Deserialize, Default)]
struct CancelRequest {
    job_id: Option<String>,
}

fn sanitize_client_job_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn cancel_job(state: &AppState, target_job_id: Option<&str>) -> bool {
    let Ok(guard) = state.active_cancels.read() else {
        return false;
    };
    if let Some(id) = target_job_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(flag) = guard.get(id) {
            flag.store(true, Ordering::Relaxed);
            return true;
        }
        return false;
    }
    for flag in guard.values() {
        flag.store(true, Ordering::Relaxed);
    }
    !guard.is_empty()
}

#[derive(Serialize)]
struct WebDestroyResponse {
    job_id: String,
    result: DestroyResult,
}

fn extract_hostname(authority: &str) -> &str {
    let trimmed = authority.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return &trimmed[..=end + 1];
        }
        return "";
    }
    trimmed.split(':').next().unwrap_or("").trim()
}

pub fn is_allowed_host(host: &str, extra_host: Option<&str>) -> bool {
    let trimmed = host.trim();
    if trimmed.contains('/') || trimmed.contains('@') || trimmed.contains(' ') {
        return false;
    }
    let bare = extract_hostname(trimmed).to_ascii_lowercase();
    if matches!(bare.as_str(), "127.0.0.1" | "localhost" | "[::1]") {
        return true;
    }
    if let Some(extra) = extra_host {
        let extra_bare = extract_hostname(extra).to_ascii_lowercase();
        if !extra_bare.is_empty() && bare == extra_bare {
            return true;
        }
    }
    false
}

pub fn is_allowed_origin(origin: &str, extra_host: Option<&str>) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("http://") {
        return is_allowed_host(rest, extra_host);
    }
    if let Some(rest) = lower.strip_prefix("https://") {
        return is_allowed_host(rest, extra_host);
    }
    false
}

async fn security_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let extra = state.allowed_host.as_deref();
    let is_https = req
        .headers()
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("https"))
        .unwrap_or(false);

    // 1. DNS rebinding protection: Host must be localhost/127.0.0.1 or configured --allowed-host
    if let Some(host) = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
    {
        if !is_allowed_host(host, extra) {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "Forbidden Host header." })),
            )
                .into_response();
        }
    }

    // 2. CSRF protection on state-changing requests (POST)
    if req.method() == Method::POST {
        if let Some(origin) = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
        {
            if !is_allowed_origin(origin, extra) {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "error": "Cross-origin POST rejected." })),
                )
                    .into_response();
            }
        }
        if let Some(sfs) = req
            .headers()
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
        {
            if !matches!(sfs, "same-origin" | "none") {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "error": "Cross-site request rejected." })),
                )
                    .into_response();
            }
        }
    }

    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();

    // 3. OWASP / Cloudflare-grade security response headers
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(WEB_CSP),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    if is_https {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }
    if path.starts_with("/api/") {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }

    resp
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
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLE_CSS,
    )
}

async fn js_handler() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        APP_JS,
    )
}

async fn stage_handler(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let stage = state.current_stage.read().ok().and_then(|g| g.clone());
    Json(stage)
}

async fn cancel_handler(
    State(state): State<Arc<AppState>>,
    body: Option<Json<CancelRequest>>,
) -> impl IntoResponse {
    let target = body.and_then(|Json(req)| req.job_id);
    let cancelled = cancel_job(&state, target.as_deref());
    (
        StatusCode::OK,
        Json(serde_json::json!({ "cancelled": cancelled })),
    )
}

async fn presets_handler() -> impl IntoResponse {
    Json(all_presets())
}

async fn health_handler() -> impl IntoResponse {
    // Web mode never accepts arbitrary binary paths over HTTP; always uses system PATH.
    let h = tokio::task::spawn_blocking(move || check_ffmpeg_health(None, None))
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

fn evict_old_jobs(state: &AppState) {
    let mut to_remove = Vec::new();
    if let Ok(mut order) = state.job_order.write() {
        while order.len() > MAX_SESSION_JOBS {
            if let Some(old_id) = order.pop_front() {
                to_remove.push(old_id);
            }
        }
    }
    if !to_remove.is_empty() {
        if let Ok(mut jobs) = state.jobs.write() {
            for id in to_remove {
                if let Some(rec) = jobs.remove(&id) {
                    let _ = std::fs::remove_dir_all(&rec.job_dir);
                }
            }
        }
    }
}

async fn stream_field_to_file(
    field: &mut axum::extract::multipart::Field<'_>,
    dest: &Path,
    max_bytes: usize,
) -> Result<usize, (StatusCode, String)> {
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut written: usize = 0;
    while let Some(chunk) = field
        .chunk()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Upload error: {e}")))?
    {
        written = written.saturating_add(chunk.len());
        if written > max_bytes {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "Uploaded file exceeds maximum allowed size of {} MB.",
                    max_bytes / (1024 * 1024)
                ),
            ));
        }
        file.write_all(&chunk)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    file.flush()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(written)
}

fn generate_job_id(next_id: &AtomicU64) -> String {
    let seq = next_id.fetch_add(1, Ordering::Relaxed);
    let mut h1 = RandomState::new().build_hasher();
    h1.write_u64(seq);
    let mut h2 = RandomState::new().build_hasher();
    h2.write_u64(seq.rotate_left(17));
    format!("job_{:016x}{:016x}", h1.finish(), h2.finish())
}

struct ConcurrencyGuard<'a> {
    counter: &'a AtomicUsize,
}

impl<'a> ConcurrencyGuard<'a> {
    fn try_acquire(counter: &'a AtomicUsize, limit: usize) -> Option<Self> {
        let mut current = counter.load(Ordering::Relaxed);
        loop {
            if current >= limit {
                return None;
            }
            match counter.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(Self { counter }),
                Err(actual) => current = actual,
            }
        }
    }
}

impl Drop for ConcurrencyGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Release);
    }
}

async fn handle_process(
    state: Arc<AppState>,
    mut multipart: Multipart,
    is_preview: bool,
) -> Response {
    let Some(_slot) = ConcurrencyGuard::try_acquire(&state.active_jobs, MAX_CONCURRENT_JOBS) else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({
                "error": "Too many concurrent processing jobs. Please wait and retry."
            })),
        )
            .into_response();
    };

    let job_id = generate_job_id(&state.next_id);
    let job_dir = state.session_dir.path().join(&job_id);
    if let Err(e) = std::fs::create_dir_all(&job_dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    let mut input_path: Option<PathBuf> = None;
    let mut uploaded_intr_path: Option<PathBuf> = None;
    let mut cancel_key: Option<String> = None;
    let mut options = DestroyOptions::default();

    loop {
        let next = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&job_dir);
                let msg = e.to_string();
                let status = if msg.to_ascii_lowercase().contains("length limit") {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::BAD_REQUEST
                };
                return (
                    status,
                    Json(
                        serde_json::json!({ "error": format!("Invalid multipart upload: {msg}") }),
                    ),
                )
                    .into_response();
            }
        };
        let mut field = next;
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            let fname = field
                .file_name()
                .map(sanitize_filename)
                .unwrap_or_else(|| "caller_audio.wav".to_string());
            let dest = job_dir.join(format!("input_{fname}"));
            match stream_field_to_file(&mut field, &dest, MAX_UPLOAD_BYTES).await {
                Ok(n) if n > 0 => input_path = Some(dest),
                Ok(_) => {
                    let _ = std::fs::remove_dir_all(&job_dir);
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "error": "Uploaded file is empty." })),
                    )
                        .into_response();
                }
                Err((code, msg)) => {
                    let _ = std::fs::remove_dir_all(&job_dir);
                    return (code, Json(serde_json::json!({ "error": msg }))).into_response();
                }
            }
        } else if name == "interruption" {
            let fname = field
                .file_name()
                .map(sanitize_filename)
                .unwrap_or_else(|| "interruption.wav".to_string());
            let dest = job_dir.join(format!("intr_{fname}"));
            match stream_field_to_file(&mut field, &dest, MAX_INTERRUPTION_BYTES).await {
                Ok(n) if n > 0 => uploaded_intr_path = Some(dest),
                Ok(_) => {
                    let _ = std::fs::remove_file(&dest);
                }
                Err((code, msg)) => {
                    let _ = std::fs::remove_dir_all(&job_dir);
                    return (code, Json(serde_json::json!({ "error": msg }))).into_response();
                }
            }
        } else if name == "client_job_id" {
            if let Ok(text) = field.text().await {
                cancel_key = sanitize_client_job_id(&text);
            }
        } else if name == "options" {
            match field.text().await {
                Ok(text) => match serde_json::from_str::<DestroyOptions>(&text) {
                    Ok(parsed) => options = parsed,
                    Err(e) => {
                        let _ = std::fs::remove_dir_all(&job_dir);
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(
                                serde_json::json!({ "error": format!("Invalid options JSON: {e}") }),
                            ),
                        )
                            .into_response();
                    }
                },
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&job_dir);
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(
                            serde_json::json!({ "error": format!("Failed reading options: {e}") }),
                        ),
                    )
                        .into_response();
                }
            }
        }
    }

    // Hardening: never trust local binary or file paths supplied in HTTP JSON
    options.ffmpeg_path = None;
    options.ffprobe_path = None;
    options.interruption_path = uploaded_intr_path.map(|p| p.display().to_string());

    let Some(input_path) = input_path else {
        let _ = std::fs::remove_dir_all(&job_dir);
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Missing uploaded 'file' field." })),
        )
            .into_response();
    };

    if is_preview {
        options.preserve_video = false;
        options.loop_seconds = Some(options.loop_seconds.unwrap_or(5.0).clamp(2.0, 8.0));
        options.loops = Some(1);
    }

    if let Err(e) = options.validate() {
        let _ = std::fs::remove_dir_all(&job_dir);
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    let preset = match options.resolve_preset() {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&job_dir);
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
            let _ = std::fs::remove_dir_all(&job_dir);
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
    let cancel_id = cancel_key.unwrap_or_else(|| job_id.clone());
    let cancel_arc = Arc::new(AtomicBool::new(false));
    if let Ok(mut guard) = state.active_cancels.write() {
        guard.insert(cancel_id.clone(), Arc::clone(&cancel_arc));
    }

    let cancel_for_task = Arc::clone(&cancel_arc);
    let res = tokio::task::spawn_blocking(move || {
        let has_video = if opts_clone.preserve_video {
            find_binary("ffprobe", None)
                .ok()
                .and_then(|fp| probe_audio(&fp, &in_clone).ok())
                .map(|s| s.has_video)
                .unwrap_or(false)
        } else {
            false
        };
        let output_path = resolve_output_path(
            &in_clone,
            Some(&out_dir),
            &preset,
            &output_format,
            has_video,
        );
        let download_name = output_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("destroyed.mp3")
            .to_string();
        let result = destroy_audio_file_with_control(
            &in_clone,
            &output_path,
            &opts_clone,
            Some(&cancel_for_task),
            |progress| {
                if let Ok(mut g) = state_for_progress.current_stage.write() {
                    *g = Some(progress);
                }
            },
        );
        if let Ok(mut g) = state_for_progress.current_stage.write() {
            *g = None;
        }
        let result = result?;
        Ok::<_, DestroyerError>((output_path, download_name, result))
    })
    .await;

    if let Ok(mut guard) = state.active_cancels.write() {
        if guard
            .get(&cancel_id)
            .is_some_and(|existing| Arc::ptr_eq(existing, &cancel_arc))
        {
            guard.remove(&cancel_id);
        }
    }

    match res {
        Ok(Ok((output_path, download_name, result))) => {
            if let Ok(mut guard) = state.jobs.write() {
                guard.insert(
                    job_id.clone(),
                    JobRecord {
                        job_dir,
                        input_path,
                        output_path,
                        download_name,
                    },
                );
            }
            if let Ok(mut order) = state.job_order.write() {
                order.push_back(job_id.clone());
            }
            evict_old_jobs(&state);
            (StatusCode::OK, Json(WebDestroyResponse { job_id, result })).into_response()
        }
        Ok(Err(DestroyerError::Cancelled)) => {
            let _ = std::fs::remove_dir_all(&job_dir);
            (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "error": "Processing cancelled." })),
            )
                .into_response()
        }
        Ok(Err(e)) => {
            let _ = std::fs::remove_dir_all(&job_dir);
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response()
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&job_dir);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response()
        }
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
    req_headers: HeaderMap,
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
            let total = bytes.len();
            let mime = guess_mime(&path);
            if let Some(range_hdr) = req_headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                if let Some(spec) = range_hdr.strip_prefix("bytes=") {
                    let first = spec.split(',').next().unwrap_or("");
                    if let Some((start_raw, end_raw)) = first.split_once('-') {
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
                        if let (Some(start), Some(end)) = (start_opt, end_opt) {
                            if start <= end && start < total {
                                let slice = bytes[start..=end].to_vec();
                                let mut headers = HeaderMap::new();
                                headers
                                    .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
                                headers.insert(
                                    header::ACCEPT_RANGES,
                                    HeaderValue::from_static("bytes"),
                                );
                                if let Ok(cr) =
                                    HeaderValue::from_str(&format!("bytes {start}-{end}/{total}"))
                                {
                                    headers.insert(header::CONTENT_RANGE, cr);
                                }
                                if let Ok(cl) = HeaderValue::from_str(&slice.len().to_string()) {
                                    headers.insert(header::CONTENT_LENGTH, cl);
                                }
                                return (StatusCode::PARTIAL_CONTENT, headers, slice)
                                    .into_response();
                            }
                        }
                    }
                }
            }
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            if let Ok(cl) = HeaderValue::from_str(&total.to_string()) {
                headers.insert(header::CONTENT_LENGTH, cl);
            }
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

pub fn build_router(allowed_host: Option<String>) -> std::io::Result<Router> {
    let state = Arc::new(AppState {
        session_dir: TempDir::new()?,
        jobs: RwLock::new(HashMap::new()),
        job_order: RwLock::new(VecDeque::new()),
        next_id: AtomicU64::new(0),
        active_jobs: AtomicUsize::new(0),
        current_stage: RwLock::new(None),
        active_cancels: RwLock::new(HashMap::new()),
        allowed_host,
    });

    Ok(Router::new()
        .route("/", get(index_handler))
        .route("/style.css", get(css_handler))
        .route("/app.js", get(js_handler))
        .route("/api/presets", get(presets_handler))
        .route("/api/health", get(health_handler))
        .route("/api/stage", get(stage_handler))
        .route("/api/cancel", post(cancel_handler))
        .route("/api/destroy", post(destroy_handler))
        .route("/api/preview", post(preview_handler))
        .route("/api/audio/{job_id}/{kind}", get(audio_handler))
        .route("/api/download/{job_id}", get(download_handler))
        .layer(DefaultBodyLimit::max(MAX_BODY_LIMIT))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            security_middleware,
        ))
        .with_state(state))
}

pub async fn serve(port: u16, open_browser: bool) -> std::io::Result<()> {
    serve_with_host(port, open_browser, None).await
}

pub async fn serve_with_host(
    port: u16,
    open_browser: bool,
    allowed_host: Option<String>,
) -> std::io::Result<()> {
    let has_extra_host = allowed_host.is_some();
    let app = build_router(allowed_host)?;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let bound_port = listener.local_addr()?.port();
    let url = format!("http://127.0.0.1:{bound_port}");
    println!("HOLD-LINE 2006 Web Console listening on {url}");
    if has_extra_host {
        eprintln!(
            "WARNING: --allowed-host does NOT authenticate callers. Protect this endpoint with external authentication (e.g. Cloudflare Access or reverse-proxy auth) before exposing it beyond loopback."
        );
    }
    println!("Press Ctrl+C to hang up.");

    if open_browser {
        let _ = open::that(&url);
    }

    axum::serve(listener, app).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_host_validation_blocks_dns_rebinding() {
        assert!(is_allowed_host("127.0.0.1:4747", None));
        assert!(is_allowed_host("localhost:4747", None));
        assert!(is_allowed_host("[::1]:4747", None));
        assert!(is_allowed_host("[::1]", None));
        assert!(is_allowed_host("127.0.0.1", None));
        assert!(is_allowed_host("pbx.example.com", Some("pbx.example.com")));
        assert!(!is_allowed_host("evil.example.com", None));
        assert!(!is_allowed_host("127.0.0.1.evil.com:4747", None));
        assert!(!is_allowed_host("127.0.0.1@evil.com", None));
        assert!(!is_allowed_host("[::1", None));
    }

    #[test]
    fn test_origin_validation_blocks_cross_site_csrf() {
        assert!(is_allowed_origin("http://127.0.0.1:4747", None));
        assert!(is_allowed_origin("http://localhost:4747", None));
        assert!(is_allowed_origin("http://[::1]:4747", None));
        assert!(is_allowed_origin(
            "https://pbx.example.com",
            Some("pbx.example.com")
        ));
        assert!(!is_allowed_origin("https://evil.example.com", None));
        assert!(!is_allowed_origin("http://evil.com", None));
        assert!(!is_allowed_origin("http://127.0.0.1:4747/path", None));
        assert!(!is_allowed_origin("null", None));
    }

    #[test]
    fn test_per_job_cancel_does_not_affect_other_jobs() {
        let state = AppState {
            session_dir: TempDir::new().unwrap(),
            jobs: RwLock::new(HashMap::new()),
            job_order: RwLock::new(VecDeque::new()),
            next_id: AtomicU64::new(0),
            active_jobs: AtomicUsize::new(0),
            current_stage: RwLock::new(None),
            active_cancels: RwLock::new(HashMap::new()),
            allowed_host: None,
        };
        let flag_a = Arc::new(AtomicBool::new(false));
        let flag_b = Arc::new(AtomicBool::new(false));
        {
            let mut g = state.active_cancels.write().unwrap();
            g.insert("job-a".into(), Arc::clone(&flag_a));
            g.insert("job-b".into(), Arc::clone(&flag_b));
        }

        assert!(cancel_job(&state, Some("job-a")));
        assert!(flag_a.load(Ordering::Relaxed));
        assert!(!flag_b.load(Ordering::Relaxed));
    }

    #[test]
    fn test_job_ids_are_opaque_and_unique() {
        let counter = AtomicU64::new(0);
        let a = generate_job_id(&counter);
        let b = generate_job_id(&counter);
        assert_ne!(a, b);
        assert!(a.starts_with("job_"));
        assert_eq!(a.len(), 4 + 32);
        assert!(a[4..].chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, "job_1");
    }

    async fn send_raw_request(addr: SocketAddr, req: &str) -> String {
        use tokio::io::AsyncReadExt;
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test]
    async fn test_router_rejects_disallowed_host_and_origin() {
        let app = build_router(Some("pbx.example.com".into())).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // 1. Disallowed Host rejected on GET /api/presets
        let resp = send_raw_request(
            addr,
            "GET /api/presets HTTP/1.1\r\nHost: evil.example.com\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "resp={resp}");

        // 2. Disallowed Host rejected on job audio route
        let resp = send_raw_request(
            addr,
            "GET /api/audio/job_1/original HTTP/1.1\r\nHost: evil.example.com\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "resp={resp}");

        // 3. Cross-origin POST rejected on /api/cancel
        let resp = send_raw_request(
            addr,
            "POST /api/cancel HTTP/1.1\r\nHost: pbx.example.com\r\nOrigin: https://evil.example.com\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "resp={resp}");

        // 4. Cross-site Sec-Fetch-Site rejected on POST /api/cancel
        let resp = send_raw_request(
            addr,
            "POST /api/cancel HTTP/1.1\r\nHost: pbx.example.com\r\nOrigin: https://pbx.example.com\r\nSec-Fetch-Site: cross-site\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "resp={resp}");

        // 5. Allowed Host + Origin accepted on POST /api/cancel
        let resp = send_raw_request(
            addr,
            "POST /api/cancel HTTP/1.1\r\nHost: pbx.example.com\r\nOrigin: https://pbx.example.com\r\nSec-Fetch-Site: same-origin\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "resp={resp}");

        server.abort();
    }
}
