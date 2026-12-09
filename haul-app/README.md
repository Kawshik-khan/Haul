# Haul

A Windows download manager: a Rust engine in a Tauri 2 window, one SQLite file, and a Chrome/Edge extension paired with the app by a pairing code. No kernel drivers, no browser DLL injection.

## What works now

| Area | What it does |
|---|---|
| One box for any link | Paste a web link, magnet, `.torrent` link, GitHub repo/release (`gh:owner/repo` too), Hugging Face model or dataset, Google Drive, Dropbox, IPFS, public `s3://`/`gs://` object or a video page. Plugins in `src-tauri/src/resolver.rs` turn each into a real download. |
| Fast HTTP | Up to 32 connections per file over HTTP/2 (rustls). The biggest unfinished piece is split in half whenever a connection is free. Retries with backoff, a 30 s stall timeout and a speed limit per download. |
| Pause and resume | Piece positions are saved to SQLite every 2 s. Resuming after a crash or reboot continues where it stopped. |
| Checksums | Finds `.sha256`, `.sha512`, `.sha1` or `.md5` files and `SHA256SUMS` / `SHASUMS256.txt` lists next to the file and checks the download. You can also paste a checksum before or after. |
| Duplicates | Warns when you add a link you already have. |
| Video | yt-dlp reads the page and offers qualities. ffmpeg joins picture and sound. Haul fetches both tools for you on first use (Settings, or the save window). |
| Torrents | librqbit, inside the app. Every piece is checked. It stops sharing when done. Each torrent gets its own folder. |
| Browser | The extension catches browser downloads (only when Haul is running) and adds context-menu entries for links, media and "grab the video on this page". It sends cookies and the referrer so signed-in downloads work. |
| Ride bar | The progress bar from the design: boat by default, plus ship, horse, car, bus, truck, rocket, plane, Fluid or Pieces. The rider moves as fast as the download. |
| When done | Show the file in its folder, or put the PC to sleep. |
| Tray | Closing the window keeps Haul running in the tray (you can turn this off in Settings). |

Not built yet: HTTP/3, mirror racing, AI grab, phone/PC handoff and headless mode, feeds and rules, SFTP.

## Install

Run `haul-build\release\bundle\nsis\Haul_0.1.0_x64-setup.exe` from your user folder. It installs for your account only, with no admin prompt.

## Pair the browser extension (Chrome or Edge)

1. Open `chrome://extensions` (or `edge://extensions`) and turn on **Developer mode**.
2. Click **Load unpacked** and pick the `extension` folder.
3. In Haul, open **Settings** and click **Copy** next to the pairing code.
4. Click the Haul extension icon, paste the code and click **Pair**.

### What the extension does

- **The popup** shows the site you're on, any video on the page (**Download video** or **Sound only**) and the files linked on the page, each with its own download button. The dark card shows what Haul is downloading right now, with the same ride bar as the app, plus pause and resume buttons. Click the card to bring Haul to the front.
- **Catching downloads:** when you start a download in the browser, Haul takes it over, but only while Haul is running; otherwise the browser downloads it as usual. You can turn this off for one site or for everything in the popup.
- **A button on videos,** like IDM's: while a video is on screen, "Download this video" sits at its top-right corner. Click it for the list of qualities (1080p HD, 720p HD, … Sound only, with sizes); pick one. The × hides it on that page, and the popup can turn it off everywhere.
- **A download window of its own:** a link from the browser opens a small "Download File Info" window, not the main Haul window. It shows the link, category, folder, file name and size, plus "Remember this folder" for the category. After **Start download**, the same window shows the progress with the ride bar.
- **Right-click** a link, video, audio or image, or an empty spot on a page, to send it to Haul.

`haul-extension-0.3.0.zip` holds the same files, if you'd rather pass the extension around as one file. Unzip it first: Chrome loads only a folder.

The extension talks only to `127.0.0.1:47321`. Haul answers only requests that carry the pairing code and come from an extension. Web pages are refused, even if they somehow learn the code. **New code** in Settings cuts off every paired browser.

## Build it yourself

You need Rust (MSVC), the Visual Studio C++ Build Tools, Node.js and WebView2. Windows limits path length, so build into a short folder:

```powershell
$env:CARGO_TARGET_DIR = "$env:USERPROFILE\haul-build"
npm install
npx tauri build
```

`npx tauri dev` runs it with live UI reloading.

For developing the engine, `HAUL_DATA_DIR` points Haul at another data folder. `HAUL_SELFTEST="url1|url2"` downloads each link with the real engine and writes a report, then quits. The first link is paused and resumed midway. `HAUL_SELFTEST_OUT` and `HAUL_SELFTEST_DIR` set where the report and the files go.

## Where things are

| Path | What |
|---|---|
| `src-tauri/src/engine.rs` | Queue, segmented HTTP engine, pause/resume, finishing steps |
| `src-tauri/src/resolver.rs` | Link plugins |
| `src-tauri/src/video.rs` | yt-dlp / ffmpeg |
| `src-tauri/src/torrent.rs` | librqbit |
| `src-tauri/src/bridge.rs` | Local endpoint for the extension |
| `src-tauri/src/checksum.rs` | Checksum discovery and checks |
| `src-tauri/src/db.rs` | SQLite (`%APPDATA%\app.haul.downloader\haul.db`) |
| `ui/` | The window: `index.html`, `styles.css`, `app.js` |
| `extension/` | Chrome/Edge extension (Manifest V3) |
