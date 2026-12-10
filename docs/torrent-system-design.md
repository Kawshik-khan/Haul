# Haul: Torrent Download — Current State and Design

_Date: 2026-12-10 · Scope: `haul-app/src-tauri/src/torrent.rs`, `resolver.rs`, `engine.rs`, `ui/app.js`, `extension/`_

## 1. Short answer

**Yes, Haul can already download torrents** — in-process via `librqbit` 8 (Cargo feature `torrent`, on by default). No separate client is needed.

| Input | Works today? | Path through the code |
|---|---|---|
| `magnet:?xt=urn:btih:...` pasted in the app | ✅ Yes | `resolver::Magnet` → kind `torrent` → `torrent::run` |
| Magnet link sent from the extension | ✅ Yes | `bridge.rs` accepts `magnet:` → same path |
| `https://site/x.torrent` (path ends in `.torrent`) | ✅ Yes | `resolver::TorrentFile` → librqbit fetches the URL itself |
| `.torrent` URL **without** that extension (e.g. `/download.php?id=5`, served as `application/x-bittorrent`) | ✅ Since step 1 | `run_http` sees `application/x-bittorrent` (or a `.torrent` server name) → `run_as_torrent` |
| A **local `.torrent` file** on disk (file picker, drag-and-drop, double-click in Explorer) | ✅ File picker (step 1), drag-drop and Explorer double-click (step 2) | "Open .torrent" → `open_torrent_file` → copy in `<data>/torrents/<infohash>.torrent`, row url = magnet |
| Choose which files inside a multi-file torrent | ✅ Since step 4 (main save window) | `torrent_files` → checklist → `:only_files` |
| Resume after the app is restarted | ✅ Since step 3 | librqbit persistence + fastresume in `<data>/torrent-state`; Haul's list stays the source of truth |
| Seeding after completion | ✅ Optional since step 5 (off by default) | Settings → Torrents: share until N× size or N hours; only while Haul runs |

## 2. Requirements for closing the gaps

**Functional**
1. Open a local `.torrent` file: file picker in the Add dialog, drag-and-drop onto the window, and Windows file association (`.torrent` → Haul).
2. Detect torrent payloads by `Content-Type: application/x-bittorrent` (or the bencoded `d8:announce` / `d4:info` prefix), not only by URL suffix.
3. Show the file list before starting and let the user tick files (`only_files`).
4. Optional: seed until ratio X / time Y, off by default.

**Non-functional**
- No new runtime dependency (stay inside librqbit).
- Restart must not re-hash a 50 GB torrent: fast-resume.
- Keep the "one row = one download" DB model; no schema migration if avoidable (existing convention: extra options go in the headers JSON as `:`-prefixed pseudo-keys).

## 3. High-level design

```
 ┌───────────── inputs ─────────────┐
 │ paste magnet / URL                │
 │ extension (bridge.rs)             │──┐
 │ file picker / drag-drop  [NEW]    │  │
 │ Explorer double-click   [NEW]     │  │  (single-instance plugin forwards argv)
 └───────────────────────────────────┘  │
                                         ▼
                       resolver.rs ── Magnet / TorrentFile / HTTP
                          │   [NEW] HTTP resolver: HEAD/GET sniff → if bittorrent, kind=torrent
                          ▼
              [NEW] torrent::inspect(src) ── librqbit add_torrent(list_only=true)
                          │   returns name, total size, file list
                          ▼
                   Add dialog (ui/app.js): file checklist  [NEW]
                          │   chosen indices → headers JSON ":only_files"
                          ▼
                   engine.rs → torrent::run
                          │   AddTorrent::from_bytes(cached .torrent) or from_url(magnet)
                          │   opts.only_files = Some(indices)
                          ▼
                   librqbit Session (persistence ON [NEW]) → save_dir/<torrent name>/
```

