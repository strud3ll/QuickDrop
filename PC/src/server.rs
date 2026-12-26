use crate::clipboard::{write_windows_clipboard_png, write_windows_clipboard_text, ClipboardGuard};
use crate::config::{generate_pin, AppConfig};
use crate::hotspot::{
    log_hotspot, start_turbo_hotspot, stop_turbo_hotspot, TURBO_THRESHOLD_BYTES,
};
use crate::network::{collect_network_info, is_tailscale_ip};
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, BufReader, BufWriter};
use tokio::sync::broadcast;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

const STREAM_CHUNK_SIZE: usize = 1024 * 1024; // 1 MB read/write buffer

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionStatus {
    Searching,
    ConnectedWifi(String),
    ConnectedTailscale(String),
}

impl ConnectionStatus {
    pub fn label(&self) -> String {
        match self {
            ConnectionStatus::Searching => "Поиск телефона...".to_string(),
            ConnectionStatus::ConnectedWifi(name) => format!("Подключено: Wi-Fi ({})", name),
            ConnectionStatus::ConnectedTailscale(name) => {
                format!("Подключено: Tailscale ({})", name)
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct PendingOutgoingFile {
    pub id: String,
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub modified_ms: u64,
    pub queued_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurboOfferItem {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub modified_ms: u64,
    pub band: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WsEvent {
    #[serde(rename = "clipboard_text")]
    ClipboardText {
        text: String,
        hash: String,
        ts: u64,
    },
    #[serde(rename = "clipboard_image")]
    ClipboardImage {
        mime: String,
        data_base64: String,
        hash: String,
        ts: u64,
    },
    #[serde(rename = "file_offer")]
    FileOffer {
        id: String,
        name: String,
        size: u64,
        modified_ms: u64,
        #[serde(default)]
        turbo_host: Option<String>,
        #[serde(default)]
        turbo_band: Option<String>,
    },
    #[serde(rename = "TURBO_HOTSPOT_READY")]
    TurboHotspotReady {
        ssid: String,
        password: String,
        #[serde(rename = "hostIp")]
        host_ip: String,
        port: u16,
        band: String,
    },
    #[serde(rename = "TURBO_HOTSPOT_CONNECTED")]
    TurboHotspotConnected,
    #[serde(rename = "turbo_done")]
    TurboDone,
    #[serde(rename = "file_received")]
    FileReceived {
        id: String,
        name: String,
    },
    #[serde(rename = "file_error")]
    FileError {
        name: String,
        error: String,
    },
    #[serde(rename = "ping")]
    Ping,
    #[serde(rename = "pong")]
    Pong,
}

pub struct SharedState {
    pub config: Mutex<AppConfig>,
    pub active_pin: Mutex<String>,
    pub status: Mutex<ConnectionStatus>,
    pub clipboard_guard: Arc<ClipboardGuard>,
    pub ws_tx: broadcast::Sender<String>,
    pub outgoing_files: Mutex<HashMap<String, PendingOutgoingFile>>,
    pub pending_turbo_offers: Mutex<Vec<TurboOfferItem>>,
    pub turbo_notify: tokio::sync::Notify,
    pub on_status_change: Mutex<Option<Box<dyn Fn(ConnectionStatus) + Send + Sync>>>,
}

impl SharedState {
    pub fn set_status(&self, new_status: ConnectionStatus) {
        if let Ok(mut s) = self.status.lock() {
            if *s == new_status {
                return;
            }
            *s = new_status.clone();
        }
        if let Ok(cb) = self.on_status_change.lock() {
            if let Some(ref f) = *cb {
                f(new_status);
            }
        }
    }

    pub fn rotate_pin(&self) -> String {
        let pin = generate_pin();
        if let Ok(mut p) = self.active_pin.lock() {
            *p = pin.clone();
        }
        pin
    }

    pub fn is_phone_connected(&self) -> bool {
        self.ws_tx.receiver_count() > 0
    }

    pub async fn dispatch_outgoing_files(self: Arc<Self>, paths: Vec<PathBuf>) {
        let mut flat_files = Vec::new();
        for p in paths {
            collect_files_recursive(&p, &mut flat_files);
        }

        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let connected = self.is_phone_connected();
        let auto_hotspot = self.config.lock().unwrap().auto_hotspot;

        let mut total_size: u64 = 0;
        let mut prepared = Vec::new();
        for path in flat_files {
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".to_string());
            let size = meta.len();
            total_size += size;
            let modified_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let id = Uuid::new_v4().to_string();
            prepared.push(PendingOutgoingFile {
                id,
                path,
                name,
                size,
                modified_ms,
                queued_at_ms: now_ms,
            });
        }

        if prepared.is_empty() {
            return;
        }

        // Insert all files into outgoing_files map immediately
        {
            let mut map = self.outgoing_files.lock().unwrap();
            for pending in &prepared {
                map.insert(pending.id.clone(), pending.clone());
            }
        }

        if connected && auto_hotspot && total_size > TURBO_THRESHOLD_BYTES {
            let hs_opt = tokio::task::spawn_blocking(start_turbo_hotspot)
                .await
                .ok()
                .flatten();

            if let Some(hs) = hs_opt {
                // Stage pending offers so POST /api/hotspot/connected can return them directly over hotspot
                {
                    let mut po = self.pending_turbo_offers.lock().unwrap();
                    *po = prepared
                        .iter()
                        .map(|p| TurboOfferItem {
                            id: p.id.clone(),
                            name: p.name.clone(),
                            size: p.size,
                            modified_ms: p.modified_ms,
                            band: hs.band.clone(),
                        })
                        .collect();
                }

                let ready_evt = WsEvent::TurboHotspotReady {
                    ssid: hs.ssid.clone(),
                    password: hs.password.clone(),
                    host_ip: hs.host_ip.clone(),
                    port: hs.port,
                    band: hs.band.clone(),
                };
                if let Ok(json) = serde_json::to_string(&ready_evt) {
                    let _ = self.ws_tx.send(json);
                }
                log_hotspot(&format!(
                    "Sent TURBO_HOTSPOT_READY (SSID='{}', Band={}, IP={}:{}). Waiting up to 20s for TURBO_HOTSPOT_CONNECTED...",
                    hs.ssid, hs.band, hs.host_ip, hs.port
                ));

                // Wait up to 20 seconds for Android handshake confirmation
                let wait_res = tokio::time::timeout(
                    std::time::Duration::from_secs(20),
                    self.turbo_notify.notified(),
                )
                .await;

                if wait_res.is_ok() {
                    log_hotspot("Handshake confirmed! TURBO_HOTSPOT_CONNECTED received within 20s.");
                    // If offers weren't drained via HTTP /api/hotspot/connected (e.g. confirmed via WS), push via WS too
                    let remaining: Vec<TurboOfferItem> = {
                        let mut po = self.pending_turbo_offers.lock().unwrap();
                        std::mem::take(&mut *po)
                    };
                    for item in remaining {
                        let evt = WsEvent::FileOffer {
                            id: item.id,
                            name: item.name,
                            size: item.size,
                            modified_ms: item.modified_ms,
                            turbo_host: Some(hs.host_ip.clone()),
                            turbo_band: Some(hs.band.clone()),
                        };
                        if let Ok(json) = serde_json::to_string(&evt) {
                            let _ = self.ws_tx.send(json);
                        }
                    }
                    return;
                } else {
                    {
                        let mut po = self.pending_turbo_offers.lock().unwrap();
                        po.clear();
                    }
                    log_hotspot(
                        "Timeout (20s) waiting for TURBO_HOTSPOT_CONNECTED. Stopping hotspot and falling back to regular Wi-Fi.",
                    );
                    stop_turbo_hotspot("20s handshake timeout");
                }
            }
        }

        // Standard Wi-Fi / Tailscale path (or fallback if hotspot unavailable / timed out)
        if connected {
            for pending in &prepared {
                let evt = WsEvent::FileOffer {
                    id: pending.id.clone(),
                    name: pending.name.clone(),
                    size: pending.size,
                    modified_ms: pending.modified_ms,
                    turbo_host: None,
                    turbo_band: None,
                };
                if let Ok(json) = serde_json::to_string(&evt) {
                    let _ = self.ws_tx.send(json);
                }
            }
        }
    }
}

fn collect_files_recursive(path: &PathBuf, out: &mut Vec<PathBuf>) {
    if path.is_file() {
        out.push(path.clone());
    } else if path.is_dir() {
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                collect_files_recursive(&entry.path(), out);
            }
        }
    }
}

pub fn build_router(state: Arc<SharedState>) -> Router {
    Router::new()
        .route("/api/info", get(handle_info))
        .route("/api/pair", post(handle_pair))
        .route(
            "/api/files/upload",
            post(handle_file_upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/files/download/{id}", get(handle_file_download))
        .route("/api/hotspot/start", post(handle_hotspot_start))
        .route("/api/hotspot/connected", post(handle_hotspot_connected))
        .route("/api/hotspot/stop", post(handle_hotspot_stop))
        .route("/api/local/queue-send", post(handle_local_queue_send))
        .route("/ws", get(handle_ws_upgrade))
        .with_state(state)
}

#[derive(Serialize)]
struct InfoResponse {
    device_id: String,
    name: String,
    version: &'static str,
    lan_ips: Vec<String>,
    ts_ip: Option<String>,
    ts_dns: Option<String>,
}

async fn handle_info(State(state): State<Arc<SharedState>>) -> Json<InfoResponse> {
    let (device_id, name) = {
        let cfg = state.config.lock().unwrap();
        (cfg.device_id.clone(), cfg.device_name.clone())
    };
    let net = collect_network_info();
    Json(InfoResponse {
        device_id,
        name,
        version: "1.0.0",
        lan_ips: net.lan_ips,
        ts_ip: net.ts_ip,
        ts_dns: net.ts_dns,
    })
}

#[derive(Deserialize)]
struct PairRequest {
    pin: String,
    device_id: String,
    device_name: String,
}

#[derive(Serialize)]
struct PairResponse {
    token: String,
    pc_id: String,
    pc_name: String,
    lan_ips: Vec<String>,
    ts_ip: Option<String>,
    ts_dns: Option<String>,
}

async fn handle_pair(
    State(state): State<Arc<SharedState>>,
    Json(req): Json<PairRequest>,
) -> Result<Json<PairResponse>, StatusCode> {
    let expected_pin = state.active_pin.lock().unwrap().clone();
    if req.pin.trim() != expected_pin {
        return Err(StatusCode::UNAUTHORIZED);
    }

    let (token, pc_id, pc_name) = {
        let mut cfg = state.config.lock().unwrap();
        let token = cfg.add_or_update_device(req.device_id, req.device_name.clone());
        (token, cfg.device_id.clone(), cfg.device_name.clone())
    };

    // Rotate PIN after successful pairing for security
    state.rotate_pin();

    let net = collect_network_info();
    Ok(Json(PairResponse {
        token,
        pc_id,
        pc_name,
        lan_ips: net.lan_ips,
        ts_ip: net.ts_ip,
        ts_dns: net.ts_dns,
    }))
}

fn check_auth_header(headers: &HeaderMap, state: &SharedState) -> bool {
    let Some(token) = headers
        .get("x-quickdrop-token")
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let cfg = state.config.lock().unwrap();
    cfg.is_valid_token(token).is_some()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex_str, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn sanitize_filename(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = clean.trim().trim_matches('.');
    if trimmed.is_empty() {
        "file.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

fn unique_download_path(dir: &PathBuf, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = candidate
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let ext = candidate
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for idx in 1..10_000 {
        let p = dir.join(format!("{} ({}){}", stem, idx, ext));
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{}_{}{}", stem, Uuid::new_v4(), ext))
}

#[derive(Serialize)]
struct UploadResponse {
    saved_name: String,
    bytes: u64,
}

fn append_transfer_log(direction: &str, name: &str, bytes: u64, elapsed_secs: f64, route: &str) {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    let speed = if elapsed_secs > 0.001 { mb / elapsed_secs } else { 0.0 };
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!(
        "[{}] {} | {} | {:.2} MB | {:.1} MB/s | {}\n",
        ts, direction, name, mb, speed, route
    );
    let log_path = AppConfig::config_dir().join("transfer.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log_path) {
        use std::io::Write;
        let _ = f.write_all(line.as_bytes());
    }
}

/// High-speed streaming file upload directly to disk (`Downloads\QuickDrop`) using a 1 MB BufWriter.
async fn handle_file_upload(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    State(state): State<Arc<SharedState>>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<UploadResponse>, StatusCode> {
    if !check_auth_header(&headers, &state) {
        return Err(StatusCode::UNAUTHORIZED);
    }

    let raw_name = headers
        .get("x-file-name")
        .and_then(|v| v.to_str().ok())
        .map(percent_decode)
        .unwrap_or_else(|| "received_file".to_string());
    let safe_name = sanitize_filename(&raw_name);
    let modified_ms: Option<u64> = headers
        .get("x-file-modified")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok());

    let downloads = AppConfig::downloads_dir();
    let dest_path = unique_download_path(&downloads, &safe_name);
    let saved_name = dest_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or(safe_name);

    let file = File::create(&dest_path)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut writer = BufWriter::with_capacity(STREAM_CHUNK_SIZE, file);

    let start = std::time::Instant::now();
    let mut stream = body.into_data_stream();
    let mut total_bytes: u64 = 0;

    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|_| StatusCode::BAD_REQUEST)?;
        writer
            .write_all(&chunk)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        total_bytes += chunk.len() as u64;
    }
    writer
        .flush()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    drop(writer);

    let elapsed = start.elapsed().as_secs_f64();
    let route = match addr.ip() {
        IpAddr::V4(v4) if v4.octets()[0] == 192 && v4.octets()[1] == 168 && v4.octets()[2] == 137 => {
            "TurboHotspot"
        }
        IpAddr::V4(v4) if is_tailscale_ip(v4) => "Tailscale",
        _ => "LAN",
    };
    append_transfer_log("RX", &saved_name, total_bytes, elapsed, route);
    if route == "TurboHotspot" || total_bytes > TURBO_THRESHOLD_BYTES {
        let mb = total_bytes as f64 / (1024.0 * 1024.0);
        let spd = if elapsed > 0.001 { mb / elapsed } else { 0.0 };
        log_hotspot(&format!(
            "Upload completed: '{}' ({:.1} MB) via {} at {:.1} MB/s (peer={})",
            saved_name, mb, route, spd, addr
        ));
    }

    // Preserve original file timestamp (EXIF & binary content remain 100% untouched)
    if let Some(ms) = modified_ms {
        if ms > 0 {
            let mtime = std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms);
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&dest_path) {
                let _ = f.set_modified(mtime);
            }
        }
    }

    Ok(Json(UploadResponse {
        saved_name,
        bytes: total_bytes,
    }))
}

async fn handle_file_download(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    State(state): State<Arc<SharedState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, StatusCode> {
    if !check_auth_header(&headers, &state) {
        return Err(StatusCode::UNAUTHORIZED);
    }

    let pending = {
        let mut map = state.outgoing_files.lock().unwrap();
        map.remove(&id)
    }
    .ok_or(StatusCode::NOT_FOUND)?;

    let file = File::open(&pending.path)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;

    let route = match addr.ip() {
        IpAddr::V4(v4) if v4.octets()[0] == 192 && v4.octets()[1] == 168 && v4.octets()[2] == 137 => {
            "TurboHotspot"
        }
        IpAddr::V4(v4) if is_tailscale_ip(v4) => "Tailscale",
        _ => "LAN",
    };
    append_transfer_log("TX_START", &pending.name, pending.size, 0.0, route);
    if route == "TurboHotspot" || pending.size > TURBO_THRESHOLD_BYTES {
        log_hotspot(&format!(
            "Download started: '{}' ({:.1} MB) via {} (peer={})",
            pending.name,
            pending.size as f64 / (1024.0 * 1024.0),
            route,
            addr
        ));
    }

    // Stream file in 1 MB chunks using BufReader + ReaderStream (no compression, minimal syscalls)
    let reader = BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let stream = ReaderStream::with_capacity(reader, STREAM_CHUNK_SIZE);
    let body = Body::from_stream(stream);

    let mut resp_headers = HeaderMap::new();
    if let Ok(v) = pending.size.to_string().parse() {
        resp_headers.insert("content-length", v);
    }
    resp_headers.insert("content-encoding", "identity".parse().unwrap());
    Ok((resp_headers, body))
}

#[derive(Serialize)]
struct HotspotApiResponse {
    active: bool,
    ssid: Option<String>,
    password: Option<String>,
    #[serde(rename = "hostIp")]
    host_ip: Option<String>,
    port: u16,
    band: Option<String>,
}

#[derive(Serialize)]
struct HotspotConnectedResponse {
    ok: bool,
    offers: Vec<TurboOfferItem>,
}

async fn handle_hotspot_start(
    State(state): State<Arc<SharedState>>,
    headers: HeaderMap,
) -> Result<Json<HotspotApiResponse>, StatusCode> {
    if !check_auth_header(&headers, &state) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let enabled = state.config.lock().unwrap().auto_hotspot;
    if !enabled {
        log_hotspot("POST /api/hotspot/start ignored: auto_hotspot disabled in PC settings.");
        return Ok(Json(HotspotApiResponse {
            active: false,
            ssid: None,
            password: None,
            host_ip: None,
            port: crate::config::HTTP_PORT,
            band: None,
        }));
    }
    let info = tokio::task::spawn_blocking(start_turbo_hotspot)
        .await
        .ok()
        .flatten();
    match info {
        Some(hs) => {
            // Spawn 25s safety watchdog in case phone fails to connect to the hotspot
            let st_watch = state.clone();
            tokio::spawn(async move {
                if tokio::time::timeout(
                    std::time::Duration::from_secs(25),
                    st_watch.turbo_notify.notified(),
                )
                .await
                .is_err()
                {
                    log_hotspot("Upload hotspot watchdog (25s): phone did not connect, stopping hotspot.");
                    stop_turbo_hotspot("25s upload handshake timeout");
                }
            });
            Ok(Json(HotspotApiResponse {
                active: true,
                ssid: Some(hs.ssid),
                password: Some(hs.password),
                host_ip: Some(hs.host_ip),
                port: hs.port,
                band: Some(hs.band),
            }))
        }
        None => Ok(Json(HotspotApiResponse {
            active: false,
            ssid: None,
            password: None,
            host_ip: None,
            port: crate::config::HTTP_PORT,
            band: None,
        })),
    }
}

async fn handle_hotspot_connected(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    State(state): State<Arc<SharedState>>,
    headers: HeaderMap,
) -> Result<Json<HotspotConnectedResponse>, StatusCode> {
    if !check_auth_header(&headers, &state) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    log_hotspot(&format!(
        "POST /api/hotspot/connected received from phone ({})!",
        addr
    ));
    let offers = {
        let mut po = state.pending_turbo_offers.lock().unwrap();
        std::mem::take(&mut *po)
    };
    state.turbo_notify.notify_waiters();
    Ok(Json(HotspotConnectedResponse { ok: true, offers }))
}

async fn handle_hotspot_stop(
    State(state): State<Arc<SharedState>>,
    headers: HeaderMap,
) -> Result<StatusCode, StatusCode> {
    if !check_auth_header(&headers, &state) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    stop_turbo_hotspot("POST /api/hotspot/stop from phone");
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct LocalQueueRequest {
    secret: String,
    paths: Vec<String>,
}

async fn handle_local_queue_send(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    State(state): State<Arc<SharedState>>,
    Json(req): Json<LocalQueueRequest>,
) -> Result<StatusCode, StatusCode> {
    if !addr.ip().is_loopback() {
        return Err(StatusCode::FORBIDDEN);
    }
    let expected = state.config.lock().unwrap().local_secret.clone();
    if req.secret != expected {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let paths: Vec<PathBuf> = req.paths.into_iter().map(PathBuf::from).collect();
    tokio::spawn(state.dispatch_outgoing_files(paths));
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct WsQuery {
    token: String,
    transport: Option<String>,
}

async fn handle_ws_upgrade(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    State(state): State<Arc<SharedState>>,
    Query(query): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, StatusCode> {
    let device_name = {
        let cfg = state.config.lock().unwrap();
        cfg.is_valid_token(&query.token)
            .map(|d| d.device_name.clone())
    }
    .ok_or(StatusCode::UNAUTHORIZED)?;

    let is_ts = match query.transport.as_deref() {
        Some("tailscale") => true,
        Some("wifi") => false,
        _ => match addr.ip() {
            IpAddr::V4(v4) => is_tailscale_ip(v4),
            IpAddr::V6(_) => false,
        },
    };

    Ok(ws
        .max_message_size(16 * 1024 * 1024)
        .on_upgrade(move |socket| handle_ws_connection(socket, state, device_name, is_ts)))
}

async fn handle_ws_connection(
    socket: WebSocket,
    state: Arc<SharedState>,
    device_name: String,
    is_tailscale: bool,
) {
    let status = if is_tailscale {
        ConnectionStatus::ConnectedTailscale(device_name.clone())
    } else {
        ConnectionStatus::ConnectedWifi(device_name.clone())
    };
    state.set_status(status);

    let (mut sender, mut receiver) = socket.split();
    let mut rx = state.ws_tx.subscribe();

    // Flush any recently queued files (within last 120s) as soon as the phone connects
    let recent_offers: Vec<String> = {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let mut map = state.outgoing_files.lock().unwrap();
        map.retain(|_, f| now_ms.saturating_sub(f.queued_at_ms) < 120_000);
        map.values()
            .filter_map(|f| {
                serde_json::to_string(&WsEvent::FileOffer {
                    id: f.id.clone(),
                    name: f.name.clone(),
                    size: f.size,
                    modified_ms: f.modified_ms,
                    turbo_host: None,
                    turbo_band: None,
                })
                .ok()
            })
            .collect()
    };

    let send_task = tokio::spawn(async move {
        for offer in recent_offers {
            if sender.send(Message::Text(offer.into())).await.is_err() {
                return;
            }
        }
        while let Ok(msg) = rx.recv().await {
            if sender.send(Message::Text(msg.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = receiver.next().await {
        if let Message::Text(txt) = msg {
            if let Ok(evt) = serde_json::from_str::<WsEvent>(&txt) {
                match evt {
                    WsEvent::ClipboardText { text, .. } => {
                        if state.clipboard_guard.is_enabled() {
                            write_windows_clipboard_text(&text, &state.clipboard_guard);
                        }
                    }
                    WsEvent::ClipboardImage { data_base64, .. } => {
                        if state.clipboard_guard.is_enabled() {
                            if let Ok(bytes) =
                                base64::engine::general_purpose::STANDARD.decode(&data_base64)
                            {
                                write_windows_clipboard_png(&bytes, &state.clipboard_guard);
                            }
                        }
                    }
                    WsEvent::TurboHotspotConnected => {
                        log_hotspot("WS TURBO_HOTSPOT_CONNECTED received from phone!");
                        state.turbo_notify.notify_waiters();
                    }
                    WsEvent::TurboDone => {
                        stop_turbo_hotspot("WS turbo_done from phone");
                    }
                    WsEvent::FileReceived { .. } | WsEvent::FileError { .. } => {
                        if state.outgoing_files.lock().unwrap().is_empty() {
                            stop_turbo_hotspot("outgoing queue completed");
                        }
                    }
                    WsEvent::Ping => {
                        if let Ok(pong) = serde_json::to_string(&WsEvent::Pong) {
                            let _ = state.ws_tx.send(pong);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    send_task.abort();
    state.set_status(ConnectionStatus::Searching);
}
