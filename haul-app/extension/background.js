// Haul browser bridge. Talks only to the Haul app on this computer, and only with the pairing code.
const API = 'http://127.0.0.1:47321';
importScripts('filetypes.js');

async function settings() {
  const s = await chrome.storage.local.get({ token: '', catchDownloads: true, minSizeMB: 0, offSites: [], fileTypes: DEFAULT_FILE_TYPES });
  return s;
}

async function call(path, body, token, timeoutMs = 4000) {
  const ctrl = new AbortController();
  const t = setTimeout(() => ctrl.abort(), timeoutMs);
  try {
    const r = await fetch(API + path, {
      method: body ? 'POST' : 'GET',
      headers: { 'content-type': 'application/json', 'x-haul-token': token },
      body: body ? JSON.stringify(body) : undefined,
      signal: ctrl.signal,
    });
    const j = await r.json().catch(() => ({}));
    return { ok: r.ok && j.ok, status: r.status, ...j };
  } catch (e) {
    return { ok: false, status: 0, error: 'Haul is not running' };
  } finally {
    clearTimeout(t);
  }
}

async function cookieHeader(url) {
  try {
    const list = await chrome.cookies.getAll({ url });
    return list.map((c) => `${c.name}=${c.value}`).join('; ');
  } catch {
    return '';
  }
}

async function sendToHaul(info) {
  if (isBlockedSite(info.url) || (info.kind === 'video' && isBlockedSite(info.referrer || ''))) {
    return { ok: false, error: 'Haul does not download from this site' };
  }
  const { token } = await settings();
  if (!token) {
    await chrome.action.setBadgeText({ text: '!' });
    await chrome.action.setBadgeBackgroundColor({ color: '#B3330A' });
    return { ok: false, error: 'Not paired yet: open the Haul extension and paste the pairing code' };
  }
  const body = {
    url: info.url,
    filename: info.filename || null,
    referrer: info.referrer || null,
    cookies: info.url.startsWith('http') ? (await cookieHeader(info.url)) || null : null,
    user_agent: navigator.userAgent,
    page_title: info.pageTitle || null,
    kind: info.kind || null,
    size: info.size || null,
    format_id: info.format_id || null,
    quality: info.quality || null,
    method: info.method || null,
    body: info.body || null,
    headers: info.headers || null,
    sniffed: info.sniffed || null,
  };
  const r = await call('/v1/add', body, token);
  await chrome.action.setBadgeText({ text: r.ok ? '' : '!' });
  if (!r.ok) await chrome.action.setBadgeBackgroundColor({ color: '#B3330A' });
  return r;
}

// Tabs opened before an install or reload don't get the video button by themselves.
async function injectOpenTabs() {
  const tabs = await chrome.tabs.query({ url: ['http://*/*', 'https://*/*'] }).catch(() => []);
  for (const t of tabs) {
    if (isBlockedSite(t.url || '')) continue;
    chrome.scripting.executeScript({ target: { tabId: t.id, allFrames: true }, files: ['content.js'] }).catch(() => {});
  }
}
chrome.runtime.onInstalled.addListener((d) => { if (d.reason === 'install' || d.reason === 'update') injectOpenTabs(); });

chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({ id: 'haul-link', title: 'Download link with Haul', contexts: ['link'] });
    chrome.contextMenus.create({ id: 'haul-media', title: 'Download this with Haul', contexts: ['video', 'audio', 'image'] });
    chrome.contextMenus.create({ id: 'haul-page', title: 'Grab the video on this page with Haul', contexts: ['page'] });
  });
});

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  const referrer = tab?.url || info.pageUrl;
  if (info.menuItemId === 'haul-link') await sendToHaul({ url: info.linkUrl, referrer, pageTitle: tab?.title });
  if (info.menuItemId === 'haul-media') {
    const u = info.srcUrl || '';
    // blob: video can't be fetched from outside the page: let Haul read the page instead
    if (u.startsWith('blob:') || u.startsWith('data:')) await sendToHaul({ url: info.pageUrl, referrer, kind: 'video', pageTitle: tab?.title });
    else await sendToHaul({ url: u, referrer, pageTitle: tab?.title });
  }
  if (info.menuItemId === 'haul-page') await sendToHaul({ url: info.pageUrl, referrer, kind: 'video', pageTitle: tab?.title });
});

