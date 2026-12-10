//! The admin panel: a small website at /admin for making keys, freeing PCs, revoking,
//! and reading the audit log.
//!
//! Sign-in uses one admin token (`haul-license admin-token` prints it once and keeps only
//! its SHA-256 in secrets/admin.hash). A sign-in gets a random session cookie:
//! HttpOnly, SameSite=Strict, Secure, 12 hours. Every request that changes something also
//! needs the `X-Haul-Admin: 1` header, which a form or link on another site cannot send.

use crate::{
    api::{self, App},
    keys,
    store::{self, Store},
};
use axum::{
    extract::{ConnectInfo, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
use rand::{rngs::OsRng, RngCore};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

const COOKIE: &str = "haul_admin";
const SESSION_SECS: i64 = 12 * 3600;
const DEVICE_FAILS_PER_DAY: i64 = 20;
const ALARM_FAILS_PER_HOUR: i64 = 500;

const INDEX_HTML: &str = include_str!("../admin/index.html");
const ADMIN_CSS: &str = include_str!("../admin/admin.css");
const ADMIN_JS: &str = include_str!("../admin/admin.js");

/// Signed-in sessions: SHA-256 of the cookie value → expiry. In memory, so a restart signs everyone out.
#[derive(Default)]
pub struct Sessions(Mutex<HashMap<String, i64>>);

fn sha_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn random_token(prefix: &str) -> String {
    let mut b = [0u8; 32];
    OsRng.fill_bytes(&mut b);
    format!("{prefix}{}", B64.encode(b))
}

/// Makes a new admin token, replacing the old one, and returns it (shown once).
pub fn new_admin_token() -> anyhow::Result<String> {
    let dir = crate::secrets_dir();
    std::fs::create_dir_all(&dir)?;
    let t = random_token("hadm_");
    std::fs::write(dir.join("admin.hash"), sha_hex(&t))?;
    Ok(t)
}

fn token_ok(given: &str) -> bool {
    match std::fs::read_to_string(crate::secrets_dir().join("admin.hash")) {
        Ok(h) => same(h.trim(), &sha_hex(given.trim())),
        Err(_) => false,
    }
}

fn cookie_value(h: &HeaderMap) -> Option<String> {
    h.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|p| {
        let (k, v) = p.trim().split_once('=')?;
        (k == COOKIE).then(|| v.to_string())
    })
}

impl Sessions {
    fn start(&self) -> String {
        let v = random_token("");
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let n = store::now();
        m.retain(|_, exp| *exp > n);
        m.insert(sha_hex(&v), n + SESSION_SECS);
        v
    }
    fn valid(&self, v: &str) -> bool {
        let m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        m.get(&sha_hex(v)).is_some_and(|exp| *exp > store::now())
    }
    fn end(&self, v: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&sha_hex(v));
    }
}

fn secure_cookie() -> bool {
    std::env::var("HAUL_ADMIN_INSECURE_COOKIE").map_or(true, |v| v != "1")
}

fn set_cookie(r: &mut Response, value: &str, max_age: i64) {
    let c = format!(
        "{COOKIE}={value}; Path=/admin; HttpOnly; SameSite=Strict; Max-Age={max_age}{}",
        if secure_cookie() { "; Secure" } else { "" }
    );
    if let Ok(v) = HeaderValue::from_str(&c) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
}

