//! The download engine: a queue, and a segmented HTTP downloader with dynamic work stealing.
//!
//! A file is split into pieces, one connection per piece. When a connection finishes its piece,
//! it takes over the second half of the biggest piece still running (as IDM does), so all
//! connections stay busy until the end. Progress of every piece is kept in SQLite, so a paused
//! or interrupted download resumes where it stopped.

use crate::{
    checksum,
    db::{Db, Download, Seg},
    util,
};
use anyhow::{anyhow, bail, Context, Result};
use futures_util::StreamExt;
use reqwest::{header, Client, StatusCode};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::File,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter};
use tokio_util::sync::CancellationToken;

/// A piece is only split when at least this much of it is left on each side.
const MIN_SPLIT: i64 = 1 << 20;
pub const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36 Haul/0.1";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StopReason {
    None,
    Pause,
    Remove,
}

pub struct Job {
    pub cancel: CancellationToken,
    pub limit: Arc<Limiter>,
    pub stop: Mutex<StopReason>,
}

impl Job {
    fn new(limit_bps: i64) -> Self {
        Job { cancel: CancellationToken::new(), limit: Arc::new(Limiter::new(limit_bps)), stop: Mutex::new(StopReason::None) }
    }
    pub fn stop_reason(&self) -> StopReason {
        *self.stop.lock().unwrap()
    }
}

pub struct Engine {
    pub db: Db,
    pub app: AppHandle,
    pub data_dir: PathBuf,
    pub default_root_dir: PathBuf,
    /// trial / activation state; when locked nothing new starts
    pub license: crate::license::License,
    jobs: Mutex<HashMap<i64, Arc<Job>>>,
    /// latest (downloaded, size, speed) per running download, for the browser popup
    pub live: Mutex<HashMap<i64, (i64, Option<i64>, f64)>>,
    #[cfg(feature = "torrent")]
    pub torrents: crate::torrent::Torrents,
}

#[derive(Serialize, Clone, Debug)]
pub struct Piece {
    pub w: f32,    // share of the whole file
    pub fill: f32, // 0..1
    pub active: bool,
    pub got: i64,
}

#[derive(Serialize, Clone, Debug)]
pub struct ProgressEvent {
    pub id: i64,
    pub downloaded: i64,
    pub size: Option<i64>,
    pub speed: f64,
    pub eta: Option<f64>,
    pub pieces: Vec<Piece>,
    pub phase: String,
}

#[derive(Deserialize, Default, Debug)]
pub struct AddRequest {
    pub url: String,
    pub kind: Option<String>,
    pub file_name: Option<String>,
    pub save_dir: Option<String>,
    pub connections: Option<i64>,
    #[serde(default = "yes")]
    pub start: bool,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    pub checksum: Option<String>,
    pub format_id: Option<String>,
    pub source: Option<String>,
    #[serde(default)]
    pub allow_duplicate: bool,
    /// other links to the same file; pieces are read from all of them at once
    #[serde(default)]
    pub mirrors: Vec<String>,
}

/// At most this many mirrors besides the link itself.
const MAX_MIRRORS: usize = 8;

fn clean_mirrors(url: &str, list: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in list.iter().flat_map(|m| m.split(char::is_whitespace)) {
        let m = m.trim();
        if (m.starts_with("http://") || m.starts_with("https://")) && m != url && !out.iter().any(|o| o == m) {
            out.push(m.to_string());
        }
    }
    out.truncate(MAX_MIRRORS);
    out
}
fn yes() -> bool {
    true
}

#[derive(Serialize)]
pub struct AddResult {
    pub id: Option<i64>,
    pub duplicate_of: Option<Download>,
}

