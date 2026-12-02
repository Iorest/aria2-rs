//! aria2 1.37.0 compatible RPC server for the Rust front door.
//!
//! Only loopback is bound. Wire formats, method names, error codes and HTTP
//! status mapping are interface constants from aria2@1.37.0 — see the source
//! citations at the sites below and `docs/EQUIVALENCE.md` E13–E18. The server
//! is started only when argv contains `--enable-rpc`; every other CLI run is
//! untouched.

use std::ffi::OsString;
use std::net::TcpListener;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, EXPIRES};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use quick_xml::Reader;
use quick_xml::events::Event;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use crate::engine;

// aria2@1.37.0 src/RpcMethodFactory.cc:53-94 (all feature guards on).
const METHODS: &[&str] = &[
    "aria2.addUri",
    "aria2.addTorrent",
    "aria2.getPeers",
    "aria2.addMetalink",
    "aria2.remove",
    "aria2.pause",
    "aria2.forcePause",
    "aria2.pauseAll",
    "aria2.forcePauseAll",
    "aria2.unpause",
    "aria2.unpauseAll",
    "aria2.forceRemove",
    "aria2.changePosition",
    "aria2.tellStatus",
    "aria2.getUris",
    "aria2.getFiles",
    "aria2.getServers",
    "aria2.tellActive",
    "aria2.tellWaiting",
    "aria2.tellStopped",
    "aria2.getOption",
    "aria2.changeUri",
    "aria2.changeOption",
    "aria2.getGlobalOption",
    "aria2.changeGlobalOption",
    "aria2.purgeDownloadResult",
    "aria2.removeDownloadResult",
    "aria2.getVersion",
    "aria2.getSessionInfo",
    "aria2.shutdown",
    "aria2.forceShutdown",
    "aria2.getGlobalStat",
    "aria2.saveSession",
    "system.multicall",
    "system.listMethods",
    "system.listNotifications",
];

// aria2@1.37.0 src/RpcMethodFactory.cc:100-107.
const NOTIFICATIONS: &[&str] = &[
    "aria2.onDownloadStart",
    "aria2.onDownloadPause",
    "aria2.onDownloadStop",
    "aria2.onDownloadComplete",
    "aria2.onDownloadError",
    "aria2.onBtDownloadComplete",
];

// aria2@1.37.0 VERSION; feature identity is not compared (EQUIVALENCE E7).
const VERSION: &str = "1.37.0";
const FEATURES: &[&str] = &[
    "Async DNS",
    "BitTorrent",
    "Firefox3 Cookie",
    "GZip",
    "HTTPS",
    "Message Digest",
    "Metalink",
    "XML-RPC",
    "SFTP",
];

#[derive(Clone)]
struct AppState {
    inner: Arc<Mutex<RpcState>>,
    secret: Option<String>,
    dir: String,
    ca: Option<String>,
}

#[derive(Default)]
struct RpcState {
    downloads: Vec<Download>,
    serial: u64,
    // Session-cumulative stopped results (RequestGroupMan.cc:920); purge and
    // removeDownloadResult never decrement it.
    stopped_total: u64,
}

#[derive(Clone)]
struct Download {
    gid: String,
    status: String,
    uri: String,
    uris: Vec<String>,
    // aria2 marks a URI "used" once it is tried and "waiting" while it is
    // still queued; both lists are visible in files[].uris (E15/TELE-116).
    tried: usize,
    succeeded: Option<usize>,
    path: String,
    dir: String,
    out: Option<String>,
    total_length: u64,
    completed_length: u64,
    piece_length: u64,
    num_pieces: u64,
    bitfield: String,
    error_code: String,
    error_message: String,
    cancel: Arc<AtomicBool>,
    // Per-task stop flag and generation: pause stops the current task, unpause
    // starts a new resuming task; remove alone deletes files.
    active_stop: Option<Arc<AtomicBool>>,
    generation: u64,
}

fn option<'a>(args: &'a [OsString], name: &str) -> Option<&'a str> {
    args.iter()
        .filter_map(|arg| arg.to_str())
        .find_map(|arg| arg.strip_prefix(name))
}

/// Starts the RPC server when this run asks for one. `None` leaves the CLI
/// front door in charge of every other invocation.
pub fn serve(args: &[OsString]) -> Option<ExitCode> {
    if !args.iter().any(|arg| arg.to_str() == Some("--enable-rpc")) {
        return None;
    }
    let port = option(args, "--rpc-listen-port=")
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(6800); // aria2@1.37.0 default RPC port
    let secret = option(args, "--rpc-secret=").map(str::to_owned);
    let dir = option(args, "--dir=").unwrap_or("downloads").to_owned();
    let ca = option(args, "--ca-certificate=").map(str::to_owned);
    let listener = TcpListener::bind(("127.0.0.1", port)).ok()?;
    listener.set_nonblocking(true).ok()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .ok()?;
    runtime.block_on(async {
        let state = AppState {
            inner: Arc::new(Mutex::new(RpcState::default())),
            secret,
            dir,
            ca,
        };
        let listener = tokio::net::TcpListener::from_std(listener).ok()?;
        let app = Router::new()
            .route("/jsonrpc", post(json_post).get(json_get))
            .route("/rpc", post(xml_post))
            .fallback(|| async { not_found() });
        axum::serve(listener, app.with_state(state)).await.ok()?;
        Some(ExitCode::SUCCESS)
    })
}

fn expires() -> String {
    // aria2 sends an Expires header one second ahead; HTTP dates are compared
    // as normalized noise (EQUIVALENCE N4).
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        + 1;
    let weekday = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (year, month, day) = civil_from_days((secs / 86_400) as i64);
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        weekday[((secs / 86_400) as i64 + 4).rem_euclid(7) as usize],
        day,
        months[(month - 1) as usize],
        year,
        (secs / 3600) % 24,
        (secs / 60) % 60,
        secs % 60
    )
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

fn wired(status: StatusCode, content_type: &'static str, body: String) -> Response {
    let mut headers = HeaderMap::new();
    let _ = headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    let _ = headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if let Ok(value) = HeaderValue::from_str(&expires()) {
        let _ = headers.insert(EXPIRES, value);
    }
    (status, headers, body).into_response()
}

/// aria2@1.37.0 serves an unknown RPC path with cache-control and expires but
/// no content-type (golden `json-unknown-path`).
fn not_found() -> Response {
    let mut headers = HeaderMap::new();
    let _ = headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if let Ok(value) = HeaderValue::from_str(&expires()) {
        let _ = headers.insert(EXPIRES, value);
    }
    (StatusCode::NOT_FOUND, headers, String::new()).into_response()
}

fn json_reply(status: StatusCode, body: Value, callback: Option<&str>) -> Response {
    let text = serde_json::to_string(&body).unwrap_or_else(|_| "{}".to_owned());
    // aria2's JSON encoder escapes '/' (src/json.cc encodeString), including
    // in URIs and paths; serde_json does not.
    let text = text.replace('/', "\\/");
    let text = match callback {
        Some(name) => format!("{name}({text})"),
        None => text,
    };
    let content_type = if callback.is_some() {
        "text/javascript"
    } else {
        "application/json-rpc"
    };
    wired(status, content_type, text)
}

fn json_envelope(id: Value, value: Value, error: bool) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("id".to_owned(), id);
    map.insert("jsonrpc".to_owned(), Value::String("2.0".to_owned()));
    if error {
        map.insert("error".to_owned(), value);
    } else {
        map.insert("result".to_owned(), value);
    }
    Value::Object(map)
}

fn error_envelope(id: Value, code: i64, message: &str) -> Value {
    json_envelope(id, json!({ "code": code, "message": message }), true)
}

fn transport_error(id: Value, code: i64, message: &str, status: StatusCode) -> Response {
    json_reply(status, error_envelope(id, code, message), None)
}

