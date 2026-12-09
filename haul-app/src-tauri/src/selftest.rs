//! A self-test used while developing: `HAUL_SELFTEST="url1|url2"` downloads each link with the
//! real engine (pausing and resuming the first one midway), writes a report, then quits.

use crate::{
    checksum,
    engine::{AddRequest, Engine},
    resolver,
};
use serde_json::json;
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::{Duration, Instant}};

pub async fn run(eng: Arc<Engine>, urls: String) {
    let out = std::env::var("HAUL_SELFTEST_OUT").unwrap_or_else(|_| "haul-selftest.json".into());
    let dir = std::env::var("HAUL_SELFTEST_DIR").ok();
    let mut report = Vec::new();
    let client = crate::engine::make_client(&HashMap::new()).unwrap();
    for (n, raw) in urls.split('|').filter(|s| !s.is_empty()).enumerate() {
        let t0 = Instant::now();
        let r = match resolver::resolve(&client, raw).await {
            Ok(r) => r,
            Err(e) => {
                report.push(json!({"input": raw, "error": format!("resolve: {e:#}")}));
                continue;
            }
        };
        let url = r.choices.first().map(|c| c.url.clone()).unwrap_or(r.url.clone());
        let add = eng.add(AddRequest {
            url: url.clone(), kind: Some(r.kind.clone()), save_dir: dir.clone(), start: true, allow_duplicate: true,
            file_name: r.choices.first().map(|c| c.name.clone()),
            // HAUL_SELFTEST_MIRRORS="url url": other links to the same file, for every download
            mirrors: std::env::var("HAUL_SELFTEST_MIRRORS").map(|m| vec![m]).unwrap_or_default(),
            ..Default::default()
        });
        let id = match add {
            Ok(a) => a.id.unwrap(),
            Err(e) => {
                report.push(json!({"input": raw, "error": format!("add: {e:#}")}));
                continue;
            }
        };
        let mut paused_once = n != 0;
        let mut max_pieces = 0usize;
        loop {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let d = eng.db.get(id).unwrap();
            max_pieces = max_pieces.max(eng.db.segments(id).map(|s| s.len()).unwrap_or(0));
            if !paused_once && d.status == "running" && d.downloaded > 0 && t0.elapsed() > Duration::from_millis(1500) {
                paused_once = true;
                let _ = eng.pause(id);
                tokio::time::sleep(Duration::from_millis(1200)).await;
                let _ = eng.resume(id);
            }
            if matches!(d.status.as_str(), "done" | "error") && d.checksum_state.as_deref() != Some("checking") {
                let path = PathBuf::from(&d.save_dir).join(&d.file_name);
                let len = std::fs::metadata(&path).map(|m| m.len()).ok();
                let sha = if d.status == "done" && d.kind != "torrent" { checksum::file_hash(&path, "sha256").await.ok() } else { None };
                report.push(json!({
                    "input": raw, "source": r.source, "kind": d.kind, "status": d.status, "error": d.error,
                    "file": d.file_name, "size": d.size, "on_disk": len, "resumable": d.resumable,
                    "connections": d.connections, "max_pieces": max_pieces, "paused_and_resumed": n == 0,
                    "checksum_algo": d.checksum_algo, "checksum_state": d.checksum_state, "sha256": sha,
                    "seconds": t0.elapsed().as_secs_f64(),
                }));
                break;
            }
            if t0.elapsed() > Duration::from_secs(600) {
                report.push(json!({"input": raw, "error": "timeout", "downloaded": d.downloaded}));
                break;
            }
        }
    }
    let _ = std::fs::write(&out, serde_json::to_string_pretty(&report).unwrap());
    eng.app.exit(0);
}
