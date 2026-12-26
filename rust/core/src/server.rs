//! Tarayıcı eklentisinin konuştuğu yerel HTTP sunucusu.
//!
//! Uygulamanın kendi arayüzü sunucuyu kullanmaz; dışarıya yalnız eklentinin gerektirdiği uçlar
//! açıktır. `full` yalnız otomatik testler içindir.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::capture::Prompt;
use crate::item::{lenient, Headers, Item, Status};
use crate::queue::{AddRequest, AppEvent, Core};
use crate::security::{is_extension, is_local_host, is_local_origin, settings_for_extension};
use crate::video;

const PORTS_TRIED: u16 = 11;

#[derive(Default)]
pub struct ServerState {
    /// Eklentinin bildirdiği sürüm ve son görülme zamanı
    extension: Mutex<(String, i64)>,
    /// Uygulamayla gelen eklentinin sürümü
    bundled: Mutex<String>,
}

#[derive(Clone)]
struct Ctx {
    core: Arc<Core>,
    port: u16,
    full: bool,
}

type Reply = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn refuse(code: StatusCode, text: &str) -> (StatusCode, Json<Value>) {
    (code, Json(json!({ "error": text })))
}

fn bad(text: impl AsRef<str>) -> (StatusCode, Json<Value>) {
    refuse(StatusCode::BAD_REQUEST, text.as_ref())
}

fn failed(text: String) -> (StatusCode, Json<Value>) {
    refuse(StatusCode::INTERNAL_SERVER_ERROR, &text)
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Body {
    #[serde(deserialize_with = "lenient")]
    url: String,
    #[serde(deserialize_with = "lenient")]
    urls: Vec<String>,
    #[serde(deserialize_with = "lenient")]
    filename: Option<String>,
    #[serde(deserialize_with = "lenient")]
    category: Option<String>,
    #[serde(deserialize_with = "lenient")]
    save_dir: Option<String>,
    #[serde(deserialize_with = "lenient")]
    segments_count: Option<usize>,
    #[serde(deserialize_with = "lenient")]
    force_video: bool,
    #[serde(deserialize_with = "lenient")]
    quality: Option<String>,
    #[serde(deserialize_with = "lenient")]
    qualities: Vec<Value>,
    #[serde(deserialize_with = "lenient")]
    auto_start: Option<bool>,
    #[serde(deserialize_with = "lenient")]
    confirmed_by_user: bool,
    #[serde(deserialize_with = "lenient")]
    headers: Headers,
    #[serde(deserialize_with = "lenient")]
    explicit: bool,
    #[serde(deserialize_with = "lenient")]
    queue_id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    returnable: bool,
    #[serde(deserialize_with = "lenient")]
    referer: Option<String>,
    #[serde(deserialize_with = "lenient")]
    wait: u64,
    #[serde(deserialize_with = "lenient")]
    speed_limit_kbps: i64,
}

impl Body {
    fn request(self, video: bool) -> AddRequest {
        AddRequest {
            url: self.url,
            filename: self.filename,
            category: self.category,
            segments: self.segments_count,
            video: video || self.force_video,
            quality: self.quality,
            save_dir: self.save_dir,
            headers: self.headers,
            referer: self.referer,
            queue_id: self.queue_id,
            paused: self.auto_start == Some(false),
            ..AddRequest::default()
        }
    }
}

fn is_web(url: &str) -> bool {
    let url = url.trim().to_lowercase();
    url.starts_with("http://") || url.starts_with("https://")
}

/// Host ve Origin denetimi + eklenti için CORS.
async fn guard(State(ctx): State<Ctx>, request: Request, next: Next) -> Response {
    let sent = request.headers().clone();
    let text = |name: header::HeaderName| sent.get(name).and_then(|v| v.to_str().ok()).map(String::from);
    if text(header::HOST).is_some_and(|h| !is_local_host(&h, ctx.port)) {
        return refuse(StatusCode::FORBIDDEN, "Forbidden host").into_response();
    }
    let origin = text(header::ORIGIN);
    let allowed = origin.as_deref().is_none_or(|o| is_extension(o) || (ctx.full && is_local_origin(o, ctx.port)));
    if !allowed {
        return refuse(StatusCode::FORBIDDEN, "Forbidden origin").into_response();
    }
    let asked = sent.get(header::ACCESS_CONTROL_REQUEST_HEADERS).cloned();
    let mut response = if request.method() == Method::OPTIONS { StatusCode::NO_CONTENT.into_response() } else { next.run(request).await };
    if let Some(origin) = origin.and_then(|o| HeaderValue::try_from(o).ok()) {
        let headers = response.headers_mut();
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
        headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST, DELETE"));
        if let Some(asked) = asked {
            headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, asked);
        }
    }
    response
}

