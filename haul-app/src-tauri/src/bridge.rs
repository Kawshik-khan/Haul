//! The browser bridge. IDM's extension talks to a fixed port anyone on the PC can use.
//! Haul listens on 127.0.0.1 only, accepts calls only from browser extensions (never from web
//! pages), and every call must carry the pairing token shown in Haul's settings.

use crate::engine::Engine;
use axum::{
    extract::State,
    http::{HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
#[cfg(desktop)]
use tauri::Manager;

pub const DEFAULT_PORT: i64 = 47321;

pub fn new_token() -> String {
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct BrowserAdd {
    pub url: String,
    pub filename: Option<String>,
    pub referrer: Option<String>,
    pub cookies: Option<String>,
    pub user_agent: Option<String>,
    pub page_title: Option<String>,
    pub kind: Option<String>,
    pub size: Option<i64>,
    /// a quality picked from the button on a video
    #[serde(default)]
    pub format_id: Option<String>,
    #[serde(default)]
    pub quality: Option<String>,
    /// How the browser asked for it, when it was not a plain GET: "POST" and the body in base64
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    /// the browser's own request headers, for links that need more than cookies and a referrer
    #[serde(default)]
    pub headers: Option<std::collections::HashMap<String, String>>,
    /// browser-sniffed YouTube stream URLs & player metadata for zero-yt-dlp fast-path
    #[serde(default)]
    pub sniffed: Option<crate::youtube::SniffedYouTube>,
}

fn allowed_origin(h: &HeaderMap) -> Result<Option<String>, ()> {
    match h.get("origin").and_then(|v| v.to_str().ok()) {
        None => Ok(None),
        Some(o) if o.starts_with("chrome-extension://") || o.starts_with("moz-extension://") || o.starts_with("extension://") => {
            Ok(Some(o.to_string()))
        }
        Some(_) => Err(()), // a web page: never
    }
}

fn with_cors(mut r: Response, origin: Option<String>) -> Response {
    if let Some(o) = origin.and_then(|o| HeaderValue::from_str(&o).ok()) {
        let h = r.headers_mut();
        h.insert("access-control-allow-origin", o);
        h.insert("access-control-allow-headers", HeaderValue::from_static("content-type, x-haul-token"));
        h.insert("access-control-allow-methods", HeaderValue::from_static("GET, POST, OPTIONS"));
        h.insert("vary", HeaderValue::from_static("origin"));
    }
    r
}

fn check(eng: &Engine, h: &HeaderMap) -> Result<Option<String>, Response> {
    let origin = allowed_origin(h).map_err(|_| (StatusCode::FORBIDDEN, "web pages can't use Haul").into_response())?;
    let want = eng.db.setting("token").unwrap_or_default();
    let got = h.get("x-haul-token").and_then(|v| v.to_str().ok()).unwrap_or("");
    let same = want.len() == got.len() && want.bytes().zip(got.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0;
    if want.is_empty() || !same {
        return Err(with_cors((StatusCode::UNAUTHORIZED, Json(serde_json::json!({"ok": false, "error": "not paired"}))).into_response(), origin));
    }
    Ok(origin)
}

async fn preflight(h: HeaderMap) -> Response {
    match allowed_origin(&h) {
        Ok(o) => with_cors(StatusCode::NO_CONTENT.into_response(), o),
        Err(_) => StatusCode::FORBIDDEN.into_response(),
    }
}

async fn ping(State(eng): State<Arc<Engine>>, h: HeaderMap) -> Response {
    match check(&eng, &h) {
        Ok(o) => with_cors(Json(serde_json::json!({"ok": true, "app": "Haul", "version": env!("CARGO_PKG_VERSION")})).into_response(), o),
        Err(r) => r,
    }
}

async fn add(State(eng): State<Arc<Engine>>, h: HeaderMap, Json(req): Json<BrowserAdd>) -> Response {
    let origin = match check(&eng, &h) {
        Ok(o) => o,
        Err(r) => return r,
    };
    if !(req.url.starts_with("http://") || req.url.starts_with("https://") || req.url.starts_with("magnet:")) {
        return with_cors((StatusCode::BAD_REQUEST, Json(serde_json::json!({"ok": false, "error": "bad link"}))).into_response(), origin);
    }
    if !eng.license.unlocked() {
        // the main window shows the activation screen
        show_window(&eng);
        return with_cors((StatusCode::FORBIDDEN, Json(serde_json::json!({"ok": false, "error": "locked"}))).into_response(), origin);
    }
    // Its own download window, as IDM does, not the main window.
    crate::open_save_window(&eng.app, req);
    with_cors(Json(serde_json::json!({"ok": true})).into_response(), origin)
}

#[allow(dead_code)]
fn show_window(eng: &Engine) {
    #[cfg(desktop)]
    if let Some(w) = eng.app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    #[cfg(mobile)]
    {
        let _ = eng;
    }
}

/// What the popup shows: unfinished downloads first, then the latest finished ones.
async fn list(State(eng): State<Arc<Engine>>, h: HeaderMap) -> Response {
    let origin = match check(&eng, &h) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let all = eng.db.list().unwrap_or_default();
    let live = eng.live.lock().unwrap().clone();
    let rank = |s: &str| match s { "running" => 0, "queued" => 1, "paused" => 2, "error" => 3, _ => 4 };
    let mut items: Vec<_> = all.iter().collect();
    items.sort_by_key(|d| (rank(&d.status), -d.created_at));
    let mut total = 0.0;
    let out: Vec<_> = items
        .iter()
        .take(8)
        .map(|d| {
            let (got, size, speed) = match (d.status.as_str(), live.get(&d.id)) {
                ("running", Some(&(g, s, sp))) => (g, s.or(d.size), sp),
                _ => (d.downloaded, d.size, 0.0),
            };
            total += speed;
            serde_json::json!({
                "id": d.id, "name": d.file_name, "status": d.status, "kind": d.kind,
                "downloaded": if d.status == "done" { size.unwrap_or(got) } else { got },
                "size": size, "speed": speed, "error": d.error,
            })
        })
        .collect();
    let running = all.iter().filter(|d| d.status == "running").count();
    let s = |k: &str, def: &str| eng.db.setting(k).unwrap_or_else(|| def.to_string());
    with_cors(
        Json(serde_json::json!({
            "ok": true, "downloads": out, "running": running, "speed": total,
            "ride": s("ride", "boat"), "trail": s("trail", "scene"),
        }))
        .into_response(),
        origin,
    )
}

#[derive(Deserialize)]
struct Control {
    action: String,
    id: Option<i64>,
}

async fn control(State(eng): State<Arc<Engine>>, h: HeaderMap, Json(c): Json<Control>) -> Response {
    let origin = match check(&eng, &h) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let r = match (c.action.as_str(), c.id) {
        ("pause", Some(id)) => eng.pause(id),
        ("resume", Some(id)) => eng.resume(id),
        ("show", _) => {
            show_window(&eng);
            Ok(())
        }
        ("get-yt-dlp", _) => {
            let e2 = eng.clone();
            tokio::spawn(async move {
                let _ = crate::video::install(&e2, "yt-dlp").await;
            });
            Ok(())
        }
        _ => Err(anyhow::anyhow!("unknown action")),
    };
    let body = match r {
        Ok(()) => serde_json::json!({"ok": true}),
        Err(e) => serde_json::json!({"ok": false, "error": e.to_string()}),
    };
    with_cors(Json(body).into_response(), origin)
}

#[derive(Deserialize)]
struct FormatsReq {
    url: String,
    /// the page the video plays on: some video servers only answer when it's sent
    referrer: Option<String>,
    #[serde(default)]
    cookies: Option<String>,
    #[serde(default)]
    user_agent: Option<String>,
    #[serde(default)]
    sniffed: Option<crate::youtube::SniffedYouTube>,
}

/// The qualities on a video page, for the button the extension puts on videos.
async fn formats(State(eng): State<Arc<Engine>>, h: HeaderMap, Json(r): Json<FormatsReq>) -> Response {
    let origin = match check(&eng, &h) {
        Ok(o) => o,
        Err(r) => return r,
    };
    if !r.url.starts_with("http") {
        return with_cors(Json(serde_json::json!({"ok": false, "error": "bad link"})).into_response(), origin);
    }
    let body = match crate::video::probe_with_context(
        &eng,
        &r.url,
        r.referrer.as_deref(),
        r.cookies.as_deref(),
        r.user_agent.as_deref(),
        r.sniffed.as_ref(),
    )
    .await
    {
        Ok(v) => serde_json::json!({"ok": true, "video": v}),
        Err(e) => {
            let msg = format!("{e:#}");
            if msg.contains("NEED_YTDLP") {
                serde_json::json!({"ok": false, "need": "yt-dlp", "error": "Haul needs yt-dlp to read videos"})
            } else {
                serde_json::json!({"ok": false, "error": msg})
            }
        }
    };
    with_cors(Json(body).into_response(), origin)
}

pub async fn serve(eng: Arc<Engine>) {
    let port = eng.setting_i64("bridge_port", DEFAULT_PORT) as u16;
    let app = Router::new()
        .route("/v1/ping", get(ping).options(preflight))
        .route("/v1/add", post(add).options(preflight))
        .route("/v1/list", get(list).options(preflight))
        .route("/v1/formats", post(formats).options(preflight))
        .route("/v1/control", post(control).options(preflight))
        .method_not_allowed_fallback(|m: Method| async move { (StatusCode::METHOD_NOT_ALLOWED, m.to_string()) })
        .with_state(eng.clone());
    match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
        Ok(l) => {
            let _ = axum::serve(l, app).await;
        }
        Err(e) => {
            let _ = eng.db.set_setting("bridge_error", &format!("Port {port} is busy: {e}"));
        }
    }
}
