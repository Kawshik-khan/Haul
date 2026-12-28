'use strict';
const API = 'http://127.0.0.1:47321';
const $ = (s) => document.querySelector(s);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const msg = (m) => chrome.runtime.sendMessage(m);

let token = '';
let tab = null;
let host = '';
let scan = { files: [], video: null };
let showAllFiles = false;

function bytes(n) {
  if (n == null || isNaN(n)) return '';
  const u = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0, v = Number(n);
  while (v >= 1000 && i < u.length - 1) { v /= 1000; i++; }
  return (i === 0 || v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2)) + ' ' + u[i];
}
const speedTxt = (b) => (b > 0 ? bytes(b) + '/s' : '');
function duration(s) {
  if (!s || !isFinite(s)) return '';
  s = Math.round(s);
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), x = s % 60;
  return h ? `${h}:${String(m).padStart(2, '0')}:${String(x).padStart(2, '0')}` : `${m}:${String(x).padStart(2, '0')}`;
}
function toast(t, ms = 2200) {
  const el = $('#toast'); el.textContent = t; el.hidden = false;
  clearTimeout(toast.t); toast.t = setTimeout(() => (el.hidden = true), ms);
}

async function api(path, body, timeout = 2500) {
  const ctrl = new AbortController();
  const t = setTimeout(() => ctrl.abort(), timeout);
  try {
    const r = await fetch(API + path, {
      method: body ? 'POST' : 'GET',
      headers: { 'content-type': 'application/json', 'x-haul-token': token },
      body: body ? JSON.stringify(body) : undefined,
      signal: ctrl.signal,
    });
    const j = await r.json().catch(() => ({}));
    return { status: r.status, ...j, ok: r.ok && j.ok };
  } catch {
    return { ok: false, status: 0 };
  } finally {
    clearTimeout(t);
  }
}

// ------------------------------------------------------------------ this tab
// Runs inside the page: finds downloadable links and any video.
function scanPage() {
  const EXT = /\.(zip|rar|7z|tar|gz|tgz|xz|bz2|zst|iso|img|exe|msi|msix|apk|dmg|pkg|deb|rpm|appimage|pdf|epub|docx?|xlsx?|pptx?|csv|mp3|m4a|flac|wav|ogg|opus|aac|mp4|mkv|webm|avi|mov|m4v|torrent|gguf|safetensors|onnx|bin|jar)$/i;
  const seen = new Set();
  const files = [];
  for (const a of document.querySelectorAll('a[href]')) {
    let u;
    try { u = new URL(a.href, location.href); } catch { continue; }
    const isMagnet = u.protocol === 'magnet:';
    if (!isMagnet && !/^https?:$/.test(u.protocol)) continue;
    const path = decodeURIComponent(u.pathname);
    const name = isMagnet
      ? (u.searchParams.get('dn') || 'Torrent')
      : (a.getAttribute('download') || path.split('/').pop() || '');
    if (!isMagnet && !EXT.test(path) && !a.hasAttribute('download')) continue;
    const key = u.href.split('#')[0];
    if (seen.has(key)) continue;
    seen.add(key);
    files.push({ url: key, name: name || a.textContent.trim().slice(0, 80) || 'download', host: isMagnet ? 'Magnet link' : u.host.replace(/^www\./, '') });
    if (files.length >= 60) break;
  }
  const v = [...document.querySelectorAll('video')].sort((a, b) => b.clientWidth * b.clientHeight - a.clientWidth * a.clientHeight)[0];
  const og = (p) => document.querySelector(`meta[property="${p}"]`)?.content || '';
  const VIDEO_SITES = /(^|\.)(youtube\.com|youtu\.be|vimeo\.com|dailymotion\.com|twitch\.tv|tiktok\.com|instagram\.com|facebook\.com|x\.com|twitter\.com|reddit\.com|bilibili\.com|soundcloud\.com|bandcamp\.com|ted\.com|archive\.org)$/i;
  const onVideoSite = VIDEO_SITES.test(location.hostname) && (location.pathname.length > 1);
  const video = (v && v.clientWidth > 120) || onVideoSite || og('og:type').startsWith('video')
    ? { title: og('og:title') || document.title, duration: v && isFinite(v.duration) ? v.duration : 0, thumb: og('og:image') }
    : null;
  return { files, video };
}