async fn json_post(State(state): State<AppState>, body: Bytes) -> Response {
    let text = String::from_utf8_lossy(&body);
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Array(batch)) => {
            let mut replies = Vec::with_capacity(batch.len());
            for request in &batch {
                if let Value::Object(_) = request {
                    replies.push(evaluate(&state, request).await.1);
                }
            }
            json_reply(StatusCode::OK, Value::Array(replies), None)
        }
        Ok(request) => process(&state, request, None).await,
        // aria2@1.37.0 src/HttpServerBodyCommand.cc:275-281; the default
        // status arm at :127 maps -32700 to 500.
        Err(_) => transport_error(
            Value::Null,
            -32700,
            "Parse error.",
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    }
}

async fn json_get(State(state): State<AppState>, RawQuery(query): RawQuery) -> Response {
    let mut method = None;
    let mut id = None;
    let mut params = None;
    let mut callback = None;
    for pair in query.unwrap_or_default().split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        match key {
            "method" => method = Some(percent_decode(value)),
            "id" => id = Some(percent_decode(value)),
            "jsoncallback" => callback = Some(percent_decode(value)),
            "params" => {
                let decoded = percent_decode(value);
                params =
                    decode_base64(&decoded).and_then(|bytes| serde_json::from_slice(&bytes).ok());
            }
            _ => {}
        }
    }
    // aria2@1.37.0 src/json.cc:141-144: without method and id, params itself
    // is a batch request.
    if method.is_none() && id.is_none() {
        if let Some(Value::Array(batch)) = &params {
            let mut replies = Vec::with_capacity(batch.len());
            for request in batch {
                if let Value::Object(_) = request {
                    replies.push(evaluate(&state, request).await.1);
                }
            }
            return json_reply(StatusCode::OK, Value::Array(replies), callback.as_deref());
        }
        return transport_error(
            Value::Null,
            -32600,
            "Invalid Request.",
            StatusCode::BAD_REQUEST,
        );
    }
    let mut request = serde_json::Map::new();
    if let Some(method) = method {
        request.insert("method".to_owned(), Value::String(method));
    }
    if let Some(id) = id {
        request.insert("id".to_owned(), Value::String(id));
    }
    if let Some(params) = params {
        request.insert("params".to_owned(), params);
    }
    process(&state, Value::Object(request), callback.as_deref()).await
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&text[i + 1..i + 3], 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut acc = 0u32;
    let mut bits = 0u32;
    for byte in text.bytes() {
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(digit);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Validate transport, authorize, dispatch, then wrap the result or the
/// method-level error (aria2@1.37.0 src/rpc_helper.cc:80-105 and
/// src/RpcMethod.cc:61-104).
async fn evaluate(state: &AppState, request: &Value) -> (StatusCode, Value) {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            error_envelope(id, -32600, "Invalid Request."),
        );
    };
    if request.get("id").is_none() {
        return (
            StatusCode::BAD_REQUEST,
            error_envelope(Value::Null, -32600, "Invalid Request."),
        );
    }
    let mut params = match request.get("params") {
        None => Vec::new(),
        Some(Value::Array(values)) => values.clone(),
        // Named params are explicitly unsupported in aria2 1.37.0.
        Some(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                error_envelope(id, -32602, "Invalid params."),
            );
        }
    };
    let first = params.first().and_then(Value::as_str).map(str::to_owned);
    let authorized = match first {
        Some(first) if first.starts_with("token:") => {
            params.remove(0);
            let token = &first["token:".len()..];
            state.secret.as_deref().is_none_or(|secret| secret == token)
        }
        _ => state.secret.is_none(),
    };
    if !authorized {
        return (
            StatusCode::BAD_REQUEST,
            error_envelope(id, 1, "Unauthorized"),
        );
    }
    match execute(state, method, params).await {
        Ok(result) => (StatusCode::OK, json_envelope(id, result, false)),
        Err(message) => (StatusCode::BAD_REQUEST, error_envelope(id, 1, &message)),
    }
}

async fn process(state: &AppState, request: Value, callback: Option<&str>) -> Response {
    let (status, body) = evaluate(state, &request).await;
    json_reply(status, body, callback)
}

