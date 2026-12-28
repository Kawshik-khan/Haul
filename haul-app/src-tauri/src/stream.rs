//! Native Rust HLS (.m3u8) and DASH (.mpd) parser and parallel resumable segment downloader.
//! Downloads segments concurrently with speed-limiting and pause/resume, decrypts AES-128 HLS
//! segments, and feeds them directly into `mp4mux` with zero yt-dlp or ffmpeg needed.

use crate::{
    db::Download,
    engine::{make_client, Engine, Job, Piece, ProgressEvent},
    mp4mux, util,
    video::{VideoInfo, VideoOption},
};
use anyhow::{anyhow, bail, Context, Result};
use futures_util::StreamExt;
use reqwest::{header, Client};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};
use url::Url;

// ============================================================================
// URL / Content-Type Detection
// ============================================================================

pub fn looks_like_hls_url(url: &str) -> bool {
    let Ok(u) = Url::parse(url) else { return false };
    let p = u.path().to_ascii_lowercase();
    p.ends_with(".m3u8") || p.ends_with(".m3u")
}

pub fn looks_like_dash_url(url: &str) -> bool {
    let Ok(u) = Url::parse(url) else { return false };
    u.path().to_ascii_lowercase().ends_with(".mpd")
}

pub fn looks_like_manifest_url(url: &str) -> bool {
    looks_like_hls_url(url) || looks_like_dash_url(url)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StreamKind {
    Hls,
    Dash,
}

pub fn detect_manifest_body(url: &str, content_type: &str, body: &str) -> Option<StreamKind> {
    let ct = content_type.to_ascii_lowercase();
    let trimmed = body.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with("#EXTM3U") || ct.contains("mpegurl") || looks_like_hls_url(url) && trimmed.contains("#EXT") {
        return Some(StreamKind::Hls);
    }
    if trimmed.contains("<MPD") || ct.contains("dash+xml") || (looks_like_dash_url(url) && trimmed.starts_with('<')) {
        return Some(StreamKind::Dash);
    }
    None
}

// ============================================================================
// Segment Plan Types
// ============================================================================

#[derive(Clone, Debug)]
pub struct AesKey {
    pub uri: String,
    pub iv: Option<[u8; 16]>,
}

#[derive(Clone, Debug)]
pub struct SegmentSpec {
    pub url: String,
    pub byte_range: Option<(u64, u64)>, // (start, end inclusive)
    pub key: Option<AesKey>,
    pub media_seq: u64,
    pub discontinuity: bool,
    #[allow(dead_code)]
    pub is_init: bool,
}

#[derive(Clone, Debug)]
pub struct TrackPlaylist {
    pub segments: Vec<SegmentSpec>,
    pub duration_secs: f64,
    pub dims: Option<(u16, u16)>,
}

#[derive(Clone, Debug)]
pub struct StreamOption {
    pub format_id: String,
    pub label: String,
    pub detail: String,
    pub height: u16,
    pub width: u16,
    pub bandwidth: u64,
    pub size_est: Option<i64>,
    pub audio_only: bool,
    /// For HLS: variant playlist URL; for DASH: representation ID
    pub video_ref: Option<String>,
    pub audio_ref: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ParsedManifest {
    pub kind: StreamKind,
    pub base_url: String,
    pub title: String,
    pub duration: Option<f64>,
    pub options: Vec<StreamOption>,
    /// Raw text kept for DASH re-expansion when selected
    pub raw_body: String,
}

// ============================================================================
// HLS (.m3u8) Parser (RFC 8216)
// ============================================================================

fn parse_hls_attrs(s: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b',') {
            i += 1;
        }
        let k_start = i;
        while i < bytes.len() && bytes[i] != b'=' && bytes[i] != b',' {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            break;
        }
        let key = s[k_start..i].trim().to_ascii_uppercase();
        i += 1; // skip '='
        let val = if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let v_start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            let v = s[v_start..i].to_string();
            if i < bytes.len() {
                i += 1; // skip closing '"'
            }
            v
        } else {
            let v_start = i;
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            s[v_start..i].trim().to_string()
        };
        if !key.is_empty() {
            map.insert(key, val);
        }
    }
    map
}

fn resolve_url(base: &str, rel: &str) -> Result<String> {
    if rel.starts_with("http://") || rel.starts_with("https://") {
        return Ok(rel.to_string());
    }
    let b = Url::parse(base)?;
    Ok(b.join(rel)?.to_string())
}

fn parse_resolution(s: &str) -> Option<(u16, u16)> {
    let (w, h) = s.split_once('x').or_else(|| s.split_once('X'))?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

fn parse_hex_iv(s: &str) -> Option<[u8; 16]> {
    let h = s.trim().strip_prefix("0x").or_else(|| s.trim().strip_prefix("0X")).unwrap_or(s.trim());
    let padded = format!("{:0>32}", h);
    let raw = hex::decode(padded).ok()?;
    if raw.len() != 16 {
        return None;
    }
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&raw);
    Some(iv)
}

fn parse_byte_range(spec: &str, prev_end_exclusive: u64) -> Option<(u64, u64)> {
    let spec = spec.trim().trim_matches('"');
    let (len_s, off_opt) = match spec.split_once('@') {
        Some((l, o)) => (l, Some(o.parse::<u64>().ok()?)),
        None => (spec, None),
    };
    let len = len_s.parse::<u64>().ok()?;
    if len == 0 {
        return None;
    }
    let start = off_opt.unwrap_or(prev_end_exclusive);
    Some((start, start + len - 1))
}

pub fn parse_hls_master(base_url: &str, text: &str) -> Result<ParsedManifest> {
    #[derive(Clone)]
    struct AudioRendition {
        group_id: String,
        uri: String,
        is_default: bool,
        name: String,
    }
    #[derive(Clone)]
    struct Variant {
        uri: String,
        bandwidth: u64,
        width: u16,
        height: u16,
        audio_group: Option<String>,
        codecs: String,
    }

    let mut audios: Vec<AudioRendition> = Vec::new();
    let mut variants: Vec<Variant> = Vec::new();
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA:") {
            let attrs = parse_hls_attrs(rest);
            if attrs.get("TYPE").map(String::as_str) == Some("AUDIO") {
                if let (Some(group), Some(uri)) = (attrs.get("GROUP-ID"), attrs.get("URI")) {
                    if let Ok(abs) = resolve_url(base_url, uri) {
                        audios.push(AudioRendition {
                            group_id: group.clone(),
                            uri: abs,
                            is_default: attrs.get("DEFAULT").map(String::as_str) == Some("YES"),
                            name: attrs.get("NAME").cloned().unwrap_or_default(),
                        });
                    }
                }
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let attrs = parse_hls_attrs(rest);
            // Next non-empty non-comment line is the variant URI
            let mut j = i + 1;
            while j < lines.len() && (lines[j].is_empty() || lines[j].starts_with('#')) {
                j += 1;
            }
            if j < lines.len() {
                if let Ok(abs) = resolve_url(base_url, lines[j]) {
                    let bw = attrs
                        .get("AVERAGE-BANDWIDTH")
                        .or_else(|| attrs.get("BANDWIDTH"))
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(0);
                    let (w, h) = attrs.get("RESOLUTION").and_then(|r| parse_resolution(r)).unwrap_or((0, 0));
                    variants.push(Variant {
                        uri: abs,
                        bandwidth: bw,
                        width: w,
                        height: h,
                        audio_group: attrs.get("AUDIO").cloned(),
                        codecs: attrs.get("CODECS").cloned().unwrap_or_default(),
                    });
                }
                i = j;
            }
        }
        i += 1;
    }

    let title = guess_title_from_url(base_url);

    // If not a master playlist, treat it directly as a single media playlist!
    if variants.is_empty() {
        let media = parse_hls_media(base_url, text, None)?;
        let dur = (media.duration_secs > 0.0).then_some(media.duration_secs);
        let options = vec![StreamOption {
            format_id: "native:hls:best".into(),
            label: "Best".into(),
            detail: "Video and sound".into(),
            height: 0,
            width: 0,
            bandwidth: 0,
            size_est: None,
            audio_only: false,
            video_ref: Some(base_url.to_string()),
            audio_ref: None,
        }];
        return Ok(ParsedManifest {
            kind: StreamKind::Hls,
            base_url: base_url.to_string(),
            title,
            duration: dur,
            options,
            raw_body: text.to_string(),
        });
    }

    // Deduplicate variants by height (or bandwidth tier when height == 0), preferring H.264/HEVC & higher bitrate
    let codec_score = |c: &str| -> u8 {
        let lc = c.to_ascii_lowercase();
        if lc.contains("avc1") {
            3
        } else if lc.contains("hvc1") || lc.contains("hev1") || lc.is_empty() {
            2
        } else {
            1
        }
    };
    variants.sort_by(|a, b| {
        b.height
            .cmp(&a.height)
            .then_with(|| codec_score(&b.codecs).cmp(&codec_score(&a.codecs)))
            .then_with(|| b.bandwidth.cmp(&a.bandwidth))
    });

    let mut seen_h: HashSet<u16> = HashSet::new();
    let mut options: Vec<StreamOption> = Vec::new();
    for (idx, v) in variants.iter().enumerate() {
        if v.height > 0 && !seen_h.insert(v.height) {
            continue;
        }
        let audio_uri = v.audio_group.as_deref().and_then(|g| {
            audios
                .iter()
                .find(|a| a.group_id == g && a.is_default)
                .or_else(|| audios.iter().find(|a| a.group_id == g))
                .map(|a| a.uri.clone())
        });
        let label = quality_label(v.height, v.bandwidth, idx);
        let fid = if v.height > 0 {
            format!("native:hls:{}p", v.height)
        } else {
            format!("native:hls:v{idx}")
        };
        options.push(StreamOption {
            format_id: fid,
            label,
            detail: "Video and sound".into(),
            height: v.height,
            width: v.width,
            bandwidth: v.bandwidth,
            size_est: None,
            audio_only: false,
            video_ref: Some(v.uri.clone()),
            audio_ref: audio_uri,
        });
    }

    // Add Sound only option if an audio rendition exists
    if let Some(a) = audios.iter().find(|a| a.is_default).or_else(|| audios.first()) {
        options.push(StreamOption {
            format_id: "native:hls:audio".into(),
            label: "Sound only".into(),
            detail: if a.name.is_empty() { "Audio track".into() } else { format!("Audio ({})", a.name) },
            height: 0,
            width: 0,
            bandwidth: 128_000,
            size_est: None,
            audio_only: true,
            video_ref: None,
            audio_ref: Some(a.uri.clone()),
        });
    }

    Ok(ParsedManifest {
        kind: StreamKind::Hls,
        base_url: base_url.to_string(),
        title,
        duration: None,
        options,
        raw_body: text.to_string(),
    })
}

