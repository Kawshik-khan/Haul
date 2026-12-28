//! Video pages: native Rust HLS/DASH + MP4 muxer and YouTube InnerTube/browser-sniffed fast-path
//! work out of the box with zero external tools. yt-dlp and ffmpeg remain available as optional
//! fallbacks for extra sites.

use crate::{
    db::Download,
    engine::{Engine, Job, Piece, ProgressEvent},
    stream, youtube,
};
use anyhow::{anyhow, bail, Context, Result};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tauri::Emitter;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

#[cfg(desktop)]
const YTDLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
#[cfg(desktop)]
const FFMPEG_URL: &str = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip";

#[allow(dead_code)]
pub fn bin_dir(eng: &Engine) -> PathBuf {
    eng.data_dir.join("bin")
}

#[cfg(desktop)]
fn on_path(exe: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(exe)).find(|f| f.is_file()))
}

pub fn ytdlp(eng: &Engine) -> Option<PathBuf> {
    #[cfg(mobile)]
    {
        let _ = eng;
        return None;
    }
    #[cfg(desktop)]
    {
        let own = bin_dir(eng).join("yt-dlp.exe");
        if own.is_file() { Some(own) } else { on_path("yt-dlp.exe") }
    }
}

pub fn ffmpeg(eng: &Engine) -> Option<PathBuf> {
    #[cfg(mobile)]
    {
        let _ = eng;
        return None;
    }
    #[cfg(desktop)]
    {
        let own = bin_dir(eng).join("ffmpeg.exe");
        if own.is_file() { Some(own) } else { on_path("ffmpeg.exe") }
    }
}

#[derive(Serialize)]
pub struct Tools {
    pub ytdlp: Option<String>,
    pub ffmpeg: Option<String>,
}

pub fn tools(eng: &Engine) -> Tools {
    Tools {
        ytdlp: ytdlp(eng).map(|p| p.to_string_lossy().into_owned()),
        ffmpeg: ffmpeg(eng).map(|p| p.to_string_lossy().into_owned()),
    }
}

fn cmd(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    c.env("PYTHONIOENCODING", "utf-8").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // no console window
    c
}

#[derive(Serialize, Clone)]
struct ToolProgress {
    tool: String,
    got: u64,
    total: Option<u64>,
    phase: String,
}

