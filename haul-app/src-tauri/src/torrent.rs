//! BitTorrent through librqbit, inside the app (no separate client to install).

use crate::{
    db::Download,
    engine::{Engine, Job, Piece, ProgressEvent},
};
use anyhow::{anyhow, bail, Context, Result};
use librqbit::{
    api::TorrentIdOrHash, torrent_from_bytes, AddTorrent, AddTorrentOptions, AddTorrentResponse, ByteBuf, Magnet, Session,
    SessionOptions, SessionPersistenceConfig,
};
use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, OnceCell};

pub struct Torrents {
    dir: PathBuf,
    session: OnceCell<Arc<Session>>,
    ids: Mutex<HashMap<String, usize>>,
    /// the speed limit each torrent was added with in this run (librqbit takes it only when adding)
    limits: Mutex<HashMap<String, i64>>,
    /// peers that answered while the save window fetched a magnet's file list, by info hash: the
    /// download starts by asking them, instead of searching the swarm all over again (for a torrent
    /// with few seeders those may be the only ones)
    peer_hints: Mutex<HashMap<String, Vec<std::net::SocketAddr>>>,
}

impl Torrents {
    pub fn new(data_dir: PathBuf) -> Self {
        Torrents { dir: data_dir, session: OnceCell::new(), ids: Mutex::new(HashMap::new()), limits: Mutex::new(HashMap::new()), peer_hints: Mutex::new(HashMap::new()) }
    }

