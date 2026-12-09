//! BitTorrent through librqbit, inside the app (no separate client to install).

use crate::{
    db::Download,
    engine::{Engine, Job, Piece, ProgressEvent},
};
use anyhow::{bail, Result};
use librqbit::{api::TorrentIdOrHash, AddTorrent, AddTorrentOptions, AddTorrentResponse, Session, SessionOptions};
use std::{collections::HashMap, num::NonZeroU32, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{Mutex, OnceCell};

pub struct Torrents {
    dir: PathBuf,
    session: OnceCell<Arc<Session>>,
    ids: Mutex<HashMap<String, usize>>,
}

impl Torrents {
    pub fn new(data_dir: PathBuf) -> Self {
        Torrents { dir: data_dir, session: OnceCell::new(), ids: Mutex::new(HashMap::new()) }
    }

    async fn session(&self) -> Result<Arc<Session>> {
        let s = self
            .session
            .get_or_try_init(|| async {
                let opts = SessionOptions { listen_port_range: Some(42000..42100), ..Default::default() };
                Session::new_with_opts(self.dir.join("torrent-default"), opts).await
            })
            .await?;
        Ok(s.clone())
    }

    pub async fn forget(&self, url: &str, delete_files: bool) -> Result<()> {
        let id = self.ids.lock().await.remove(url);
        if let (Some(id), Some(s)) = (id, self.session.get()) {
            s.delete(TorrentIdOrHash::Id(id), delete_files).await?;
        }
        Ok(())
    }
}

pub async fn run(eng: &Arc<Engine>, d: &Download, job: &Arc<Job>) -> Result<()> {
    let s = eng.torrents.session().await?;
    std::fs::create_dir_all(&d.save_dir)?;
    let mut opts = AddTorrentOptions { output_folder: Some(d.save_dir.clone()), overwrite: true, ..Default::default() };
    if d.speed_limit > 0 {
        opts.ratelimits.download_bps = NonZeroU32::new(d.speed_limit.min(u32::MAX as i64) as u32);
    }
    eng.emit_progress(&ProgressEvent {
        id: d.id, downloaded: 0, size: None, speed: 0.0, eta: None, pieces: vec![], phase: "Finding peers".into(),
    });
    let add = tokio::select! {
        r = s.add_torrent(AddTorrent::from_url(d.url.clone()), Some(opts)) => r?,
        _ = job.cancel.cancelled() => return Ok(()),
    };
    let (tid, handle) = match add {
        AddTorrentResponse::Added(i, h) | AddTorrentResponse::AlreadyManaged(i, h) => (i, h),
        AddTorrentResponse::ListOnly(_) => bail!("The torrent could not be started"),
    };
    eng.torrents.ids.lock().await.insert(d.url.clone(), tid);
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
            phase: if total == 0 { "Getting the file list".into() } else { format!("Receiving from {peers} peers") },
        });
        let _ = eng.db.set_progress(d.id, got, size);
        if st.finished {
            break;
        }
    }
    // stop sharing and let go of the files
    let _ = s.delete(TorrentIdOrHash::Id(tid), false).await;
    eng.torrents.ids.lock().await.remove(&d.url);
    let fresh = eng.db.get(d.id)?;
    eng.db.set_checksum(d.id, Some("torrent"), None, Some("ok"))?; // every piece was hash-checked on arrival
    eng.db.set_status(d.id, "done", None)?;
    eng.changed();
    eng.after_done(&fresh, &PathBuf::from(&fresh.save_dir).join(&fresh.file_name));
    Ok(())
}