async function scanTab() {
  if (!tab || !/^https?:/.test(tab.url || '')) return;
  try {
    const [r] = await chrome.scripting.executeScript({ target: { tabId: tab.id }, func: scanPage });
    if (r && r.result) scan = r.result;
  } catch {
    // pages the browser won't let extensions read (store, settings): nothing to show
  }
}

function extOf(name) {
  const m = /\.([A-Za-z0-9]{1,6})$/.exec(name || '');
  return m ? m[1].toUpperCase() : '';
}
const DL_ICON = '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 4v11"/><path d="m7 10 5 5 5-5"/><path d="M5 20h14"/></svg>';
const SENT_ICON = '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m5 12 5 5 9-10"/></svg>';

function renderTab() {
  if (tab && isBlockedSite(tab.url || '')) scan.video = null;
  const isWeb = tab && /^https?:/.test(tab.url || '');
  $('#site').textContent = isWeb ? host : 'Haul';
  const parts = [];
  if (scan.video) parts.push('1 video');
  if (scan.files.length) parts.push(`${scan.files.length} file${scan.files.length === 1 ? '' : 's'}`);
  $('#siteSub').textContent = !isWeb ? 'Open a web page to find downloads' : parts.length ? parts.join(' and ') + ' on this tab' : 'No downloads found on this tab';

  $('#videoCard').hidden = !scan.video;
  if (scan.video) {
    $('#vidTitle').textContent = scan.video.title;
    $('#vidSub').textContent = [duration(scan.video.duration), 'Pick the quality in Haul'].filter(Boolean).join(', ');
    $('.thumb').style.backgroundImage = scan.video.thumb && /^https:/.test(scan.video.thumb) ? `url("${scan.video.thumb.replace(/"/g, '%22')}")` : '';
    $('.thumb svg').style.display = scan.video.thumb ? 'none' : '';
  }

  const files = scan.files;
  $('#filesCard').hidden = !files.length;
  $('#showAll').hidden = files.length <= 5;
  $('#showAll').textContent = showAllFiles ? 'Show fewer' : `Show all ${files.length}`;
  $('#files').innerHTML = (showAllFiles ? files : files.slice(0, 5)).map((f, i) =>
    `<div class="file"><span class="ext">${esc(extOf(f.name) || (f.host === 'Magnet link' ? 'MAG' : 'FILE'))}</span>
      <span class="fname"><b title="${esc(f.name)}">${esc(f.name)}</b><span>${esc(f.host)}</span></span>
      <button class="dl" data-i="${i}" aria-label="Download ${esc(f.name)} with Haul" title="Download with Haul">${DL_ICON}</button></div>`).join('');
}

$('#files').addEventListener('click', async (e) => {
  const b = e.target.closest('[data-i]'); if (!b) return;
  const f = scan.files[Number(b.dataset.i)];
  b.disabled = true;
  const r = await msg({ type: 'send', info: { url: f.url, filename: f.name, referrer: tab.url, pageTitle: tab.title } });
  b.disabled = false;
  if (r.ok) { b.classList.add('sent'); b.innerHTML = SENT_ICON; toast('Sent to Haul'); } else toast(r.error || 'Could not reach Haul');
});
$('#showAll').onclick = () => { showAllFiles = !showAllFiles; renderTab(); };

async function sendTab(kind, btn, extra = {}) {
  btn.disabled = true;
  let sniffed = null;
  if (kind === 'video' && tab && /(^|\.)(youtube\.com|youtu\.be)$/.test(host)) {
    const ym = await msg({ type: 'ytMeta', tabId: tab.id, url: tab.url }).catch(() => null);
    if (ym && ym.sniffed) sniffed = ym.sniffed;
  }
  const r = await msg({ type: 'send', info: { url: tab.url, referrer: tab.url, kind, pageTitle: tab.title, sniffed, ...extra } });
  btn.disabled = false;
  if (r.ok) window.close(); else toast(r.error || 'Could not reach Haul');
}
$('#grabVideo').onclick = (e) => sendTab('video', e.currentTarget);
$('#grabSound').onclick = (e) => sendTab('video', e.currentTarget, { format_id: 'ba[ext=m4a]/ba', quality: 'Sound only' });
$('#sendPage').onclick = (e) => sendTab(null, e.currentTarget);