/// Download yt-dlp or ffmpeg into Haul's own folder (desktop only).
pub async fn install(eng: &Arc<Engine>, tool: &str) -> Result<()> {
    #[cfg(mobile)]
    {
        let _ = (eng, tool);
        bail!("Built-in YouTube, HLS, DASH and MP4 engine is already active on mobile");
    }
    #[cfg(desktop)]
    {
    let dir = bin_dir(eng);
    tokio::fs::create_dir_all(&dir).await?;
    let (url, file) = match tool {
        "yt-dlp" => (YTDLP_URL, dir.join("yt-dlp.exe.part")),
        "ffmpeg" => (FFMPEG_URL, dir.join("ffmpeg.zip.part")),
        _ => bail!("Unknown tool {tool}"),
    };
    let client = crate::engine::make_client(&HashMap::new())?;
    let resp = client.get(url).send().await?.error_for_status()?;
    let total = resp.content_length();
    let mut f = tokio::fs::File::create(&file).await?;
    let mut got = 0u64;
    let mut stream = resp.bytes_stream();
    let mut last = std::time::Instant::now();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        f.write_all(&chunk).await?;
        got += chunk.len() as u64;
        if last.elapsed() > Duration::from_millis(300) {
            last = std::time::Instant::now();
            let _ = eng.app.emit("tool-progress", ToolProgress { tool: tool.into(), got, total, phase: "Downloading".into() });
        }
    }
    f.flush().await?;
    drop(f);
    if tool == "yt-dlp" {
        tokio::fs::rename(&file, dir.join("yt-dlp.exe")).await?;
    } else {
        let _ = eng.app.emit("tool-progress", ToolProgress { tool: tool.into(), got, total, phase: "Unpacking".into() });
        let (zip_path, out) = (file.clone(), dir.clone());
        tokio::task::spawn_blocking(move || -> Result<()> {
            let mut z = zip::ZipArchive::new(std::fs::File::open(&zip_path)?)?;
            for i in 0..z.len() {
                let mut e = z.by_index(i)?;
                let name = e.name().rsplit('/').next().unwrap_or("").to_string();
                if name == "ffmpeg.exe" || name == "ffprobe.exe" {
                    let mut o = std::fs::File::create(out.join(&name))?;
                    std::io::copy(&mut e, &mut o)?;
                }
            }
            Ok(())
        })
        .await??;
        let _ = tokio::fs::remove_file(&file).await;
    }
    let _ = eng.app.emit("tool-progress", ToolProgress { tool: tool.into(), got, total, phase: "Ready".into() });
    Ok(())
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct VideoOption {
    pub format: String,
    pub label: String,
    pub detail: String,
    pub size: Option<i64>,
}

#[derive(Serialize)]
pub struct VideoInfo {
    pub title: String,
    pub uploader: Option<String>,
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
    pub options: Vec<VideoOption>,
    pub has_ffmpeg: bool,
}

fn fsize(f: &Value) -> Option<i64> {
    f["filesize"].as_i64().or_else(|| f["filesize_approx"].as_i64()).or_else(|| f["filesize"].as_f64().map(|x| x as i64))
}

pub async fn probe(eng: &Arc<Engine>, url: &str, referer: Option<&str>) -> Result<VideoInfo> {
    probe_with_context(eng, url, referer, None, None, None).await
}

pub async fn probe_with_context(
    eng: &Arc<Engine>,
    url: &str,
    referer: Option<&str>,
    cookies: Option<&str>,
    user_agent: Option<&str>,
    sniffed: Option<&youtube::SniffedYouTube>,
) -> Result<VideoInfo> {
    let mut headers = HashMap::new();
    if let Some(r) = referer.filter(|r| r.starts_with("http")) {
        headers.insert("referer".into(), r.to_string());
    }
    if let Some(c) = cookies.filter(|c| !c.is_empty()) {
        headers.insert("cookie".into(), c.to_string());
    }
    if let Some(ua) = user_agent.filter(|u| !u.is_empty()) {
        headers.insert("user-agent".into(), ua.to_string());
    }

    // 1. Native HLS (.m3u8) / DASH (.mpd) fast-path: zero yt-dlp, zero ffmpeg
    if stream::looks_like_manifest_url(url) {
        return stream::probe_video_info(url, &headers).await;
    }

    // 2. Native YouTube fast-path (browser-sniffed + InnerTube): zero yt-dlp, zero ffmpeg
    if youtube::is_youtube_url(url) || sniffed.is_some() {
        match youtube::probe_native(url, sniffed).await {
            Ok(resolved) => return Ok(youtube::to_video_info(&resolved)),
            Err(native_err) => {
                // Fall back to yt-dlp only if it's already installed; otherwise surface native error
                if ytdlp(eng).is_some() {
                    if let Ok(info) = probe_ytdlp(eng, url, referer).await {
                        return Ok(info);
                    }
                }
                return Err(native_err);
            }
        }
    }

    // 3. Extensionless HLS/DASH URLs sniffed from browser tabs (e.g. /manifest?token=...)
    if let Ok(info) = stream::probe_video_info(url, &headers).await {
        return Ok(info);
    }

    // 4. Optional fallback to yt-dlp for other video websites (Instagram, TikTok, Vimeo HTML pages, etc.)
    probe_ytdlp(eng, url, referer).await
}

async fn probe_ytdlp(eng: &Arc<Engine>, url: &str, referer: Option<&str>) -> Result<VideoInfo> {
    let exe = ytdlp(eng).ok_or_else(|| anyhow!("NEED_YTDLP"))?;
    let mut c = cmd(&exe);
    c.args(["-J", "--no-playlist", "--no-warnings"]);
    if let Some(r) = referer.filter(|r| r.starts_with("http")) {
        c.args(["--referer", r]);
    }
    let out = tokio::time::timeout(Duration::from_secs(90), c.arg(url).output())
    .await
    .context("The video page took too long to answer")??;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().rev().find(|l| l.contains("ERROR")).unwrap_or("yt-dlp could not read this page");
        bail!("{}", line.trim_start_matches("ERROR: "));
    }
    let j: Value = serde_json::from_slice(&out.stdout)?;
    let has_ffmpeg = ffmpeg(eng).is_some();
    let formats = j["formats"].as_array().cloned().unwrap_or_default();
    let best_audio = formats
        .iter()
        .filter(|f| f["vcodec"].as_str() == Some("none") && f["acodec"].as_str().is_some_and(|a| a != "none"))
        .filter_map(fsize)
        .max()
        .unwrap_or(0);
    let mut heights: BTreeSet<i64> = BTreeSet::new();
    for f in &formats {
        if let Some(h) = f["height"].as_i64() {
            if f["vcodec"].as_str() != Some("none") && h >= 144 {
                heights.insert(h);
            }
        }
    }
    let mut options = Vec::new();
    for &h in heights.iter().rev() {
        if ![4320, 2160, 1440, 1080, 720, 480, 360, 240, 144].contains(&h) {
            continue;
        }
        let combined_only = |f: &&Value| f["acodec"].as_str().is_some_and(|a| a != "none");
        let at_h = formats.iter().filter(|f| f["height"].as_i64() == Some(h) && f["vcodec"].as_str() != Some("none"));
        let (format, size) = if has_ffmpeg {
            let v = at_h.filter_map(fsize).max();
            (format!("bv*[height<={h}]+ba/b[height<={h}]"), v.map(|v| v + best_audio))
        } else {
            let v: Vec<&Value> = at_h.filter(combined_only).collect();
            if v.is_empty() {
                continue;
            }
            (format!("b[height<={h}]"), v.iter().filter_map(|f| fsize(f)).max())
        };
        let label = match h { 4320 => "8K".into(), 2160 => "4K".into(), 1440 => "1440p".into(), _ => format!("{h}p") };
        options.push(VideoOption { format, label, detail: "Video and sound".into(), size });
    }
    if options.is_empty() && has_ffmpeg {
        options.push(VideoOption { format: "bv*+ba/b".into(), label: "Best".into(), detail: "Video and sound".into(), size: None });
    }
    options.push(VideoOption {
        format: "ba[ext=m4a]/ba".into(),
        label: "Sound only".into(),
        detail: "Audio track".into(),
        size: if best_audio > 0 { Some(best_audio) } else { None },
    });
    Ok(VideoInfo {
        title: j["title"].as_str().unwrap_or("Video").to_string(),
        uploader: j["uploader"].as_str().map(str::to_string),
        duration: j["duration"].as_f64(),
        thumbnail: j["thumbnail"].as_str().map(str::to_string),
        options,
        has_ffmpeg,
    })
}