/// Yalnız testlerde açık uçlar eklentiye kapalıdır.
async fn not_for_extension(request: Request, next: Next) -> Response {
    let origin = request.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok()).unwrap_or("");
    if is_extension(origin) {
        return refuse(StatusCode::FORBIDDEN, "Forbidden").into_response();
    }
    next.run(request).await
}

fn router(ctx: Ctx) -> Router {
    let mut router = Router::new()
        .route("/api/handshake", get(handshake))
        .route("/api/settings", get(settings))
        .route("/api/extension/status", get(extension_status))
        .route("/api/extension/downloads", get(extension_downloads))
        .route("/api/extension/downloads/{id}/{action}", post(extension_act))
        .route("/api/extension/open", post(extension_open))
        .route("/api/video/formats", post(formats))
        .route("/api/download/add", post(add))
        .route("/api/download/video", post(add_video))
        .route("/api/download/video-batch", post(video_batch))
        .route("/api/download/prompt-batch", post(prompt_batch))
        .route("/api/capture/decisions", post(decisions))
        .route("/api/capture/decision", get(decision));
    if ctx.full {
        let tests = Router::new()
            .route("/api/downloads", get(downloads))
            .route("/api/settings", post(save_settings))
            .route("/api/download/inspect", post(inspect))
            .route("/api/download/confirm-preflight", post(confirm))
            .route("/api/download/cancel-preflight", post(cancel_prompt))
            .route("/api/download/start-all", post(start_all))
            .route("/api/download/pause-all", post(pause_all))
            .route("/api/download/{id}", delete(remove))
            .route("/api/download/{id}/{action}", post(act))
            .route("/api/update/download", post(update_download))
            .layer(middleware::from_fn(not_for_extension));
        router = router.merge(tests);
    }
    router
        .fallback(|| async { refuse(StatusCode::NOT_FOUND, "Endpoint not found") })
        .layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(ctx.clone(), guard))
        .with_state(ctx)
}

async fn handshake() -> Json<Value> {
    // Eklenti, çerez göndermeden önce karşısındakinin DDM olduğunu buradan doğrular
    Json(json!({ "app": "deepnode", "apiVersion": 1, "version": crate::VERSION }))
}

fn from_extension(headers: &HeaderMap) -> bool {
    match headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        Some(origin) => is_extension(origin),
        None => headers.get("x-ddm-ext").is_some_and(|v| v == "1"),
    }
}

#[derive(Deserialize)]
struct SettingsQuery {
    #[serde(rename = "extVersion")]
    ext_version: Option<String>,
}

async fn settings(State(ctx): State<Ctx>, headers: HeaderMap, Query(query): Query<SettingsQuery>) -> Json<Value> {
    let core = &ctx.core;
    if ctx.full && !from_extension(&headers) {
        let mut all = serde_json::to_value(core.store.settings()).unwrap_or_default();
        all["proxyPass"] = json!("");
        all["siteLogins"] = json!([]);
        return Json(all);
    }
    if let Some(version) = query.ext_version {
        *core.server.extension.lock() = (version.chars().take(20).collect(), crate::now_ms());
    }
    Json(core.store.with_settings(settings_for_extension))
}

async fn extension_status(State(ctx): State<Ctx>) -> Json<Value> {
    let status = ctx.core.extension_status();
    Json(json!({
        "expected": status.expected, "reported": status.reported, "lastSeenAt": status.last_seen_at,
        "seen": status.last_seen_at > 0, "stale": status.stale(),
    }))
}

/// Eklentinin penceresinde gösterilen en çok indirme
const SHOWN: usize = 3;

fn only_extension(headers: &HeaderMap) -> Result<(), (StatusCode, Json<Value>)> {
    if from_extension(headers) { Ok(()) } else { Err(refuse(StatusCode::FORBIDDEN, "Forbidden")) }
}

