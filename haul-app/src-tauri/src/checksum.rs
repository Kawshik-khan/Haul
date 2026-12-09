//! Checksums: hash a finished file, and find the checksum a site publishes next to it.

use anyhow::Result;
use md5::Md5;
use reqwest::Client;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use std::{io::Read, path::Path, time::Duration};

pub fn algo_for_len(len: usize) -> Option<&'static str> {
    match len {
        32 => Some("md5"),
        40 => Some("sha1"),
        64 => Some("sha256"),
        128 => Some("sha512"),
        _ => None,
    }
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// "sha256:ab12..." or a bare hex digest.
pub fn parse_expected(s: &str) -> Option<(String, String)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (algo, hex) = match s.split_once(':') {
        Some((a, h)) => (Some(a.trim().to_ascii_lowercase().replace('-', "")), h.trim()),
        None => (None, s),
    };
    if !is_hex(hex) {
        return None;
    }
    let algo = algo.or_else(|| algo_for_len(hex.len()).map(str::to_string))?;
    Some((algo, hex.to_ascii_lowercase()))
}

pub async fn file_hash(path: &Path, algo: &str) -> Result<String> {
    let path = path.to_path_buf();
    let algo = algo.to_string();
    tokio::task::spawn_blocking(move || -> Result<String> {
        let mut f = std::fs::File::open(&path)?;
        let mut buf = vec![0u8; 1 << 20];
        macro_rules! run {
            ($h:expr) => {{
                let mut h = $h;
                loop {
                    let n = f.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    h.update(&buf[..n]);
                }
                hex::encode(h.finalize())
            }};
        }
        Ok(match algo.as_str() {
            "md5" => run!(Md5::new()),
            "sha1" => run!(Sha1::new()),
            "sha512" => run!(Sha512::new()),
            _ => run!(Sha256::new()),
        })
    })
    .await?
}

/// Pull the digest for `file_name` out of a checksum file (SHA256SUMS, file.iso.sha256, ...).
pub fn pick_from_text(text: &str, file_name: &str, want_len: Option<usize>) -> Option<String> {
    let lname = file_name.to_ascii_lowercase();
    let mut lone: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // BSD style: SHA256 (file) = hex
        if let Some((left, right)) = line.split_once(") = ") {
            if left.to_ascii_lowercase().contains(&lname) && is_hex(right.trim()) {
                return Some(right.trim().to_ascii_lowercase());
            }
            continue;
        }
        let mut parts = line.split_whitespace();
        let first = parts.next().unwrap_or("");
        let rest: String = parts.collect::<Vec<_>>().join(" ");
        if !is_hex(first) || algo_for_len(first.len()).is_none() {
            continue;
        }
        if want_len.is_some_and(|l| l != first.len()) {
            continue;
        }
        let rest_l = rest.trim_start_matches('*').to_ascii_lowercase();
        if rest_l.is_empty() {
            lone.push(first.to_ascii_lowercase());
        } else if rest_l == lname || rest_l.ends_with(&format!("/{lname}")) {
            return Some(first.to_ascii_lowercase());
        }
    }
    if lone.len() == 1 {
        return lone.pop();
    }
    None
}

async fn small_get(c: &Client, url: &str) -> Option<String> {
    let r = tokio::time::timeout(Duration::from_secs(10), c.get(url).send()).await.ok()?.ok()?;
    if !r.status().is_success() || r.content_length().unwrap_or(0) > 1 << 20 {
        return None;
    }
    let ct = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if ct.contains("html") {
        return None;
    }
    let t = tokio::time::timeout(Duration::from_secs(10), r.text()).await.ok()?.ok()?;
    Some(t)
}

/// Look for a published checksum next to the file.
pub async fn discover(c: &Client, file_url: &str, file_name: &str) -> Option<(String, String)> {
    let base = file_url.split(['?', '#']).next()?.to_string();
    let dir = &base[..base.rfind('/')? + 1];
    let side = [("sha256", ".sha256"), ("sha512", ".sha512"), ("sha256", ".sha256sum"), ("sha1", ".sha1"), ("md5", ".md5")];
    for (algo, ext) in side {
        if let Some(t) = small_get(c, &format!("{base}{ext}")).await {
            let want = match algo { "md5" => 32, "sha1" => 40, "sha512" => 128, _ => 64 };
            if let Some(h) = pick_from_text(&t, file_name, Some(want)) {
                return Some((algo.into(), h));
            }
        }
    }
    for list in ["SHA256SUMS", "SHASUMS256.txt", "sha256sums.txt", "SHA256SUMS.txt", "SHA512SUMS", "checksums.txt", "MD5SUMS"] {
        if let Some(t) = small_get(c, &format!("{dir}{list}")).await {
            if let Some(h) = pick_from_text(&t, file_name, None) {
                if let Some(a) = algo_for_len(h.len()) {
                    return Some((a.into(), h));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn picks() {
        let t = "abc0000000000000000000000000000000000000000000000000000000000001 *ubuntu.iso\n1230000000000000000000000000000000000000000000000000000000000002  other.iso";
        assert_eq!(pick_from_text(t, "ubuntu.iso", None).unwrap(), "abc0000000000000000000000000000000000000000000000000000000000001");
        assert_eq!(parse_expected("SHA-256: ABCD").map(|x| x.0), Some("sha256".into()));
        assert_eq!(parse_expected(&"a".repeat(64)).map(|x| x.0), Some("sha256".into()));
    }
}