### Source representation
Today `Download.url` holds the magnet / http URL. For local files:
- Copy the `.torrent` into `<data_dir>/torrents/<infohash>.torrent` on add (the user may delete or move the original).
- Store `url` = a magnet link built from the infohash, name and trackers, plus the `:torrent_file` pseudo-header pointing at the copy. `torrent::run` prefers the copy; if it is gone, the magnet still works. (Chosen over an internal `torrent-file:` scheme during step 1.)
- Same cache is used for HTTP `.torrent` downloads after the first fetch, so a restart does not depend on the site still being up.

### New/changed pieces

| Component | Change |
|---|---|
| `torrent.rs` | `inspect(src) -> TorrentInfo { name, size, files: [{idx, path, size}] }` using `list_only: true`. `run` reads `:only_files` and the internal scheme. |
| `torrent.rs` session | `SessionOptions { persistence: Some(Json{ folder: data_dir/"torrent-state" }), fastresume: true, .. }` |
| `resolver.rs` | `TorrentFile::matches` also accepts the internal scheme; HTTP resolver: if response is `application/x-bittorrent` or body starts with `d8:announce`/`d4:info`, return kind `torrent`. |
| `lib.rs` | New command `add_torrent_file(path)` and `inspect_torrent(src)`; handle argv from `tauri-plugin-single-instance` (path ending `.torrent` or `magnet:`) |
| `tauri.conf.json` | `bundle.fileAssociations: [{ ext: ["torrent"], mimeType: "application/x-bittorrent" }]`; optional `magnet:` protocol via `tauri-plugin-deep-link` |
| `ui/app.js` + `index.html` | "Open .torrent" button in Add dialog, window drop handler (Tauri `onDragDropEvent`), file checklist with sizes and select-all |
| `extension/` | Already sends magnets; for `.torrent` links it can keep sending the URL — the new HTTP sniff handles odd URLs |

## 4. Deep dive