pub fn parse_hls_media(base_url: &str, text: &str, dims: Option<(u16, u16)>) -> Result<TrackPlaylist> {
    let mut segments = Vec::new();
    let mut media_seq = 0u64;
    let mut current_key: Option<AesKey> = None;
    let mut next_byte_range: Option<(u64, u64)> = None;
    let mut prev_br_end = 0u64;
    let mut next_disc = false;
    let mut total_dur = 0.0f64;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(v) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            media_seq = v.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            let attrs = parse_hls_attrs(rest);
            let method = attrs.get("METHOD").map(String::as_str).unwrap_or("NONE");
            match method {
                "NONE" => current_key = None,
                "AES-128" => {
                    let uri = attrs
                        .get("URI")
                        .ok_or_else(|| anyhow!("HLS AES-128 key missing URI"))?;
                    let abs = resolve_url(base_url, uri)?;
                    let iv = attrs.get("IV").and_then(|s| parse_hex_iv(s));
                    current_key = Some(AesKey { uri: abs, iv });
                }
                other => {
                    bail!("This video stream is DRM-protected ({other}) and cannot be saved");
                }
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let attrs = parse_hls_attrs(rest);
            if let Some(uri) = attrs.get("URI") {
                let abs = resolve_url(base_url, uri)?;
                let br = attrs.get("BYTERANGE").and_then(|r| parse_byte_range(r, 0));
                segments.push(SegmentSpec {
                    url: abs,
                    byte_range: br,
                    key: current_key.clone(),
                    media_seq,
                    discontinuity: false,
                    is_init: true,
                });
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            if let Some(br) = parse_byte_range(rest, prev_br_end) {
                prev_br_end = br.1 + 1;
                next_byte_range = Some(br);
            }
        } else if line.starts_with("#EXT-X-DISCONTINUITY") {
            next_disc = true;
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let d = rest.split(',').next().unwrap_or("").trim().parse::<f64>().unwrap_or(0.0);
            total_dur += d;
        } else if !line.starts_with('#') {
            let abs = resolve_url(base_url, line)?;
            segments.push(SegmentSpec {
                url: abs,
                byte_range: next_byte_range.take(),
                key: current_key.clone(),
                media_seq,
                discontinuity: next_disc,
                is_init: false,
            });
            media_seq += 1;
            next_disc = false;
        }
    }

    if segments.is_empty() {
        bail!("HLS playlist contains no media segments");
    }
    Ok(TrackPlaylist { segments, duration_secs: total_dur, dims })
}

// ============================================================================
// Zero-Dependency XML Parser + DASH (.mpd) Parser
// ============================================================================

#[derive(Debug, Clone)]
struct XmlNode {
    tag: String, // local tag name (without namespace prefix)
    attrs: HashMap<String, String>,
    text: String,
    children: Vec<XmlNode>,
}

impl XmlNode {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.get(name).map(String::as_str)
    }
    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlNode> {
        self.children.iter().filter(move |c| c.tag == name)
    }
    fn child(&self, name: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| c.tag == name)
    }
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let b = s.as_bytes();
    while i < b.len() {
        if b[i] == b'&' {
            if let Some(semi) = s[i..].find(';') {
                let ent = &s[i + 1..i + semi];
                let repl = match ent {
                    "amp" => Some("&".to_string()),
                    "lt" => Some("<".to_string()),
                    "gt" => Some(">".to_string()),
                    "quot" => Some("\"".to_string()),
                    "apos" => Some("'".to_string()),
                    _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                        u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32).map(|c| c.to_string())
                    }
                    _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32).map(|c| c.to_string()),
                    _ => None,
                };
                if let Some(r) = repl {
                    out.push_str(&r);
                    i += semi + 1;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn parse_xml(input: &str) -> Result<XmlNode> {
    let s = input.trim_start_matches('\u{feff}');
    let bytes = s.as_bytes();
    let mut pos = 0usize;
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut root: Option<XmlNode> = None;

    while pos < bytes.len() {
        if let Some(lt) = s[pos..].find('<') {
            if lt > 0 {
                if let Some(top) = stack.last_mut() {
                    let txt = s[pos..pos + lt].trim();
                    if !txt.is_empty() {
                        top.text.push_str(&unescape_xml(txt));
                    }
                }
            }
            pos += lt;
        } else {
            break;
        }

        // Comments <!-- ... -->
        if s[pos..].starts_with("<!--") {
            if let Some(end) = s[pos + 4..].find("-->") {
                pos += 4 + end + 3;
                continue;
            }
            break;
        }
        // CDATA <![CDATA[ ... ]]>
        if s[pos..].starts_with("<![CDATA[") {
            if let Some(end) = s[pos + 9..].find("]]>") {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&s[pos + 9..pos + 9 + end]);
                }
                pos += 9 + end + 3;
                continue;
            }
            break;
        }
        // Processing instruction <?...?> or <!DOCTYPE ...>
        if s[pos..].starts_with("<?") {
            if let Some(end) = s[pos + 2..].find("?>") {
                pos += 2 + end + 2;
                continue;
            }
            break;
        }
        if s[pos..].starts_with("<!") {
            if let Some(end) = s[pos + 2..].find('>') {
                pos += 2 + end + 1;
                continue;
            }
            break;
        }
        // Closing tag </...>
        if s[pos..].starts_with("</") {
            if let Some(end) = s[pos + 2..].find('>') {
                pos += 2 + end + 1;
                if let Some(node) = stack.pop() {
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    } else {
                        root = Some(node);
                    }
                }
                continue;
            }
            break;
        }

        // Opening tag <name attrs... [/]>
        pos += 1; // skip '<'
        let name_start = pos;
        while pos < bytes.len() && !matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>') {
            pos += 1;
        }
        let raw_tag = &s[name_start..pos];
        let tag = raw_tag.rsplit(':').next().unwrap_or(raw_tag).to_string();
        let mut attrs = HashMap::new();
        let mut self_closing = false;

        loop {
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() {
                break;
            }
            if bytes[pos] == b'>' {
                pos += 1;
                break;
            }
            if bytes[pos] == b'/' && bytes.get(pos + 1) == Some(&b'>') {
                self_closing = true;
                pos += 2;
                break;
            }
            let a_start = pos;
            while pos < bytes.len() && !matches!(bytes[pos], b'=' | b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/') {
                pos += 1;
            }
            let raw_k = &s[a_start..pos];
            let k = raw_k.rsplit(':').next().unwrap_or(raw_k).to_string();
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos < bytes.len() && bytes[pos] == b'=' {
                pos += 1;
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                if pos < bytes.len() && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
                    let q = bytes[pos];
                    pos += 1;
                    let v_start = pos;
                    while pos < bytes.len() && bytes[pos] != q {
                        pos += 1;
                    }
                    let v = unescape_xml(&s[v_start..pos]);
                    if pos < bytes.len() {
                        pos += 1;
                    }
                    attrs.insert(k, v);
                }
            }
        }

        let node = XmlNode { tag, attrs, text: String::new(), children: Vec::new() };
        if self_closing {
            if let Some(parent) = stack.last_mut() {
                parent.children.push(node);
            } else {
                root = Some(node);
            }
        } else {
            stack.push(node);
        }
    }

    root.or_else(|| stack.into_iter().next())
        .ok_or_else(|| anyhow!("Invalid DASH MPD XML"))
}