impl Engine {
    pub fn new(app: AppHandle, data_dir: PathBuf, default_root_dir: PathBuf) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&data_dir)?;
        let db = Db::open(&data_dir.join("haul.db"))?;
        if db.setting("token").is_none() {
            db.set_setting("token", &crate::bridge::new_token())?;
        }
        let license = crate::license::License::new(&db, &data_dir);
        Ok(Arc::new(Engine {
            db,
            app,
            data_dir: data_dir.clone(),
            default_root_dir,
            license,
            jobs: Mutex::new(HashMap::new()),
            live: Mutex::new(HashMap::new()),
            #[cfg(feature = "torrent")]
            torrents: crate::torrent::Torrents::new(data_dir),
        }))
    }

    pub fn setting_i64(&self, key: &str, default: i64) -> i64 {
        self.db.setting(key).and_then(|v| v.parse().ok()).unwrap_or(default)
    }

    pub fn root_dir(&self) -> PathBuf {
        self.db.setting("root_dir").map(PathBuf::from).unwrap_or_else(|| self.default_root_dir.clone())
    }

    pub fn changed(&self) {
        let _ = self.app.emit("changed", ());
    }

    pub fn emit_progress(&self, ev: &ProgressEvent) {
        self.live.lock().unwrap().insert(ev.id, (ev.downloaded, ev.size, ev.speed));
        let _ = self.app.emit("progress", ev);
    }

    pub fn is_active(&self, id: i64) -> bool {
        self.jobs.lock().unwrap().contains_key(&id)
    }

    /// Refuses when the trial is over and Haul isn't activated.
    pub fn ensure_unlocked(&self) -> Result<()> {
        if self.license.unlocked() {
            return Ok(());
        }
        Err(anyhow!("Haul is locked: the 3-day trial has ended. Enter an activation key to keep downloading."))
    }

    /// The license just locked: pause whatever is running. Queued downloads stay queued
    /// and start again once Haul is activated.
    pub fn lock_down(&self) {
        let jobs: Vec<Arc<Job>> = self.jobs.lock().unwrap().values().cloned().collect();
        for j in jobs {
            *j.stop.lock().unwrap() = StopReason::Pause;
            j.cancel.cancel();
        }
        self.live.lock().unwrap().clear();
    }

    pub fn add(self: &Arc<Self>, req: AddRequest) -> Result<AddResult> {
        self.ensure_unlocked()?;
        let url = req.url.trim().to_string();
        if url.is_empty() {
            bail!("The link is empty");
        }
        if !req.allow_duplicate {
            if let Some(d) = self.db.find_by_url(&url)? {
                return Ok(AddResult { id: None, duplicate_of: Some(d) });
            }
        }
        let kind = req.kind.clone().unwrap_or_else(|| "http".into());
        let (name, name_auto) = match req.file_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(n) => (util::sanitize(n), false),
            None => (util::sanitize(&guess_name(&url)), true),
        };
        let save_dir = match req.save_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(d) => d.to_string(),
            None => {
                let cat = match kind.as_str() {
                    "video" => "Video",
                    "torrent" => "Torrents",
                    _ => util::category(&name),
                };
                self.root_dir().join(cat).to_string_lossy().into_owned()
            }
        };
        // a torrent gets a folder of its own, so its files don't mix with others
        let save_dir = if kind == "torrent" { torrent_folder(&save_dir, &name) } else { save_dir };
        let conns = req.connections.unwrap_or_else(|| self.setting_i64("connections", 8)).clamp(1, 32);
        let checksum = req.checksum.as_deref().and_then(checksum::parse_expected);
        let mut hdrs = req.headers.clone();
        let mirrors = clean_mirrors(&url, &req.mirrors);
        if kind == "http" && !mirrors.is_empty() {
            hdrs.insert(":mirrors".into(), mirrors.join("\n"));
        }
        let headers = serde_json::to_string(&hdrs)?;
        let status = if req.start { "queued" } else { "paused" };
        let id = self.db.insert(
            &url, &kind, &name, name_auto, &save_dir, conns, &headers, checksum,
            req.format_id.as_deref(), req.source.as_deref(), status,
        )?;
        self.changed();
        self.kick();
        Ok(AddResult { id: Some(id), duplicate_of: None })
    }

    /// Start queued downloads while there is room.
    pub fn kick(self: &Arc<Self>) {
        if !self.license.unlocked() {
            return;
        }
        let max = self.setting_i64("max_active", 3).max(1);
        let running = self.jobs.lock().unwrap().len() as i64;
        if running >= max {
            return;
        }
        for id in self.db.queued().unwrap_or_default().into_iter().take((max - running) as usize) {
            self.start(id);
        }
    }

    fn start(self: &Arc<Self>, id: i64) {
        if !self.license.unlocked() {
            return;
        }
        let Ok(d) = self.db.get(id) else { return };
        let job = {
            let mut jobs = self.jobs.lock().unwrap();
            if jobs.contains_key(&id) {
                return;
            }
            let job = Arc::new(Job::new(d.speed_limit));
            jobs.insert(id, job.clone());
            job
        };
        let _ = self.db.set_status(id, "running", None);
        self.changed();
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            let res = match d.kind.as_str() {
                "video" => crate::video::run(&me, &d, &job).await,
                #[cfg(desktop)]
                "sftp" => crate::sftp::run(&me, &d, &job).await,
                #[cfg(not(desktop))]
                "sftp" => Err(anyhow!("SFTP downloads are available on desktop builds")),
                #[cfg(feature = "torrent")]
                "torrent" => crate::torrent::run(&me, &d, &job).await,
                #[cfg(not(feature = "torrent"))]
                "torrent" => Err(anyhow!("This build has no torrent support")),
                _ => run_http(&me, &d, &job).await,
            };
            me.jobs.lock().unwrap().remove(&id);
            match (job.stop_reason(), res) {
                (StopReason::Remove, _) => {}
                (StopReason::Pause, _) => {
                    let _ = me.db.set_status(id, "paused", None);
                }
                (StopReason::None, Ok(())) => {}
                (StopReason::None, Err(e)) => {
                    let _ = me.db.set_status(id, "error", Some(&format!("{e:#}")));
                }
            }
            me.changed();
            me.kick();
        });
    }

    pub fn pause(self: &Arc<Self>, id: i64) -> Result<()> {
        self.live.lock().unwrap().remove(&id);
        let job = self.jobs.lock().unwrap().get(&id).cloned();
        match job {
            Some(j) => {
                *j.stop.lock().unwrap() = StopReason::Pause;
                j.cancel.cancel();
            }
            None => {
                let d = self.db.get(id)?;
                if d.status == "queued" {
                    self.db.set_status(id, "paused", None)?;
                }
            }
        }
        self.changed();
        Ok(())
    }

    pub fn resume(self: &Arc<Self>, id: i64) -> Result<()> {
        self.ensure_unlocked()?;
        let d = self.db.get(id)?;
        if matches!(d.status.as_str(), "paused" | "error") {
            self.db.set_status(id, "queued", None)?;
            self.changed();
            self.kick();
        }
        Ok(())
    }

    /// Start this one now, even past the "at most N at once" limit.
    pub fn start_now(self: &Arc<Self>, id: i64) -> Result<()> {
        self.ensure_unlocked()?;
        let d = self.db.get(id)?;
        if matches!(d.status.as_str(), "paused" | "error" | "queued") {
            self.db.set_status(id, "queued", None)?;
            self.start(id);
        }
        Ok(())
    }

    pub async fn remove(self: &Arc<Self>, id: i64, delete_files: bool) -> Result<()> {
        let d = self.db.get(id)?;
        let job = self.jobs.lock().unwrap().get(&id).cloned();
        if let Some(j) = job {
            *j.stop.lock().unwrap() = StopReason::Remove;
            j.cancel.cancel();
            for _ in 0..50 {
                if !self.is_active(id) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        #[cfg(feature = "torrent")]
        if d.kind == "torrent" {
            let _ = self.torrents.forget(self, &d, delete_files).await;
        }
        if delete_files && d.kind != "torrent" {
            let dir = Path::new(&d.save_dir);
            let _ = std::fs::remove_file(dir.join(format!("{}.part", d.file_name)));
            let _ = std::fs::remove_dir_all(crate::stream::seg_work_dir(&d));
            let _ = std::fs::remove_dir_all(crate::youtube::yt_work_dir(&d));
            if d.status == "done" {
                let _ = std::fs::remove_file(dir.join(&d.file_name));
            }
        }
        self.db.delete(id)?;
        self.changed();
        self.kick();
        Ok(())
    }

    pub fn set_speed_limit(&self, id: i64, bps: i64) -> Result<()> {
        self.db.set_speed_limit(id, bps)?;
        if let Some(j) = self.jobs.lock().unwrap().get(&id) {
            j.limit.set(bps);
        }
        Ok(())
    }


    /// Steps after a file has arrived: checksum, then the "when done" actions.
    pub async fn finish(self: &Arc<Self>, d: &Download, path: &Path, client: Option<&Client>) -> Result<()> {
        let id = d.id;
        let fresh = self.db.get(id)?;
        let mut algo = fresh.checksum_algo.clone();
        let mut expected = fresh.checksum_expected.clone();
        if expected.is_none() && self.setting_i64("auto_checksum", 1) == 1 {
            if let Some(c) = client {
                let mut tries = vec![fresh.url.clone()];
                if let Some(f) = fresh.final_url.clone().filter(|f| *f != fresh.url) {
                    tries.push(f);
                }
                for u in tries.iter().filter(|u| u.starts_with("http")) {
                    if let Some((a, h)) = checksum::discover(c, u, &fresh.file_name).await {
                        algo = Some(a);
                        expected = Some(h);
                        break;
                    }
                }
            }
        }
        if let (Some(a), Some(h)) = (algo.clone(), expected.clone()) {
            self.db.set_checksum(id, Some(&a), Some(&h), Some("checking"))?;
            self.db.set_status(id, "done", None)?;
            self.changed();
            let got = checksum::file_hash(path, &a).await?;
            let state = if got.eq_ignore_ascii_case(&h) { "ok" } else { "mismatch" };
            self.db.set_checksum(id, None, None, Some(state))?;
        } else {
            self.db.set_checksum(id, None, None, Some("none"))?;
        }
        self.db.set_status(id, "done", None)?;
        self.changed();
        self.after_done(&fresh, path);
        Ok(())
    }

    pub fn after_done(self: &Arc<Self>, d: &Download, path: &Path) {
        let after: serde_json::Value = serde_json::from_str(&d.after).unwrap_or_default();
        #[cfg(desktop)]
        if after.get("open").and_then(|v| v.as_bool()).unwrap_or(false) {
            use tauri_plugin_opener::OpenerExt;
            let _ = self.app.opener().reveal_item_in_dir(path);
        }
        #[cfg(not(desktop))]
        let _ = path;
        if after.get("sleep").and_then(|v| v.as_bool()).unwrap_or(false) {
            let me = self.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                if me.jobs.lock().unwrap().is_empty() {
                    #[cfg(windows)]
                    let _ = std::process::Command::new("rundll32.exe").args(["powrprof.dll,SetSuspendState", "0,1,0"]).spawn();
                }
            });
        }
    }
}