/// Bitmemiş indirmeler: sürenler önce. Adres ve klasör verilmez, yalnız pencerede görünenler.
async fn extension_downloads(State(ctx): State<Ctx>, headers: HeaderMap) -> Reply {
    only_extension(&headers)?;
    let order = |i: &Item| match i.status {
        Status::Downloading | Status::Merging => Some(0),
        Status::Queued => Some(1),
        Status::Paused => Some(2),
        Status::Error => Some(3),
        Status::Completed | Status::Canceled => None,
    };
    let mut items: Vec<_> = ctx.core.downloads().into_iter().filter(|i| !i.preflight).filter_map(|i| Some((order(&i)?, i))).collect();
    items.sort_by_key(|(order, _)| *order);
    let shown = items.iter().take(SHOWN).map(|(_, i)| {
        json!({
            "id": i.id, "name": i.filename, "status": i.status.name(), "percent": i.percent,
            "received": i.downloaded_bytes, "size": i.total_size, "speed": i.speed, "eta": i.eta,
        })
    });
    Ok(Json(json!({ "items": shown.collect::<Vec<_>>(), "count": items.len() })))
}

async fn extension_act(State(ctx): State<Ctx>, headers: HeaderMap, Path((id, action)): Path<(String, String)>) -> Reply {
    only_extension(&headers)?;
    match action.as_str() {
        "resume" => ctx.core.start(&id, true),
        "pause" => ctx.core.pause(&id),
        _ => return Err(refuse(StatusCode::NOT_FOUND, "Unknown action")),
    }
    Ok(Json(json!({ "success": true })))
}

async fn extension_open(State(ctx): State<Ctx>, headers: HeaderMap) -> Reply {
    only_extension(&headers)?;
    ctx.core.emit(crate::AppEvent::ShowWindow);
    Ok(Json(json!({ "success": true })))
}

async fn formats(State(ctx): State<Ctx>, Json(body): Json<Body>) -> Reply {
    if !is_web(&body.url) {
        return Err(bad("Invalid video URL"));
    }
    let info = ctx.core.video_info(&body.url, body.referer.as_deref()).await;
    info.map(|i| Json(json!(*i))).map_err(|e| failed(format!("Could not fetch formats: {e}")))
}

async fn add(State(ctx): State<Ctx>, headers: HeaderMap, Json(body): Json<Body>) -> Reply {
    if !is_web(&body.url) {
        return Err(bad("URL is required"));
    }
    // Eklenti kullanıcının onayını atlayamaz ve klasör seçemez
    if ctx.full && body.confirmed_by_user && !from_extension(&headers) {
        return ctx.core.confirm_add(body.request(false)).await.map(|i| Json(i.public_json())).map_err(failed);
    }
    if !body.force_video && !body.explicit && !ctx.core.wants_capture(&body.url, body.filename.as_deref(), &body.headers).await {
        return Ok(Json(json!({ "status": "ignored", "message": "File type is not in the capture list." })));
    }
    let prompt = Prompt { url: body.url, filename: body.filename, from_browser: body.returnable, ..Prompt::default() };
    ctx.core.prompt(prompt, body.headers);
    Ok(Json(json!({ "status": "prompted" })))
}

async fn add_video(State(ctx): State<Ctx>, headers: HeaderMap, Json(body): Json<Body>) -> Reply {
    if !is_web(&body.url) {
        return Err(bad("URL is required"));
    }
    if ctx.full && body.confirmed_by_user && !from_extension(&headers) {
        return ctx.core.confirm_add(body.request(true)).await.map(|i| Json(i.public_json())).map_err(failed);
    }
    let prompt = Prompt {
        url: body.url,
        filename: body.filename,
        quality: body.quality,
        referer: body.referer,
        queue_id: body.queue_id,
        video: true,
        from_browser: false,
    };
    ctx.core.prompt(prompt, Headers::new());
    Ok(Json(json!({ "status": "prompted" })))
}

/// "Tümünü indir": kullanıcı eklentide açıkça istedi; yalnız video motoruna, varsayılan klasöre.
async fn video_batch(State(ctx): State<Ctx>, Json(body): Json<Body>) -> Reply {
    if !is_web(&body.url) || body.qualities.is_empty() {
        return Err(bad("url and qualities are required"));
    }
    let mut qualities: Vec<String> = vec![];
    for q in &body.qualities {
        let q = q.as_str().map_or_else(|| q.to_string(), String::from);
        if !qualities.contains(&q) && qualities.len() < 12 {
            qualities.push(q);
        }
    }
    let mut ids = vec![];
    for quality in qualities {
        let request = AddRequest {
            url: body.url.clone(),
            filename: body.filename.clone(),
            referer: body.referer.clone(),
            video: true,
            quality: Some(quality),
            ..AddRequest::default()
        };
        ids.push(ctx.core.add(request).await.map_err(failed)?.id);
    }
    if let Some(id) = ids.first() {
        ctx.core.emit(AppEvent::OpenProgress(id.clone()));
    }
    Ok(Json(json!({ "status": "ok", "count": ids.len(), "ids": ids })))
}

