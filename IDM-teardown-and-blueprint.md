# IDM Teardown + Blueprint for a Next-Gen Downloader

Target: `C:\Program Files (x86)\Internet Download Manager` — IDMan.exe **6.43.19.2** (32-bit, 6.7 MB).
Method: static inspection only (file inventory, version resources, PE import tables, manifests, INF files,
browser-extension packages, registry layout). Nothing was executed or decompiled; licensing/registration
code was deliberately not examined.

Legend: **[O]** observed directly · **[I]** inferred from observations · **[?]** unknown

---

## 1. The big picture

IDM is not "one program". It is a **download engine** (`IDMan.exe`) surrounded by ~10 different
**interception layers** whose only job is to *catch a URL + its context (cookies, referer, UA, headers)*
and hand it to the engine.

```
 ┌──────────────── CAPTURE LAYER (how IDM "sees" downloads) ─────────────────┐
 │ Chrome/Edge ext (MV3)   Firefox ext (MV2)    IE/old-browser BHO + menus   │
 │ IDMGCExt.crx/EdgeExt    idmmzcc3.xpi         IDMIECC*.dll, downlWithIDM*  │
 │        │  WebSocket ws://127.0.0.1:1001  OR  native messaging (stdio)     │
 │        ▼                                     ▼                            │
 │  IDMMsgHost.exe (com.tonec.idm)       IEMonitor.exe, idmcchandler*.dll    │
 │                                                                           │
 │ Kernel network drivers: idmwfp*.sys (WFP, modern) / idmtdi*.sys (legacy)  │
 │   + IDMNetMon*.dll  → sniffs traffic of ANY app (“advanced integration”)  │
 │ Clipboard watcher (SetClipboardViewer)  · Explorer shell ext · drag&drop  │
 └───────────────────────────────┬───────────────────────────────────────────┘
                                 ▼
 ┌──────────────────────────── ENGINE: IDMan.exe ────────────────────────────┐
 │ own HTTP/FTP client on raw Winsock (WS2_32) + OpenSSL 1.1.1w for TLS      │
 │ segmenter (N parallel Range connections, dynamic re-split)                │
 │ media parser IDMVMPrs*.dll (HLS .m3u8 / DASH .mpd / MP4 / FLV)            │
 │ file-type DB IDMFType.dat · exclusion lists · queue + scheduler           │
 │ site grabber/spider IDMGrHlp.exe · PAC proxy via oldjsproxy.dll           │
 └───────────────────────────────┬───────────────────────────────────────────┘
                                 ▼
   %APPDATA%\IDM\DwnlData\<job>\  (segment part-files)  →  merged final file
   HKCU\Software\DownloadManager\<id>\  (one registry key per download job)
```

---

## 2. Component map (what each file does)