/// A folder of its own for a torrent, inside `parent`, named after it and not already taken.
pub fn torrent_folder(parent: &str, name: &str) -> String {
    let stem = util::split_ext(name).0;
    let base = if stem.is_empty() || name.ends_with(".torrent") { stem } else { name.to_string() };
    let base = if base.is_empty() { "Torrent".to_string() } else { base };
    let mut dir = PathBuf::from(parent).join(&base);
    let mut n = 2;
    while dir.exists() {
        dir = PathBuf::from(parent).join(format!("{base} ({n})"));
        n += 1;
    }
    dir.to_string_lossy().into_owned()
}

pub fn guess_name(url: &str) -> String {
    if let Ok(u) = url::Url::parse(url) {
        if u.scheme() == "magnet" {
            if let Some((_, dn)) = u.query_pairs().find(|(k, _)| k == "dn") {
                return dn.into_owned();
            }
            return "Torrent".into();
        }
        if let Some(seg) = u.path_segments().and_then(|mut s| s.next_back()).filter(|s| !s.is_empty()) {
            return percent_encoding::percent_decode_str(seg).decode_utf8_lossy().into_owned();
        }
        if let Some(h) = u.host_str() {
            return h.to_string();
        }
    }
    "download".into()
}

// ---------------------------------------------------------------- speed limit

pub struct Limiter {
    rate: AtomicU64,
    state: tokio::sync::Mutex<(Instant, f64)>,
}

impl Limiter {
    pub fn new(bps: i64) -> Self {
        Limiter { rate: AtomicU64::new(bps.max(0) as u64), state: tokio::sync::Mutex::new((Instant::now(), 0.0)) }
    }
    pub fn set(&self, bps: i64) {
        self.rate.store(bps.max(0) as u64, Ordering::Relaxed);
    }
    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }
    pub async fn acquire(&self, n: usize) {
        let rate = self.rate() as f64;
        if rate <= 0.0 {
            return;
        }
        let wait = {
            let mut s = self.state.lock().await;
            let now = Instant::now();
            let tokens = (s.1 + now.duration_since(s.0).as_secs_f64() * rate).min(rate * 0.5);
            let left = tokens - n as f64;
            *s = (now, left);
            if left < 0.0 { -left / rate } else { 0.0 }
        };
        if wait > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(wait.min(5.0))).await;
        }
    }
}

// ---------------------------------------------------------------- HTTP

/// Headers that belong to one connection or that Haul sets itself, never copied from the browser.
const NOT_FORWARDED: &[&str] = &[
    "host", "content-length", "range", "if-range", "accept-encoding", "connection", "keep-alive",
    "transfer-encoding", "te", "trailer", "upgrade", "expect", "if-match", "if-none-match",
    "if-modified-since", "if-unmodified-since",
];

pub fn make_client(headers: &HashMap<String, String>) -> Result<Client> {
    Ok(client_builder(headers).build()?)
}

/// A client that speaks only HTTP/3 (QUIC over UDP). Used only for a server that said it
/// can, in its Alt-Svc header, and that then answered a test request over HTTP/3.
pub fn make_h3_client(headers: &HashMap<String, String>) -> Result<Client> {
    Ok(client_builder(headers).http3_prior_knowledge().build()?)
}