    /// The one librqbit session, made on first use. It remembers its torrents and which pieces
    /// they have (in `torrent-state`), so after a restart a torrent carries on without checking
    /// all its data again. Haul's list is what counts, though: whatever librqbit brings back is
    /// paused until Haul starts it, and dropped if it is no longer an unfinished torrent in the list.
    async fn session(&self, wanted: impl FnOnce() -> HashSet<String>) -> Result<Arc<Session>> {
        let s = self
            .session
            .get_or_try_init(|| async {
                let state = self.dir.join("torrent-state");
                prune_state(&state);
                let opts = SessionOptions {
                    listen_port_range: Some(42000..42100),
                    persistence: Some(SessionPersistenceConfig::Json { folder: Some(state.clone()) }),
                    fastresume: true,
                    // librqbit keeps the DHT's state, port included, in one folder shared by every app
                    // built on it: keep Haul's own, beside its other data
                    dht_config: Some(librqbit::dht::PersistentDhtConfig {
                        config_filename: Some(self.dir.join("torrent-dht.json")),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                let s = Session::new_with_opts(self.dir.join("torrent-default"), opts).await?;
                let wanted = wanted();
                let restored: Vec<_> = s.with_torrents(|it| it.map(|(id, h)| (id, h.clone())).collect());
                for (id, h) in restored {
                    if wanted.contains(&h.info_hash().as_string()) {
                        if !h.is_paused() {
                            let _ = s.pause(&h).await;
                        }
                    } else {
                        let _ = s.delete(TorrentIdOrHash::Id(id), false).await;
                    }
                }
                anyhow::Ok(s)
            })
            .await?;
        Ok(s.clone())
    }

    /// Where copies of .torrent files are kept, named by info hash.
    fn cache_dir(&self) -> PathBuf {
        self.dir.join("torrents")
    }

    /// Haul is removing this torrent from its list (call before the row is deleted).
    pub async fn forget(&self, eng: &Engine, d: &Download, delete_files: bool) -> Result<()> {
        self.limits.lock().await.remove(&d.url);
        let target = match self.ids.lock().await.remove(&d.url) {
            Some(id) => Some(TorrentIdOrHash::Id(id)),
            None => info_hash_of(d).and_then(|h| h.parse::<librqbit::dht::Id20>().ok()).map(TorrentIdOrHash::Hash),
        };
        // A torrent left from before a restart is only back in librqbit once the session is made.
        // Without its files to delete there is no need: the next start drops it by itself.
        let s = match self.session.get() {
            Some(s) => s.clone(),
            None if delete_files => self.session(|| wanted(eng)).await?,
            None => return Ok(()),
        };
        if let Some(t) = target {
            if s.get(t).is_some() {
                s.delete(t, delete_files).await?;
            }
        }
        Ok(())
    }
}

/// librqbit can't delete a removed torrent's piece record on Windows (the file is still mapped
/// while the torrent is alive), so leftovers pile up in `torrent-state`. Before the session starts
/// nothing holds them: delete every record the saved session no longer lists.
fn prune_state(state: &Path) {
    let Ok(text) = std::fs::read_to_string(state.join("session.json")) else { return };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return };
    let listed: HashSet<String> = v["torrents"]
        .as_object()
        .map(|t| t.values().filter_map(|t| t["info_hash"].as_str().map(str::to_lowercase)).collect())
        .unwrap_or_default();
    let Ok(dir) = std::fs::read_dir(state) else { return };
    for e in dir.flatten() {
        let p = e.path();
        let is_record = matches!(p.extension().and_then(|x| x.to_str()), Some("bitv" | "torrent"));
        let stem = p.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        if is_record && stem.len() == 40 && !listed.contains(&stem) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// The pseudo-header that points at Haul's own copy of the .torrent file.
pub const FILE_KEY: &str = ":torrent_file";
/// No real .torrent file is this big; stops a wrong link from filling memory.
const MAX_TORRENT_FILE: usize = 16 * 1024 * 1024;

/// What a .torrent file holds, as far as adding it needs.
#[derive(serde::Serialize, Clone, Debug)]
pub struct Meta {
    pub info_hash: String,
    pub name: Option<String>,
    pub size: Option<i64>,
    pub files: usize,
    /// the files inside, for picking which to download (padding files left out)
    pub file_list: Vec<FileEntry>,
    /// a magnet link for the same torrent, so the download still works if the copy is lost
    pub magnet: String,
    /// Haul's own copy of the .torrent file
    pub torrent_file: String,
}

#[derive(serde::Serialize, Clone, Debug)]
pub struct FileEntry {
    /// librqbit's index of the file, what `only_files` takes
    pub index: usize,
    pub path: String,
    pub size: i64,
}

/// The pseudo-header with the files the user picked: a JSON list of indices. Absent means all.
pub const ONLY_FILES_KEY: &str = ":only_files";

fn file_list<B: AsRef<[u8]>>(info: &librqbit::TorrentMetaV1Info<B>) -> Vec<FileEntry> {
    let Ok(it) = info.iter_file_details() else { return vec![] };
    it.enumerate()
        .filter(|(_, f)| !f.attrs().padding)
        .map(|(i, f)| FileEntry {
            index: i,
            path: f.filename.to_string().unwrap_or_else(|_| format!("File {}", i + 1)),
            size: f.len as i64,
        })
        .collect()
}

/// Read a .torrent file's contents and keep a copy under the data folder.
pub fn import(cache_dir: &Path, bytes: &[u8]) -> Result<Meta> {
    if bytes.len() > MAX_TORRENT_FILE {
        bail!("This file is too big to be a torrent file");
    }
    let t = torrent_from_bytes::<ByteBuf>(bytes).map_err(|_| anyhow!("This is not a torrent file, or it is damaged"))?;
    let hash = t.info_hash.as_string();
    let text = |b: &ByteBuf| String::from_utf8_lossy(b.0).into_owned();
    let name = t.info.name.as_ref().map(text).filter(|n| !n.trim().is_empty());
    let (size, files) = match (&t.info.length, &t.info.files) {
        (Some(n), _) => (Some(*n as i64), 1),
        (None, Some(f)) => (Some(f.iter().map(|f| f.length as i64).sum()), f.len()),
        _ => (None, 0),
    };
    let enc = |v: &str| percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC).to_string();
    let mut magnet = format!("magnet:?xt=urn:btih:{hash}");
    if let Some(n) = &name {
        magnet.push_str(&format!("&dn={}", enc(n)));
    }
    let mut seen = std::collections::HashSet::new();
    for tr in t.iter_announce().map(text) {
        if seen.insert(tr.clone()) && seen.len() <= 20 {
            magnet.push_str(&format!("&tr={}", enc(&tr)));
        }
    }
    std::fs::create_dir_all(cache_dir)?;
    let path = cache_dir.join(format!("{hash}.torrent"));
    std::fs::write(&path, bytes).with_context(|| format!("Could not keep a copy at {}", path.display()))?;
    let file_list = file_list(&t.info);
    Ok(Meta { info_hash: hash, name, size, files, file_list, magnet, torrent_file: path.to_string_lossy().into_owned() })
}

/// A .torrent file the user picked on their computer.
pub fn import_local(eng: &Engine, path: &str) -> Result<Meta> {
    let bytes = std::fs::read(path).with_context(|| format!("Could not read {path}"))?;
    import(&eng.torrents.cache_dir(), &bytes)
}

/// A .torrent file from the web, asked for with the download's own headers and cookies.
async fn get_torrent_file(url: &str, headers: &HashMap<String, String>) -> Result<Vec<u8>> {
    let client = crate::engine::make_client(headers)?;
    let ask = crate::engine::Ask::from_headers(headers);
    let get = async {
        let r = ask.open(&client, url).send().await.context("Could not reach the site with the torrent file")?;
        if !r.status().is_success() {
            bail!("The site answered {} for the torrent file", r.status().as_u16());
        }
        if r.content_length().is_some_and(|n| n as usize > MAX_TORRENT_FILE) {
            bail!("This link is not a torrent file");
        }
        Ok(r.bytes().await?.to_vec())
    };
    tokio::time::timeout(Duration::from_secs(60), get).await.map_err(|_| anyhow!("The site took too long to send the torrent file"))?
}

/// What is inside a torrent, for the save window, before anything is downloaded: from Haul's copy
/// of its .torrent file, a web link's .torrent, or for a magnet link from other peers (which can
/// take a while; the window offers to download everything meanwhile). Keeps a copy either way, so
/// the download itself starts from it.
pub async fn inspect(eng: &Arc<Engine>, url: &str, headers: &HashMap<String, String>) -> Result<Meta> {
    let cache = eng.torrents.cache_dir();
    if let Some(b) = headers.get(FILE_KEY).and_then(|p| std::fs::read(p).ok()) {
        return import(&cache, &b);
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return import(&cache, &get_torrent_file(url, headers).await?);
    }
    let s = eng.torrents.session(|| wanted(eng)).await?;
    let opts = AddTorrentOptions { list_only: true, ..Default::default() };
    let r = tokio::time::timeout(Duration::from_secs(120), s.add_torrent(AddTorrent::from_url(url.to_string()), Some(opts)))
        .await
        .map_err(|_| anyhow!("No peers sent the file list in time"))??;
    match r {
        AddTorrentResponse::ListOnly(l) => {
            if !l.seen_peers.is_empty() {
                eng.torrents.peer_hints.lock().await.insert(l.info_hash.as_string(), l.seen_peers.clone());
            }
            import(&cache, &l.torrent_bytes)
        }
        // already downloading in this run: its .torrent was kept when it started
        AddTorrentResponse::Added(_, h) | AddTorrentResponse::AlreadyManaged(_, h) => {
            let b = std::fs::read(cache.join(format!("{}.torrent", h.info_hash().as_string())))
                .map_err(|_| anyhow!("This torrent is already being downloaded"))?;
            import(&cache, &b)
        }
    }
}

/// Fetch a .torrent file from the web with the download's own headers and cookies (private
/// trackers need them), keep a copy and remember it in the download's headers.
/// `None` when the user stopped it meanwhile.
pub async fn fetch(eng: &Arc<Engine>, d: &Download, job: &Arc<Job>) -> Result<Option<(Meta, Vec<u8>)>> {
    let mut headers: HashMap<String, String> = serde_json::from_str(&d.headers).unwrap_or_default();
    eng.emit_progress(&ProgressEvent {
        id: d.id, downloaded: 0, size: None, speed: 0.0, eta: None, pieces: vec![], phase: "Getting the torrent file".into(),
    });
    let bytes = tokio::select! {
        r = get_torrent_file(&d.url, &headers) => r?,
        _ = job.cancel.cancelled() => return Ok(None),
    };
    let meta = import(&eng.torrents.cache_dir(), &bytes)?;
    headers.insert(FILE_KEY.into(), meta.torrent_file.clone());
    eng.db.set_headers(d.id, &serde_json::to_string(&headers)?)?;
    Ok(Some((meta, bytes)))
}

/// What to hand librqbit: Haul's copy of the .torrent if there is one, a web link's .torrent
/// fetched here, otherwise the magnet link.
async fn source(eng: &Arc<Engine>, d: &Download, job: &Arc<Job>) -> Result<Option<AddTorrent<'static>>> {
    let headers: HashMap<String, String> = serde_json::from_str(&d.headers).unwrap_or_default();
    if let Some(b) = headers.get(FILE_KEY).and_then(|p| std::fs::read(p).ok()) {
        return Ok(Some(AddTorrent::from_bytes(b)));
    }
    if d.url.starts_with("http://") || d.url.starts_with("https://") {
        return Ok(fetch(eng, d, job).await?.map(|(_, b)| AddTorrent::from_bytes(b)));
    }
    Ok(Some(AddTorrent::from_url(d.url.clone())))
}

/// Self-test only: share a torrent whose files are already in `folder`, for `secs` seconds, so a
/// second Haul can download from it without the internet.
pub async fn selftest_seed(eng: &Arc<Engine>, torrent: &str, folder: &str, secs: u64) -> Result<String> {
    let s = eng.torrents.session(HashSet::new).await?;
    let opts = AddTorrentOptions { output_folder: Some(folder.into()), overwrite: true, ..Default::default() };
    let h = match s.add_torrent(AddTorrent::from_bytes(std::fs::read(torrent)?), Some(opts)).await? {
        AddTorrentResponse::Added(_, h) | AddTorrentResponse::AlreadyManaged(_, h) => h,
        AddTorrentResponse::ListOnly(_) => bail!("list only"),
    };
    tokio::time::sleep(Duration::from_secs(secs)).await;
    let st = h.stats();
    Ok(format!("complete={} uploaded={}", st.finished, st.uploaded_bytes))
}

/// Pieces span file boundaries, so librqbit also writes the edges of files the user did not pick:
/// full-size files that are mostly empty. Once the picked ones are done, take those away (only
/// inside the torrent's own folder, which Haul made for it).
/// True when nothing is left to take away.
fn tidy_unpicked(d: &Download, only: &[usize]) -> bool {
    let headers: HashMap<String, String> = serde_json::from_str(&d.headers).unwrap_or_default();
    let Some(bytes) = headers.get(FILE_KEY).and_then(|p| std::fs::read(p).ok()) else { return true };
    let Ok(t) = torrent_from_bytes::<ByteBuf>(&bytes) else { return true };
    if t.info.files.is_none() {
        return true; // one file: nothing else to tidy
    }
    let mut left = false;
    let root = PathBuf::from(&d.save_dir);
    for f in file_list(&t.info).into_iter().filter(|f| !only.contains(&f.index)) {
        let rel = Path::new(&f.path);
        if !rel.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
            continue;
        }
        let p = root.join(rel);
        if std::fs::remove_file(&p).is_err() && p.exists() {
            left = true;
            continue;
        }
        // and the folders that held only those
        let mut dir = p.parent();
        while let Some(x) = dir {
            if x == root || !x.starts_with(&root) || std::fs::remove_dir(x).is_err() {
                break;
            }
            dir = x.parent();
        }
    }
    !left
}

/// The info hash of a torrent row: from Haul's copy of its .torrent file, or its magnet link.
fn info_hash_of(d: &Download) -> Option<String> {
    let headers: HashMap<String, String> = serde_json::from_str(&d.headers).unwrap_or_default();
    if let Some(stem) = headers.get(FILE_KEY).and_then(|p| Path::new(p).file_stem().map(|s| s.to_string_lossy().to_lowercase())) {
        return Some(stem);
    }
    Magnet::parse(&d.url).ok()?.as_id20().map(|h| h.as_string())
}

/// Torrents Haul still means to download: unfinished torrent rows in its list.
fn wanted(eng: &Engine) -> HashSet<String> {
    eng.db.list().unwrap_or_default().iter().filter(|d| d.kind == "torrent" && d.status != "done").filter_map(info_hash_of).collect()
}

pub async fn run(eng: &Arc<Engine>, d: &Download, job: &Arc<Job>) -> Result<()> {
    let s = eng.torrents.session(|| wanted(eng)).await?;
    std::fs::create_dir_all(&d.save_dir)?;
    let only_files: Option<Vec<usize>> = serde_json::from_str::<HashMap<String, String>>(&d.headers)
        .ok()
        .and_then(|h| h.get(ONLY_FILES_KEY).and_then(|v| serde_json::from_str::<Vec<usize>>(v).ok()))
        .filter(|v| !v.is_empty());
    let hint = match info_hash_of(d) {
        Some(h) => eng.torrents.peer_hints.lock().await.get(&h).cloned(),
        None => None,
    };
    let opts = || {
        let mut o = AddTorrentOptions {
            output_folder: Some(d.save_dir.clone()),
            overwrite: true,
            only_files: only_files.clone(),
            initial_peers: hint.clone(),
            ..Default::default()
        };
        if d.speed_limit > 0 {
            o.ratelimits.download_bps = NonZeroU32::new(d.speed_limit.min(u32::MAX as i64) as u32);
        }
        o
    };
    eng.emit_progress(&ProgressEvent {
        id: d.id, downloaded: 0, size: None, speed: 0.0, eta: None, pieces: vec![], phase: "Finding peers".into(),
    });
    let mut readded = false;
    let (tid, handle) = loop {
        let Some(src) = source(eng, d, job).await? else { return Ok(()) };
        let add = tokio::select! {
            r = s.add_torrent(src, Some(opts())) => r?,
            _ = job.cancel.cancelled() => return Ok(()),
        };
        match add {
            AddTorrentResponse::Added(i, h) => break (i, h),
            AddTorrentResponse::AlreadyManaged(i, h) => {
                // already in librqbit (paused earlier, or brought back from the last run) with a
                // different speed limit: librqbit sets that only when adding, so add it again. The
                // record of which pieces it has stays, so it does not check all its data again.
                let applied = eng.torrents.limits.lock().await.get(&d.url).copied().unwrap_or(0);
                if applied == d.speed_limit || readded {
                    break (i, h);
                }
                // librqbit deletes the piece record with the torrent: keep a copy and put it back
                let record = eng.torrents.dir.join("torrent-state").join(format!("{}.bitv", h.info_hash().as_string()));
                let kept = std::fs::read(&record).ok();
                s.delete(TorrentIdOrHash::Id(i), false).await?;
                if let Some(b) = kept {
                    let _ = std::fs::write(&record, b);
                }
                readded = true;
            }
            AddTorrentResponse::ListOnly(_) => bail!("The torrent could not be started"),
        }
    };
    eng.torrents.ids.lock().await.insert(d.url.clone(), tid);
    eng.torrents.limits.lock().await.insert(d.url.clone(), d.speed_limit);
    if handle.stats().state.to_string().to_lowercase().contains("pause") {
        let _ = s.unpause(&handle).await;
    }
    let mut named = false;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(500)) => {},
            _ = job.cancel.cancelled() => {
                let _ = s.pause(&handle).await;
                return Ok(());
            }
        }
        if !named {
            if let Some(n) = handle.name() {
                eng.db.set_file_name(d.id, &n)?;
                eng.changed();
                named = true;
            }
        }
        let st = handle.stats();
        if let Some(e) = st.error.clone() {
            bail!("{e}");
        }
        if st.live.is_none() && !st.finished {
            // still checking the data already on disk: librqbit counts checked bytes here, not received ones
            eng.emit_progress(&ProgressEvent {
                id: d.id, downloaded: d.downloaded, size: d.size, speed: 0.0, eta: None, pieces: vec![],
                phase: "Checking what is already downloaded".into(),
            });
            continue;
        }
        let speed = st.live.as_ref().map(|l| l.download_speed.mbps * 1024.0 * 1024.0).unwrap_or(0.0);
        let total = st.total_bytes as i64;
        let got = st.progress_bytes as i64;
        let size = if total > 0 { Some(total) } else { None };
        let eta = size.filter(|_| speed > 1.0).map(|t| (t - got).max(0) as f64 / speed);
        let peers = st.live.as_ref().map(|l| l.snapshot.peer_stats.live).unwrap_or(0);
        eng.emit_progress(&ProgressEvent {
            id: d.id,
            downloaded: got,
            size,
            speed,
            eta,
            pieces: vec![Piece { w: 1.0, fill: if total > 0 { got as f32 / total as f32 } else { 0.0 }, active: true, got }],
            phase: if total == 0 {
                "Getting the file list".into()
            } else if peers == 0 {
                "Looking for peers".into()
            } else {
                format!("Receiving from {peers} {}", if peers == 1 { "peer" } else { "peers" })
            },
        });
        // for the progress window: how the search for peers is going
        if let Some(l) = st.live.as_ref() {
            use tauri::Emitter;
            let p = &l.snapshot.peer_stats;
            let _ = eng.app.emit(
                "torrent-peers",
                serde_json::json!({ "id": d.id, "live": p.live, "connecting": p.connecting + p.queued, "seen": p.seen }),
            );
        }
        let _ = eng.db.set_progress(d.id, got, size);
        if st.finished {
            break;
        }
    }
    // share it on with others for a while if the user wants to; otherwise let go of the files now
    let seeding = eng.setting_i64("seed", 0) != 0;
    if !seeding {
        stop_sharing(eng, d, tid, &only_files).await;
    }
    let fresh = eng.db.get(d.id)?;
    eng.db.set_checksum(d.id, Some("torrent"), None, Some("ok"))?; // every piece was hash-checked on arrival
    eng.db.set_status(d.id, "done", None)?;
    eng.changed();
    eng.after_done(&fresh, &PathBuf::from(&fresh.save_dir).join(&fresh.file_name));
    if seeding {
        let (eng, d) = (eng.clone(), d.clone());
        tokio::spawn(async move { seed_until(&eng, &d, tid, handle, only_files).await });
    }
    Ok(())
}