| File(s) | Role | Evidence |
|---|---|---|
| `IDMan.exe` | Main UI + download engine | [O] version res; imports Winsock (delay), WinINet only for URL/cookie helpers, `SetFilePointerEx/SetEndOfFile` (preallocation), `SetClipboardViewer`, `Shell_NotifyIcon`, `SetThreadExecutionState` (prevents sleep) |
| `libssl.dll`, `libcrypto.dll` | TLS — OpenSSL **1.1.1w** | [O] version res. [I] loaded dynamically (not in static imports). Note: 1.1.1 is end-of-life since Sept 2023 |
| `IDMGCExt.crx`, `IDMEdgeExt.crx` | Chrome/Edge extension, **Manifest V3**, v6.43.18 | [O] permissions: `webRequest, declarativeNetRequest, downloads, downloads.ui, cookies, proxy, scripting, nativeMessaging`, host `<all_urls>`, content script at `document_start` in all frames |
| `idmmzcc3.xpi` (+ older xpi) | Firefox extension, MV2 (still has `webRequestBlocking`) | [O] manifest |
| `IDMMsgHost.exe` + `.json` | Native-messaging host `com.tonec.idm` (stdio bridge browser ↔ engine) | [O] manifests + registry under Chrome & Mozilla `NativeMessagingHosts` |
| — | Extension first tries **WebSocket `ws://127.0.0.1:1001`** (subprotocol `plugin.v3.internetdownloadmanager.com`), falls back to native messaging | [O] `background.js` |
| `idmwfp32/64/AA.sys` + `.inf` | **Windows Filtering Platform** kernel driver (x86/x64/ARM64), class NetService | [O] INF. [I] lets IDM detect downloads in apps it has no plugin for |
| `idmtdi32/64.sys` | Legacy TDI network filter (pre-Win8 path) | [O] INF dated 2018 |
| `IDMNetMon*.dll` | "Network Monitor" — user-mode half of the sniffing integration | [O] description |
| `IDMIECC*.dll`, `IEMonitor.exe`, `downlWithIDM*.dll`, `IE*.htm` | Old IE Browser Helper Object + right-click menu ("Download with IDM", "Download all links", "Download FLV video") via COM `DownlWithIDM.LinkProcessor` | [O] htm VBScript |
| `idmcchandler2/7*.dll`, `idmmzcc7*.dll` | "Click catchers" injected into browsers (legacy integration) | [O] descriptions |
| `idmbrbtn*.dll` | The floating **"Download this video"** panel/button | [O] description |
| `IDMVMPrs*.dll` | **Parser module** — [I] media manifest parsing (HLS/DASH) behind the video button. Extension lists ~40 `video/*`, `audio/*` MIME types incl. `vnd.mpeg.dash.mpd`, `x-mpegurl` | [O] description + extension strings |
| `IDMGrHlp.exe`, `IDMGetAll*.dll`, `grabber.chm` | Site grabber (spider a site, filter by type/depth) and "download all links" | [O] |
| `IDMShellExt*.dll` | Explorer context-menu integration | [O] |
| `IDMIntegrator64.exe`, `MediumILStart.exe`, `idmBroker.exe` | Helpers for 64-bit / integrity-level bridging (sandboxed browsers can't talk to a medium-IL process directly) | [O] descriptions, [I] purpose |
| `IDMFType.dat`, `idmftype*.dll`, `defexclist.txt` | File-type/extension database; URL exclusion patterns (e.g. site sound effects that look like .mp3) | [O] |
| `oldjsproxy.dll` | Microsoft's JScript PAC engine copy → proxy auto-config support | [O] |
| `Languages\*.lng` | 38 UI translations, plain text resource files | [O] |

---

## 3. How a download actually flows

1. **Catch.** The MV3 extension watches `webRequest` response headers in every tab. If
   `Content-Type`/extension matches IDM's file-type list (and not the exclusion list), it
   cancels/redirects the browser download and sends the engine the URL **plus the browser's
   cookies, Referer, User-Agent, custom headers** (it has `cookies` permission). For media,
   the content script + `document.js` inject into pages so the "Download video" panel can
   appear over `<video>` elements and the extension reports `.m3u8`/`.mpd` manifests it saw. [O/I]
2. **Hand-off.** Message goes over `ws://127.0.0.1:1001` or the stdio native host. Messages are
   numeric-keyed binary-ish records (`[114,95,…]`, keys `112/113/116/125`). [O]
3. **Job record.** The engine creates `HKCU\Software\DownloadManager\<id>` with fields observed:
   `Url0, Host, Port, Path, FileName, LocalPath, Referer, Cookie, UA, CstmHdrs, User, EncPassword,
   FileSize, Downloaded, Speed, Status, queueID, categoryID, LastModified, dateAdded, lastTryDate`. [O]
   → Everything needed to **replay the exact browser request** later (resume after reboot).
4. **Probe.** Issue a request, read `Content-Length`, `Accept-Ranges`, `ETag/Last-Modified`,
   `Content-Disposition`. [I]
5. **Segment ("dynamic file segmentation").** Preallocate the file (`SetFilePointerEx` +
   `SetEndOfFile`), open N connections (`maxMC` setting) each with `Range: bytes=a-b`.
   When a connection finishes early, it **steals half of the biggest remaining segment** — no
   idle connections, and no re-opening per chunk. Parts live in `%APPDATA%\IDM\DwnlData\<job>`. [O folder / I algorithm — this is IDM's publicly described technique]
6. **Recover.** On error/expired link: retry, or ask the browser for a fresh URL ("refresh
   address") keeping the same partial data, validated by size/LastModified. [I]
7. **Finish.** Merge/rename, run antivirus hook, move to category folder, optional
   shutdown/sleep via scheduler. [I]

### Why IDM feels "faster"
- Multiple TCP connections beat per-connection throttling and TCP slow-start/window limits.
- Connection reuse + dynamic re-splitting means the tail of the file doesn't crawl on one socket.
- Own socket stack (not WinINet) → full control over timeouts, buffers, keep-alive.

---

## 4. Weak points you can beat

| IDM limitation | Opportunity |
|---|---|
| 32-bit UI engine, Win32/MFC look, Windows-only | Cross-platform (Win/macOS/Linux/Android), modern UI |
| Kernel drivers to sniff traffic (heavy, AV-flagged, signing cost) | Browser extension + local proxy/CDP — no kernel code |
| OpenSSL 1.1.1 (EOL) | rustls / native TLS, HTTP/2 + HTTP/3 (QUIC) |
| Settings & job DB spread through the registry | Single SQLite DB, exportable, syncable |
| HTTP/FTP only | BitTorrent, magnet, IPFS, S3/GCS, cloud drives, SFTP, Git LFS, yt-dlp extractors |
| No checksum awareness | Auto-verify SHA-256/GPG from release pages |
| Video grabbing tied to its own parser | Plug into **yt-dlp** (1,800+ site extractors, actively maintained) |
| No API | Local REST/WebSocket API + CLI + scripting |

---

## 5. Recreating it — recommended architecture

**Stack:** Rust core (`tokio`, `reqwest`/`hyper` with rustls, HTTP/2+3 via `quinn`) ·
**Tauri 2** desktop shell (tiny, native webview, React/Svelte UI) · SQLite (`sqlx`) ·
MV3 browser extension (TypeScript) · **yt-dlp + ffmpeg** as managed sidecars ·
`librqbit` (Rust) for BitTorrent.

```
apps/
  desktop/        Tauri UI (queue, categories, speed graph, scheduler)
  extension/      MV3: webRequest sniffer, media panel, context menus
  cli/            `nd get <url> -c 16`
core/
  engine/         job scheduler, segmenter, rate limiter, retry/backoff
  protocols/      http(s) h1/h2/h3, ftp/sftp, torrent, s3, ipfs, data:
  resolvers/      plugin trait: URL → concrete downloadable(s)
                  (direct, yt-dlp, HLS/DASH, cloud drives, GitHub releases…)
  storage/        sparse file prealloc, part tracking bitmap, merge, checksum
  api/            localhost WebSocket + REST (token-authenticated)
```

### Core pieces to build first (MVP, ~in this order)
1. **Segmented HTTP downloader**: probe → prealloc → N workers with Range → work-stealing split →
   bitmap of completed ranges persisted every ~1s → resume after crash.
2. **Job DB** (SQLite): url, final_url, headers/cookies, size, etag, ranges, status, queue.
3. **Browser extension** → localhost WebSocket (use a random port + pairing token stored by the
   native host, not a fixed port 1001 — IDM's fixed unauthenticated port is a pattern to avoid).
4. **Media resolver**: hand page URL to yt-dlp (`-J` for formats), show format picker; for raw
   `.m3u8`/`.mpd` seen by the extension, download segments in parallel and mux with ffmpeg.
5. Queue, scheduler, speed limiter (token bucket), categories, notifications.

### Key algorithm sketch (work-stealing segmenter)
```rust
// on worker finished its range:
if let Some(big) = ranges.largest_remaining() {
    if big.remaining() > MIN_SPLIT {          // e.g. 1 MiB
        let mid = big.cursor + big.remaining() / 2;
        let new = big.split_at(mid);          // big now ends at mid
        spawn_worker(new);                    // reuse same keep-alive connection
    }
}
```

---

## 6. Unique ideas — "download anything from anywhere"

1. **Universal Resolver plugins** — one URL box that accepts *anything*: http, magnet, torrent,
   `s3://`, `gs://`, `ipfs://`, `sftp://`, Google Drive/Dropbox/OneDrive/MEGA share links,
   GitHub "latest release for my OS", Hugging Face models, Docker image layers, npm/pip packages.
   Each is a small resolver plugin (WASM so the community can add more safely).
2. **Smart Mirror Racing** — find the same file on multiple sources (mirrors, CDN edges,
   torrent swarm, IPFS) by hash and pull segments from all of them at once, verifying chunks.
3. **AI "Grab what I mean"** — paste a page or type "all PDFs of lecture slides on this course
   page" / "the 1080p version of every episode"; an LLM inspects the page's link graph and builds
   the batch with filters you can review before starting.
4. **Phone ↔ PC handoff** — share-sheet on Android/iOS sends a link to your desktop (paired via
   QR, end-to-end encrypted); or the reverse: download on PC, beam to phone over LAN.
5. **Remote / headless node** — run the engine on a home server/NAS/VPS; control from any
   browser; "download at home while I'm out", then sync to device.
6. **Integrity first** — auto-detect published checksums/signatures next to the link, verify,
   and flag tampered or mismatched files; VirusTotal hash lookup before opening.
7. **Bandwidth-aware scheduling** — learn when your network is idle, respect metered Wi-Fi,
   pause when you start a video call/game (detect by process or latency spike).
8. **Watch folders & feeds** — RSS/podcast/YouTube-channel/GitHub-release subscriptions that
   auto-download new items with rules (quality, size, naming template).
9. **Dedup & smart library** — content-hash every finished file; skip re-downloads, auto-rename,
   auto-extract archives, auto-sort by type with a searchable library.
10. **Developer mode** — "Copy as curl/ndl", replay the exact browser request, HAR import,
    scriptable hooks (`on_complete: unzip && move`).

> Scope note: build "anywhere" around content you're allowed to access. Don't implement DRM
> circumvention (Widevine/PlayReady-protected streams) or paywall bypass — that's illegal in many
> countries and will get the extension pulled from browser stores. yt-dlp-style extraction of
> non-DRM public media is the normal, accepted boundary.

---

## 7. Open questions (not established by this static pass)
- Exact wire format of the extension ↔ engine protocol beyond the field IDs seen. [?]
- Whether IDMVMPrs handles in-page MSE capture or only manifest URLs. [?]
- When exactly the WFP driver is active (`EnableDriver`, `AdvIntDriverEnabled2` flags exist). [?]
- Segment-count heuristics and max split size. [?] (algorithm in §3.5 is IDM's public description, not decompiled.)