// ------------------------------------------------------------------ downloads in Haul
let lastList = null;
function pctOf(d) { return d.status === 'done' ? 100 : d.size ? (d.downloaded / d.size) * 100 : 0; }
function renderNow(L) {
  const card = $('#nowCard');
  const active = L.downloads.filter((d) => d.status === 'running' || d.status === 'queued' || d.status === 'paused');
  const shown = active.length ? active : L.downloads.slice(0, 1);
  card.hidden = !shown.length;
  if (!shown.length) return;
  const top = shown[0];
  const R = RIDES[L.ride] || RIDES.boat;
  $('#nowCount').textContent = L.running
    ? `${L.running} downloading`
    : active.length ? `${active.length} waiting` : 'Last download';
  $('#nowSpeed').textContent = speedTxt(L.speed);
  const pct = pctOf(top);
  drawRide($('#nowBar'), {
    look: L.ride, trail: L.trail, pct, bps: top.speed,
    moving: top.status === 'running' && top.speed > 0, label: `${top.name} downloaded`,
  });
  const verb = R[4] || 'moving';
  $('#nowLine').textContent =
    top.status === 'running' ? `${top.name} is ${Math.floor(pct)}% done${top.speed ? `, ${verb} at ${speedTxt(top.speed)}` : ''}`
    : top.status === 'paused' ? `${top.name} is paused at ${Math.floor(pct)}%`
    : top.status === 'queued' ? `${top.name} is waiting its turn`
    : top.status === 'error' ? `${top.name} failed${top.error ? ': ' + top.error : ''}`
    : `${top.name} is done`;
  $('#nowMore').innerHTML = active.slice(0, 4).map((d) => {
    const running = d.status === 'running' || d.status === 'queued';
    return `<div class="mini"><b title="${esc(d.name)}">${esc(d.name)}</b><span>${d.size ? Math.floor(pctOf(d)) + '%' : bytes(d.downloaded)}${d.status === 'running' && d.speed ? ', ' + speedTxt(d.speed) : d.status === 'paused' ? ', paused' : d.status === 'queued' ? ', queued' : ''}</span>
      <button data-act="${running ? 'pause' : 'resume'}" data-id="${d.id}" aria-label="${running ? 'Pause' : 'Resume'} ${esc(d.name)}" title="${running ? 'Pause' : 'Resume'}">${running ? '❚❚' : '▶'}</button></div>`;
  }).join('');
}
$('#nowMore').addEventListener('click', async (e) => {
  const b = e.target.closest('[data-act]'); if (!b) return;
  b.disabled = true;
  await api('/v1/control', { action: b.dataset.act, id: Number(b.dataset.id) });
  poll();
});
const openHaul = () => api('/v1/control', { action: 'show' }).then((r) => r.ok && window.close());
$('#nowOpen').onclick = openHaul;
$('#openHaul').onclick = openHaul;

// ------------------------------------------------------------------ switches
async function renderSwitches() {
  const s = await chrome.storage.local.get({ catchDownloads: true, offSites: [], showVideoButton: true });
  $('#videoBtn').setAttribute('aria-checked', String(s.showVideoButton));
  const isWeb = tab && /^https?:/.test(tab.url || '');
  $('#siteName').textContent = isWeb ? host : 'this site';
  $('#siteCatch').disabled = !isWeb || !s.catchDownloads;
  $('#siteCatch').setAttribute('aria-checked', String(s.catchDownloads && !s.offSites.includes(host)));
  $('#allCatch').setAttribute('aria-checked', String(s.catchDownloads));
  $('#sendPage').disabled = !isWeb;
}
$('#siteCatch').onclick = async () => {
  const s = await chrome.storage.local.get({ offSites: [] });
  const off = new Set(s.offSites);
  if (off.has(host)) off.delete(host); else off.add(host);
  await chrome.storage.local.set({ offSites: [...off] });
  renderSwitches();
};
$('#videoBtn').onclick = async () => {
  const s = await chrome.storage.local.get({ showVideoButton: true });
  await chrome.storage.local.set({ showVideoButton: !s.showVideoButton });
  renderSwitches();
};
$('#allCatch').onclick = async () => {
  const s = await chrome.storage.local.get({ catchDownloads: true });
  await chrome.storage.local.set({ catchDownloads: !s.catchDownloads });
  renderSwitches();
};