/// Take a finished torrent out of librqbit: no more sharing, and its files are free.
async fn stop_sharing(eng: &Arc<Engine>, d: &Download, tid: usize, only_files: &Option<Vec<usize>>) {
    if let Some(s) = eng.torrents.session.get() {
        let _ = s.delete(TorrentIdOrHash::Id(tid), false).await;
    }
    if let Some(only) = only_files {
        // librqbit may hold the files a moment after the delete (Windows won't remove an open file)
        for _ in 0..10 {
            if tidy_unpicked(d, only) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
    eng.torrents.ids.lock().await.remove(&d.url);
    eng.torrents.limits.lock().await.remove(&d.url);
}

/// How a finished torrent is being shared, for the list ("Sharing, 12 MB sent").
#[derive(serde::Serialize, Clone, Debug)]
pub struct SeedEvent {
    pub id: i64,
    pub uploaded: i64,
    pub peers: usize,
    /// sharing stopped (limit reached, switched off, or removed)
    pub stopped: bool,
}

/// Keep sharing a finished torrent until it has sent `seed_ratio` times its size, `seed_hours`
/// have passed, the user switches sharing off, or removes it. Only while Haul runs: after a restart
/// finished torrents are not shared again.
async fn seed_until(eng: &Arc<Engine>, d: &Download, tid: usize, handle: Arc<librqbit::ManagedTorrent>, only_files: Option<Vec<usize>>) {
    let t0 = std::time::Instant::now();
    let size = handle.stats().total_bytes.max(1) as f64;
    let emit = |uploaded: i64, peers: usize, stopped: bool| {
        use tauri::Emitter;
        let _ = eng.app.emit("seeding", SeedEvent { id: d.id, uploaded, peers, stopped });
    };
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        // removed from the list: `forget` already took it out of librqbit
        if !eng.torrents.ids.lock().await.contains_key(&d.url) {
            emit(0, 0, true);
            return;
        }
        let st = handle.stats();
        let up = st.uploaded_bytes as i64;
        let peers = st.live.as_ref().map(|l| l.snapshot.peer_stats.live).unwrap_or(0);
        let ratio = eng.db.setting("seed_ratio").and_then(|v| v.parse::<f64>().ok()).unwrap_or(1.0);
        let hours = eng.setting_i64("seed_hours", 24);
        let done = eng.setting_i64("seed", 0) == 0
            || (ratio > 0.0 && up as f64 >= ratio * size)
            || (hours > 0 && t0.elapsed() >= Duration::from_secs(hours as u64 * 3600))
            || st.error.is_some();
        if done {
            stop_sharing(eng, d, tid, &only_files).await;
            emit(up, 0, true);
            return;
        }
        emit(up, peers, false);
    }
}

/// Self-test: the peers remembered from file listings, per info hash.
pub async fn selftest_peer_hints(eng: &Arc<Engine>) -> serde_json::Value {
    let h = eng.torrents.peer_hints.lock().await;
    serde_json::json!(h.iter().map(|(k, v)| (k.clone(), v.iter().map(|a| a.to_string()).collect::<Vec<_>>())).collect::<HashMap<_, _>>())
}