fn new_gid(state: &Mutex<RpcState>) -> String {
    let mut state = state.lock().expect("RPC state poisoned");
    state.serial += 1;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .to_be_bytes();
    let mut hasher = Sha1::new();
    hasher.update(nanos);
    hasher.update(state.serial.to_be_bytes());
    hasher.update(std::process::id().to_be_bytes());
    let digest = hasher.finalize();
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Output path aria2 would use for a URI in `dir` (EQUIVALENCE E9).
/// Uses the engine's `util::applyDir` join so RPC path and disk path cannot drift.
fn output_path(uri: &str, dir: &str, out: Option<&str>) -> String {
    if let Some(out) = out {
        return engine::join_dir(dir, out);
    }
    let tail = uri.split(['?', '#']).next().unwrap_or(uri);
    match tail.rsplit('/').next() {
        Some(name) if !name.is_empty() => engine::join_dir(dir, name),
        _ => dir.to_owned(),
    }
}

/// kind -> (errorCode, errorMessage) from aria2@1.37.0 src/error_code.h and
/// src/message.h:147/173; CLI fallback semantics never reach this map.
fn aria2_error(kind: &str) -> (String, String) {
    let (code, message) = match kind {
        "connect" => (
            "1",
            "Failed to establish connection, cause: Connection refused".to_owned(),
        ),
        "http-401" => ("24", "Authorization failed.".to_owned()),
        "http-404" => ("3", "Resource not found".to_owned()),
        // src/HttpConnection.cc:156 and DownloadCommand.cc:234: a short body
        // is DL_RETRY_EX(EX_GOT_EOF) with no explicit code, so it inherits
        // UNKNOWN_ERROR. Its RPC wire message is "No URI available."; the CLI
        // layer keeps "Got EOF from the server." (engine.rs).
        "eof" => ("1", "No URI available.".to_owned()),
        other if other.starts_with("http-") => {
            let status = &other["http-".len()..];
            // src/HttpSkipResponseCommand.cc:223-236: 502/503/504 are
            // HTTP_SERVICE_UNAVAILABLE, other non-2xx are HTTP_PROTOCOL_ERROR.
            let code = if matches!(status, "502" | "503" | "504") {
                "29"
            } else {
                "22"
            };
            (
                code,
                format!("The response status is not successful. status={status}"),
            )
        }
        // aria2@1.37.0 src/error_code.h:1 UNKNOWN_ERROR. Internal kind names
        // are never wire values (E15).
        _ => ("1", "Unknown error.".to_owned()),
    };
    (code.to_owned(), message)
}

fn aria2_error_message(kind: &str) -> String {
    aria2_error(kind).1
}

/// aria2's stopped result set: complete, error and removed (not paused).
fn is_terminal(status: &str) -> bool {
    matches!(status, "complete" | "error" | "removed")
}

/// aria2's waiting set includes paused downloads (RpcMethodImpl.cc).
fn is_waiting(status: &str) -> bool {
    matches!(status, "waiting" | "paused")
}

fn status_of(download: &Download) -> Value {
    let mut status = serde_json::Map::new();
    let mut fields: Vec<(&str, String)> = vec![
        ("completedLength", download.completed_length.to_string()),
        ("connections", "0".to_owned()),
        ("dir", download.dir.clone()),
        ("downloadSpeed", "0".to_owned()),
        ("gid", download.gid.clone()),
        ("numPieces", download.num_pieces.to_string()),
        ("pieceLength", download.piece_length.to_string()),
        ("status", download.status.clone()),
        ("totalLength", download.total_length.to_string()),
        ("uploadLength", "0".to_owned()),
        ("uploadSpeed", "0".to_owned()),
    ];
    // EQUIVALENCE E14: errorCode/errorMessage appear only after the download
    // stopped; bitfield only for a completed download.
    if is_terminal(&download.status) {
        fields.push(("errorCode", download.error_code.clone()));
        fields.push(("errorMessage", download.error_message.clone()));
    }
    if matches!(download.status.as_str(), "complete" | "error") && !download.bitfield.is_empty() {
        fields.push(("bitfield", download.bitfield.clone()));
    }
    for (key, value) in fields {
        status.insert(key.to_owned(), Value::String(value));
    }
    let mut file = serde_json::Map::new();
    let uri = download.uri.clone();
    let path = if download.out.is_some()
        || download.status == "complete"
        || (download.status == "error" && !download.path.is_empty())
    {
        download.path.clone()
    } else {
        String::new()
    };
    file.insert(
        "completedLength".to_owned(),
        Value::String(download.completed_length.to_string()),
    );
    file.insert("index".to_owned(), Value::String("1".to_owned()));
    file.insert(
        "length".to_owned(),
        Value::String(download.total_length.to_string()),
    );
    file.insert("path".to_owned(), Value::String(path));
    file.insert("selected".to_owned(), Value::String("true".to_owned()));
    // aria2@1.37.0 RpcMethodImpl.cc files[].uris: "used" marks a URI already
    // tried, "waiting" one still queued; an active URI appears in both once
    // tried but not yet terminal.
    let all: Vec<String> = if download.uris.is_empty() {
        vec![uri.clone()]
    } else {
        download.uris.clone()
    };
    let len = all.len();
    let tried = download.tried.min(len);
    let used_end = match download.succeeded {
        Some(index) if download.status == "complete" => (index + 1).clamp(1, len),
        _ => tried,
    };
    let mut entries = Vec::with_capacity(len + 1);
    for entry in all.iter().take(used_end) {
        entries.push(json!({ "status": "used", "uri": entry }));
    }
    if download.status != "error" {
        let wait_start = match download.status.as_str() {
            "complete" => download.succeeded.map_or(used_end, |index| index),
            "paused" => 0,
            _ => tried,
        };
        for entry in all.iter().skip(wait_start.min(len)) {
            entries.push(json!({ "status": "waiting", "uri": entry }));
        }
    }
    let uris = Value::Array(entries);
    file.insert("uris".to_owned(), uris);
    status.insert("files".to_owned(), Value::Array(vec![Value::Object(file)]));
    Value::Object(status)
}

/// aria2 percent-encodes non-ASCII bytes when a URI enters the download
/// queue; the wire request and tellStatus both carry the encoded form.
fn normalize_uri(uri: &str) -> String {
    let mut out = String::with_capacity(uri.len());
    for byte in uri.bytes() {
        if (0x21..=0x7e).contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Starts one fetch task for a download. The stop flag belongs to this task
/// alone: pause stops it without touching the partial file, while a new
/// generation is the only task allowed to publish a result.
fn spawn_fetch(
    state: &AppState,
    gid: String,
    uris: Vec<String>,
    dir: String,
    out: Option<String>,
    ca: Option<String>,
    resume: bool,
    generation: u64,
) {
    let stop = Arc::new(AtomicBool::new(false));
    let task_stop = Arc::clone(&stop);
    {
        let mut inner = state.inner.lock().expect("RPC state poisoned");
        let stale = match inner.downloads.iter_mut().find(|d| d.gid == gid) {
            Some(download)
                if download.generation == generation
                    && matches!(download.status.as_str(), "active" | "waiting") =>
            {
                download.active_stop = Some(Arc::clone(&stop));
                false
            }
            _ => true,
        };
        if stale {
            // A pause landed between the caller's unlock and this task's
            // first lock: never let the stale task write to disk.
            stop.store(true, Ordering::SeqCst);
        }
    }
    let inner = Arc::clone(&state.inner);
    tokio::spawn(async move {
        let fetch_stop = Arc::clone(&task_stop);
        let result = tokio::task::spawn_blocking(move || {
            let mut last_failure = None;
            let mut tried = 0usize;
            for (index, uri) in uris.iter().enumerate() {
                if fetch_stop.load(Ordering::SeqCst) {
                    break;
                }
                tried = index + 1;
                match engine::rpc_fetch(
                    uri,
                    &dir,
                    ca.as_deref(),
                    engine::FetchOptions {
                        out: out.clone(),
                        resume,
                        stop: Some(Arc::clone(&fetch_stop)),
                        ..Default::default()
                    },
                ) {
                    Some(Ok(fetched)) => return Some((tried, Some(index), Ok(fetched))),
                    Some(Err(failure)) => last_failure = Some(failure),
                    None => {}
                }
            }
            last_failure.map(|failure| (tried, None, Err(failure)))
        })
        .await
        .ok()
        .flatten();
        if task_stop.load(Ordering::SeqCst) {
            return;
        }
        let mut state = inner.lock().expect("RPC state poisoned");
        let Some(download) = state.downloads.iter_mut().find(|d| d.gid == gid) else {
            return;
        };
        if download.generation != generation
            || !download
                .active_stop
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &task_stop))
        {
            return;
        }
        let counted = !is_terminal(&download.status);
        download.active_stop = None;
        match result {
            Some((tried, succeeded, Ok(fetched))) => {
                download.tried = tried;
                download.succeeded = succeeded;
                download.status = "complete".to_owned();
                download.path = fetched.path;
                download.total_length = fetched.total_length;
                download.completed_length = fetched.total_length;
                download.piece_length = fetched.piece_length;
                download.num_pieces = fetched.num_pieces;
                download.bitfield = fetched.bitfield;
            }
            Some((tried, _, Err(failure))) => {
                download.tried = tried;
                download.succeeded = None;
                let (code, message) = aria2_error(&failure.kind);
                download.status = "error".to_owned();
                download.error_code = code;
                download.error_message = message;
                // With `out`, aria2 reports the planned path even when the
                // server rejects the request before any file is created;
                // without it, only a real partial file has a path (E14).
                if !failure.path.is_empty() {
                    download.path = failure.path;
                } else if download.out.is_none() {
                    download.path.clear();
                }
                download.total_length = failure.total_length;
                download.completed_length = failure.completed_length;
                download.piece_length = failure.piece_length;
                download.num_pieces = failure.num_pieces;
                download.bitfield = failure.bitfield;
            }
            None => {
                download.status = "error".to_owned();
                download.error_code = "1".to_owned();
                download.error_message = "URI is not provided.".to_owned();
                download.path = String::new();
            }
        }
        if counted {
            state.stopped_total += 1;
        }
    });
}
async fn execute(state: &AppState, method: &str, params: Vec<Value>) -> Result<Value, String> {
    match method {
        "system.listMethods" => Ok(json!(METHODS)),
        "system.listNotifications" => Ok(json!(NOTIFICATIONS)),
        "aria2.getVersion" => Ok(json!({ "enabledFeatures": FEATURES, "version": VERSION })),
        "aria2.getGlobalStat" => {
            let inner = state.inner.lock().expect("RPC state poisoned");
            let count = |status: &str| {
                inner
                    .downloads
                    .iter()
                    .filter(|download| download.status == status)
                    .count()
                    .to_string()
            };
            let stopped = inner
                .downloads
                .iter()
                .filter(|download| is_terminal(&download.status))
                .count()
                .to_string();
            let waiting = inner
                .downloads
                .iter()
                .filter(|download| is_waiting(&download.status))
                .count()
                .to_string();
            Ok(json!({
                "downloadSpeed": "0",
                "numActive": count("active"),
                "numStopped": stopped.clone(),
                "numStoppedTotal": inner.stopped_total.to_string(),
                "numWaiting": waiting,
                "uploadSpeed": "0"
            }))
        }
        "aria2.addUri" => {
            let Some(Value::Array(raw_uris)) = params.first() else {
                return Err("URI is not provided.".to_owned());
            };
            let uris: Vec<String> = raw_uris
                .iter()
                .filter_map(Value::as_str)
                .map(normalize_uri)
                .collect();
            let Some(first) = uris.first() else {
                return Err("URI is not provided.".to_owned());
            };
            // aria2@1.37.0 src/RpcMethodImpl.cc:228-258: the second argument
            // is an options dict; `dir` overrides the server default.
            let dir = params
                .get(1)
                .and_then(Value::as_object)
                .and_then(|options| options.get("dir"))
                .and_then(Value::as_str)
                .unwrap_or(&state.dir)
                .to_owned();
            let out = params
                .get(1)
                .and_then(Value::as_object)
                .and_then(|options| options.get("out"))
                .and_then(Value::as_str)
                // aria2@1.37.0 src/Option.cc:94-102 treats "" as blank, and
                // src/download_helper.cc:139-141 ignores a blank PREF_OUT.
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            let gid = new_gid(&state.inner);
            let output = output_path(first, &dir, out.as_deref());
            let pending = Download {
                gid: gid.clone(),
                status: "active".to_owned(),
                uri: first.clone(),
                uris: uris.clone(),
                tried: 0,
                succeeded: None,
                dir: dir.clone(),
                path: output,
                out: out.clone(),
                total_length: 0,
                completed_length: 0,
                piece_length: 1 << 20,
                num_pieces: 0,
                bitfield: String::new(),
                error_code: "0".to_owned(),
                error_message: String::new(),
                cancel: Arc::new(AtomicBool::new(false)),
                active_stop: None,
                generation: 0,
            };
            state
                .inner
                .lock()
                .expect("RPC state poisoned")
                .downloads
                .push(pending);
            // addUri returns immediately: clients must be able to observe the
            // active state while the download runs (E14/E15).
            let ca = state.ca.clone();
            spawn_fetch(state, gid.clone(), uris, dir, out, ca, false, 0);
            Ok(Value::String(gid))
        }
        "aria2.tellStatus" => {
            let Some(gid) = params.first().and_then(Value::as_str) else {
                return Err("GID is not provided.".to_owned());
            };
            let inner = state.inner.lock().expect("RPC state poisoned");
            match inner.downloads.iter().find(|download| download.gid == gid) {
                Some(download) => Ok(status_of(download)),
                None => Err(format!("GID {gid} is not found")),
            }
        }
        "aria2.tellActive" | "aria2.tellWaiting" | "aria2.tellStopped" => {
            let inner = state.inner.lock().expect("RPC state poisoned");
            Ok(Value::Array(
                inner
                    .downloads
                    .iter()
                    .filter(|download| match method {
                        "aria2.tellActive" => download.status == "active",
                        "aria2.tellWaiting" => is_waiting(&download.status),
                        _ => is_terminal(&download.status),
                    })
                    .map(status_of)
                    .collect(),
            ))
        }
        "aria2.getFiles" => {
            let Some(gid) = params.first().and_then(Value::as_str) else {
                return Err("GID is not provided.".to_owned());
            };
            let inner = state.inner.lock().expect("RPC state poisoned");
            match inner.downloads.iter().find(|download| download.gid == gid) {
                Some(download) => Ok(status_of(download)
                    .get("files")
                    .cloned()
                    .unwrap_or(Value::Null)),
                None => Err(format!("GID {gid} is not found")),
            }
        }
        "aria2.getUris" => {
            let Some(gid) = params.first().and_then(Value::as_str) else {
                return Err("GID is not provided.".to_owned());
            };
            let inner = state.inner.lock().expect("RPC state poisoned");
            if inner.downloads.iter().any(|download| download.gid == gid) {
                Err(format!("No URI data is available for GID#{gid}"))
            } else {
                Err(format!("GID {gid} is not found"))
            }
        }
        "aria2.getServers" | "aria2.getPeers" => Ok(json!([])),
        "aria2.getOption" | "aria2.getGlobalOption" => Ok(json!({})),
        "aria2.getSessionInfo" => Ok(json!({ "sessionId": new_gid(&state.inner) })),
        "aria2.saveSession" => Ok(Value::String("OK".to_owned())),
        "system.multicall" => {
            let Value::Array(calls) = params.first().unwrap_or(&Value::Null) else {
                return Err("Invalid params.".to_owned());
            };
            let mut replies = Vec::with_capacity(calls.len());
            for call in calls {
                let Some(name) = call.get("methodName").and_then(Value::as_str) else {
                    replies.push(json!({ "faultCode": 1, "faultString": "Invalid Request." }));
                    continue;
                };
                let nested = call
                    .get("params")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                match Box::pin(execute(state, name, nested)).await {
                    Ok(value) => replies.push(Value::Array(vec![value])),
                    Err(message) => replies.push(json!({ "faultCode": 1, "faultString": message })),
                }
            }
            Ok(Value::Array(replies))
        }
        "aria2.remove"
        | "aria2.forceRemove"
        | "aria2.pause"
        | "aria2.forcePause"
        | "aria2.unpause"
        | "aria2.removeDownloadResult" => {
            let Some(gid) = params.first().and_then(Value::as_str) else {
                return Err("GID is not provided.".to_owned());
            };
            let mut restart = None;
            {
                let mut inner = state.inner.lock().expect("RPC state poisoned");
                let Some(position) = inner
                    .downloads
                    .iter()
                    .position(|download| download.gid == gid)
                else {
                    return Err(format!("GID {gid} is not found"));
                };
                match method {
                    "aria2.remove" | "aria2.forceRemove" => {
                        let download = &mut inner.downloads[position];
                        let counted = !is_terminal(&download.status);
                        download.cancel.store(true, Ordering::SeqCst);
                        if let Some(stop) = download.active_stop.take() {
                            stop.store(true, Ordering::SeqCst);
                        }
                        download.generation += 1;
                        download.status = "removed".to_owned();
                        download.error_code = "31".to_owned(); // src/error_code.h:77
                        download.error_message = String::new();
                        if counted {
                            inner.stopped_total += 1;
                        }
                    }
                    "aria2.removeDownloadResult" => {
                        let download = &mut inner.downloads[position];
                        download.cancel.store(true, Ordering::SeqCst);
                        if let Some(stop) = download.active_stop.take() {
                            stop.store(true, Ordering::SeqCst);
                        }
                        inner.downloads.remove(position);
                    }
                    "aria2.unpause" => {
                        let download = &mut inner.downloads[position];
                        if download.status != "paused" {
                            return Err(format!("GID#{gid} cannot be unpaused now"));
                        }
                        download.generation += 1;
                        download.status = "waiting".to_owned();
                        restart = Some((
                            download.gid.clone(),
                            download.uris.clone(),
                            download.dir.clone(),
                            download.out.clone(),
                            download.generation,
                        ));
                    }
                    _ => {
                        let download = &mut inner.downloads[position];
                        if !matches!(download.status.as_str(), "active" | "waiting") {
                            return Err(format!("GID#{gid} cannot be paused now"));
                        }
                        if let Some(stop) = download.active_stop.take() {
                            stop.store(true, Ordering::SeqCst);
                        }
                        download.generation += 1;
                        download.status = "paused".to_owned();
                        if download.completed_length == 0 {
                            download.completed_length = std::fs::metadata(&download.path)
                                .map(|meta| meta.len())
                                .unwrap_or(0);
                        }
                    }
                }
            }
            if let Some((gid, uris, dir, out, generation)) = restart {
                spawn_fetch(
                    state,
                    gid.clone(),
                    uris,
                    dir,
                    out,
                    state.ca.clone(),
                    true,
                    generation,
                );
            }
            Ok(Value::String(gid.to_owned()))
        }
        "aria2.pauseAll"
        | "aria2.forcePauseAll"
        | "aria2.unpauseAll"
        | "aria2.purgeDownloadResult" => {
            let mut restarts = Vec::new();
            {
                let mut inner = state.inner.lock().expect("RPC state poisoned");
                if method == "aria2.purgeDownloadResult" {
                    // aria2@1.37.0 RpcMethodImpl.cc: purge clears every
                    // stopped result (complete, error and removed).
                    inner.downloads.retain(|download| !is_terminal(&download.status));
                } else if method == "aria2.unpauseAll" {
                    for download in &mut inner.downloads {
                        if download.status == "paused" {
                            download.generation += 1;
                            download.status = "waiting".to_owned();
                            restarts.push((
                                download.gid.clone(),
                                download.uris.clone(),
                                download.dir.clone(),
                                download.out.clone(),
                                download.generation,
                            ));
                        }
                    }
                } else {
                    for download in &mut inner.downloads {
                        if is_terminal(&download.status) || download.status == "paused" {
                            continue;
                        }
                        if let Some(stop) = download.active_stop.take() {
                            stop.store(true, Ordering::SeqCst);
                        }
                        download.generation += 1;
                        download.status = "paused".to_owned();
                    }
                }
            }
            for (gid, uris, dir, out, generation) in restarts {
                spawn_fetch(
                    state,
                    gid,
                    uris,
                    dir,
                    out,
                    state.ca.clone(),
                    true,
                    generation,
                );
            }
            Ok(Value::String("OK".to_owned()))
        }
        "aria2.changePosition"
        | "aria2.changeUri"
        | "aria2.changeOption"
        | "aria2.changeGlobalOption" => Ok(Value::String("OK".to_owned())),
        "aria2.shutdown" | "aria2.forceShutdown" => Ok(Value::String("OK".to_owned())),
        _ => Err(format!("No such method: {method}")),
    }
}

// --- XML-RPC dialect (aria2@1.37.0 src/RpcResponse.cc:52-122) ---

#[derive(Debug)]
struct XmlNode {
    name: String,
    text: String,
    children: Vec<XmlNode>,
}

impl XmlNode {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            text: String::new(),
            children: Vec::new(),
        }
    }

    fn child(&self, name: &str) -> Option<&XmlNode> {
        self.children.iter().find(|child| child.name == name)
    }
}