async fn prompt_batch(State(ctx): State<Ctx>, Json(body): Json<Body>) -> Reply {
    let urls: Vec<String> = body.urls.into_iter().filter(|u| is_web(u)).take(5000).collect();
    if urls.is_empty() {
        return Err(bad("URLs array is required"));
    }
    let count = urls.len();
    ctx.core.emit(AppEvent::PromptBatch(urls));
    Ok(Json(json!({ "status": "prompted", "count": count })))
}

/// Kararı rastgele bir sayfa tüketemesin: bu başlık basit isteklerle gönderilemez.
fn from_capture(headers: &HeaderMap) -> Result<(), (StatusCode, Json<Value>)> {
    if headers.get("x-ddm-capture").is_some_and(|v| v == "1") { Ok(()) } else { Err(refuse(StatusCode::FORBIDDEN, "Forbidden")) }
}

async fn decisions(State(ctx): State<Ctx>, headers: HeaderMap, Json(body): Json<Body>) -> Reply {
    from_capture(&headers)?;
    let urls: Vec<String> = body.urls.into_iter().take(200).collect();
    let found = ctx.core.capture.wait_decisions(&urls, Duration::from_secs(body.wait.min(25))).await;
    let map: Map<String, Value> = found.into_iter().map(|(url, d)| (url, json!(d))).collect();
    Ok(Json(json!({ "decisions": map })))
}

#[derive(Deserialize)]
struct DecisionQuery {
    #[serde(default)]
    url: String,
}

/// Eski eklenti sürümleri (≤1.6.6) kararı tek tek sorar.
async fn decision(State(ctx): State<Ctx>, headers: HeaderMap, Query(query): Query<DecisionQuery>) -> Reply {
    from_capture(&headers)?;
    let found = ctx.core.capture.take_decisions(&[query.url]);
    Ok(Json(json!({ "status": found.first().map_or("pending", |(_, d)| d) })))
}

// ---- Yalnız testler ----

async fn downloads(State(ctx): State<Ctx>) -> Json<Value> {
    Json(ctx.core.downloads().iter().map(Item::public_json).collect())
}

async fn save_settings(State(ctx): State<Ctx>, Json(updates): Json<Map<String, Value>>) -> Reply {
    ctx.core.change_settings(updates).map(|_| Json(json!({}))).map_err(failed)
}

async fn inspect(State(ctx): State<Ctx>, Json(body): Json<Body>) -> Json<Value> {
    Json(json!(ctx.core.inspect(&body.url).await))
}

async fn confirm(State(ctx): State<Ctx>, Json(body): Json<Body>) -> Reply {
    ctx.core.confirm_add(body.request(false)).await.map(|i| Json(i.public_json())).map_err(failed)
}

async fn cancel_prompt(State(ctx): State<Ctx>, Json(body): Json<Body>) -> Json<Value> {
    ctx.core.cancel_prompt(&body.url);
    Json(json!({ "ok": true }))
}

async fn start_all(State(ctx): State<Ctx>) {
    ctx.core.start_all(None);
}

async fn pause_all(State(ctx): State<Ctx>) {
    ctx.core.pause_all(None);
}

#[derive(Deserialize)]
struct RemoveQuery {
    #[serde(rename = "deleteFile", default)]
    delete_file: bool,
}

async fn remove(State(ctx): State<Ctx>, Path(id): Path<String>, Query(query): Query<RemoveQuery>) {
    ctx.core.delete(&id, query.delete_file);
}