fn no_store(mut r: Response) -> Response {
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn ok(v: Value) -> Response {
    no_store(Json(v).into_response())
}

fn err(code: StatusCode, msg: &str) -> Response {
    no_store((code, Json(json!({"ok": false, "error": msg}))).into_response())
}

/// Signed in, and for a change, sent by the panel itself.
fn guard(app: &App, h: &HeaderMap, changes: bool) -> Result<(), Response> {
    if !cookie_value(h).is_some_and(|v| app.admin.valid(&v)) {
        return Err(err(StatusCode::UNAUTHORIZED, "signed_out"));
    }
    if changes && h.get("x-haul-admin").and_then(|v| v.to_str().ok()) != Some("1") {
        return Err(err(StatusCode::FORBIDDEN, "bad_request"));
    }
    Ok(())
}

fn page(body: &'static str, ctype: &'static str) -> Response {
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ctype));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; style-src 'self' https://fonts.googleapis.com; font-src https://fonts.gstatic.com; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
    );
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/admin", get(|| async { axum::response::Redirect::to("/admin/") }))
        .route("/admin/", get(|| async { page(INDEX_HTML, "text/html; charset=utf-8") }))
        .route("/admin/admin.css", get(|| async { page(ADMIN_CSS, "text/css; charset=utf-8") }))
        .route("/admin/admin.js", get(|| async { page(ADMIN_JS, "text/javascript; charset=utf-8") }))
        .route("/admin/api/login", post(login))
        .route("/admin/api/logout", post(logout))
        .route("/admin/api/me", get(me))
        .route("/admin/api/overview", get(overview))
        .route("/admin/api/licenses", get(licenses))
        .route("/admin/api/licenses.csv", get(licenses_csv))
        .route("/admin/api/keys", post(make_keys))
        .route("/admin/api/licenses/:id", get(license))
        .route("/admin/api/licenses/:id/:action", post(license_action))
        .route("/admin/api/requests", get(requests))
        .route("/admin/api/requests/:id/:action", post(request_action))
        .route("/admin/api/security", get(security))
        .route("/admin/api/audit.csv", get(audit_csv))
}

#[derive(Deserialize)]
struct LoginReq {
    token: String,
}

async fn login(State(app): State<Arc<App>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Json(r): Json<LoginReq>) -> Response {
    let ip = api::client_ip(&app, peer, &h);
    let iph = api::ip_hash(&app, ip);
    if let Err(w) = app.limiter.check("admin_login", ip, 5, Duration::from_secs(60)) {
        app.store.audit("admin_login_limited", None, None, &iph);
        return err(StatusCode::TOO_MANY_REQUESTS, &format!("Too many tries. Wait {w} seconds."));
    }
    if r.token.len() > 200 || !token_ok(&r.token) {
        app.store.audit("admin_login_fail", None, None, &iph);
        return err(StatusCode::UNAUTHORIZED, "That admin token isn't right.");
    }
    app.store.audit("admin_login", None, None, &iph);
    let mut resp = ok(json!({"ok": true}));
    set_cookie(&mut resp, &app.admin.start(), SESSION_SECS);
    resp
}

async fn logout(State(app): State<Arc<App>>, h: HeaderMap) -> Response {
    if let Some(v) = cookie_value(&h) {
        app.admin.end(&v);
    }
    let mut resp = ok(json!({"ok": true}));
    set_cookie(&mut resp, "", 0);
    resp
}

async fn me(State(app): State<Arc<App>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &h, false) {
        return r;
    }
    let pk = hex::encode(app.signer.verifying_key().to_bytes());
    // what the rate limiter sees, so the proxy setting can be checked after a deploy:
    // `client_ip` should be your own public IP
    let xff = h.get("x-forwarded-for").and_then(|v| v.to_str().ok()).unwrap_or("");
    ok(json!({"ok": true, "pubkey": format!("{}…{}", &pk[..4], &pk[pk.len() - 4..]),
              "seen": {"peer": peer.ip().to_string(), "x_forwarded_for": xff, "proxy_hops": app.proxy_hops,
                       "client_ip": crate::api::client_ip(&app, peer, &h).to_string()}}))
}

async fn overview(State(app): State<Arc<App>>, h: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &h, false) {
        return r;
    }
    match app.store.totals() {
        Ok(t) => ok(json!({"ok": true, "totals": t, "new_requests": app.store.count_requests("new")})),
        Err(e) => server_error(e),
    }
}

fn server_error(e: anyhow::Error) -> Response {
    eprintln!("admin: {e:#}");
    err(StatusCode::INTERNAL_SERVER_ERROR, "The server had a problem.")
}