/// XML character references must reach RPC parameters unchanged (EQUIVALENCE
/// E18 / aria2方言). quick-xml 0.42 reports `&amp;` as `Event::GeneralRef`.
fn decode_xml_entity(name: &str) -> String {
    match name {
        "amp" | "#38" | "#x26" | "#X26" => "&".to_owned(),
        "lt" | "#60" | "#x3c" | "#X3C" => "<".to_owned(),
        "gt" | "#62" | "#x3e" | "#X3E" => ">".to_owned(),
        "quot" | "#34" | "#x22" | "#X22" => "\"".to_owned(),
        "apos" | "#39" | "#x27" | "#X27" => "'".to_owned(),
        other if other.starts_with('#') => {
            let (radix, digits) = match other
                .strip_prefix("#x")
                .or_else(|| other.strip_prefix("#X"))
            {
                Some(rest) => (16, rest),
                None => (10, &other[1..]),
            };
            u32::from_str_radix(digits, radix)
                .ok()
                .and_then(char::from_u32)
                .map_or_else(|| format!("&{other};"), |ch| ch.to_string())
        }
        other => format!("&{other};"),
    }
}

fn parse_xml(text: &str) -> Option<XmlNode> {
    let mut reader = Reader::from_str(text);
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut root = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(name)) => stack.push(XmlNode::new(name.name().as_ref())),
            Ok(Event::Empty(name)) => {
                let node = XmlNode::new(name.name().as_ref());
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                }
            }
            Ok(Event::Text(text)) => {
                if let Some(node) = stack.last_mut() {
                    node.text.push_str(text.as_ref());
                }
            }
            Ok(Event::GeneralRef(entity)) => {
                let decoded = decode_xml_entity(entity.as_ref());
                if let Some(node) = stack.last_mut() {
                    node.text.push_str(&decoded);
                }
            }
            Ok(Event::CData(text)) => {
                if let Some(node) = stack.last_mut() {
                    node.text.push_str(text.as_ref());
                }
            }
            Ok(Event::End(_)) => {
                let node = stack.pop()?;
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                } else {
                    root = Some(node);
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => return None,
            _ => {}
        }
    }
    root
}