fn client_builder(headers: &HashMap<String, String>) -> reqwest::ClientBuilder {
    let mut h = header::HeaderMap::new();
    let mut ua = UA.to_string();
    for (k, v) in headers {
        let lk = k.to_ascii_lowercase();
        if lk == "user-agent" {
            ua = v.clone();
            continue;
        }
        // ":method" and ":body" are how the request is made, not headers (see Ask)
        if lk.starts_with(':') || lk.starts_with("proxy-") || NOT_FORWARDED.contains(&lk.as_str()) {
            continue;
        }
        if let (Ok(name), Ok(val)) = (header::HeaderName::from_bytes(lk.as_bytes()), header::HeaderValue::from_str(v)) {
            h.insert(name, val);
        }
    }
    h.insert(header::ACCEPT_ENCODING, header::HeaderValue::from_static("identity"));
    Client::builder()
        .user_agent(ua)
        .default_headers(h)
        .connect_timeout(Duration::from_secs(20))
        .pool_max_idle_per_host(2)
}

/// True when the server's Alt-Svc header offers HTTP/3 on the same port as the link.
/// e.g. `h3=":443"; ma=86400, h3-29=":443"`
fn offers_h3(alt_svc: &str, url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    if u.scheme() != "https" {
        return false;
    }
    let port = u.port_or_known_default().unwrap_or(443);
    alt_svc.split(',').any(|entry| {
        let first = entry.split(';').next().unwrap_or("").trim();
        let Some(auth) = first.strip_prefix("h3=") else { return false };
        let auth = auth.trim_matches('"');
        let (host, p) = auth.rsplit_once(':').unwrap_or((auth, ""));
        (host.is_empty() || u.host_str() == Some(host)) && p.parse::<u16>().ok() == Some(port)
    })
}

/// Try the link over HTTP/3 once. Some networks block UDP, so this gives up quickly.
async fn h3_works(headers: &HashMap<String, String>, url: &str) -> bool {
    let Ok(c) = make_h3_client(headers) else { return false };
    let send = c.get(url).version(reqwest::Version::HTTP_3).header(header::RANGE, "bytes=0-0").send();
    match tokio::time::timeout(Duration::from_secs(5), send).await {
        Ok(Ok(r)) => r.version() == reqwest::Version::HTTP_3 && (r.status() == StatusCode::PARTIAL_CONTENT || r.status() == StatusCode::OK),
        Ok(Err(e)) => {
            let mut why = e.to_string();
            let mut src = std::error::Error::source(&e);
            while let Some(s) = src {
                why.push_str(": ");
                why.push_str(&s.to_string());
                src = s.source();
            }
            eprintln!("HTTP/3 test of {}: {why}", host_of(url));
            false
        }
        Err(_) => {
            eprintln!("HTTP/3 test of {}: no answer in 5 seconds (UDP may be blocked)", host_of(url));
            false
        }
    }
}

/// How the browser asked for the file. A plain link is a GET; a form that answers with a file is
/// a POST with its body. Kept in the download's headers map under ":method" and ":body" (base64):
/// those can never be real header names, so they live there without a new column.
#[derive(Clone, Default)]
pub struct Ask {
    method: Option<reqwest::Method>,
    body: Option<Vec<u8>>,
}

impl Ask {
    pub fn from_headers(h: &HashMap<String, String>) -> Self {
        use base64::Engine as _;
        let method = h
            .get(":method")
            .and_then(|m| reqwest::Method::from_bytes(m.trim().to_ascii_uppercase().as_bytes()).ok())
            .filter(|m| *m != reqwest::Method::GET);
        let body = h.get(":body").and_then(|b| base64::engine::general_purpose::STANDARD.decode(b.trim()).ok());
        Ask { method, body }
    }

    pub fn open(&self, client: &Client, url: &str) -> reqwest::RequestBuilder {
        match &self.method {
            None => client.get(url),
            Some(m) => {
                let r = client.request(m.clone(), url);
                match &self.body {
                    Some(b) => r.body(b.clone()),
                    None => r,
                }
            }
        }
    }
}

pub struct Probe {
    pub final_url: String,
    pub size: Option<i64>,
    pub resumable: bool,
    pub file_name: Option<String>,
    /// the server offered HTTP/3 for this address in its Alt-Svc header
    pub h3_offered: bool,
    pub content_type: Option<String>,
}

impl Probe {
    /// The server is sending a .torrent file: download what it describes, not the file itself.
    #[cfg_attr(not(feature = "torrent"), allow(dead_code))]
    pub fn is_torrent(&self) -> bool {
        self.content_type.as_deref().is_some_and(|c| c.to_ascii_lowercase().contains("x-bittorrent"))
            || self.file_name.as_deref().is_some_and(|n| n.to_ascii_lowercase().ends_with(".torrent"))
    }
}

fn disposition_name(v: &str) -> Option<String> {
    // filename*=UTF-8''name%20x.zip wins over filename="name.zip"
    for part in v.split(';') {
        let p = part.trim();
        if let Some(rest) = p.strip_prefix("filename*=").or_else(|| p.strip_prefix("FILENAME*=")) {
            let rest = rest.trim_matches('"');
            let enc = rest.splitn(3, '\'').nth(2).unwrap_or(rest);
            return Some(percent_encoding::percent_decode_str(enc).decode_utf8_lossy().into_owned());
        }
    }
    for part in v.split(';') {
        let p = part.trim();
        if let Some(rest) = p.strip_prefix("filename=").or_else(|| p.strip_prefix("FILENAME=")) {
            let n = rest.trim().trim_matches('"').to_string();
            if !n.is_empty() {
                return Some(n);
            }
        }
    }
    None
}

pub async fn peek(client: &Client, url: &str, ask: &Ask) -> Result<Probe> {
    tokio::time::timeout(Duration::from_secs(15), probe(client, url, ask, &CancellationToken::new()))
        .await
        .map_err(|_| anyhow::anyhow!("The server took too long to answer"))?
}