fn num(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok()
}

fn looks_like_ytdlp_video_fmt(fmt: &str) -> bool {
    !fmt.is_empty() && !fmt.starts_with("native:") && !fmt.starts_with("ba")
}

pub async fn run(eng: &Arc<Engine>, d: &Download, job: &Arc<Job>) -> Result<()> {
    let fmt = d.format_id.as_deref().unwrap_or("");

    // 1. Native HLS / DASH + pure-Rust MP4 muxer (zero yt-dlp / zero ffmpeg)
    if fmt.starts_with("native:hls:") || fmt.starts_with("native:dash:") || stream::looks_like_manifest_url(&d.url) {
        return stream::run_native(eng, d, job).await;
    }

    // 2. Native YouTube fast-path (InnerTube + browser-sniffed + pure-Rust MP4 muxer)
    if fmt.starts_with("native:yt:") || (youtube::is_youtube_url(&d.url) && !looks_like_ytdlp_video_fmt(fmt)) {
        match youtube::run_native(eng, d, job).await {
            Ok(()) => return Ok(()),
            Err(e) if !job.cancel.is_cancelled() && ytdlp(eng).is_some() => {
                // Transparent fallback to yt-dlp if installed and native YouTube hit a restriction
                let _ = e;
                return run_ytdlp(eng, d, job).await;
            }
            Err(e) => return Err(e),
        }
    }

    // 3. Extensionless HLS/DASH URL when yt-dlp is not installed (or sniffed stream)
    if fmt.is_empty() {
        let headers: HashMap<String, String> = serde_json::from_str(&d.headers).unwrap_or_default();
        if stream::probe_manifest(&d.url, &headers).await.is_ok() {
            return stream::run_native(eng, d, job).await;
        }
    }

    // 4. Optional yt-dlp fallback for other sites
    run_ytdlp(eng, d, job).await
}

