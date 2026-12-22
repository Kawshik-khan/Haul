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
use std::{net::SocketAddr, sync::Arc, time::Duration};

const COOKIE: &str = "haul_admin";
const SESSION_SECS: i64 = 12 * 3600;
const DEVICE_FAILS_PER_DAY: i64 = 20;
const ALARM_FAILS_PER_HOUR: i64 = 500;

const INDEX_HTML: &str = include_str!("../admin/index.html");
const ADMIN_CSS: &str = include_str!("../admin/admin.css");
const ADMIN_JS: &str = include_str!("../admin/admin.js");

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

fn admin_hash() -> Option<String> {
    if let Ok(v) = std::env::var("HAUL_ADMIN_HASH") {
        let t = v.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    std::fs::read_to_string(crate::secrets_dir().join("admin.hash"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn has_admin_hash() -> bool {
    admin_hash().is_some()
}

fn cookie_value(h: &HeaderMap) -> Option<String> {
    h.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|p| {
        let (k, v) = p.trim().split_once('=')?;
        (k == COOKIE).then(|| v.to_string())
    })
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

/// Signed in (backed by the DB so free-tier restarts keep sessions valid), and for a change, sent by the panel itself.
async fn guard(app: &App, h: &HeaderMap, changes: bool) -> Result<(), Response> {
    let Some(ah) = admin_hash() else {
        return Err(err(StatusCode::UNAUTHORIZED, "signed_out"));
    };
    let valid = match cookie_value(h) {
        Some(v) => app.store.session_valid(&sha_hex(&v), &ah).await.unwrap_or(false),
        None => false,
    };
    if !valid {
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
        .route("/admin/api/dashboard", get(dashboard))
        .route("/admin/api/overview", get(overview))
        .route("/admin/api/lookup", post(lookup_key))
        .route("/admin/api/payments", post(add_payment))
        .route("/admin/api/payments/:id/delete", post(delete_payment))
        .route("/admin/api/payments.csv", get(payments_csv))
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
        app.store.audit("admin_login_limited", None, None, &iph).await;
        return err(StatusCode::TOO_MANY_REQUESTS, &format!("Too many tries. Wait {w} seconds."));
    }
    let Some(ah) = admin_hash() else {
        app.store.audit("admin_login_fail", None, None, &iph).await;
        return err(StatusCode::UNAUTHORIZED, "That admin token isn't right.");
    };
    if r.token.len() > 200 || !same(&ah, &sha_hex(r.token.trim())) {
        app.store.audit("admin_login_fail", None, None, &iph).await;
        return err(StatusCode::UNAUTHORIZED, "That admin token isn't right.");
    }
    let sess = random_token("");
    if let Err(e) = app.store.session_create(&sha_hex(&sess), &ah, store::now() + SESSION_SECS).await {
        return server_error(e);
    }
    app.store.audit("admin_login", None, None, &iph).await;
    let mut resp = ok(json!({"ok": true}));
    set_cookie(&mut resp, &sess, SESSION_SECS);
    resp
}

async fn logout(State(app): State<Arc<App>>, h: HeaderMap) -> Response {
    if let Some(v) = cookie_value(&h) {
        let _ = app.store.session_delete(&sha_hex(&v)).await;
    }
    let mut resp = ok(json!({"ok": true}));
    set_cookie(&mut resp, "", 0);
    resp
}

async fn me(State(app): State<Arc<App>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &h, false).await {
        return r;
    }
    let pk = hex::encode(app.signer.verifying_key().to_bytes());
    // what the rate limiter sees, so the proxy setting can be checked after a deploy:
    // `client_ip` should be your own public IP
    let xff = h.get("x-forwarded-for").and_then(|v| v.to_str().ok()).unwrap_or("");
    ok(json!({"ok": true, "pubkey": format!("{}…{}", &pk[..4], &pk[pk.len() - 4..]),
              "db": app.store.backend(),
              "seen": {"peer": peer.ip().to_string(), "x_forwarded_for": xff, "proxy_hops": app.proxy_hops,
                       "client_ip": crate::api::client_ip(&app, peer, &h).to_string()}}))
}

#[derive(Deserialize, Default)]
struct OverviewQ {
    expiring_days: Option<i64>,
}

#[derive(Deserialize, Default)]
struct DashboardQ {
    expiring_days: Option<i64>,
    expiring_mode: Option<String>,
    months: Option<i64>,
}

async fn dashboard(State(app): State<Arc<App>>, h: HeaderMap, Query(q): Query<DashboardQ>) -> Response {
    if let Err(r) = guard(&app, &h, false).await {
        return r;
    }
    let days = q.expiring_days.unwrap_or(store::EXPIRING_DAYS_DEFAULT).clamp(1, 365);
    let months = q.months.unwrap_or(6).clamp(1, 24);
    let mode = if q.expiring_mode.as_deref() == Some("expired") { "expired" } else { "expiring" };
    let exp_filter = store::LicenseFilter { status: mode, q: "", app_ver: None, expiring_days: days };
    let st = &app.store;
    let res: anyhow::Result<Value> = async {
        let totals = st.totals(days).await?;
        let revenue = st.revenue_summary().await?;
        let monthly = st.revenue_by_month(months).await?;
        let methods = st.revenue_by_method().await?;
        let funnel = st.funnel().await?;
        let expiring_counts = st.expiring_counts().await?;
        let (expiring_rows, expiring_total) = st.licenses(&exp_filter, 50, 0).await?;
        let recent_payments = st.payments(Some(20)).await?;
        let app_versions = st.app_versions().await?;
        let new_requests = st.count_requests("new").await;
        Ok(json!({
            "ok": true,
            "now": store::now(),
            "totals": totals,
            "new_requests": new_requests,
            "revenue": revenue,
            "months": monthly,
            "methods": methods,
            "funnel": funnel,
            "expiring_counts": expiring_counts,
            "expiring_mode": mode,
            "expiring_days": days,
            "expiring_rows": expiring_rows,
            "expiring_total": expiring_total,
            "recent_payments": recent_payments,
            "app_versions": app_versions,
        }))
    }
    .await;
    match res {
        Ok(v) => ok(v),
        Err(e) => server_error(e),
    }
}

#[derive(Deserialize)]
struct LookupReq {
    key: String,
}

/// Plaintext key support lookup: hashes the key in memory (never stored or logged) and
/// returns typo diagnostics or the matching license, bound PCs, payments, and history.
async fn lookup_key(State(app): State<Arc<App>>, h: HeaderMap, Json(r): Json<LookupReq>) -> Response {
    if let Err(resp) = guard(&app, &h, true).await {
        return resp;
    }
    let raw = r.key.trim();
    if raw.is_empty() || raw.len() > 120 {
        return err(StatusCode::BAD_REQUEST, "Paste a Haul activation key to look up.");
    }
    let norm = match keys::diagnose(raw) {
        Ok(n) => n,
        Err(keys::KeyParseError::BadLength(got)) => {
            return ok(json!({
                "ok": true,
                "found": false,
                "diagnosis": "bad_length",
                "tone": "red",
                "message": format!("Expected 30 key symbols (after HAUL-), got {got}. Part of the key may be missing or duplicated."),
            }));
        }
        Err(keys::KeyParseError::BadChars) => {
            return ok(json!({
                "ok": true,
                "found": false,
                "diagnosis": "bad_chars",
                "tone": "red",
                "message": "This key contains an invalid character. Haul keys never use U (O→0 and I/L→1 are accepted automatically).",
            }));
        }
        Err(keys::KeyParseError::BadChecksum) => {
            return ok(json!({
                "ok": true,
                "found": false,
                "diagnosis": "bad_checksum",
                "tone": "amber",
                "message": "The check character failed — at least one character is mistyped or swapped. Ask the buyer to copy-paste the key again.",
            }));
        }
    };
    let hash = keys::hash(&app.pepper, &norm);
    let hash_prefix = hex::encode(&hash[..6]);
    let lic = match app.store.license_by_hash(&hash).await {
        Ok(Some(l)) => l,
        Ok(None) => {
            return ok(json!({
                "ok": true,
                "found": false,
                "diagnosis": "not_found",
                "tone": "amber",
                "hash_prefix": hash_prefix,
                "message": "The key format and check character are valid, but no license with this hash exists on this server.",
            }));
        }
        Err(e) => return server_error(e),
    };
    let (verdict, tone, message) = match lic.status.as_str() {
        "revoked" => ("revoked", "red", "Revoked — this key is permanently turned off and cannot activate or refresh."),
        "expired" => ("expired", "amber", "Year over — activating returns 'expired'. Press Renew +1 year and Haul unlocks automatically within 10 minutes."),
        "active" if lic.active_devices >= lic.max_devices => (
            "in_use",
            "amber",
            "All PC slots are in use — another PC will see 'already used' until one PC is freed or deactivated.",
        ),
        "active" => ("ready_multi", "green", "Active with free PC slot(s) remaining — ready to activate on another PC."),
        "free" => ("ready", "blue", "All PCs freed — ready to activate on any PC."),
        _ => ("ready_unused", "green", "Unused — ready for first activation (a 1-year term starts when first activated)."),
    };
    match (
        app.store.activations_of(lic.id).await,
        app.store.history_of(lic.id, 30).await,
        app.store.payments_of(lic.id).await,
    ) {
        (Ok(devices), Ok(history), Ok(payments)) => ok(json!({
            "ok": true,
            "found": true,
            "diagnosis": verdict,
            "tone": tone,
            "message": message,
            "license": lic,
            "devices": devices,
            "history": history,
            "payments": payments,
        })),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => server_error(e),
    }
}

fn valid_method(m: &str) -> bool {
    matches!(m, "bkash" | "nagad" | "rocket" | "whatsapp" | "manual" | "other")
}

#[derive(Deserialize)]
struct PaymentReq {
    license: Option<String>,
    kind: String,
    amount: i64,
    method: String,
    plan: Option<String>,
    note: Option<String>,
}

async fn add_payment(State(app): State<Arc<App>>, h: HeaderMap, Json(r): Json<PaymentReq>) -> Response {
    if let Err(resp) = guard(&app, &h, true).await {
        return resp;
    }
    if !matches!(r.kind.as_str(), "sale" | "renewal" | "refund") {
        return err(StatusCode::BAD_REQUEST, "Type must be sale, renewal, or refund.");
    }
    if !(1..=1_000_000).contains(&r.amount) {
        return err(StatusCode::BAD_REQUEST, "Amount must be between 1 and 1,000,000 tk.");
    }
    let method = r.method.trim().to_lowercase();
    if !valid_method(&method) {
        return err(StatusCode::BAD_REQUEST, "Pick a valid payment method.");
    }
    let mut key_id: Option<i64> = None;
    let mut plan = r.plan.as_deref().map(str::trim).filter(|s| matches!(*s, "1year" | "lifetime")).unwrap_or("1year").to_string();
    if let Some(raw_lic) = r.license.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let Some(id) = raw_lic.strip_prefix("lic_").unwrap_or(raw_lic).parse::<i64>().ok() else {
            return err(StatusCode::BAD_REQUEST, "License ID must look like lic_12 or 12.");
        };
        match app.store.license(id).await {
            Ok(Some(l)) => {
                key_id = Some(id);
                if r.plan.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none() {
                    plan = l.plan;
                }
            }
            Ok(None) => return err(StatusCode::BAD_REQUEST, "No license with that ID."),
            Err(e) => return server_error(e),
        }
    }
    let note = r.note.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(200).collect::<String>());
    let signed_amount = if r.kind == "refund" { -r.amount } else { r.amount };
    let np = store::NewPayment {
        key_id,
        kind: &r.kind,
        amount: signed_amount,
        method: &method,
        plan: &plan,
        note: note.as_deref(),
    };
    match app.store.add_payment(&np).await {
        Ok(id) => {
            app.store.audit("admin_payment", key_id, None, "admin").await;
            ok(json!({"ok": true, "id": id}))
        }
        Err(e) => server_error(e),
    }
}

async fn delete_payment(State(app): State<Arc<App>>, h: HeaderMap, Path(id): Path<i64>) -> Response {
    if let Err(resp) = guard(&app, &h, true).await {
        return resp;
    }
    match app.store.delete_payment(id).await {
        Ok(done) => ok(json!({"ok": done})),
        Err(e) => server_error(e),
    }
}

async fn payments_csv(State(app): State<Arc<App>>, h: HeaderMap) -> Response {
    if let Err(r) = guard(&app, &h, false).await {
        return r;
    }
    let rows = match app.store.payments(None).await {
        Ok(v) => v,
        Err(e) => return server_error(e),
    };
    let mut out = String::from("id,time_unix,license,order,kind,amount_bdt,method,plan,note\n");
    for r in rows {
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{}\n",
            r.id,
            r.at,
            r.lid.as_deref().unwrap_or(""),
            csv_cell(r.order_ref.as_deref().unwrap_or("")),
            r.kind,
            r.amount,
            csv_cell(&r.method),
            csv_cell(&r.plan),
            csv_cell(r.note.as_deref().unwrap_or(""))
        ));
    }
    csv_response("haul-payments.csv", out)
}