async fn probe(client: &Client, url: &str, ask: &Ask, cancel: &CancellationToken) -> Result<Probe> {
    let send = ask.open(client, url).header(header::RANGE, "bytes=0-0").send();
    let resp = tokio::select! {
        r = send => r.with_context(|| format!("Could not reach {}", host_of(url)))?,
        _ = cancel.cancelled() => bail!("stopped"),
    };
    let status = resp.status();
    if !status.is_success() {
        bail!("The server answered {} {}", status.as_u16(), status.canonical_reason().unwrap_or(""));
    }
    let final_url = resp.url().to_string();
    let hdr = |k: header::HeaderName| resp.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let content_type = hdr(header::CONTENT_TYPE);
    let mut name = hdr(header::CONTENT_DISPOSITION).as_deref().and_then(disposition_name);
    if name.is_none() {
        let n = guess_name(&final_url);
        if n.contains('.') {
            name = Some(n);
        }
    }
    if let (Some(n), Some(ct)) = (name.as_mut(), hdr(header::CONTENT_TYPE)) {
        if !n.contains('.') {
            if let Some(ext) = util::ext_for_mime(&ct) {
                n.push('.');
                n.push_str(ext);
            }
        }
    }
    let (size, resumable) = if status == StatusCode::PARTIAL_CONTENT {
        let total = hdr(header::CONTENT_RANGE)
            .and_then(|cr| cr.rsplit('/').next().map(str::to_string))
            .and_then(|t| t.trim().parse::<i64>().ok());
        (total, total.is_some())
    } else {
        (resp.content_length().map(|n| n as i64), false)
    };
    let h3_offered = hdr(header::ALT_SVC).is_some_and(|a| offers_h3(&a, &final_url));
    Ok(Probe { final_url, size, resumable, file_name: name, h3_offered, content_type })
}

fn host_of(url: &str) -> String {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| url.to_string())
}

fn plan(size: Option<i64>, resumable: bool, conns: i64) -> Vec<Seg> {
    match size {
        Some(total) if total > 0 && resumable => {
            let n = conns.min((total / (MIN_SPLIT / 2)).max(1)).max(1);
            let step = total / n;
            (0..n)
                .map(|i| {
                    let start = i * step;
                    let end = if i == n - 1 { total - 1 } else { (i + 1) * step - 1 };
                    Seg { start, end, pos: start }
                })
                .collect()
        }
        Some(0) => vec![],
        Some(total) => vec![Seg { start: 0, end: total - 1, pos: 0 }],
        None => vec![Seg { start: 0, end: -1, pos: 0 }],
    }
}

struct Slot {
    s: Seg,
    busy: bool,
    done_unknown: bool,
}

impl Slot {
    fn finished(&self) -> bool {
        if self.s.end < 0 {
            self.done_unknown
        } else {
            self.s.pos > self.s.end
        }
    }
}

struct Shared {
    slots: Mutex<Vec<Slot>>,
    file: File,
}

impl Shared {
    fn snapshot(&self) -> Vec<Seg> {
        let mut v: Vec<Seg> = self.slots.lock().unwrap().iter().map(|s| s.s).collect();
        v.sort_by_key(|s| s.start);
        v
    }
    fn complete(&self) -> bool {
        self.slots.lock().unwrap().iter().all(|s| s.finished())
    }
    fn done_bytes(&self) -> i64 {
        self.slots.lock().unwrap().iter().map(|s| s.s.pos - s.s.start).sum()
    }
    /// Take a free piece, or split the biggest running one and take its second half.
    fn claim(&self, can_split: bool) -> Option<usize> {
        let mut v = self.slots.lock().unwrap();
        if let Some(i) = v.iter().position(|s| !s.busy && !s.finished()) {
            v[i].busy = true;
            return Some(i);
        }
        if !can_split {
            return None;
        }
        let (i, rem) = v
            .iter()
            .enumerate()
            .filter(|(_, s)| s.busy && s.s.end >= 0)
            .map(|(i, s)| (i, s.s.end - s.s.pos + 1))
            .max_by_key(|&(_, r)| r)?;
        if rem < 2 * MIN_SPLIT {
            return None;
        }
        let mid = v[i].s.pos + rem / 2;
        let old_end = v[i].s.end;
        v[i].s.end = mid - 1;
        v.push(Slot { s: Seg { start: mid, end: old_end, pos: mid }, busy: true, done_unknown: false });
        Some(v.len() - 1)
    }
    fn release(&self, i: usize) {
        self.slots.lock().unwrap()[i].busy = false;
    }
}

#[cfg(windows)]
fn write_at(f: &File, mut buf: &[u8], mut off: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, off)?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, "disk write failed"));
        }
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_at(f: &File, buf: &[u8], off: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.write_all_at(buf, off)
}

async fn fetch_piece(i: usize, sh: &Shared, client: &Client, url: &str, ask: &Ask, h3: bool, resumable: bool, job: &Job) -> Result<()> {
    let (pos, end) = {
        let v = sh.slots.lock().unwrap();
        (v[i].s.pos, v[i].s.end)
    };
    if end >= 0 && pos > end {
        return Ok(());
    }
    let mut req = ask.open(client, url);
    if h3 {
        req = req.version(reqwest::Version::HTTP_3); // reqwest sends over QUIC only when asked per request
    }
    if resumable {
        let range = if end >= 0 { format!("bytes={pos}-{end}") } else { format!("bytes={pos}-") };
        req = req.header(header::RANGE, range);
    }
    let resp = tokio::select! {
        r = req.send() => r?,
        _ = job.cancel.cancelled() => return Ok(()),
    };
    let st = resp.status();
    if resumable && st != StatusCode::PARTIAL_CONTENT && !(st == StatusCode::OK && pos == 0) {
        bail!("The server answered {} to a piece request", st.as_u16());
    }
    if !st.is_success() {
        bail!("The server answered {} {}", st.as_u16(), st.canonical_reason().unwrap_or(""));
    }
    let mut stream = resp.bytes_stream();
    loop {
        let next = tokio::select! {
            c = tokio::time::timeout(Duration::from_secs(30), stream.next()) => c,
            _ = job.cancel.cancelled() => return Ok(()),
        };
        let chunk = match next {
            Err(_) => bail!("No data for 30 seconds"),
            Ok(None) => break,
            Ok(Some(c)) => c?,
        };
        job.limit.acquire(chunk.len()).await;
        let (pos, end) = {
            let v = sh.slots.lock().unwrap();
            (v[i].s.pos, v[i].s.end)
        };
        let n = if end >= 0 { ((end - pos + 1).max(0) as usize).min(chunk.len()) } else { chunk.len() };
        if n > 0 {
            write_at(&sh.file, &chunk[..n], pos as u64)?;
        }
        let reached = {
            let mut v = sh.slots.lock().unwrap();
            v[i].s.pos += n as i64;
            v[i].s.end >= 0 && v[i].s.pos > v[i].s.end
        };
        if reached {
            return Ok(()); // this piece is done (maybe shortened by a split): drop the connection
        }
    }
    let mut v = sh.slots.lock().unwrap();
    if v[i].s.end < 0 {
        v[i].done_unknown = true;
        Ok(())
    } else if v[i].s.pos > v[i].s.end {
        Ok(())
    } else {
        Err(anyhow!("The connection closed early"))
    }
}

