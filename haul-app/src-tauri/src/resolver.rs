//! "One box for any link": each kind of link is a small resolver plugin that turns what the
//! user pasted into something the engine can download (or a list of files to pick from).
//! To support a new kind of link, add a struct that implements `Resolver` and list it in `all()`.

use anyhow::{bail, Result};
use futures_util::future::BoxFuture;
use reqwest::Client;
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;
use url::Url;

#[derive(Serialize, Clone, Debug, Default)]
pub struct Choice {
    pub label: String,
    pub url: String,
    pub name: String,
    pub size: Option<i64>,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Resolved {
    pub kind: String, // http | video | torrent
    pub url: String,
    pub name: Option<String>,
    pub source: String, // shown to the user: "Direct link", "GitHub release", ...
    pub note: Option<String>,
    pub choices: Vec<Choice>,
}

impl Resolved {
    fn http(url: impl Into<String>, source: &str) -> Self {
        Resolved { kind: "http".into(), url: url.into(), source: source.into(), ..Default::default() }
    }
}

pub trait Resolver: Send + Sync {
    #[allow(dead_code)]
    fn name(&self) -> &'static str;
    fn matches(&self, input: &str, url: Option<&Url>) -> bool;
    fn resolve<'a>(&'a self, c: &'a Client, input: &'a str, url: Option<&'a Url>) -> BoxFuture<'a, Result<Resolved>>;
}

pub fn all() -> Vec<Box<dyn Resolver>> {
    vec![
        Box::new(Magnet),
        Box::new(TorrentFile),
        Box::new(GitHub),
        Box::new(HuggingFace),
        Box::new(GoogleDrive),
        Box::new(Dropbox),
        Box::new(Ipfs),
        Box::new(Buckets),
        Box::new(Sftp),
        Box::new(StreamManifest),
        Box::new(VideoSites),
        Box::new(Direct),
    ]
}

pub async fn resolve(c: &Client, input: &str) -> Result<Resolved> {
    let input = input.trim();
    if input.is_empty() {
        bail!("Paste a link first");
    }
    let parsed = Url::parse(input).ok();
    for r in all() {
        if r.matches(input, parsed.as_ref()) {
            return r.resolve(c, input, parsed.as_ref()).await;
        }
    }
    bail!("Haul can't download this kind of link yet")
}

fn host(u: Option<&Url>) -> String {
    u.and_then(|u| u.host_str()).unwrap_or("").trim_start_matches("www.").to_ascii_lowercase()
}

async fn get_json(c: &Client, url: &str) -> Result<Value> {
    let r = tokio::time::timeout(Duration::from_secs(15), c.get(url).header("accept", "application/json").send()).await??;
    if !r.status().is_success() {
        bail!("{} answered {}", Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default(), r.status().as_u16());
    }
    Ok(r.json().await?)
}

// ---------------------------------------------------------------- plugins

struct Magnet;
impl Resolver for Magnet {
    fn name(&self) -> &'static str { "Magnet link" }
    fn matches(&self, input: &str, _: Option<&Url>) -> bool {
        input.to_ascii_lowercase().starts_with("magnet:")
    }
    fn resolve<'a>(&'a self, _: &'a Client, input: &'a str, url: Option<&'a Url>) -> BoxFuture<'a, Result<Resolved>> {
        Box::pin(async move {
            let name = url.and_then(|u| u.query_pairs().find(|(k, _)| k == "dn").map(|(_, v)| v.into_owned()));
            Ok(Resolved { kind: "torrent".into(), url: input.into(), name, source: "Magnet link".into(), ..Default::default() })
        })
    }
}

struct TorrentFile;
impl Resolver for TorrentFile {
    fn name(&self) -> &'static str { "Torrent file" }
    fn matches(&self, _: &str, url: Option<&Url>) -> bool {
        url.is_some_and(|u| u.scheme().starts_with("http") && u.path().to_ascii_lowercase().ends_with(".torrent"))
    }
    fn resolve<'a>(&'a self, _: &'a Client, input: &'a str, _: Option<&'a Url>) -> BoxFuture<'a, Result<Resolved>> {
        Box::pin(async move { Ok(Resolved { kind: "torrent".into(), url: input.into(), source: "Torrent file".into(), ..Default::default() }) })
    }
}

struct GitHub;
impl Resolver for GitHub {
    fn name(&self) -> &'static str { "GitHub" }
    fn matches(&self, input: &str, url: Option<&Url>) -> bool {
        input.starts_with("gh:") || (host(url) == "github.com" && url.is_some_and(|u| u.path_segments().map(|s| s.count()).unwrap_or(0) >= 2))
    }
    fn resolve<'a>(&'a self, c: &'a Client, input: &'a str, url: Option<&'a Url>) -> BoxFuture<'a, Result<Resolved>> {
        Box::pin(async move {
            let segs: Vec<String> = match input.strip_prefix("gh:") {
                Some(rest) => rest.split('/').map(str::to_string).collect(),
                None => url.unwrap().path_segments().unwrap().filter(|s| !s.is_empty()).map(str::to_string).collect(),
            };
            if segs.len() < 2 {
                bail!("That GitHub link doesn't name a repository");
            }
            let (owner, repo) = (&segs[0], &segs[1]);
            // a file in the repo: github.com/o/r/blob/branch/path -> raw file
            if segs.get(2).map(String::as_str) == Some("blob") && segs.len() > 4 {
                let raw = format!("https://raw.githubusercontent.com/{owner}/{repo}/{}", segs[3..].join("/"));
                return Ok(Resolved::http(raw, "GitHub file"));
            }
            // a direct asset link: leave it alone
            if segs.get(2).map(String::as_str) == Some("releases") && segs.get(3).map(String::as_str) == Some("download") {
                return Ok(Resolved::http(input, "GitHub release file"));
            }
            let api = match (segs.get(2).map(String::as_str), segs.get(3).map(String::as_str), segs.get(4)) {
                (Some("releases"), Some("tag"), Some(tag)) => format!("https://api.github.com/repos/{owner}/{repo}/releases/tags/{tag}"),
                _ => format!("https://api.github.com/repos/{owner}/{repo}/releases/latest"),
            };
            let j = get_json(c, &api).await?;
            let tag = j["tag_name"].as_str().unwrap_or("latest").to_string();
            let mut choices: Vec<Choice> = j["assets"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| {
                            let name = x["name"].as_str()?.to_string();
                            Some(Choice {
                                label: name.clone(),
                                url: x["browser_download_url"].as_str()?.to_string(),
                                name,
                                size: x["size"].as_i64(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            choices.push(Choice {
                label: format!("Source code {tag} (zip)"),
                url: format!("https://github.com/{owner}/{repo}/archive/refs/tags/{tag}.zip"),
                name: format!("{repo}-{tag}.zip"),
                size: None,
            });
            // put the one most likely meant for this PC first
            choices.sort_by_key(|ch| {
                let n = ch.name.to_ascii_lowercase();
                let side = [".sha256", ".sha512", ".sig", ".asc", ".pem", ".sbom", ".txt", ".json"].iter().any(|e| n.ends_with(e));
                let other_os = ["darwin", "macos", "apple", "linux", "android", "freebsd", ".dmg", ".deb", ".rpm", ".appimage"].iter().any(|e| n.contains(e));
                let win = ["windows", "win64", "win32", "-win", "_win", ".exe", ".msi"].iter().any(|e| n.contains(e));
                let x64 = ["x64", "amd64", "x86_64"].iter().any(|e| n.contains(e));
                let arm = n.contains("arm64") || n.contains("aarch64");
                (side as i32) * 100 + (other_os as i32) * 10 - (win as i32) * 4 - (x64 as i32) * 2 + (arm as i32)
            });
            Ok(Resolved {
                kind: "http".into(),
                url: choices.first().map(|c| c.url.clone()).unwrap_or_default(),
                name: choices.first().map(|c| c.name.clone()),
                source: format!("GitHub release {tag} of {owner}/{repo}"),
                note: Some("Pick the file you want from this release.".into()),
                choices,
            })
        })
    }
}

struct HuggingFace;
impl Resolver for HuggingFace {
    fn name(&self) -> &'static str { "Hugging Face" }
    fn matches(&self, input: &str, url: Option<&Url>) -> bool {
        input.starts_with("hf:") || host(url) == "huggingface.co"
    }
    fn resolve<'a>(&'a self, c: &'a Client, input: &'a str, url: Option<&'a Url>) -> BoxFuture<'a, Result<Resolved>> {
        Box::pin(async move {
            let mut segs: Vec<String> = match input.strip_prefix("hf:") {
                Some(rest) => rest.split('/').map(str::to_string).collect(),
                None => url.unwrap().path_segments().unwrap().filter(|s| !s.is_empty()).map(str::to_string).collect(),
            };
            let kind = if segs.first().map(String::as_str) == Some("datasets") {
                segs.remove(0);
                "datasets"
            } else {
                "models"
            };
            if segs.len() < 2 {
                bail!("That Hugging Face link doesn't name a model");
            }
            let prefix = if kind == "datasets" { "datasets/" } else { "" };
            let (org, repo) = (segs[0].clone(), segs[1].clone());
            if matches!(segs.get(2).map(String::as_str), Some("blob") | Some("resolve")) && segs.len() > 4 {
                let u = format!("https://huggingface.co/{prefix}{org}/{repo}/resolve/{}?download=true", segs[3..].join("/"));
                return Ok(Resolved { name: segs.last().cloned(), ..Resolved::http(u, "Hugging Face file") });
            }
            let j = get_json(c, &format!("https://huggingface.co/api/{kind}/{org}/{repo}?blobs=true")).await?;
            let rev = j["sha"].as_str().unwrap_or("main").to_string();
            let mut choices: Vec<Choice> = j["siblings"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| {
                            let f = x["rfilename"].as_str()?.to_string();
                            Some(Choice {
                                label: f.clone(),
                                url: format!("https://huggingface.co/{prefix}{org}/{repo}/resolve/{rev}/{f}?download=true"),
                                name: f.rsplit('/').next().unwrap_or(&f).to_string(),
                                size: x["size"].as_i64(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            choices.sort_by_key(|c| -(c.size.unwrap_or(0)));
            if choices.is_empty() {
                bail!("No files found in {org}/{repo}");
            }
            Ok(Resolved {
                kind: "http".into(),
                url: choices[0].url.clone(),
                name: Some(choices[0].name.clone()),
                source: format!("Hugging Face {}{org}/{repo}", if kind == "datasets" { "dataset " } else { "" }),
                note: Some("Pick the file you want.".into()),
                choices,
            })
        })
    }
}

struct GoogleDrive;
impl Resolver for GoogleDrive {
    fn name(&self) -> &'static str { "Google Drive" }
    fn matches(&self, _: &str, url: Option<&Url>) -> bool {
        host(url) == "drive.google.com"
    }
    fn resolve<'a>(&'a self, _: &'a Client, _: &'a str, url: Option<&'a Url>) -> BoxFuture<'a, Result<Resolved>> {
        Box::pin(async move {
            let u = url.unwrap();
            let segs: Vec<&str> = u.path_segments().map(|s| s.collect()).unwrap_or_default();
            let id = segs
                .iter()
                .position(|s| *s == "d")
                .and_then(|i| segs.get(i + 1).map(|s| s.to_string()))
                .or_else(|| u.query_pairs().find(|(k, _)| k == "id").map(|(_, v)| v.into_owned()));
            let Some(id) = id else { bail!("That Google Drive link has no file id (folders aren't supported yet)") };
            Ok(Resolved::http(
                format!("https://drive.usercontent.google.com/download?id={id}&export=download&confirm=t"),
                "Google Drive shared file",
            ))
        })
    }
}

struct Dropbox;
impl Resolver for Dropbox {
    fn name(&self) -> &'static str { "Dropbox" }
    fn matches(&self, _: &str, url: Option<&Url>) -> bool {
        host(url) == "dropbox.com"
    }
    fn resolve<'a>(&'a self, _: &'a Client, _: &'a str, url: Option<&'a Url>) -> BoxFuture<'a, Result<Resolved>> {
        Box::pin(async move {
            let mut u = url.unwrap().clone();
            let pairs: Vec<(String, String)> =
                u.query_pairs().filter(|(k, _)| k != "dl").map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
            u.query_pairs_mut().clear().extend_pairs(pairs).append_pair("dl", "1");
            Ok(Resolved::http(u.to_string(), "Dropbox shared file"))
        })
    }
}

struct Ipfs;
impl Resolver for Ipfs {
    fn name(&self) -> &'static str { "IPFS" }
    fn matches(&self, input: &str, _: Option<&Url>) -> bool {
        let l = input.to_ascii_lowercase();
        l.starts_with("ipfs://") || l.starts_with("ipns://") || l.starts_with("/ipfs/")
    }
    fn resolve<'a>(&'a self, _: &'a Client, input: &'a str, _: Option<&'a Url>) -> BoxFuture<'a, Result<Resolved>> {
        Box::pin(async move {
            let path = if let Some(r) = input.strip_prefix("ipfs://") {
                format!("ipfs/{r}")
            } else if let Some(r) = input.strip_prefix("ipns://") {
                format!("ipns/{r}")
            } else {
                input.trim_start_matches('/').to_string()
            };
            Ok(Resolved {
                note: Some("Downloaded through the public ipfs.io gateway.".into()),
                ..Resolved::http(format!("https://ipfs.io/{path}"), "IPFS")
            })
        })
    }
}

struct Buckets;
impl Resolver for Buckets {
    fn name(&self) -> &'static str { "Cloud storage" }
    fn matches(&self, input: &str, _: Option<&Url>) -> bool {
        input.starts_with("s3://") || input.starts_with("gs://")
    }
    fn resolve<'a>(&'a self, _: &'a Client, input: &'a str, _: Option<&'a Url>) -> BoxFuture<'a, Result<Resolved>> {
        Box::pin(async move {
            let (u, src) = if let Some(r) = input.strip_prefix("s3://") {
                let (b, k) = r.split_once('/').unwrap_or((r, ""));
                (format!("https://{b}.s3.amazonaws.com/{k}"), "Amazon S3 (public object)")
            } else {
                let r = input.trim_start_matches("gs://");
                (format!("https://storage.googleapis.com/{r}"), "Google Cloud Storage (public object)")
            };
            Ok(Resolved::http(u, src))
        })
    }
}

struct Sftp;
impl Resolver for Sftp {
    fn name(&self) -> &'static str { "SFTP" }
    fn matches(&self, _: &str, url: Option<&Url>) -> bool {
        url.is_some_and(|u| u.scheme() == "sftp")
    }
    fn resolve<'a>(&'a self, _: &'a Client, input: &'a str, url: Option<&'a Url>) -> BoxFuture<'a, Result<Resolved>> {
        Box::pin(async move {
            let u = url.ok_or_else(|| anyhow::anyhow!("This SFTP link can't be read"))?;
            let name = u.path_segments().and_then(|mut s| s.next_back()).filter(|n| !n.is_empty()).map(|n| {
                percent_encoding::percent_decode_str(n).decode_utf8_lossy().into_owned()
            });
            if name.is_none() {
                bail!("The SFTP link points to a folder, not a file");
            }
            let who = if u.username().is_empty() { String::new() } else { format!("{}@", u.username()) };
            Ok(Resolved {
                kind: "sftp".into(), url: input.into(), name,
                source: format!("SFTP from {who}{}", host(Some(u))),
                note: Some("Signs in with your SSH key, or the password below".into()),
                ..Default::default()
            })
        })
    }
}

const VIDEO_HOSTS: &[&str] = &[
    "youtube.com", "youtu.be", "m.youtube.com", "music.youtube.com", "vimeo.com", "dailymotion.com", "twitch.tv",
    "x.com", "twitter.com", "tiktok.com", "instagram.com", "facebook.com", "fb.watch", "reddit.com", "v.redd.it",
    "soundcloud.com", "bilibili.com", "rumble.com", "streamable.com", "bandcamp.com", "mixcloud.com", "ted.com",
];

struct StreamManifest;
impl Resolver for StreamManifest {
    fn name(&self) -> &'static str { "Streaming video" }
    fn matches(&self, input: &str, url: Option<&Url>) -> bool {
        url.is_some_and(|u| u.scheme().starts_with("http")) && crate::stream::looks_like_manifest_url(input)
    }
    fn resolve<'a>(&'a self, _: &'a Client, input: &'a str, _: Option<&'a Url>) -> BoxFuture<'a, Result<Resolved>> {
        Box::pin(async move {
            let src = if crate::stream::looks_like_dash_url(input) { "DASH stream" } else { "HLS stream" };
            Ok(Resolved { kind: "video".into(), url: input.into(), source: src.into(), ..Default::default() })
        })
    }
}

struct VideoSites;
impl Resolver for VideoSites {
    fn name(&self) -> &'static str { "Video page" }
    fn matches(&self, _: &str, url: Option<&Url>) -> bool {
        let h = host(url);
        VIDEO_HOSTS.iter().any(|v| h == *v || h.ends_with(&format!(".{v}")))
    }
    fn resolve<'a>(&'a self, _: &'a Client, input: &'a str, url: Option<&'a Url>) -> BoxFuture<'a, Result<Resolved>> {
        Box::pin(async move {
            Ok(Resolved { kind: "video".into(), url: input.into(), source: format!("Video page on {}", host(url)), ..Default::default() })
        })
    }
}

struct Direct;
impl Resolver for Direct {
    fn name(&self) -> &'static str { "Web link" }
    fn matches(&self, _: &str, url: Option<&Url>) -> bool {
        url.is_some_and(|u| matches!(u.scheme(), "http" | "https"))
    }
    fn resolve<'a>(&'a self, _: &'a Client, input: &'a str, url: Option<&'a Url>) -> BoxFuture<'a, Result<Resolved>> {
        Box::pin(async move {
            let src = format!("Direct link from {}", host(url));
            Ok(Resolved::http(input, &src))
        })
    }
}