**Selective download.** librqbit supports `AddTorrentOptions::only_files: Option<Vec<usize>>`. For magnets the file list only exists after metadata arrives from peers, so `inspect` for a magnet can take seconds to minutes: the dialog shows "Getting the file list…" with a "Download everything" button that skips waiting. Progress `size` must use the selected bytes, not `total_bytes` (librqbit's stats already report selected totals when `only_files` is set — verify during implementation).

**Resume.** With persistence on, librqbit records which pieces are verified; on restart `run` calls `add_torrent` again and gets `AlreadyManaged` without a full re-hash. Because `run` currently deletes the torrent on finish, persisted state is cleaned up automatically. On "Remove from list", `forget()` already deletes it.

**Errors / retries.**
- No peers for N minutes → keep status "Finding peers" (not an error); the user can pause.
- Tracker/HTTP fetch of `.torrent` fails → error with the host name, like other resolvers.
- Corrupt `.torrent` → fail at `inspect`, before a row is created.

**Security.**
- Local file path from argv/drag-drop is read once and copied; never executed.
- Torrent file paths inside the metainfo can contain `..` — librqbit sanitises them, but add a test with a crafted torrent to be sure files stay inside `save_dir`.
- Listening ports 42000–42100 open inbound; Windows Firewall will prompt on first use. Document this; consider a setting to disable incoming connections.

## 5. Trade-offs

| Decision | Chosen | Alternative | Why |
|---|---|---|---|
| Engine | librqbit (already in) | libtorrent-rasterbar via FFI | Pure Rust, no C++ toolchain on Windows; libtorrent is more mature (better uTP, NAT handling) but a heavy build. Revisit only if speed lags behind qBittorrent in tests. |
| Local file storage | Copy into data dir, keyed by infohash | Keep pointing at the user's path | Original may be deleted/moved; infohash dedupes the same torrent added twice. |
| No DB migration | `:only_files` in headers JSON | New column | Matches existing convention; cost is less queryable data, which we don't need. |
| Seeding | Off by default | Seed to ratio 1.0 | Haul is a download manager; seeding surprises users (upload bandwidth, legal exposure). Offer it as a setting. |

## 6. Plan (in order)

1. ✅ (2026-12-10) HTTP content sniff + local `.torrent` via file picker. `.torrent` from the web is now fetched with the download's own headers/cookies and cached. Also fixed: progress showed checked bytes as downloaded during librqbit's initial check.
2. ✅ (2026-12-10) Drag-drop and Windows file association / argv handling. Done at runtime in `assoc.rs` (HKCU only, no admin) instead of NSIS `fileAssociations`, because the installer route would take `.torrent`/`magnet:` from an installed torrent client. Haul becomes the default only when no other app has it; otherwise it registers under Capabilities/RegisteredApplications so the user can pick it in Default apps. Settings → Torrents switch (`torrent_assoc`, default on). NSIS uninstall hook `windows-hooks.nsh` removes the keys. Launch arguments are queued in `Launch` state and pulled by the window (`take_launch` + `haul-launch` event), one save window at a time.
3. ✅ (2026-12-10) Session persistence (fast-resume). Measured on Debian netinst (795 MB, 100–160 MB done): back to receiving in 0.5 s with no check, vs 1.5 s of checking without state (grows with torrent size). Details:
   - On session start, restored torrents are paused (Haul's queue starts them) or dropped if no longer an unfinished torrent row; leftover `.bitv`/`.torrent` records not in `session.json` are pruned first (librqbit can't delete them on Windows while mapped).
   - librqbit applies a torrent's speed limit only when adding it, so a torrent whose limit differs from the one it was added with is deleted and re-added, keeping its `.bitv` copy so it doesn't re-check.
   - Fixed in passing: "remove with files" after a restart left the torrent's files on disk (`forget` only knew torrents run in this session); it now finds it by info hash, making the session if needed.
4. ✅ (2026-12-10) File selection dialog in the main save window. `torrent::inspect` lists files from Haul's copy, a web `.torrent`, or for a magnet from peers (`list_only`, 120 s cap; the window lets the user start "download everything" meanwhile) and keeps the `.torrent` copy so the download doesn't wait for metadata again. Picked indices go in `:only_files`. After finishing, edge files librqbit wrote for unpicked files (pieces span file boundaries: full-size, mostly empty) are removed from the torrent's own folder. Not yet in the browser-extension save window (`save.js`): magnets from there download everything.
   - Fixed in passing: librqbit kept DHT state (and its UDP port) in a folder shared by every librqbit app; now `torrent-dht.json` in Haul's data folder.
   - Tested end to end offline: Python-made 3-file torrent, a tiny local tracker, one Haul seeding (`@seed:`) and another downloading picked files; picked files byte-identical, unpicked ones gone; magnet listing via `@inspect:`.
5. ✅ (2026-12-10) Optional seeding. Settings → Torrents → "Keep sharing finished torrents with others" (`seed`, default off) with "Until it has sent" (`seed_ratio`: 1×, 2×, no limit) and "Or for at most" (`seed_hours`: 1 h, 1 day, 1 week, no limit). The row is marked done right away (file usable, download slot freed); `seed_until` keeps the torrent in librqbit, emits `seeding` events (list shows "Sharing · X sent to N peers") and stops at a limit, when switched off, or when the row is removed (files kept). Not resumed after a restart. Edge files of unpicked files are tidied when sharing stops.
   - Tested offline: Haul A (sharing on, limit 1×) downloaded from seeder S; after S quit, Haul C downloaded all files byte-identical from A alone; A stopped by itself after sending exactly the torrent's size. With sharing off, the torrent leaves librqbit at once (no events, empty session).
   - Fixed in passing: `set_setting` refused `http3`, so the HTTP/3 switch in Settings never saved.

Each step is testable through the existing selftest harness (`HAUL_SELFTEST` + scratch `HAUL_DATA_DIR`) with a small public-domain torrent.

## 7. What to revisit as it grows
- Many concurrent torrents: share one session (already the case) but add a global connection cap.
- Speed limits are per-torrent today; a global limiter shared with HTTP downloads would be fairer.
- Per-file progress in the progress dialog (piece map instead of the single bar).
- RSS/auto-add feeds (already deferred in the roadmap) would plug into the same `inspect` → `run` path.
