//! Native YouTube fast-path: browser-sniffed streams + multi-client InnerTube API
//! + chunked parallel downloader + pure-Rust MP4 muxer (zero yt-dlp, zero ffmpeg).

use crate::{
    db::Download,
    engine::{make_client, Engine, Job, Piece, ProgressEvent},
    mp4mux, stream, util,
    video::{VideoInfo, VideoOption},
};
use anyhow::{anyhow, bail, Context, Result};
use futures_util::StreamExt;
use reqwest::{header, Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fs::OpenOptions,
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use url::Url;

/// Chunk size for `googlevideo.com` ranged requests (~8 MiB avoids YouTube's single-stream throttle).
const YT_CHUNK_BYTES: u64 = 8 * 1024 * 1024;

// ============================================================================
// URL Recognition & Video ID Extraction
// ============================================================================

pub fn is_youtube_url(url: &str) -> bool {
    extract_video_id(url).is_some()
}

pub fn extract_video_id(input: &str) -> Option<String> {
    let u = Url::parse(input.trim()).ok()?;
    let host = u.host_str()?.trim_start_matches("www.").to_ascii_lowercase();
    let is_yt = host == "youtube.com"
        || host == "m.youtube.com"
        || host == "music.youtube.com"
        || host == "youtube-nocookie.com"
        || host == "youtu.be";
    if !is_yt {
        return None;
    }
    let segs: Vec<&str> = u.path_segments().map(|s| s.filter(|p| !p.is_empty()).collect()).unwrap_or_default();
    if host == "youtu.be" {
        return segs.first().copied().filter(|id| valid_video_id(id)).map(str::to_string);
    }
    if matches!(segs.first().copied(), Some("shorts" | "embed" | "live" | "v")) {
        if let Some(id) = segs.get(1).copied().filter(|id| valid_video_id(id)) {
            return Some(id.to_string());
        }
    }
    if let Some((_, v)) = u.query_pairs().find(|(k, _)| k == "v") {
        if valid_video_id(&v) {
            return Some(v.into_owned());
        }
    }
    None
}

fn valid_video_id(s: &str) -> bool {
    s.len() == 11 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

// ============================================================================
// Browser-Sniffed Stream Payloads (from Chrome/Edge Extension)
// ============================================================================

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct SniffedStream {
    pub url: String,
    #[serde(default)]
    pub itag: Option<u32>,
    #[serde(default)]
    pub mime: Option<String>,
    #[serde(default)]
    pub width: Option<u16>,
    #[serde(default)]
    pub height: Option<u16>,
    #[serde(default)]
    pub fps: Option<u32>,
    #[serde(default)]
    pub bitrate: Option<u64>,
    #[serde(default)]
    pub content_length: Option<i64>,
    #[serde(default)]
    pub has_video: bool,
    #[serde(default)]
    pub has_audio: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct SniffedYouTube {
    #[serde(default)]
    pub video_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub uploader: Option<String>,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub thumbnail: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub cookies: Option<String>,
    #[serde(default)]
    pub hls_manifest_url: Option<String>,
    #[serde(default)]
    pub dash_manifest_url: Option<String>,
    #[serde(default)]
    pub streams: Vec<SniffedStream>,
}

/// Clean a Chrome-sniffed `googlevideo.com/videoplayback` URL so it can be downloaded cleanly
/// from byte 0..end. Returns `None` for SABR/UMP protobuf streams that cannot be range-fetched.
pub fn normalize_googlevideo_url(raw: &str) -> Option<String> {
    let mut u = Url::parse(raw).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    if !host.ends_with("googlevideo.com") {
        return Some(raw.to_string());
    }
    // Skip UMP/SABR multiplexed binary streams (they are not plain MP4/WebM byte streams)
    let is_ump = u.query_pairs().any(|(k, v)| (k == "ump" && v == "1") || (k == "sabr" && v == "1"));
    if is_ump {
        return None;
    }
    let kept: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| !matches!(k.as_ref(), "range" | "rn" | "rbuf" | "alr" | "cver"))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    u.query_pairs_mut().clear().extend_pairs(kept);
    Some(u.to_string())
}

// ============================================================================
// Resolved Stream Representation & Probe Cache
// ============================================================================

#[derive(Clone, Debug)]
pub struct MediaStream {
    pub itag: u32,
    pub url: String,
    pub mime: String,
    pub is_mp4: bool,
    pub is_video: bool,
    pub is_audio: bool,
    #[allow(dead_code)]
    pub width: u16,
    pub height: u16,
    pub fps: u32,
    pub bitrate: u64,
    pub content_length: Option<i64>,
    pub user_agent: String,
    pub cookies: Option<String>,
    pub from_browser: bool,
}

#[derive(Clone, Debug)]
pub enum ChosenPlan {
    /// Progressive single-file MP4 (already has video + audio)
    Progressive(MediaStream),
    /// Adaptive video MP4 + adaptive audio M4A -> parallel download + pure-Rust MP4 muxer!
    Mux { video: MediaStream, audio: MediaStream },
    /// Audio-only M4A/MP4
    AudioOnly(MediaStream),
    /// YouTube HLS manifest variant (e.g. from IOS InnerTube client)
    Hls { manifest_url: String, format_id: String, user_agent: String, size_est: Option<i64> },
}

#[derive(Clone, Debug)]
pub struct ResolvedYouTube {
    #[allow(dead_code)]
    pub video_id: String,
    pub title: String,
    pub uploader: Option<String>,
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
    pub options: Vec<(VideoOption, ChosenPlan)>,
}

struct CachedEntry {
    at: Instant,
    data: ResolvedYouTube,
}

fn cache() -> &'static Mutex<HashMap<String, CachedEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(video_id: &str) -> Option<ResolvedYouTube> {
    let mut map = cache().lock().unwrap();
    map.retain(|_, v| v.at.elapsed() < Duration::from_secs(20 * 60));
    map.get(video_id).map(|e| e.data.clone())
}

fn cache_put(video_id: &str, data: ResolvedYouTube) {
    let mut map = cache().lock().unwrap();
    if map.len() > 64 {
        map.retain(|_, v| v.at.elapsed() < Duration::from_secs(20 * 60));
    }
    map.insert(video_id.to_string(), CachedEntry { at: Instant::now(), data });
}

// ============================================================================
// Multi-Client YouTube InnerTube API (Pure Rust)
// ============================================================================

struct ClientProfile {
    name: &'static str,
    version: &'static str,
    client_id: &'static str,
    user_agent: &'static str,
    os_name: Option<&'static str>,
    os_version: Option<&'static str>,
    device_make: Option<&'static str>,
    device_model: Option<&'static str>,
    android_sdk: Option<u32>,
    is_embedded: bool,
}

const CLIENTS: &[ClientProfile] = &[
    // 1. ANDROID_VR: returns direct unencrypted MP4 adaptive streams (up to 4K/8K) with no JS cipher
    ClientProfile {
        name: "ANDROID_VR",
        version: "1.65.10",
        client_id: "28",
        user_agent: "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
        os_name: Some("Android"),
        os_version: Some("12L"),
        device_make: Some("Oculus"),
        device_model: Some("Quest 3"),
        android_sdk: Some(32),
        is_embedded: false,
    },
    // 2. IOS: returns direct MP4 adaptive streams + HLS manifest URL
    ClientProfile {
        name: "IOS",
        version: "20.10.4",
        client_id: "5",
        user_agent: "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
        os_name: Some("iPhone"),
        os_version: Some("18.3.2.22D82"),
        device_make: Some("Apple"),
        device_model: Some("iPhone16,2"),
        android_sdk: None,
        is_embedded: false,
    },
    // 3. TVHTML5_SIMPLY_EMBEDDED_PLAYER: works well for age-gated / embedded videos
    ClientProfile {
        name: "TVHTML5_SIMPLY_EMBEDDED_PLAYER",
        version: "2.0",
        client_id: "85",
        user_agent: "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/Version",
        os_name: None,
        os_version: None,
        device_make: None,
        device_model: None,
        android_sdk: None,
        is_embedded: true,
    },
    // 4. WEB_EMBEDDED_PLAYER: reliable progressive + adaptive fallback
    ClientProfile {
        name: "WEB_EMBEDDED_PLAYER",
        version: "1.20250310.01.00",
        client_id: "56",
        user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36",
        os_name: None,
        os_version: None,
        device_make: None,
        device_model: None,
        android_sdk: None,
        is_embedded: true,
    },
    // 5. ANDROID: mobile app fallback
    ClientProfile {
        name: "ANDROID",
        version: "20.10.38",
        client_id: "3",
        user_agent: "com.google.android.youtube/20.10.38 (Linux; U; Android 15; Pixel 9 Pro) gzip",
        os_name: Some("Android"),
        os_version: Some("15"),
        device_make: Some("Google"),
        device_model: Some("Pixel 9 Pro"),
        android_sdk: Some(35),
        is_embedded: false,
    },
];

async fn fetch_visitor_data(client: &Client) -> Option<String> {
    static VISITOR: OnceLock<Mutex<Option<(Instant, String)>>> = OnceLock::new();
    let slot = VISITOR.get_or_init(|| Mutex::new(None));
    if let Some((t, v)) = slot.lock().unwrap().as_ref() {
        if t.elapsed() < Duration::from_secs(3600) {
            return Some(v.clone());
        }
    }
    let resp = tokio::time::timeout(
        Duration::from_secs(5),
        client
            .get("https://www.youtube.com/sw.js_data")
            .header(header::USER_AGENT, crate::engine::UA)
            .send(),
    )
    .await
    .ok()?
    .ok()?;
    let text = resp.text().await.ok()?;
    let trimmed = text.trim_start_matches(")]}'").trim();
    let v: Value = serde_json::from_str(trimmed).ok()?;
    let vd = v.pointer("/0/2/0/0/13").and_then(|x| x.as_str())?.to_string();
    if !vd.is_empty() {
        *slot.lock().unwrap() = Some((Instant::now(), vd.clone()));
        return Some(vd);
    }
    None
}

async fn call_innertube(client: &Client, profile: &ClientProfile, video_id: &str, visitor_data: Option<&str>) -> Result<Value> {
    let mut cobj = json!({
        "clientName": profile.name,
        "clientVersion": profile.version,
        "hl": "en",
        "gl": "US",
    });
    if let Some(vd) = visitor_data {
        cobj["visitorData"] = json!(vd);
    }
    if let Some(v) = profile.os_name {
        cobj["osName"] = json!(v);
    }
    if let Some(v) = profile.os_version {
        cobj["osVersion"] = json!(v);
    }
    if let Some(v) = profile.device_make {
        cobj["deviceMake"] = json!(v);
    }
    if let Some(v) = profile.device_model {
        cobj["deviceModel"] = json!(v);
    }
    if let Some(v) = profile.android_sdk {
        cobj["androidSdkVersion"] = json!(v);
    }

    let mut ctx = json!({ "client": cobj });
    if profile.is_embedded {
        ctx["thirdParty"] = json!({ "embedUrl": format!("https://www.youtube.com/watch?v={video_id}") });
    }
    let body = json!({
        "videoId": video_id,
        "context": ctx,
        "contentCheckOk": true,
        "racyCheckOk": true,
    });

    let mut req = client
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header(header::USER_AGENT, profile.user_agent)
        .header("X-YouTube-Client-Name", profile.client_id)
        .header("X-YouTube-Client-Version", profile.version)
        .header(header::ORIGIN, "https://www.youtube.com")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(vd) = visitor_data {
        req = req.header("X-Goog-Visitor-Id", vd);
    }
    let resp = tokio::time::timeout(Duration::from_secs(12), req.json(&body).send())
        .await
        .context("YouTube InnerTube timed out")??;

    if !resp.status().is_success() {
        bail!("InnerTube {} returned HTTP {}", profile.name, resp.status().as_u16());
    }
    Ok(resp.json().await?)
}

fn parse_innertube_formats(
    j: &Value,
    user_agent: &str,
    out_streams: &mut Vec<MediaStream>,
    hls_url: &mut Option<(String, String)>,
    meta: &mut (Option<String>, Option<String>, Option<f64>, Option<String>),
) -> bool {
    let status = j["playabilityStatus"]["status"].as_str().unwrap_or("");
    if status != "OK" && !status.is_empty() {
        return false;
    }

    let vd = &j["videoDetails"];
    if meta.0.is_none() {
        meta.0 = vd["title"].as_str().map(str::to_string);
    }
    if meta.1.is_none() {
        meta.1 = vd["author"].as_str().map(str::to_string);
    }
    if meta.2.is_none() {
        meta.2 = vd["lengthSeconds"].as_str().and_then(|s| s.parse::<f64>().ok());
    }
    if meta.3.is_none() {
        meta.3 = vd["thumbnail"]["thumbnails"]
            .as_array()
            .and_then(|a| a.last())
            .and_then(|t| t["url"].as_str())
            .map(str::to_string);
    }

    let sd = &j["streamingData"];
    if hls_url.is_none() {
        if let Some(h) = sd["hlsManifestUrl"].as_str() {
            *hls_url = Some((h.to_string(), user_agent.to_string()));
        }
    }

    let mut added = 0usize;
    for (arr_key, is_progressive) in [("formats", true), ("adaptiveFormats", false)] {
        if let Some(arr) = sd[arr_key].as_array() {
            for f in arr {
                let Some(url) = f["url"].as_str() else { continue };
                if url.is_empty() {
                    continue;
                }
                let mime = f["mimeType"].as_str().unwrap_or("").to_string();
                let itag = f["itag"].as_u64().unwrap_or(0) as u32;
                let width = f["width"].as_u64().unwrap_or(0) as u16;
                let height = f["height"].as_u64().unwrap_or(0) as u16;
                let fps = f["fps"].as_u64().unwrap_or(0) as u32;
                let bitrate = f["averageBitrate"].as_u64().or_else(|| f["bitrate"].as_u64()).unwrap_or(0);
                let content_length = f["contentLength"].as_str().and_then(|s| s.parse::<i64>().ok());
                let is_video = is_progressive || mime.starts_with("video/") || height > 0;
                let is_audio = is_progressive || mime.starts_with("audio/");
                let is_mp4 = mime.contains("mp4");
                out_streams.push(MediaStream {
                    itag,
                    url: url.to_string(),
                    mime,
                    is_mp4,
                    is_video,
                    is_audio,
                    width,
                    height,
                    fps,
                    bitrate,
                    content_length,
                    user_agent: user_agent.to_string(),
                    cookies: None,
                    from_browser: false,
                });
                added += 1;
            }
        }
    }
    added > 0 || hls_url.is_some()
}

/// Probe a YouTube URL natively using browser-sniffed streams (if any) + InnerTube waterfall.
pub async fn probe_native(url: &str, sniffed: Option<&SniffedYouTube>) -> Result<ResolvedYouTube> {
    let video_id = extract_video_id(url)
        .or_else(|| sniffed.and_then(|s| s.video_id.clone()))
        .ok_or_else(|| anyhow!("Not a YouTube video link"))?;

    let mut streams: Vec<MediaStream> = Vec::new();
    let mut hls_url: Option<(String, String)> = None;
    let mut meta: (Option<String>, Option<String>, Option<f64>, Option<String>) = (None, None, None, None);

    // 1. Ingest any browser-sniffed streams & metadata from Chrome/Edge extension (instant, zero latency!)
    if let Some(sn) = sniffed {
        let same_vid = sn.video_id.as_deref().map_or(true, |id| id == video_id);
        if same_vid {
            meta.0 = sn.title.clone();
            meta.1 = sn.uploader.clone();
            meta.2 = sn.duration;
            meta.3 = sn.thumbnail.clone();
            let ua = sn
                .user_agent
                .clone()
                .unwrap_or_else(|| crate::engine::UA.to_string());
            if let Some(h) = &sn.hls_manifest_url {
                hls_url = Some((h.clone(), ua.clone()));
            }
            for s in &sn.streams {
                let Some(clean) = normalize_googlevideo_url(&s.url) else { continue };
                let mime = s.mime.clone().unwrap_or_default();
                let itag = s.itag.unwrap_or(0);
                let (itag_w, itag_h, itag_vid, itag_aud, itag_mp4) = guess_from_itag(itag);
                let is_video = s.has_video || mime.starts_with("video/") || s.height.unwrap_or(0) > 0 || itag_vid;
                let is_audio = s.has_audio || mime.starts_with("audio/") || itag_aud;
                let is_mp4 = mime.contains("mp4") || (mime.is_empty() && itag_mp4);
                streams.push(MediaStream {
                    itag,
                    url: clean,
                    mime,
                    is_mp4,
                    is_video,
                    is_audio,
                    width: s.width.unwrap_or(itag_w),
                    height: s.height.unwrap_or(itag_h),
                    fps: s.fps.unwrap_or(0),
                    bitrate: s.bitrate.unwrap_or(0),
                    content_length: s.content_length,
                    user_agent: ua.clone(),
                    cookies: sn.cookies.clone(),
                    from_browser: true,
                });
            }
        }
    }

    // 2. Query InnerTube waterfall for full quality matrix (stops on first client that gives HD MP4 + audio!)
    let has_full_hd_mp4 = |ss: &[MediaStream]| {
        let has_hd = ss.iter().any(|s| s.is_video && !s.is_audio && s.is_mp4 && s.height >= 720);
        let has_aud = ss.iter().any(|s| s.is_audio && !s.is_video && s.is_mp4);
        has_hd && has_aud
    };

    if !has_full_hd_mp4(&streams) {
        let client = make_client(&HashMap::new())?;
        let visitor = fetch_visitor_data(&client).await;
        for profile in CLIENTS {
            if let Ok(j) = call_innertube(&client, profile, &video_id, visitor.as_deref()).await {
                parse_innertube_formats(&j, profile.user_agent, &mut streams, &mut hls_url, &mut meta);
                if has_full_hd_mp4(&streams) {
                    break;
                }
            }
        }
    }

    // 3. Build clean, deduplicated quality options!
    let mut options: Vec<(VideoOption, ChosenPlan)> = build_youtube_options(&streams, meta.2);

    // 4. If we still have few/no HD video options and an HLS manifest is available (e.g. from IOS client), merge HLS options!
    let max_h = options
        .iter()
        .filter_map(|(o, _)| o.label.trim_end_matches('p').parse::<u16>().ok().or_else(|| match o.label.as_str() { "4K" => Some(2160), "8K" => Some(4320), _ => None }))
        .max()
        .unwrap_or(0);
    if max_h < 720 {
        if let Some((hurl, hua)) = hls_url {
            let mut h = HashMap::new();
            h.insert("user-agent".into(), hua.clone());
            if let Ok(parsed) = stream::probe_manifest(&hurl, &h).await {
                let mut existing_labels: Vec<String> = options.iter().map(|(o, _)| o.label.clone()).collect();
                let mut hls_opts = Vec::new();
                for opt in parsed.options {
                    if opt.audio_only || existing_labels.contains(&opt.label) {
                        continue;
                    }
                    existing_labels.push(opt.label.clone());
                    let fid = format!("native:yt:hls:{}", opt.format_id.trim_start_matches("native:hls:"));
                    hls_opts.push((
                        VideoOption {
                            format: fid,
                            label: opt.label,
                            detail: "Video and sound".into(),
                            size: opt.size_est,
                        },
                        ChosenPlan::Hls {
                            manifest_url: hurl.clone(),
                            format_id: opt.format_id,
                            user_agent: hua.clone(),
                            size_est: opt.size_est,
                        },
                    ));
                }
                // Insert HLS HD options before Sound only
                let sound_pos = options.iter().position(|(o, _)| o.label == "Sound only").unwrap_or(options.len());
                for (k, item) in hls_opts.into_iter().enumerate() {
                    options.insert(sound_pos + k, item);
                }
            }
        }
    }

    if options.is_empty() {
        bail!("Could not extract native streams for this YouTube video");
    }

    let resolved = ResolvedYouTube {
        video_id: video_id.clone(),
        title: meta.0.unwrap_or_else(|| format!("YouTube {video_id}")),
        uploader: meta.1,
        duration: meta.2,
        thumbnail: meta.3,
        options,
    };
    cache_put(&video_id, resolved.clone());
    Ok(resolved)
}

fn codec_priority(mime: &str) -> u8 {
    let m = mime.to_ascii_lowercase();
    if m.contains("avc1") {
        4 // H.264: plays natively everywhere on Windows
    } else if m.contains("av01") {
        3 // AV1 in MP4
    } else if m.contains("vp09") || m.contains("vp9") {
        2
    } else {
        1
    }
}

fn est_size(s: &MediaStream, duration: Option<f64>) -> Option<i64> {
    s.content_length.filter(|&n| n > 0).or_else(|| {
        duration.and_then(|d| (d > 0.0 && s.bitrate > 0).then_some(((d * s.bitrate as f64) / 8.0) as i64))
    })
}

fn build_youtube_options(streams: &[MediaStream], duration: Option<f64>) -> Vec<(VideoOption, ChosenPlan)> {
    // Best MP4 audio stream (AAC mp4a preferred, highest bitrate; browser-sniffed preferred on tie)
    let mut audio_mp4: Vec<&MediaStream> = streams
        .iter()
        .filter(|s| s.is_audio && !s.is_video && s.is_mp4)
        .collect();
    audio_mp4.sort_by(|a, b| {
        b.mime
            .contains("mp4a")
            .cmp(&a.mime.contains("mp4a"))
            .then_with(|| b.bitrate.cmp(&a.bitrate))
            .then_with(|| b.from_browser.cmp(&a.from_browser))
    });
    let best_audio = audio_mp4.first().copied();

    // Group adaptive MP4 video streams by standard height
    let mut by_height: BTreeMap<u16, &MediaStream> = BTreeMap::new();
    for s in streams.iter().filter(|s| s.is_video && !s.is_audio && s.is_mp4 && s.height >= 144) {
        let h = snap_height(s.height);
        let better = match by_height.get(&h) {
            None => true,
            Some(cur) => {
                // Prefer H.264 (avc1) up to 1080p for universal playback; prefer higher fps/bitrate, browser-sniffed on tie
                let score = |x: &MediaStream| (codec_priority(&x.mime), x.fps >= 50, x.bitrate, x.from_browser);
                score(s) > score(cur)
            }
        };
        if better {
            by_height.insert(h, s);
        }
    }

    let mut options: Vec<(VideoOption, ChosenPlan)> = Vec::new();
    let mut covered_heights: Vec<u16> = Vec::new();

    if let Some(aud) = best_audio {
        let aud_sz = est_size(aud, duration);
        for (&h, &vid) in by_height.iter().rev() {
            let sz = match (est_size(vid, duration), aud_sz) {
                (Some(v), Some(a)) => Some(v + a),
                (Some(v), None) => Some(v),
                _ => None,
            };
            let label = height_label(h);
            let fps_note = if vid.fps >= 50 { format!("{}fps, ", vid.fps) } else { String::new() };
            options.push((
                VideoOption {
                    format: format!("native:yt:mux:{}+{}", vid.itag, aud.itag),
                    label,
                    detail: format!("{fps_note}Video and sound"),
                    size: sz,
                },
                ChosenPlan::Mux { video: vid.clone(), audio: aud.clone() },
            ));
            covered_heights.push(h);
        }
    }

    // Add progressive MP4 streams for any heights not already covered (e.g. 360p itag 18 or 720p itag 22)
    let mut progs: Vec<&MediaStream> = streams
        .iter()
        .filter(|s| s.is_video && s.is_audio && s.is_mp4 && s.height >= 144)
        .collect();
    progs.sort_by(|a, b| b.height.cmp(&a.height).then_with(|| b.bitrate.cmp(&a.bitrate)));
    for p in progs {
        let h = snap_height(p.height);
        if covered_heights.contains(&h) {
            continue;
        }
        covered_heights.push(h);
        options.push((
            VideoOption {
                format: format!("native:yt:prog:{}", p.itag),
                label: height_label(h),
                detail: "Video and sound".into(),
                size: est_size(p, duration),
            },
            ChosenPlan::Progressive(p.clone()),
        ));
    }

    // Re-sort video options descending by height
    options.sort_by(|a, b| label_height(&b.0.label).cmp(&label_height(&a.0.label)));

    // Append Sound only option
    if let Some(aud) = best_audio {
        options.push((
            VideoOption {
                format: format!("native:yt:audio:{}", aud.itag),
                label: "Sound only".into(),
                detail: "Audio track (M4A)".into(),
                size: est_size(aud, duration),
            },
            ChosenPlan::AudioOnly(aud.clone()),
        ));
    }

    options
}

fn snap_height(h: u16) -> u16 {
    for std_h in [4320, 2160, 1440, 1080, 720, 480, 360, 240, 144] {
        if (h as i32 - std_h as i32).abs() <= 40 {
            return std_h;
        }
    }
    h
}

fn height_label(h: u16) -> String {
    match h {
        4320 => "8K".into(),
        2160 => "4K".into(),
        1440 => "1440p".into(),
        _ => format!("{h}p"),
    }
}

fn label_height(label: &str) -> u16 {
    match label {
        "8K" => 4320,
        "4K" => 2160,
        "Sound only" => 0,
        s => s.trim_end_matches('p').parse().unwrap_or(1),
    }
}

/// Known YouTube MP4 itag dimensions/types (used when Chrome webRequest only sees URL query params).
fn guess_from_itag(itag: u32) -> (u16, u16, bool, bool, bool) {
    match itag {
        18 => (640, 360, true, true, true),
        22 => (1280, 720, true, true, true),
        133 => (426, 240, true, false, true),
        134 => (640, 360, true, false, true),
        135 => (854, 480, true, false, true),
        136 | 298 => (1280, 720, true, false, true),
        137 | 299 => (1920, 1080, true, false, true),
        139 | 140 | 141 => (0, 0, false, true, true),
        160 => (256, 144, true, false, true),
        394 => (256, 144, true, false, true),
        395 => (426, 240, true, false, true),
        396 => (640, 360, true, false, true),
        397 => (854, 480, true, false, true),
        398 | 698 => (1280, 720, true, false, true),
        399 | 699 => (1920, 1080, true, false, true),
        400 | 700 => (2560, 1440, true, false, true),
        401 | 701 => (3840, 2160, true, false, true),
        571 | 702 => (7680, 4320, true, false, true),
        _ => (0, 0, false, false, false),
    }
}

pub fn to_video_info(r: &ResolvedYouTube) -> VideoInfo {
    VideoInfo {
        title: r.title.clone(),
        uploader: r.uploader.clone(),
        duration: r.duration,
        thumbnail: r.thumbnail.clone(),
        options: r.options.iter().map(|(o, _)| o.clone()).collect(),
        has_ffmpeg: true, // Native Rust MP4 muxer handles all qualities without ffmpeg!
    }
}

// ============================================================================
// Native Parallel Chunked Downloader + Pure-Rust MP4 Muxer
// ============================================================================

pub fn yt_work_dir(d: &Download) -> PathBuf {
    Path::new(&d.save_dir).join(format!(".haul-yt-{}", d.id))
}

pub async fn run_native(eng: &Arc<Engine>, d: &Download, job: &Arc<Job>) -> Result<()> {
    let vid = extract_video_id(&d.url).ok_or_else(|| anyhow!("Not a YouTube URL"))?;
    let headers: HashMap<String, String> = serde_json::from_str(&d.headers).unwrap_or_default();
    let sniffed: Option<SniffedYouTube> = headers
        .get(":yt_streams")
        .and_then(|s| serde_json::from_str(s).ok());

    eng.emit_progress(&ProgressEvent {
        id: d.id,
        downloaded: d.downloaded,
        size: d.size,
        speed: 0.0,
        eta: None,
        pieces: vec![],
        phase: "Resolving YouTube stream".into(),
    });

    // Try cached probe first; if missing (or if execution hits 403/expired URL), re-probe fresh!
    let cached = cache_get(&vid);
    let mut resolved = match cached {
        Some(r) => r,
        None => probe_native(&d.url, sniffed.as_ref()).await?,
    };

    for attempt in 0..2u8 {
        let plan = pick_plan(&resolved, d.format_id.as_deref());
        match execute_plan(eng, d, job, &resolved, plan).await {
            Ok(()) => return Ok(()),
            Err(e) if attempt == 0 && !job.cancel.is_cancelled() && is_retryable_url_err(&e) => {
                // Cached googlevideo URL expired (HTTP 403/410) -> refresh once from InnerTube!
                resolved = probe_native(&d.url, sniffed.as_ref()).await?;
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn is_retryable_url_err(e: &anyhow::Error) -> bool {
    let s = format!("{e:#}");
    s.contains("403") || s.contains("410") || s.contains("404")
}

fn pick_plan(r: &ResolvedYouTube, fmt: Option<&str>) -> ChosenPlan {
    if let Some(f) = fmt {
        if let Some((_, p)) = r.options.iter().find(|(o, _)| o.format == f) {
            return p.clone();
        }
        if f.contains("audio") || f.starts_with("ba") {
            if let Some((_, p)) = r.options.iter().find(|(_, p)| matches!(p, ChosenPlan::AudioOnly(_))) {
                return p.clone();
            }
        }
    }
    r.options[0].1.clone()
}

async fn execute_plan(
    eng: &Arc<Engine>,
    d: &Download,
    job: &Arc<Job>,
    resolved: &ResolvedYouTube,
    plan: ChosenPlan,
) -> Result<()> {
    std::fs::create_dir_all(&d.save_dir)?;
    let title = if d.name_auto || d.file_name.trim().is_empty() || d.file_name.eq_ignore_ascii_case("video") {
        util::sanitize(&resolved.title)
    } else {
        util::split_ext(&d.file_name).0
    };
    let base_name = if title.is_empty() { util::sanitize(&resolved.title) } else { title };

    match plan {
        ChosenPlan::Hls { manifest_url, format_id, user_agent, size_est } => {
            let mut h = HashMap::new();
            h.insert("user-agent".into(), user_agent);
            let client = make_client(&h)?;
            let parsed = stream::probe_manifest(&manifest_url, &h).await?;
            let opt = parsed
                .options
                .iter()
                .find(|o| o.format_id == format_id)
                .or_else(|| parsed.options.first())
                .ok_or_else(|| anyhow!("HLS variant not found"))?;
            let v_pl = if let Some(vurl) = &opt.video_ref {
                let resp = client.get(vurl).send().await?.error_for_status()?;
                let f_url = resp.url().to_string();
                let body = resp.text().await?;
                Some(stream::parse_hls_media(&f_url, &body, (opt.width > 0).then_some((opt.width, opt.height)))?)
            } else {
                None
            };
            let a_pl = if let Some(aurl) = &opt.audio_ref {
                let resp = client.get(aurl).send().await?.error_for_status()?;
                let f_url = resp.url().to_string();
                let body = resp.text().await?;
                Some(stream::parse_hls_media(&f_url, &body, None)?)
            } else {
                None
            };
            // Ensure filename is set to title before stream runner builds final path
            let mut d_copy = d.clone();
            d_copy.file_name = format!("{base_name}.mp4");
            stream::run_track_playlists(eng, &d_copy, job, &client, v_pl, a_pl, false, size_est).await
        }

        ChosenPlan::Progressive(ms) => {
            let work = yt_work_dir(d);
            std::fs::create_dir_all(&work)?;
            let part = work.join("prog.mp4");
            let total_est = ms.content_length;
            let got = Arc::new(AtomicU64::new(0));
            download_stream_chunked(eng, d, job, &ms, &part, &got, total_est, "Receiving data", true).await?;
            if job.cancel.is_cancelled() {
                return Ok(());
            }
            let final_name = util::free_final_name(Path::new(&d.save_dir), &util::sanitize(&format!("{base_name}.mp4")));
            let final_path = Path::new(&d.save_dir).join(&final_name);
            move_file(&part, &final_path)?;
            let _ = std::fs::remove_dir_all(&work);
            finish_yt(eng, d.id, &final_name, &final_path).await
        }

        ChosenPlan::AudioOnly(ms) => {
            let work = yt_work_dir(d);
            std::fs::create_dir_all(&work)?;
            let part = work.join("audio.m4a");
            let total_est = ms.content_length;
            let got = Arc::new(AtomicU64::new(0));
            download_stream_chunked(eng, d, job, &ms, &part, &got, total_est, "Receiving audio", true).await?;
            if job.cancel.is_cancelled() {
                return Ok(());
            }
            let final_name = util::free_final_name(Path::new(&d.save_dir), &util::sanitize(&format!("{base_name}.m4a")));
            let final_path = Path::new(&d.save_dir).join(&final_name);
            move_file(&part, &final_path)?;
            let _ = std::fs::remove_dir_all(&work);
            finish_yt(eng, d.id, &final_name, &final_path).await
        }

        ChosenPlan::Mux { video, audio } => {
            let work = yt_work_dir(d);
            std::fs::create_dir_all(&work)?;
            let v_path = work.join("video.mp4");
            let a_path = work.join("audio.m4a");

            let total_est = match (video.content_length, audio.content_length) {
                (Some(v), Some(a)) => Some(v + a),
                (Some(v), None) => Some(v),
                _ => None,
            };
            let got = Arc::new(AtomicU64::new(0));

            // Download video stream + audio stream concurrently for maximum throughput!
            let (vr, ar) = tokio::join!(
                download_stream_chunked(eng, d, job, &video, &v_path, &got, total_est, "Receiving data", true),
                download_stream_chunked(eng, d, job, &audio, &a_path, &got, total_est, "Receiving data", false),
            );
            if job.cancel.is_cancelled() {
                let _ = eng.db.set_progress(d.id, got.load(Ordering::Relaxed) as i64, total_est);
                return Ok(());
            }
            vr?;
            ar?;

            let got_now = got.load(Ordering::Relaxed) as i64;
            eng.emit_progress(&ProgressEvent {
                id: d.id,
                downloaded: got_now,
                size: Some(got_now),
                speed: 0.0,
                eta: None,
                pieces: vec![Piece { w: 1.0, fill: 1.0, active: false, got: got_now }],
                phase: "Joining video and sound".into(),
            });

            let final_name = util::free_final_name(Path::new(&d.save_dir), &util::sanitize(&format!("{base_name}.mp4")));
            let final_path = Path::new(&d.save_dir).join(&final_name);
            let tmp_out = work.join("muxed.mp4");

            let (vp, ap, tout) = (v_path.clone(), a_path.clone(), tmp_out.clone());
            tokio::task::spawn_blocking(move || mp4mux::mux_video_audio_mp4(&vp, &ap, &tout))
                .await??;

            move_file(&tmp_out, &final_path)?;
            let _ = std::fs::remove_dir_all(&work);
            finish_yt(eng, d.id, &final_name, &final_path).await
        }
    }
}

fn move_file(src: &Path, dst: &Path) -> Result<()> {
    std::fs::rename(src, dst).or_else(|_| {
        std::fs::copy(src, dst)?;
        let _ = std::fs::remove_file(src);
        Ok::<(), std::io::Error>(())
    })?;
    Ok(())
}

async fn finish_yt(eng: &Arc<Engine>, id: i64, final_name: &str, final_path: &Path) -> Result<()> {
    let size = std::fs::metadata(final_path).map(|m| m.len() as i64).ok();
    eng.db.set_file_name(id, final_name)?;
    eng.db.set_progress(id, size.unwrap_or(0), size)?;
    let mut d2 = eng.db.get(id)?;
    d2.file_name = final_name.to_string();
    eng.finish(&d2, final_path, None).await
}

/// Download a single YouTube media stream using parallel ~8 MiB `Range` chunks with resume.
#[allow(clippy::too_many_arguments)]
async fn download_stream_chunked(
    eng: &Arc<Engine>,
    d: &Download,
    job: &Arc<Job>,
    ms: &MediaStream,
    dest: &Path,
    shared_got: &Arc<AtomicU64>,
    combined_total: Option<i64>,
    phase: &str,
    emit_progress: bool,
) -> Result<()> {
    let mut hdrs = HashMap::new();
    hdrs.insert("user-agent".into(), ms.user_agent.clone());
    if let Some(c) = &ms.cookies {
        hdrs.insert("cookie".into(), c.clone());
    }
    let client = make_client(&hdrs)?;

    // Determine exact stream length if unknown via 1-byte Range probe
    let total_len: Option<u64> = match ms.content_length.filter(|&n| n > 0) {
        Some(n) => Some(n as u64),
        None => probe_stream_len(&client, &ms.url).await?,
    };

    // If stream length is unknown or tiny (< 8 MiB), fetch in a single request
    let Some(total) = total_len.filter(|&n| n > YT_CHUNK_BYTES) else {
        return download_single(&client, &ms.url, dest, job, shared_got, eng, d.id, combined_total, phase).await;
    };

    // Prepare pre-allocated target file + `.done` chunk markers for pause/resume
    let num_chunks = ((total + YT_CHUNK_BYTES - 1) / YT_CHUNK_BYTES) as usize;
    let marker_path = dest.with_extension("done");
    let mut done_mask = std::fs::read(&marker_path)
        .ok()
        .filter(|b| b.len() == num_chunks)
        .unwrap_or_else(|| vec![0u8; num_chunks]);

    let file = OpenOptions::new().create(true).write(true).read(true).open(dest)?;
    if file.metadata()?.len() != total {
        file.set_len(total)?;
        done_mask.fill(0);
    }
    drop(file);

    // Seed shared_got with bytes already completed on a previous paused run
    for (ci, &flag) in done_mask.iter().enumerate() {
        if flag == 1 {
            let start = ci as u64 * YT_CHUNK_BYTES;
            let end = ((ci as u64 + 1) * YT_CHUNK_BYTES).min(total);
            shared_got.fetch_add(end - start, Ordering::Relaxed);
        }
    }

    let done_mask = Arc::new(tokio::sync::Mutex::new(done_mask));
    let conns = (d.connections as usize).clamp(1, 4);
    let sem = Arc::new(Semaphore::new(conns));
    let first_err: Arc<tokio::sync::Mutex<Option<anyhow::Error>>> = Arc::new(tokio::sync::Mutex::new(None));

    let rep_stop = tokio_util::sync::CancellationToken::new();
    let reporter = if emit_progress {
        let stop = rep_stop.clone();
        let cancel = job.cancel.clone();
        let got_a = shared_got.clone();
        let eng_a = eng.clone();
        let mask_a = done_mask.clone();
        let id = d.id;
        let phase_s = phase.to_string();
        Some(tokio::spawn(async move {
            let mut last_b = got_a.load(Ordering::Relaxed);
            let mut last_t = Instant::now();
            let mut ema = 0.0f64;
            let mut last_db = Instant::now();
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_millis(300)) => {}
                }
                let got = got_a.load(Ordering::Relaxed);
                let dt = last_t.elapsed().as_secs_f64().max(0.05);
                let sp = (got.saturating_sub(last_b)) as f64 / dt;
                ema = if ema <= 0.0 { sp } else { ema * 0.7 + sp * 0.3 };
                last_b = got;
                last_t = Instant::now();
                let eta = match (combined_total, ema > 1.0) {
                    (Some(t), true) if t > got as i64 => Some((t - got as i64) as f64 / ema),
                    _ => None,
                };
                let mask = mask_a.lock().await;
                let pieces: Vec<Piece> = mask
                    .iter()
                    .enumerate()
                    .map(|(i, &fl)| {
                        let s = i as u64 * YT_CHUNK_BYTES;
                        let e = ((i as u64 + 1) * YT_CHUNK_BYTES).min(total);
                        let len = e - s;
                        Piece {
                            w: len as f32 / total as f32,
                            fill: if fl == 1 { 1.0 } else { 0.0 },
                            active: fl == 2,
                            got: if fl == 1 { len as i64 } else { 0 },
                        }
                    })
                    .collect();
                drop(mask);
                eng_a.emit_progress(&ProgressEvent {
                    id,
                    downloaded: got as i64,
                    size: combined_total,
                    speed: ema,
                    eta,
                    pieces,
                    phase: phase_s.clone(),
                });
                if last_db.elapsed() > Duration::from_secs(2) {
                    last_db = Instant::now();
                    let _ = eng_a.db.set_progress(id, got as i64, combined_total);
                }
            }
        }))
    } else {
        None
    };

    let mut handles = Vec::new();
    for ci in 0..num_chunks {
        if done_mask.lock().await[ci] == 1 {
            continue;
        }
        let permit = tokio::select! {
            p = sem.clone().acquire_owned() => p?,
            _ = job.cancel.cancelled() => break,
        };
        if first_err.lock().await.is_some() {
            drop(permit);
            break;
        }
        done_mask.lock().await[ci] = 2; // active
        let start = ci as u64 * YT_CHUNK_BYTES;
        let end = (((ci as u64 + 1) * YT_CHUNK_BYTES).min(total)) - 1;
        let client = client.clone();
        let url = ms.url.clone();
        let dest = dest.to_path_buf();
        let marker = marker_path.clone();
        let job = job.clone();
        let got_a = shared_got.clone();
        let mask_a = done_mask.clone();
        let err_a = first_err.clone();

        handles.push(tokio::spawn(async move {
            let _permit = permit;
            let res = fetch_range_into_file(&client, &url, start, end, &dest, &job, &got_a).await;
            match res {
                Ok(()) => {
                    let mut m = mask_a.lock().await;
                    m[ci] = 1;
                    let _ = std::fs::write(&marker, &*m);
                }
                Err(e) => {
                    mask_a.lock().await[ci] = 0;
                    if !job.cancel.is_cancelled() {
                        let mut slot = err_a.lock().await;
                        if slot.is_none() {
                            *slot = Some(e);
                        }
                    }
                }
            }
        }));
    }

    for h in handles {
        let _ = h.await;
    }
    rep_stop.cancel();
    if let Some(r) = reporter {
        let _ = r.await;
    }
    if job.cancel.is_cancelled() {
        return Ok(());
    }
    if let Some(e) = first_err.lock().await.take() {
        return Err(e);
    }
    let _ = std::fs::remove_file(&marker_path);
    Ok(())
}

async fn probe_stream_len(client: &Client, url: &str) -> Result<Option<u64>> {
    let resp = tokio::time::timeout(
        Duration::from_secs(15),
        client.get(url).header(header::RANGE, "bytes=0-0").send(),
    )
    .await??;
    if resp.status() == StatusCode::FORBIDDEN || resp.status() == StatusCode::GONE || resp.status() == StatusCode::NOT_FOUND {
        bail!("YouTube stream HTTP {}", resp.status().as_u16());
    }
    if let Some(cr) = resp.headers().get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()) {
        if let Some(tot) = cr.rsplit('/').next().and_then(|s| s.parse::<u64>().ok()) {
            return Ok(Some(tot));
        }
    }
    Ok(resp.content_length())
}

async fn fetch_range_into_file(
    client: &Client,
    url: &str,
    start: u64,
    end: u64,
    dest: &Path,
    job: &Arc<Job>,
    shared_got: &Arc<AtomicU64>,
) -> Result<()> {
    let mut last_err = None;
    for attempt in 0..4u32 {
        if job.cancel.is_cancelled() {
            return Ok(());
        }
        if attempt > 0 {
            tokio::select! {
                _ = job.cancel.cancelled() => return Ok(()),
                _ = tokio::time::sleep(Duration::from_millis(500 * (1 << (attempt - 1)))) => {}
            }
        }
        let resp = tokio::select! {
            r = tokio::time::timeout(Duration::from_secs(25), client.get(url).header(header::RANGE, format!("bytes={start}-{end}")).send()) => {
                match r {
                    Ok(Ok(resp)) => resp,
                    Ok(Err(e)) => { last_err = Some(e.into()); continue; }
                    Err(_) => { last_err = Some(anyhow!("Chunk timed out")); continue; }
                }
            }
            _ = job.cancel.cancelled() => return Ok(()),
        };
        if resp.status() == StatusCode::FORBIDDEN || resp.status() == StatusCode::GONE {
            bail!("YouTube stream HTTP {}", resp.status().as_u16());
        }
        if resp.status() != StatusCode::PARTIAL_CONTENT && !(resp.status() == StatusCode::OK && start == 0) {
            last_err = Some(anyhow!("Unexpected HTTP {} for byte range", resp.status().as_u16()));
            continue;
        }
        let expected_len = (end - start + 1) as usize;
        let mut buf = Vec::with_capacity(expected_len);
        let mut stream = resp.bytes_stream();
        let mut added = 0u64;
        let mut ok = true;
        loop {
            let item = tokio::select! {
                c = tokio::time::timeout(Duration::from_secs(30), stream.next()) => {
                    match c {
                        Ok(x) => x,
                        Err(_) => { last_err = Some(anyhow!("Chunk stalled")); ok = false; break; }
                    }
                }
                _ = job.cancel.cancelled() => {
                    shared_got.fetch_sub(added, Ordering::Relaxed);
                    return Ok(());
                }
            };
            let Some(chunk) = item else { break };
            match chunk {
                Ok(c) => {
                    job.limit.acquire(c.len()).await;
                    buf.extend_from_slice(&c);
                    added += c.len() as u64;
                    shared_got.fetch_add(c.len() as u64, Ordering::Relaxed);
                }
                Err(e) => {
                    last_err = Some(e.into());
                    ok = false;
                    break;
                }
            }
        }
        if !ok || buf.len() < expected_len {
            shared_got.fetch_sub(added, Ordering::Relaxed);
            if ok {
                last_err = Some(anyhow!("Short range read ({} of {expected_len} bytes)", buf.len()));
            }
            continue;
        }
        buf.truncate(expected_len);
        let p = dest.to_path_buf();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let mut f = OpenOptions::new().write(true).open(&p)?;
            f.seek(SeekFrom::Start(start))?;
            f.write_all(&buf)?;
            Ok(())
        })
        .await??;
        return Ok(());
    }
    Err(last_err.unwrap_or_else(|| anyhow!("Chunk download failed")))
}