async fn act(State(ctx): State<Ctx>, Path((id, action)): Path<(String, String)>, body: Option<Json<Body>>) -> Reply {
    let core = &ctx.core;
    let body = body.map(|b| b.0).unwrap_or_default();
    let mut ok = true;
    match action.as_str() {
        "start" => core.start(&id, true),
        "pause" => core.pause(&id),
        "cancel" => ok = core.cancel(&id),
        "speed-limit" => ok = core.set_speed_limit(&id, body.speed_limit_kbps),
        "redownload" => return core.redownload(&id).await.map(|i| Json(i.public_json())).map_err(failed),
        "rename" => return core.rename(&id, body.filename.as_deref().unwrap_or("")).map(|n| Json(json!({ "filename": n }))).map_err(failed),
        "update-url" => ok = core.update_url(&id, &body.url, body.referer.as_deref()),
        _ => return Err(refuse(StatusCode::NOT_FOUND, "Unknown action")),
    }
    Ok(Json(json!({ "success": ok })))
}

async fn update_download(State(ctx): State<Ctx>, Json(body): Json<Map<String, Value>>) -> Reply {
    let field = |k: &str| body.get(k).and_then(Value::as_str).unwrap_or("");
    ctx.core.fetch_update(field("url"), field("sha256")).await.map(|_| Json(json!({ "started": true }))).map_err(bad)
}

pub struct ExtensionStatus {
    pub expected: String,
    pub reported: String,
    pub last_seen_at: i64,
}

impl ExtensionStatus {
    /// Tarayıcıdaki eklenti eski; Chrome paketten yüklenen eklentiyi kendiliğinden yenilemez.
    pub fn stale(&self) -> bool {
        self.last_seen_at > 0
            && !self.expected.is_empty()
            && crate::update::compare_versions(&self.reported, &self.expected) == std::cmp::Ordering::Less
    }
}

impl Core {
    pub fn change_settings(self: &Arc<Self>, updates: Map<String, Value>) -> Result<(), String> {
        self.store.save_settings(updates).map_err(|e| crate::errors::io_text(&e))?;
        self.emit(AppEvent::SettingsChanged);
        self.changed();
        self.fill_slots(None); // eşzamanlı indirme sayısı artmış olabilir
        Ok(())
    }

    pub fn set_bundled_extension(&self, version: String) {
        *self.server.bundled.lock() = version;
    }

    pub fn extension_status(&self) -> ExtensionStatus {
        let (reported, last_seen_at) = self.server.extension.lock().clone();
        ExtensionStatus { expected: self.server.bundled.lock().clone(), reported, last_seen_at }
    }

    /// Geri döngüde dinler; port doluysa sonrakini dener (eklenti 5000–5010 arasını yoklar).
    pub async fn serve(self: Arc<Self>, first: u16, full: bool) {
        let mut last_error = String::new();
        for port in first..first + PORTS_TRIED {
            let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
                Ok(listener) => listener,
                Err(e) => {
                    log::warn!("port {port} kullanılamıyor: {e}");
                    last_error = e.to_string();
                    continue;
                }
            };
            let app = router(Ctx { core: self.clone(), port, full });
            if let Err(e) = std::fs::write(self.store.data_dir.join("port"), port.to_string()) {
                log::error!("port dosyası yazılamadı: {e}");
            }
            // Firefox "localhost"u çoğu zaman ::1 olarak dener
            match tokio::net::TcpListener::bind(("::1", port)).await {
                Ok(v6) => {
                    let app = app.clone();
                    tokio::spawn(async move { axum::serve(v6, app).await });
                }
                Err(e) => log::warn!("[::1]:{port} dinlenemedi: {e}"),
            }
            self.emit(AppEvent::ServerReady(port));
            if let Err(e) = axum::serve(listener, app).await {
                log::error!("sunucu durdu: {e}");
            }
            return;
        }
        self.emit(AppEvent::ServerFailed(last_error));
    }

    /// Açılış işleri: sunucu, yarım kalanlar, zamanlayıcı, yt-dlp denetimi.
    pub fn start_services(self: &Arc<Self>, port: u16, full: bool) {
        self.rt.spawn(self.clone().serve(port, full));
        self.rt.spawn(self.clone().run_scheduler());
        if self.store.with_settings(|s| s.auto_start_downloads) {
            self.fill_slots(None);
        }
        self.resume_interrupted();
        let core = self.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(8)).await;
            loop {
                core.update_ytdlp().await;
                tokio::time::sleep(Duration::from_secs(12 * 3600)).await;
            }
        });
    }
}

/// Eklentiden gelen adres bir video sitesi mi? (arayüz için kısayol)
pub fn looks_like_video(url: &str) -> bool {
    video::is_video_site(url) || video::is_stream_manifest(url)
}