// ---------------------------------------------------------------- catching the browser's own downloads
// Pause, decide, then cancel or resume. The browser's download is cancelled only after Haul has
// accepted it, so a download is never lost when Haul is closed, slow or refuses it. Chrome tells
// us the real file name in onDeterminingFilename, which is where the decision is made.
const DECIDE_MS = 7000; // the longest a download waits for Haul before the browser keeps it
const HELD = 'held'; // ids paused by us, kept in session storage in case the service worker stops
const decided = new Set(); // ids already handed back or taken, so a late onCreated can't pause them
const mine = new Set(); // ids this run of the service worker paused and is still deciding

// whether catching is on and paired; null until read, and then we pause and let haulTakes() check
let catching = null;
const readCatching = () => settings().then((s) => { catching = !!(s.catchDownloads && s.token); });
readCatching();
chrome.storage.onChanged.addListener((c, area) => { if (area === 'local' && (c.catchDownloads || c.token)) readCatching(); });

function candidate(item) {
  return catching !== false && !item.byExtensionId && item.state === 'in_progress' && /^https?:/i.test(item.finalUrl || item.url);
}

// one write at a time, so two downloads starting together don't lose each other's id
let heldChain = Promise.resolve();
function holdId(id, on) {
  heldChain = heldChain.then(async () => {
    const ids = new Set((await chrome.storage.session.get({ [HELD]: [] }))[HELD]);
    on ? ids.add(id) : ids.delete(id);
    await chrome.storage.session.set({ [HELD]: [...ids] });
  }).catch(() => {});
  return heldChain;
}

// ---------------------------------------------------------------- the request behind a download
// Remembers how the browser asked for each page, frame and link load: method, body and headers.
// A download that came from a form POST, or that needs the browser's headers, is then asked for
// the same way by Haul. Matched to the download by its first address and start time, as IDM does.
const ASK_TTL = 120000;
const ASK_MAX = 300;
const asks = new Map(); // requestId -> { url, method, body, headers, t }
const ASK_FILTER = { urls: ['http://*/*', 'https://*/*'], types: ['main_frame', 'sub_frame', 'other'] };

chrome.webRequest.onBeforeRequest.addListener((d) => {
  for (const [k, a] of asks) if (asks.size > ASK_MAX || d.timeStamp - a.t > ASK_TTL) asks.delete(k); else break;
  asks.set(d.requestId, { url: d.url, method: d.method, body: d.requestBody || null, headers: null, t: d.timeStamp });
}, ASK_FILTER, ['requestBody']);

chrome.webRequest.onBeforeSendHeaders.addListener((d) => {
  const a = asks.get(d.requestId);
  if (!a) return;
  a.headers = {};
  for (const x of d.requestHeaders || []) if (x.value != null) a.headers[x.name.toLowerCase()] = x.value;
}, ASK_FILTER, ['requestHeaders', 'extraHeaders']);

function askFor(item) {
  const start = Date.parse(item.startTime) || Date.now();
  let best = null;
  for (const a of asks.values()) {
    if (a.url !== item.url || a.t > start + 2000 || start - a.t > ASK_TTL) continue;
    if (!best || Math.abs(start - a.t) < Math.abs(start - best.t)) best = a;
  }
  return best;
}

function base64(bytes) {
  let s = '';
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(s);
}

// The body as the server got it, in base64; null when it can't be rebuilt (an uploaded file)
function bodyOf(a) {
  const rb = a.body;
  if (!rb || rb.error) return null;
  if (rb.raw) {
    if (rb.raw.some((p) => !p.bytes)) return null;
    const parts = rb.raw.map((p) => new Uint8Array(p.bytes));
    const all = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
    let at = 0;
    for (const p of parts) { all.set(p, at); at += p.length; }
    return base64(all);
  }
  if (rb.formData) {
    const type = (a.headers && a.headers['content-type']) || '';
    const m = /boundary=(?:"([^"]+)"|([^\s;]+))/i.exec(type);
    let text;
    if (/multipart\/form-data/i.test(type) && m) {
      const b = m[1] || m[2];
      text = '';
      for (const [k, vs] of Object.entries(rb.formData)) {
        for (const v of vs) text += `--${b}\r\nContent-Disposition: form-data; name="${k}"\r\n\r\n${v}\r\n`;
      }
      text += `--${b}--\r\n`;
    } else {
      const q = new URLSearchParams();
      for (const [k, vs] of Object.entries(rb.formData)) for (const v of vs) q.append(k, v);
      text = q.toString();
      if (a.headers && !a.headers['content-type']) a.headers['content-type'] = 'application/x-www-form-urlencoded';
    }
    return base64(new TextEncoder().encode(text));
  }
  return null;
}