#[derive(Deserialize, Default)]
struct ListQ {
    status: Option<String>,
    q: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn licenses(State(app): State<Arc<App>>, h: HeaderMap, Query(q): Query<ListQ>) -> Response {
    if let Err(r) = guard(&app, &h, false) {
        return r;
    }
    match app.store.licenses(q.status.as_deref().unwrap_or("all"), q.q.as_deref().unwrap_or(""), q.limit.unwrap_or(25), q.offset.unwrap_or(0)) {
        Ok((rows, total)) => ok(json!({"ok": true, "rows": rows, "total": total})),
        Err(e) => server_error(e),
    }
}

/// A CSV cell: quoted, and never read as a formula by a spreadsheet.
fn csv_cell(s: &str) -> String {
    let s = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{s}") } else { s.to_string() };
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn csv_response(name: &str, body: String) -> Response {
    let mut r = no_store(body.into_response());
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/csv; charset=utf-8"));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    r
}

async fn licenses_csv(State(app): State<Arc<App>>, h: HeaderMap, Query(q): Query<ListQ>) -> Response {
    if let Err(r) = guard(&app, &h, false) {
        return r;
    }
    let (rows, _) = match app.store.licenses(q.status.as_deref().unwrap_or("all"), q.q.as_deref().unwrap_or(""), 100_000, 0) {
        Ok(v) => v,
        Err(e) => return server_error(e),
    };
    let mut out = String::from("license,order,plan,pcs_active,pcs_allowed,status,created_unix,last_seen_unix,expires_unix\n");
    for r in rows {
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{}\n",
            r.lid,
            csv_cell(r.order_ref.as_deref().unwrap_or("")),
            csv_cell(&r.plan),
            r.active_devices,
            r.max_devices,
            r.status,
            r.created_at,
            r.last_seen.map(|v| v.to_string()).unwrap_or_default(),
            r.expires_at.map(|v| v.to_string()).unwrap_or_default()
        ));
    }
    csv_response("haul-licenses.csv", out)
}

#[derive(Deserialize)]
struct MakeReq {
    order: Option<String>,
    plan: String,
    max_devices: i64,
    count: usize,
}

fn valid_plan(p: &str) -> bool {
    matches!(p, "lifetime" | "1year")
}

async fn make_keys(State(app): State<Arc<App>>, h: HeaderMap, Json(r): Json<MakeReq>) -> Response {
    if let Err(resp) = guard(&app, &h, true) {
        return resp;
    }
    let order = r.order.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if !valid_plan(&r.plan) || !(1..=100).contains(&r.max_devices) || !(1..=500).contains(&r.count) || order.is_some_and(|o| o.chars().count() > 200) {
        return err(StatusCode::BAD_REQUEST, "Check the plan, PCs (1–100) and number of keys (1–500).");
    }
    match keys::issue(&app.store, &app.pepper, &r.plan, r.max_devices, order, r.count) {
        Ok(made) => {
            for (_, id) in &made {
                app.store.audit("key_made", Some(*id), None, "admin");
            }
            let keys: Vec<Value> = made.iter().map(|(k, id)| json!({"key": k, "lid": format!("lic_{id}"), "id": id})).collect();
            ok(json!({"ok": true, "keys": keys}))
        }
        Err(e) => server_error(e),
    }
}

async fn license(State(app): State<Arc<App>>, h: HeaderMap, Path(id): Path<i64>) -> Response {
    if let Err(r) = guard(&app, &h, false) {
        return r;
    }
    let lic = match app.store.license(id) {
        Ok(Some(l)) => l,
        Ok(None) => return err(StatusCode::NOT_FOUND, "No such license."),
        Err(e) => return server_error(e),
    };
    match (app.store.activations_of(id), app.store.history_of(id, 100)) {
        (Ok(devices), Ok(history)) => ok(json!({"ok": true, "license": lic, "devices": devices, "history": history})),
        (Err(e), _) | (_, Err(e)) => server_error(e),
    }
}

