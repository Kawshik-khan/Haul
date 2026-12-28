use std::path::{Path, PathBuf};

/// Make a name safe for a Windows file name.
pub fn sanitize(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 32 => '_',
            c => c,
        })
        .collect();
    s = s.trim().trim_end_matches(['.', ' ']).to_string();
    if s.is_empty() {
        s = "download".into();
    }
    let upper = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "LPT1", "LPT2"].contains(&upper.as_str()) {
        s = format!("_{s}");
    }
    if s.chars().count() > 180 {
        let (stem, ext) = split_ext(&s);
        let stem: String = stem.chars().take(170).collect();
        s = if ext.is_empty() { stem } else { format!("{stem}.{ext}") };
    }
    s
}

pub fn split_ext(name: &str) -> (String, String) {
    match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 8 => (name[..i].to_string(), name[i + 1..].to_string()),
        _ => (name.to_string(), String::new()),
    }
}

/// "file.zip" -> "file (1).zip" when the name is already taken (by a file or by an unfinished .part).
pub fn unique_name(dir: &Path, name: &str) -> String {
    let taken = |n: &str| dir.join(n).exists() || dir.join(format!("{n}.part")).exists();
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = split_ext(name);
    for i in 1..10_000 {
        let n = if ext.is_empty() { format!("{stem} ({i})") } else { format!("{stem} ({i}).{ext}") };
        if !taken(&n) {
            return n;
        }
    }
    name.to_string()
}

/// Like unique_name, but only finished files count (our own .part is about to become this file).
pub fn free_final_name(dir: &Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_string();
    }
    let (stem, ext) = split_ext(name);
    for i in 1..10_000 {
        let n = if ext.is_empty() { format!("{stem} ({i})") } else { format!("{stem} ({i}).{ext}") };
        if !dir.join(&n).exists() {
            return n;
        }
    }
    name.to_string()
}

pub fn category(name: &str) -> &'static str {
    let (_, ext) = split_ext(name);
    match ext.to_ascii_lowercase().as_str() {
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "zst" | "tgz" => "Compressed",
        "exe" | "msi" | "msix" | "appx" | "apk" | "dmg" | "pkg" | "deb" | "rpm" | "iso" | "img" => "Programs",
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "m4v" | "flv" | "wmv" | "ts" => "Video",
        "mp3" | "m4a" | "aac" | "flac" | "wav" | "ogg" | "opus" | "wma" => "Music",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "epub" | "csv" | "md" => "Documents",
        "gguf" | "safetensors" | "bin" | "onnx" | "pt" | "ckpt" => "Models",
        _ => "General",
    }
}

#[allow(dead_code)]
pub fn default_root() -> PathBuf {
    dirs::download_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Downloads"))
}

/// Platform-safe default download root:
/// - Desktop: user's Downloads folder
/// - Android: `/storage/emulated/0/Download/Haul` when writable, else Tauri's download_dir or `<data_dir>/Downloads`
pub fn default_root_for(data_dir: &Path, tauri_dl: Option<PathBuf>) -> PathBuf {
    #[cfg(target_os = "android")]
    {
        let pub_dl = PathBuf::from("/storage/emulated/0/Download/Haul");
        if std::fs::create_dir_all(&pub_dl).is_ok() {
            let probe = pub_dl.join(".haul_probe");
            if std::fs::write(&probe, b"ok").is_ok() {
                let _ = std::fs::remove_file(&probe);
                return pub_dl;
            }
        }
        if let Some(d) = tauri_dl {
            let h = d.join("Haul");
            if std::fs::create_dir_all(&h).is_ok() {
                return h;
            }
        }
        let fallback = data_dir.join("Downloads");
        let _ = std::fs::create_dir_all(&fallback);
        return fallback;
    }
    #[cfg(not(target_os = "android"))]
    {
        tauri_dl.or_else(dirs::download_dir).unwrap_or_else(|| {
            dirs::home_dir().map(|h| h.join("Downloads")).unwrap_or_else(|| data_dir.join("Downloads"))
        })
    }
}

pub fn ext_for_mime(mime: &str) -> Option<&'static str> {
    let m = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    Some(match m.as_str() {
        "application/zip" => "zip",
        "application/pdf" => "pdf",
        "application/x-msdownload" | "application/vnd.microsoft.portable-executable" => "exe",
        "application/x-iso9660-image" => "iso",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "audio/mpeg" => "mp3",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "application/json" => "json",
        "text/html" => "html",
        "text/plain" => "txt",
        "application/x-bittorrent" => "torrent",
        _ => return None,
    })
}
