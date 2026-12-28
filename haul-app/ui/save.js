'use strict';
// One download's own window, like IDM's "Download File Info": first where to save it,
// then, after Start, its progress.
const T = window.__TAURI__;
const invoke = T.core.invoke;
const win = T.window.getCurrentWindow();
const $ = (s) => document.querySelector(s);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const n = Number(new URLSearchParams(location.search).get('n'));

let add = null, settings = {}, dup = false, dirTouched = false;
let id = null, rec = null, prog = null, showDetails = false;

function bytes(v) {
  if (v == null || isNaN(v)) return '';
  const u = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0; v = Number(v);
  while (v >= 1000 && i < u.length - 1) { v /= 1000; i++; }
  return (i === 0 || v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2)) + ' ' + u[i];
}
const speedTxt = (b) => (b > 0 ? bytes(b) + '/s' : '–');
function etaTxt(s) {
  if (s == null || !isFinite(s) || s <= 0) return '–';
  s = Math.round(s);
  if (s < 60) return s + ' s';
  if (s < 3600) return Math.floor(s / 60) + ' min ' + (s % 60) + ' s';
  return Math.floor(s / 3600) + ' h ' + Math.floor((s % 3600) / 60) + ' min';
}
const extOf = (nm) => { const m = /\.([A-Za-z0-9]{1,6})$/.exec(nm || ''); return m ? m[1].toLowerCase() : ''; };
const CATS = ['General', 'Compressed', 'Programs', 'Video', 'Music', 'Documents', 'Models', 'Torrents'];
function catFor(kind, name) {
  if (kind === 'video') return 'Video';
  if (kind === 'torrent' || /^magnet:/.test(add.url) || extOf(name) === 'torrent') return 'Torrents';
  const e = extOf(name);
  if (['zip', 'rar', '7z', 'tar', 'gz', 'xz', 'bz2', 'zst', 'tgz'].includes(e)) return 'Compressed';
  if (['exe', 'msi', 'msix', 'appx', 'apk', 'dmg', 'pkg', 'deb', 'rpm', 'iso', 'img'].includes(e)) return 'Programs';
  if (['mp4', 'mkv', 'webm', 'avi', 'mov', 'm4v', 'flv', 'wmv', 'ts'].includes(e)) return 'Video';
  if (['mp3', 'm4a', 'aac', 'flac', 'wav', 'ogg', 'opus', 'wma'].includes(e)) return 'Music';
  if (['pdf', 'doc', 'docx', 'xls', 'xlsx', 'ppt', 'pptx', 'txt', 'epub', 'csv', 'md'].includes(e)) return 'Documents';
  if (['gguf', 'safetensors', 'onnx', 'pt', 'ckpt'].includes(e)) return 'Models';
  return 'General';
}
const cleanName = (s) => String(s || '').replace(/[<>:"/\\|?*\u0000-\u001f]/g, ' ').replace(/\s+/g, ' ').trim().slice(0, 180);
function nameFromUrl(u) {
  try {
    const x = new URL(u);
    if (x.protocol === 'magnet:') return x.searchParams.get('dn') || 'Torrent';
    return decodeURIComponent(x.pathname.split('/').pop() || '') || x.hostname;
  } catch { return 'download'; }
}
async function resize(w, h) {
  const L = (T.dpi && T.dpi.LogicalSize) || T.window.LogicalSize;
  try { await win.setSize(new L(w, h)); } catch {}
}
async function fit() {
  // grow or shrink the window to its content
  const view = !$('#progView').hidden ? $('#progView') : $('#saveView');
  await resize(600, Math.ceil(view.getBoundingClientRect().height) + 40);
}

// ------------------------------------------------------------ save view
function dirFor(cat) {
  return settings['dir_' + cat] || (settings.root_dir || '').replace(/[\\/]+$/, '') + '\\' + cat;
}
function setCategory(cat) {
  $('#cat').value = cat;
  if (!dirTouched) $('#dir').value = dirFor(cat);
  $('#rememberTxt').textContent = `Remember this folder for "${cat}"`;
  $('#remember').checked = false;
}

async function initSave() {
  const isVideo = add.kind === 'video';
  const name = isVideo ? cleanName(add.filename || add.page_title || 'Video') : cleanName(add.filename || nameFromUrl(add.url));
  $('#url').value = add.url;
  $('#url').title = add.url;
  $('#name').value = name;
  $('#cat').innerHTML = CATS.map((c) => `<option>${c}</option>`).join('');
  setCategory(catFor(add.kind, name));
  $('#tile').textContent = isVideo ? 'VIDEO' : (extOf(name) || 'FILE').toUpperCase().slice(0, 5);
  $('#size').textContent = add.size ? bytes(add.size) : isVideo ? '' : '…';
  if (isVideo) {
    $('#qualityLab').hidden = false;
    $('#quality').hidden = false;
    $('#quality').textContent = add.quality || 'Best quality';
  }
  $('#saveView').hidden = false;
  await fit();
  $('#start').focus();
  // A form POST is sent again only when the download starts: asking twice can make some sites
  // run the form twice or refuse the second time. The browser already told us the name.
  const posted = add.method && add.method.toUpperCase() !== 'GET';
  if (posted && !add.size) {
    $('#size').textContent = 'Size unknown';
  } else if (!add.size && !isVideo && /^https?:/.test(add.url)) {
    try {
      const p = await invoke('peek', { url: add.url, headers: headers() });
      if (p.size) $('#size').textContent = bytes(p.size);
      else $('#size').textContent = 'Size unknown';
      if (p.name && !add.filename) { $('#name').value = cleanName(p.name); if ($('#cat').value === 'General') setCategory(catFor(add.kind, p.name)); $('#tile').textContent = (extOf(p.name) || 'FILE').toUpperCase().slice(0, 5); }
    } catch { $('#size').textContent = 'Size unknown'; }
  } else if (!add.size && !isVideo) {
    $('#size').textContent = '';
  }
}
function headers() {
  const h = { ...(add.headers || {}) };
  if (add.method && add.method.toUpperCase() !== 'GET') { h[':method'] = add.method; if (add.body) h[':body'] = add.body; }
  if (add.cookies) h.cookie = add.cookies;
  if (add.referrer) h.referer = add.referrer;
  if (add.user_agent) h['user-agent'] = add.user_agent;
  if (add.sniffed) h[':yt_streams'] = JSON.stringify(add.sniffed);
  return h;
}
$('#cat').onchange = () => setCategory($('#cat').value);
$('#dir').oninput = () => { dirTouched = true; };
$('#browse').onclick = async () => {
  const d = await T.dialog.open({ directory: true, defaultPath: $('#dir').value });
  if (d) { $('#dir').value = d; dirTouched = true; }
};
$('#cancel').onclick = () => win.close();
$('#later').onclick = () => submit(false);
$('#saveView').onsubmit = (e) => { e.preventDefault(); submit(true); };
document.addEventListener('keydown', (e) => { if (e.key === 'Escape' && id == null) win.close(); });

async function submit(start) {
  const dir = $('#dir').value.trim();
  if ($('#remember').checked && dir) {
    try { await invoke('set_setting', { key: 'dir_' + $('#cat').value, value: dir }); } catch {}
  }
  const kind = add.kind === 'video' ? 'video' : /^magnet:/.test(add.url) || extOf($('#name').value) === 'torrent' ? 'torrent' : 'http';
  const req = {
    url: add.url, kind, file_name: $('#name').value.trim() || null, save_dir: dir || null,
    connections: null, start, headers: headers(), checksum: null,
    format_id: add.format_id || null, source: 'browser', allow_duplicate: dup,
  };
  $('#start').disabled = $('#later').disabled = true;
  let res;
  try { res = await invoke('add', { req }); } catch (e) {
    $('#warn').hidden = false; $('#warn').textContent = String(e);
    $('#start').disabled = $('#later').disabled = false;
    return fit();
  }
  $('#start').disabled = $('#later').disabled = false;
  if (res.duplicate_of) {
    const d = res.duplicate_of;
    dup = true;
    $('#warn').hidden = false;
    $('#warn').textContent = `You already have this: "${d.file_name}" (${d.status === 'done' ? 'finished' : d.status}). Download it again?`;
    $('#start').textContent = 'Download again';
    return fit();
  }
  if (!start || res.id == null) return win.close();
  id = res.id;
  showProgress();
}

// ------------------------------------------------------------ progress view
const look = () => settings.ride || 'boat';
async function load() {
  const all = await invoke('list');
  rec = all.find((d) => d.id === id) || null;
  if (!rec) return win.close(); // removed from the main window
  render();
}
function nums() {
  const size = prog?.size ?? rec.size;
  const got = rec.status === 'done' ? (size ?? rec.downloaded) : prog?.downloaded ?? rec.downloaded;
  const pct = rec.status === 'done' ? 100 : size ? (got / size) * 100 : 0;
  return { size, got, pct, speed: rec.status === 'running' ? prog?.speed || 0 : 0, eta: prog?.eta, phase: prog?.phase };
}
function statusTxt(p) {
  switch (rec.status) {
    case 'running': return p.phase || 'Starting';
    case 'queued': return 'Waiting for a free slot';
    case 'paused': return 'Paused';
    case 'error': return 'Failed';
    case 'done': return rec.checksum_state === 'ok' ? 'Finished, checked' : rec.checksum_state === 'mismatch' ? 'Checksum does not match' : 'Finished';
  }
  return rec.status;
}
function rideLine(p) {
  const R = RIDES[look()];
  if (!R || !R[2]) return '';
  const who = 'The ' + R[1].toLowerCase();
  if (rec.status === 'done') return `${who} has arrived`;
  if (rec.status === 'paused') return `${who} is waiting for you`;
  if (rec.status === 'queued') return `${who} is waiting in the harbour`;
  if (rec.status === 'error') return `${who} ran aground`;
  const m = p.speed / 1e6;
  const pace = m >= 20 ? 'flying along' : m >= 10 ? 'cruising' : m >= 3 ? 'taking it easy' : m > 0 ? 'crawling' : 'getting ready';
  return `${who} is ${pace}${p.speed ? ' at ' + speedTxt(p.speed) : ''}`;
}
function render() {
  const p = nums();
  const title = (rec.status === 'done' ? '' : Math.floor(p.pct) + '% ') + rec.file_name;
  $('#pTitle').textContent = title;
  win.setTitle(title).catch(() => {});
  $('#pLink').textContent = rec.url;
  $('#pLink').title = rec.url;
  $('#pKv').innerHTML = `
    <span class="k">Status</span><span class="v">${esc(statusTxt(p))}</span>
    <span class="k">File size</span><span class="v">${p.size ? bytes(p.size) : 'Unknown'}</span>
    <span class="k">Downloaded</span><span class="v">${bytes(p.got) || '0 B'}${p.size ? ` (${p.pct.toFixed(p.pct < 10 ? 2 : 1)}%)` : ''}</span>
    <span class="k">Speed</span><span class="v">${rec.status === 'running' ? speedTxt(p.speed) : '–'}</span>
    <span class="k">Time left</span><span class="v">${rec.status === 'running' ? etaTxt(p.eta) : '–'}</span>
    <span class="k">Resume</span><span class="v">${rec.kind === 'http' ? (rec.resumable ? 'Supported' : rec.size ? 'Not supported' : '–') : 'Supported'}</span>
    ${rec.status === 'error' ? `<span class="k">Problem</span><span class="v" style="grid-column: span 3; white-space: normal" >${esc(rec.error || '')}</span>` : ''}`;
  const host = $('#pBar');
  if (look() === 'pieces') {
    host.innerHTML = piecesHTML(rec.status === 'done' ? [{ w: 1, fill: 1 }] : prog?.pieces || [{ w: 1, fill: p.pct / 100 }], true);
  } else {
    let el = host.querySelector('.ride');
    if (!el) { el = makeRide(true); host.appendChild(el); }
    updateRide(el, {
      look: look(), trail: settings.trail || 'scene', pct: p.pct, bps: p.speed,
      moving: rec.status === 'running' && p.speed > 0, failed: rec.status === 'error', waiting: rec.status === 'queued' || rec.status === 'paused',
    });
  }
  $('#pLine').textContent = rideLine(p);
  const det = $('#pDetails');
  det.hidden = !showDetails;
  if (showDetails) {
    const ps = prog?.pieces || [];
    det.innerHTML = ps.length
      ? `<table><thead><tr><th>No.</th><th style="width:45%">Piece</th><th>Received</th><th>Info</th></tr></thead><tbody>${ps.map((x, i) =>
        `<tr><td>#${i + 1}</td><td><div class="mini"><i style="width:${(x.fill * 100).toFixed(1)}%"></i></div></td><td>${bytes(x.got)}</td><td class="muted">${x.fill >= 1 ? 'Finished' : x.active ? 'Receiving' : 'Waiting'}</td></tr>`).join('')}</tbody></table>`
      : `<div class="muted">${esc(p.phase || 'No pieces yet')}</div>`;
  }
  const running = rec.status === 'running' || rec.status === 'queued';
  const foot = rec.status === 'done'
    ? `<button class="btn left" data-a="haul">Open Haul</button><button class="btn" data-a="folder">Open folder</button><button class="btn primary" data-a="open">Open</button><button class="btn" data-a="close">Close</button>`
    : `<button class="btn left" data-a="details" aria-expanded="${showDetails}">${showDetails ? 'Hide details' : 'Show details'}</button>
       <button class="btn primary" data-a="${running ? 'pause' : 'resume'}">${running ? 'Pause' : rec.status === 'error' ? 'Try again' : 'Resume'}</button>
       <button class="btn" data-a="close" title="Keep downloading in the background">Hide</button>
       <button class="btn danger" data-a="cancel">Cancel</button>`;
  if ($('#pFoot').dataset.k !== rec.status + showDetails) { $('#pFoot').innerHTML = foot; $('#pFoot').dataset.k = rec.status + showDetails; }
}
$('#pFoot').addEventListener('click', async (e) => {
  const a = e.target.closest('[data-a]')?.dataset.a;
  if (!a) return;
  try {
    if (a === 'pause') await invoke('pause', { id });
    if (a === 'resume') await invoke('resume', { id });
    if (a === 'open') { await invoke('open_file', { id }); win.close(); }
    if (a === 'folder') { await invoke('open_folder', { id }); win.close(); }
    if (a === 'haul') { await invoke('open_main'); win.close(); }
    if (a === 'close') win.close();
    if (a === 'details') { showDetails = !showDetails; render(); fit(); }
    if (a === 'cancel') {
      const ok = await T.dialog.ask('Stop this download and delete the part already downloaded?', { title: 'Cancel download', kind: 'warning', okLabel: 'Stop and delete', cancelLabel: 'Keep downloading' });
      if (ok) { await invoke('remove', { id, deleteFiles: true }); win.close(); }
    }
  } catch (err) { $('#pLine').textContent = String(err); }
});

async function showProgress() {
  $('#saveView').hidden = true;
  $('#progView').hidden = false;
  win.setAlwaysOnTop(false).catch(() => {});
  await load();
  await fit();
}

T.event.listen('progress', (ev) => {
  if (id == null || ev.payload.id !== id || !rec) return;
  prog = ev.payload;
  if (rec.status === 'running') render();
});
let t;
T.event.listen('changed', () => { if (id != null) { clearTimeout(t); t = setTimeout(load, 120); } });

(async function init() {
  settings = await invoke('settings');
  add = await invoke('take_pending', { n });
  if (!add) return win.close();
  await initSave();
})();
