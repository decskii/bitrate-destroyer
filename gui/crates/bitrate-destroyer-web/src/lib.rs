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

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, Request, State};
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
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

const INDEX_HTML: &str = include_str!("../../../ui/index.html");
const STYLE_CSS: &str = include_str!("../../../ui/style.css");
const APP_JS: &str = include_str!("../../../ui/app.js");
const MAX_SESSION_JOBS: usize = 25;
const MAX_CONCURRENT_JOBS: usize = 4;
const MAX_UPLOAD_BYTES: usize = 100 * 1024 * 1024; // 100 MB per media upload
const MAX_INTERRUPTION_BYTES: usize = 15 * 1024 * 1024; // 15 MB per interruption clip
const MAX_BODY_LIMIT: usize = MAX_UPLOAD_BYTES + MAX_INTERRUPTION_BYTES + 2 * 1024 * 1024;
const MAX_CANCEL_BODY_BYTES: usize = 1024;
const MAX_OPTIONS_BYTES: usize = 16 * 1024;
const MAX_CLIENT_JOB_ID_BYTES: usize = 128;
const MAX_MULTIPART_FIELDS: usize = 16;
const UPLOAD_CHUNK_TIMEOUT_SECS: u64 = 30;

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
    stages: RwLock<HashMap<String, StageProgress>>,
    active_cancels: RwLock<HashMap<String, Arc<AtomicBool>>>,
    allowed_host: Option<String>,
}