async fn run_ytdlp(eng: &Arc<Engine>, d: &Download, job: &Arc<Job>) -> Result<()> {
    // First exactly as the quality list was read: without the browser's cookies. Signed-in
    // YouTube cookies make yt-dlp see fewer formats, so the picked quality "is not available".
    // Cookies are used only when the site says it needs a signed-in user.
    match run_once(eng, d, job, false).await {
        Err(e) if has_cookie(d) && !job.cancel.is_cancelled() && needs_sign_in(&format!("{e:#}")) => run_once(eng, d, job, true).await,
        r => r,
    }
}

fn has_cookie(d: &Download) -> bool {
    serde_json::from_str::<HashMap<String, String>>(&d.headers)
        .map(|h| h.keys().any(|k| k.eq_ignore_ascii_case("cookie")))
        .unwrap_or(false)
}

fn needs_sign_in(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    ["sign in", "login", "log in", "cookies", "private video", "members", "confirm your age", "account"].iter().any(|w| e.contains(w))
}

async fn run_once(eng: &Arc<Engine>, d: &Download, job: &Arc<Job>, with_cookies: bool) -> Result<()> {
    let exe = ytdlp(eng).ok_or_else(|| anyhow!("yt-dlp is needed for video pages. Get it in Settings."))?;
    std::fs::create_dir_all(&d.save_dir)?;
    let headers: HashMap<String, String> = serde_json::from_str(&d.headers).unwrap_or_default();
    let mut c = cmd(&exe);
    // the picked quality first, then the best there is, rather than failing
    let fallback = if ffmpeg(eng).is_some() { "bv*+ba/b" } else { "b" };
    let fmt = match d.format_id.clone() {
        Some(f) if !f.ends_with(fallback) => format!("{f}/{fallback}"),
        Some(f) => f,
        None => fallback.to_string(),
    };
    let started = std::time::SystemTime::now();
    // --print below makes yt-dlp quiet, which also hides progress; --progress brings it back
    c.args(["-f", &fmt, "--newline", "--progress", "--no-playlist", "--no-warnings", "-N", "4", "--encoding", "utf-8"])
        .args(["-P", &d.save_dir, "-o", "%(title).150B.%(ext)s"])
        .args([
            "--progress-template",
            "download:HAULP %(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s",
        ])
        .args(["--print", "after_move:HAULF %(filepath)s", "--no-simulate"]);
    if let Some(ff) = ffmpeg(eng) {
        c.arg("--ffmpeg-location").arg(ff);
    }
    if d.speed_limit > 0 {
        c.args(["--limit-rate", &d.speed_limit.to_string()]);
    }
    for (k, v) in &headers {
        match k.to_ascii_lowercase().as_str() {
            "referer" => {
                c.args(["--referer", v]);
            }
            "cookie" | "user-agent" if with_cookies => {
                c.args(["--add-header", &format!("{k}:{v}")]);
            }
            _ => {}
        }
    }
    c.arg(&d.url);
    let mut child = c.spawn().context("Could not start yt-dlp")?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let err_task = tauri::async_runtime::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut last = Vec::new();
        while let Ok(Some(l)) = lines.next_line().await {
            if l.contains("ERROR") {
                last.push(l);
            }
        }
        last
    });
    let mut lines = BufReader::new(stdout).lines();
    let (mut offset, mut prev_dl, mut prev_total) = (0f64, 0f64, 0f64);
    let mut final_path: Option<PathBuf> = None;
    loop {
        let line = tokio::select! {
            l = lines.next_line() => l?,
            _ = job.cancel.cancelled() => {
                let _ = child.kill().await;
                return Ok(());
            }
        };
        let Some(line) = line else { break };
        if let Some(rest) = line.strip_prefix("HAULP ") {
            let p: Vec<&str> = rest.split('|').collect();
            let dl = p.first().and_then(|s| num(s)).unwrap_or(0.0);
            let total = p.get(1).and_then(|s| num(s)).or_else(|| p.get(2).and_then(|s| num(s))).unwrap_or(0.0);
            if dl + 1.0 < prev_dl {
                offset += prev_total.max(prev_dl); // next stream (sound after picture)
            }
            prev_dl = dl;
            prev_total = total;
            let speed = p.get(3).and_then(|s| num(s)).unwrap_or(0.0);
            let eta = p.get(4).and_then(|s| num(s));
            let got = (offset + dl) as i64;
            let size = if total > 0.0 { Some((offset + total) as i64) } else { None };
            eng.emit_progress(&ProgressEvent {
                id: d.id,
                downloaded: got,
                size,
                speed,
                eta,
                pieces: vec![Piece { w: 1.0, fill: if total > 0.0 { (dl / total) as f32 } else { 0.0 }, active: true, got }],
                phase: "Receiving data".into(),
            });
            if size.is_some() {
                let _ = eng.db.set_progress(d.id, got, size);
            }
        } else if let Some(p) = line.strip_prefix("HAULF ") {
            final_path = Some(PathBuf::from(p.trim()));
        } else if line.contains("[Merger]") || line.contains("[ExtractAudio]") {
            eng.emit_progress(&ProgressEvent {
                id: d.id, downloaded: (offset + prev_dl) as i64, size: None, speed: 0.0, eta: None,
                pieces: vec![], phase: "Joining video and sound".into(),
            });
        }
    }
    let status = child.wait().await?;
    let errs = err_task.await.unwrap_or_default();
    if !status.success() {
        let msg = errs.last().cloned().unwrap_or_else(|| format!("yt-dlp stopped with code {:?}", status.code()));
        bail!("{}", msg.trim_start_matches("ERROR: "));
    }
    let mut path = final_path.ok_or_else(|| anyhow!("yt-dlp finished but did not say where the file is"))?;
    if !path.exists() {
        // a console that mangles non-English names: take the file this run just wrote
        if let Some(found) = newest_since(&d.save_dir, path.extension().and_then(|e| e.to_str()), started) {
            path = found;
        }
    }
    let size = std::fs::metadata(&path).map(|m| m.len() as i64).ok();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    eng.db.set_file_name(d.id, &name)?;
    eng.db.set_progress(d.id, size.unwrap_or(0), size)?;
    let mut d2 = eng.db.get(d.id)?;
    d2.file_name = name;
    eng.finish(&d2, &path, None).await
}

fn newest_since(dir: &str, ext: Option<&str>, since: std::time::SystemTime) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            let m = e.metadata().ok()?;
            let t = m.modified().ok()?;
            let same_ext = ext.map_or(true, |x| p.extension().and_then(|e| e.to_str()).is_some_and(|y| y.eq_ignore_ascii_case(x)));
            (m.is_file() && same_ext && t >= since).then_some((t, p))
        })
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p)
}
