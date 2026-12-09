<div align="center">

<img src="haul-app/app-icon.svg" alt="Haul download manager logo" width="96" height="96">

# Haul — Free, Open-Source Download Manager for Windows

**Fast segmented downloads, torrents, YouTube & video grabbing, and a Chrome/Edge extension — in one lightweight app built with Rust and Tauri.**

[![Platform: Windows](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D6?logo=windows)](#install)
[![Built with Rust](https://img.shields.io/badge/built%20with-Rust-B7410E?logo=rust)](haul-app/src-tauri)
[![Tauri 2](https://img.shields.io/badge/Tauri-2-24C8DB?logo=tauri)](https://tauri.app)
[![Browser: Chrome & Edge](https://img.shields.io/badge/extension-Chrome%20%7C%20Edge-4285F4?logo=googlechrome)](#browser-extension-chrome--edge)

[Features](#features) · [Install](#install) · [Browser extension](#browser-extension-chrome--edge) · [Build from source](#build-from-source) · [FAQ](#faq)

</div>

---

**Haul** is a modern **download manager for Windows** and a free, open-source **alternative to Internet Download Manager (IDM)**. It speeds up downloads by splitting files across up to 32 parallel connections, resumes broken downloads after a crash or reboot, downloads **torrents and magnet links**, grabs **videos from YouTube and other sites** with yt-dlp, and catches downloads straight from **Google Chrome and Microsoft Edge** through its browser extension.

The engine is written in **Rust**, the window is a **Tauri 2** app, and everything is stored in a single SQLite file. No kernel drivers, no DLL injection into your browser, no admin rights needed to install.

## Features

### ⚡ Download accelerator
- **Up to 32 connections per file** over HTTP/2 (rustls). The largest unfinished piece is split whenever a connection frees up, so downloads stay fast to the end.
- **Pause and resume anywhere** — progress is saved every 2 seconds, so downloads continue after a crash, power cut or reboot.
- Automatic retries with backoff, stall detection and a **per-download speed limit**.

### 🔗 One box for any link
Paste almost anything and Haul turns it into a real download:

| Link type | Example |
|---|---|
| Direct web links | `https://example.com/file.zip` |
| Torrents & magnets | `magnet:?xt=…`, `.torrent` links |
| GitHub repos & releases | `https://github.com/owner/repo`, `gh:owner/repo` |
| Hugging Face | models and datasets |
| Cloud storage | Google Drive, Dropbox, public `s3://` and `gs://` objects |
| IPFS | `ipfs://…` |
| Video pages | YouTube and other sites supported by yt-dlp |

### 🎬 Video downloader
- Built on **yt-dlp** and **ffmpeg** — pick a quality (1080p, 720p, … or sound only) and Haul merges picture and audio for you.
- Both tools are fetched automatically on first use.
- A **"Download this video" button** appears on videos in your browser.

### 🧲 Built-in torrent client
- Powered by **librqbit**, running inside the app — no separate client needed.
- Every piece is verified; seeding stops when the download finishes; each torrent gets its own folder.

### ✅ Checksum verification
- Finds `.sha256`, `.sha512`, `.sha1`, `.md5`, `SHA256SUMS` and `SHASUMS256.txt` next to the file and **verifies the download automatically**. You can also paste a hash yourself.

### 🧩 More
- **Duplicate detection** warns when you add a link you already have.
- **Animated progress "ride bar"** — boat, ship, horse, car, bus, truck, rocket, plane, Fluid or Pieces — that moves as fast as your download.
- **When done:** open the folder or put the PC to sleep.
- **System tray** mode keeps Haul running in the background.
- Light and dark themes.

## Install

1. Download `Haul_0.1.0_x64-setup.exe` from the [Releases](https://github.com/Kawshik-khan/Haul/releases) page (or [build it yourself](#build-from-source)).
2. Run it. Haul installs for your user account only — **no administrator prompt**.

**Requirements:** Windows 10 or 11 (64-bit) with Microsoft Edge WebView2 (preinstalled on Windows 11).

## Browser extension (Chrome & Edge)

The Haul extension (Manifest V3) sends links, videos and browser downloads to the desktop app.

**Pair it in four steps:**

1. Open `chrome://extensions` (or `edge://extensions`) and turn on **Developer mode**.
2. Click **Load unpacked** and select the [`haul-app/extension`](haul-app/extension) folder.
3. In Haul, open **Settings** and click **Copy** next to the pairing code.
4. Click the Haul extension icon, paste the code and click **Pair**.

**What it does:**

- **Catches browser downloads** while Haul is running (by file type, adjustable per site). If Haul is closed, the browser downloads as usual.
- **Download video button** on any video on screen, with a quality picker and file sizes.
- **Popup** lists the videos and files on the current page and shows live progress of active downloads, with pause and resume.
- **Right-click menu** to send any link, video, audio or image to Haul.
- Passes **cookies and referrer**, so downloads that need you to be signed in still work.

**Privacy & security:** the extension only talks to `127.0.0.1:47321` on your own PC. Haul accepts only requests carrying your pairing code from the extension — web pages are refused. Generating a **New code** in Settings disconnects every paired browser.

## Build from source

You need **Rust** (MSVC toolchain), **Visual Studio C++ Build Tools**, **Node.js** and **WebView2**. Windows limits path length, so build into a short folder:

```powershell
cd haul-app
$env:CARGO_TARGET_DIR = "$env:USERPROFILE\haul-build"
npm install
npx tauri build
```

Use `npx tauri dev` for live UI reloading while developing.

**Developer options:**

| Variable | Purpose |
|---|---|
| `HAUL_DATA_DIR` | Use a different data folder |
| `HAUL_SELFTEST="url1\|url2"` | Download each link with the real engine, write a report and quit (the first link is paused and resumed midway) |
| `HAUL_SELFTEST_OUT`, `HAUL_SELFTEST_DIR` | Where the self-test report and files go |

## Project structure

| Path | What it contains |
|---|---|
| [`haul-app/src-tauri/src/engine.rs`](haul-app/src-tauri/src/engine.rs) | Download queue, segmented HTTP engine, pause/resume |
| [`haul-app/src-tauri/src/resolver.rs`](haul-app/src-tauri/src/resolver.rs) | Link plugins (GitHub, Hugging Face, Drive, Dropbox, IPFS, S3…) |
| [`haul-app/src-tauri/src/video.rs`](haul-app/src-tauri/src/video.rs) | yt-dlp and ffmpeg integration |
| [`haul-app/src-tauri/src/torrent.rs`](haul-app/src-tauri/src/torrent.rs) | Torrent support via librqbit |
| [`haul-app/src-tauri/src/bridge.rs`](haul-app/src-tauri/src/bridge.rs) | Local endpoint for the browser extension |
| [`haul-app/src-tauri/src/checksum.rs`](haul-app/src-tauri/src/checksum.rs) | Checksum discovery and verification |
| [`haul-app/src-tauri/src/db.rs`](haul-app/src-tauri/src/db.rs) | SQLite storage |
| [`haul-app/ui/`](haul-app/ui) | App window (HTML, CSS, JavaScript) |
| [`haul-app/extension/`](haul-app/extension) | Chrome/Edge extension |
| [`haul-canvas/`](haul-canvas) | UI design mockups (light and dark) |
| [`IDM-teardown-and-blueprint.md`](IDM-teardown-and-blueprint.md) | Design notes and feature blueprint |

## Roadmap

- [ ] HTTP/3 support
- [ ] Mirror racing (download from the fastest source)
- [ ] Phone ↔ PC handoff and headless mode
- [ ] RSS feeds and download rules
- [ ] SFTP downloads

## FAQ

**Is Haul a free alternative to IDM?**
Yes. Haul offers the core features people use IDM for — multi-connection acceleration, resumable downloads, browser integration and a video download button — and adds a built-in torrent client and checksum verification, at no cost.

**Does Haul download YouTube videos?**
Yes. Haul uses yt-dlp, so it supports YouTube and the many other sites yt-dlp handles. Choose a resolution or audio only.

**Which browsers are supported?**
Google Chrome and Microsoft Edge, plus other Chromium-based browsers that can load unpacked Manifest V3 extensions.

**Does it need admin rights?**
No. The installer is per-user and Haul uses no drivers or browser injection.

**Where is my data stored?**
In one SQLite file at `%APPDATA%\app.haul.downloader\haul.db`.

## Contributing

Issues and pull requests are welcome. Please open an issue to discuss larger changes first.

---

<sub>Keywords: download manager for Windows, free IDM alternative, download accelerator, resume downloads, YouTube video downloader, torrent client, magnet link downloader, Chrome download manager extension, Edge download manager, Rust, Tauri.</sub>
