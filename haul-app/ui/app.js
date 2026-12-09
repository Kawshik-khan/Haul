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
  if (S.openId === d.id) closeDialogs();
  await call('remove', { id: d.id, deleteFiles: del });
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
  document.querySelectorAll('.dialog').forEach((d) => (d.hidden = true));
  $('#scrim').hidden = true; S.openId = null; S.add = null;
}
document.addEventListener('click', (e) => { if (e.target.closest('[data-close]')) closeDialogs(); });
$('#scrim').addEventListener('click', closeDialogs);
document.addEventListener('keydown', (e) => { if (e.key === 'Escape' && !$('#scrim').hidden) closeDialogs(); });

// ------------------------------------------------------------ save window
function sizeTxt(n) { return n ? bytes(n) : ''; }
async function openAdd(pre) {
  S.add = { url: pre.url, headers: pre.headers || {}, source: pre.source || null, resolved: null, choice: 0, video: null, fmt: null, dup: false, kind: pre.kind || null };
  $('#addUrl').value = pre.url || '';
  $('#addName').value = pre.name || '';
  $('#addDir').value = '';
  $('#addConns').value = S.settings.connections || 8;
  $('#addSum').value = '';
  $('#addMirrors').value = (pre.mirrors || []).join('\n');
  $('#addWarn').hidden = true;
  $('#addStart').textContent = 'Start download';
  openDialog('addDlg');
  await resolveNow();
}
const resolveSoon = debounce(() => resolveNow(), 450);
$('#addUrl').addEventListener('input', () => { if (S.add) { S.add.url = $('#addUrl').value.trim(); S.add.dup = false; $('#addWarn').hidden = true; resolveSoon(); } });
async function resolveNow() {
  const A = S.add; if (!A) return;
  const src = $('#addSource'), ch = $('#addChoices'), vid = $('#addVideo');
  ch.hidden = true; vid.hidden = true;
  if (!A.url) { src.textContent = ''; return; }
  src.textContent = 'Reading the link…';
  let R;
  try { R = await invoke('resolve', { input: A.url }); } catch (e) { src.innerHTML = `<span class="warn">${esc(e)}</span>`; A.resolved = null; return; }
  if (S.add !== A) return;
  A.resolved = R; A.choice = 0;
  src.innerHTML = `<b>${esc(R.source)}</b>${R.note ? ' · ' + esc(R.note) : ''}`;
  $('#addConns').closest('.field').style.display = R.kind === 'http' ? '' : 'none';
  $('#addMirrorsField').style.display = R.kind === 'http' ? '' : 'none';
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
}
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
    connections: Number($('#addConns').value) || null, start, headers: A.headers, checksum: $('#addSum').value.trim() || null,
    format_id: R.kind === 'video' ? A.fmt : null, source: A.source, allow_duplicate: A.dup,
    mirrors: R.kind === 'http' ? $('#addMirrors').value.split(/\s+/).filter((m) => /^https?:\/\//i.test(m)) : [],
  };
  if (R.kind === 'video' && !A.video) { toast('Wait for the video page to be read first'); return; }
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
document.addEventListener('paste', (e) => {
  if (e.target.closest('input') || !$('#scrim').hidden) return;
  const t = (e.clipboardData.getData('text') || '').trim();
  if (/^(https?:|magnet:|ipfs:|s3:|gs:|gh:|hf:)/i.test(t)) openAdd({ url: t });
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
function openProg(id) {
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
      : d.checksum_state === 'checking' ? 'Checking…' : d.status === 'done' ? 'No checksum published' : d.checksum_expected ? 'Will be checked' : 'Looked for when done';
    P.innerHTML = `<div class="link" title="${esc(d.url)}">${esc(d.url)}</div>
      <div class="kv">
        <span class="k">Status</span><span class="v ${d.status === 'running' ? 'phase' : ''}">${esc(status)}</span>
        <span class="k">File size</span><span class="v">${pr.size ? bytes(pr.size) : 'Unknown'}</span>
        <span class="k">Downloaded</span><span class="v">${bytes(pr.got)}${pr.size ? ` (${pr.pct.toFixed(pr.pct < 10 ? 2 : 1)}%)` : ''}</span>
        <span class="k">Speed</span><span class="v">${d.status === 'running' ? speedTxt(pr.speed) || '–' : '–'}</span>
        <span class="k">Time left</span><span class="v">${d.status === 'running' ? etaTxt(pr.eta) || '–' : '–'}</span>
        <span class="k">Resume</span><span class="v">${d.kind === 'http' ? (d.resumable ? 'Supported' : d.size ? 'Not supported' : '–') : 'Supported'}</span>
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
    P.innerHTML = `<div class="stack">${[['open', 'Show the file in its folder when done'], ['sleep', 'Put the computer to sleep when done']].map(([k, l]) =>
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
  renderSettings();
  openDialog('setDlg');
}
function renderSettings() {
  const s = S.settings, t = S.tools;
  const sw = (k, label) => `<div class="toggle"><span class="grow">${label}</span><button class="sw" role="switch" data-set="${k}" aria-checked="${s[k] === '1'}" aria-label="${label}"></button></div>`;
  $('#setBody').innerHTML = `
  <div class="card pad set-sec">
    <h3>Downloads</h3>
    <div class="row2"><label class="field grow"><span>Main download folder (files are sorted into folders by type inside it)</span><input id="setRoot" value="${esc(s.root_dir)}" spellcheck="false"></label><button class="btn ghost" id="setBrowse">Browse</button></div>
    <div class="row2">
      <label class="field grow"><span>Connections per download</span><select id="setConns">${[1, 2, 4, 6, 8, 12, 16, 24, 32].map((n) => `<option ${String(n) === s.connections ? 'selected' : ''}>${n}</option>`).join('')}</select></label>
      <label class="field grow"><span>Downloads at the same time</span><select id="setMax">${[1, 2, 3, 4, 5, 6, 8, 10].map((n) => `<option ${String(n) === s.max_active ? 'selected' : ''}>${n}</option>`).join('')}</select></label>
    </div>
    ${sw('auto_checksum', 'Find and check published checksums automatically')}
    ${sw('close_to_tray', 'Keep running in the tray when the window is closed')}
  </div>
  <div class="card pad set-sec">
    <h3>Browser</h3>
    <div class="muted" style="font-size:13px">Install the Haul extension in Chrome or Edge, open it, and paste this pairing code. Only the paired extension can send links to Haul: web pages can't.</div>
    <div class="row2"><div class="token grow" id="tokenBox">${esc(s.token || '')}</div><button class="btn ghost" id="copyToken">Copy</button><button class="btn ghost" id="newToken">New code</button></div>
    <div class="muted" style="font-size:12px">Listening on 127.0.0.1:${esc(s.bridge_port)} for the extension only.${s.bridge_error ? ' <span class="warn">' + esc(s.bridge_error) + '</span>' : ''}</div>
  </div>
  <div class="card pad set-sec">
    <h3>Video and sound</h3>
    <div class="toggle"><span class="grow">yt-dlp, reads video pages<br><span class="muted" style="font-size:12px">${t.ytdlp ? esc(t.ytdlp) : 'Not installed'}</span></span><button class="btn ${t.ytdlp ? 'ghost' : 'primary'} small" data-tool="yt-dlp">${t.ytdlp ? 'Update' : 'Get it'}</button></div>
    <div class="toggle"><span class="grow">ffmpeg, joins video and sound for HD<br><span class="muted" style="font-size:12px">${t.ffmpeg ? esc(t.ffmpeg) : 'Not installed (about 130 MB)'}</span></span><button class="btn ${t.ffmpeg ? 'ghost' : 'primary'} small" data-tool="ffmpeg">${t.ffmpeg ? 'Update' : 'Get it'}</button></div>
  </div>
  <div class="muted" style="font-size:12px;padding:0 4px">Haul keeps its list in ${esc(s.data_dir)}\\haul.db</div>`;
}
$('#setBody').addEventListener('click', async (e) => {
  const sw = e.target.closest('[data-set]');
  if (sw) { const k = sw.dataset.set; await setSetting(k, S.settings[k] === '1' ? '0' : '1'); renderSettings(); return; }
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
  if (e.target.id === 'setRoot' && e.target.value.trim()) await setSetting('root_dir', e.target.value.trim());
});
$('#openSettings').onclick = openSettings;

// ------------------------------------------------------------ events
listen('changed', debounce(refresh, 120));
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
const renderProgLive = () => { if (S.tab === 'status' || S.details) renderProg(); else { const d = S.byId.get(S.openId); fillBar($('#progBar'), d, true); $('#progLine').textContent = rideLine(d, progressOf(d)); $('#progTitle').textContent = Math.floor(progressOf(d).pct) + '%  ' + d.file_name; } };
// browser downloads now open their own download window (save.html)
listen('tool-progress', (ev) => {
  const p = ev.payload;
  const btn = document.querySelector(`[data-tool="${p.tool}"]`) || (p.tool === 'yt-dlp' ? $('#getYt') : $('#getFfmpeg'));
  if (btn && p.phase !== 'Ready') btn.textContent = p.phase === 'Unpacking' ? 'Unpacking…' : p.total ? `${Math.floor((p.got / p.total) * 100)}%` : bytes(p.got);
});

(async function init() {
  S.settings = await call('settings');
  S.tools = await call('tools');
  await refresh();
  $('#pasteInput').focus();
})();