// true when Haul accepted the download
async function haulTakes(item) {
  const s = await settings();
  if (!s.catchDownloads || !s.token) return false;
  if (s.minSizeMB > 0 && item.totalBytes > 0 && item.totalBytes < s.minSizeMB * 1e6) return false;
  // sites the user switched off in the popup keep using the browser's own downloads
  const siteOf = (u) => { try { return new URL(u).hostname.replace(/^www\./, ''); } catch { return ''; } };
  if (s.offSites.includes(siteOf(item.referrer)) || s.offSites.includes(siteOf(item.finalUrl || item.url))) return false;
  // only the file types in the list; a name without an extension is caught unless it's a page or picture
  const name = (item.filename || '').split(/[\\/]/).pop();
  const typeOk = fileTypeTest(s.fileTypes)(name);
  if (typeOk === false) return false;
  if (typeOk === null && /^(text\/|image\/)/i.test(item.mime || '')) return false;

  const a = askFor(item);
  const posted = a && a.method && a.method !== 'GET';
  const body = posted ? bodyOf(a) : null;
  if (posted && a.body && !body) return false; // a form with a file in it: only the browser can send that again
  const alive = await call('/v1/ping', null, s.token, 800);
  if (!alive.ok) return false; // Haul isn't running: let the browser download it
  const r = await sendToHaul({
    // a POST goes to the address the form was sent to; Haul follows its redirect as the browser did
    url: posted ? item.url : item.finalUrl || item.url,
    referrer: item.referrer,
    filename: name || null,
    size: item.totalBytes > 0 ? item.totalBytes : null,
    method: posted ? a.method : null,
    body,
    headers: a ? a.headers : null,
  });
  return !!r.ok;
}

function decide(item) {
  const late = new Promise((done) => setTimeout(() => done(false), DECIDE_MS));
  return Promise.race([haulTakes(item).catch(() => false), late]);
}

async function finish(id, took) {
  decided.add(id);
  mine.delete(id);
  setTimeout(() => decided.delete(id), 60000);
  try {
    if (took) {
      await chrome.downloads.cancel(id);
      await chrome.downloads.erase({ id });
    } else {
      await chrome.downloads.resume(id);
    }
  } catch {} // resume throws when it wasn't paused, cancel when the user already cancelled it
  await holdId(id, false).catch(() => {});
}

chrome.downloads.onCreated.addListener((item) => {
  if (!candidate(item) || decided.has(item.id)) return;
  // stop the bytes while we ask Haul; finish() resumes it if Haul doesn't take it
  mine.add(item.id);
  chrome.downloads.pause(item.id).catch(() => {});
  holdId(item.id, true);
  // browsers without onDeterminingFilename decide here, without the final file name
  if (!chrome.downloads.onDeterminingFilename) decide(item).then((took) => finish(item.id, took));
});

if (chrome.downloads.onDeterminingFilename) {
  chrome.downloads.onDeterminingFilename.addListener((item, suggest) => {
    if (!candidate(item)) return; // the browser goes on with its own name at once
    decide(item).then(async (took) => {
      try { suggest(); } catch {} // always answer, or Chrome waits on this download forever
      await finish(item.id, took);
    });
    return true; // we answer suggest() later
  });
}

// The service worker was stopped while downloads were paused: give them back to the browser.
// Skips the ids this run is deciding now (the event that woke the worker may be one of them).
(async () => {
  const ids = (await chrome.storage.session.get({ [HELD]: [] }))[HELD];
  for (const id of ids) {
    if (mine.has(id) || decided.has(id)) continue;
    const [d] = await chrome.downloads.search({ id }).catch(() => []);
    if (d && d.paused && d.state === 'in_progress') await chrome.downloads.resume(id).catch(() => {});
    await holdId(id, false);
  }
})();

