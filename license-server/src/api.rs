//! HTTP API the Haul app talks to.

use crate::{keys, store::{self, Activation, Store}, token};
use axum::{
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use ed25519_dalek::SigningKey;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// How long a license token is good for before the app should check back (revocation).
pub const REFRESH_SECS: i64 = 30 * 24 * 3600;
/// After this many failed activations in a day, a device must wait.
const DEVICE_FAILS_PER_DAY: i64 = 20;
/// Failed activations per hour, across everyone, that point to a guessing attack.
const ALARM_FAILS_PER_HOUR: i64 = 500;

pub struct App {
    pub store: Store,
    pub signer: SigningKey,
    pub pepper: Vec<u8>,
    /// Proxies in front of the server that each append to X-Forwarded-For (0: none, use the socket address).
    pub proxy_hops: usize,
    pub(crate) limiter: Limiter,
}

impl App {
    pub fn new(store: Store, signer: SigningKey, pepper: Vec<u8>, proxy_hops: usize) -> Self {
        App { store, signer, pepper, proxy_hops, limiter: Limiter::default() }
    }
}

/// Sliding-window limit per (route, IP), in memory: right for a single server.
/// With several servers behind a load balancer, move this to Redis.
#[derive(Default)]
pub(crate) struct Limiter {
    hits: Mutex<HashMap<(&'static str, IpAddr), VecDeque<Instant>>>,
}

impl Limiter {
    /// Err(seconds to wait) when the caller is over `max` calls per `window`.
    pub(crate) fn check(&self, route: &'static str, ip: IpAddr, max: usize, window: Duration) -> Result<(), u64> {
        let now = Instant::now();
        let mut hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        if hits.len() > 50_000 {
            hits.retain(|_, q| q.back().is_some_and(|t| now.duration_since(*t) < Duration::from_secs(3600)));
        }
        let q = hits.entry((route, ip)).or_default();
        while q.front().is_some_and(|t| now.duration_since(*t) >= window) {
            q.pop_front();
        }
        if q.len() >= max {
            let wait = window.saturating_sub(now.duration_since(*q.front().unwrap()));
            return Err(wait.as_secs().max(1));
        }
        q.push_back(now);
        Ok(())
    }
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/v1/trial/start", post(trial_start))
        .route("/v1/activate", post(activate))
        .route("/v1/refresh", post(refresh))
        .route("/v1/deactivate", post(deactivate))
        .route("/v1/key-request", post(key_request))
        .merge(crate::admin::router())
        .layer(DefaultBodyLimit::max(8192))
        .with_state(app)
}

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}
fn fail(status: StatusCode, error: &str) -> Response {
    reply(status, json!({"ok": false, "error": error}))
}
fn too_many(wait: u64) -> Response {
    let mut r = fail(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    r.headers_mut().insert(header::RETRY_AFTER, wait.into());
    r
}

/// The caller's address. Behind proxies (TRUST_PROXY=1) it is the X-Forwarded-For entry
/// the outermost trusted proxy added: with N proxies, the Nth from the right
/// (TRUST_PROXY_HOPS, default 1). Entries further left are client-supplied and ignored.
pub(crate) fn client_ip(app: &App, peer: SocketAddr, h: &HeaderMap) -> IpAddr {
    if app.proxy_hops > 0 {
        if let Some(ip) = h
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').nth(app.proxy_hops - 1))
            .and_then(|v| v.trim().parse().ok())
        {
            return ip;
        }
    }
    peer.ip()
}

/// IPs go in the audit log only as a hash salted per day, so the log can show
/// "many tries from one place today" without keeping addresses.
pub(crate) fn ip_hash(app: &App, ip: IpAddr) -> String {
    let day = store::now() / 86400;
    let mut h = Sha256::new();
    h.update(&app.pepper);
    h.update(day.to_le_bytes());
    h.update(ip.to_string().as_bytes());
    hex::encode(&h.finalize()[..12])
}

fn valid_device(d: &str) -> bool {
    d.len() == 64 && d.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Extracts and validates the client app version from the JSON payload or `User-Agent: Haul/<ver>`.
pub(crate) fn clean_app_ver(explicit: Option<&str>, h: &HeaderMap) -> Option<String> {
    let from_ua = || {
        let ua = h.get(header::USER_AGENT)?.to_str().ok()?;
        let rest = ua.strip_prefix("Haul/").or_else(|| ua.strip_prefix("haul/"))?;
        Some(rest.split_whitespace().next().unwrap_or(""))
    };
    let raw = explicit.map(str::trim).filter(|s| !s.is_empty()).or_else(from_ua)?.trim();
    if raw.is_empty() || raw.len() > 32 {
        return None;
    }
    raw.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
        .then(|| raw.to_string())
}

/// `expires`: end of a 1-year license (None: lifetime). The app checks in again by then,
/// so a renewal reaches it; once it has passed, the app locks until the server says otherwise.
fn license_token(app: &App, lid: &str, device: &str, plan: &str, expires: Option<i64>) -> String {
    let n = store::now();
    let mut refresh_after = n + REFRESH_SECS;
    if let Some(e) = expires.filter(|&e| e > n) {
        refresh_after = refresh_after.min(e);
    }
    token::sign(
        &app.signer,
        &json!({"v": 1, "typ": "license", "lid": lid, "dev": device, "plan": plan, "expires": expires, "iat": n, "refresh_after": refresh_after}),
    )
}

#[derive(Deserialize)]
struct TrialReq {
    device_hash: String,
    first_run: Option<i64>,
    #[serde(default)]
    app_ver: Option<String>,
}

async fn trial_start(State(app): State<Arc<App>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Json(r): Json<TrialReq>) -> Response {
    let ip = client_ip(&app, peer, &h);
    if let Err(w) = app.limiter.check("trial", ip, 10, Duration::from_secs(60)) {
        return too_many(w);
    }
    if !valid_device(&r.device_hash) {
        return fail(StatusCode::BAD_REQUEST, "bad_request");
    }
    let ver = clean_app_ver(r.app_ver.as_deref(), &h);
    match app.store.trial(&r.device_hash, r.first_run, ver.as_deref()).await {
        Ok((started, expires)) => {
            let t = token::sign(
                &app.signer,
                &json!({"v": 1, "typ": "trial", "dev": r.device_hash, "started": started, "expires": expires, "iat": store::now()}),
            );
            reply(StatusCode::OK, json!({"ok": true, "token": t}))
        }
        Err(e) => {
            eprintln!("trial: {e:#}");
            fail(StatusCode::INTERNAL_SERVER_ERROR, "server_error")
        }
    }
}

#[derive(Deserialize)]
struct ActivateReq {
    key: String,
    device_hash: String,
    #[serde(default)]
    app_ver: Option<String>,
}

async fn activate(State(app): State<Arc<App>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Json(r): Json<ActivateReq>) -> Response {
    let ip = client_ip(&app, peer, &h);
    let iph = ip_hash(&app, ip);
    if let Err(w) = app.limiter.check("activate", ip, 5, Duration::from_secs(60)) {
        app.store.audit("rate_limited", None, Some(&r.device_hash).filter(|d| valid_device(d)).map(|s| s.as_str()), &iph).await;
        return too_many(w);
    }
    if !valid_device(&r.device_hash) || r.key.len() > 100 {
        return fail(StatusCode::BAD_REQUEST, "bad_request");
    }
    let n = store::now();
    if app.store.device_fails(&r.device_hash, n - 86400).await >= DEVICE_FAILS_PER_DAY {
        return too_many(3600);
    }
    let Some(norm) = keys::normalize(&r.key) else {
        app.store.audit("activate_fail", None, Some(&r.device_hash), &iph).await;
        return fail(StatusCode::BAD_REQUEST, "invalid");
    };
    let hash = keys::hash(&app.pepper, &norm);
    let ver = clean_app_ver(r.app_ver.as_deref(), &h);
    let outcome = match app.store.activate(&hash, &r.device_hash, ver.as_deref()).await {
        Ok(o) => o,
        Err(e) => {
            eprintln!("activate: {e:#}");
            return fail(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
        }
    };
    match outcome {
        (Activation::Ok { lid, plan, expires }, key_id) => {
            app.store.audit("activate_ok", key_id, Some(&r.device_hash), &iph).await;
            reply(StatusCode::OK, json!({"ok": true, "token": license_token(&app, &lid, &r.device_hash, &plan, expires)}))
        }
        (Activation::Expired, key_id) => {
            app.store.audit("activate_expired", key_id, Some(&r.device_hash), &iph).await;
            fail(StatusCode::FORBIDDEN, "expired")
        }
        (Activation::AlreadyUsed, key_id) => {
            app.store.audit("activate_in_use", key_id, Some(&r.device_hash), &iph).await;
            fail(StatusCode::CONFLICT, "already_used")
        }
        (Activation::Invalid, key_id) => {
            app.store.audit("activate_fail", key_id, Some(&r.device_hash), &iph).await;
            let fails = app.store.all_fails(n - 3600).await;
            if fails >= ALARM_FAILS_PER_HOUR && fails % 100 == 0 {
                eprintln!("ALERT: {fails} failed activations in the last hour, possible key guessing");
            }
            fail(StatusCode::BAD_REQUEST, "invalid")
        }
    }
}

/// Open key requests from one PC in a day before it has to wait.
const REQUESTS_PER_DEVICE_DAY: i64 = 5;

#[derive(Deserialize)]
struct KeyReq {
    email: String,
    payment: String,
    trx_id: String,
    sender: Option<String>,
    note: Option<String>,
    device_hash: Option<String>,
}

/// A plain address check: one @, a dot in the domain, no spaces or quotes.
fn valid_email(e: &str) -> bool {
    let Some((user, domain)) = e.split_once('@') else { return false };
    e.len() <= 120
        && !user.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && e.chars().all(|c| c.is_ascii_graphic() && !matches!(c, '"' | '<' | '>' | ',' | ';' | '\\' | '(' | ')'))
}

/// A buyer paid and sends their email and transaction id; the seller sees it in the admin panel
/// and emails the key. Nothing here makes a key.
async fn key_request(State(app): State<Arc<App>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Json(r): Json<KeyReq>) -> Response {
    let ip = client_ip(&app, peer, &h);
    if let Err(w) = app.limiter.check("key_request", ip, 5, Duration::from_secs(600)) {
        return too_many(w);
    }
    let email = r.email.trim().to_lowercase();
    let trx = r.trx_id.trim().to_uppercase();
    let payment = r.payment.trim().to_lowercase();
    let sender = r.sender.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let note = r.note.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(300).collect::<String>());
    let device = r.device_hash.filter(|d| valid_device(d));
    if !valid_email(&email) {
        return fail(StatusCode::BAD_REQUEST, "bad_email");
    }
    if !(4..=40).contains(&trx.len()) || !trx.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return fail(StatusCode::BAD_REQUEST, "bad_trx");
    }
    if !matches!(payment.as_str(), "bkash" | "nagad" | "rocket" | "other") {
        return fail(StatusCode::BAD_REQUEST, "bad_request");
    }
    if sender.as_ref().is_some_and(|s| s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit() || b == b'+' || b == b' ' || b == b'-')) {
        return fail(StatusCode::BAD_REQUEST, "bad_sender");
    }
    if let Some(d) = &device {
        if app.store.requests_from(d, store::now() - 86400).await >= REQUESTS_PER_DEVICE_DAY {
            return too_many(3600);
        }
    }
    if app.store.trx_seen(&trx).await {
        return fail(StatusCode::CONFLICT, "trx_used");
    }
    let req = store::NewRequest { email, payment, trx_id: trx, sender, note, device_hash: device.clone() };
    match app.store.add_request(&req).await {
        Ok(id) => {
            app.store.audit("key_request", None, device.as_deref(), &ip_hash(&app, ip)).await;
            reply(StatusCode::OK, json!({"ok": true, "id": id}))
        }
        Err(e) => {
            eprintln!("key_request: {e:#}");
            fail(StatusCode::INTERNAL_SERVER_ERROR, "server_error")
        }
    }
}

#[derive(Deserialize)]
struct TokenReq {
    token: String,
    #[serde(default)]
    app_ver: Option<String>,
}

/// The license the token names, if the token is one this server signed.
fn read_license(app: &App, t: &str) -> Option<(String, String)> {
    let p = token::verify(&app.signer.verifying_key(), t)?;
    if p["typ"] != "license" {
        return None;
    }
    Some((p["lid"].as_str()?.to_string(), p["dev"].as_str()?.to_string()))
}

async fn refresh(State(app): State<Arc<App>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Json(r): Json<TokenReq>) -> Response {
    let ip = client_ip(&app, peer, &h);
    if let Err(w) = app.limiter.check("refresh", ip, 30, Duration::from_secs(60)) {
        return too_many(w);
    }
    let Some((lid, dev)) = read_license(&app, &r.token) else { return fail(StatusCode::BAD_REQUEST, "bad_token") };
    let ver = clean_app_ver(r.app_ver.as_deref(), &h);
    match app.store.refresh(&lid, &dev, ver.as_deref()).await {
        Ok(Some((plan, expires))) => {
            app.store.audit("refresh_ok", Store::key_id_of(&lid), Some(&dev), &ip_hash(&app, ip)).await;
            reply(StatusCode::OK, json!({"ok": true, "token": license_token(&app, &lid, &dev, &plan, expires)}))
        }
        Ok(None) => {
            app.store.audit("refresh_revoked", Store::key_id_of(&lid), Some(&dev), &ip_hash(&app, ip)).await;
            fail(StatusCode::FORBIDDEN, "revoked")
        }
        Err(e) => {
            eprintln!("refresh: {e:#}");
            fail(StatusCode::INTERNAL_SERVER_ERROR, "server_error")
        }
    }
}

async fn deactivate(State(app): State<Arc<App>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Json(r): Json<TokenReq>) -> Response {
    let ip = client_ip(&app, peer, &h);
    if let Err(w) = app.limiter.check("deactivate", ip, 5, Duration::from_secs(60)) {
        return too_many(w);
    }
    let Some((lid, dev)) = read_license(&app, &r.token) else { return fail(StatusCode::BAD_REQUEST, "bad_token") };
    match app.store.deactivate(&lid, &dev).await {
        Ok(_) => {
            app.store.audit("deactivate", Store::key_id_of(&lid), Some(&dev), &ip_hash(&app, ip)).await;
            reply(StatusCode::OK, json!({"ok": true}))
        }
        Err(e) => {
            eprintln!("deactivate: {e:#}");
            fail(StatusCode::INTERNAL_SERVER_ERROR, "server_error")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn clean_app_ver_handles_payload_and_user_agent() {
        let mut h = HeaderMap::new();
        h.insert(header::USER_AGENT, HeaderValue::from_static("Haul/0.1.0"));
        assert_eq!(clean_app_ver(Some("0.2.1-beta.1"), &h).as_deref(), Some("0.2.1-beta.1"));
        assert_eq!(clean_app_ver(None, &h).as_deref(), Some("0.1.0"));
        assert_eq!(clean_app_ver(Some("   "), &h).as_deref(), Some("0.1.0"));
        assert_eq!(clean_app_ver(Some("<script>"), &HeaderMap::new()), None);
        assert_eq!(clean_app_ver(Some(&"1".repeat(40)), &HeaderMap::new()), None);
    }
}
