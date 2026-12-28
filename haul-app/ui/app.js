'use strict';
const T = window.__TAURI__;
const invoke = T.core.invoke;
const listen = T.event.listen;
const $ = (s, el = document) => el.querySelector(s);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

const S = {
  list: [], byId: new Map(), prog: {}, settings: {}, tools: {},
  cat: 'All', filter: 'all', openId: null, tab: 'status', details: false,
  add: null,
};
// index.html?prog=<id>: this page is one download's own progress window (IDM-style), not the main window
const PROG = Number(new URLSearchParams(location.search).get('prog')) || null;
if (PROG) document.documentElement.classList.add('prog-win');

// ------------------------------------------------------------ formatting
function bytes(n) {
  if (n == null || isNaN(n)) return '–';
  const u = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0, v = Number(n);
  while (v >= 1000 && i < u.length - 1) { v /= 1000; i++; }
  return (i === 0 ? v.toFixed(0) : v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2)) + ' ' + u[i];
}
const speedTxt = (b) => (b > 0 ? bytes(b) + '/s' : '');
function etaTxt(s) {
  if (s == null || !isFinite(s)) return '';
  s = Math.round(s);
  if (s < 60) return s + ' s';
  if (s < 3600) return Math.floor(s / 60) + ' min ' + (s % 60) + ' s';
  return Math.floor(s / 3600) + ' h ' + Math.floor((s % 3600) / 60) + ' min';
}
const hostOf = (u) => { try { return new URL(u).host.replace(/^www\./, ''); } catch { return u.startsWith('magnet:') ? 'Magnet link' : ''; } };
const extOf = (n) => { const m = /\.([A-Za-z0-9]{1,6})$/.exec(n || ''); return m ? m[1].toUpperCase() : ''; };
function toast(msg, ms = 2600) {
  const t = $('#toast'); t.textContent = msg; t.hidden = false;
  clearTimeout(toast.t); toast.t = setTimeout(() => (t.hidden = true), ms);
}
const debounce = (f, ms) => { let t; return (...a) => { clearTimeout(t); t = setTimeout(() => f(...a), ms); }; };
async function call(cmd, args) {
  try { return await invoke(cmd, args); } catch (e) { toast(String(e)); throw e; }
}

// ------------------------------------------------------------ categories
const CATS = [
  ['All', '◎'], ['Video', '🎬'], ['Music', '🎵'], ['Compressed', '🗜️'], ['Programs', '💿'],
  ['Documents', '📄'], ['Models', '🧠'], ['Torrents', '🧲'], ['General', '📦'],
];
function catOf(d) {
  if (d.kind === 'video') return 'Video';
  if (d.kind === 'torrent') return 'Torrents';
  const e = extOf(d.file_name).toLowerCase();
  if (['zip', 'rar', '7z', 'tar', 'gz', 'xz', 'bz2', 'zst', 'tgz'].includes(e)) return 'Compressed';
  if (['exe', 'msi', 'msix', 'appx', 'apk', 'dmg', 'pkg', 'deb', 'rpm', 'iso', 'img'].includes(e)) return 'Programs';
  if (['mp4', 'mkv', 'webm', 'avi', 'mov', 'm4v', 'flv', 'wmv', 'ts'].includes(e)) return 'Video';
  if (['mp3', 'm4a', 'aac', 'flac', 'wav', 'ogg', 'opus', 'wma'].includes(e)) return 'Music';
  if (['pdf', 'doc', 'docx', 'xls', 'xlsx', 'ppt', 'pptx', 'txt', 'epub', 'csv', 'md'].includes(e)) return 'Documents';
  if (['gguf', 'safetensors', 'bin', 'onnx', 'pt', 'ckpt'].includes(e)) return 'Models';
  return 'General';
}
const FILTERS = [['all', 'All'], ['running', 'Downloading'], ['queued', 'Queued'], ['paused', 'Paused'], ['done', 'Finished'], ['error', 'Failed']];

function renderSide() {
  const counts = {};
  for (const d of S.list) { const c = catOf(d); counts[c] = (counts[c] || 0) + 1; }
  counts.All = S.list.length;
  $('#cats').innerHTML = CATS.map(([c, i]) =>
    `<button class="cat" data-cat="${c}" aria-current="${S.cat === c}"><span aria-hidden="true">${i}</span>${c}<span class="n">${counts[c] || ''}</span></button>`).join('');
  $('#filters').innerHTML = FILTERS.map(([k, l]) =>
    `<button class="pill" role="tab" data-filter="${k}" aria-selected="${S.filter === k}">${l}</button>`).join('');
}
$('#cats').addEventListener('click', (e) => { const b = e.target.closest('[data-cat]'); if (b) { S.cat = b.dataset.cat; renderSide(); renderList(); } });
$('#filters').addEventListener('click', (e) => { const b = e.target.closest('[data-filter]'); if (b) { S.filter = b.dataset.filter; renderSide(); renderList(); } });

function look() { return S.settings.ride || 'boat'; }
function trail() { return S.settings.trail || 'scene'; }

function progressOf(d) {
  const p = S.prog[d.id];
  const size = p?.size ?? d.size;
  const got = d.status === 'done' ? (size ?? d.downloaded) : p?.downloaded ?? d.downloaded;
  const pct = d.status === 'done' ? 100 : size ? (got / size) * 100 : 0;
  return { size, got, pct, speed: d.status === 'running' ? p?.speed || 0 : 0, eta: p?.eta, phase: p?.phase, pieces: p?.pieces };
}
function fillBar(host, d, big) {
  const pr = progressOf(d);
  if (look() === 'pieces') {
    host.dataset.mode = 'pieces';
    host.innerHTML = piecesHTML(d.status === 'done' ? [{ w: 1, fill: 1 }] : pr.pieces || [{ w: 1, fill: pr.pct / 100 }], big);
    return;
  }
  let el = host.querySelector('.ride');
  if (!el || host.dataset.mode !== 'ride') { host.innerHTML = ''; el = makeRide(big); host.appendChild(el); host.dataset.mode = 'ride'; }
  updateRide(el, {
    look: look(), trail: trail(), pct: pr.pct, bps: pr.speed,
    moving: d.status === 'running' && pr.speed > 0, failed: d.status === 'error', waiting: d.status === 'queued' || d.status === 'paused',
  });
}