/// Parse ISO-8601 duration like `PT1H2M3.5S` or `P0DT0H4M12.34S` into seconds.
pub fn parse_iso_duration(s: &str) -> Option<f64> {
    let s = s.trim();
    if !s.starts_with('P') {
        return None;
    }
    let mut in_time = false;
    let mut num = String::new();
    let mut total = 0.0f64;
    let mut any = false;
    for ch in s[1..].chars() {
        if ch == 'T' {
            in_time = true;
            continue;
        }
        if ch.is_ascii_digit() || ch == '.' {
            num.push(ch);
            continue;
        }
        let v: f64 = num.parse().ok()?;
        num.clear();
        any = true;
        match (in_time, ch) {
            (false, 'D') => total += v * 86400.0,
            (false, 'W') => total += v * 7.0 * 86400.0,
            (true, 'H') => total += v * 3600.0,
            (true, 'M') => total += v * 60.0,
            (true, 'S') => total += v,
            _ => {}
        }
    }
    any.then_some(total)
}

fn expand_dash_template(tmpl: &str, rep_id: &str, bw: u64, number: Option<u64>, time: Option<u64>) -> String {
    let mut out = String::with_capacity(tmpl.len() + 32);
    let chars: Vec<char> = tmpl.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '$' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if let Some(end_rel) = chars[i + 1..].iter().position(|&c| c == '$') {
            let token: String = chars[i + 1..i + 1 + end_rel].iter().collect();
            i = i + 2 + end_rel;
            if token.is_empty() {
                out.push('$');
            } else if token == "RepresentationID" {
                out.push_str(rep_id);
            } else if let Some(fmt_num) = format_dash_var(&token, "Number", number) {
                out.push_str(&fmt_num);
            } else if let Some(fmt_time) = format_dash_var(&token, "Time", time) {
                out.push_str(&fmt_time);
            } else if let Some(fmt_bw) = format_dash_var(&token, "Bandwidth", Some(bw)) {
                out.push_str(&fmt_bw);
            } else {
                out.push('$');
                out.push_str(&token);
                out.push('$');
            }
        } else {
            out.push('$');
            i += 1;
        }
    }
    out
}

fn format_dash_var(token: &str, name: &str, val: Option<u64>) -> Option<String> {
    if token == name {
        return Some(val.unwrap_or(0).to_string());
    }
    let rest = token.strip_prefix(name)?;
    let fmt = rest.strip_prefix('%')?;
    // Handle e.g. 05d, 04u, d
    let width: usize = fmt.trim_end_matches(['d', 'u', 'i', 'x', 'X']).parse().unwrap_or(0);
    let v = val.unwrap_or(0);
    if fmt.ends_with('x') {
        Some(format!("{v:0width$x}"))
    } else if fmt.ends_with('X') {
        Some(format!("{v:0width$X}"))
    } else {
        Some(format!("{v:0width$}"))
    }
}

#[derive(Clone, Debug)]
struct DashRep {
    id: String,
    is_video: bool,
    is_audio: bool,
    is_mp4: bool,
    drm: bool,
    width: u16,
    height: u16,
    bandwidth: u64,
    codecs: String,
    duration_secs: f64,
    segments: Vec<SegmentSpec>,
}

fn combine_base_url(parent: &str, node: &XmlNode) -> String {
    if let Some(b) = node.child("BaseURL") {
        let t = b.text.trim();
        if !t.is_empty() {
            if let Ok(u) = resolve_url(parent, t) {
                return u;
            }
        }
    }
    parent.to_string()
}

fn parse_dash_reps(base_url: &str, text: &str) -> Result<(Option<f64>, Vec<DashRep>)> {
    let mpd = parse_xml(text)?;
    if mpd.tag != "MPD" {
        bail!("Not a valid DASH MPD document");
    }
    let mpd_dur = mpd.attr("mediaPresentationDuration").and_then(parse_iso_duration);
    let mpd_base = combine_base_url(base_url, &mpd);

    let mut reps = Vec::new();
    let mut rep_seq = 0usize;

    for period in mpd.children_named("Period") {
        let p_dur = period.attr("duration").and_then(parse_iso_duration).or(mpd_dur).unwrap_or(0.0);
        let p_base = combine_base_url(&mpd_base, period);

        for aset in period.children_named("AdaptationSet") {
            let a_base = combine_base_url(&p_base, aset);
            let a_mime = aset.attr("mimeType").unwrap_or("");
            let a_ctype = aset.attr("contentType").unwrap_or("");
            let a_codecs = aset.attr("codecs").unwrap_or("");
            let a_drm = aset.child("ContentProtection").is_some();
            let a_tmpl = aset.child("SegmentTemplate");
            let a_list = aset.child("SegmentList");

            for rep in aset.children_named("Representation") {
                rep_seq += 1;
                let r_id = rep.attr("id").map(str::to_string).unwrap_or_else(|| format!("r{rep_seq}"));
                let r_base = combine_base_url(&a_base, rep);
                let mime = rep.attr("mimeType").unwrap_or(a_mime).to_ascii_lowercase();
                let codecs = rep.attr("codecs").unwrap_or(a_codecs).to_string();
                let width: u16 = rep.attr("width").or_else(|| aset.attr("width")).and_then(|v| v.parse().ok()).unwrap_or(0);
                let height: u16 = rep.attr("height").or_else(|| aset.attr("height")).and_then(|v| v.parse().ok()).unwrap_or(0);
                let bw: u64 = rep.attr("bandwidth").and_then(|v| v.parse().ok()).unwrap_or(0);
                let drm = a_drm || rep.child("ContentProtection").is_some();

                let is_video = mime.starts_with("video/") || a_ctype == "video" || height > 0;
                let is_audio = !is_video && (mime.starts_with("audio/") || a_ctype == "audio");
                if !is_video && !is_audio {
                    continue;
                }
                let is_mp4 = mime.contains("mp4") || mime.is_empty() || codecs.contains("avc") || codecs.contains("mp4a") || codecs.contains("av01") || codecs.contains("hvc") || codecs.contains("hev");

                let segs = build_dash_segments(rep, a_tmpl, a_list, &r_base, &r_id, bw, p_dur)?;
                if segs.is_empty() {
                    continue;
                }
                reps.push(DashRep {
                    id: r_id,
                    is_video,
                    is_audio,
                    is_mp4,
                    drm,
                    width,
                    height,
                    bandwidth: bw,
                    codecs,
                    duration_secs: p_dur,
                    segments: segs,
                });
            }
        }
        // First period with playable streams is the main presentation
        if !reps.is_empty() {
            break;
        }
    }

    if reps.is_empty() {
        bail!("DASH manifest contains no video or audio representations");
    }
    let non_drm: Vec<DashRep> = reps.iter().filter(|r| !r.drm).cloned().collect();
    if non_drm.is_empty() {
        bail!("This DASH video stream is DRM-protected and cannot be saved");
    }
    Ok((mpd_dur, non_drm))
}