#[derive(Deserialize, Default)]
struct ActionReq {
    device: Option<String>,
}

async fn license_action(
    State(app): State<Arc<App>>,
    h: HeaderMap,
    Path((id, action)): Path<(i64, String)>,
    body: Option<Json<ActionReq>>,
) -> Response {
    if let Err(r) = guard(&app, &h, true) {
        return r;
    }
    let lic = match app.store.license(id) {
        Ok(Some(l)) => l,
        Ok(None) => return err(StatusCode::NOT_FOUND, "No such license."),
        Err(e) => return server_error(e),
    };
    let res: anyhow::Result<Value> = match action.as_str() {
        "revoke" => app.store.revoke_id(id).map(|_| {
            app.store.audit("admin_revoke", Some(id), None, "admin");
            json!({"ok": true})
        }),
        "free-all" => app.store.reset_id(id).map(|n| {
            app.store.audit("admin_free_all", Some(id), None, "admin");
            json!({"ok": true, "freed": n})
        }),
        "free" => {
            let dev = body.and_then(|b| b.0.device).unwrap_or_default();
            app.store.free_device(id, &dev).map(|done| {
                if done {
                    app.store.audit("admin_free", Some(id), Some(&dev), "admin");
                }
                json!({"ok": done})
            })
        }
        // lost key: this one stops working, a new one with the same terms takes its place
        "replace" => app.store.revoke_id(id).and_then(|_| {
            app.store.audit("admin_revoke", Some(id), None, "admin");
            let made = keys::issue(&app.store, &app.pepper, &lic.plan, lic.max_devices, lic.order_ref.as_deref(), 1)?;
            let (k, nid) = &made[0];
            // a 1-year license keeps the time it had left, not a fresh year
            if lic.expires_at.is_some() {
                app.store.set_expires(*nid, lic.expires_at)?;
            }
            app.store.audit("key_made", Some(*nid), None, "admin");
            Ok(json!({"ok": true, "plan": lic.plan, "max_devices": lic.max_devices, "order": lic.order_ref,
                      "keys": [{"key": k, "lid": format!("lic_{nid}"), "id": nid}]}))
        }),
        "renew" => match app.store.renew_id(id) {
            Ok(Some(end)) => {
                app.store.audit("admin_renew", Some(id), None, "admin");
                Ok(json!({"ok": true, "expires_at": end}))
            }
            Ok(None) => return err(StatusCode::CONFLICT, "Only a 1-year license that has been activated can be renewed."),
            Err(e) => Err(e),
        },
        _ => return err(StatusCode::NOT_FOUND, "Unknown action."),
    };
    match res {
        Ok(v) => ok(v),
        Err(e) => server_error(e),
    }
}

#[derive(Deserialize, Default)]
struct ReqQ {
    status: Option<String>,
}

async fn requests(State(app): State<Arc<App>>, h: HeaderMap, Query(q): Query<ReqQ>) -> Response {
    if let Err(r) = guard(&app, &h, false) {
        return r;
    }
    let st = &app.store;
    match st.requests(q.status.as_deref().unwrap_or("new"), 200) {
        Ok(rows) => ok(json!({"ok": true, "rows": rows,
            "counts": {"new": st.count_requests("new"), "done": st.count_requests("done"), "rejected": st.count_requests("rejected")}})),
        Err(e) => server_error(e),
    }
}