// ------------------------------------------------------------ list
const rows = new Map();
function visible() {
  return S.list.filter((d) => (S.cat === 'All' || catOf(d) === S.cat) && (S.filter === 'all' || d.status === S.filter));
}
function stateTxt(d, pr) {
  switch (d.status) {
    case 'running': return pr.eta != null && pr.eta > 0 ? etaTxt(pr.eta) + ' left' : pr.phase || 'Starting';
    case 'queued': return 'Queued';
    case 'paused': return pr.pct > 0 ? `Paused at ${Math.floor(pr.pct)}%` : 'Paused';
    case 'error': return 'Failed';
    case 'done':
      if (S.seeding && S.seeding[d.id]) return 'Sharing';
      if (d.checksum_state === 'ok') return d.checksum_algo === 'torrent' ? 'Finished' : 'Finished, checked';
      if (d.checksum_state === 'mismatch') return 'Checksum mismatch';
      if (d.checksum_state === 'checking') return 'Checking file';
      return 'Finished';
  }
  return d.status;
}
function subTxt(d, pr) {
  if (d.status === 'error' && d.error) return d.error;
  const parts = [d.kind === 'torrent' ? 'Torrent' : d.kind === 'video' ? 'Video, ' + hostOf(d.url) : hostOf(d.final_url || d.url)];
  if (pr.size) parts.push(d.status === 'done' ? bytes(pr.size) : `${bytes(pr.got)} of ${bytes(pr.size)}`);
  else if (pr.got) parts.push(bytes(pr.got));
  if (d.status === 'running' && d.kind === 'http' && d.connections > 1 && d.resumable) parts.push(`${d.connections} connections`);
  const sh = S.seeding && S.seeding[d.id];
  if (sh) parts.push(`${bytes(sh.uploaded) || '0 B'} sent to ${sh.peers === 1 ? '1 peer' : sh.peers + ' peers'}`);
  return parts.join(', ');
}
function makeRow(d) {
  const r = document.createElement('div');
  r.className = 'row'; r.tabIndex = 0; r.dataset.id = d.id;
  r.setAttribute('role', 'button');
  r.innerHTML = `<div class="tile"></div>
    <div style="min-width:0"><div class="name"></div><div class="sub"></div></div>
    <div class="rbar"></div><div class="speed"></div><div class="state"></div>
    <div class="acts"><button class="icon-btn" data-act="toggle"></button><button class="icon-btn" data-act="folder" title="Show in folder" aria-label="Show in folder">📁</button><button class="icon-btn" data-act="remove" title="Remove" aria-label="Remove">✕</button></div>`;
  rows.set(d.id, r);
  return r;
}
function updateRow(d) {
  const r = rows.get(d.id) || makeRow(d);
  const pr = progressOf(d);
  r.className = 'row ' + d.status;
  r.querySelector('.tile').textContent = d.kind === 'torrent' ? 'MAG' : extOf(d.file_name) || (d.kind === 'video' ? 'VID' : 'FILE');
  r.querySelector('.name').textContent = d.file_name;
  r.querySelector('.name').title = d.file_name;
  r.querySelector('.sub').textContent = subTxt(d, pr);
  r.querySelector('.sub').title = d.error || '';
  r.querySelector('.speed').textContent = d.status === 'running' ? speedTxt(pr.speed) : '';
  r.querySelector('.state').textContent = stateTxt(d, pr);
  const tg = r.querySelector('[data-act="toggle"]');
  const running = d.status === 'running' || d.status === 'queued';
  tg.textContent = d.status === 'done' ? '▶' : running ? '⏸' : '⟳';
  tg.title = d.status === 'done' ? 'Open' : running ? 'Pause' : 'Resume';
  tg.setAttribute('aria-label', tg.title);
  r.setAttribute('aria-label', `${d.file_name}, ${stateTxt(d, pr)}`);
  fillBar(r.querySelector('.rbar'), d, false);
  return r;
}
function renderList() {
  const box = $('#list');
  const vis = visible();
  const ids = new Set(vis.map((d) => d.id));
  for (const [id, r] of rows) if (!S.byId.has(id)) { r.remove(); rows.delete(id); }
  const want = vis.map((d) => updateRow(d));
  const empty = box.querySelector('.empty');
  if (!vis.length) {
    for (const r of rows.values()) r.remove();
    if (!empty) box.innerHTML = '';
    box.insertAdjacentHTML('beforeend', S.list.length
      ? '<div class="empty"><div><div class="big">🔍</div><h3>Nothing here</h3><div>No downloads match this view.</div></div></div>'
      : '<div class="empty"><div><div class="big">⛵</div><h3>Paste a link to start</h3><div>Web links, magnets, GitHub releases, Hugging Face models, Drive files and video pages all work.<br>Or send links from your browser with the Haul extension.</div></div></div>');
    box.querySelectorAll('.empty').forEach((e, i) => i > 0 && e.remove());
    return;
  }
  if (empty) empty.remove();
  for (const r of rows.values()) if (!ids.has(Number(r.dataset.id))) r.remove();
  const cur = [...box.children];
  if (cur.length !== want.length || cur.some((c, i) => c !== want[i])) want.forEach((r) => box.appendChild(r));
}
$('#list').addEventListener('click', async (e) => {
  const row = e.target.closest('.row'); if (!row) return;
  const id = Number(row.dataset.id); const d = S.byId.get(id);
  const act = e.target.closest('[data-act]')?.dataset.act;
  if (act === 'toggle') {
    if (d.status === 'done') return call('open_file', { id });
    if (d.status === 'running' || d.status === 'queued') return call('pause', { id });
    return call('resume', { id });
  }
  if (act === 'folder') return call('open_folder', { id });
  if (act === 'remove') return askRemove(d);
  openProg(id);
});
$('#list').addEventListener('keydown', (e) => {
  const row = e.target.closest('.row'); if (!row) return;
  const d = S.byId.get(Number(row.dataset.id));
  if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); openProg(d.id); }
  if (e.key === 'Delete') askRemove(d);
});
$('#pauseAll').onclick = () => S.list.filter((d) => d.status === 'running' || d.status === 'queued').forEach((d) => call('pause', { id: d.id }));
$('#resumeAll').onclick = () => S.list.filter((d) => d.status === 'paused' || d.status === 'error').forEach((d) => call('resume', { id: d.id }));

async function askRemove(d) {
  const ok = await T.dialog.ask(`Remove "${d.file_name}" from the list?`, { title: 'Remove download', kind: 'warning', okLabel: 'Remove', cancelLabel: 'Keep' });
  if (!ok) return;
  let del = false;
  if (d.status !== 'done' || d.kind !== 'torrent') {
    del = await T.dialog.ask(d.status === 'done' ? 'Also delete the file from your disk?' : 'Also delete the part that was already downloaded?',
      { title: 'Delete the file too?', kind: 'warning', okLabel: 'Delete it', cancelLabel: 'Keep the file' });
  }
  // remove first: in its own window, closing the window would stop this page before it asks
  const open = S.openId === d.id;
  await call('remove', { id: d.id, deleteFiles: del });
  if (open) closeDialogs();
}

function updateTotal() {
  let t = 0;
  for (const d of S.list) if (d.status === 'running') t += S.prog[d.id]?.speed || 0;
  $('#totalSpeed').textContent = t > 0 ? speedTxt(t) : '0 B/s';
}

async function refresh() {
  const list = await call('list');
  S.list = list;
  S.byId = new Map(list.map((d) => [d.id, d]));
  for (const id of Object.keys(S.prog)) if (!S.byId.has(Number(id))) delete S.prog[id];
  renderSide(); renderList(); updateTotal();
  if (S.openId != null) { if (S.byId.has(S.openId)) renderProg(); else closeDialogs(); }
}

// ------------------------------------------------------------ dialogs
function openDialog(id) {
  document.querySelectorAll('.dialog').forEach((d) => (d.hidden = d.id !== id));
  $('#scrim').hidden = false;
  const dlg = document.getElementById(id);
  setTimeout(() => (dlg.querySelector('[autofocus]') || dlg.querySelector('input, button.primary, button'))?.focus(), 30);
}
function closeDialogs() {
  if (PROG) { T.window.getCurrentWindow().close(); return; }
  document.querySelectorAll('.dialog').forEach((d) => (d.hidden = true));
  $('#scrim').hidden = true; S.openId = null; S.add = null;
  setTimeout(nextLaunch, 0); // the next .torrent or magnet link waiting to be opened, if any
}
document.addEventListener('click', (e) => { if (e.target.closest('[data-close]')) closeDialogs(); });
// Drag any dialog by its header. Each dialog keeps its own offset (--dx/--dy), clamped so the header stays on screen.
document.addEventListener('pointerdown', (e) => {
  const head = e.target.closest('.dlg-head');
  if (PROG || !head || e.button !== 0 || e.target.closest('button, input, select, a')) return;
  const dlg = head.closest('.dialog');
  const sx = e.clientX, sy = e.clientY;
  const ox = parseFloat(dlg.style.getPropertyValue('--dx')) || 0, oy = parseFloat(dlg.style.getPropertyValue('--dy')) || 0;
  const r = dlg.getBoundingClientRect(), hh = head.getBoundingClientRect().height;
  const bx0 = 60 - r.right, bx1 = innerWidth - 60 - r.left, by0 = -r.top, by1 = innerHeight - hh - r.top;
  head.setPointerCapture(e.pointerId); dlg.classList.add('dragging'); e.preventDefault();
  const move = (ev) => {
    const dx = Math.min(bx1, Math.max(bx0, ev.clientX - sx)), dy = Math.min(by1, Math.max(by0, ev.clientY - sy));
    dlg.style.setProperty('--dx', `${ox + dx}px`); dlg.style.setProperty('--dy', `${oy + dy}px`);
  };
  const up = () => {
    dlg.classList.remove('dragging');
    head.removeEventListener('pointermove', move); head.removeEventListener('pointerup', up); head.removeEventListener('pointercancel', up);
  };
  head.addEventListener('pointermove', move); head.addEventListener('pointerup', up); head.addEventListener('pointercancel', up);
});
// Double-click a dialog's header to put it back in the middle.
document.addEventListener('dblclick', (e) => {
  const head = e.target.closest('.dlg-head'); if (!head || e.target.closest('button')) return;
  const dlg = head.closest('.dialog'); dlg.style.removeProperty('--dx'); dlg.style.removeProperty('--dy');
});
$('#scrim').addEventListener('click', closeDialogs);
document.addEventListener('keydown', (e) => { if (e.key === 'Escape' && !$('#scrim').hidden) closeDialogs(); });