fn xml_value(node: &XmlNode) -> Value {
    match node.name.as_str() {
        "int" | "i4" => node
            .text
            .trim()
            .parse::<i64>()
            .map_or(Value::Null, Value::from),
        "array" => Value::Array(
            node.child("data")
                .map(|data| {
                    data.children
                        .iter()
                        .filter(|child| child.name == "value")
                        .map(|child| child.children.first().map_or(Value::Null, xml_value))
                        .collect()
                })
                .unwrap_or_default(),
        ),
        "struct" => Value::Object(
            node.children
                .iter()
                .filter(|child| child.name == "member")
                .filter_map(|member| {
                    let name = member.child("name")?.text.clone();
                    let value = member
                        .child("value")?
                        .children
                        .first()
                        .map_or(Value::Null, xml_value);
                    Some((name, value))
                })
                .collect(),
        ),
        _ => Value::String(node.text.clone()),
    }
}

fn xml_request_params(call: &XmlNode) -> Vec<Value> {
    call.child("params")
        .map(|params| {
            params
                .children
                .iter()
                .filter(|child| child.name == "param")
                .filter_map(|param| param.child("value")?.children.first().map(xml_value))
                .collect()
        })
        .unwrap_or_default()
}

fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&#39;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn write_xml_value(out: &mut String, value: &Value) {
    match value {
        Value::String(text) => {
            out.push_str("<value><string>");
            out.push_str(&escape_xml(text));
            out.push_str("</string></value>");
        }
        Value::Number(number) => {
            out.push_str("<value><int>");
            out.push_str(&number.to_string());
            out.push_str("</int></value>");
        }
        Value::Array(items) => {
            out.push_str("<value><array><data>");
            for item in items {
                write_xml_value(out, item);
            }
            out.push_str("</data></array></value>");
        }
        Value::Object(members) => {
            out.push_str("<value><struct>");
            for (name, value) in members {
                out.push_str("<member><name>");
                out.push_str(&escape_xml(name));
                out.push_str("</name>");
                write_xml_value(out, value);
                out.push_str("</member>");
            }
            out.push_str("</struct></value>");
        }
        Value::Bool(_) | Value::Null => {}
    }
}

fn xml_response(result: Result<Value, String>) -> String {
    let mut out = String::from("<?xml version=\"1.0\"?><methodResponse>");
    match result {
        Ok(value) => {
            out.push_str("<params><param>");
            write_xml_value(&mut out, &value);
            out.push_str("</param></params>");
        }
        Err(message) => {
            out.push_str("<fault><value><struct><member><name>faultCode</name><value><int>1</int></value></member><member><name>faultString</name><value><string>");
            out.push_str(&escape_xml(&message));
            out.push_str("</string></value></member></struct></value></fault>");
        }
    }
    out.push_str("</methodResponse>");
    out
}