#[derive(Deserialize, Default)]
struct StageQuery {
    job_id: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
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
    if let Some(raw) = target_job_id {
        let id = raw.trim();
        if id.is_empty() {
            return false;
        }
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

fn parse_host_authority(authority: &str) -> Option<&str> {
    let trimmed = authority.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| {
            matches!(c, '/' | '@' | '\\' | '?' | '#') || c.is_whitespace() || c.is_control()
        })
    {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &trimmed[..=end + 1];
        let after = &rest[end + 1..];
        if after.is_empty() {
            return Some(host);
        }
        let port = after.strip_prefix(':')?;
        if !port.is_empty()
            && port.chars().all(|c| c.is_ascii_digit())
            && port.parse::<u16>().is_ok()
        {
            return Some(host);
        }
        return None;
    }
    if let Some((host, port)) = trimmed.split_once(':') {
        if host.is_empty()
            || port.is_empty()
            || port.contains(':')
            || !port.chars().all(|c| c.is_ascii_digit())
            || port.parse::<u16>().is_err()
        {
            return None;
        }
        return Some(host);
    }
    Some(trimmed)
}

fn is_loopback_host(host: &str) -> bool {
    parse_host_authority(host)
        .map(|h| {
            matches!(
                h.to_ascii_lowercase().as_str(),
                "127.0.0.1" | "localhost" | "[::1]"
            )
        })
        .unwrap_or(false)
}

pub fn is_allowed_host(host: &str, extra_host: Option<&str>) -> bool {
    let Some(bare) = parse_host_authority(host) else {
        return false;
    };
    let lower = bare.to_ascii_lowercase();
    if matches!(lower.as_str(), "127.0.0.1" | "localhost" | "[::1]") {
        return true;
    }
    if let Some(extra) = extra_host {
        if let Some(extra_bare) = parse_host_authority(extra) {
            if !extra_bare.is_empty() && lower == extra_bare.to_ascii_lowercase() {
                return true;
            }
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

fn apply_security_headers(resp: &mut Response, path: &str, emit_hsts: bool) {
    let headers = resp.headers_mut();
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
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    if emit_hsts {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }
    if path.starts_with("/api/") {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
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

    // 1. DNS rebinding protection: require exactly one valid UTF-8 Host matching allowlist
    let host_values: Vec<_> = req.headers().get_all(header::HOST).iter().collect();
    let host_ok = if host_values.len() == 1 {
        host_values[0].to_str().ok()
    } else {
        None
    };
    let Some(host_str) = host_ok.filter(|h| is_allowed_host(h, extra)) else {
        let mut resp = (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "Forbidden Host header." })),
        )
            .into_response();
        apply_security_headers(&mut resp, &path, false);
        return resp;
    };
    let emit_hsts = state.allowed_host.is_some() && is_https && !is_loopback_host(host_str);

    // 2. CSRF protection on state-changing requests (POST)
    if req.method() == Method::POST {
        for origin_val in req.headers().get_all(header::ORIGIN) {
            let allowed = origin_val
                .to_str()
                .ok()
                .is_some_and(|o| is_allowed_origin(o, extra));
            if !allowed {
                let mut resp = (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "error": "Cross-origin POST rejected." })),
                )
                    .into_response();
                apply_security_headers(&mut resp, &path, emit_hsts);
                return resp;
            }
        }
        for sfs_val in req.headers().get_all("sec-fetch-site") {
            let allowed = sfs_val
                .to_str()
                .ok()
                .is_some_and(|sfs| matches!(sfs, "same-origin" | "none"));
            if !allowed {
                let mut resp = (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "error": "Cross-site request rejected." })),
                )
                    .into_response();
                apply_security_headers(&mut resp, &path, emit_hsts);
                return resp;
            }
        }
    }

    let mut resp = next.run(req).await;
    apply_security_headers(&mut resp, &path, emit_hsts);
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
    let trimmed = cleaned.trim_matches(|c| c == '.' || c == ' ');
    if trimmed.is_empty() {
        return "caller_audio.wav".into();
    }
    let (stem, ext) = match trimmed.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() && e.len() <= 16 => (s, Some(e)),
        _ => (trimmed, None),
    };
    let stem_clean = stem.trim_end_matches(['.', ' ']);
    let stem_capped: String = stem_clean.chars().take(100).collect();
    let stem_raw = if stem_capped.is_empty() {
        "caller_audio"
    } else {
        stem_capped.as_str()
    };
    let stem_upper = stem_raw.to_ascii_uppercase();
    let is_windows_reserved = matches!(
        stem_upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    let stem_final = if is_windows_reserved {
        format!("file_{stem_raw}")
    } else {
        stem_raw.to_string()
    };
    match ext {
        Some(e) => format!("{stem_final}.{e}"),
        None => stem_final,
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

async fn favicon_handler() -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn stage_handler(
    State(state): State<Arc<AppState>>,
    Query(query): Query<StageQuery>,
) -> impl IntoResponse {
    let stage = state.stages.read().ok().and_then(|g| {
        if let Some(id) = query
            .job_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            g.get(id).cloned()
        } else {
            g.values().next().cloned()
        }
    });
    Json(stage)
}

async fn cancel_handler(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    if body.len() > MAX_CANCEL_BODY_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({ "error": "Cancel payload too large." })),
        )
            .into_response();
    }
    let req = if body.iter().all(|b| b.is_ascii_whitespace()) {
        CancelRequest::default()
    } else {
        match serde_json::from_slice::<CancelRequest>(&body) {
            Ok(parsed) => parsed,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": format!("Invalid cancel JSON: {e}") })),
                )
                    .into_response();
            }
        }
    };
    let cancelled = cancel_job(&state, req.job_id.as_deref());
    (
        StatusCode::OK,
        Json(serde_json::json!({ "cancelled": cancelled })),
    )
        .into_response()
}

async fn presets_handler() -> impl IntoResponse {
    Json(all_presets())
}

async fn health_handler() -> impl IntoResponse {
    // Web mode never accepts arbitrary binary paths over HTTP; always uses system PATH.
    let mut h = tokio::task::spawn_blocking(move || check_ffmpeg_health(None, None))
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
    // Never leak server filesystem binary paths over HTTP.
    h.ffmpeg_path = None;
    h.ffprobe_path = None;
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

async fn read_with_upload_timeout<F, T>(
    fut: F,
    timeout: Duration,
) -> std::result::Result<T, (StatusCode, String)>
where
    F: std::future::Future<Output = T>,
{
    tokio::time::timeout(timeout, fut).await.map_err(|_| {
        (
            StatusCode::REQUEST_TIMEOUT,
            "Upload timed out waiting for data.".to_string(),
        )
    })
}

async fn read_field_text_bounded(
    field: &mut axum::extract::multipart::Field<'_>,
    max_bytes: usize,
    chunk_timeout: Duration,
) -> std::result::Result<String, (StatusCode, String)> {
    let mut buf = Vec::new();
    loop {
        let next = read_with_upload_timeout(field.chunk(), chunk_timeout).await?;
        let Some(chunk) =
            next.map_err(|e| (StatusCode::BAD_REQUEST, format!("Upload error: {e}")))?
        else {
            break;
        };
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                "Multipart text field exceeds maximum allowed size.".to_string(),
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "Multipart text field is not valid UTF-8.".to_string(),
        )
    })
}