// ------------------------------------------------------------ save window
function sizeTxt(n) { return n ? bytes(n) : ''; }
async function openAdd(pre) {
  S.add = { url: pre.url, headers: pre.headers || {}, source: pre.source || null, resolved: null, choice: 0, video: null, fmt: null, dup: false, kind: pre.kind || null, torrent: pre.torrent || null };
  $('#addUrl').value = pre.url || '';
  $('#addName').value = pre.name || '';
  $('#addDir').value = '';
  $('#addConns').value = S.settings.connections || 8;
  $('#addSum').value = '';
  $('#addMirrors').value = (pre.mirrors || []).join('\n');
  $('#addPass').value = '';
  $('#addWarn').hidden = true;
  $('#addStart').textContent = 'Start download';
  openDialog('addDlg');
  await resolveNow();
}
const resolveSoon = debounce(() => resolveNow(), 450);
$('#addUrl').addEventListener('input', () => {
  const A = S.add; if (!A) return;
  A.url = $('#addUrl').value.trim(); A.dup = false; $('#addWarn').hidden = true;
  // a different link: the picked .torrent file no longer applies
  if (A.torrent) { delete A.headers[':torrent_file']; A.torrent = null; }
  A.sel = null;
  resolveSoon();
});
async function resolveNow() {
  const A = S.add; if (!A) return;
  const src = $('#addSource'), ch = $('#addChoices'), vid = $('#addVideo');
  ch.hidden = true; vid.hidden = true; $('#addFiles').hidden = true;
  if (!A.url) { src.textContent = ''; return; }
  src.textContent = 'Reading the link…';
  let R;
  try { R = await invoke('resolve', { input: A.url }); } catch (e) { src.innerHTML = `<span class="warn">${esc(e)}</span>`; A.resolved = null; return; }
  if (S.add !== A) return;
  A.resolved = R; A.choice = 0;
  src.innerHTML = `<b>${esc(R.source)}</b>${R.note ? ' · ' + esc(R.note) : ''}`;
  if (A.torrent) src.innerHTML = torrentSummary(A.torrent, 'Torrent file'); // only a picked file has it this early
  $('#addConns').closest('.field').style.display = R.kind === 'http' ? '' : 'none';
  $('#addMirrorsField').style.display = R.kind === 'http' ? '' : 'none';
  $('#addPassField').hidden = R.kind !== 'sftp';
  if (R.name && !$('#addName').value) $('#addName').value = R.name;
  if (R.choices.length) {
    ch.hidden = false;
    const draw = () => {
      ch.innerHTML = R.choices.map((c, i) => `<button type="button" class="choice" role="radio" aria-checked="${i === A.choice}" data-i="${i}"><span class="lbl">${esc(c.label)}</span><span class="sz">${sizeTxt(c.size)}</span></button>`).join('');
    };
    draw();
    ch.onclick = (e) => { const b = e.target.closest('[data-i]'); if (!b) return; A.choice = Number(b.dataset.i); $('#addName').value = R.choices[A.choice].name; draw(); };
    $('#addName').value = R.choices[0].name;
  }
  if (R.kind === 'video') await probeVideo(A);
  if (R.kind === 'torrent') await torrentFiles(A);
}
// ------------------------------------------------------------ files inside a torrent
const torrentSummary = (t, label) => `<b>${esc(label)}</b> · ${t.files === 1 ? '1 file' : t.files + ' files'}${t.size ? ', ' + bytes(t.size) : ''}`;
async function torrentFiles(A) {
  if (A.torrent) { drawFiles(A); return; }
  const box = $('#addFiles'), url = A.resolved.url;
  box.hidden = false;
  box.innerHTML = '<div class="src" style="padding:8px 10px">Getting the file list from other peers… You can start now to download everything.</div>';
  try {
    const r = await invoke('torrent_files', { url, headers: A.headers });
    if (S.add !== A || A.resolved?.url !== url) return;
    A.torrent = r.meta;
    A.headers[r.key] = r.meta.torrent_file; // the download starts from this copy, no second wait for peers
    if (!$('#addName').value && r.meta.name) $('#addName').value = r.meta.name;
    $('#addSource').innerHTML = torrentSummary(r.meta, A.resolved.source);
    drawFiles(A);
  } catch (e) {
    if (S.add === A) box.innerHTML = `<div class="warn" style="padding:8px 10px">${esc(e)}. Start now to download everything.</div>`;
  }
}
function filesHead(A) {
  const list = A.torrent.file_list, picked = list.filter((f) => A.sel.has(f.index));
  const h = $('#addFiles .files-head .grow');
  if (h) h.textContent = `${picked.length} of ${list.length} files · ${bytes(picked.reduce((n, f) => n + f.size, 0)) || '0 B'}`;
}
function drawFiles(A) {
  const box = $('#addFiles'), list = A.torrent.file_list || [];
  if (list.length < 2) { box.hidden = true; return; }
  if (!A.sel) A.sel = new Set(list.map((f) => f.index));
  box.hidden = false;
  box.innerHTML = '<div class="files-head"><span class="grow"></span><button type="button" class="btn ghost small" data-files="all">All</button><button type="button" class="btn ghost small" data-files="none">None</button></div>'
    + list.map((f) => `<label class="file-row"><input type="checkbox" data-fi="${f.index}" ${A.sel.has(f.index) ? 'checked' : ''}><span class="lbl">${esc(f.path)}</span><span class="sz">${bytes(f.size)}</span></label>`).join('');
  filesHead(A);
}
$('#addFiles').addEventListener('change', (e) => {
  const c = e.target.closest('[data-fi]'), A = S.add;
  if (!c || !A || !A.sel) return;
  const i = Number(c.dataset.fi);
  if (c.checked) A.sel.add(i); else A.sel.delete(i);
  filesHead(A);
});
$('#addFiles').addEventListener('click', (e) => {
  const b = e.target.closest('[data-files]'), A = S.add;
  if (!b || !A || !A.torrent) return;
  A.sel = b.dataset.files === 'all' ? new Set(A.torrent.file_list.map((f) => f.index)) : new Set();
  $('#addFiles').querySelectorAll('[data-fi]').forEach((c) => (c.checked = A.sel.has(Number(c.dataset.fi))));
  filesHead(A);
});
async function probeVideo(A) {
  const vid = $('#addVideo');
  vid.hidden = false;
  vid.innerHTML = '<div class="src" style="padding:8px 10px">Reading the video page…</div>';
  try {
    const info = await invoke('video_probe', { url: A.resolved.url });
    if (S.add !== A) return;
    A.video = info; A.fmt = info.options[0]?.format;
    if (!$('#addName').value || $('#addName').value === A.autoName) { A.autoName = info.title; $('#addName').value = info.title; }
    $('#addSource').innerHTML = `<b>${esc(info.title)}</b>${info.uploader ? ' by ' + esc(info.uploader) : ''}${info.duration ? ', ' + etaTxt(info.duration) : ''}`;
    const draw = () => {
      vid.innerHTML = info.options.map((o) => `<button type="button" class="choice" role="radio" aria-checked="${o.format === A.fmt}" data-f="${esc(o.format)}"><span class="lbl">${esc(o.label)} <span class="sz">${esc(o.detail)}</span></span><span class="sz">${o.size ? 'about ' + bytes(o.size) : ''}</span></button>`).join('')
        + (info.has_ffmpeg ? '' : `<div class="src" style="padding:6px 10px">${info.options.length > 1 ? 'Higher qualities need ffmpeg to join picture and sound.' : 'This site keeps picture and sound apart, so the video needs ffmpeg to join them (about 130 MB, free). Without it you can save the sound only.'} <button type="button" class="btn small ${info.options.length > 1 ? '' : 'primary'}" id="getFfmpeg">Get ffmpeg</button></div>`);
      const gf = $('#getFfmpeg'); if (gf) gf.onclick = () => installTool('ffmpeg', gf, () => probeVideo(A));
    };
    draw();
    vid.onclick = (e) => { const b = e.target.closest('[data-f]'); if (b) { A.fmt = b.dataset.f; draw(); } };
  } catch (e) {
    if (String(e).includes('NEED_YTDLP')) {
      vid.innerHTML = `<div class="src" style="padding:8px 10px">Video pages need yt-dlp, a free tool Haul can fetch for you (about 18 MB). <button type="button" class="btn small primary" id="getYt">Get yt-dlp</button></div>`;
      const b = $('#getYt'); b.onclick = () => installTool('yt-dlp', b, () => probeVideo(A));
    } else {
      vid.innerHTML = `<div class="warn" style="padding:8px 10px">${esc(e)}</div>`;
    }
  }
}
async function installTool(tool, btn, then) {
  btn.disabled = true; btn.textContent = 'Getting it…';
  try { await invoke('install_tool', { tool }); S.tools = await invoke('tools'); toast(`${tool} is ready`); then && then(); }
  catch (e) { toast(String(e)); btn.disabled = false; btn.textContent = 'Try again'; }
}
$('#addBrowse').onclick = async () => {
  const dir = await T.dialog.open({ directory: true, defaultPath: $('#addDir').value || S.settings.root_dir });
  if (dir) $('#addDir').value = dir;
};
async function submitAdd(start) {
  const A = S.add; if (!A) return;
  if (!A.resolved) { await resolveNow(); if (!A.resolved) return; }
  const R = A.resolved;
  const url = R.choices.length ? R.choices[A.choice].url : R.url;
  const req = {
    url, kind: R.kind, file_name: $('#addName').value.trim() || null, save_dir: $('#addDir').value.trim() || null,
    connections: Number($('#addConns').value) || null, start, checksum: $('#addSum').value.trim() || null,
    headers: R.kind === 'sftp' && $('#addPass').value ? { ...A.headers, ':password': $('#addPass').value } : A.headers,
    format_id: R.kind === 'video' ? A.fmt : null, source: A.source, allow_duplicate: A.dup,
    mirrors: R.kind === 'http' ? $('#addMirrors').value.split(/\s+/).filter((m) => /^https?:\/\//i.test(m)) : [],
  };
  if (R.kind === 'video' && !A.video) { toast('Wait for the video page to be read first'); return; }
  const tlist = R.kind === 'torrent' && A.torrent && A.sel ? A.torrent.file_list : [];
  if (tlist.length > 1) {
    if (!A.sel.size) { toast('Pick at least one file to download'); return; }
    if (A.sel.size < tlist.length) req.headers = { ...req.headers, ':only_files': JSON.stringify([...A.sel].sort((a, b) => a - b)) };
  }
  const res = await call('add', { req });
  if (res.duplicate_of) {
    const d = res.duplicate_of;
    $('#addWarn').hidden = false;
    $('#addWarn').textContent = `You already have this link: "${d.file_name}" (${d.status === 'done' ? 'finished' : d.status}). Download it again?`;
    $('#addStart').textContent = 'Download again';
    A.dup = true;
    return;
  }
  closeDialogs();
  await refresh();
  if (start && res.id != null) openProg(res.id);
}
$('#addStart').onclick = () => submitAdd(true);
$('#addLater').onclick = () => submitAdd(false);
$('#addDlg').addEventListener('keydown', (e) => { if (e.key === 'Enter' && e.target.tagName === 'INPUT') { e.preventDefault(); submitAdd(true); } });

$('#pasteForm').addEventListener('submit', (e) => {
  e.preventDefault();
  const v = $('#pasteInput').value.trim();
  if (!v) return;
  $('#pasteInput').value = '';
  openAdd({ url: v });
});
async function openTorrentPath(path) {
  let r;
  try { r = await invoke('open_torrent_file', { path }); } catch (e) { toast(String(e)); setTimeout(nextLaunch, 0); return; }
  await openAdd({ url: r.meta.magnet, name: r.meta.name || '', headers: { [r.key]: r.meta.torrent_file }, torrent: r.meta });
}
$('#openTorrent').onclick = async () => {
  const path = await T.dialog.open({ multiple: false, directory: false, filters: [{ name: 'Torrent files', extensions: ['torrent'] }] });
  if (path) openTorrentPath(path);
};
// .torrent files and magnet links from Explorer, a browser, or dropped on the window: one save
// window at a time, the next when it closes
const launchQueue = [];
function nextLaunch() {
  if (!launchQueue.length || !$('#scrim').hidden) return;
  const it = launchQueue.shift();
  if (it.torrent) openTorrentPath(it.torrent);
  else if (it.url) openAdd({ url: it.url });
}
async function pullLaunch() {
  try { launchQueue.push(...await invoke('take_launch')); } catch { /* older build */ }
  nextLaunch();
}
if (!PROG) {
  T.event.listen('haul-launch', pullLaunch);
  T.event.listen('haul-open-progress', (ev) => { if (ev.payload != null) openProg(Number(ev.payload)); });
  pullLaunch();
}
// Android Share -> Haul / Magnet intent delivery from MainActivity.kt
function handleSharedText(raw) {
  const m = String(raw || '').match(/(?:https?:\/\/|magnet:)[^\s"'<>()[\]]+/i);
  if (!m) return;
  launchQueue.push({ url: m[0] });
  nextLaunch();
}
window.__haulShareUrl = handleSharedText;
if (!PROG) {
  try {
    T.webviewWindow.getCurrentWebviewWindow().onDragDropEvent((e) => {
      const p = e.payload;
      document.body.classList.toggle('dropping', p.type === 'enter' || p.type === 'over');
      if (p.type !== 'drop') return;
      const files = (p.paths || []).filter((f) => /\.torrent$/i.test(f));
      if (!files.length) { if ((p.paths || []).length) toast('Drop a .torrent file to download it'); return; }
      launchQueue.push(...files.map((torrent) => ({ torrent })));
      nextLaunch();
    });
  } catch { /* mobile WebView has no desktop file drag-drop */ }
}
document.addEventListener('paste', (e) => {
  if (e.target.closest('input') || !$('#scrim').hidden) return;
  const t = (e.clipboardData.getData('text') || '').trim();
  if (/^(https?:|magnet:|ipfs:|s3:|gs:|gh:|hf:|sftp:)/i.test(t)) openAdd({ url: t });
});

function fromBrowser(b) {
  const headers = { ...(b.headers || {}) };
  if (b.method && b.method.toUpperCase() !== 'GET') { headers[':method'] = b.method; if (b.body) headers[':body'] = b.body; }
  if (b.cookies) headers.cookie = b.cookies;
  if (b.referrer) headers.referer = b.referrer;
  if (b.user_agent) headers['user-agent'] = b.user_agent;
  return { url: b.url, name: b.filename || '', headers, source: 'browser', kind: b.kind };
}

// ------------------------------------------------------------ progress window
const isMobileUi = () => S.settings.mobile === '1' || window.innerWidth <= 768;
function openProg(id) {
  // Desktop opens each download in its own window; mobile shows the in-app progress sheet.
  if (!PROG && !isMobileUi()) { call('open_progress', { id }); return; }
  S.openId = id; S.tab = 'status'; S.details = false;
  $('#progBar').innerHTML = '';
  openDialog('progDlg');
  renderProg();
}
const TABS = [['status', 'Status'], ['limit', 'Speed limit'], ['look', 'Look'], ['done', 'When done']];
const CAPS = [[0, 'No limit'], [262144, '256 KB/s'], [1000000, '1 MB/s'], [5000000, '5 MB/s'], [10000000, '10 MB/s'], [25000000, '25 MB/s']];
function rideLine(d, pr) {
  const R = RIDES[look()];
  if (!R[2]) return '';
  const who = 'The ' + R[1].toLowerCase();
  if (d.status === 'done') return `${who} has arrived`;
  if (d.status === 'paused') return `${who} is waiting for you`;
  if (d.status === 'queued') return `${who} is waiting in the harbour`;
  if (d.status === 'error') return `${who} ran aground`;
  const m = pr.speed / 1e6;
  const pace = m >= 20 ? 'flying along' : m >= 10 ? 'cruising' : m >= 3 ? 'taking it easy' : m > 0 ? 'crawling' : 'getting ready';
  return `${who} is ${pace}${pr.speed ? ' at ' + speedTxt(pr.speed) : ''}`;
}
function renderProg() {
  const d = S.byId.get(S.openId); if (!d) return;
  const pr = progressOf(d);
  $('#progTitle').textContent = (d.status === 'done' ? '' : Math.floor(pr.pct) + '%  ') + d.file_name;
  $('#progTabs').innerHTML = TABS.map(([k, l]) => `<button class="tab" role="tab" data-tab="${k}" aria-selected="${S.tab === k}">${l}</button>`).join('');
  const P = $('#progPanel');
  if (S.tab === 'status') {
    const status = d.status === 'running' ? pr.phase || 'Starting' : stateTxt(d, pr);
    const sum = d.checksum_state === 'ok' ? `<span class="check ok">✓ ${d.checksum_algo === 'torrent' ? 'Every piece checked' : (d.checksum_algo || '').toUpperCase() + ' matches'}</span>`
      : d.checksum_state === 'mismatch' ? '<span class="check bad">✕ Does not match the published checksum</span>'
      : d.checksum_state === 'checking' ? 'Checking…' : d.kind === 'torrent' ? 'Every piece is checked as it arrives' : d.status === 'done' ? 'No checksum published' : d.checksum_expected ? 'Will be checked' : 'Looked for when done';
    const tp = d.kind === 'torrent' && d.status === 'running' && S.peers ? S.peers[d.id] : null;
    const peersTxt = tp ? `${tp.live} sending${tp.connecting ? `, ${tp.connecting} connecting` : ''}, ${tp.seen} found` : '–';
    P.innerHTML = `<div class="link" title="${esc(d.url)}">${esc(d.url)}</div>
      <div class="kv">
        <span class="k">Status</span><span class="v ${d.status === 'running' ? 'phase' : ''}">${esc(status)}</span>
        <span class="k">File size</span><span class="v">${pr.size ? bytes(pr.size) : 'Unknown'}</span>
        <span class="k">Downloaded</span><span class="v">${bytes(pr.got)}${pr.size ? ` (${pr.pct.toFixed(pr.pct < 10 ? 2 : 1)}%)` : ''}</span>
        <span class="k">Speed</span><span class="v">${d.status === 'running' ? speedTxt(pr.speed) || '–' : '–'}</span>
        <span class="k">Time left</span><span class="v">${d.status === 'running' ? etaTxt(pr.eta) || '–' : '–'}</span>
        ${d.kind === 'torrent'
          ? `<span class="k">Peers</span><span class="v">${esc(peersTxt)}</span>`
          : `<span class="k">Resume</span><span class="v">${d.kind === 'http' ? (d.resumable ? 'Supported' : d.size ? 'Not supported' : '–') : 'Supported'}</span>`}
        <span class="k">Saved to</span><span class="v" title="${esc(d.save_dir)}">${esc(d.save_dir)}</span>
        <span class="k">Checksum</span><span class="v">${sum}</span>
      </div>
      ${d.status === 'error' ? `<div class="warn" style="margin-top:10px">${esc(d.error || 'Failed')}</div>` : ''}
      ${d.status === 'done' && d.kind !== 'torrent' ? `<div class="row2" style="margin-top:12px"><label class="field grow"><span>Check against a checksum</span><input id="verifySum" placeholder="Paste a SHA-256, SHA-1 or MD5" spellcheck="false"></label><button class="btn ghost" id="verifyBtn">Check</button></div>` : ''}`;
    const vb = $('#verifyBtn');
    if (vb) vb.onclick = async () => { const v = $('#verifySum').value.trim(); if (!v) return; vb.disabled = true; const r = await call('verify', { id: d.id, expected: v }).finally(() => (vb.disabled = false)); toast(r === 'ok' ? 'The file matches ✓' : 'The file does NOT match'); };
  } else if (S.tab === 'limit') {
    P.innerHTML = `<div class="stack"><b>Maximum speed for this download</b><div class="grid5" style="grid-template-columns:repeat(6,minmax(0,1fr))" role="radiogroup" aria-label="Maximum speed">${CAPS.map(([v, l]) =>
      `<button class="opt" role="radio" data-cap="${v}" aria-checked="${d.speed_limit === v}">${l}</button>`).join('')}</div>
      <span class="muted" style="font-size:12px">${d.kind === 'http' ? 'Takes effect right away.' : 'Takes effect the next time this download starts.'}</span></div>`;
  } else if (S.tab === 'look') {
    const r = RIDES[look()];
    P.innerHTML = `<div class="stack"><b>How progress is shown</b><div class="grid5" role="radiogroup" aria-label="Progress style">${Object.entries(RIDES).map(([k, v]) =>
      `<button class="opt tall" role="radio" data-look="${k}" aria-checked="${look() === k}"><span aria-hidden="true">${v[0]}</span>${v[1]}</button>`).join('')}</div>
      ${r[2] ? `<b>Trail behind the rider</b><div class="grid5" style="grid-template-columns:1fr 1fr" role="radiogroup" aria-label="Trail">${[['scene', 'Scene'], ['fluid', 'Fluid']].map(([k, l]) =>
      `<button class="opt" role="radio" data-trail="${k}" aria-checked="${trail() === k}">${l}</button>`).join('')}</div>` : ''}
      <span class="muted" style="font-size:12px">The rider leads the way and moves as fast as the download. This look is used everywhere in Haul.</span></div>`;
  } else {
    const a = (() => { try { return JSON.parse(d.after || '{}'); } catch { return {}; } })();
    const afterOpts = S.settings.mobile === '1'
      ? []
      : [['open', 'Show the file in its folder when done'], ['sleep', 'Put the computer to sleep when done']];
    P.innerHTML = `<div class="stack">${afterOpts.map(([k, l]) =>
      `<div class="toggle"><span class="grow">${l}</span><button class="sw" role="switch" data-after="${k}" aria-checked="${!!a[k]}" aria-label="${l}"></button></div>`).join('')}
      <span class="muted" style="font-size:12px">${d.checksum_expected ? 'The file will be checked against its checksum.' : 'Haul checks the file automatically when the site publishes a checksum.'}</span></div>`;
  }
  // bar
  const host = $('#progBar');
  fillBar(host, d, true);
  $('#progLine').textContent = look() === 'pieces' || look() === 'fluid' ? '' : rideLine(d, pr);
  // details
  const det = $('#progDetails');
  det.hidden = !S.details;
  if (S.details) {
    const ps = pr.pieces || [];
    det.innerHTML = ps.length > 1 || d.kind === 'http'
      ? `<table><thead><tr><th>No.</th><th style="width:45%">Piece</th><th>Received</th><th>Info</th></tr></thead><tbody>${ps.map((p, i) =>
        `<tr><td>#${i + 1}</td><td><div class="mini"><i style="width:${(p.fill * 100).toFixed(1)}%"></i></div></td><td>${bytes(p.got)}</td><td class="muted">${p.fill >= 1 ? 'Finished' : p.active ? 'Receiving' : d.status === 'running' ? 'Waiting' : 'Paused'}</td></tr>`).join('') || '<tr><td colspan="4" class="muted">No pieces yet</td></tr>'}</tbody></table>`
      : `<div class="muted">${esc(pr.phase || 'No extra details for this kind of download')}</div>`;
  }
  // buttons
  const F = $('#progFoot');
  const running = d.status === 'running' || d.status === 'queued';
  if (d.status === 'done') {
    F.innerHTML = `<button class="btn ghost danger" data-p="remove">Remove</button><span class="grow"></span><button class="btn ghost" data-p="folder">Open folder</button><button class="btn primary" data-p="open">Open</button>`;
  } else {
    F.innerHTML = `<button class="btn ghost" data-p="details" aria-expanded="${S.details}">${S.details ? 'Hide details' : 'Show details'}</button><span class="grow"></span>
      ${d.status === 'paused' || d.status === 'error' ? '<button class="btn ghost" data-p="now">Start now</button>' : ''}
      <button class="btn primary" data-p="${running ? 'pause' : 'resume'}">${running ? 'Pause' : d.status === 'error' ? 'Try again' : 'Resume'}</button>
      <button class="btn ghost danger" data-p="remove">Cancel</button>`;
  }
  fitProgWin();
}
// In its own window: the window's title follows the download and its height follows the content.
const PW = { h: 0, title: '' };
function fitProgWin() {
  if (!PROG) return;
  const w = T.window.getCurrentWindow();
  const title = $('#progTitle').textContent;
  if (title !== PW.title) { PW.title = title; w.setTitle(title).catch(() => {}); }
  const h = Math.ceil($('#progDlg').getBoundingClientRect().height);
  if (h && Math.abs(h - PW.h) > 1) {
    PW.h = h;
    const LS = (T.dpi && T.dpi.LogicalSize) || T.window.LogicalSize;
    w.setSize(new LS(620, Math.min(h, screen.availHeight - 80))).catch(() => {});
  }
}
$('#progTabs').addEventListener('click', (e) => { const b = e.target.closest('[data-tab]'); if (b) { S.tab = b.dataset.tab; renderProg(); } });
$('#progPanel').addEventListener('click', async (e) => {
  const d = S.byId.get(S.openId); if (!d) return;
  const cap = e.target.closest('[data-cap]');
  if (cap) { await call('set_speed_limit', { id: d.id, bps: Number(cap.dataset.cap) }); d.speed_limit = Number(cap.dataset.cap); renderProg(); return; }
  const lk = e.target.closest('[data-look]');
  if (lk) { await setSetting('ride', lk.dataset.look); renderList(); renderProg(); return; }
  const tr = e.target.closest('[data-trail]');
  if (tr) { await setSetting('trail', tr.dataset.trail); renderList(); renderProg(); return; }
  const af = e.target.closest('[data-after]');
  if (af) {
    const a = (() => { try { return JSON.parse(d.after || '{}'); } catch { return {}; } })();
    a[af.dataset.after] = !a[af.dataset.after];
    await call('set_after', { id: d.id, after: a });
    d.after = JSON.stringify(a); renderProg();
  }
});
$('#progFoot').addEventListener('click', async (e) => {
  const b = e.target.closest('[data-p]'); if (!b) return;
  const d = S.byId.get(S.openId); if (!d) return;
  switch (b.dataset.p) {
    case 'details': S.details = !S.details; renderProg(); break;
    case 'pause': await call('pause', { id: d.id }); break;
    case 'resume': await call('resume', { id: d.id }); break;
    case 'now': await call('start_now', { id: d.id }); break;
    case 'remove': askRemove(d); break;
    case 'open': call('open_file', { id: d.id }); break;
    case 'folder': call('open_folder', { id: d.id }); break;
  }
});

// ------------------------------------------------------------ settings
async function setSetting(key, value) {
  await call('set_setting', { key, value: String(value) });
  S.settings[key] = String(value);
}
async function openSettings() {
  S.settings = await call('settings');
  S.tools = await call('tools');
  S.assoc = await invoke('assoc_status').catch(() => null);
  renderSettings();
  openDialog('setDlg');
}
function assocNote(s, a) {
  if (s.torrent_assoc === '0' || !a) return '<div class="muted" style="font-size:12px">You can still drop .torrent files on the window or use Open .torrent.</div>';
  const other = [!a.torrent && '.torrent files', !a.magnet && 'magnet links'].filter(Boolean);
  if (!other.length) return '<div class="muted" style="font-size:12px">Double-clicking a .torrent file or clicking a magnet link opens Haul.</div>';
  return `<div class="row2"><div class="muted grow" style="font-size:12px">Another app opens ${other.join(' and ')}. Haul doesn't take that over by itself: pick Haul in Windows Default apps if you want it to.</div><button class="btn ghost small" id="openDefaultApps">Default apps</button></div>`;
}
function renderSettings() {
  const s = S.settings, t = S.tools, mob = s.mobile === '1';
  const sw = (k, label) => `<div class="toggle"><span class="grow">${label}</span><button class="sw" role="switch" data-set="${k}" aria-checked="${s[k] === '1'}" aria-label="${label}"></button></div>`;
  $('#setBody').innerHTML = `
  <div class="card pad set-sec">
    <h3>Downloads</h3>
    <div class="row2"><label class="field grow"><span>Main download folder (files are sorted into folders by type inside it)</span><input id="setRoot" value="${esc(s.root_dir)}" spellcheck="false"></label>${mob ? '' : '<button class="btn ghost" id="setBrowse">Browse</button>'}</div>
    <div class="row2">
      <label class="field grow"><span>Connections per download</span><select id="setConns">${[1, 2, 4, 6, 8, 12, 16, 24, 32].map((n) => `<option ${String(n) === s.connections ? 'selected' : ''}>${n}</option>`).join('')}</select></label>
      <label class="field grow"><span>Downloads at the same time</span><select id="setMax">${[1, 2, 3, 4, 5, 6, 8, 10].map((n) => `<option ${String(n) === s.max_active ? 'selected' : ''}>${n}</option>`).join('')}</select></label>
    </div>
    ${sw('auto_checksum', 'Find and check published checksums automatically')}
    ${mob ? '' : sw('close_to_tray', 'Keep running in the tray when the window is closed')}
    ${sw('http3', 'Use HTTP/3 when a server offers it (falls back by itself if it fails)')}
  </div>
  ${mob ? `
  <div class="card pad set-sec">
    <h3>Share from other apps</h3>
    <div class="muted" style="font-size:13px">In YouTube, Chrome or any other app, tap <b>Share → Haul</b> to pick a video quality and start downloading immediately.</div>
  </div>` : `
  <div class="card pad set-sec">
    <h3>Browser</h3>
    <div class="muted" style="font-size:13px">Install the Haul extension in Chrome or Edge, open it, and paste this pairing code. Only the paired extension can send links to Haul: web pages can't.</div>
    <div class="row2"><div class="token grow" id="tokenBox">${esc(s.token || '')}</div><button class="btn ghost" id="copyToken">Copy</button><button class="btn ghost" id="newToken">New code</button></div>
    <div class="muted" style="font-size:12px">Listening on 127.0.0.1:${esc(s.bridge_port)} for the extension only.${s.bridge_error ? ' <span class="warn">' + esc(s.bridge_error) + '</span>' : ''}</div>
  </div>`}
  <div class="card pad set-sec">
    <h3>Torrents</h3>
    ${mob ? '' : `<div class="toggle"><span class="grow">Open .torrent files and magnet links with Haul</span><button class="sw" role="switch" data-assoc aria-checked="${s.torrent_assoc !== '0'}" aria-label="Open .torrent files and magnet links with Haul"></button></div>${assocNote(s, S.assoc)}`}
    ${sw('seed', 'Keep sharing finished torrents with others')}
    ${s.seed === '1' ? `<div class="row2">
      <label class="field grow"><span>Until it has sent</span><select id="setSeedRatio">${[['1', 'as much as its size'], ['2', 'twice its size'], ['0', 'no limit']].map(([v, l]) => `<option value="${v}" ${s.seed_ratio === v ? 'selected' : ''}>${l}</option>`).join('')}</select></label>
      <label class="field grow"><span>Or for at most</span><select id="setSeedHours">${[['1', '1 hour'], ['24', '1 day'], ['168', '1 week'], ['0', 'no limit']].map(([v, l]) => `<option value="${v}" ${s.seed_hours === v ? 'selected' : ''}>${l}</option>`).join('')}</select></label>
    </div>
    <div class="muted" style="font-size:12px">Sharing uses your upload speed, and only while Haul is running. Remove a torrent from the list to stop sharing it.</div>` : ''}
  </div>
  <div class="card pad set-sec">
    <h3>Video and sound</h3>
    ${mob ? '<div class="muted" style="font-size:13px">Built-in native engine active: YouTube, HLS (.m3u8), DASH (.mpd) and MP4 muxer work with zero external tools.</div>' : `
    <div class="toggle"><span class="grow">yt-dlp (optional fallback for extra sites)<br><span class="muted" style="font-size:12px">${t.ytdlp ? esc(t.ytdlp) : 'Not needed for YouTube, HLS or DASH'}</span></span><button class="btn ${t.ytdlp ? 'ghost' : 'primary'} small" data-tool="yt-dlp">${t.ytdlp ? 'Update' : 'Get it'}</button></div>
    <div class="toggle"><span class="grow">ffmpeg (optional fallback for exotic codecs)<br><span class="muted" style="font-size:12px">${t.ffmpeg ? esc(t.ffmpeg) : 'Built-in MP4 muxer active'}</span></span><button class="btn ${t.ffmpeg ? 'ghost' : 'primary'} small" data-tool="ffmpeg">${t.ffmpeg ? 'Update' : 'Get it'}</button></div>`}
  </div>
  <div class="muted" style="font-size:12px;padding:0 4px">Haul keeps its list in ${esc(s.data_dir)}${mob ? '/' : '\\'}haul.db</div>`;
}
$('#setBody').addEventListener('click', async (e) => {
  const sw = e.target.closest('[data-set]');
  if (sw) { const k = sw.dataset.set; await setSetting(k, S.settings[k] === '1' ? '0' : '1'); renderSettings(); return; }
  if (e.target.closest('[data-assoc]')) {
    const on = S.settings.torrent_assoc === '0';
    try { S.assoc = await invoke('set_assoc', { on }); S.settings.torrent_assoc = on ? '1' : '0'; } catch (err) { toast(String(err)); }
    renderSettings(); return;
  }
  if (e.target.closest('#openDefaultApps')) { invoke('open_default_apps').catch((err) => toast(String(err))); return; }
  if (e.target.closest('#setBrowse')) {
    const dir = await T.dialog.open({ directory: true, defaultPath: S.settings.root_dir });
    if (dir) { await setSetting('root_dir', dir); renderSettings(); }
    return;
  }
  if (e.target.closest('#copyToken')) { await navigator.clipboard.writeText(S.settings.token || ''); toast('Pairing code copied'); return; }
  if (e.target.closest('#newToken')) {
    const ok = await T.dialog.ask('Make a new pairing code? The extension will have to be paired again.', { title: 'New pairing code', okLabel: 'Make new code', cancelLabel: 'Keep' });
    if (ok) { S.settings.token = await call('new_pairing_token'); renderSettings(); }
    return;
  }
  const tool = e.target.closest('[data-tool]');
  if (tool) installTool(tool.dataset.tool, tool, async () => { S.tools = await call('tools'); renderSettings(); });
});
$('#setBody').addEventListener('change', async (e) => {
  if (e.target.id === 'setConns') await setSetting('connections', e.target.value);
  if (e.target.id === 'setMax') await setSetting('max_active', e.target.value);
  if (e.target.id === 'setSeedRatio') await setSetting('seed_ratio', e.target.value);
  if (e.target.id === 'setSeedHours') await setSetting('seed_hours', e.target.value);
  if (e.target.id === 'setRoot' && e.target.value.trim()) await setSetting('root_dir', e.target.value.trim());
});
$('#openSettings').onclick = openSettings;

// ------------------------------------------------------------ events
listen('changed', debounce(refresh, 120));
// how the search for peers is going, for the progress window
listen('torrent-peers', (ev) => {
  const p = ev.payload;
  (S.peers = S.peers || {})[p.id] = p;
  if (S.openId === p.id && S.tab === 'status') renderProg();
});
// a finished torrent still being shared with others (Settings → Torrents)
listen('seeding', (ev) => {
  const p = ev.payload;
  S.seeding = S.seeding || {};
  if (p.stopped) delete S.seeding[p.id]; else S.seeding[p.id] = p;
  const d = S.byId.get(p.id);
  if (d && rows.has(p.id)) updateRow(d);
});
listen('progress', (ev) => {
  const p = ev.payload;
  S.prog[p.id] = p;
  const d = S.byId.get(p.id);
  if (!d) return;
  if (d.status !== 'running') return;
  if (rows.has(p.id)) updateRow(d);
  if (S.openId === p.id) renderProgLive();
  updateTotal();
});
// keep the progress window cheap: re-render only the status tab and the bar
const renderProgLive = () => { if (S.tab === 'status' || S.details) renderProg(); else { const d = S.byId.get(S.openId); fillBar($('#progBar'), d, true); $('#progLine').textContent = rideLine(d, progressOf(d)); $('#progTitle').textContent = Math.floor(progressOf(d).pct) + '%  ' + d.file_name; fitProgWin(); } };
// browser downloads now open their own download window (save.html)
listen('tool-progress', (ev) => {
  const p = ev.payload;
  const btn = document.querySelector(`[data-tool="${p.tool}"]`) || (p.tool === 'yt-dlp' ? $('#getYt') : $('#getFfmpeg'));
  if (btn && p.phase !== 'Ready') btn.textContent = p.phase === 'Unpacking' ? 'Unpacking…' : p.total ? `${Math.floor((p.got / p.total) * 100)}%` : bytes(p.got);
});

(async function init() {
  S.settings = await call('settings');
  S.tools = await call('tools');
  if (S.settings.mobile === '1') document.body.classList.add('mobile');
  await refresh();
  if (PROG) { if (S.byId.has(PROG)) openProg(PROG); else closeDialogs(); return; }
  if (Array.isArray(window.__haulPendingShares)) {
    const queued = window.__haulPendingShares.splice(0);
    for (const s of queued) handleSharedText(s);
  }
  if (S.settings.mobile !== '1') $('#pasteInput').focus();
})();

// ------------------------------------------------------------ license (3-day trial, then activation)
const LOCK_TEXT = {
  trial_over: ['Your 3-day trial has ended', 'Get a key below, or enter the one you have, to keep downloading. Your list and finished files are safe.'],
  clock: ['Your PC’s clock looks wrong', 'Haul has seen a later date before. Set the right date and time in Windows, or activate Haul.'],
  revoked: ['This license was turned off', 'Enter a different activation key, or contact support.'],
  expired: ['Your Haul year is over', 'Renew your license (100 tk a year) to keep downloading. Once it is renewed, Haul unlocks on its own within 10 minutes, or enter your key again.'],
  refresh_needed: ['Haul needs to check your license', 'Connect to the internet; Haul checks on its own within 10 minutes. Or enter your key again.'],
};
const L = { st: null };

// Where buyers pay and get help, shown on the price page. Leave a value empty to hide its row.
const SELLER = {
  pay: '01342090081',            // bKash / Nagad personal number
  whatsapp: '8801342090081',     // payment & support; country code, no + or spaces
  facebook: '',                  // optional: full https:// page link
};
// How a buyer gets a key: 'whatsapp' (pay, then message the seller, who sends the key by hand)
// or 'form' (the "email me my key" form; needs /v1/key-request on the deployed license server).
const BUY_BY = 'whatsapp';
const waLink = (text) => `https://wa.me/${SELLER.whatsapp}?text=${encodeURIComponent(text)}`;
$('#waGo').onclick = () => invoke('open_link', { url: waLink('Hi, I want to buy Haul (1 year, 100 tk).') })
  .catch((err) => toast(String(err)));
const contactRow = ([k, v, url]) =>
  `<div class="contact"><span class="muted">${esc(k)}</span><strong>${esc(v)}</strong>` +
  `<button class="btn small" type="button" data-copy="${esc(v.replace(/^\+/, ''))}">Copy</button>` +
  (url ? `<button class="btn small" type="button" data-link="${esc(url)}">Open</button>` : '') + `</div>`;
function renderContacts() {
  $('#lockPay').innerHTML = SELLER.pay ? contactRow(['bKash / Nagad', SELLER.pay, null]) : '';
  const byWa = BUY_BY === 'whatsapp';
  $('#waBuy').hidden = !byWa;
  $('#payStep').hidden = byWa;
  $('#reqBox').hidden = byWa;
  if (byWa) return;
  const help = [];
  if (SELLER.whatsapp) {
    const msg = encodeURIComponent('Hi, I need help with my Haul payment / activation key.');
    help.push(['WhatsApp', '+' + SELLER.whatsapp, `https://wa.me/${SELLER.whatsapp}?text=${msg}`]);
  }
  if (SELLER.facebook) help.push(['Facebook', 'Message us', SELLER.facebook]);
  $('#lockHelp').innerHTML = help.map(contactRow).join('');
  $('.help-title').hidden = !help.length;
  // a request already sent from this PC stays shown, so the buyer knows to wait for the email
  const sent = localStorage.getItem('haul.keyRequest');
  showRequestSent(sent);
}
for (const id of ['#lockPay', '#lockHelp']) {
  $(id).addEventListener('click', async (e) => {
    const b = e.target.closest('button'); if (!b) return;
    if (b.dataset.copy) {
      try { await navigator.clipboard.writeText(b.dataset.copy); toast('Copied'); } catch { toast('Could not copy'); }
    } else if (b.dataset.link) {
      invoke('open_link', { url: b.dataset.link }).catch((err) => toast(String(err)));
    }
  });
}

function showRequestSent(email) {
  $('#reqForm').hidden = !!email;
  $('#reqDone').hidden = !email;
  $('#reqDoneEmail').textContent = email || '';
}
$('#reqAgain').onclick = () => { localStorage.removeItem('haul.keyRequest'); showRequestSent(null); $('#reqEmail').focus(); };
$('#reqForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  const err = $('#reqErr'), go = $('#reqGo');
  const email = $('#reqEmail').value.trim();
  const trx = $('#reqTrx').value.trim().replace(/\s+/g, '');
  const sender = $('#reqSender').value.trim();
  const bad = !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email) ? 'Enter your email, so we can send you the key.'
    : !/^[A-Za-z0-9]{4,40}$/.test(trx) ? 'Enter the transaction ID from your bKash / Nagad app (letters and numbers).'
    : sender && !/^[0-9+\- ]{6,20}$/.test(sender) ? 'The number you paid from should be digits only.' : '';
  if (bad) { err.textContent = bad; err.hidden = false; return; }
  err.hidden = true; go.disabled = true; go.textContent = 'Sending…';
  try {
    await invoke('request_key', { email, payment: $('#reqPay').value, trxId: trx, sender });
    localStorage.setItem('haul.keyRequest', email);
    $('#reqTrx').value = ''; $('#reqSender').value = '';
    showRequestSent(email);
  } catch (ex) {
    err.textContent = String(ex); err.hidden = false;
  } finally {
    go.disabled = false; go.textContent = 'Send — email me my key';
  }
});

// The license window has two steps: prices and how to buy, then the key input.
function licenseStep(step) {
  const keyStep = step === 'key';
  $('#lockPlans').hidden = keyStep;
  $('#lockForm').hidden = !keyStep;
  $('#lockGo').hidden = !keyStep;
  $('#lockBack').hidden = !keyStep;
  $('#lockHaveKey').hidden = keyStep;
  $('#lockErr').hidden = true;
  if (keyStep) $('#lockKey').focus(); else $('#lockHaveKey').focus();
}
$('#lockHaveKey').onclick = () => licenseStep('key');
$('#lockBack').onclick = () => licenseStep('plans');

function leftTxt(secs) {
  if (secs <= 0) return 'ends now';
  const d = Math.floor(secs / 86400), h = Math.floor((secs % 86400) / 3600), m = Math.floor((secs % 3600) / 60);
  return d ? `${d} day${d > 1 ? 's' : ''} ${h} h left` : h ? `${h} h ${m} min left` : `${m} min left`;
}

const PLAN_NAME = { '1year': '1 year', lifetime: 'lifetime' };
function endDate(ts) {
  return new Date(ts * 1000).toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric' });
}

function renderLicense() {
  const st = L.st; if (!st) return;
  const chip = $('#licChip');
  chip.hidden = false;
  chip.classList.remove('soon');
  if (st.state === 'trial') {
    const left = st.trial_ends_at - Math.floor(Date.now() / 1000);
    chip.innerHTML = `<strong>Trial · ${esc(leftTxt(left))}</strong><span class="muted">Activate Haul</span>`;
    if (left < 86400) chip.classList.add('soon');
  } else if (st.state === 'active') {
    const left = st.expires_at ? st.expires_at - Math.floor(Date.now() / 1000) : null;
    if (left !== null && left < 14 * 86400) {
      chip.innerHTML = `<strong>License · ${esc(leftTxt(left))}</strong><span class="muted">Renew soon</span>`;
      chip.classList.add('soon');
    } else {
      chip.innerHTML = `<strong>Activated</strong><span class="muted">${st.expires_at ? `Until ${esc(endDate(st.expires_at))}` : 'License'}</span>`;
    }
  } else {
    chip.innerHTML = `<strong>Locked</strong><span class="muted">Enter activation key</span>`;
    chip.classList.add('soon');
  }
  if (st.state === 'locked') { if ($('#lockDlg').hidden || !L.forced) openLicense(true); }
  else if (L.forced) closeLicense();
}

function openLicense(forced = false) {
  const st = L.st || {};
  L.forced = forced;
  const active = st.state === 'active';
  const [title, msg] = st.state === 'locked' ? (LOCK_TEXT[st.reason] || LOCK_TEXT.trial_over)
    : active ? ['Haul is activated', ''] : ['Activate Haul', `Your trial has ${leftTxt(st.trial_ends_at - Math.floor(Date.now() / 1000))}. Buy a key below, or enter yours any time.`];
  $('#lockTitle').textContent = title;
  $('#lockMsg').textContent = msg;
  $('#lockMsg').hidden = !msg;
  $('#lockActive').hidden = !active;
  $('#lockPlan').textContent = st.plan
    ? ` (${PLAN_NAME[st.plan] || st.plan}${st.expires_at ? `, until ${endDate(st.expires_at)}` : ''})` : '';
  $('#lockDeactivate').hidden = !active;
  $('#lockClose').hidden = forced;
  $('#lockErr').hidden = true;
  $('#lockScrim').hidden = false;
  $('#lockScrim').classList.toggle('soft', !forced);
  $('#lockDlg').hidden = false;
  if (active) {
    for (const id of ['#lockPlans', '#lockForm', '#lockGo', '#lockBack', '#lockHaveKey']) $(id).hidden = true;
  } else {
    renderContacts();
    licenseStep('plans');
  }
}
function closeLicense() {
  if (L.st && L.st.state === 'locked') return;
  L.forced = false;
  $('#lockDlg').hidden = true;
  $('#lockScrim').hidden = true;
}

$('#licChip').onclick = () => openLicense(L.st && L.st.state === 'locked');
$('#lockClose').onclick = closeLicense;
$('#lockScrim').onclick = closeLicense;
document.addEventListener('keydown', (e) => { if (e.key === 'Escape' && !$('#lockDlg').hidden) closeLicense(); }, true);
$('#lockForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  const key = $('#lockKey').value.trim();
  if (!key) return;
  const go = $('#lockGo'), err = $('#lockErr');
  go.disabled = true; go.textContent = 'Activating…'; err.hidden = true;
  try {
    L.st = await invoke('activate', { key });
    $('#lockKey').value = '';
    localStorage.removeItem('haul.keyRequest');
    L.forced = false;
    $('#lockDlg').hidden = true; $('#lockScrim').hidden = true;
    renderLicense();
    toast('Haul is activated. Thank you!');
  } catch (ex) {
    err.textContent = String(ex); err.hidden = false;
  } finally {
    go.disabled = false; go.textContent = 'Activate';
  }
});
$('#lockDeactivate').onclick = async () => {
  const ok = await T.dialog.ask('Deactivate Haul on this PC? You can then use your key on another PC.', { title: 'Deactivate', okLabel: 'Deactivate', cancelLabel: 'Keep' });
  if (!ok) return;
  try { L.st = await invoke('deactivate'); closeLicense(); renderLicense(); toast('This PC is deactivated'); }
  catch (ex) { toast(String(ex)); }
};

if (!PROG) listen('license', (ev) => { L.st = ev.payload; renderLicense(); });
setInterval(renderLicense, 60_000); // keep the countdown fresh
if (!PROG) (async () => { L.st = await invoke('license_status'); renderLicense(); })();