// ---------------------------------------------------------------- mirrors

/// One place the file is read from: the link itself (always first) or a mirror.
struct Source {
    url: String,
    ask: Ask,
    headers: HashMap<String, String>,
    fails: AtomicU32, // failed pieces in a row
    bad: AtomicBool,  // dropped: its connections moved to the other sources
    h3: AtomicBool,   // read over HTTP/3; turned off for good at its first failure
}

impl Source {
    fn client(&self) -> Result<Client> {
        if self.h3.load(Ordering::Relaxed) {
            make_h3_client(&self.headers)
        } else {
            make_client(&self.headers)
        }
    }
}

/// A mirror is dropped after this many failed pieces in a row. The link itself never is.
const MIRROR_FAILS: u32 = 3;
/// Bytes compared between the link and each mirror before a mirror is trusted.
const SAMPLE: i64 = 16 * 1024;

struct Sources(Vec<Source>);

impl Sources {
    /// The source to use: `want`, or the next one still working.
    fn pick(&self, want: usize) -> usize {
        let n = self.0.len();
        (0..n).map(|k| (want + k) % n).find(|&i| !self.0[i].bad.load(Ordering::Relaxed)).unwrap_or(0)
    }
    fn ok(&self, i: usize) {
        self.0[i].fails.store(0, Ordering::Relaxed);
    }
    /// Count a failed piece; true when this mirror is now dropped.
    fn failed(&self, i: usize) -> bool {
        if i == 0 {
            return false;
        }
        let f = self.0[i].fails.fetch_add(1, Ordering::Relaxed) + 1;
        f >= MIRROR_FAILS && !self.0[i].bad.swap(true, Ordering::Relaxed)
    }
    fn working(&self) -> usize {
        self.0.iter().filter(|s| !s.bad.load(Ordering::Relaxed)).count()
    }
}