// ---------------------------------------------------------------- streams the page plays, as IDM finds them
// Read-only: watches the responses each tab receives (nothing is blocked or changed) and keeps the
// media ones: HLS and DASH playlists and whole video or audio files. The video button offers them
// when the page address alone can't tell yt-dlp which video it is, as on Pinterest's feed and search.
// Kept in session storage, because Chrome stops this service worker when it's idle.
const SKIP_HOSTS = /(^|\.)(googlevideo\.com|youtube\.com|ytimg\.com|doubleclick\.net|googlesyndication\.com|googleadservices\.com)$/;
const SEGMENT_TYPES = /^(video\/mp2t|video\/iso\.segment|audio\/mp2t|audio\/iso\.segment)/;
const SEGMENT_PATH = /\.(ts|m4s|aac|vtt|webvtt|key)$/i;
const RANGE_PARAMS = ['bytestart', 'byteend', 'range', 'start', 'end'];
const MIN_FILE = 256 * 1024; // smaller "videos" are previews, icons and ad pixels
const PER_TAB = 40;

const key = (tabId) => `media:${tabId}`;
const ytKey = (tabId) => `yt:${tabId}`;
const queue = new Map(); // tabId -> promise, so two writes for one tab don't lose each other
function changeTab(tabId, fn) {
  const next = (queue.get(tabId) || Promise.resolve()).then(async () => {
    const k = key(tabId);
    const list = (await chrome.storage.session.get({ [k]: [] }))[k];
    const out = await fn(list);
    if (out) await chrome.storage.session.set({ [k]: out.slice(-PER_TAB) });
  }).catch(() => {});
  queue.set(tabId, next);
  return next;
}
function changeYtTab(tabId, fn) {
  const next = (queue.get(tabId) || Promise.resolve()).then(async () => {
    const k = ytKey(tabId);
    const list = (await chrome.storage.session.get({ [k]: [] }))[k];
    const out = await fn(list);
    if (out) await chrome.storage.session.set({ [k]: out.slice(-16) });
  }).catch(() => {});
  queue.set(tabId, next);
  return next;
}
function isYouTubeUrl(u) {
  try {
    const h = new URL(u).hostname.replace(/^www\./, '').toLowerCase();
    return h === 'youtube.com' || h === 'm.youtube.com' || h === 'music.youtube.com' || h === 'youtu.be';
  } catch { return false; }
}
// Reads live playerResponse metadata & direct URLs from the YouTube page (read-only, MAIN world)
// and merges them with the googlevideo.com streams Chrome actually requested for this tab.
async function readYouTubeTab(tabId, tabUrl) {
  let page = null;
  if (tabId != null && tabId >= 0) {
    try {
      const [res] = await chrome.scripting.executeScript({
        target: { tabId },
        world: 'MAIN',
        func: () => {
          try {
            const p = document.getElementById('movie_player');
            const pr = (p && typeof p.getPlayerResponse === 'function' && p.getPlayerResponse()) || window.ytInitialPlayerResponse;
            if (!pr || !pr.videoDetails) return null;
            const vd = pr.videoDetails;
            const sd = pr.streamingData || {};
            const streams = [];
            for (const [arr, prog] of [[sd.formats || [], true], [sd.adaptiveFormats || [], false]]) {
              for (const f of arr) {
                if (!f || !f.url) continue;
                const mime = String(f.mimeType || '');
                streams.push({
                  url: f.url,
                  itag: Number(f.itag) || null,
                  mime,
                  width: Number(f.width) || null,
                  height: Number(f.height) || null,
                  fps: Number(f.fps) || null,
                  bitrate: Number(f.averageBitrate || f.bitrate) || null,
                  content_length: f.contentLength ? Number(f.contentLength) : null,
                  has_video: prog || mime.startsWith('video/') || !!f.height,
                  has_audio: prog || mime.startsWith('audio/'),
                });
              }
            }
            const thumbs = vd.thumbnail && vd.thumbnail.thumbnails;
            return {
              video_id: vd.videoId || null,
              title: vd.title || null,
              uploader: vd.author || null,
              duration: vd.lengthSeconds ? Number(vd.lengthSeconds) : null,
              thumbnail: thumbs && thumbs.length ? thumbs[thumbs.length - 1].url : null,
              hls_manifest_url: sd.hlsManifestUrl || null,
              dash_manifest_url: sd.dashManifestUrl || null,
              streams,
            };
          } catch { return null; }
        },
      });
      if (res && res.result) page = res.result;
    } catch {}
  }
  const sniffed = (tabId != null && tabId >= 0)
    ? ((await chrome.storage.session.get({ [ytKey(tabId)]: [] }))[ytKey(tabId)] || [])
    : [];
  if (!page && !sniffed.length) return null;
  const byItag = new Map();
  for (const s of (page && page.streams) || []) byItag.set(s.itag || s.url, s);
  for (const s of sniffed) byItag.set(s.itag || s.url, s); // prefer live browser-requested streams
  return {
    video_id: (page && page.video_id) || null,
    title: (page && page.title) || null,
    uploader: (page && page.uploader) || null,
    duration: (page && page.duration) || null,
    thumbnail: (page && page.thumbnail) || null,
    hls_manifest_url: (page && page.hls_manifest_url) || null,
    dash_manifest_url: (page && page.dash_manifest_url) || null,
    user_agent: navigator.userAgent,
    cookies: tabUrl ? (await cookieHeader(tabUrl)) || null : null,
    streams: [...byItag.values()],
  };
}