async fn download_single(
    client: &Client,
    url: &str,
    dest: &Path,
    job: &Arc<Job>,
    shared_got: &Arc<AtomicU64>,
    eng: &Arc<Engine>,
    dl_id: i64,
    combined_total: Option<i64>,
    phase: &str,
) -> Result<()> {
    let resp = tokio::time::timeout(Duration::from_secs(25), client.get(url).send()).await??;
    if !resp.status().is_success() {
        bail!("YouTube stream HTTP {}", resp.status().as_u16());
    }
    let part = dest.with_extension("part");
    let mut f = tokio::fs::File::create(&part).await?;
    let mut stream = resp.bytes_stream();
    let mut last_emit = Instant::now();
    let mut last_b = shared_got.load(Ordering::Relaxed);
    while let Some(item) = tokio::select! {
        c = tokio::time::timeout(Duration::from_secs(30), stream.next()) => c.context("Stream stalled")?,
        _ = job.cancel.cancelled() => return Ok(()),
    } {
        let chunk = item?;
        job.limit.acquire(chunk.len()).await;
        tokio::io::AsyncWriteExt::write_all(&mut f, &chunk).await?;
        let got = shared_got.fetch_add(chunk.len() as u64, Ordering::Relaxed) + chunk.len() as u64;
        if last_emit.elapsed() > Duration::from_millis(300) {
            let dt = last_emit.elapsed().as_secs_f64().max(0.05);
            let sp = (got.saturating_sub(last_b)) as f64 / dt;
            last_b = got;
            last_emit = Instant::now();
            eng.emit_progress(&ProgressEvent {
                id: dl_id,
                downloaded: got as i64,
                size: combined_total,
                speed: sp,
                eta: combined_total.filter(|&t| t > got as i64 && sp > 1.0).map(|t| (t - got as i64) as f64 / sp),
                pieces: vec![Piece {
                    w: 1.0,
                    fill: combined_total.filter(|&t| t > 0).map(|t| (got as f64 / t as f64).min(1.0) as f32).unwrap_or(0.0),
                    active: true,
                    got: got as i64,
                }],
                phase: phase.into(),
            });
        }
    }
    tokio::io::AsyncWriteExt::flush(&mut f).await?;
    drop(f);
    tokio::fs::rename(&part, dest).await?;
    Ok(())
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_id_extraction_all_shapes() {
        assert_eq!(extract_video_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(extract_video_id("https://youtu.be/dQw4w9WgXcQ?t=42").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(extract_video_id("https://www.youtube.com/shorts/dQw4w9WgXcQ").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(extract_video_id("https://m.youtube.com/watch?v=dQw4w9WgXcQ&feature=share").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(extract_video_id("https://music.youtube.com/watch?v=dQw4w9WgXcQ").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(extract_video_id("https://www.youtube.com/embed/dQw4w9WgXcQ").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(extract_video_id("https://example.com/watch?v=dQw4w9WgXcQ"), None);
    }

    #[test]
    fn normalize_googlevideo_strips_range_and_skips_sabr() {
        let normal = "https://rr1---sn.googlevideo.com/videoplayback?expire=999&itag=137&range=0-1048575&rn=3&rbuf=0&clen=50000000";
        let clean = normalize_googlevideo_url(normal).unwrap();
        assert!(clean.contains("itag=137"));
        assert!(clean.contains("clen=50000000"));
        assert!(!clean.contains("range="));
        assert!(!clean.contains("rn="));
        assert!(!clean.contains("rbuf="));

        let sabr = "https://rr1---sn.googlevideo.com/videoplayback?expire=999&ump=1&srfvp=1";
        assert!(normalize_googlevideo_url(sabr).is_none());
    }

    #[test]
    fn innertube_json_to_mux_options() {
        let sample = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": {
                "title": "Sample 4K Clip",
                "author": "Creator",
                "lengthSeconds": "120"
            },
            "streamingData": {
                "formats": [
                    { "itag": 18, "url": "https://rr.googlevideo.com/p360", "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"", "width": 640, "height": 360, "bitrate": 500000, "contentLength": "7500000" }
                ],
                "adaptiveFormats": [
                    { "itag": 137, "url": "https://rr.googlevideo.com/v1080", "mimeType": "video/mp4; codecs=\"avc1.640028\"", "width": 1920, "height": 1080, "fps": 60, "bitrate": 4000000, "contentLength": "60000000" },
                    { "itag": 401, "url": "https://rr.googlevideo.com/v2160", "mimeType": "video/mp4; codecs=\"av01.0.12M.08\"", "width": 3840, "height": 2160, "fps": 30, "bitrate": 12000000, "contentLength": "180000000" },
                    { "itag": 140, "url": "https://rr.googlevideo.com/a128", "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "bitrate": 128000, "contentLength": "1920000" }
                ]
            }
        });
        let mut streams = Vec::new();
        let mut hls = None;
        let mut meta = (None, None, None, None);
        assert!(parse_innertube_formats(&sample, "TestUA", &mut streams, &mut hls, &mut meta));
        let opts = build_youtube_options(&streams, meta.2);
        assert_eq!(opts.len(), 4); // 4K, 1080p, 360p (prog), Sound only
        assert_eq!(opts[0].0.label, "4K");
        assert_eq!(opts[0].0.format, "native:yt:mux:401+140");
        assert_eq!(opts[0].0.size, Some(181_920_000));
        assert_eq!(opts[1].0.label, "1080p");
        assert_eq!(opts[1].0.format, "native:yt:mux:137+140");
        assert_eq!(opts[2].0.label, "360p");
        assert_eq!(opts[2].0.format, "native:yt:prog:18");
        assert_eq!(opts[3].0.label, "Sound only");
        assert_eq!(opts[3].0.format, "native:yt:audio:140");
    }
}