fn build_dash_segments(
    rep: &XmlNode,
    parent_tmpl: Option<&XmlNode>,
    parent_list: Option<&XmlNode>,
    base_url: &str,
    rep_id: &str,
    bw: u64,
    period_dur: f64,
) -> Result<Vec<SegmentSpec>> {
    let mut segs = Vec::new();
    let r_tmpl = rep.child("SegmentTemplate");
    let tmpl = r_tmpl.or(parent_tmpl);

    if let Some(t) = tmpl {
        // Merge attributes from parent AdaptationSet SegmentTemplate and child Representation SegmentTemplate
        let attr = |k: &str| -> Option<&str> { r_tmpl.and_then(|n| n.attr(k)).or_else(|| parent_tmpl.and_then(|n| n.attr(k))) };
        if let Some(init_t) = attr("initialization") {
            let init_rel = expand_dash_template(init_t, rep_id, bw, None, None);
            segs.push(SegmentSpec {
                url: resolve_url(base_url, &init_rel)?,
                byte_range: None,
                key: None,
                media_seq: 0,
                discontinuity: false,
                is_init: true,
            });
        }
        let media_t = attr("media").unwrap_or("");
        let timescale: u64 = attr("timescale").and_then(|v| v.parse().ok()).unwrap_or(1).max(1);
        let start_num: u64 = attr("startNumber").and_then(|v| v.parse().ok()).unwrap_or(1);
        let timeline = r_tmpl.and_then(|n| n.child("SegmentTimeline")).or_else(|| t.child("SegmentTimeline"));

        if let Some(tl) = timeline {
            let s_nodes: Vec<&XmlNode> = tl.children_named("S").collect();
            let mut cur_t = 0u64;
            let mut num = start_num;
            let period_end_ticks = (period_dur * timescale as f64).round() as u64;
            for (idx, s_node) in s_nodes.iter().enumerate() {
                if let Some(tv) = s_node.attr("t").and_then(|v| v.parse::<u64>().ok()) {
                    cur_t = tv;
                }
                let d: u64 = s_node.attr("d").and_then(|v| v.parse().ok()).unwrap_or(0);
                if d == 0 {
                    continue;
                }
                let r_raw: i64 = s_node.attr("r").and_then(|v| v.parse().ok()).unwrap_or(0);
                let repeats: u64 = if r_raw < 0 {
                    let next_t = s_nodes
                        .get(idx + 1)
                        .and_then(|n| n.attr("t"))
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(period_end_ticks);
                    if next_t > cur_t {
                        ((next_t - cur_t + d - 1) / d).clamp(1, 50_000)
                    } else {
                        1
                    }
                } else {
                    (r_raw as u64 + 1).min(50_000)
                };
                for _ in 0..repeats {
                    let rel = expand_dash_template(media_t, rep_id, bw, Some(num), Some(cur_t));
                    segs.push(SegmentSpec {
                        url: resolve_url(base_url, &rel)?,
                        byte_range: None,
                        key: None,
                        media_seq: num,
                        discontinuity: false,
                        is_init: false,
                    });
                    cur_t = cur_t.saturating_add(d);
                    num += 1;
                }
            }
            return Ok(segs);
        }

        if let Some(dur) = attr("duration").and_then(|v| v.parse::<u64>().ok()) {
            if dur > 0 && period_dur > 0.0 {
                let seg_sec = dur as f64 / timescale as f64;
                let count = ((period_dur / seg_sec).ceil() as u64).clamp(1, 50_000);
                for i in 0..count {
                    let num = start_num + i;
                    let rel = expand_dash_template(media_t, rep_id, bw, Some(num), Some(i * dur));
                    segs.push(SegmentSpec {
                        url: resolve_url(base_url, &rel)?,
                        byte_range: None,
                        key: None,
                        media_seq: num,
                        discontinuity: false,
                        is_init: false,
                    });
                }
                return Ok(segs);
            }
        }
    }

    if let Some(list) = rep.child("SegmentList").or(parent_list) {
        if let Some(init) = list.child("Initialization") {
            let u = init
                .attr("sourceURL")
                .map(|s| resolve_url(base_url, s))
                .transpose()?
                .unwrap_or_else(|| base_url.to_string());
            let br = init.attr("range").and_then(parse_dash_range);
            segs.push(SegmentSpec {
                url: u,
                byte_range: br,
                key: None,
                media_seq: 0,
                discontinuity: false,
                is_init: true,
            });
        }
        for (idx, su) in list.children_named("SegmentURL").enumerate() {
            let u = su
                .attr("media")
                .map(|s| resolve_url(base_url, s))
                .transpose()?
                .unwrap_or_else(|| base_url.to_string());
            let br = su.attr("mediaRange").and_then(parse_dash_range);
            segs.push(SegmentSpec {
                url: u,
                byte_range: br,
                key: None,
                media_seq: idx as u64 + 1,
                discontinuity: false,
                is_init: false,
            });
        }
        return Ok(segs);
    }

    // SegmentBase or single-file BaseURL representation
    if base_url.starts_with("http://") || base_url.starts_with("https://") {
        segs.push(SegmentSpec {
            url: base_url.to_string(),
            byte_range: None,
            key: None,
            media_seq: 0,
            discontinuity: false,
            is_init: false,
        });
    }
    Ok(segs)
}