/// Only the browser's user agent and language go to a mirror: cookies, referrer and logins
/// belong to the site of the link and are never sent to another site.
fn mirror_headers(h: &HashMap<String, String>) -> HashMap<String, String> {
    h.iter()
        .filter(|(k, _)| matches!(k.to_ascii_lowercase().as_str(), "user-agent" | "accept-language"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

async fn sample(client: &Client, url: &str, ask: &Ask, at: i64) -> Result<Vec<u8>> {
    let resp = ask.open(client, url).header(header::RANGE, format!("bytes={}-{}", at, at + SAMPLE - 1)).send().await?;
    if resp.status() != StatusCode::PARTIAL_CONTENT {
        bail!("it does not send parts of the file");
    }
    let b = resp.bytes().await?;
    if b.len() as i64 != SAMPLE {
        bail!("it sent a short part");
    }
    Ok(b.to_vec())
}

/// Same size and the same bytes in the middle of the file as the link itself, or not used.
async fn check_mirror(url: &str, headers: &HashMap<String, String>, size: i64, at: i64, want: &[u8]) -> Result<Source> {
    let client = make_client(headers)?;
    let p = probe(&client, url, &Ask::default(), &CancellationToken::new()).await?;
    if !p.resumable {
        bail!("it does not send parts of the file");
    }
    if p.size != Some(size) {
        bail!("its file is a different size");
    }
    if sample(&client, &p.final_url, &Ask::default(), at).await? != want {
        bail!("its file is different");
    }
    Ok(Source {
        url: p.final_url, ask: Ask::default(), headers: headers.clone(),
        fails: AtomicU32::new(0), bad: AtomicBool::new(false), h3: AtomicBool::new(false),
    })
}

/// The link plus every mirror that holds the same file. Mirrors that fail the check are left out
/// and named in the second value.
async fn gather_sources(
    main: Source, mirrors: &[String], size: Option<i64>, resumable: bool, job: &Job,
) -> (Sources, Vec<String>) {
    let mut skipped = Vec::new();
    let size = match size {
        Some(s) if resumable && s >= 2 * MIN_SPLIT && main.ask.method.is_none() && !mirrors.is_empty() => s,
        _ => {
            if !mirrors.is_empty() {
                skipped.push("the server of the link does not send parts of the file, so mirrors can't help".into());
            }
            return (Sources(vec![main]), skipped);
        }
    };
    let at = (size / 2 - SAMPLE / 2).max(0);
    let check = async {
        let client = make_client(&main.headers)?;
        let want = sample(&client, &main.url, &main.ask, at).await?;
        let mh = mirror_headers(&main.headers);
        let tries = mirrors.iter().map(|m| {
            let (mh, want) = (&mh, &want);
            async move { tokio::time::timeout(Duration::from_secs(20), check_mirror(m, mh, size, at, want)).await }
        });
        Ok::<_, anyhow::Error>(futures_util::future::join_all(tries).await)
    };
    let results = tokio::select! {
        r = check => r,
        _ = job.cancel.cancelled() => return (Sources(vec![main]), skipped),
    };
    let mut list = vec![main];
    match results {
        Err(e) => skipped.push(format!("could not read the link to compare: {e:#}")),
        Ok(rs) => {
            for (m, r) in mirrors.iter().zip(rs) {
                match r {
                    Ok(Ok(src)) => list.push(src),
                    Ok(Err(e)) => skipped.push(format!("{}: {e:#}", host_of(m))),
                    Err(_) => skipped.push(format!("{}: no answer in 20 seconds", host_of(m))),
                }
            }
        }
    }
    (Sources(list), skipped)
}

async fn worker(sh: Arc<Shared>, sources: Arc<Sources>, first: usize, resumable: bool, job: Arc<Job>) -> Result<()> {
    let mut src = sources.pick(first);
    let mut on_h3 = sources.0[src].h3.load(Ordering::Relaxed);
    let mut client = sources.0[src].client()?; // one client each, so each worker has its own connection
    loop {
        if job.cancel.is_cancelled() {
            return Ok(());
        }
        let Some(i) = sh.claim(resumable) else { return Ok(()) };
        let mut tries = 0u32;
        let res = loop {
            // a mirror dropped by another worker: move to a source still working
            if sources.0[src].bad.load(Ordering::Relaxed) {
                src = sources.pick(src + 1);
                on_h3 = sources.0[src].h3.load(Ordering::Relaxed);
                client = sources.0[src].client()?;
            }
            let s = &sources.0[src];
            // another connection found HTTP/3 failing on this source: back to HTTP/1.1 or 2
            if on_h3 && !s.h3.load(Ordering::Relaxed) {
                on_h3 = false;
                client = s.client()?;
            }
            match fetch_piece(i, &sh, &client, &s.url, &s.ask, on_h3, resumable, &job).await {
                Ok(()) => {
                    sources.ok(src);
                    break Ok(());
                }
                Err(_) if job.cancel.is_cancelled() => break Ok(()),
                Err(e) => {
                    if on_h3 && resumable {
                        // HTTP/3 failed once: the rest goes over TCP
                        if s.h3.swap(false, Ordering::Relaxed) {
                            eprintln!("HTTP/3 to {} failed ({e:#}), going on over TCP", host_of(&s.url));
                        }
                        continue;
                    }
                    if !resumable {
                        break Err(e);
                    }
                    if sources.failed(src) {
                        tries = 0; // this mirror is dropped: go on at once from another source
                        continue;
                    }
                    tries += 1;
                    if tries >= 6 {
                        break Err(e);
                    }
                    let wait = Duration::from_secs(1 << tries.min(4));
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {},
                        _ = job.cancel.cancelled() => break Ok(()),
                    }
                }
            }
        };
        sh.release(i);
        res?;
        if !resumable {
            return Ok(());
        }
    }
}

fn pieces_of(segs: &[Seg], size: Option<i64>, busy: &[bool]) -> Vec<Piece> {
    let total = size.unwrap_or(0).max(1) as f32;
    segs.iter()
        .zip(busy.iter().chain(std::iter::repeat(&false)))
        .map(|(s, &b)| {
            let len = if s.end >= 0 { (s.end - s.start + 1).max(1) } else { (s.pos - s.start).max(1) };
            Piece {
                w: if size.is_some() { len as f32 / total } else { 1.0 },
                fill: ((s.pos - s.start) as f32 / len as f32).clamp(0.0, 1.0),
                active: b,
                got: s.pos - s.start,
            }
        })
        .collect()
}

/// A web link turned out to be a .torrent file (the address did not say so): from now on this
/// download is the torrent, named after it, in a folder of its own under Torrents unless the
/// user picked a folder.
#[cfg(feature = "torrent")]
async fn run_as_torrent(eng: &Arc<Engine>, d: &Download, job: &Arc<Job>) -> Result<()> {
    let Some((meta, _)) = crate::torrent::fetch(eng, d, job).await? else { return Ok(()) };
    let name = match (&meta.name, d.name_auto) {
        (Some(n), true) => util::sanitize(n),
        _ => d.file_name.clone(),
    };
    let auto_dir = eng.root_dir().join(util::category(&d.file_name)).to_string_lossy().into_owned();
    let parent = if d.save_dir == auto_dir { eng.root_dir().join("Torrents").to_string_lossy().into_owned() } else { d.save_dir.clone() };
    eng.db.set_kind(d.id, "torrent", &torrent_folder(&parent, &name), &name)?;
    eng.changed();
    let d = eng.db.get(d.id)?;
    crate::torrent::run(eng, &d, job).await
}

pub async fn run_http(eng: &Arc<Engine>, d: &Download, job: &Arc<Job>) -> Result<()> {
    let id = d.id;
    let headers: HashMap<String, String> = serde_json::from_str(&d.headers).unwrap_or_default();
    let probe_client = make_client(&headers)?;
    let ask = Ask::from_headers(&headers);
    let dir = PathBuf::from(&d.save_dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("Could not create the folder {}", dir.display()))?;

    let mut segs = eng.db.segments(id)?;
    let mut name = d.file_name.clone();
    let mut size = d.size;
    let mut resumable = d.resumable;
    let mut url = d.final_url.clone().unwrap_or_else(|| d.url.clone());
    let part_of = |n: &str| dir.join(format!("{n}.part"));
    if !segs.is_empty() && !part_of(&name).exists() {
        segs.clear(); // the unfinished file is gone: start over
    }
    let fresh = segs.is_empty();
    let mut h3_offered = false;
    if fresh {
        eng.emit_progress(&ProgressEvent { id, downloaded: 0, size, speed: 0.0, eta: None, pieces: vec![], phase: "Connecting".into() });
        let p = probe(&probe_client, &d.url, &ask, &job.cancel).await?;
        #[cfg(feature = "torrent")]
        if p.is_torrent() {
            return run_as_torrent(eng, d, job).await;
        }
        size = p.size;
        resumable = p.resumable;
        url = p.final_url.clone();
        h3_offered = p.h3_offered;
        if d.name_auto {
            if let Some(n) = p.file_name {
                name = util::sanitize(&n);
            }
        }
        name = util::unique_name(&dir, &name);
        eng.db.set_probe(id, &url, size, resumable, &name)?;
        segs = plan(size, resumable, d.connections);
        eng.db.save_segments(id, &segs)?;
        eng.changed();
    }

    let part = part_of(&name);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&part)
        .with_context(|| format!("Could not write {}", part.display()))?;
    if fresh {
        file.set_len(0)?;
        if let Some(s) = size {
            file.set_len(s as u64).context("Not enough disk space")?;
        }
    }
    let sh = Arc::new(Shared {
        slots: Mutex::new(segs.iter().map(|s| Slot { s: *s, busy: false, done_unknown: false }).collect()),
        file,
    });

    // A form POST that redirected to the file is a plain GET of that address from here on.
    let piece_ask = if url == d.url { ask.clone() } else { Ask::default() };
    // HTTP/3 only for a plain GET of an https link whose server offers it and answers a test over it
    // (and only when pieces can be resumed, so a failure can carry on over TCP)
    let want_h3 = eng.setting_i64("http3", 1) != 0 && resumable && piece_ask.method.is_none() && url.starts_with("https://");
    if want_h3 && !fresh {
        // resuming: ask again, only to read the Alt-Svc header
        h3_offered = tokio::select! {
            p = probe(&probe_client, &url, &piece_ask, &job.cancel) => p.map(|p| p.h3_offered).unwrap_or(false),
            _ = job.cancel.cancelled() => false,
        };
    }
    let use_h3 = want_h3 && h3_offered && h3_works(&headers, &url).await;
    if want_h3 && h3_offered {
        eprintln!("download {id}: HTTP/3 offered, {}", if use_h3 { "using it" } else { "test failed, staying on TCP" });
    }
    let main = Source {
        url: url.clone(), ask: piece_ask, headers: headers.clone(),
        fails: AtomicU32::new(0), bad: AtomicBool::new(false), h3: AtomicBool::new(use_h3),
    };
    let mirrors: Vec<String> = headers.get(":mirrors").map(|m| m.lines().map(str::to_string).collect()).unwrap_or_default();
    let (sources, skipped) = if mirrors.is_empty() {
        (Sources(vec![main]), Vec::new())
    } else {
        let done = sh.done_bytes();
        eng.emit_progress(&ProgressEvent { id, downloaded: done, size, speed: 0.0, eta: None, pieces: vec![], phase: "Checking mirrors".into() });
        gather_sources(main, &mirrors, size, resumable, job).await
    };
    for s in &skipped {
        eprintln!("download {id}: mirror not used: {s}");
    }
    let sources = Arc::new(sources);

    // progress ticker
    let tick_stop = CancellationToken::new();
    let ticker = {
        let (eng, sh, stop, id, sources_for_tick) = (eng.clone(), sh.clone(), tick_stop.clone(), id, sources.clone());
        tauri::async_runtime::spawn(async move {
            let mut last = (Instant::now(), sh.done_bytes());
            let mut speed = 0.0f64;
            let mut since_save = 0u32;
            let total = sources_for_tick.0.len();
            let over = |s: &Sources| if s.0[0].h3.load(Ordering::Relaxed) { " over HTTP/3" } else { "" };
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {},
                    _ = stop.cancelled() => break,
                }
                let now_done = sh.done_bytes();
                let dt = last.0.elapsed().as_secs_f64().max(0.001);
                let inst = (now_done - last.1).max(0) as f64 / dt;
                speed = if speed == 0.0 { inst } else { speed * 0.7 + inst * 0.3 };
                last = (Instant::now(), now_done);
                let (segs, busy): (Vec<Seg>, Vec<bool>) = {
                    let v = sh.slots.lock().unwrap();
                    let mut pairs: Vec<(Seg, bool)> = v.iter().map(|s| (s.s, s.busy)).collect();
                    pairs.sort_by_key(|p| p.0.start);
                    pairs.into_iter().unzip()
                };
                let eta = size.filter(|_| speed > 1.0).map(|s| (s - now_done).max(0) as f64 / speed);
                let n = sources_for_tick.working();
                let via = over(&sources_for_tick);
                let phase = if total > 1 { format!("Receiving data from {n} of {total} sources{via}") } else { format!("Receiving data{via}") };
                eng.emit_progress(&ProgressEvent {
                    id, downloaded: now_done, size, speed, eta,
                    pieces: pieces_of(&segs, size, &busy), phase,
                });
                since_save += 1;
                if since_save >= 4 {
                    since_save = 0;
                    let _ = eng.db.save_segments(id, &segs);
                    let _ = eng.db.set_progress(id, now_done, size);
                }
            }
        })
    };

    // at least one connection to every source, spread round the sources in turn
    let conns = if resumable { (d.connections.max(1) as usize).max(sources.0.len()) } else { 1 };
    let mut last_err: Option<anyhow::Error> = None;
    for _round in 0..3 {
        let mut handles = Vec::new();
        for k in 0..conns {
            handles.push(tauri::async_runtime::spawn(worker(sh.clone(), sources.clone(), k, resumable, job.clone())));
        }
        for h in handles {
            match h.await {
                Ok(Err(e)) => last_err = Some(e),
                Err(e) => last_err = Some(anyhow!("{e}")),
                _ => {}
            }
        }
        if sh.complete() || job.cancel.is_cancelled() {
            break;
        }
        if !resumable {
            break;
        }
    }
    tick_stop.cancel();
    let _ = ticker.await;

    let segs = sh.snapshot();
    let done = sh.done_bytes();
    if job.cancel.is_cancelled() {
        if job.stop_reason() != StopReason::Remove {
            eng.db.save_segments(id, &segs)?;
            eng.db.set_progress(id, done, size)?;
        }
        return Ok(());
    }
    if !sh.complete() {
        eng.db.save_segments(id, &segs)?;
        eng.db.set_progress(id, done, size)?;
        return Err(last_err.unwrap_or_else(|| anyhow!("Some pieces could not be downloaded")));
    }

    // all pieces are in
    let final_size = size.unwrap_or(done);
    drop(sh);
    let target_name = util::free_final_name(&dir, &name);
    let target = dir.join(&target_name);
    std::fs::rename(&part, &target).with_context(|| format!("Could not rename to {}", target.display()))?;
    if target_name != name {
        eng.db.set_file_name(id, &target_name)?;
    }
    eng.db.set_progress(id, final_size, Some(final_size))?;
    eng.db.clear_segments(id)?;
    eng.emit_progress(&ProgressEvent {
        id, downloaded: final_size, size: Some(final_size), speed: 0.0, eta: Some(0.0),
        pieces: vec![Piece { w: 1.0, fill: 1.0, active: false, got: final_size }], phase: "Finished".into(),
    });
    let mut d2 = eng.db.get(id)?;
    d2.file_name = target_name;
    eng.finish(&d2, &target, Some(&probe_client)).await
}
