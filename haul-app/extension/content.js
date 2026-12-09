// Puts a "Download this video" button on videos, like IDM does. Click it for the qualities;
// pick one and Haul opens its own download window for it.
// Everything lives in a closed shadow root, so the page can neither style nor script it.
(() => {
  if (window.top !== window || window.__haulVideoButton) return;
  window.__haulVideoButton = true;

  const MIN_W = 240, MIN_H = 135;
  let enabled = true;
  let current = null;       // the <video> the button belongs to
  let hiddenFor = new Set(); // pages where the user closed the button
  let menuOpen = false;
  const cache = new Map();  // page url -> Promise of formats

  const host = document.createElement('haul-video-button');
  host.style.cssText = 'all: initial; position: fixed; z-index: 2147483646; top: 0; left: 0; display: none;';
  const root = host.attachShadow({ mode: 'closed' });
  // Built with DOM calls, never innerHTML: sites like YouTube enforce Trusted Types.
  function h(tag, props = {}, ...kids) {
    const el = document.createElement(tag);
    for (const [k, v] of Object.entries(props)) {
      if (k === 'text') el.textContent = v;
      else if (k === 'class') el.className = v;
      else if (k === 'hidden') el.hidden = !!v;
      else el.setAttribute(k, v);
    }
    for (const c of kids.flat()) if (c != null) el.append(c);
    return el;
  }
  const css = `
  :host { all: initial; }
  * { box-sizing: border-box; font-family: "Segoe UI Variable Text", "Segoe UI", system-ui, sans-serif; }
  .bar { display: flex; align-items: center; height: 30px; border-radius: 15px; background: rgba(21,23,28,.86); box-shadow: 0 4px 14px rgba(0,0,0,.35); backdrop-filter: blur(10px); overflow: hidden; opacity: .92; transition: opacity .15s; }
  .bar:hover { opacity: 1; }
  .go { display: flex; align-items: center; gap: 7px; height: 30px; padding: 0 12px 0 10px; border: 0; background: linear-gradient(180deg,#4C86FF,#1F5EFF); color: #fff; font-size: 13px; font-weight: 700; cursor: pointer; white-space: nowrap; }
  .go:hover { background: linear-gradient(180deg,#5C92FF,#2A66FF); }
  .go .boat { font-size: 15px; line-height: 1; display: inline-block; transform: scaleX(-1); }
  .x { width: 28px; height: 30px; border: 0; background: transparent; color: #C9CDD3; font-size: 15px; cursor: pointer; }
  .x:hover { color: #fff; background: rgba(255,255,255,.08); }
  button:focus-visible { outline: 2px solid #8FB0FF; outline-offset: -2px; }
  .menu { position: absolute; top: 36px; right: 0; width: min(560px, 92vw); max-height: 340px; overflow: auto; background: #FFFFFF; color: #15171C; border-radius: 14px; box-shadow: 0 12px 36px rgba(0,0,0,.35); padding: 6px; font-size: 13px; }
  @media (prefers-color-scheme: dark) { .menu { background: #262A33; color: #F2F3F5; } .item:hover, .item:focus-visible { background: rgba(255,255,255,.08) !important; } .muted { color: #B4B9C2 !important; } }
  .head { display: flex; align-items: center; gap: 8px; padding: 8px 10px 6px; font-weight: 800; }
  .head span { flex: 1; min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .item { display: grid; grid-template-columns: 22px minmax(0, 1fr) auto auto; gap: 10px; align-items: center; width: 100%; min-height: 34px; padding: 6px 10px; border: 0; border-radius: 9px; background: transparent; color: inherit; font-size: 13px; text-align: left; cursor: pointer; }
  .item:hover, .item:focus-visible { background: #EEF2FF; outline: none; }
  .item .no { color: #6B7280; }
  .item .t { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .item .q { font-weight: 700; white-space: nowrap; }
  .item .s { color: #6B7280; white-space: nowrap; min-width: 70px; text-align: right; }
  .muted { color: #3D4148; padding: 10px; line-height: 1.45; }
  .act { margin-top: 8px; height: 32px; padding: 0 14px; border-radius: 16px; border: 0; background: #1F5EFF; color: #fff; font-weight: 700; font-size: 13px; cursor: pointer; }
  .spin { width: 14px; height: 14px; border-radius: 50%; border: 2px solid rgba(31,94,255,.25); border-top-color: #1F5EFF; animation: s .8s linear infinite; flex-shrink: 0; }
  @keyframes s { to { transform: rotate(360deg); } }
  hr { border: 0; border-top: 1px solid rgba(127,127,127,.2); margin: 4px 6px; }
`;
  root.append(
    h('style', { text: css }),
    h('div', { class: 'bar', part: 'bar' },
      h('button', { class: 'go', id: 'go', 'aria-haspopup': 'menu', 'aria-expanded': 'false' }, h('span', { class: 'boat', 'aria-hidden': 'true', text: '⛵' }), 'Download this video'),
      h('button', { class: 'x', id: 'x', title: 'Hide on this page', 'aria-label': 'Hide the download button on this page', text: '×' })),
    h('div', { class: 'menu', id: 'menu', role: 'menu', hidden: true }),
  );
  const $ = (s) => root.getElementById(s);
  (document.documentElement || document.body).appendChild(host);

  const setMenu = (...kids) => $('menu').replaceChildren(...kids.flat());
  // a message with a bold first line and an optional button
  function note(title, text, btnLabel, onClick) {
    const box = h('div', { class: 'muted' }, h('b', { text: title }), h('br'), text || '');
    if (btnLabel) {
      const b = h('button', { class: 'act', text: btnLabel });
      b.addEventListener('click', (e) => { if (e.isTrusted) onClick(); });
      box.append(h('br'), b);
    }
    return box;
  }
  function bytes(n) {
    if (!n) return '';
    const u = ['B', 'KB', 'MB', 'GB', 'TB'];
    let i = 0, v = Number(n);
    while (v >= 1000 && i < u.length - 1) { v /= 1000; i++; }
    return (v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2)) + ' ' + u[i];
  }
  const send = (m) => new Promise((res) => {
    try { chrome.runtime.sendMessage(m, (r) => res(chrome.runtime.lastError ? { ok: false, error: 'Reload the page: the Haul extension was updated' } : r || { ok: false })); }
    catch { res({ ok: false, error: 'Reload the page: the Haul extension was updated' }); }
  });
  const pageKey = () => location.href.split('#')[0];

  // ---------------------------------------------------------------- which video
  function visibleSize(v) {
    const r = v.getBoundingClientRect();
    const w = Math.min(r.right, innerWidth) - Math.max(r.left, 0);
    const h = Math.min(r.bottom, innerHeight) - Math.max(r.top, 0);
    return w > 0 && h > 0 ? w * h : 0;
  }
  function pickVideo() {
    let best = null, area = 0;
    for (const v of document.querySelectorAll('video')) {
      const r = v.getBoundingClientRect();
      if (r.width < MIN_W || r.height < MIN_H) continue;
      const style = getComputedStyle(v);
      if (style.visibility === 'hidden' || style.display === 'none' || Number(style.opacity) === 0) continue;
      // a muted looping background clip isn't something to download
      if (v.loop && v.muted && v.autoplay && !v.controls && !/youtube|vimeo/.test(location.hostname)) continue;
      const a = visibleSize(v);
      if (a > area) { area = a; best = v; }
    }
    return best;
  }
  function place() {
    const show = enabled && current && current.isConnected && !document.fullscreenElement && !hiddenFor.has(pageKey()) && visibleSize(current) > 0;
    if (!show) { host.style.display = 'none'; if (menuOpen) closeMenu(); return; }
    const r = current.getBoundingClientRect();
    host.style.display = 'block';
    const bw = host.getBoundingClientRect().width || 190;
    const top = Math.max(4, r.top + 8);
    const left = Math.min(innerWidth - bw - 8, Math.max(4, r.right - bw - 10));
    host.style.transform = `translate(${Math.round(left)}px, ${Math.round(top)}px)`;
  }
  function scan() {
    const v = pickVideo();
    if (v !== current) { current = v; if (menuOpen) closeMenu(); }
    place();
  }

  // ---------------------------------------------------------------- the menu
  function getFormats(force) {
    const key = pageKey();
    if (force || !cache.has(key)) cache.set(key, send({ type: 'formats', url: key }));
    return cache.get(key);
  }
  function directSrc() {
    const s = current && (current.currentSrc || current.src);
    return s && /^https?:/.test(s) ? s : null;
  }
  function closeMenu() { menuOpen = false; $('menu').hidden = true; $('go').setAttribute('aria-expanded', 'false'); }
  function loading(text) {
    setMenu(h('div', { class: 'head' }, h('div', { class: 'spin', 'aria-hidden': 'true' }), h('span', { text })));
  }
  async function openMenu(force) {
    menuOpen = true;
    $('menu').hidden = false;
    $('go').setAttribute('aria-expanded', 'true');
    loading('Asking Haul for the qualities…');
    const r = await getFormats(force);
    if (!menuOpen) return;
    const direct = directSrc();
    if (!r.ok) {
      if (r.need === 'yt-dlp') {
        setMenu(note('Haul needs yt-dlp to read videos.', "It's a free tool (about 18 MB). Haul can get it for you now.", 'Get yt-dlp', async () => {
          loading('Getting yt-dlp… this takes a few seconds');
          await send({ type: 'getYtdlp' });
          setTimeout(() => menuOpen && openMenu(true), 12000);
        }));
        return;
      }
      if (direct) return drawList({ title: document.title, options: [] }, direct);
      const [title, text] = r.status === 401
        ? ['Pair the Haul extension first.', "Click the Haul icon in the toolbar and paste the pairing code from Haul's Settings."]
        : r.status === 0 ? ['Haul is not running.', 'Start Haul, then try again.'] : ['Haul could not read this video.', r.error || ''];
      setMenu(note(title, text, 'Try again', () => openMenu(true)));
      return;
    }
    drawList(r.video, direct);
  }
  let items = [];
  function drawList(video, direct) {
    const title = video.title || document.title;
    items = (video.options || []).map((o) => {
      const h = parseInt(o.label, 10);
      const hd = h >= 2160 ? '' : h >= 720 ? ' HD' : '';
      const q = o.label === 'Sound only' ? 'Sound only' : `${o.label}${hd}`;
      return { url: pageKey(), format: o.format, quality: `${q}, ${o.detail.toLowerCase()}`, q, size: o.size, title };
    });
    if (direct && !/^blob:/.test(direct) && !items.length) items.push({ url: direct, format: null, quality: 'The file the page is playing', q: 'Direct file', size: null, title, direct: true });
    if (!items.length) {
      setMenu(note('No qualities found.', "This site may need ffmpeg: get it in Haul's Settings, under Video and sound."));
      return;
    }
    const noVideo = video.options && video.options.length === 1 && video.has_ffmpeg === false;
    setMenu(
      h('div', { class: 'head' }, h('span', { title, text: title })),
      items.map((it, i) => h('button', { class: 'item', role: 'menuitem', 'data-i': String(i) },
        h('span', { class: 'no', text: `${i + 1}.` }),
        h('span', { class: 't', text: title }),
        h('span', { class: 'q', text: it.q }),
        h('span', { class: 's', text: it.size ? 'about ' + bytes(it.size) : '' }))),
      noVideo ? [h('hr'), note('Only the sound is available.', "This site keeps picture and sound apart. To save the video, get ffmpeg in Haul's Settings, under Video and sound.")] : [],
    );
    root.querySelector('.item')?.focus();
  }
  $('menu').addEventListener('click', async (e) => {
    if (!e.isTrusted) return; // never let the page pick for the user
    const b = e.target.closest('[data-i]');
    if (!b) return;
    const it = items[Number(b.dataset.i)];
    closeMenu();
    const r = await send({
      type: 'send',
      info: it.direct
        ? { url: it.url, referrer: location.href, filename: null, pageTitle: it.title }
        : { url: it.url, referrer: location.href, kind: 'video', format_id: it.format, quality: it.quality, filename: it.title, size: it.size, pageTitle: it.title },
    });
    if (!r || !r.ok) { menuOpen = true; $('menu').hidden = false; setMenu(note('Could not reach Haul.', (r && r.error) || 'Start Haul and try again.')); }
  });
  $('menu').addEventListener('keydown', (e) => {
    const all = [...root.querySelectorAll('.item')];
    const i = all.indexOf(root.activeElement);
    if (e.key === 'ArrowDown') { e.preventDefault(); all[(i + 1) % all.length]?.focus(); }
    if (e.key === 'ArrowUp') { e.preventDefault(); all[(i - 1 + all.length) % all.length]?.focus(); }
    if (e.key === 'Escape') { closeMenu(); $('go').focus(); }
  });
  $('go').addEventListener('click', (e) => {
    if (!e.isTrusted) return;
    e.stopPropagation();
    if (menuOpen) closeMenu(); else openMenu(false);
  });
  $('go').addEventListener('mouseenter', () => { if (enabled) getFormats(false); }); // start reading early, as IDM does
  $('x').addEventListener('click', (e) => { if (!e.isTrusted) return; hiddenFor.add(pageKey()); closeMenu(); place(); });
  document.addEventListener('click', (e) => { if (menuOpen && !e.composedPath().includes(host)) closeMenu(); }, true);
  // keep clicks on the button from reaching the video player under it
  for (const ev of ['mousedown', 'mouseup', 'pointerdown', 'pointerup', 'dblclick']) host.addEventListener(ev, (e) => e.stopPropagation());

  // ---------------------------------------------------------------- keep it in place
  let raf = 0;
  const soon = () => { if (!raf) raf = requestAnimationFrame(() => { raf = 0; place(); }); };
  addEventListener('scroll', soon, { passive: true, capture: true });
  addEventListener('resize', soon, { passive: true });
  document.addEventListener('fullscreenchange', soon);
  document.addEventListener('play', () => setTimeout(scan, 50), true);
  setInterval(scan, 1000);
  let lastUrl = pageKey();
  setInterval(() => { if (pageKey() !== lastUrl) { lastUrl = pageKey(); closeMenu(); scan(); } }, 500); // sites like YouTube change page without reloading

  chrome.storage.local.get({ showVideoButton: true }, (s) => { enabled = s.showVideoButton; scan(); });
  chrome.storage.onChanged.addListener((c) => { if (c.showVideoButton) { enabled = c.showVideoButton.newValue; scan(); } });
})();