/// `make`: a 1-year, 1-PC key for the buyer, the request marked done. The key is
/// returned once, with the buyer's email, so the panel can open a ready email.
/// `reject`: payment not found. `reopen`: undo a reject.
async fn request_action(State(app): State<Arc<App>>, h: HeaderMap, Path((id, action)): Path<(i64, String)>) -> Response {
    if let Err(r) = guard(&app, &h, true) {
        return r;
    }
    let req = match app.store.request(id) {
        Ok(Some(r)) => r,
        Ok(None) => return err(StatusCode::NOT_FOUND, "No such request."),
        Err(e) => return server_error(e),
    };
    match action.as_str() {
        "make" => {
            if req.status != "new" {
                return err(StatusCode::CONFLICT, "This request was already handled.");
            }
            // claim the request first, so a double click can't make two keys
            match app.store.close_request(id, "done", None) {
                Ok(true) => {}
                Ok(false) => return err(StatusCode::CONFLICT, "This request was already handled."),
                Err(e) => return server_error(e),
            }
            let order = format!("{} · {} {}", req.email, req.payment, req.trx_id);
            let made = match keys::issue(&app.store, &app.pepper, "1year", 1, Some(&order), 1) {
                Ok(m) => m,
                Err(e) => {
                    let _ = app.store.reopen_after_failure(id);
                    return server_error(e);
                }
            };
            let (k, kid) = &made[0];
            let _ = app.store.set_request_key(id, *kid);
            app.store.audit("key_made", Some(*kid), None, "admin");
            ok(json!({"ok": true, "email": req.email, "order": order,
                      "keys": [{"key": k, "lid": format!("lic_{kid}"), "id": kid}]}))
        }
        "reject" => match app.store.close_request(id, "rejected", None) {
            Ok(done) => ok(json!({"ok": done})),
            Err(e) => server_error(e),
        },
        "reopen" => match app.store.reopen_request(id) {
            Ok(done) => ok(json!({"ok": done})),
            Err(e) => server_error(e),
        },
        _ => err(StatusCode::NOT_FOUND, "Unknown action."),
    }
}

#[derive(Deserialize, Default)]
struct SecQ {
    events: Option<String>,
    limit: Option<i64>,
}

fn event_list(s: &Option<String>) -> Vec<String> {
    s.as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|e| !e.is_empty() && e.len() < 40 && e.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        .map(String::from)
        .collect()
}

async fn security(State(app): State<Arc<App>>, h: HeaderMap, Query(q): Query<SecQ>) -> Response {
    if let Err(r) = guard(&app, &h, false) {
        return r;
    }
    let st: &Store = &app.store;
    let n = store::now();
    let day = n - n % 86400;
    let events = event_list(&q.events);
    let ev: Vec<&str> = events.iter().map(String::as_str).collect();
    let (hours, log) = match (st.fails_by_hour(), st.audit_log(&ev, q.limit.unwrap_or(50))) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return server_error(e),
    };
    ok(json!({
        "ok": true,
        "fails_last_hour": st.all_fails(n - 3600),
        "alarm_at": ALARM_FAILS_PER_HOUR,
        "today": {
            "activations": st.count_event("activate_ok", day),
            "wrong_keys": st.count_event("activate_fail", day),
            "rate_limited": st.count_event("rate_limited", day),
            "blocked_devices": st.blocked_devices(DEVICE_FAILS_PER_DAY),
        },
        "fails_by_hour": hours,
        "now": n,
        "log": log,
    }))
}

async fn audit_csv(State(app): State<Arc<App>>, h: HeaderMap, Query(q): Query<SecQ>) -> Response {
    if let Err(r) = guard(&app, &h, false) {
        return r;
    }
    let events = event_list(&q.events);
    let ev: Vec<&str> = events.iter().map(String::as_str).collect();
    let rows = match app.store.audit_log(&ev, 1000) {
        Ok(r) => r,
        Err(e) => return server_error(e),
    };
    let mut out = String::from("time_unix,event,license,pc,ip_hash\n");
    for r in rows {
        out.push_str(&format!(
            "{},{},{},{},{}\n",
            r.at,
            r.event,
            r.key_id.map(|k| format!("lic_{k}")).unwrap_or_default(),
            r.device_hash.unwrap_or_default(),
            csv_cell(r.ip_hash.as_deref().unwrap_or(""))
        ));
    }
    csv_response("haul-audit.csv", out)
}