async fn xml_post(State(state): State<AppState>, body: Bytes) -> Response {
    let text = String::from_utf8_lossy(&body);
    let Some(call) = parse_xml(&text) else {
        // aria2@1.37.0 src/HttpServerBodyCommand.cc:233-239: malformed XML is
        // a bare 400 with no body.
        return wired(StatusCode::BAD_REQUEST, "text/xml", String::new());
    };
    let Some(method) = call.child("methodName").map(|node| node.text.as_str()) else {
        return wired(StatusCode::BAD_REQUEST, "text/xml", String::new());
    };
    let mut params = xml_request_params(&call);
    let first = params.first().and_then(Value::as_str).map(str::to_owned);
    let authorized = match first {
        Some(first) if first.starts_with("token:") => {
            params.remove(0);
            let token = &first["token:".len()..];
            state.secret.as_deref().is_none_or(|secret| secret == token)
        }
        _ => state.secret.is_none(),
    };
    let answer = if !authorized {
        Err("Unauthorized".to_owned())
    } else {
        execute(&state, method, params).await
    };
    wired(StatusCode::OK, "text/xml", xml_response(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eq_e17_method_and_notification_sets() {
        assert_eq!(METHODS.len(), 36);
        assert_eq!(NOTIFICATIONS.len(), 6);
        assert_eq!(METHODS[0], "aria2.addUri");
        assert_eq!(METHODS[35], "system.listNotifications");
    }

    #[test]
    fn eq_e16_xml_fault_shape() {
        let body = xml_response(Err("Unauthorized".to_owned()));
        assert_eq!(
            body,
            "<?xml version=\"1.0\"?><methodResponse><fault><value><struct><member><name>faultCode</name><value><int>1</int></value></member><member><name>faultString</name><value><string>Unauthorized</string></value></member></struct></value></fault></methodResponse>"
        );
    }

    #[test]
    fn xml_parsing_keeps_aria2_scalar_types() {
        let body = "<?xml version=\"1.0\"?><methodCall><methodName>aria2.addUri</methodName><params><param><value><string>token:x</string></value></param><param><value><array><data><value><string>http://127.0.0.1:18080/1kib.bin</string></value></data></array></value></param></params></methodCall>";
        let call = parse_xml(body).expect("call parses");
        assert_eq!(
            call.child("methodName").map(|node| node.text.as_str()),
            Some("aria2.addUri")
        );
        let params = xml_request_params(&call);
        assert_eq!(params.len(), 2);
        assert_eq!(params[1][0], json!("http://127.0.0.1:18080/1kib.bin"));
    }

    #[test]
    fn eq_e13_gid_is_16_lowercase_hex() {
        let state = Mutex::new(RpcState::default());
        let gid = new_gid(&state);
        assert_eq!(gid.len(), 16);
        assert!(
            gid.bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        );
    }

    #[test]
    fn e18_get_query_params_are_base64_decoded() {
        assert_eq!(percent_decode("aria2.getGlobalStat"), "aria2.getGlobalStat");
        let bytes = decode_base64("WyJ0b2tlbjpsb2NhbC1ycGMtdGVzdC1vbmx5Il0=").expect("base64");
        assert_eq!(bytes, br#"["token:local-rpc-test-only"]"#);
    }

    #[test]
    fn e18_xml_character_references_reach_parameters() {
        let body = "<?xml version=\"1.0\"?><methodCall><methodName>aria2.addUri</methodName><params><param><value><string>http://127.0.0.1:18080/1kib.bin?a=1&amp;b=2&lt;3</string></value></param></params></methodCall>";
        let call = parse_xml(body).expect("call parses");
        let params = xml_request_params(&call);
        assert_eq!(
            params[0],
            json!("http://127.0.0.1:18080/1kib.bin?a=1&b=2<3")
        );
    }

    #[test]
    fn e14_error_status_has_no_bitfield_and_keeps_options_dir() {
        let download = Download {
            gid: "0123456789abcdef".to_owned(),
            status: "error".to_owned(),
            uri: "http://127.0.0.1:18099/nope.bin".to_owned(),
            uris: vec!["http://127.0.0.1:18099/nope.bin".to_owned()],
            tried: 1,
            succeeded: None,
            path: String::new(),
            dir: "/tmp/aria2-dir".to_owned(),
            out: None,
            total_length: 0,
            completed_length: 0,
            piece_length: 1 << 20,
            num_pieces: 0,
            bitfield: String::new(),
            error_code: "1".to_owned(),
            error_message: aria2_error_message("connect"),
            cancel: Arc::new(AtomicBool::new(false)),
            active_stop: None,
            generation: 0,
        };
        let status = status_of(&download);
        assert!(status.get("bitfield").is_none());
        assert_eq!(status["dir"], json!("/tmp/aria2-dir"));
        assert_eq!(
            status["errorMessage"],
            json!("Failed to establish connection, cause: Connection refused")
        );
        assert_eq!(status["files"][0]["path"], json!(""));
    }

    #[test]
    fn e18_xml_hex_references_decode_with_radix_16() {
        assert_eq!(decode_xml_entity("#x41"), "A");
        assert_eq!(decode_xml_entity("#xE9"), "é");
        assert_eq!(decode_xml_entity("#65"), "A");
    }

    #[test]
    fn e15_http_404_maps_to_aria2_error_code_3() {
        assert_eq!(
            aria2_error("http-404"),
            ("3".to_owned(), "Resource not found".to_owned())
        );
    }

    #[test]
    fn e14_active_status_has_no_stopped_keys() {
        let download = Download {
            gid: "0123456789abcdef".to_owned(),
            status: "active".to_owned(),
            uri: "http://127.0.0.1:18080/1kib.bin".to_owned(),
            uris: vec!["http://127.0.0.1:18080/1kib.bin".to_owned()],
            tried: 1,
            succeeded: None,
            path: "downloads/1kib.bin".to_owned(),
            dir: "downloads".to_owned(),
            out: None,
            total_length: 0,
            completed_length: 0,
            piece_length: 1 << 20,
            num_pieces: 0,
            bitfield: String::new(),
            error_code: "0".to_owned(),
            error_message: String::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            active_stop: None,
            generation: 0,
        };
        let status = status_of(&download);
        assert!(status.get("errorCode").is_none());
        assert!(status.get("errorMessage").is_none());
        assert_eq!(status["files"][0]["path"], json!(""));
        assert_eq!(status["files"][0]["uris"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn uri_non_ascii_is_percent_encoded_for_the_wire() {
        assert_eq!(
            normalize_uri("http://127.0.0.1:18080/1kib.bin?x=Ay=é"),
            "http://127.0.0.1:18080/1kib.bin?x=Ay=%C3%A9"
        );
    }

    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    fn temp_dir(label: &str) -> String {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "aria2-rpc-test-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("temp dir");
        path.to_string_lossy().into_owned()
    }

    fn http_wire(status: &str, content_length: usize, extra: &str, body: &[u8]) -> Vec<u8> {
        let mut out =
            format!("HTTP/1.1 {status}\r\nContent-Length: {content_length}\r\n{extra}\r\n")
                .into_bytes();
        out.extend_from_slice(body);
        out
    }

    /// Loopback-only fixture with one request per connection. Response bytes
    /// are supplied by the test, so no production code sees a fixture name.
    fn spawn_http<F>(handler: F) -> u16
    where
        F: Fn(String) -> Vec<u8> + Send + 'static,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback listener");
        let port = listener.local_addr().expect("addr").port();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut head = [0u8; 4096];
                let read = stream.read(&mut head).unwrap_or(0);
                let request = String::from_utf8_lossy(&head[..read]).into_owned();
                let response = handler(request);
                let _ = stream.write_all(&response);
            }
        });
        port
    }

    fn state(dir: String) -> AppState {
        AppState {
            inner: Arc::new(Mutex::new(RpcState::default())),
            secret: None,
            dir,
            ca: None,
        }
    }

    async fn add_uri(state: &AppState, uri: String) -> String {
        execute(state, "aria2.addUri", vec![json!([uri])])
            .await
            .expect("addUri")
            .as_str()
            .expect("gid")
            .to_owned()
    }

    async fn wait_for_status(state: &AppState, gid: &str, wanted: &str) -> Value {
        for _ in 0..200 {
            let status = execute(state, "aria2.tellStatus", vec![json!(gid)])
                .await
                .expect("tellStatus");
            if status["status"] == json!(wanted) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("download {gid} never reached {wanted}");
    }

    fn fixture_download(gid: &str, status: &str) -> Download {
        Download {
            gid: gid.to_owned(),
            status: status.to_owned(),
            uri: "http://127.0.0.1:18080/1kib.bin".to_owned(),
            uris: vec!["http://127.0.0.1:18080/1kib.bin".to_owned()],
            tried: 1,
            succeeded: None,
            path: String::new(),
            dir: "downloads".to_owned(),
            out: None,
            total_length: 1024,
            completed_length: 0,
            piece_length: 1 << 20,
            num_pieces: 1,
            bitfield: String::new(),
            error_code: "0".to_owned(),
            error_message: String::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            active_stop: None,
            generation: 0,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_then_unpause_resumes_and_keeps_partial_file() {
        let dir = temp_dir("pause");
        let full: Vec<u8> = (0..1024u16).map(|n| n as u8).collect();
        let output = format!("{dir}/1kib.bin");
        let control = format!("{output}.aria2");
        // A half-downloaded file plus its control file: pause must preserve
        // both; only remove is allowed to delete them.
        std::fs::write(&output, &full[..512]).expect("partial file");
        std::fs::write(&control, b"control").expect("control file");
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let full_for_server = full.clone();
        let port = spawn_http(move |request| {
            if request.starts_with("HEAD ") {
                return http_wire("200 OK", 1024, "", &[]);
            }
            let range_start = request
                .lines()
                .find(|line| line.to_ascii_lowercase().starts_with("range:"))
                .and_then(|line| line.split_once('='))
                .and_then(|(_, spec)| spec.split_once('-'))
                .and_then(|(start, _)| start.trim().parse::<usize>().ok());
            if let Some(start) = range_start {
                let body = &full_for_server[start..];
                return http_wire(
                    "206 Partial Content",
                    body.len(),
                    &format!("Content-Range: bytes {start}-1023/1024\r\n"),
                    body,
                );
            }
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            http_wire("200 OK", 1024, "", &full_for_server)
        });
        let state = state(dir.clone());
        let gid = add_uri(&state, format!("http://127.0.0.1:{port}/1kib.bin")).await;
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first request started");
        execute(&state, "aria2.pause", vec![json!(gid)])
            .await
            .expect("pause");
        let paused = execute(&state, "aria2.tellStatus", vec![json!(gid)])
            .await
            .expect("tellStatus");
        assert_eq!(paused["status"], json!("paused"));
        let cancelled = state.inner.lock().expect("state").downloads[0]
            .cancel
            .load(Ordering::SeqCst);
        assert!(!cancelled, "pause must not use remove's cancel path");
        release_tx.send(()).expect("release");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(std::fs::read(&output).expect("partial kept").len(), 512);
        assert!(std::fs::metadata(&control).is_ok(), "control file kept");
        execute(&state, "aria2.unpause", vec![json!(gid)])
            .await
            .expect("unpause");
        let done = wait_for_status(&state, &gid, "complete").await;
        assert_eq!(done["completedLength"], json!("1024"));
        assert_eq!(std::fs::read(&output).expect("completed file"), full);
        assert!(
            std::fs::metadata(&control).is_err(),
            "control file removed on completion"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_status_errors_use_aria2_codes_and_one_used_uri() {
        for (status, code, message) in [
            (401u16, "24", "Authorization failed."),
            (
                403,
                "22",
                "The response status is not successful. status=403",
            ),
            (
                500,
                "22",
                "The response status is not successful. status=500",
            ),
            (
                502,
                "29",
                "The response status is not successful. status=502",
            ),
            (
                503,
                "29",
                "The response status is not successful. status=503",
            ),
            (
                504,
                "29",
                "The response status is not successful. status=504",
            ),
        ] {
            let dir = temp_dir("status");
            let port = spawn_http(move |_| {
                let reason = match status {
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    _ => "Internal Server Error",
                };
                http_wire(&format!("{status} {reason}"), 0, "", &[])
            });
            let state = state(dir.clone());
            let gid = add_uri(&state, format!("http://127.0.0.1:{port}/{status}")).await;
            let failed = wait_for_status(&state, &gid, "error").await;
            assert_eq!(failed["errorCode"], json!(code), "status {status}");
            assert_eq!(failed["errorMessage"], json!(message), "status {status}");
            let uris = failed["files"][0]["uris"].as_array().expect("uris");
            assert_eq!(uris.len(), 1, "status {status}");
            assert_eq!(uris[0]["status"], json!("used"));
            std::fs::remove_dir_all(&dir).ok();
        }
    }

    #[tokio::test]
    async fn waiting_set_includes_paused_and_stopped_total_counts_terminal_only() {
        let mut inner = RpcState::default();
        for (gid, status) in [
            ("a", "waiting"),
            ("b", "paused"),
            ("c", "active"),
            ("d", "complete"),
            ("e", "error"),
        ] {
            inner.downloads.push(fixture_download(gid, status));
        }
        inner.stopped_total = 2;
        let state = AppState {
            inner: Arc::new(Mutex::new(inner)),
            secret: None,
            dir: "downloads".to_owned(),
            ca: None,
        };
        let waiting = execute(&state, "aria2.tellWaiting", vec![])
            .await
            .expect("tellWaiting");
        let gids: Vec<&str> = waiting
            .as_array()
            .expect("array")
            .iter()
            .map(|entry| entry["gid"].as_str().expect("gid"))
            .collect();
        assert_eq!(gids, vec!["a", "b"]);
        let stat = execute(&state, "aria2.getGlobalStat", vec![])
            .await
            .expect("stat");
        assert_eq!(stat["numWaiting"], json!("2"));
        assert_eq!(stat["numStopped"], json!("2"));
        assert_eq!(stat["numStoppedTotal"], json!("2"));
    }

    #[test]
    fn failed_download_backfills_every_tried_uri() {
        let mut download = fixture_download("gid", "error");
        download.uris = vec![
            "http://127.0.0.1:18080/status/403".to_owned(),
            "http://127.0.0.1:18080/status/500".to_owned(),
        ];
        download.tried = 2;
        let status = status_of(&download);
        assert_eq!(
            status["files"][0]["uris"],
            json!([
                { "status": "used", "uri": "http://127.0.0.1:18080/status/403" },
                { "status": "used", "uri": "http://127.0.0.1:18080/status/500" }
            ])
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn truncated_source_reports_total_bitfield_path_and_error_code() {
        let dir = temp_dir("trunc");
        let port = spawn_http(|_| http_wire("200 OK", 1024 * 1024, "", &vec![0x5a; 1000]));
        let state = state(dir.clone());
        let gid = add_uri(
            &state,
            format!("http://127.0.0.1:{port}/trunc/1mib.bin/1000"),
        )
        .await;
        let failed = wait_for_status(&state, &gid, "error").await;
        assert_eq!(failed["totalLength"], json!("1048576"));
        assert_eq!(failed["numPieces"], json!("1"));
        assert_eq!(failed["bitfield"], json!("00"));
        assert_eq!(failed["files"][0]["path"], json!(format!("{dir}/1000")));
        assert_eq!(failed["errorCode"], json!("1"));
        assert_eq!(failed["errorMessage"], json!("No URI available."));
        assert_eq!(failed["completedLength"], json!("0"));
        assert_eq!(failed["files"][0]["completedLength"], json!("0"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stopped_total_is_cumulative_after_remove_download_result() {
        let dir = temp_dir("stopped-total");
        let port = spawn_http(|_| http_wire("404 Not Found", 0, "", &[]));
        let state = state(dir.clone());
        let gid = add_uri(&state, format!("http://127.0.0.1:{port}/nope")).await;
        wait_for_status(&state, &gid, "error").await;
        let stat = execute(&state, "aria2.getGlobalStat", vec![])
            .await
            .expect("stat");
        assert_eq!(stat["numStopped"], json!("1"));
        assert_eq!(stat["numStoppedTotal"], json!("1"));
        execute(&state, "aria2.removeDownloadResult", vec![json!(gid)])
            .await
            .expect("removeDownloadResult");
        let stat = execute(&state, "aria2.getGlobalStat", vec![])
            .await
            .expect("stat after removal");
        assert_eq!(stat["numStopped"], json!("0"));
        assert_eq!(
            stat["numStoppedTotal"],
            json!("1"),
            "stopped total is session cumulative (RequestGroupMan.cc:920)"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn control_methods_reject_terminal_gids() {
        let inner = {
            let mut inner = RpcState::default();
            inner.downloads.push(fixture_download("done", "complete"));
            inner
        };
        let state = AppState {
            inner: Arc::new(Mutex::new(inner)),
            secret: None,
            dir: "downloads".to_owned(),
            ca: None,
        };
        let error = execute(&state, "aria2.unpause", vec![json!("done")])
            .await
            .expect_err("unpause of a completed GID must fail");
        assert_eq!(error, "GID#done cannot be unpaused now");
        let error = execute(&state, "aria2.pause", vec![json!("done")])
            .await
            .expect_err("pause of a completed GID must fail");
        assert_eq!(error, "GID#done cannot be paused now");
        let status = execute(&state, "aria2.tellStatus", vec![json!("done")])
            .await
            .expect("tellStatus");
        assert_eq!(status["status"], json!("complete"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn out_option_derives_file_name_on_disk_and_in_status() {
        let dir = temp_dir("out-complete");
        let port = spawn_http(|_| http_wire("200 OK", 1024, "", &vec![0x41; 1024]));
        let state = state(dir.clone());
        let gid = execute(
            &state,
            "aria2.addUri",
            vec![
                json!([format!("http://127.0.0.1:{port}/1kib.bin")]),
                json!({ "out": "t.bin" }),
            ],
        )
        .await
        .expect("addUri")
        .as_str()
        .expect("gid")
        .to_owned();
        let done = wait_for_status(&state, &gid, "complete").await;
        assert_eq!(done["files"][0]["path"], json!(format!("{dir}/t.bin")));
        assert_eq!(
            std::fs::read(format!("{dir}/t.bin"))
                .expect("out file")
                .len(),
            1024
        );
        assert!(
            std::fs::metadata(format!("{dir}/1kib.bin")).is_err(),
            "URI tail must not be used when out is set"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn out_option_derives_path_for_http_status_errors_without_a_file() {
        let dir = temp_dir("out-403");
        let port = spawn_http(|_| http_wire("403 Forbidden", 0, "", &[]));
        let state = state(dir.clone());
        let gid = execute(
            &state,
            "aria2.addUri",
            vec![
                json!([format!("http://127.0.0.1:{port}/403")]),
                json!({ "out": "t.bin" }),
            ],
        )
        .await
        .expect("addUri")
        .as_str()
        .expect("gid")
        .to_owned();
        let failed = wait_for_status(&state, &gid, "error").await;
        assert_eq!(failed["files"][0]["path"], json!(format!("{dir}/t.bin")));
        assert_eq!(failed["errorCode"], json!("22"));
        assert_eq!(std::fs::read_dir(&dir).expect("dir").count(), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn out_option_derives_path_for_truncated_downloads() {
        let dir = temp_dir("out-trunc");
        let port = spawn_http(|_| http_wire("200 OK", 1024 * 1024, "", &vec![0x5a; 1000]));
        let state = state(dir.clone());
        let gid = execute(
            &state,
            "aria2.addUri",
            vec![
                json!([format!("http://127.0.0.1:{port}/trunc")]),
                json!({ "out": "t.bin" }),
            ],
        )
        .await
        .expect("addUri")
        .as_str()
        .expect("gid")
        .to_owned();
        let failed = wait_for_status(&state, &gid, "error").await;
        assert_eq!(failed["files"][0]["path"], json!(format!("{dir}/t.bin")));
        assert!(std::fs::metadata(format!("{dir}/t.bin")).is_ok());
        assert!(std::fs::metadata(format!("{dir}/t.bin.aria2")).is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn out_option_sets_status_path_while_active() {
        let dir = temp_dir("out-active");
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let port = spawn_http(move |request| {
            if request.starts_with("HEAD ") {
                return http_wire("200 OK", 1024, "", &[]);
            }
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            http_wire("200 OK", 1024, "", &vec![0x41; 1024])
        });
        let state = state(dir.clone());
        let gid = execute(
            &state,
            "aria2.addUri",
            vec![
                json!([format!("http://127.0.0.1:{port}/1kib.bin")]),
                json!({ "out": "t.bin" }),
            ],
        )
        .await
        .expect("addUri")
        .as_str()
        .expect("gid")
        .to_owned();
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("request started");
        let active = execute(&state, "aria2.tellStatus", vec![json!(gid)])
            .await
            .expect("tellStatus");
        assert_eq!(active["status"], json!("active"));
        assert_eq!(active["files"][0]["path"], json!(format!("{dir}/t.bin")));
        release_tx.send(()).expect("release");
        wait_for_status(&state, &gid, "complete").await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn output_path_matches_aria2_dir_join() {
        assert_eq!(
            output_path("http://127.0.0.1/1kib.bin", "", Some("t.bin")),
            "./t.bin"
        );
        assert_eq!(
            output_path("http://127.0.0.1/1kib.bin", "downloads/", Some("t.bin")),
            "downloads//t.bin"
        );
        assert_eq!(
            output_path("http://127.0.0.1/1kib.bin", "", None),
            "./1kib.bin"
        );
        assert_eq!(
            output_path("http://127.0.0.1/1kib.bin", "/", Some("t.bin")),
            "/t.bin"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blank_out_option_falls_back_to_uri_tail() {
        let dir = temp_dir("blank-out");
        let port = spawn_http(|_| http_wire("200 OK", 1024, "", &vec![0x41; 1024]));
        let state = state(dir.clone());
        let gid = execute(
            &state,
            "aria2.addUri",
            vec![
                json!([format!("http://127.0.0.1:{port}/1kib.bin")]),
                json!({ "out": "", "dir": dir }),
            ],
        )
        .await
        .expect("addUri")
        .as_str()
        .expect("gid")
        .to_owned();
        let done = wait_for_status(&state, &gid, "complete").await;
        assert_eq!(done["files"][0]["path"], json!(format!("{dir}/1kib.bin")));
        assert!(std::fs::metadata(format!("{dir}/1kib.bin")).is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn out_option_overrides_uri_without_a_tail() {
        let dir = temp_dir("out-empty-tail");
        let port = spawn_http(|_| http_wire("200 OK", 1024, "", &vec![0x41; 1024]));
        let state = state(dir.clone());
        let gid = execute(
            &state,
            "aria2.addUri",
            vec![
                json!([format!("http://127.0.0.1:{port}/")]),
                json!({ "out": "t.bin" }),
            ],
        )
        .await
        .expect("addUri")
        .as_str()
        .expect("gid")
        .to_owned();
        let done = wait_for_status(&state, &gid, "complete").await;
        assert_eq!(done["files"][0]["path"], json!(format!("{dir}/t.bin")));
        assert!(std::fs::metadata(format!("{dir}/t.bin")).is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }
}