function mediaKind(url, type) {
  const path = url.pathname.toLowerCase();
  if (/mpegurl/.test(type) || path.endsWith('.m3u8')) return 'hls';
  if (/dash\+xml/.test(type) || path.endsWith('.mpd')) return 'dash';
  if (SEGMENT_TYPES.test(type) || SEGMENT_PATH.test(path)) return null;
  if (/^(video|audio)\//.test(type)) return 'file';
  return null;
}

// a master HLS playlist lists the qualities; the playlists it lists are hidden from the menu
async function readMaster(url) {
  try {
    const r = await fetch(url, { credentials: 'include' });
    const text = (await r.text()).slice(0, 200000);
    if (!text.includes('#EXT-X-STREAM-INF')) return null;
    const lines = text.split(/\r?\n/);
    const variants = [];
    for (let i = 0; i < lines.length; i++) {
      if (!lines[i].startsWith('#EXT-X-STREAM-INF')) continue;
      const next = lines.slice(i + 1).find((l) => l.trim() && !l.startsWith('#'));
      if (next) try { variants.push(new URL(next.trim(), url).href); } catch {}
    }
    return variants;
  } catch {
    return null;
  }
}

chrome.webRequest.onHeadersReceived.addListener((d) => {
  if (d.tabId < 0 || d.statusCode < 200 || d.statusCode >= 300) return;
  let url;
  try { url = new URL(d.url); } catch { return; }
  if (!/^https?:$/.test(url.protocol)) return;
  const head = {};
  for (const x of d.responseHeaders || []) head[x.name.toLowerCase()] = x.value || '';
  const type = (head['content-type'] || '').toLowerCase().split(';')[0].trim();

  // Capture live YouTube googlevideo.com streams (already authorized & deciphered by Chrome)
  if (/(^|\.)googlevideo\.com$/.test(url.hostname) && url.pathname.includes('/videoplayback')) {
    if (url.searchParams.get('ump') === '1' || url.searchParams.get('sabr') === '1') return;
    const itag = Number(url.searchParams.get('itag')) || null;
    const mime = url.searchParams.get('mime') || type || '';
    const clen = Number(url.searchParams.get('clen')) || Number((head['content-range'] || '').split('/')[1]) || 0;
    for (const p of ['range', 'rn', 'rbuf', 'alr', 'cver']) url.searchParams.delete(p);
    const clean = url.href;
    changeYtTab(d.tabId, async (list) => {
      const next = list.filter((x) => (itag ? x.itag !== itag : x.url !== clean));
      next.push({
        url: clean,
        itag,
        mime,
        content_length: clen || null,
        has_video: mime.startsWith('video/'),
        has_audio: mime.startsWith('audio/'),
      });
      return next;
    });
    return;
  }

  if (SKIP_HOSTS.test(url.hostname)) return;
  const kind = mediaKind(url, type);
  if (!kind) return;
  // a player asks for a file in byte ranges: the whole size is after the slash
  const total = Number((head['content-range'] || '').split('/')[1]) || Number(head['content-length']) || 0;
  if (kind === 'file' && total && total < MIN_FILE) return;
  for (const p of RANGE_PARAMS) url.searchParams.delete(p);
  const href = url.href;
  changeTab(d.tabId, async (list) => {
    if (list.some((m) => m.url === href)) return null;
    const item = { url: href, kind, size: kind === 'file' ? total || null : null, t: Math.round(d.timeStamp) };
    if (kind === 'hls') {
      const variants = await readMaster(href);
      if (variants) item.master = true;
      if (variants) for (const m of list) if (variants.includes(m.url)) m.variant = true;
      if (list.some((m) => m.master && m.variants?.includes(href))) item.variant = true;
      if (variants) item.variants = variants.slice(0, 20);
    }
    return [...list, item];
  });
}, { urls: ['http://*/*', 'https://*/*'], types: ['media', 'xmlhttprequest', 'other'] }, ['responseHeaders']);

// a new page in the tab starts a new list (including SPA navigations like YouTube switching videos)
chrome.webRequest.onBeforeRequest.addListener((d) => {
  if (d.tabId >= 0) {
    changeTab(d.tabId, () => []);
    changeYtTab(d.tabId, () => []);
  }
}, { urls: ['http://*/*', 'https://*/*'], types: ['main_frame'] });
const lastTabUrl = new Map();
chrome.tabs.onUpdated.addListener((tabId, info) => {
  if (!info.url) return;
  const clean = info.url.split('#')[0];
  if (lastTabUrl.get(tabId) !== clean) {
    lastTabUrl.set(tabId, clean);
    changeTab(tabId, () => []);
    changeYtTab(tabId, () => []);
  }
});
chrome.tabs.onRemoved.addListener((tabId) => {
  queue.delete(tabId);
  lastTabUrl.delete(tabId);
  chrome.storage.session.remove([key(tabId), ytKey(tabId)]).catch(() => {});
});

chrome.runtime.onMessage.addListener((msg, sender, reply) => {
  // Chrome stops an idle service worker after 30 s, which would drop a slow yt-dlp read
  // half way. Any extension API call resets that timer.
  const keepAlive = setInterval(() => chrome.runtime.getPlatformInfo(() => {}), 20000);
  (async () => {
    if (msg.type === 'pair') {
      const r = await call('/v1/ping', null, msg.token.trim());
      if (r.ok) {
        await chrome.storage.local.set({ token: msg.token.trim() });
        await chrome.action.setBadgeText({ text: '' });
      }
      reply(r);
    } else if (msg.type === 'status') {
      const s = await settings();
      reply({ ...(s.token ? await call('/v1/ping', null, s.token, 1500) : { ok: false, error: 'Not paired' }), catchDownloads: s.catchDownloads, paired: !!s.token });
    } else if (msg.type === 'formats') {
      // Native HLS/DASH/YouTube fast-path responds in milliseconds; yt-dlp fallback can take longer
      const { token } = await settings();
      if (!token) return reply({ ok: false, status: 401 });
      const tabId = sender.tab?.id;
      const sniffed = msg.sniffed || (isYouTubeUrl(msg.url) ? await readYouTubeTab(tabId, msg.url) : null);
      const cookies = msg.url.startsWith('http') ? (await cookieHeader(msg.url)) || null : null;
      const r = await call('/v1/formats', {
        url: msg.url,
        referrer: msg.referrer || null,
        cookies,
        user_agent: navigator.userAgent,
        sniffed,
      }, token, 100000);
      reply(sniffed ? { ...r, sniffed } : r);
    } else if (msg.type === 'ytMeta') {
      const tabId = msg.tabId ?? sender.tab?.id;
      const url = msg.url || sender.tab?.url || '';
      const sniffed = isYouTubeUrl(url) ? await readYouTubeTab(tabId, url) : null;
      reply({ ok: !!sniffed, sniffed });
    } else if (msg.type === 'streams') {
      const tabId = sender.tab?.id;
      if (tabId == null) return reply({ ok: true, streams: [] });
      await queue.get(tabId);
      const list = (await chrome.storage.session.get({ [key(tabId)]: [] }))[key(tabId)];
      reply({ ok: true, streams: list.filter((m) => !m.variant).map(({ variants, ...m }) => m) });
    } else if (msg.type === 'getYtdlp') {
      const { token } = await settings();
      reply(await call('/v1/control', { action: 'get-yt-dlp' }, token));
    } else if (msg.type === 'send') {
      reply(await sendToHaul(msg.info));
    } else if (msg.type === 'catch') {
      await chrome.storage.local.set({ catchDownloads: !!msg.value });
      reply({ ok: true });
    } else if (msg.type === 'unpair') {
      await chrome.storage.local.set({ token: '' });
      reply({ ok: true });
    } else reply({ ok: false, error: 'Unknown request' });
  })().catch((e) => reply({ ok: false, error: String(e?.message || e) })).finally(() => clearInterval(keepAlive));
  return true;
});