fn parse_dash_range(r: &str) -> Option<(u64, u64)> {
    let (a, b) = r.trim().split_once('-')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

pub fn parse_dash_mpd(base_url: &str, text: &str) -> Result<ParsedManifest> {
    let (dur, reps) = parse_dash_reps(base_url, text)?;
    let title = guess_title_from_url(base_url);

    // Best MP4 audio track (preferred so native MP4 muxer joins cleanly)
    let mut audio_reps: Vec<&DashRep> = reps.iter().filter(|r| r.is_audio).collect();
    audio_reps.sort_by(|a, b| b.is_mp4.cmp(&a.is_mp4).then_with(|| b.bandwidth.cmp(&a.bandwidth)));
    let best_audio = audio_reps.first().copied();

    let mut video_reps: Vec<&DashRep> = reps.iter().filter(|r| r.is_video).collect();
    let v_codec_rank = |c: &str| -> u8 {
        let lc = c.to_ascii_lowercase();
        if lc.contains("avc1") {
            4
        } else if lc.contains("hvc1") || lc.contains("hev1") {
            3
        } else if lc.contains("av01") {
            2
        } else {
            1
        }
    };
    video_reps.sort_by(|a, b| {
        b.height
            .cmp(&a.height)
            .then_with(|| b.is_mp4.cmp(&a.is_mp4))
            .then_with(|| v_codec_rank(&b.codecs).cmp(&v_codec_rank(&a.codecs)))
            .then_with(|| b.bandwidth.cmp(&a.bandwidth))
    });

    let mut seen_h: HashSet<u16> = HashSet::new();
    let mut options = Vec::new();
    for (idx, v) in video_reps.iter().enumerate() {
        if v.height > 0 && !seen_h.insert(v.height) {
            continue;
        }
        let abw = best_audio.map(|a| a.bandwidth).unwrap_or(0);
        let size_est = dur.and_then(|d| {
            let total_bw = v.bandwidth + abw;
            (d > 0.0 && total_bw > 0).then_some(((d * total_bw as f64) / 8.0) as i64)
        });
        let label = quality_label(v.height, v.bandwidth, idx);
        let fid = if v.height > 0 {
            format!("native:dash:{}p", v.height)
        } else {
            format!("native:dash:v{idx}")
        };
        options.push(StreamOption {
            format_id: fid,
            label,
            detail: "Video and sound".into(),
            height: v.height,
            width: v.width,
            bandwidth: v.bandwidth,
            size_est,
            audio_only: false,
            video_ref: Some(v.id.clone()),
            audio_ref: best_audio.map(|a| a.id.clone()),
        });
    }

    if let Some(a) = best_audio {
        let size_est = dur.and_then(|d| (d > 0.0 && a.bandwidth > 0).then_some(((d * a.bandwidth as f64) / 8.0) as i64));
        options.push(StreamOption {
            format_id: "native:dash:audio".into(),
            label: "Sound only".into(),
            detail: "Audio track".into(),
            height: 0,
            width: 0,
            bandwidth: a.bandwidth,
            size_est,
            audio_only: true,
            video_ref: None,
            audio_ref: Some(a.id.clone()),
        });
    }

    Ok(ParsedManifest {
        kind: StreamKind::Dash,
        base_url: base_url.to_string(),
        title,
        duration: dur,
        options,
        raw_body: text.to_string(),
    })
}

fn quality_label(height: u16, bw: u64, idx: usize) -> String {
    match height {
        4320..=u16::MAX => "8K".into(),
        2160..=4319 => "4K".into(),
        1440..=2159 => "1440p".into(),
        1..=1439 => format!("{height}p"),
        0 => {
            if bw >= 1_000_000 {
                format!("{:.1} Mbps", bw as f64 / 1_000_000.0)
            } else if bw > 0 {
                format!("{} kbps", bw / 1000)
            } else if idx == 0 {
                "Best".into()
            } else {
                format!("Stream {}", idx + 1)
            }
        }
    }
}

fn guess_title_from_url(url: &str) -> String {
    if let Ok(u) = Url::parse(url) {
        if let Some(seg) = u.path_segments().and_then(|mut s| s.next_back()).filter(|s| !s.is_empty()) {
            let dec = percent_encoding::percent_decode_str(seg).decode_utf8_lossy();
            let stem = util::split_ext(&dec).0;
            if !stem.is_empty() && !matches!(stem.to_ascii_lowercase().as_str(), "master" | "index" | "playlist" | "manifest" | "stream") {
                return stem;
            }
        }
        if let Some(h) = u.host_str() {
            return format!("Video from {}", h.trim_start_matches("www."));
        }
    }
    "Video".into()
}

// ============================================================================
// Probing (Zero yt-dlp / Zero ffmpeg!)
// ============================================================================

async fn fetch_text(client: &Client, url: &str) -> Result<(String, String, String)> {
    let resp = tokio::time::timeout(Duration::from_secs(20), client.get(url).send())
        .await
        .context("Manifest request timed out")??
        .error_for_status()?;
    let final_url = resp.url().to_string();
    let ct = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = resp.bytes().await?;
    if bytes.len() > 8 * 1024 * 1024 {
        bail!("Manifest too large");
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok((final_url, ct, text))
}

pub async fn probe_manifest(url: &str, headers: &HashMap<String, String>) -> Result<ParsedManifest> {
    let client = make_client(headers)?;
    let (final_url, ct, body) = fetch_text(&client, url).await?;
    let kind = detect_manifest_body(&final_url, &ct, &body)
        .ok_or_else(|| anyhow!("Not an HLS or DASH manifest"))?;
    let mut parsed = match kind {
        StreamKind::Hls => parse_hls_master(&final_url, &body)?,
        StreamKind::Dash => parse_dash_mpd(&final_url, &body)?,
    };
    // For HLS master playlists, do one quick GET on the top variant to compute exact duration & size estimates
    if parsed.kind == StreamKind::Hls && parsed.duration.is_none() {
        if let Some(vurl) = parsed.options.first().and_then(|o| o.video_ref.as_deref()) {
            if vurl != parsed.base_url {
                if let Ok((vfinal, _, vbody)) = fetch_text(&client, vurl).await {
                    if let Ok(pl) = parse_hls_media(&vfinal, &vbody, None) {
                        if pl.duration_secs > 0.0 {
                            parsed.duration = Some(pl.duration_secs);
                            for opt in &mut parsed.options {
                                if opt.bandwidth > 0 {
                                    opt.size_est = Some(((pl.duration_secs * opt.bandwidth as f64) / 8.0) as i64);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(parsed)
}

pub async fn probe_video_info(url: &str, headers: &HashMap<String, String>) -> Result<VideoInfo> {
    let parsed = probe_manifest(url, headers).await?;
    let options = parsed
        .options
        .into_iter()
        .map(|o| VideoOption {
            format: o.format_id,
            label: o.label,
            detail: o.detail,
            size: o.size_est,
        })
        .collect();
    Ok(VideoInfo {
        title: parsed.title,
        uploader: None,
        duration: parsed.duration,
        thumbnail: None,
        options,
        has_ffmpeg: true, // Native Rust muxer joins video and sound with zero ffmpeg!
    })
}

// ============================================================================
// Parallel Resumable Segment Downloader + Native Muxing
// ============================================================================

pub fn seg_work_dir(d: &Download) -> PathBuf {
    Path::new(&d.save_dir).join(format!(".haul-seg-{}", d.id))
}

/// Download a parsed HLS or DASH stream natively and mux to a standard `.mp4` / `.m4a`.
pub async fn run_native(eng: &Arc<Engine>, d: &Download, job: &Arc<Job>) -> Result<()> {
    let headers: HashMap<String, String> = serde_json::from_str(&d.headers).unwrap_or_default();
    let client = make_client(&headers)?;

    eng.emit_progress(&ProgressEvent {
        id: d.id,
        downloaded: d.downloaded,
        size: d.size,
        speed: 0.0,
        eta: None,
        pieces: vec![],
        phase: "Reading stream playlist".into(),
    });

    let parsed = probe_manifest(&d.url, &headers).await?;
    let want = d.format_id.as_deref().unwrap_or("");
    let chosen = parsed
        .options
        .iter()
        .find(|o| o.format_id == want)
        .or_else(|| parsed.options.first())
        .ok_or_else(|| anyhow!("No playable stream found in playlist"))?
        .clone();

    let (video_pl, audio_pl) = match parsed.kind {
        StreamKind::Hls => {
            let v_pl = if let Some(vurl) = &chosen.video_ref {
                let dims = (chosen.width > 0 && chosen.height > 0).then_some((chosen.width, chosen.height));
                if vurl == &parsed.base_url {
                    Some(parse_hls_media(&parsed.base_url, &parsed.raw_body, dims)?)
                } else {
                    let (vfinal, _, vbody) = fetch_text(&client, vurl).await?;
                    Some(parse_hls_media(&vfinal, &vbody, dims)?)
                }
            } else {
                None
            };
            let a_pl = if let Some(aurl) = &chosen.audio_ref {
                let (afinal, _, abody) = fetch_text(&client, aurl).await?;
                Some(parse_hls_media(&afinal, &abody, None)?)
            } else {
                None
            };
            (v_pl, a_pl)
        }
        StreamKind::Dash => {
            let (_, reps) = parse_dash_reps(&parsed.base_url, &parsed.raw_body)?;
            let v_pl = chosen.video_ref.as_deref().and_then(|id| {
                reps.iter().find(|r| r.id == id && r.is_video).map(|r| TrackPlaylist {
                    segments: r.segments.clone(),
                    duration_secs: r.duration_secs,
                    dims: (r.width > 0 && r.height > 0).then_some((r.width, r.height)),
                })
            });
            let a_pl = chosen.audio_ref.as_deref().and_then(|id| {
                reps.iter().find(|r| r.id == id && r.is_audio).map(|r| TrackPlaylist {
                    segments: r.segments.clone(),
                    duration_secs: r.duration_secs,
                    dims: None,
                })
            });
            (v_pl, a_pl)
        }
    };

    run_track_playlists(eng, d, job, &client, video_pl, audio_pl, chosen.audio_only, chosen.size_est).await
}

/// Core parallel resumable segment runner + native MP4 muxer (shared by HLS, DASH, and YouTube HLS!).
pub async fn run_track_playlists(
    eng: &Arc<Engine>,
    d: &Download,
    job: &Arc<Job>,
    client: &Client,
    video_pl: Option<TrackPlaylist>,
    audio_pl: Option<TrackPlaylist>,
    audio_only: bool,
    size_est: Option<i64>,
) -> Result<()> {
    std::fs::create_dir_all(&d.save_dir)?;
    let work_dir = seg_work_dir(d);
    std::fs::create_dir_all(&work_dir)?;

    let mut tasks: Vec<(bool, usize, SegmentSpec, PathBuf)> = Vec::new();
    let mut v_files = Vec::new();
    let mut v_disc = HashSet::new();
    let mut a_files = Vec::new();
    let mut a_disc = HashSet::new();
    let fallback_dims = video_pl.as_ref().and_then(|p| p.dims);

    if let Some(vp) = &video_pl {
        for (i, seg) in vp.segments.iter().enumerate() {
            let path = work_dir.join(format!("v_{i:06}.seg"));
            if seg.discontinuity {
                v_disc.insert(i);
            }
            v_files.push(path.clone());
            tasks.push((true, i, seg.clone(), path));
        }
    }
    if let Some(ap) = &audio_pl {
        for (i, seg) in ap.segments.iter().enumerate() {
            let path = work_dir.join(format!("a_{i:06}.seg"));
            if seg.discontinuity {
                a_disc.insert(i);
            }
            a_files.push(path.clone());
            tasks.push((false, i, seg.clone(), path));
        }
    }

    let total_segs = tasks.len();
    if total_segs == 0 {
        bail!("No segments to download");
    }

    let done_segs = Arc::new(AtomicUsize::new(0));
    let bytes_got = Arc::new(AtomicU64::new(0));
    let seg_done_flags = Arc::new(Mutex::new(vec![false; total_segs]));
    let key_cache: Arc<Mutex<HashMap<String, [u8; 16]>>> = Arc::new(Mutex::new(HashMap::new()));

    // Account for segments already completed from a previous paused run
    for (idx, (_, _, _, path)) in tasks.iter().enumerate() {
        if let Ok(m) = std::fs::metadata(path) {
            if m.len() > 0 {
                done_segs.fetch_add(1, Ordering::Relaxed);
                bytes_got.fetch_add(m.len(), Ordering::Relaxed);
                seg_done_flags.lock().await[idx] = true;
            }
        }
    }

    let conns = (d.connections as usize).clamp(1, 12);
    let sem = Arc::new(Semaphore::new(conns));
    let first_err: Arc<Mutex<Option<anyhow::Error>>> = Arc::new(Mutex::new(None));

    // Progress reporter task
    let prog_done = done_segs.clone();
    let prog_bytes = bytes_got.clone();
    let prog_flags = seg_done_flags.clone();
    let prog_eng = eng.clone();
    let prog_cancel = job.cancel.clone();
    let dl_id = d.id;
    let reporter_stop = tokio_util::sync::CancellationToken::new();
    let rep_stop_clone = reporter_stop.clone();

    let reporter = tokio::spawn(async move {
        let mut last_bytes = prog_bytes.load(Ordering::Relaxed);
        let mut last_t = Instant::now();
        let mut speed_ema = 0.0f64;
        let mut last_db = Instant::now();
        loop {
            tokio::select! {
                _ = rep_stop_clone.cancelled() => break,
                _ = prog_cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_millis(350)) => {}
            }
            let got = prog_bytes.load(Ordering::Relaxed);
            let fin = prog_done.load(Ordering::Relaxed);
            let dt = last_t.elapsed().as_secs_f64().max(0.05);
            let inst_speed = (got.saturating_sub(last_bytes)) as f64 / dt;
            speed_ema = if speed_ema <= 0.0 { inst_speed } else { speed_ema * 0.7 + inst_speed * 0.3 };
            last_bytes = got;
            last_t = Instant::now();

            let est_total = if fin > 0 && fin < total_segs {
                let avg = got as f64 / fin as f64;
                Some((avg * total_segs as f64) as i64)
            } else if fin == total_segs {
                Some(got as i64)
            } else {
                size_est
            };
            let eta = match (est_total, speed_ema > 1.0) {
                (Some(tot), true) if tot > got as i64 => Some((tot - got as i64) as f64 / speed_ema),
                _ => None,
            };

            let flags = prog_flags.lock().await;
            let pieces = group_segment_pieces(&flags, got as i64);
            drop(flags);

            prog_eng.emit_progress(&ProgressEvent {
                id: dl_id,
                downloaded: got as i64,
                size: est_total,
                speed: speed_ema,
                eta,
                pieces,
                phase: format!("Receiving data ({fin}/{total_segs})"),
            });
            if last_db.elapsed() > Duration::from_secs(2) {
                last_db = Instant::now();
                let _ = prog_eng.db.set_progress(dl_id, got as i64, est_total);
            }
        }
    });

    // Spawn worker tasks for remaining segments
    let mut handles = Vec::new();
    for (task_idx, (_, _, seg, path)) in tasks.into_iter().enumerate() {
        if seg_done_flags.lock().await[task_idx] {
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
        let client = client.clone();
        let job = job.clone();
        let bytes_got = bytes_got.clone();
        let done_segs = done_segs.clone();
        let seg_done_flags = seg_done_flags.clone();
        let key_cache = key_cache.clone();
        let first_err = first_err.clone();

        handles.push(tokio::spawn(async move {
            let _permit = permit;
            match download_one_segment(&client, &seg, &path, &job, &bytes_got, &key_cache).await {
                Ok(()) => {
                    done_segs.fetch_add(1, Ordering::Relaxed);
                    seg_done_flags.lock().await[task_idx] = true;
                }
                Err(e) => {
                    if !job.cancel.is_cancelled() {
                        let mut slot = first_err.lock().await;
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
    reporter_stop.cancel();
    let _ = reporter.await;

    if job.cancel.is_cancelled() {
        let _ = eng.db.set_progress(d.id, bytes_got.load(Ordering::Relaxed) as i64, size_est);
        return Ok(());
    }
    if let Some(e) = first_err.lock().await.take() {
        return Err(e);
    }

    // Mux into standard fast-start MP4 / M4A
    let got_now = bytes_got.load(Ordering::Relaxed) as i64;
    eng.emit_progress(&ProgressEvent {
        id: d.id,
        downloaded: got_now,
        size: Some(got_now),
        speed: 0.0,
        eta: None,
        pieces: vec![Piece { w: 1.0, fill: 1.0, active: false, got: got_now }],
        phase: "Joining video and sound".into(),
    });

    let ext = if audio_only { "m4a" } else { "mp4" };
    let stem = util::split_ext(&d.file_name).0;
    let base_name = if stem.is_empty() { "Video".to_string() } else { stem };
    let final_name = util::free_final_name(Path::new(&d.save_dir), &util::sanitize(&format!("{base_name}.{ext}")));
    let final_path = Path::new(&d.save_dir).join(&final_name);
    let tmp_out = work_dir.join(format!("muxed.{ext}"));

    let wd = work_dir.clone();
    let tout = tmp_out.clone();
    let mux_res = tokio::task::spawn_blocking(move || {
        mp4mux::mux_segments(&v_files, &v_disc, &a_files, &a_disc, &wd, fallback_dims, &tout)
    })
    .await?;

    if let Err(e) = mux_res {
        // Optional graceful fallback to ffmpeg if installed and codec was exotic
        if let Some(ff) = crate::video::ffmpeg(eng) {
            mux_with_ffmpeg_fallback(&ff, &work_dir, &tmp_out).await.map_err(|_| e)?;
        } else {
            return Err(e);
        }
    }

    std::fs::rename(&tmp_out, &final_path).or_else(|_| {
        std::fs::copy(&tmp_out, &final_path)?;
        let _ = std::fs::remove_file(&tmp_out);
        Ok::<(), std::io::Error>(())
    })?;
    let _ = std::fs::remove_dir_all(&work_dir);

    let size = std::fs::metadata(&final_path).map(|m| m.len() as i64).ok();
    eng.db.set_file_name(d.id, &final_name)?;
    eng.db.set_progress(d.id, size.unwrap_or(got_now), size)?;
    let mut d2 = eng.db.get(d.id)?;
    d2.file_name = final_name;
    eng.finish(&d2, &final_path, None).await
}

async fn download_one_segment(
    client: &Client,
    seg: &SegmentSpec,
    dest: &Path,
    job: &Arc<Job>,
    bytes_got: &Arc<AtomicU64>,
    key_cache: &Arc<Mutex<HashMap<String, [u8; 16]>>>,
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
        match try_fetch_segment(client, seg, dest, job, bytes_got, key_cache).await {
            Ok(()) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("Segment download failed")))
}

async fn try_fetch_segment(
    client: &Client,
    seg: &SegmentSpec,
    dest: &Path,
    job: &Arc<Job>,
    bytes_got: &Arc<AtomicU64>,
    key_cache: &Arc<Mutex<HashMap<String, [u8; 16]>>>,
) -> Result<()> {
    let mut req = client.get(&seg.url);
    if let Some((start, end)) = seg.byte_range {
        req = req.header(header::RANGE, format!("bytes={start}-{end}"));
    }
    let resp = tokio::select! {
        r = tokio::time::timeout(Duration::from_secs(30), req.send()) => r.context("Segment timed out")??,
        _ = job.cancel.cancelled() => return Ok(()),
    };
    if !resp.status().is_success() {
        bail!("Segment HTTP {}", resp.status().as_u16());
    }

    let mut data = Vec::new();
    let mut stream = resp.bytes_stream();
    let mut added = 0u64;
    loop {
        let item = tokio::select! {
            c = tokio::time::timeout(Duration::from_secs(30), stream.next()) => c.context("Segment stalled")?,
            _ = job.cancel.cancelled() => {
                bytes_got.fetch_sub(added, Ordering::Relaxed);
                return Ok(());
            }
        };
        let Some(chunk) = item else { break };
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => {
                bytes_got.fetch_sub(added, Ordering::Relaxed);
                return Err(e.into());
            }
        };
        job.limit.acquire(chunk.len()).await;
        data.extend_from_slice(&chunk);
        added += chunk.len() as u64;
        bytes_got.fetch_add(chunk.len() as u64, Ordering::Relaxed);
    }

    // Decrypt AES-128-CBC if HLS segment has EXT-X-KEY
    if let Some(k) = &seg.key {
        let key_bytes = fetch_aes_key(client, &k.uri, key_cache).await?;
        let iv = k.iv.unwrap_or_else(|| {
            let mut iv = [0u8; 16];
            iv[8..16].copy_from_slice(&seg.media_seq.to_be_bytes());
            iv
        });
        data = mp4mux::aes128_cbc_decrypt(&key_bytes, &iv, &data)?;
    }

    let part = dest.with_extension("part");
    tokio::fs::write(&part, &data).await?;
    tokio::fs::rename(&part, dest).await?;
    Ok(())
}

async fn fetch_aes_key(
    client: &Client,
    uri: &str,
    cache: &Arc<Mutex<HashMap<String, [u8; 16]>>>,
) -> Result<[u8; 16]> {
    if let Some(k) = cache.lock().await.get(uri).copied() {
        return Ok(k);
    }
    let bytes = tokio::time::timeout(Duration::from_secs(15), client.get(uri).send())
        .await??
        .error_for_status()?
        .bytes()
        .await?;
    if bytes.len() != 16 {
        bail!("Invalid AES-128 key length ({} bytes)", bytes.len());
    }
    let mut k = [0u8; 16];
    k.copy_from_slice(&bytes);
    cache.lock().await.insert(uri.to_string(), k);
    Ok(k)
}

fn group_segment_pieces(done: &[bool], total_got: i64) -> Vec<Piece> {
    let n = done.len();
    if n == 0 {
        return vec![];
    }
    let buckets = n.min(24);
    let mut out = Vec::with_capacity(buckets);
    let total_done = done.iter().filter(|&&b| b).count().max(1) as f64;
    for b in 0..buckets {
        let s = (b * n) / buckets;
        let e = ((b + 1) * n) / buckets;
        let len = (e - s).max(1);
        let d = done[s..e].iter().filter(|&&x| x).count();
        out.push(Piece {
            w: len as f32 / n as f32,
            fill: d as f32 / len as f32,
            active: d > 0 && d < len,
            got: ((d as f64 / total_done) * total_got as f64) as i64,
        });
    }
    out
}

async fn mux_with_ffmpeg_fallback(ff: &Path, work_dir: &Path, out: &Path) -> Result<()> {
    // Concatenate v_*.seg (and a_*.seg if present) and remux via ffmpeg -c copy
    let mut v_all = Vec::new();
    let mut a_all = Vec::new();
    for e in std::fs::read_dir(work_dir)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("v_") && name.ends_with(".seg") {
            v_all.push(e.path());
        } else if name.starts_with("a_") && name.ends_with(".seg") {
            a_all.push(e.path());
        }
    }
    v_all.sort();
    a_all.sort();
    let concat = |files: &[PathBuf], dst: &Path| -> Result<()> {
        let mut f = std::fs::File::create(dst)?;
        for p in files {
            let mut src = std::fs::File::open(p)?;
            std::io::copy(&mut src, &mut f)?;
        }
        Ok(())
    };
    let mut c = tokio::process::Command::new(ff);
    c.arg("-y");
    #[cfg(windows)]
    c.creation_flags(0x0800_0000);
    if !v_all.is_empty() {
        let vp = work_dir.join("cat_v.bin");
        concat(&v_all, &vp)?;
        c.arg("-i").arg(&vp);
    }
    if !a_all.is_empty() {
        let ap = work_dir.join("cat_a.bin");
        concat(&a_all, &ap)?;
        c.arg("-i").arg(&ap);
    }
    c.args(["-c", "copy", "-movflags", "+faststart"]).arg(out);
    let st = c.status().await?;
    if !st.success() {
        bail!("ffmpeg remux failed");
    }
    Ok(())
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hls_master_and_media_parsing() {
        let master = r#"#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aud",NAME="English",DEFAULT=YES,URI="audio/en.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,CODECS="avc1.640028,mp4a.40.2",AUDIO="aud"
video/1080.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720,CODECS="avc1.4d401f,mp4a.40.2",AUDIO="aud"
video/720.m3u8
"#;
        let parsed = parse_hls_master("https://cdn.example.com/hls/master.m3u8", master).unwrap();
        assert_eq!(parsed.options.len(), 3); // 1080p, 720p, Sound only
        assert_eq!(parsed.options[0].label, "1080p");
        assert_eq!(parsed.options[0].video_ref.as_deref(), Some("https://cdn.example.com/hls/video/1080.m3u8"));
        assert_eq!(parsed.options[0].audio_ref.as_deref(), Some("https://cdn.example.com/hls/audio/en.m3u8"));
        assert_eq!(parsed.options[2].format_id, "native:hls:audio");

        let media = r#"#EXTM3U
#EXT-X-VERSION:7
#EXT-X-MEDIA-SEQUENCE:10
#EXT-X-KEY:METHOD=AES-128,URI="key.bin"
#EXT-X-MAP:URI="init.mp4"
#EXTINF:6.0,
seg10.m4s
#EXT-X-DISCONTINUITY
#EXTINF:4.5,
seg11.m4s
"#;
        let pl = parse_hls_media("https://cdn.example.com/hls/video/1080.m3u8", media, Some((1920, 1080))).unwrap();
        assert_eq!(pl.segments.len(), 3); // init + 2 segs
        assert!(pl.segments[0].is_init);
        assert_eq!(pl.segments[1].media_seq, 10);
        assert_eq!(pl.segments[2].media_seq, 11);
        assert!(pl.segments[2].discontinuity);
        assert!((pl.duration_secs - 10.5).abs() < 0.01);
        assert_eq!(pl.segments[1].key.as_ref().unwrap().uri, "https://cdn.example.com/hls/video/key.bin");
    }

    #[test]
    fn dash_mpd_segment_timeline_and_duration_parsing() {
        assert_eq!(parse_iso_duration("PT1H2M3.5S"), Some(3723.5));
        assert_eq!(parse_iso_duration("PT45S"), Some(45.0));

        let mpd = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD mediaPresentationDuration="PT12S">
  <Period>
    <AdaptationSet mimeType="video/mp4">
      <SegmentTemplate timescale="1000" initialization="$RepresentationID$/init.mp4" media="$RepresentationID$/seg_$Number%03d$.m4s" startNumber="1">
        <SegmentTimeline>
          <S t="0" d="4000" r="2"/>
        </SegmentTimeline>
      </SegmentTemplate>
      <Representation id="v1080" width="1920" height="1080" bandwidth="4000000" codecs="avc1.640028"/>
      <Representation id="v720" width="1280" height="720" bandwidth="2000000" codecs="avc1.4d401f"/>
    </AdaptationSet>
    <AdaptationSet mimeType="audio/mp4">
      <Representation id="a128" bandwidth="128000" codecs="mp4a.40.2">
        <BaseURL>audio_128.m4a</BaseURL>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let parsed = parse_dash_mpd("https://media.example.com/vod/manifest.mpd", mpd).unwrap();
        assert_eq!(parsed.duration, Some(12.0));
        assert_eq!(parsed.options.len(), 3); // 1080p, 720p, Sound only
        assert_eq!(parsed.options[0].label, "1080p");
        assert!(parsed.options[0].size_est.unwrap() > 6_000_000);

        let (_, reps) = parse_dash_reps("https://media.example.com/vod/manifest.mpd", mpd).unwrap();
        let v1080 = reps.iter().find(|r| r.id == "v1080").unwrap();
        assert_eq!(v1080.segments.len(), 4); // init + 3 segments (r=2 -> 3 total)
        assert_eq!(v1080.segments[0].url, "https://media.example.com/vod/v1080/init.mp4");
        assert_eq!(v1080.segments[1].url, "https://media.example.com/vod/v1080/seg_001.m4s");
        assert_eq!(v1080.segments[3].url, "https://media.example.com/vod/v1080/seg_003.m4s");
        let a128 = reps.iter().find(|r| r.id == "a128").unwrap();
        assert_eq!(a128.segments.len(), 1);
        assert_eq!(a128.segments[0].url, "https://media.example.com/vod/audio_128.m4a");
    }

    #[test]
    fn hls_drm_is_rejected_cleanly() {
        let media = "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://fairplay\"\n#EXTINF:6,\nseg.ts\n";
        let err = parse_hls_media("https://example.com/p.m3u8", media, None).unwrap_err();
        assert!(err.to_string().contains("DRM"));
    }

    #[tokio::test]
    async fn end_to_end_localhost_aes128_hls_to_mp4() {
        use axum::{routing::get, Router};

        // Build a valid MPEG-TS segment containing H.264 (SPS+PPS+IDR) + ADTS AAC
        let mut ts = Vec::new();
        let make_pkt = |pid: u16, pusi: bool, cc: u8, payload: &[u8]| -> [u8; 188] {
            let mut pkt = [0xFFu8; 188];
            pkt[0] = 0x47;
            pkt[1] = (if pusi { 0x40 } else { 0 }) | ((pid >> 8) as u8 & 0x1F);
            pkt[2] = (pid & 0xFF) as u8;
            let pad = 184 - payload.len();
            pkt[3] = 0x30 | (cc & 0x0F);
            pkt[4] = (pad - 1) as u8;
            if pad >= 2 {
                pkt[5] = 0x00;
            }
            pkt[4 + pad..188].copy_from_slice(payload);
            pkt
        };
        let pat = [0x00, 0x00, 0xB0, 0x0D, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01, 0xE1, 0x00, 0, 0, 0, 0];
        let pmt = [
            0x00, 0x02, 0xB0, 0x17, 0x00, 0x01, 0xC1, 0x00, 0x00, 0xE1, 0x01, 0xF0, 0x00,
            0x1B, 0xE1, 0x01, 0xF0, 0x00, 0x0F, 0xE1, 0x02, 0xF0, 0x00, 0, 0, 0, 0,
        ];
        ts.extend_from_slice(&make_pkt(0x0000, true, 0, &pat));
        ts.extend_from_slice(&make_pkt(0x0100, true, 0, &pmt));
        let sps: &[u8] = &[0x67, 0x42, 0xC0, 0x1E, 0xD9, 0x00, 0xA0, 0x2F, 0xFE, 0x58, 0x40, 0x00, 0x00, 0x03, 0x00, 0x40, 0x00, 0x00, 0x0F, 0x03, 0xC5, 0x8B, 0x65, 0x80];
        let pps: &[u8] = &[0x68, 0xCE, 0x3C, 0x80];
        let idr: &[u8] = &[0x65, 0x88, 0x84, 0x12, 0x34, 0x56];
        let mut pes_v = vec![0x00, 0x00, 0x01, 0xE0, 0x00, 0x00, 0x80, 0x80, 0x05, 0x21, 0x00, 0x05, 0xBF, 0x21];
        for nal in [sps, pps, idr] {
            pes_v.extend_from_slice(&[0, 0, 0, 1]);
            pes_v.extend_from_slice(nal);
        }
        ts.extend_from_slice(&make_pkt(0x0101, true, 0, &pes_v));
        let aac_data = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF];
        let flen = 7 + aac_data.len();
        let adts = [0xFF, 0xF1, (1 << 6) | (3 << 2), (2 << 6) | ((flen >> 11) as u8 & 3), ((flen >> 3) & 0xFF) as u8, (((flen & 7) as u8) << 5) | 0x1F, 0xFC];
        let mut pes_a = vec![0x00, 0x00, 0x01, 0xC0, 0x00, 0x00, 0x80, 0x80, 0x05, 0x21, 0x00, 0x05, 0xBF, 0x21];
        pes_a.extend_from_slice(&adts);
        pes_a.extend_from_slice(&aac_data);
        ts.extend_from_slice(&make_pkt(0x0102, true, 0, &pes_a));

        // Encrypt TS with AES-128-CBC using media sequence 5 as default IV
        let key: [u8; 16] = [0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xA9, 0xBA, 0xCB, 0xDC, 0xED, 0xFE, 0x0F];
        let mut iv = [0u8; 16];
        iv[8..16].copy_from_slice(&5u64.to_be_bytes());
        let enc_ts = Arc::new(mp4mux::aes128_cbc_encrypt_test(&key, &iv, &ts));
        let key_arc = Arc::new(key.to_vec());

        let app = Router::new()
            .route("/master.m3u8", get(|| async {
                "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720\n720.m3u8\n"
            }))
            .route("/720.m3u8", get(|| async {
                "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:5\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:4.0,\nseg5.ts\n#EXT-X-ENDLIST\n"
            }))
            .route("/key.bin", get({ let k = key_arc.clone(); move || { let k = k.clone(); async move { (*k).clone() } } }))
            .route("/seg5.ts", get({ let s = enc_ts.clone(); move || { let s = s.clone(); async move { (*s).clone() } } }));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { let _ = axum::serve(listener, app).await; });

        let master_url = format!("http://{addr}/master.m3u8");
        let parsed = probe_manifest(&master_url, &HashMap::new()).await.unwrap();
        assert_eq!(parsed.options[0].label, "720p");
        assert_eq!(parsed.duration, Some(4.0));

        let client = make_client(&HashMap::new()).unwrap();
        let (_, _, media_txt) = fetch_text(&client, parsed.options[0].video_ref.as_deref().unwrap()).await.unwrap();
        let pl = parse_hls_media(parsed.options[0].video_ref.as_deref().unwrap(), &media_txt, Some((1280, 720))).unwrap();

        let tmp = std::env::temp_dir().join(format!("haul_hls_e2e_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let seg_file = tmp.join("v_000000.seg");

        let job = Arc::new(Job {
            cancel: tokio_util::sync::CancellationToken::new(),
            limit: Arc::new(crate::engine::Limiter::new(0)),
            stop: std::sync::Mutex::new(crate::engine::StopReason::None),
        });
        let got = Arc::new(AtomicU64::new(0));
        let kcache = Arc::new(Mutex::new(HashMap::new()));
        download_one_segment(&client, &pl.segments[0], &seg_file, &job, &got, &kcache).await.unwrap();

        let out_mp4 = tmp.join("final.mp4");
        mp4mux::mux_segments(&[seg_file], &HashSet::new(), &[], &HashSet::new(), &tmp, Some((1280, 720)), &out_mp4).unwrap();

        let mut pool = mp4mux::SourcePool::new();
        let tracks = mp4mux::demux_mp4_sequence(&mut pool, &[out_mp4]).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks.iter().find(|t| t.handler == *b"vide").unwrap().samples.len(), 1);
        assert_eq!(tracks.iter().find(|t| t.handler == *b"soun").unwrap().timescale, 48000);

        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