async fn stream_field_to_file_with_timeout(
    field: &mut axum::extract::multipart::Field<'_>,
    dest: &Path,
    max_bytes: usize,
    chunk_timeout: Duration,
) -> Result<usize, (StatusCode, String)> {
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut written: usize = 0;
    loop {
        let next = read_with_upload_timeout(field.chunk(), chunk_timeout).await?;
        let Some(chunk) =
            next.map_err(|e| (StatusCode::BAD_REQUEST, format!("Upload error: {e}")))?
        else {
            break;
        };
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

async fn stream_field_to_file(
    field: &mut axum::extract::multipart::Field<'_>,
    dest: &Path,
    max_bytes: usize,
) -> Result<usize, (StatusCode, String)> {
    stream_field_to_file_with_timeout(
        field,
        dest,
        max_bytes,
        Duration::from_secs(UPLOAD_CHUNK_TIMEOUT_SECS),
    )
    .await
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

    let chunk_timeout = Duration::from_secs(UPLOAD_CHUNK_TIMEOUT_SECS);
    let mut field_count: usize = 0;
    loop {
        let next_res = match tokio::time::timeout(chunk_timeout, multipart.next_field()).await {
            Ok(r) => r,
            Err(_) => {
                let _ = std::fs::remove_dir_all(&job_dir);
                return (
                    StatusCode::REQUEST_TIMEOUT,
                    Json(serde_json::json!({ "error": "Upload timed out waiting for data." })),
                )
                    .into_response();
            }
        };
        let next = match next_res {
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
        field_count += 1;
        if field_count > MAX_MULTIPART_FIELDS {
            let _ = std::fs::remove_dir_all(&job_dir);
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Too many multipart fields." })),
            )
                .into_response();
        }
        let mut field = next;
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            let fname = field
                .file_name()
                .map(sanitize_filename)
                .unwrap_or_else(|| "caller_audio.wav".to_string());
            let in_dir = job_dir.join("in");
            if let Err(e) = std::fs::create_dir_all(&in_dir) {
                let _ = std::fs::remove_dir_all(&job_dir);
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response();
            }
            let dest = in_dir.join(&fname);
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
            match read_field_text_bounded(&mut field, MAX_CLIENT_JOB_ID_BYTES, chunk_timeout).await
            {
                Ok(text) => {
                    cancel_key = sanitize_client_job_id(&text);
                }
                Err((code, msg)) => {
                    let _ = std::fs::remove_dir_all(&job_dir);
                    return (code, Json(serde_json::json!({ "error": msg }))).into_response();
                }
            }
        } else if name == "options" {
            let text =
                match read_field_text_bounded(&mut field, MAX_OPTIONS_BYTES, chunk_timeout).await {
                    Ok(t) => t,
                    Err((code, msg)) => {
                        let _ = std::fs::remove_dir_all(&job_dir);
                        return (code, Json(serde_json::json!({ "error": msg }))).into_response();
                    }
                };
            match serde_json::from_str::<DestroyOptions>(&text) {
                Ok(parsed) => options = parsed,
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&job_dir);
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "error": format!("Invalid options JSON: {e}") })),
                    )
                        .into_response();
                }
            }
        } else {
            let _ = std::fs::remove_dir_all(&job_dir);
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Unexpected multipart field." })),
            )
                .into_response();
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
        options.loop_seconds = Some(options.loop_seconds.unwrap_or(5.0).clamp(2.0, 5.0));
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
    let cancel_arc = Arc::new(AtomicBool::new(false));
    let cancel_id = {
        let mut guard = match state.active_cancels.write() {
            Ok(g) => g,
            Err(_) => {
                let _ = std::fs::remove_dir_all(&job_dir);
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": "Server state lock poisoned." })),
                )
                    .into_response();
            }
        };
        let chosen = match cancel_key {
            Some(ref k) if !guard.contains_key(k) => k.clone(),
            _ => job_id.clone(),
        };
        guard.insert(chosen.clone(), Arc::clone(&cancel_arc));
        chosen
    };

    let cancel_for_task = Arc::clone(&cancel_arc);
    let stage_key = cancel_id.clone();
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
                if let Ok(mut g) = state_for_progress.stages.write() {
                    g.insert(stage_key.clone(), progress);
                }
            },
        );
        if let Ok(mut g) = state_for_progress.stages.write() {
            g.remove(&stage_key);
        }
        let mut result = result?;
        // Never leak server temp directory paths in HTTP responses.
        result.input_path = Path::new(&result.input_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("input")
            .to_string();
        result.output_path = download_name.clone();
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

fn parse_byte_range(range_hdr: &str, total: usize) -> Option<(usize, usize)> {
    let spec = range_hdr.strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (start_raw, end_raw) = first.split_once('-')?;
    let start_str = start_raw.trim();
    let end_str = end_raw.trim();
    if total == 0 {
        return None;
    }
    let (start, end) = if start_str.is_empty() {
        let suffix = end_str.parse::<usize>().ok().filter(|&n| n > 0)?;
        (total.saturating_sub(suffix), total - 1)
    } else {
        let s = start_str.parse::<usize>().ok()?;
        let e = if end_str.is_empty() {
            total - 1
        } else {
            end_str.parse::<usize>().ok()?.min(total - 1)
        };
        (s, e)
    };
    if start <= end && start < total {
        Some((start, end))
    } else {
        None
    }
}

fn range_not_satisfiable(total: usize) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(cr) = HeaderValue::from_str(&format!("bytes */{total}")) {
        headers.insert(header::CONTENT_RANGE, cr);
    }
    (StatusCode::RANGE_NOT_SATISFIABLE, headers).into_response()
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

    let mut file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let meta = match file.metadata().await {
        Ok(m) => m,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let total = meta.len() as usize;
    let mime = guess_mime(&path);

    if let Some(range_hdr) = req_headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if range_hdr.starts_with("bytes=") {
            let Some((start, end)) = parse_byte_range(range_hdr, total) else {
                return range_not_satisfiable(total);
            };
            let len = end - start + 1;
            if file
                .seek(std::io::SeekFrom::Start(start as u64))
                .await
                .is_err()
            {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            let mut slice = Vec::with_capacity(len);
            if file.take(len as u64).read_to_end(&mut slice).await.is_err() {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            if let Ok(cr) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")) {
                headers.insert(header::CONTENT_RANGE, cr);
            }
            if let Ok(cl) = HeaderValue::from_str(&slice.len().to_string()) {
                headers.insert(header::CONTENT_LENGTH, cl);
            }
            return (StatusCode::PARTIAL_CONTENT, headers, slice).into_response();
        }
    }

    let mut bytes = Vec::with_capacity(total);
    if file.read_to_end(&mut bytes).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(cl) = HeaderValue::from_str(&total.to_string()) {
        headers.insert(header::CONTENT_LENGTH, cl);
    }
    (StatusCode::OK, headers, bytes).into_response()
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
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(guess_mime(&path)),
            );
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
        stages: RwLock::new(HashMap::new()),
        active_cancels: RwLock::new(HashMap::new()),
        allowed_host,
    });

    Ok(Router::new()
        .route("/", get(index_handler))
        .route("/style.css", get(css_handler))
        .route("/app.js", get(js_handler))
        .route("/favicon.ico", get(favicon_handler))
        .route("/api/presets", get(presets_handler))
        .route("/api/health", get(health_handler))
        .route("/api/stage", get(stage_handler))
        .route(
            "/api/cancel",
            post(cancel_handler).layer(DefaultBodyLimit::max(MAX_CANCEL_BODY_BYTES)),
        )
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
        assert!(!is_allowed_host("[::1]evil.com", None));
        assert!(!is_allowed_host("[::1]:abc", None));
        assert!(!is_allowed_host("localhost:abc", None));
        assert!(!is_allowed_host("127.0.0.1:4747:80", None));
        assert!(!is_allowed_host("", None));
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
            stages: RwLock::new(HashMap::new()),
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

        assert!(!cancel_job(&state, Some("")));
        assert!(!flag_a.load(Ordering::Relaxed));
        assert!(!flag_b.load(Ordering::Relaxed));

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

    fn assert_owasp_headers(resp: &str) {
        let lower = resp.to_ascii_lowercase();
        for hdr in [
            "content-security-policy:",
            "x-content-type-options: nosniff",
            "x-frame-options: deny",
            "referrer-policy: no-referrer",
            "cross-origin-resource-policy: same-origin",
            "cross-origin-opener-policy: same-origin",
            "permissions-policy:",
        ] {
            assert!(lower.contains(hdr), "missing header '{hdr}' in:\n{resp}");
        }
    }

    #[tokio::test]
    async fn test_router_security_headers_and_strict_host_checks() {
        let app = build_router(Some("pbx.example.com".into())).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // Missing Host -> 403 + OWASP headers
        let resp = send_raw_request(
            addr,
            "GET /api/presets HTTP/1.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "resp={resp}");
        assert_owasp_headers(&resp);

        // Duplicate Host -> 403 + OWASP headers
        let resp = send_raw_request(
            addr,
            "GET /api/presets HTTP/1.1\r\nHost: 127.0.0.1\r\nHost: evil.example.com\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "resp={resp}");
        assert_owasp_headers(&resp);

        // Disallowed Host -> 403 + OWASP headers
        let resp = send_raw_request(
            addr,
            "GET / HTTP/1.1\r\nHost: [::1]evil.com\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "resp={resp}");
        assert_owasp_headers(&resp);

        // X-Forwarded-Proto: https on non-loopback host -> emits HSTS
        let resp = send_raw_request(
            addr,
            "GET /api/presets HTTP/1.1\r\nHost: pbx.example.com\r\nX-Forwarded-Proto: https\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "resp={resp}");
        assert_owasp_headers(&resp);
        assert!(
            resp.to_ascii_lowercase()
                .contains("strict-transport-security: max-age=31536000; includesubdomains"),
            "missing HSTS in:\n{resp}"
        );

        // X-Forwarded-Proto: https on loopback host -> MUST NOT emit HSTS
        let resp = send_raw_request(
            addr,
            "GET /api/presets HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Forwarded-Proto: https\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "resp={resp}");
        assert!(
            !resp
                .to_ascii_lowercase()
                .contains("strict-transport-security:"),
            "unexpected HSTS on loopback in:\n{resp}"
        );

        // Favicon returns 204 No Content
        let resp = send_raw_request(
            addr,
            "GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 204 No Content"), "resp={resp}");

        // Malformed /api/cancel JSON -> 400
        let resp = send_raw_request(
            addr,
            "POST /api/cancel HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 9\r\nConnection: close\r\n\r\n{bad json",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 400 Bad Request"), "resp={resp}");

        // Unknown field on /api/cancel -> 400 (deny_unknown_fields)
        let unknown_body = r#"{"job_id":"a","extra":1}"#;
        let resp = send_raw_request(
            addr,
            &format!(
                "POST /api/cancel HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{unknown_body}",
                unknown_body.len()
            ),
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 400 Bad Request"), "resp={resp}");

        // Oversized /api/cancel body -> 413 Payload Too Large
        let big_body = format!(
            "{{\"job_id\":\"{}\"}}",
            "a".repeat(MAX_CANCEL_BODY_BYTES + 64)
        );
        let resp = send_raw_request(
            addr,
            &format!(
                "POST /api/cancel HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{big_body}",
                big_body.len()
            ),
        )
        .await;
        assert!(
            resp.starts_with("HTTP/1.1 413 Payload Too Large"),
            "resp={resp}"
        );

        // Empty job_id -> 200 {"cancelled": false}
        let resp = send_raw_request(
            addr,
            "POST /api/cancel HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 13\r\nConnection: close\r\n\r\n{\"job_id\":\"\"}",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "resp={resp}");
        assert!(resp.contains("\"cancelled\":false"), "resp={resp}");

        // /api/health omits ffmpeg_path and ffprobe_path
        let resp = send_raw_request(
            addr,
            "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "resp={resp}");
        let body = resp.split("\r\n\r\n").nth(1).unwrap_or("");
        let health: serde_json::Value = serde_json::from_str(body).unwrap();
        assert!(health.get("ffmpeg_path").unwrap().is_null());
        assert!(health.get("ffprobe_path").unwrap().is_null());

        server.abort();
    }

    async fn send_raw_bytes(addr: SocketAddr, req: &[u8]) -> (String, Vec<u8>) {
        use tokio::io::AsyncReadExt;
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(req).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
            let body = buf[pos + 4..].to_vec();
            (head, body)
        } else {
            (String::from_utf8_lossy(&buf).into_owned(), Vec::new())
        }
    }

    #[tokio::test]
    async fn test_end_to_end_preview_download_range_and_no_path_leak() {
        let sample = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../samples/vivaldi_four_seasons_office_pbx_24kbps.mp3");
        if !sample.is_file()
            || find_binary("ffmpeg", None).is_err()
            || find_binary("ffprobe", None).is_err()
        {
            return;
        }
        let sample_bytes = std::fs::read(&sample).unwrap();

        let app = build_router(None).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let boundary = "----HoldLineBoundary99";
        let mut body = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"options\"\r\n\r\n{{\"preset\":\"dvla-dwp\",\"loop_seconds\":30}}\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"vivaldi.mp3\"\r\nContent-Type: audio/mpeg\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(&sample_bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let mut req = format!(
            "POST /api/preview HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        req.extend_from_slice(&body);

        let (head, resp_body) = send_raw_bytes(addr, &req).await;
        assert!(head.starts_with("HTTP/1.1 200 OK"), "head={head}");
        let parsed: serde_json::Value = serde_json::from_slice(&resp_body).unwrap();
        let job_id = parsed["job_id"].as_str().unwrap();
        let out_path = parsed["result"]["output_path"].as_str().unwrap();
        let in_path = parsed["result"]["input_path"].as_str().unwrap();
        let dur = parsed["result"]["out_stats"]["duration_sec"]
            .as_f64()
            .unwrap();
        assert!(dur <= 5.5, "preview duration should be <= 5.5s, got {dur}");
        assert!(
            !out_path.contains('/') && !out_path.contains('\\'),
            "leaked path: {out_path}"
        );
        assert!(
            !in_path.contains('/') && !in_path.contains('\\'),
            "leaked path: {in_path}"
        );
        assert!(
            !out_path.starts_with("input_"),
            "unexpected input_ prefix: {out_path}"
        );

        // Download header has clean filename without input_ prefix
        let (dl_head, _) = send_raw_bytes(
            addr,
            format!("GET /api/download/{job_id} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await;
        assert!(dl_head.starts_with("HTTP/1.1 200 OK"), "dl_head={dl_head}");
        assert!(
            dl_head.contains("filename=\"vivaldi_dvla-dwp_8kbps.mp3\""),
            "dl_head={dl_head}"
        );

        // Valid Range request -> 206 Partial Content
        let (r206_head, r206_body) = send_raw_bytes(
            addr,
            format!("GET /api/audio/{job_id}/destroyed HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=0-99\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await;
        assert!(
            r206_head.starts_with("HTTP/1.1 206 Partial Content"),
            "r206_head={r206_head}"
        );
        assert_eq!(r206_body.len(), 100);

        // Unsatisfiable Range request -> 416 Range Not Satisfiable
        let (r416_head, _) = send_raw_bytes(
            addr,
            format!("GET /api/audio/{job_id}/destroyed HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=99999999-999999999\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await;
        assert!(
            r416_head.starts_with("HTTP/1.1 416 Range Not Satisfiable"),
            "r416_head={r416_head}"
        );

        // Unknown multipart field -> 400 Bad Request
        let bad_mp = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"bogus\"\r\n\r\nhello\r\n--{boundary}--\r\n"
        );
        let bad_mp_req = format!(
            "POST /api/preview HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{bad_mp}",
            bad_mp.len()
        );
        let (bad_mp_head, _) = send_raw_bytes(addr, bad_mp_req.as_bytes()).await;
        assert!(
            bad_mp_head.starts_with("HTTP/1.1 400 Bad Request"),
            "bad_mp_head={bad_mp_head}"
        );

        // Unknown JSON field in options -> 400 Bad Request (deny_unknown_fields)
        let bad_opt = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"options\"\r\n\r\n{{\"preset\":\"dvla-dwp\",\"unknown_key\":true}}\r\n--{boundary}--\r\n"
        );
        let bad_opt_req = format!(
            "POST /api/preview HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{bad_opt}",
            bad_opt.len()
        );
        let (bad_opt_head, _) = send_raw_bytes(addr, bad_opt_req.as_bytes()).await;
        assert!(
            bad_opt_head.starts_with("HTTP/1.1 400 Bad Request"),
            "bad_opt_head={bad_opt_head}"
        );

        server.abort();
    }

    #[tokio::test]
    async fn test_stalled_upload_timeout_returns_408() {
        let err = read_with_upload_timeout(std::future::pending::<()>(), Duration::from_millis(30))
            .await
            .unwrap_err();
        assert_eq!(err.0, StatusCode::REQUEST_TIMEOUT);

        let ok = read_with_upload_timeout(async { 42u32 }, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(ok, 42);
    }

    #[test]
    fn test_fuzz_parsers_and_sanitizer_invariants() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next_u64 = || {
            let mut x = seed;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            seed = x;
            x
        };

        let host_alphabet: &[char] = &[
            '1', '2', '7', '0', 'a', 'z', '.', ':', '[', ']', '/', '@', '\\', '?', '#', ' ', '\r',
            '\n', '\0', '9', '-', '_', '%',
        ];
        let mut host_cases: Vec<String> = vec![
            "".into(),
            " ".into(),
            "127.0.0.1".into(),
            "127.0.0.1:4747".into(),
            "127.0.0.1:0".into(),
            "127.0.0.1:65535".into(),
            "127.0.0.1:65536".into(),
            "127.0.0.1:".into(),
            "127.0.0.1:4747:80".into(),
            "localhost".into(),
            "LOCALHOST:4747".into(),
            "[::1]".into(),
            "[::1]:4747".into(),
            "[::1]evil.com".into(),
            "[::1]:abc".into(),
            "[::1".into(),
            "127.0.0.1@evil.com".into(),
            "127.0.0.1/path".into(),
            "127.0.0.1?q=1".into(),
            "127.0.0.1#frag".into(),
            "127.0.0.1\r\nX-Injected: 1".into(),
            "127.0.0.1\0.evil.com".into(),
        ];
        for _ in 0..2000 {
            let len = (next_u64() % 32) as usize;
            let s: String = (0..len)
                .map(|_| host_alphabet[(next_u64() as usize) % host_alphabet.len()])
                .collect();
            host_cases.push(s);
        }
        for case in &host_cases {
            if let Some(parsed) = parse_host_authority(case) {
                assert!(!parsed.is_empty(), "empty host accepted for {case:?}");
                assert!(
                    !parsed.chars().any(|c| {
                        matches!(c, '/' | '@' | '\\' | '?' | '#')
                            || c.is_whitespace()
                            || c.is_control()
                    }),
                    "unsafe char in parsed host {parsed:?} from {case:?}"
                );
            }
            if is_allowed_host(case, None) {
                let parsed = parse_host_authority(case).expect("allowed host must parse");
                assert!(
                    matches!(
                        parsed.to_ascii_lowercase().as_str(),
                        "127.0.0.1" | "localhost" | "[::1]"
                    ),
                    "non-loopback host allowed: {case:?} -> {parsed:?}"
                );
            }
        }

        let range_alphabet: &[char] = &[
            'b', 'y', 't', 'e', 's', '=', '0', '1', '9', '-', ',', ' ', '/', 'a', '\0',
        ];
        let mut range_cases: Vec<String> = vec![
            "".into(),
            "bytes=".into(),
            "bytes=-".into(),
            "bytes=-0".into(),
            "bytes=-1".into(),
            "bytes=0-".into(),
            "bytes=0-0".into(),
            "bytes=10-5".into(),
            "bytes=99999999999999999999999999-".into(),
            "bytes=-99999999999999999999999999".into(),
            "bytes=0-1, 2-3".into(),
            "items=0-10".into(),
            "bytes=abc-def".into(),
        ];
        for _ in 0..400 {
            let len = (next_u64() % 28) as usize;
            let body: String = (0..len)
                .map(|_| range_alphabet[(next_u64() as usize) % range_alphabet.len()])
                .collect();
            range_cases.push(format!("bytes={body}"));
        }
        for total in [0usize, 1, 2, 100, usize::MAX / 2] {
            for case in &range_cases {
                let parsed = parse_byte_range(case, total);
                if total == 0 {
                    assert!(parsed.is_none(), "range accepted for empty file: {case:?}");
                } else if let Some((start, end)) = parsed {
                    assert!(
                        start <= end && end < total,
                        "invalid range ({start}, {end}) for total={total} from {case:?}"
                    );
                }
            }
        }

        let mut name_cases: Vec<String> = vec![
            "".into(),
            ".".into(),
            "...".into(),
            "   ".into(),
            "../../etc/passwd".into(),
            "..\\..\\windows\\system32\\cmd.exe".into(),
            "C:\\Users\\test\\song.mp3".into(),
            "CON".into(),
            "NUL.wav".into(),
            "com1.mp3".into(),
            "LPT9".into(),
            "file\0name.wav".into(),
            "weird<>:\"/\\|?*.mp3".into(),
            "héllo_🎵_world.flac".into(),
            format!("{}.mp3", "a".repeat(500)),
            format!(".{}.", ".".repeat(20)),
            format!("{}.{}", "b".repeat(200), "x".repeat(40)),
        ];
        let name_alphabet: &[char] = &[
            'a', 'Z', '0', '.', '-', '_', ' ', '/', '\\', ':', '\0', '\n', '<', '>', '*', '"', 'é',
        ];
        for _ in 0..1000 {
            let len = (next_u64() % 140) as usize;
            let s: String = (0..len)
                .map(|_| name_alphabet[(next_u64() as usize) % name_alphabet.len()])
                .collect();
            name_cases.push(s);
        }
        for case in &name_cases {
            let out = sanitize_filename(case);
            assert!(!out.is_empty(), "empty sanitized filename for {case:?}");
            assert!(
                !out.contains('/') && !out.contains('\\'),
                "separator leaked in {out:?} from {case:?}"
            );
            assert!(
                !out.starts_with('.')
                    && !out.starts_with(' ')
                    && !out.ends_with('.')
                    && !out.ends_with(' '),
                "leading/trailing dot or space in {out:?} from {case:?}"
            );
            assert!(
                out.len() <= 120,
                "sanitized filename too long ({}): {out:?}",
                out.len()
            );
            assert!(
                out.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ')),
                "disallowed char in {out:?} from {case:?}"
            );
            let out_stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
            assert!(
                !matches!(
                    out_stem.as_str(),
                    "CON"
                        | "PRN"
                        | "AUX"
                        | "NUL"
                        | "COM1"
                        | "COM2"
                        | "COM3"
                        | "COM4"
                        | "COM5"
                        | "COM6"
                        | "COM7"
                        | "COM8"
                        | "COM9"
                        | "LPT1"
                        | "LPT2"
                        | "LPT3"
                        | "LPT4"
                        | "LPT5"
                        | "LPT6"
                        | "LPT7"
                        | "LPT8"
                        | "LPT9"
                ),
                "Windows reserved device stem leaked: {out:?} from {case:?}"
            );
        }
    }
}
