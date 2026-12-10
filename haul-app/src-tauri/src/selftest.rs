//! A self-test used while developing: `HAUL_SELFTEST="url1|url2"` downloads each link with the
//! real engine (pausing and resuming the first one midway), writes a report, then quits.

use crate::{
    checksum,
    engine::{AddRequest, Engine},
    resolver,
};
use serde_json::json;
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::{Duration, Instant}};

/// What the window reported back in the "@launch" self-test.
static NOTES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[tauri::command]
pub fn selftest_note(v: String) {
    NOTES.lock().unwrap().push(v);
}

/// `HAUL_SELFTEST=@launch`, with a .torrent path or magnet link on the command line: checks the
/// window opened its save window for it, and checks the Windows file-type keys in a scratch tree.
async fn launch_check(eng: Arc<Engine>, out: String) {
    use tauri::Manager;
    let queued = eng.app.state::<crate::Launch>().0.lock().unwrap().clone();
    tokio::time::sleep(Duration::from_secs(6)).await;
    if let Some(w) = eng.app.get_webview_window("main") {
        let _ = w.eval(
            "window.__TAURI__.core.invoke('selftest_note', { v: JSON.stringify({                open: !document.querySelector('#addDlg').hidden,                link: document.querySelector('#addUrl').value,                name: document.querySelector('#addName').value,                source: document.querySelector('#addSource').textContent }) })",
        );
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let left = eng.app.state::<crate::Launch>().0.lock().unwrap().len();

    let exe = std::env::current_exe().unwrap();
    let p = crate::assoc::Paths {
        classes: r"Software\HaulSelftest\Classes".into(),
        app: r"Software\HaulSelftest\Capabilities".into(),
        registered: r"Software\HaulSelftest\RegisteredApplications".into(),
    };
    // HAUL_SELFTEST_OTHER: another torrent app already opens both; Haul must leave them to it
    #[cfg(windows)]
    if std::env::var_os("HAUL_SELFTEST_OTHER").is_some() {
        use winreg::{enums::*, RegKey};
        let cu = RegKey::predef(HKEY_CURRENT_USER);
        let set = |k: &str, v: &str| cu.create_subkey(k).and_then(|(k, _)| k.set_value("", &v)).unwrap();
        set(r"Software\HaulSelftest\Classes\.torrent", "Other.Torrent");
        set(r"Software\HaulSelftest\Classes\Other.Torrent\shell\open\command", r#""C:\Other\other.exe" "%1""#);
        set(r"Software\HaulSelftest\Classes\magnet\shell\open\command", r#""C:\Other\other.exe" "%1""#);
    }
    let reg = crate::assoc::register(&p, &exe).map_err(|e| e.to_string());
    #[cfg(windows)]
    let keys = {
        use winreg::{enums::*, RegKey};
        let cu = RegKey::predef(HKEY_CURRENT_USER);
        let get = |k: &str, v: &str| cu.open_subkey(k).and_then(|k| k.get_value::<String, _>(v)).ok();
        json!({
            "torrent_default": get(r"Software\HaulSelftest\Classes\.torrent", ""),
            "torrent_cmd": get(r"Software\HaulSelftest\Classes\Haul.Torrent\shell\open\command", ""),
            "magnet_cmd": get(r"Software\HaulSelftest\Classes\magnet\shell\open\command", ""),
            "registered": get(r"Software\HaulSelftest\RegisteredApplications", "Haul"),
        })
    };
    #[cfg(not(windows))]
    let keys = json!({});
    let unreg = crate::assoc::unregister(&p, &exe).map_err(|e| e.to_string());
    #[cfg(windows)]
    let after = {
        use winreg::{enums::*, RegKey};
        let cu = RegKey::predef(HKEY_CURRENT_USER);
        let gone = |k: &str| cu.open_subkey(k).is_err();
        let r = json!({
            "haul_torrent_gone": gone(r"Software\HaulSelftest\Classes\Haul.Torrent"),
            "magnet_gone": gone(r"Software\HaulSelftest\Classes\magnet"),
            "caps_gone": gone(r"Software\HaulSelftest\Capabilities"),
        });
        let _ = cu.delete_subkey_all(r"Software\HaulSelftest");
        r
    };
    #[cfg(not(windows))]
    let after = json!({});
    let report = json!({
        "queued_at_start": queued, "left_in_queue": left, "window": *NOTES.lock().unwrap(),
        "register": reg.map(|s| json!(s)).unwrap_or_else(|e| json!(e)), "keys": keys,
        "unregister": unreg.is_ok(), "after_unregister": after,
    });
    let _ = std::fs::write(&out, serde_json::to_string_pretty(&report).unwrap());
    eng.app.exit(0);
}

/// `HAUL_SELFTEST=@resume`: carry on the unfinished torrent left in the data folder by an earlier
/// run, and time how long it checks its data before receiving again.
async fn resume_check(eng: Arc<Engine>, out: String) {
    use tauri::Listener;
    let Some(d) = eng.db.list().unwrap_or_default().into_iter().find(|d| d.kind == "torrent" && d.status != "done") else {
        let _ = std::fs::write(&out, r#"{"error":"no unfinished torrent to resume"}"#);
        eng.app.exit(0);
        return;
    };
    let id = d.id;
    let t0 = Instant::now();
    let phases: Arc<std::sync::Mutex<Vec<(f64, String, i64)>>> = Default::default();
    let ph = phases.clone();
    eng.app.listen("progress", move |e| {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(e.payload()) else { return };
        if v["id"].as_i64() != Some(id) {
            return;
        }
        let phase = v["phase"].as_str().unwrap_or("").split(" from ").next().unwrap_or("").to_string();
        let mut p = ph.lock().unwrap();
        if p.last().map(|l| &l.1) != Some(&phase) {
            p.push((t0.elapsed().as_secs_f64(), phase, v["downloaded"].as_i64().unwrap_or(0)));
        }
    });
    let _ = eng.resume(id);
    let _ = eng.start_now(id);
    let mut live_at = None;
    while t0.elapsed() < Duration::from_secs(240) {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let p = phases.lock().unwrap().clone();
        if let Some(l) = p.iter().find(|x| x.1.starts_with("Receiving")) {
            live_at.get_or_insert(l.0);
            if eng.db.get(id).map(|r| r.downloaded > d.downloaded + 5_000_000).unwrap_or(false) {
                break;
            }
        }
    }
    let now = eng.db.get(id).ok();
    let report = json!({
        "file": d.file_name, "size": d.size, "downloaded_before": d.downloaded,
        "phases": *phases.lock().unwrap(), "receiving_after_seconds": live_at,
        "downloaded_now": now.as_ref().map(|r| r.downloaded), "status_now": now.map(|r| r.status),
        "seconds_total": t0.elapsed().as_secs_f64(), "speed_limit": d.speed_limit,
    });
    let _ = std::fs::write(&out, serde_json::to_string_pretty(&report).unwrap());
    let _ = eng.pause(id);
    tokio::time::sleep(Duration::from_secs(2)).await;
    eng.app.exit(0);
}

pub async fn run(eng: Arc<Engine>, urls: String) {
    let out = std::env::var("HAUL_SELFTEST_OUT").unwrap_or_else(|_| "haul-selftest.json".into());
    // HAUL_SELFTEST_SET="seed=1,seed_ratio=1": settings for this run
    for kv in std::env::var("HAUL_SELFTEST_SET").unwrap_or_default().split(',').filter(|s| !s.is_empty()) {
        if let Some((k, v)) = kv.split_once('=') {
            let _ = eng.db.set_setting(k.trim(), v.trim());
        }
    }
    // what the "seeding" events said, for HAUL_SELFTEST_LINGER below
    let seeds: Arc<std::sync::Mutex<Vec<(f64, serde_json::Value)>>> = Default::default();
    {
        use tauri::Listener;
        let (seeds, t0) = (seeds.clone(), Instant::now());
        eng.app.listen("seeding", move |e| {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(e.payload()) {
                seeds.lock().unwrap().push((t0.elapsed().as_secs_f64(), v));
            }
        });
    }
    if urls == "@launch" {
        return launch_check(eng, out).await;
    }
    if urls == "@resume" {
        return resume_check(eng, out).await;
    }
    // `@inspect:<magnet or link>`: what the save window would list for it
    #[cfg(feature = "torrent")]
    if let Some(url) = urls.strip_prefix("@inspect:") {
        let t0 = Instant::now();
        let r = crate::torrent::inspect(&eng, url, &HashMap::new()).await;
        let _ = std::fs::write(&out, serde_json::to_string_pretty(&json!({
            "meta": r.map_err(|e| format!("{e:#}")), "seconds": t0.elapsed().as_secs_f64(),
            "peer_hints": crate::torrent::selftest_peer_hints(&eng).await,
        })).unwrap());
        eng.app.exit(0);
        return;
    }
    // `@seed:<file.torrent>|<folder>|<seconds>`: share a torrent for another self-test to download
    #[cfg(feature = "torrent")]
    if let Some(rest) = urls.strip_prefix("@seed:") {
        let p: Vec<&str> = rest.split('|').collect();
        let r = crate::torrent::selftest_seed(&eng, p[0], p[1], p.get(2).and_then(|n| n.parse().ok()).unwrap_or(60)).await;
        let _ = std::fs::write(&out, json!({ "seed": r.map_err(|e| format!("{e:#}")) }).to_string());
        eng.app.exit(0);
        return;
    }
    // `@remove`: right after a restart, before any torrent ran, remove the unfinished torrent with
    // its files, and check that the files and librqbit's record of it are gone
    if urls == "@remove" {
        let rows = eng.db.list().unwrap_or_default();
        let report = match rows.into_iter().find(|d| d.kind == "torrent" && d.status != "done") {
            None => json!({"error": "no unfinished torrent"}),
            Some(d) => {
                let file = PathBuf::from(&d.save_dir).join(&d.file_name);
                let before = file.exists();
                let r = eng.remove(d.id, true).await.map_err(|e| format!("{e:#}"));
                tokio::time::sleep(Duration::from_secs(6)).await;
                let state = eng.data_dir.join("torrent-state").join("session.json");
                json!({
                    "file": file, "existed_before": before, "exists_after": file.exists(),
                    "remove": r.is_ok(), "row_gone": eng.db.get(d.id).is_err(),
                    "state_after": std::fs::read_to_string(&state).unwrap_or_default(),
                    "state_files": std::fs::read_dir(eng.data_dir.join("torrent-state")).map(|r| r.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect::<Vec<_>>()).unwrap_or_default(),
                })
            }
        };
        let _ = std::fs::write(&out, serde_json::to_string_pretty(&report).unwrap());
        eng.app.exit(0);
        return;
    }
    let dir = std::env::var("HAUL_SELFTEST_DIR").ok();
    let mut report = Vec::new();
    let client = crate::engine::make_client(&HashMap::new()).unwrap();
    // HAUL_SELFTEST_KEY: anchor the trial with the license server, activate with this key, report both
    if let Ok(key) = std::env::var("HAUL_SELFTEST_KEY") {
        crate::license::sync(&eng).await;
        let before = eng.license.status();
        let trial_token = eng.db.setting("lic_trial_token").is_some();
        let act = crate::license::activate(&eng, &key).await;
        report.push(json!({"license": {"before": before, "trial_token_stored": trial_token, "activate": act, "after": eng.license.status()}}));
    }
    for (n, raw) in urls.split('|').filter(|s| !s.is_empty()).enumerate() {
        let t0 = Instant::now();
        // a .torrent file on this computer, as the "Open .torrent" button sends it
        #[cfg(feature = "torrent")]
        let mut local_headers = HashMap::new();
        #[cfg(feature = "torrent")]
        let raw = if raw.to_ascii_lowercase().ends_with(".torrent") && std::path::Path::new(raw).is_file() {
            match crate::torrent::import_local(&eng, raw) {
                Ok(m) => {
                    local_headers.insert(crate::torrent::FILE_KEY.to_string(), m.torrent_file);
                    // HAUL_SELFTEST_ONLY="[1]": download only these files of it, as picked in the save window
                    if let Ok(only) = std::env::var("HAUL_SELFTEST_ONLY") {
                        local_headers.insert(crate::torrent::ONLY_FILES_KEY.to_string(), only);
                    }
                    report.push(json!({"file_list": m.file_list}));
                    Box::leak(m.magnet.into_boxed_str()) as &str
                }
                Err(e) => {
                    report.push(json!({"input": raw, "error": format!("open: {e:#}")}));
                    continue;
                }
            }
        } else {
            raw
        };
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
            #[cfg(feature = "torrent")]
            headers: local_headers,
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
            // HAUL_SELFTEST_PARTIAL=bytes: enough to show it works; stop there instead of finishing
            let partial = std::env::var("HAUL_SELFTEST_PARTIAL").ok().and_then(|v| v.parse::<i64>().ok());
            if partial.is_some_and(|p| d.downloaded >= p) {
                report.push(json!({
                    "input": raw, "source": r.source, "kind": d.kind, "status": d.status, "file": d.file_name,
                    "save_dir": d.save_dir, "size": d.size, "downloaded": d.downloaded, "headers": d.headers,
                    "partial": true, "seconds": t0.elapsed().as_secs_f64(),
                }));
                // HAUL_SELFTEST_KEEP: quit with the download unfinished, as a user closing Haul would
                if std::env::var_os("HAUL_SELFTEST_KEEP").is_some() {
                    let _ = std::fs::write(&out, serde_json::to_string_pretty(&report).unwrap());
                    eng.app.exit(0);
                    return;
                }
                let _ = eng.remove(id, true).await;
                break;
            }
            if t0.elapsed() > Duration::from_secs(600) {
                report.push(json!({"input": raw, "error": "timeout", "downloaded": d.downloaded}));
                break;
            }
        }
    }
    let _ = std::fs::write(&out, serde_json::to_string_pretty(&report).unwrap());
    // HAUL_SELFTEST_LINGER=seconds: stay up after the downloads (to keep sharing), then add
    // what sharing did to the report
    if let Some(secs) = std::env::var("HAUL_SELFTEST_LINGER").ok().and_then(|v| v.parse::<u64>().ok()) {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(secs) {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if seeds.lock().unwrap().last().is_some_and(|(_, v)| v["stopped"] == true) {
                break;
            }
        }
        let s = seeds.lock().unwrap();
        let (first, last) = (s.first().cloned(), s.last().cloned());
        let _ = std::fs::write(&out, serde_json::to_string_pretty(&json!({
            "downloads": report, "seeding_events": s.len(), "first_seeding": first, "last_seeding": last,
            "lingered_seconds": t0.elapsed().as_secs_f64(),
        })).unwrap());
    }
    eng.app.exit(0);
}