// ------------------------------------------------------------------ file types
async function renderTypes() {
  const s = await chrome.storage.local.get({ fileTypes: DEFAULT_FILE_TYPES });
  $('#fileTypes').value = s.fileTypes;
}
$('#saveTypes').onclick = async () => {
  const v = $('#fileTypes').value.trim().replace(/\s+/g, ' ');
  await chrome.storage.local.set({ fileTypes: v });
  $('#fileTypes').value = v;
  $('#saveTypes').textContent = 'Saved';
  setTimeout(() => { $('#saveTypes').textContent = 'Save'; }, 1200);
};
$('#resetTypes').onclick = async () => {
  await chrome.storage.local.set({ fileTypes: DEFAULT_FILE_TYPES });
  renderTypes();
};
renderTypes();

// ------------------------------------------------------------------ states
function showState(state) {
  const paired = state === 'ok';
  $('#pairCard').hidden = state !== 'unpaired';
  $('#offCard').hidden = state !== 'off' && state !== 'badtoken';
  $('#toggles').hidden = !paired;
  $('#typesCard').hidden = !paired;
  $('#foot').hidden = state === 'unpaired';
  if (!paired) { $('#nowCard').hidden = true; $('#videoCard').hidden = true; $('#filesCard').hidden = true; }
  if (state === 'badtoken') {
    $('#offTitle').textContent = 'Pair again';
    $('#offText').textContent = 'The pairing code in Haul changed. Copy the new one from Haul\'s Settings.';
    $('#retry').textContent = 'Enter the new code';
  } else {
    $('#offTitle').textContent = 'Haul is not running';
    $('#offText').textContent = 'Start Haul to send downloads to it. Until then, your browser downloads files as usual.';
    $('#retry').textContent = 'Try again';
  }
}
$('#retry').onclick = async () => {
  if ($('#retry').textContent.startsWith('Enter')) { await msg({ type: 'unpair' }); token = ''; showState('unpaired'); return; }
  poll();
};

let state = '';
async function poll() {
  if (!token) { state = 'unpaired'; showState(state); return; }
  const L = await api('/v1/list');
  const next = L.ok ? 'ok' : L.status === 401 ? 'badtoken' : 'off';
  if (next !== state) {
    state = next; showState(state);
    if (state === 'ok') { renderTab(); renderSwitches(); }
  }
  if (L.ok) {
    lastList = L;
    renderNow(L);
    $('#footText').innerHTML = '<span class="ok">Connected to Haul</span>';
  } else {
    $('#footText').textContent = '';
  }
}

$('#pair').onclick = async () => {
  const t = $('#token').value.trim();
  if (!t) return;
  $('#pairMsg').textContent = 'Checking…';
  const r = await msg({ type: 'pair', token: t });
  if (r.ok) {
    $('#pairMsg').innerHTML = '<span class="ok">Paired</span>';
    token = t; state = ''; poll();
  } else {
    $('#pairMsg').innerHTML = `<span class="bad">${r.status === 401 ? 'That code is not right' : 'Haul is not running'}</span>`;
  }
};
$('#token').addEventListener('keydown', (e) => { if (e.key === 'Enter') $('#pair').click(); });
$('#unpair').onclick = async () => { await msg({ type: 'unpair' }); token = ''; state = ''; poll(); };

(async function init() {
  [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  try { host = new URL(tab.url).hostname.replace(/^www\./, ''); } catch { host = ''; }
  token = (await chrome.storage.local.get({ token: '' })).token;
  await Promise.all([scanTab(), poll()]);
  if (state === 'ok') renderTab();
  setInterval(poll, 1000);
})();