async fn overview(State(app): State<Arc<App>>, h: HeaderMap, Query(q): Query<OverviewQ>) -> Response {
    if let Err(r) = guard(&app, &h, false).await {
        return r;
    }
    let days = q.expiring_days.unwrap_or(store::EXPIRING_DAYS_DEFAULT).clamp(1, 365);
    match (app.store.totals(days).await, app.store.app_versions().await) {
        (Ok(t), Ok(versions)) => ok(json!({
            "ok": true,
            "totals": t,
            "new_requests": app.store.count_requests("new").await,
            "app_versions": versions,
        })),
        (Err(e), _) | (_, Err(e)) => server_error(e),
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
    app_ver: Option<String>,
    expiring_days: Option<i64>,
    limit: Option<i64>,
    offset: Option<i64>,
}

impl ListQ {
    fn filter(&self) -> store::LicenseFilter<'_> {
        store::LicenseFilter {
            status: self.status.as_deref().unwrap_or("all"),
            q: self.q.as_deref().unwrap_or(""),
            app_ver: self.app_ver.as_deref(),
            expiring_days: self.expiring_days.unwrap_or(store::EXPIRING_DAYS_DEFAULT),
        }
    }
}

async fn licenses(State(app): State<Arc<App>>, h: HeaderMap, Query(q): Query<ListQ>) -> Response {
    if let Err(r) = guard(&app, &h, false).await {
        return r;
    }
    match app.store.licenses(&q.filter(), q.limit.unwrap_or(25), q.offset.unwrap_or(0)).await {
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
    if let Err(r) = guard(&app, &h, false).await {
        return r;
    }
    let rows = match app.store.licenses_export(&q.filter()).await {
        Ok(v) => v,
        Err(e) => return server_error(e),
    };
    let mut out = String::from("license,order,plan,pcs_active,pcs_allowed,status,app_ver,created_unix,last_seen_unix,expires_unix\n");
    for r in rows {
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{}\n",
            r.lid,
            csv_cell(r.order_ref.as_deref().unwrap_or("")),
            csv_cell(&r.plan),
            r.active_devices,
            r.max_devices,
            r.status,
            csv_cell(r.app_ver.as_deref().unwrap_or("")),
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
    #[serde(default)]
    price: Option<i64>,
    #[serde(default)]
    payment_method: Option<String>,
}

fn valid_plan(p: &str) -> bool {
    matches!(p, "lifetime" | "1year")
}

async fn make_keys(State(app): State<Arc<App>>, h: HeaderMap, Json(r): Json<MakeReq>) -> Response {
    if let Err(resp) = guard(&app, &h, true).await {
        return resp;
    }
    let order = r.order.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let price = r.price.unwrap_or(0);
    if !valid_plan(&r.plan)
        || !(1..=100).contains(&r.max_devices)
        || !(1..=500).contains(&r.count)
        || !(0..=1_000_000).contains(&price)
        || order.is_some_and(|o| o.chars().count() > 200)
    {
        return err(StatusCode::BAD_REQUEST, "Check the plan, PCs (1–100), price (0–1,000,000 tk) and number of keys (1–500).");
    }
    let method = r
        .payment_method
        .as_deref()
        .map(|s| s.trim().to_lowercase())
        .filter(|m| valid_method(m))
        .unwrap_or_else(|| "manual".into());
    match keys::issue(&app.store, &app.pepper, &r.plan, r.max_devices, order, r.count).await {
        Ok(made) => {
            for (_, id) in &made {
                app.store.audit("key_made", Some(*id), None, "admin").await;
                if price > 0 {
                    let _ = app
                        .store
                        .add_payment(&store::NewPayment {
                            key_id: Some(*id),
                            kind: "sale",
                            amount: price,
                            method: &method,
                            plan: &r.plan,
                            note: order,
                        })
                        .await;
                }
            }
            let keys: Vec<Value> = made.iter().map(|(k, id)| json!({"key": k, "lid": format!("lic_{id}"), "id": id})).collect();
            ok(json!({"ok": true, "keys": keys}))
        }
        Err(e) => server_error(e),
    }
}

async fn license(State(app): State<Arc<App>>, h: HeaderMap, Path(id): Path<i64>) -> Response {
    if let Err(r) = guard(&app, &h, false).await {
        return r;
    }
    let lic = match app.store.license(id).await {
        Ok(Some(l)) => l,
        Ok(None) => return err(StatusCode::NOT_FOUND, "No such license."),
        Err(e) => return server_error(e),
    };
    match (
        app.store.activations_of(id).await,
        app.store.history_of(id, 100).await,
        app.store.payments_of(id).await,
    ) {
        (Ok(devices), Ok(history), Ok(payments)) => ok(json!({"ok": true, "license": lic, "devices": devices, "history": history, "payments": payments})),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => server_error(e),
    }
}

#[derive(Deserialize, Default)]
struct ActionReq {
    device: Option<String>,
    amount: Option<i64>,
    method: Option<String>,
    note: Option<String>,
}

async fn license_action(
    State(app): State<Arc<App>>,
    h: HeaderMap,
    Path((id, action)): Path<(i64, String)>,
    body: Option<Json<ActionReq>>,
) -> Response {
    if let Err(r) = guard(&app, &h, true).await {
        return r;
    }
    let lic = match app.store.license(id).await {
        Ok(Some(l)) => l,
        Ok(None) => return err(StatusCode::NOT_FOUND, "No such license."),
        Err(e) => return server_error(e),
    };
    let res: anyhow::Result<Value> = match action.as_str() {
        "revoke" => match app.store.revoke_id(id).await {
            Ok(_) => {
                app.store.audit("admin_revoke", Some(id), None, "admin").await;
                Ok(json!({"ok": true}))
            }
            Err(e) => Err(e),
        },
        "free-all" => match app.store.reset_id(id).await {
            Ok(n) => {
                app.store.audit("admin_free_all", Some(id), None, "admin").await;
                Ok(json!({"ok": true, "freed": n}))
            }
            Err(e) => Err(e),
        },
        "free" => {
            let dev = body.and_then(|b| b.0.device).unwrap_or_default();
            match app.store.free_device(id, &dev).await {
                Ok(done) => {
                    if done {
                        app.store.audit("admin_free", Some(id), Some(&dev), "admin").await;
                    }
                    Ok(json!({"ok": done}))
                }
                Err(e) => Err(e),
            }
        }
        // lost key: this one stops working, a new one with the same terms takes its place
        "replace" => async {
            app.store.revoke_id(id).await?;
            app.store.audit("admin_revoke", Some(id), None, "admin").await;
            let made = keys::issue(&app.store, &app.pepper, &lic.plan, lic.max_devices, lic.order_ref.as_deref(), 1).await?;
            let (k, nid) = &made[0];
            // a 1-year license keeps the time it had left, not a fresh year
            if lic.expires_at.is_some() {
                app.store.set_expires(*nid, lic.expires_at).await?;
            }
            app.store.audit("key_made", Some(*nid), None, "admin").await;
            Ok(json!({"ok": true, "plan": lic.plan, "max_devices": lic.max_devices, "order": lic.order_ref,
                      "keys": [{"key": k, "lid": format!("lic_{nid}"), "id": nid}]}))
        }
        .await,
        "renew" => {
            let req = body.map(|b| b.0).unwrap_or_default();
            let amount = req.amount.unwrap_or(100);
            if !(0..=1_000_000).contains(&amount) {
                return err(StatusCode::BAD_REQUEST, "Renewal amount must be 0–1,000,000 tk.");
            }
            let method = req
                .method
                .as_deref()
                .map(|s| s.trim().to_lowercase())
                .filter(|m| valid_method(m))
                .unwrap_or_else(|| "manual".into());
            let note = req.note.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(200).collect::<String>());
            match app.store.renew_id(id).await {
                Ok(Some(end)) => {
                    app.store.audit("admin_renew", Some(id), None, "admin").await;
                    if amount > 0 {
                        let _ = app
                            .store
                            .add_payment(&store::NewPayment {
                                key_id: Some(id),
                                kind: "renewal",
                                amount,
                                method: &method,
                                plan: "1year",
                                note: note.as_deref().or(lic.order_ref.as_deref()),
                            })
                            .await;
                    }
                    Ok(json!({"ok": true, "expires_at": end}))
                }
                Ok(None) => return err(StatusCode::CONFLICT, "Only a 1-year license that has been activated can be renewed."),
                Err(e) => Err(e),
            }
        }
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
    if let Err(r) = guard(&app, &h, false).await {
        return r;
    }
    let st = &app.store;
    match st.requests(q.status.as_deref().unwrap_or("new"), 200).await {
        Ok(rows) => ok(json!({"ok": true, "rows": rows,
            "counts": {"new": st.count_requests("new").await, "done": st.count_requests("done").await, "rejected": st.count_requests("rejected").await}})),
        Err(e) => server_error(e),
    }
}

/// `make`: a 1-year, 1-PC key for the buyer, the request marked done. The key is
/// returned once, with the buyer's email, so the panel can open a ready email.
/// `reject`: payment not found. `reopen`: undo a reject.
async fn request_action(State(app): State<Arc<App>>, h: HeaderMap, Path((id, action)): Path<(i64, String)>) -> Response {
    if let Err(r) = guard(&app, &h, true).await {
        return r;
    }
    let req = match app.store.request(id).await {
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
            match app.store.close_request(id, "done", None).await {
                Ok(true) => {}
                Ok(false) => return err(StatusCode::CONFLICT, "This request was already handled."),
                Err(e) => return server_error(e),
            }
            let order = format!("{} · {} {}", req.email, req.payment, req.trx_id);
            let made = match keys::issue(&app.store, &app.pepper, "1year", 1, Some(&order), 1).await {
                Ok(m) => m,
                Err(e) => {
                    let _ = app.store.reopen_after_failure(id).await;
                    return server_error(e);
                }
            };
            let (k, kid) = &made[0];
            let _ = app.store.set_request_key(id, *kid).await;
            let _ = app
                .store
                .add_payment(&store::NewPayment {
                    key_id: Some(*kid),
                    kind: "sale",
                    amount: 100,
                    method: &req.payment,
                    plan: "1year",
                    note: Some(&req.trx_id),
                })
                .await;
            app.store.audit("key_made", Some(*kid), None, "admin").await;
            ok(json!({"ok": true, "email": req.email, "order": order,
                      "keys": [{"key": k, "lid": format!("lic_{kid}"), "id": kid}]}))
        }
        "reject" => match app.store.close_request(id, "rejected", None).await {
            Ok(done) => ok(json!({"ok": done})),
            Err(e) => server_error(e),
        },
        "reopen" => match app.store.reopen_request(id).await {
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
    if let Err(r) = guard(&app, &h, false).await {
        return r;
    }
    let st: &Store = &app.store;
    let n = store::now();
    let day = n - n % 86400;
    let events = event_list(&q.events);
    let ev: Vec<&str> = events.iter().map(String::as_str).collect();
    let (hours, log) = match (st.fails_by_hour().await, st.audit_log(&ev, q.limit.unwrap_or(50)).await) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return server_error(e),
    };
    ok(json!({
        "ok": true,
        "fails_last_hour": st.all_fails(n - 3600).await,
        "alarm_at": ALARM_FAILS_PER_HOUR,
        "today": {
            "activations": st.count_event("activate_ok", day).await,
            "wrong_keys": st.count_event("activate_fail", day).await,
            "rate_limited": st.count_event("rate_limited", day).await,
            "blocked_devices": st.blocked_devices(DEVICE_FAILS_PER_DAY).await,
        },
        "fails_by_hour": hours,
        "now": n,
        "log": log,
    }))
}

async fn audit_csv(State(app): State<Arc<App>>, h: HeaderMap, Query(q): Query<SecQ>) -> Response {
    if let Err(r) = guard(&app, &h, false).await {
        return r;
    }
    let events = event_list(&q.events);
    let ev: Vec<&str> = events.iter().map(String::as_str).collect();
    let rows = match app.store.audit_log_export(&ev).await {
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
